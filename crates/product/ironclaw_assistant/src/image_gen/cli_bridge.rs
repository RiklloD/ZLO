//! The `generate_image` bridge tool (see the [module docs](super)).

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_cli_providers::antigravity::image_gen::{
    ASPECT_RATIOS, HostImageGenerator, ImageGenError, ImageGenRequest, MAX_PROMPT_CHARS,
    MAX_REFERENCE_IMAGES,
};
use ironclaw_cli_providers::bridge::{CliBridge, SessionGrant};
use ironclaw_cli_providers::bridge_tools::BridgeToolProvider;
use ironclaw_orchestrator::model::ThreadRecord;
use serde::Deserialize;
use serde_json::{Value, json};

/// The tool's name on the route.
pub const GENERATE_IMAGE_TOOL: &str = "generate_image";
/// The folder under a thread's attachments folder images land in.
pub const GENERATED_DIR: &str = "generated";

const DESCRIPTION: &str = "Generate or edit an image with Antigravity's image models through the \
    user's signed-in Antigravity account. Saves a PNG, JPEG or WebP file and returns its path, \
    type and size. Asks the user first.";

/// Offer `generate_image` to CLI runs on `bridge`'s MCP route. Images land
/// under `attachments_root/<thread>/generated/`.
pub fn register_image_gen_bridge_tools(
    bridge: &CliBridge,
    generator: Arc<HostImageGenerator>,
    attachments_root: PathBuf,
) {
    bridge.add_tool_provider(Arc::new(ImageGenBridgeTools {
        generator,
        attachments_root,
    }));
}

/// The bridge provider of `generate_image`.
pub struct ImageGenBridgeTools {
    generator: Arc<HostImageGenerator>,
    attachments_root: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerateArgs {
    prompt: String,
    #[serde(default)]
    reference_images: Vec<String>,
    #[serde(default)]
    aspect_ratio: Option<String>,
    #[serde(default)]
    filename: Option<String>,
}

fn result(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

fn refused(text: impl std::fmt::Display) -> Value {
    result(format!("{GENERATE_IMAGE_TOOL}: {text}"), true)
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "prompt": {
                "type": "string",
                "description": "What the image shows, in detail.",
                "maxLength": MAX_PROMPT_CHARS,
            },
            "reference_images": {
                "type": "array",
                "description": "Absolute paths of existing PNG, JPEG or WebP images to edit or vary.",
                "items": {"type": "string"},
                "maxItems": MAX_REFERENCE_IMAGES,
            },
            "aspect_ratio": {"type": "string", "enum": ASPECT_RATIOS},
            "filename": {
                "type": "string",
                "description": "Base name for the saved file (no folder); the extension follows the image type.",
            },
        },
        "required": ["prompt"],
        "additionalProperties": false,
    })
}

impl ImageGenBridgeTools {
    async fn generate(&self, thread: &ThreadRecord, args: GenerateArgs) -> Value {
        let Some(generator) = self.generator.generator().await else {
            return refused(ImageGenError::Unavailable);
        };
        let segment =
            crate::orchestration::cli_attachments::safe_segment(thread.thread_id.as_str());
        let output_dir = self.attachments_root.join(&segment).join(GENERATED_DIR);
        let mut request = ImageGenRequest::new(args.prompt, output_dir);
        request.reference_images = args
            .reference_images
            .into_iter()
            .map(PathBuf::from)
            .collect();
        request.aspect_ratio = args.aspect_ratio;
        request.filename = args.filename;
        match generator.generate(&request).await {
            Ok(output) => {
                let images: Vec<Value> = output
                    .images
                    .iter()
                    .map(|image| {
                        json!({
                            "path": image.path.display().to_string(),
                            "filename": image.filename,
                            "mime_type": image.mime_type,
                            "size_bytes": image.size_bytes,
                            "storage_key": format!("{segment}/{GENERATED_DIR}/{}", image.filename),
                        })
                    })
                    .collect();
                result(
                    json!({"images": images, "summary": output.summary}).to_string(),
                    false,
                )
            }
            Err(error) => {
                tracing::debug!(%error, "generate_image failed");
                refused(error)
            }
        }
    }
}

#[async_trait]
impl BridgeToolProvider for ImageGenBridgeTools {
    fn provider_id(&self) -> Option<&'static str> {
        Some("image_gen")
    }

    fn tools(&self) -> Vec<Value> {
        vec![json!({
            "name": GENERATE_IMAGE_TOOL,
            "description": DESCRIPTION,
            "inputSchema": schema(),
        })]
    }

    /// Listed only while a native `agy` is installed; whether it is signed
    /// in is checked at the call (a passive read the listing cannot await).
    fn tools_for(&self, _grant: &SessionGrant, _thread: Option<&ThreadRecord>) -> Vec<Value> {
        if self.generator.installed() {
            self.tools()
        } else {
            Vec::new()
        }
    }

    fn handles(&self, name: &str) -> bool {
        name == GENERATE_IMAGE_TOOL
    }

    async fn call(&self, thread: &ThreadRecord, name: &str, arguments: &Value) -> Value {
        if name != GENERATE_IMAGE_TOOL {
            return refused("unknown tool");
        }
        match serde_json::from_value::<GenerateArgs>(arguments.clone()) {
            Ok(args) => self.generate(thread, args).await,
            Err(error) => {
                tracing::debug!(%error, "generate_image arguments rejected");
                refused(
                    "invalid arguments: `prompt` is required; optional `reference_images`, `aspect_ratio`, `filename`",
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schema_requires_a_prompt_and_offers_every_aspect_ratio() {
        let schema = schema();
        assert_eq!(schema["required"], json!(["prompt"]));
        assert_eq!(
            schema["properties"]["aspect_ratio"]["enum"]
                .as_array()
                .map(Vec::len),
            Some(7)
        );
        assert_eq!(schema["additionalProperties"], false);
    }
}
