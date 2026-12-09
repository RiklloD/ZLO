//! `builtin.generate_image`: asks the wired [`ImageGenerator`] for images,
//! writes each one into the run's `/workspace` through the scoped filesystem
//! (so it lands the same way on every storage backend) and registers it as an
//! attachment of the run's final reply.
//!
//! The capability is not part of the default built-in package: composition
//! adds it with [`extend_builtin_package_with_image_generation`] only when it wires a
//! backend, so a deployment without one never discloses the tool.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_extension_registry::{CapabilityManifest, ExtensionError, ExtensionPackage};
use ironclaw_filesystem::{
    CasExpectation, Entry, FileType, FilesystemError, RootFilesystem, ScopedFilesystem,
};
use ironclaw_host_api::{
    capability::{EffectKind, PermissionMode},
    dispatch::{DispatchInputIssue, DispatchInputIssueCode, RuntimeDispatchErrorKind},
    error::HostApiError,
    ids::{CapabilityId, RunId},
    image_generation::{
        GeneratedImage, ImageGenerationError, ImageGenerationRequest, ImageGenerator,
        MAX_GENERATED_IMAGES, MAX_IMAGE_BYTES, MAX_IMAGE_PROMPT_CHARS, MAX_REFERENCE_IMAGES,
        ReferenceImage, sniff_image,
    },
    path::ScopedPath,
    resource::{ResourceCeiling, ResourceEstimate, ResourceProfile, ResourceScope, ResourceUsage},
};
use ironclaw_outbound::{ReplyAttachmentHandle, ReplyAttachmentIntent, ReplyAttachmentIntentPort};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    FirstPartyCapabilityError, FirstPartyCapabilityHandler, FirstPartyCapabilityRegistry,
    FirstPartyCapabilityRequest, FirstPartyCapabilityResult,
};

use super::first_party_capability_manifest;
use super::reply_attachment::map_filesystem_error;

pub const GENERATE_IMAGE_CAPABILITY_ID: &str = "builtin.generate_image";

/// The workspace folder generated images land in.
const GENERATED_IMAGES_DIR: &str = "/workspace/generated-images";
const MAX_STEM_CHARS: usize = 80;
/// How many `-N` names are tried before an existing file wins.
const MAX_NAME_ATTEMPTS: usize = 50;
const ESTIMATED_WALL_CLOCK_MS: u64 = 60_000;
const MAX_WALL_CLOCK_MS: u64 = 300_000;
const MAX_OUTPUT_BYTES: u64 = 16 * 1024;

const DESCRIPTION: &str = "Generate a new image, or edit or vary existing ones, from a text prompt. Each image is saved as a PNG, JPEG or WebP file under /workspace/generated-images and attached to the final reply automatically, so do not attach it again. `reference_images` are existing image files under /workspace. Returns each saved path, type and size.";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerateImageInput {
    prompt: String,
    #[serde(default)]
    reference_images: Vec<String>,
    #[serde(default)]
    aspect_ratio: Option<String>,
    #[serde(default)]
    filename: Option<String>,
}

fn manifest() -> Result<CapabilityManifest, ExtensionError> {
    first_party_capability_manifest(
        GENERATE_IMAGE_CAPABILITY_ID,
        DESCRIPTION,
        // No `Network`: that effect stages a host-egress policy, and this
        // capability makes no host egress. The backend reaches its service on
        // its own; `ExternalWrite` and `Ask` keep the call approval-gated.
        vec![
            EffectKind::ReadFilesystem,
            EffectKind::WriteFilesystem,
            EffectKind::ExternalWrite,
        ],
        PermissionMode::Ask,
        Some(ResourceProfile {
            default_estimate: ResourceEstimate::default()
                .set_wall_clock_ms(ESTIMATED_WALL_CLOCK_MS)
                .set_output_bytes(MAX_OUTPUT_BYTES),
            hard_ceiling: Some(ResourceCeiling {
                max_usd: None,
                max_input_tokens: None,
                max_output_tokens: None,
                max_wall_clock_ms: Some(MAX_WALL_CLOCK_MS),
                max_output_bytes: Some(MAX_OUTPUT_BYTES),
                sandbox: None,
            }),
        }),
    )
}

/// Declare `builtin.generate_image` on the built-in package. Call it only
/// together with [`register_image_generation_first_party_handler`].
pub fn extend_builtin_package_with_image_generation(
    mut package: ExtensionPackage,
) -> Result<ExtensionPackage, ExtensionError> {
    package.manifest.capabilities.push(manifest()?);
    let root = package
        .materialized_root()
        .map_err(|error| ExtensionError::InvalidManifest {
            reason: format!("built-in package requires a materialized root: {error}"),
        })?
        .clone();
    ExtensionPackage::from_manifest(package.manifest, root)
}

pub fn register_image_generation_first_party_handler(
    registry: &mut FirstPartyCapabilityRegistry,
    generator: Arc<dyn ImageGenerator>,
    intent_port: Arc<dyn ReplyAttachmentIntentPort>,
) -> Result<(), HostApiError> {
    registry.insert_handler(
        CapabilityId::new(GENERATE_IMAGE_CAPABILITY_ID)?,
        Arc::new(GenerateImageHandler {
            generator,
            intent_port,
        }),
    );
    Ok(())
}

struct GenerateImageHandler {
    generator: Arc<dyn ImageGenerator>,
    intent_port: Arc<dyn ReplyAttachmentIntentPort>,
}

/// The call's view of the run's workspace.
struct Workspace<'a> {
    filesystem: ScopedFilesystem<dyn RootFilesystem>,
    scope: &'a ResourceScope,
}

#[async_trait]
impl FirstPartyCapabilityHandler for GenerateImageHandler {
    async fn dispatch(
        &self,
        request: FirstPartyCapabilityRequest,
    ) -> Result<FirstPartyCapabilityResult, FirstPartyCapabilityError> {
        let input: GenerateImageInput = serde_json::from_value(request.input).map_err(|error| {
            tracing::debug!(%error, "generate_image input rejected");
            invalid_input("prompt", "a prompt and optional image settings")
        })?;
        let prompt = input.prompt.trim();
        if prompt.is_empty() || prompt.chars().count() > MAX_IMAGE_PROMPT_CHARS {
            return Err(invalid_input("prompt", "1 to 4000 characters"));
        }
        if input.reference_images.len() > MAX_REFERENCE_IMAGES {
            return Err(invalid_input("reference_images", "at most 4 images"));
        }
        let run_id = request.run_id.ok_or_else(|| {
            failed("image generation requires an active run to attach its result to")
        })?;
        let mounts = request.mounts.ok_or_else(|| {
            FirstPartyCapabilityError::new(RuntimeDispatchErrorKind::FilesystemDenied)
        })?;
        let workspace = Workspace {
            filesystem: ScopedFilesystem::with_fixed_view(
                Arc::clone(&request.services.filesystem),
                mounts,
            ),
            scope: &request.scope,
        };

        let mut reference_images = Vec::with_capacity(input.reference_images.len());
        for path in input.reference_images {
            reference_images.push(workspace.read_reference(path).await?);
        }
        let output = self
            .generator
            .generate(ImageGenerationRequest {
                prompt: prompt.to_string(),
                reference_images,
                aspect_ratio: input.aspect_ratio,
                filename: input.filename,
            })
            .await
            .map_err(map_generation_error)?;

        // Check every image before the first write: a call lands all of its
        // images or none.
        let checked = output
            .images
            .iter()
            .take(MAX_GENERATED_IMAGES)
            .map(checked_image)
            .collect::<Result<Vec<_>, _>>()?;
        if checked.is_empty() {
            return Err(map_generation_error(ImageGenerationError::NoImage));
        }
        let mut images = Vec::with_capacity(checked.len());
        for (image, mime_type) in checked {
            let landed = workspace.land(image, mime_type).await?;
            images.push(self.attach(workspace.scope, &run_id, landed).await);
        }
        Ok(FirstPartyCapabilityResult::new(
            json!({ "images": images, "summary": output.summary }),
            ResourceUsage::default(),
        ))
    }
}

impl GenerateImageHandler {
    /// Register a landed image on the run's final reply. An image the reply
    /// cannot carry (over the attachment budget, or the reply is already
    /// sealed) stays in the workspace and is reported as not attached.
    async fn attach(
        &self,
        scope: &ResourceScope,
        run_id: &RunId,
        intent: ReplyAttachmentIntent,
    ) -> Value {
        let registered = match intent.validate() {
            Ok(()) => {
                self.intent_port
                    .register(scope, run_id, intent.clone())
                    .await
            }
            Err(error) => Err(error),
        };
        let mut image = json!({
            "path": intent.path.as_str(),
            "filename": intent.filename,
            "mime_type": intent.mime_type,
            "size_bytes": intent.size_bytes,
            "attached": registered.is_ok(),
        });
        match registered {
            Ok(()) => {
                image["attachment_ref"] =
                    json!(ReplyAttachmentHandle::for_run_path(run_id, &intent.path));
            }
            Err(error) => {
                tracing::debug!(%error, "generated image not attached to the reply");
                image["attachment_note"] = json!(
                    "saved in the workspace but not attached to the reply (attachment limit reached or reply already sent)"
                );
            }
        }
        image
    }
}

impl Workspace<'_> {
    async fn read_reference(
        &self,
        raw: String,
    ) -> Result<ReferenceImage, FirstPartyCapabilityError> {
        let bad = || {
            invalid_input(
                "reference_images",
                "existing PNG, JPEG or WebP files under /workspace of at most 20 MiB each",
            )
        };
        let path = ScopedPath::new(raw).map_err(|error| {
            tracing::debug!(%error, "generate_image reference path rejected");
            bad()
        })?;
        if path
            .as_str()
            .strip_prefix("/workspace/")
            .is_none_or(str::is_empty)
        {
            return Err(bad());
        }
        let stat = self
            .filesystem
            .stat(self.scope, &path)
            .await
            .map_err(map_reference_error)?;
        if stat.file_type != FileType::File || stat.len == 0 || stat.len > MAX_IMAGE_BYTES as u64 {
            return Err(bad());
        }
        let bytes = self
            .filesystem
            .read_bytes_bounded(self.scope, &path, MAX_IMAGE_BYTES)
            .await
            .map_err(map_reference_error)?
            .ok_or_else(bad)?;
        let mime_type = sniff_image(&bytes).ok_or_else(bad)?;
        Ok(ReferenceImage { bytes, mime_type })
    }

    /// Write one checked image under a name no file holds yet and read its
    /// size back.
    async fn land(
        &self,
        image: &GeneratedImage,
        mime_type: &'static str,
    ) -> Result<ReplyAttachmentIntent, FirstPartyCapabilityError> {
        let stem = safe_stem(&image.filename);
        let extension = match mime_type {
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            _ => "png",
        };
        for attempt in 1..=MAX_NAME_ATTEMPTS {
            let filename = if attempt == 1 {
                format!("{stem}.{extension}")
            } else {
                format!("{stem}-{attempt}.{extension}")
            };
            let path =
                ScopedPath::new(format!("{GENERATED_IMAGES_DIR}/{filename}")).map_err(|error| {
                    tracing::debug!(%error, "generated image path rejected");
                    FirstPartyCapabilityError::new(RuntimeDispatchErrorKind::OperationFailed)
                })?;
            match self
                .filesystem
                .put(
                    self.scope,
                    &path,
                    Entry::bytes(image.bytes.clone()),
                    CasExpectation::Absent,
                )
                .await
            {
                Ok(_) => {}
                Err(FilesystemError::VersionMismatch { .. }) => continue,
                Err(error) => return Err(map_filesystem_error(error)),
            }
            let stat = self
                .filesystem
                .stat(self.scope, &path)
                .await
                .map_err(map_filesystem_error)?;
            if stat.file_type != FileType::File || stat.len != image.bytes.len() as u64 {
                return Err(failed(
                    "the generated image could not be verified after saving",
                ));
            }
            return Ok(ReplyAttachmentIntent {
                path,
                filename,
                mime_type: mime_type.to_string(),
                size_bytes: stat.len,
            });
        }
        Err(failed(
            "too many generated images already use this name; pass a different filename",
        ))
    }
}

/// The image's type by its own bytes; whatever the backend claims is ignored.
fn checked_image(
    image: &GeneratedImage,
) -> Result<(&GeneratedImage, &'static str), FirstPartyCapabilityError> {
    if image.bytes.is_empty() || image.bytes.len() > MAX_IMAGE_BYTES {
        return Err(failed(
            "the image backend returned an empty or oversized image",
        ));
    }
    sniff_image(&image.bytes)
        .map(|mime_type| (image, mime_type))
        .ok_or_else(|| {
            failed("the image backend returned a file that is not a PNG, JPEG or WebP image")
        })
}

/// A plain base name from the backend's filename: its extension dropped,
/// anything but letters, digits, `-` and `_` replaced.
fn safe_stem(filename: &str) -> String {
    let name = filename.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = match name.rsplit_once('.') {
        Some((stem, _extension)) if !stem.is_empty() => stem,
        _ => name,
    };
    let stem: String = stem
        .chars()
        .take(MAX_STEM_CHARS)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let stem = stem.trim_matches('-');
    if stem.is_empty() {
        "image".to_string()
    } else {
        stem.to_string()
    }
}

fn map_generation_error(error: ImageGenerationError) -> FirstPartyCapabilityError {
    tracing::debug!(%error, "image generation failed");
    match error {
        ImageGenerationError::InvalidRequest { field, reason } => invalid_input(field, reason),
        other => failed(other.to_string()),
    }
}

fn map_reference_error(error: FilesystemError) -> FirstPartyCapabilityError {
    match error {
        FilesystemError::NotFound { .. } => {
            invalid_input("reference_images", "existing image files under /workspace")
        }
        other => map_filesystem_error(other),
    }
}

fn failed(safe_summary: impl Into<String>) -> FirstPartyCapabilityError {
    FirstPartyCapabilityError::with_safe_summary(
        RuntimeDispatchErrorKind::OperationFailed,
        safe_summary,
    )
}

fn invalid_input(field: &'static str, expected: &'static str) -> FirstPartyCapabilityError {
    FirstPartyCapabilityError::invalid_input_issues(
        "image generation input failed validation",
        vec![
            DispatchInputIssue::new(field, DispatchInputIssueCode::InvalidValue).expected(expected),
        ],
    )
}

#[cfg(test)]
#[path = "image_generation_tests.rs"]
mod tests;
