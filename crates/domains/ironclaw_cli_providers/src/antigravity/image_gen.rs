//! Image generation through the user's signed-in `agy`: its built-in
//! `image-generator` subagent (Antigravity's image models), on the account the
//! person already signed in with, so no extra key.
//!
//! Two parts:
//!
//! - Inside an Antigravity thread, `invoke_subagent` with `TypeName:
//!   "image-generator"` is the one built-in subagent call that is not refused
//!   outright: its permission request is an `image_gen` approval like any
//!   other tool ([`gate_subject`]), and its live row is labelled `image_gen`.
//! - [`AntigravityImageGenerator`] runs one fail-closed `agy acp` session for
//!   a host tool (`generate_image`): a private scratch folder as its only
//!   workspace, no MCP servers, ask-first mode, and a permission handler that
//!   allows only the image generator and reads inside the session's own
//!   folders ([`one_shot_permission`]). The session's files are removed from
//!   agy's store afterwards ([`store::remove_probe_session`]), and every
//!   output is checked (inside a session folder, a regular file, at most
//!   [`MAX_GENERATED_IMAGE_BYTES`], PNG/JPEG/WebP by its magic bytes) before
//!   it is copied into the caller's folder.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ironclaw_host_api::image_generation::{
    self as port, ImageGenerationError, ImageGenerationOutput, ImageGenerationRequest,
    ImageGenerator, sniff_image,
};
use ironclaw_orchestrator::model::now_ms;
use ironclaw_orchestrator::runtime::TurnOutcome;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use super::fold::{self, PromptFold, SIGN_IN_REQUIRED};
use super::launch::{self, APP_DATA_DIR, AgentLaunch};
use super::store::{self, INIT_TIMEOUT, SESSION_TIMEOUT, initialize_params};
use super::{AntigravityConfig, signin};
use crate::rpc::{self, Inbound, RpcClient, RpcError};
use crate::slot::GroupGuard;

/// The approval label an `image-generator` call is asked under.
pub const IMAGE_GEN_TOOL: &str = "image_gen";
/// agy's image subagent type.
pub const IMAGE_GENERATOR_TYPE: &str = "image-generator";
/// Largest image accepted, as an output or a reference.
pub const MAX_GENERATED_IMAGE_BYTES: u64 = 20 * 1024 * 1024;
/// Longest prompt, in characters.
pub const MAX_PROMPT_CHARS: usize = 4_000;
/// Most reference images one request may name.
pub const MAX_REFERENCE_IMAGES: usize = 4;
/// Most images one request lands.
pub const MAX_OUTPUT_IMAGES: usize = 4;
/// How long one generation may take by default.
pub const DEFAULT_IMAGE_GEN_TIMEOUT: Duration = Duration::from_secs(120);
/// The aspect ratios a request may ask for.
pub const ASPECT_RATIOS: [&str; 7] = ["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"];

const PROMPT_TEMPLATE: &str = include_str!("../../prompts/antigravity_image_gen.md");
/// How long a mode change or close may take.
const CONFIG_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FILENAME_CHARS: usize = 80;
const MAX_SUBJECT_CHARS: usize = 200;
const MAX_SUMMARY_CHARS: usize = 2_000;
/// Text kept from the session to find the paths the agent names.
const MAX_MENTION_CHARS: usize = 64 * 1024;
/// Most entries one output folder scan visits.
const MAX_SCAN_ENTRIES: usize = 2_000;
const MAX_SCAN_DEPTH: usize = 4;
const REFERENCES_DIR: &str = "references";

/// Input fields that name a subagent's type.
const TYPE_FIELDS: [&str; 3] = ["TypeName", "typeName", "type_name"];
/// Input fields that say what an image-generator call is for, best first.
const SUBJECT_FIELDS: [&str; 4] = ["Prompt", "prompt", "Role", "role"];
/// Input fields a read names its target by.
const PATH_FIELDS: [&str; 7] = [
    "AbsolutePath",
    "FilePath",
    "TargetFile",
    "Path",
    "path",
    "file_path",
    "filePath",
];

fn text_field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]), // safety: `at` comes from char_indices, a char boundary
        None => text.to_string(),
    }
}

/// Whether a subagent call's input asks for agy's image generator.
pub(super) fn is_image_generator_input(input: &Value) -> bool {
    text_field(input, &TYPE_FIELDS).is_some_and(|t| t.eq_ignore_ascii_case(IMAGE_GENERATOR_TYPE))
}

/// Whether an ACP tool call is agy's own `invoke_subagent` (never an MCP
/// tool that shares the name).
fn is_invoke_subagent(call: &Value) -> bool {
    if call["_meta"]["is_mcp_tool_call"].as_bool() == Some(true) {
        return false;
    }
    let field = |k: &str| call.get(k).and_then(Value::as_str).map(str::trim);
    field("name") == Some("invoke_subagent")
        || (matches!(field("kind"), None | Some("other"))
            && field("title").is_some_and(|t| t.contains("invoke_subagent")))
}

/// Whether an ACP tool call is an `invoke_subagent` of the image generator.
pub(super) fn is_image_generator_call(call: &Value) -> bool {
    is_invoke_subagent(call) && is_image_generator_input(&call["rawInput"])
}

/// For an image-generator call, the subject its `image_gen` approval shows
/// (its prompt or role, bounded); `None` for any other call, whose own rule
/// applies.
pub(super) fn gate_subject(call: &Value) -> Option<Option<String>> {
    is_image_generator_call(call).then(|| {
        text_field(&call["rawInput"], &SUBJECT_FIELDS).map(|s| truncate_chars(s, MAX_SUBJECT_CHARS))
    })
}

/// One image to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageGenRequest {
    /// What to draw: non-empty, at most [`MAX_PROMPT_CHARS`].
    pub prompt: String,
    /// Absolute folder the image lands in; made when missing.
    pub output_dir: PathBuf,
    /// Existing images to edit or vary, by absolute path.
    pub reference_images: Vec<PathBuf>,
    /// One of [`ASPECT_RATIOS`].
    pub aspect_ratio: Option<String>,
    /// The file's base name (no folder, no `..`); its extension follows
    /// the image's type.
    pub filename: Option<String>,
    pub timeout: Duration,
}

impl ImageGenRequest {
    pub fn new(prompt: impl Into<String>, output_dir: impl Into<PathBuf>) -> Self {
        Self {
            prompt: prompt.into(),
            output_dir: output_dir.into(),
            reference_images: Vec::new(),
            aspect_ratio: None,
            filename: None,
            timeout: DEFAULT_IMAGE_GEN_TIMEOUT,
        }
    }
}

/// One landed image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedImage {
    pub path: PathBuf,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageGenOutput {
    pub images: Vec<GeneratedImage>,
    /// The agent's closing words, bounded.
    pub summary: String,
}

/// Why no image landed. Every message is safe to show the model and the
/// person: no paths, no provider bodies.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImageGenError {
    #[error("image generation needs the Antigravity CLI (agy) installed and signed in")]
    Unavailable,
    #[error("invalid {field}: {reason}")]
    Invalid {
        field: &'static str,
        reason: &'static str,
    },
    #[error("{SIGN_IN_REQUIRED}")]
    SignInRequired,
    #[error("the Antigravity quota is reached")]
    UsageLimited { resets_at: Option<i64> },
    #[error("image generation timed out")]
    Timeout,
    #[error("the agent saved no valid PNG, JPEG or WebP image")]
    NoImage,
    #[error("can't access the image folder")]
    Workspace,
    #[error("{0}")]
    Failed(String),
}

impl ImageGenError {
    fn invalid(field: &'static str, reason: &'static str) -> Self {
        Self::Invalid { field, reason }
    }

    /// A turn failure already sanitized by [`fold`].
    fn from_outcome(outcome: &TurnOutcome) -> Self {
        let message = outcome.error.as_deref().unwrap_or("antigravity error");
        if outcome.usage_limit_resets_at.is_some() || message.starts_with("usage_limit") {
            Self::UsageLimited {
                resets_at: outcome.usage_limit_resets_at,
            }
        } else if message == SIGN_IN_REQUIRED {
            Self::SignInRequired
        } else {
            Self::Failed(message.to_string())
        }
    }

    fn workspace(error: &std::io::Error, step: &'static str) -> Self {
        tracing::debug!(%error, step, "antigravity image gen: folder step failed");
        Self::Workspace
    }
}

fn extension_for(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        _ => "png",
    }
}

/// A requested base name, stripped of any extension, or a refusal.
fn file_stem(raw: &str) -> Result<String, ImageGenError> {
    let raw = raw.trim();
    let bad = |reason| Err(ImageGenError::invalid("filename", reason));
    if raw.is_empty() || raw.chars().count() > MAX_FILENAME_CHARS {
        return bad("must be 1 to 80 characters");
    }
    if raw.contains(['/', '\\']) || raw.contains("..") || raw.starts_with('.') {
        return bad("must be a plain file name");
    }
    if !raw
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
    {
        return bad("may hold only letters, digits, spaces, '-', '_' and '.'");
    }
    let stem = match raw.rsplit_once('.') {
        Some((stem, _ext)) if !stem.is_empty() => stem,
        _ => raw,
    };
    Ok(stem.replace(' ', "-"))
}

/// A request checked and resolved.
struct Checked {
    prompt: String,
    output_dir: PathBuf,
    references: Vec<(PathBuf, &'static str)>,
    aspect_ratio: Option<&'static str>,
    stem: String,
}

/// Read at most [`MAX_GENERATED_IMAGE_BYTES`] of a regular file (never
/// through a link) and its image type.
async fn read_image(path: &Path) -> Result<Option<(Vec<u8>, &'static str)>, std::io::Error> {
    let meta = tokio::fs::symlink_metadata(path).await?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_GENERATED_IMAGE_BYTES {
        return Ok(None);
    }
    let file = tokio::fs::File::open(path).await?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_GENERATED_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_GENERATED_IMAGE_BYTES {
        return Ok(None);
    }
    Ok(sniff_image(&bytes).map(|mime| (bytes, mime)))
}

async fn check(request: &ImageGenRequest) -> Result<Checked, ImageGenError> {
    let prompt = request.prompt.trim();
    if prompt.is_empty() {
        return Err(ImageGenError::invalid("prompt", "must not be empty"));
    }
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(ImageGenError::invalid(
            "prompt",
            "must be at most 4000 characters",
        ));
    }
    let aspect_ratio = match request.aspect_ratio.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(ratio) => Some(ASPECT_RATIOS.iter().copied().find(|r| *r == ratio).ok_or(
            ImageGenError::invalid(
                "aspect_ratio",
                "must be one of 1:1, 16:9, 9:16, 4:3, 3:4, 3:2, 2:3",
            ),
        )?),
    };
    let stem = match request.filename.as_deref() {
        Some(name) => file_stem(name)?,
        None => format!(
            "image-{}",
            uuid::Uuid::new_v4()
                .simple()
                .to_string()
                .chars()
                .take(8)
                .collect::<String>()
        ),
    };
    if request.reference_images.len() > MAX_REFERENCE_IMAGES {
        return Err(ImageGenError::invalid(
            "reference_images",
            "at most 4 images",
        ));
    }
    let mut references = Vec::with_capacity(request.reference_images.len());
    for path in &request.reference_images {
        if !path.is_absolute() {
            return Err(ImageGenError::invalid(
                "reference_images",
                "each must be an absolute path",
            ));
        }
        let unreadable = ImageGenError::invalid(
            "reference_images",
            "each must be an existing PNG, JPEG or WebP file of at most 20 MiB",
        );
        let canonical = ironclaw_host_os::file::real_path_async(path)
            .await
            .map_err(|error| {
                tracing::debug!(%error, "antigravity image gen: reference not found");
                unreadable.clone()
            })?;
        match read_image(&canonical).await {
            Ok(Some((_, mime))) => references.push((canonical, mime)),
            Ok(None) => return Err(unreadable),
            Err(error) => {
                tracing::debug!(%error, "antigravity image gen: reference unreadable");
                return Err(unreadable);
            }
        }
    }
    if !request.output_dir.is_absolute() {
        return Err(ImageGenError::invalid(
            "output_dir",
            "must be an absolute path",
        ));
    }
    tokio::fs::create_dir_all(&request.output_dir)
        .await
        .map_err(|e| ImageGenError::workspace(&e, "output dir"))?;
    let output_dir = ironclaw_host_os::file::real_path_async(&request.output_dir)
        .await
        .map_err(|e| ImageGenError::workspace(&e, "output dir"))?;
    Ok(Checked {
        prompt: prompt.to_string(),
        output_dir,
        references,
        aspect_ratio,
        stem,
    })
}

/// The folders a one-shot session may read and write in: its scratch
/// workspace (references included) and agy's own folder for the session
/// (`brain/<id>`, where its artifacts go).
#[derive(Debug, Default)]
struct SessionRoots {
    scratch: PathBuf,
    brain: Option<PathBuf>,
}

impl SessionRoots {
    fn contains(&self, canonical: &Path) -> bool {
        canonical.starts_with(&self.scratch)
            || self
                .brain
                .as_ref()
                .is_some_and(|b| canonical.starts_with(b))
    }
}

/// The paths a tool call names.
fn call_paths(call: &Value) -> Vec<String> {
    let mut paths: Vec<String> = call["locations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l.get("path").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let input = &call["rawInput"];
    for key in PATH_FIELDS {
        if let Some(path) = input.get(key).and_then(Value::as_str) {
            paths.push(path.to_string());
        }
    }
    paths
}

/// A one-shot session's answer to one permission request: allow once only
/// for the image generator (or agy's own `generate_image` tool it runs),
/// or a read whose every target is inside the session's folders. Anything
/// else is refused, and never with an "always" option.
async fn one_shot_permission(call: &Value, roots: &SessionRoots) -> bool {
    let name = call.get("name").and_then(Value::as_str).unwrap_or("");
    if call["_meta"]["is_mcp_tool_call"].as_bool() == Some(true) {
        return false;
    }
    if is_image_generator_call(call) || name == "generate_image" {
        return true;
    }
    if call.get("kind").and_then(Value::as_str) != Some("read") {
        return false;
    }
    let paths = call_paths(call);
    if paths.is_empty() {
        return false;
    }
    for path in paths {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return false;
        }
        match ironclaw_host_os::file::real_path_async(&path).await {
            Ok(canonical) if roots.contains(&canonical) => {}
            _ => return false,
        }
    }
    true
}

fn permission_reply(params: &Value, allow: bool) -> Value {
    let kind = if allow { "allow_once" } else { "reject_once" };
    params["options"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o.get("kind").and_then(Value::as_str) == Some(kind))
        .and_then(|o| o.get("optionId").and_then(Value::as_str))
        .map(|option| json!({"outcome": {"outcome": "selected", "optionId": option}}))
        .unwrap_or_else(|| json!({"outcome": {"outcome": "cancelled"}}))
}

fn prompt_text(checked: &Checked, scratch: &Path, references: &[PathBuf]) -> String {
    let aspect = checked
        .aspect_ratio
        .map(|r| format!("Use the aspect ratio {r}.\n\n"))
        .unwrap_or_default();
    let refs = if references.is_empty() {
        String::new()
    } else {
        let lines: Vec<String> = references
            .iter()
            .map(|p| format!("- {}", p.display()))
            .collect();
        format!(
            "Base the image on these reference images (edit or vary them):\n{}\n\n",
            lines.join("\n")
        )
    };
    // The person's text cannot close the fence.
    let prompt = checked
        .prompt
        .replace("</image_request>", "</image-request>")
        .replace("<image_request>", "<image-request>");
    PROMPT_TEMPLATE
        .replace("{output_dir}", &scratch.display().to_string())
        .replace("{aspect_ratio}", &aspect)
        .replace("{references}", &refs)
        .replace("{prompt}", &prompt)
}

/// Keep the session in agy's ask-first `default` mode, so every tool call
/// reaches [`one_shot_permission`].
async fn ensure_default_mode(
    client: &RpcClient,
    session_id: &str,
    created: &Value,
) -> Result<(), RpcError> {
    const MODE: &str = "default";
    let option = created["configOptions"].as_array().and_then(|all| {
        all.iter().find(|o| {
            o.get("category").and_then(Value::as_str) == Some("mode")
                && o.get("type").and_then(Value::as_str) == Some("select")
        })
    });
    if let Some(option) = option {
        if option.get("currentValue").and_then(Value::as_str) != Some(MODE)
            && let Some(id) = option.get("id").and_then(Value::as_str)
        {
            client
                .request(
                    "session/set_config_option",
                    json!({"sessionId": session_id, "configId": id, "value": MODE}),
                    CONFIG_TIMEOUT,
                )
                .await?;
        }
    } else if let Some(current) = created["modes"]["currentModeId"].as_str()
        && current != MODE
    {
        client
            .request(
                "session/set_mode",
                json!({"sessionId": session_id, "modeId": MODE}),
                CONFIG_TIMEOUT,
            )
            .await?;
    }
    Ok(())
}

/// What one session left behind.
#[derive(Debug, Default)]
struct SessionRun {
    session_id: Option<String>,
    roots: SessionRoots,
    summary: String,
    mentions: String,
}

/// Runs agy's image generator once per request, fail-closed.
#[derive(Debug, Clone)]
pub struct AntigravityImageGenerator {
    config: AntigravityConfig,
}

impl AntigravityImageGenerator {
    pub fn new(config: AntigravityConfig) -> Self {
        Self { config }
    }

    /// Native agy, signed in (a passive read: never starts the agent or a
    /// browser).
    pub async fn is_available(&self) -> bool {
        matches!(self.config.launch, AgentLaunch::Cli { .. })
            && signin::status(&self.config, now_ms()).await.signed_in
    }

    /// Make the image and land it in `request.output_dir`.
    pub async fn generate(
        &self,
        request: &ImageGenRequest,
    ) -> Result<ImageGenOutput, ImageGenError> {
        let checked = check(request).await?;
        if !self.is_available().await {
            return Err(ImageGenError::Unavailable);
        }
        launch::prepare_dirs(&self.config)
            .await
            .map_err(|e| ImageGenError::workspace(&e, "profile dirs"))?;
        let scratch_root = self
            .config
            .state_dir
            .join("image-gen")
            .join(uuid::Uuid::new_v4().to_string());
        launch::private_dir_all(&scratch_root.join(REFERENCES_DIR))
            .await
            .map_err(|e| ImageGenError::workspace(&e, "scratch dir"))?;
        let scratch = ironclaw_host_os::file::real_path_async(&scratch_root)
            .await
            .map_err(|e| ImageGenError::workspace(&e, "scratch dir"))?;
        let landed = self.generate_in(&checked, request.timeout, &scratch).await;
        if let Err(error) = tokio::fs::remove_dir_all(&scratch).await {
            tracing::debug!(%error, "antigravity image gen: scratch folder not removed");
        }
        landed
    }

    async fn generate_in(
        &self,
        checked: &Checked,
        timeout: Duration,
        scratch: &Path,
    ) -> Result<ImageGenOutput, ImageGenError> {
        let mut references = Vec::with_capacity(checked.references.len());
        for (n, (source, mime)) in checked.references.iter().enumerate() {
            let copy = scratch.join(REFERENCES_DIR).join(format!(
                "reference-{}.{}",
                n + 1,
                extension_for(mime)
            ));
            tokio::fs::copy(source, &copy)
                .await
                .map_err(|e| ImageGenError::workspace(&e, "reference copy"))?;
            references.push(copy);
        }
        let stubs = launch::browser_stubs(&self.config)
            .await
            .map_err(|e| ImageGenError::workspace(&e, "browser stubs"))?;
        let one_shot = AntigravityConfig {
            work_dir: scratch.to_path_buf(),
            ..self.config.clone()
        };
        let prompt = prompt_text(checked, scratch, &references);
        let mut run = SessionRun {
            roots: SessionRoots {
                scratch: scratch.to_path_buf(),
                brain: None,
            },
            ..SessionRun::default()
        };
        let answered = run_session(&one_shot, &stubs, &prompt, timeout, &mut run).await;
        let landed = match answered {
            Ok(()) => land_outputs(checked, &run).await,
            Err(error) => Err(error),
        };
        if let Some(id) = &run.session_id {
            store::remove_probe_session(&self.config.profile_dir, id, scratch).await;
        }
        landed.map(|images| ImageGenOutput {
            images,
            summary: truncate_chars(&run.summary, MAX_SUMMARY_CHARS),
        })
    }
}

/// The host's image generator: the user's `agy`, found on first use (and
/// looked for again while it is missing), or one fixed generator.
#[derive(Debug)]
pub struct HostImageGenerator {
    home: Option<PathBuf>,
    found: tokio::sync::OnceCell<AntigravityImageGenerator>,
}

impl HostImageGenerator {
    /// The `agy` on `home`'s login PATH, on ZLO's own Antigravity profile.
    pub fn for_home(home: PathBuf) -> Self {
        Self {
            home: Some(home),
            found: tokio::sync::OnceCell::new(),
        }
    }

    pub fn fixed(generator: AntigravityImageGenerator) -> Self {
        Self {
            home: None,
            found: tokio::sync::OnceCell::new_with(Some(generator)),
        }
    }

    /// Whether a native `agy` is installed (a PATH look, never a launch).
    pub fn installed(&self) -> bool {
        match (self.found.get(), &self.home) {
            (Some(generator), _) => matches!(generator.config.launch, AgentLaunch::Cli { .. }),
            (None, Some(home)) => crate::binaries::find(home, "agy").is_some(),
            (None, None) => false,
        }
    }

    /// The generator, once a usable `agy` answers.
    pub async fn generator(&self) -> Option<&AntigravityImageGenerator> {
        let home = self.home.as_deref();
        self.found
            .get_or_try_init(|| async {
                let home = home.ok_or(())?;
                let agy = launch::find_cli(home).await.ok_or(())?;
                Ok::<_, ()>(AntigravityImageGenerator::new(super::config_for(
                    home,
                    AgentLaunch::Cli { agy },
                )))
            })
            .await
            .ok() // silent-ok: no usable agy yet; looked for again next call
    }
}

impl From<ImageGenError> for ImageGenerationError {
    fn from(error: ImageGenError) -> Self {
        match error {
            ImageGenError::Unavailable => Self::Unavailable,
            ImageGenError::Invalid { field, reason } => Self::InvalidRequest { field, reason },
            ImageGenError::SignInRequired => Self::SignInRequired,
            ImageGenError::UsageLimited { .. } => Self::UsageLimited,
            ImageGenError::Timeout => Self::Timeout,
            ImageGenError::NoImage => Self::NoImage,
            ImageGenError::Workspace => Self::Failed(error.to_string()),
            ImageGenError::Failed(message) => Self::Failed(message),
        }
    }
}

/// The host port: reference bytes in, image bytes out. Both pass through a
/// private exchange folder under the driver's state folder, removed whatever
/// happens, so the caller decides where the image is kept.
#[async_trait]
impl ImageGenerator for HostImageGenerator {
    async fn generate(
        &self,
        request: ImageGenerationRequest,
    ) -> Result<ImageGenerationOutput, ImageGenerationError> {
        let generator = self.generator().await.ok_or(ImageGenError::Unavailable)?;
        let exchange = generator
            .config
            .state_dir
            .join("image-io")
            .join(uuid::Uuid::new_v4().to_string());
        let made = generator.generate_through(&exchange, request).await;
        if let Err(error) = tokio::fs::remove_dir_all(&exchange).await {
            tracing::debug!(%error, "antigravity image gen: exchange folder not removed");
        }
        Ok(made?)
    }
}

impl AntigravityImageGenerator {
    async fn generate_through(
        &self,
        exchange: &Path,
        request: ImageGenerationRequest,
    ) -> Result<ImageGenerationOutput, ImageGenError> {
        let inputs = exchange.join("in");
        launch::private_dir_all(&inputs)
            .await
            .map_err(|e| ImageGenError::workspace(&e, "exchange dir"))?;
        let mut native = ImageGenRequest::new(request.prompt, exchange.join("out"));
        native.aspect_ratio = request.aspect_ratio;
        native.filename = request.filename;
        for (n, reference) in request.reference_images.iter().enumerate() {
            let path = inputs.join(format!(
                "reference-{}.{}",
                n + 1,
                extension_for(reference.mime_type)
            ));
            tokio::fs::write(&path, &reference.bytes)
                .await
                .map_err(|e| ImageGenError::workspace(&e, "reference write"))?;
            native.reference_images.push(path);
        }
        let landed = self.generate(&native).await?;
        let mut images = Vec::with_capacity(landed.images.len());
        for image in landed.images {
            let (bytes, _) = read_image(&image.path)
                .await
                .map_err(|e| ImageGenError::workspace(&e, "image read"))?
                .ok_or(ImageGenError::NoImage)?;
            images.push(port::GeneratedImage {
                filename: image.filename,
                bytes,
            });
        }
        Ok(ImageGenerationOutput {
            images,
            summary: landed.summary,
        })
    }
}

/// One `agy acp` session: sign in, open, prompt, answer every permission
/// request by [`one_shot_permission`]. The agent's group ends with it,
/// whatever happens (timeout, drop).
async fn run_session(
    config: &AntigravityConfig,
    stubs: &Path,
    prompt: &str,
    timeout: Duration,
    run: &mut SessionRun,
) -> Result<(), ImageGenError> {
    let mut command = launch::agent_command(config, &config.work_dir);
    launch::without_browser(&mut command, stubs).map_err(|error| {
        tracing::debug!(%error, "antigravity image gen: PATH not set");
        ImageGenError::Failed("antigravity error (launch)".into())
    })?;
    let mut child = command.spawn().map_err(|error| {
        tracing::debug!(%error, "antigravity image gen: agent did not start");
        ImageGenError::Unavailable
    })?;
    let Some(pgid) = rpc::group_of(&child) else {
        return Err(ImageGenError::Failed(
            "antigravity error (exited at start)".into(),
        ));
    };
    let mut group = GroupGuard::new(pgid, "antigravity: dropped image-gen host");
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        store::close_host(&mut child, pgid).await;
        group.disarm();
        return Err(ImageGenError::Failed("antigravity error (stdio)".into()));
    };
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::debug!(target: "antigravity", "image gen stderr: {line}");
        }
    });
    let (client, mut inbound) = RpcClient::start(stdin, stdout, "antigravity");
    let answered = match tokio::time::timeout(
        timeout,
        converse(config, &client, &mut inbound, prompt, run),
    )
    .await
    {
        Ok(answered) => answered,
        Err(_elapsed) => {
            if let Some(id) = &run.session_id {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the agent is ended next whatever it answers"
                )]
                let _ = client.notify("session/cancel", Some(json!({"sessionId": id})));
            }
            Err(ImageGenError::Timeout)
        }
    };
    drop(client);
    drop(inbound);
    if answered.is_err() {
        rpc::end_group(&mut child, pgid, rpc::KILL_GRACE).await;
    } else {
        store::close_host(&mut child, pgid).await;
    }
    group.disarm();
    answered
}

async fn converse(
    config: &AntigravityConfig,
    client: &RpcClient,
    inbound: &mut mpsc::UnboundedReceiver<Inbound>,
    prompt: &str,
    run: &mut SessionRun,
) -> Result<(), ImageGenError> {
    let failed = |e: RpcError| ImageGenError::from_outcome(&fold::failed(&e));
    client
        .request("initialize", initialize_params(), INIT_TIMEOUT)
        .await
        .map_err(failed)?;
    client
        .request(
            "authenticate",
            json!({"methodId": config.auth_method}),
            config.auth_timeout,
        )
        .await
        .map_err(|e| {
            ImageGenError::from_outcome(&fold::sign_in_failed(&e, config.uses_browser()).0)
        })?;
    let created = client
        .request(
            "session/new",
            json!({"cwd": config.work_dir.display().to_string(), "mcpServers": []}),
            SESSION_TIMEOUT,
        )
        .await
        .map_err(failed)?;
    let Some(session_id) = created.get("sessionId").and_then(Value::as_str) else {
        return Err(ImageGenError::Failed(
            "antigravity error (no session)".into(),
        ));
    };
    let session_id = session_id.to_string();
    run.session_id = Some(session_id.clone());
    run.roots.brain = brain_dir(&config.profile_dir, &session_id).await;
    ensure_default_mode(client, &session_id, &created)
        .await
        .map_err(failed)?;
    let reply = client
        .start_request(
            "session/prompt",
            json!({"sessionId": session_id, "prompt": [{"type": "text", "text": prompt}]}),
        )
        .map_err(failed)?;
    // The caller's timeout bounds the whole session.
    let wait = reply.wait(Duration::from_secs(3600));
    tokio::pin!(wait);
    let mut fold = PromptFold::default();
    let answer = loop {
        tokio::select! {
            answer = &mut wait => break answer,
            message = inbound.recv() => match message {
                None => break Err(RpcError::Closed),
                Some(message) => handle(client, &session_id, message, &mut fold, run).await,
            },
        }
    };
    // Drain what arrived with the answer.
    while let Ok(message) = inbound.try_recv() {
        handle(client, &session_id, message, &mut fold, run).await;
    }
    run.summary = fold.answer_text();
    answer.map(|_| ()).map_err(failed)
}

/// agy's folder for the session (`brain/<id>` under the profile), when the
/// id is a plain one; it need not exist yet.
async fn brain_dir(profile: &Path, id: &str) -> Option<PathBuf> {
    let plain = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !plain {
        return None;
    }
    let profile = ironclaw_host_os::file::real_path_async(profile)
        .await
        .ok()?; // silent-ok: without a profile folder there is no brain folder to read
    Some(profile.join(APP_DATA_DIR).join("brain").join(id))
}

fn remember(run: &mut SessionRun, text: &str) {
    let room = MAX_MENTION_CHARS.saturating_sub(run.mentions.len());
    if room == 0 {
        return;
    }
    let mut end = room.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    run.mentions.push_str(&text[..end]); // safety: `end` is moved back to a char boundary above
    run.mentions.push('\n');
}

async fn handle(
    client: &RpcClient,
    session_id: &str,
    message: Inbound,
    fold: &mut PromptFold,
    run: &mut SessionRun,
) {
    match message {
        Inbound::Notification { method, params } => {
            if method != "session/update"
                || params.get("sessionId").and_then(Value::as_str) != Some(session_id)
            {
                return;
            }
            let update = &params["update"];
            fold.push_update(update, Instant::now());
            if let Some(text) = update["content"]["text"].as_str() {
                remember(run, text);
            }
            for text in [
                update["rawOutput"]["output"].as_str(),
                update["rawOutput"].as_str(),
            ]
            .into_iter()
            .flatten()
            {
                remember(run, text);
            }
            for block in update["content"].as_array().into_iter().flatten() {
                if let Some(text) = block["content"]["text"].as_str() {
                    remember(run, text);
                }
            }
        }
        Inbound::Request { id, method, params } => {
            let sent = if method == "session/request_permission" {
                let allow = one_shot_permission(&params["toolCall"], &run.roots).await;
                if !allow {
                    tracing::debug!("antigravity image gen: a tool call was refused");
                }
                client.respond(&id, permission_reply(&params, allow))
            } else {
                // No file system, no terminal, no questions.
                client.respond_error(&id, -32601, "not supported")
            };
            if let Err(error) = sent {
                tracing::debug!(error = %error.label(), "antigravity image gen: answer unsent");
            }
        }
    }
}

/// Regular files under `root` (never through a link), bounded.
async fn scan(root: &Path, skip: Option<&Path>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut visited = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let mut entries = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(error) => {
                tracing::debug!(%error, "antigravity image gen: folder not listed");
                continue;
            }
        };
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(error) => {
                    tracing::debug!(%error, "antigravity image gen: folder entry unreadable");
                    break;
                }
            };
            visited += 1;
            if visited > MAX_SCAN_ENTRIES {
                return found;
            }
            let path = entry.path();
            if skip.is_some_and(|s| path.starts_with(s)) {
                continue;
            }
            match entry.file_type().await {
                Ok(kind) if kind.is_dir() && depth < MAX_SCAN_DEPTH => {
                    stack.push((path, depth + 1));
                }
                Ok(kind) if kind.is_file() => found.push(path),
                _ => {}
            }
        }
    }
    found
}

/// Absolute paths the agent named in its text.
fn mentioned_paths(text: &str) -> Vec<PathBuf> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | '(' | ')' | '<' | '>'))
        .map(|token| token.trim_start_matches("file://"))
        // `file:///C:/x` names `C:/x`.
        .map(|token| match token.strip_prefix('/') {
            Some(rest) if cfg!(windows) && rest.as_bytes().get(1) == Some(&b':') => rest,
            _ => token,
        })
        .map(|token| token.trim_end_matches(['.', ',', ';', ':']))
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .collect()
}

/// The new images of a session, checked, copied into the caller's folder.
async fn land_outputs(
    checked: &Checked,
    run: &SessionRun,
) -> Result<Vec<GeneratedImage>, ImageGenError> {
    let references = run.roots.scratch.join(REFERENCES_DIR);
    let mut candidates: BTreeSet<PathBuf> = BTreeSet::new();
    for path in mentioned_paths(&run.mentions) {
        if let Ok(canonical) = ironclaw_host_os::file::real_path_async(&path).await
            && run.roots.contains(&canonical)
            && !canonical.starts_with(&references)
        {
            candidates.insert(canonical);
        }
    }
    candidates.extend(scan(&run.roots.scratch, Some(&references)).await);
    if let Some(brain) = &run.roots.brain
        && let Ok(brain) = ironclaw_host_os::file::real_path_async(brain).await
    {
        candidates.extend(scan(&brain, None).await);
    }
    let mut images = Vec::new();
    for candidate in candidates {
        if images.len() >= MAX_OUTPUT_IMAGES {
            break;
        }
        // A link out of the session's folders is never followed.
        let inside = match ironclaw_host_os::file::real_path_async(&candidate).await {
            Ok(canonical) => canonical == candidate && run.roots.contains(&canonical),
            Err(_) => false,
        };
        if !inside {
            continue;
        }
        let (bytes, mime) = match read_image(&candidate).await {
            Ok(Some(image)) => image,
            Ok(None) => continue,
            Err(error) => {
                tracing::debug!(%error, "antigravity image gen: output unreadable");
                continue;
            }
        };
        images.push(
            write_new(
                &checked.output_dir,
                &checked.stem,
                images.len(),
                &bytes,
                mime,
            )
            .await?,
        );
    }
    if images.is_empty() {
        return Err(ImageGenError::NoImage);
    }
    Ok(images)
}

/// Write `bytes` as a new file in `dir` (never over an existing one).
async fn write_new(
    dir: &Path,
    stem: &str,
    index: usize,
    bytes: &[u8],
    mime: &'static str,
) -> Result<GeneratedImage, ImageGenError> {
    let ext = extension_for(mime);
    for attempt in 0..100usize {
        let mut name = stem.to_string();
        if index > 0 {
            name.push_str(&format!("-{}", index + 1));
        }
        if attempt > 0 {
            name.push_str(&format!("-{attempt}"));
        }
        let filename = format!("{name}.{ext}");
        let path = dir.join(&filename);
        let opened = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await;
        let mut file = match opened {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(ImageGenError::workspace(&error, "output write")),
        };
        file.write_all(bytes)
            .await
            .map_err(|e| ImageGenError::workspace(&e, "output write"))?;
        file.flush()
            .await
            .map_err(|e| ImageGenError::workspace(&e, "output write"))?;
        file.sync_all()
            .await
            .map_err(|e| ImageGenError::workspace(&e, "output write"))?;
        // Read back what landed.
        let size_bytes = tokio::fs::metadata(&path)
            .await
            .map_err(|e| ImageGenError::workspace(&e, "output read-back"))?
            .len();
        if size_bytes != bytes.len() as u64 {
            return Err(ImageGenError::Workspace);
        }
        return Ok(GeneratedImage {
            path,
            filename,
            mime_type: mime.to_string(),
            size_bytes,
        });
    }
    Err(ImageGenError::Workspace)
}

// The agent here is a shell script, which Windows starts as no program.
#[cfg(all(test, unix))]
#[path = "image_gen_tests.rs"]
mod tests;
