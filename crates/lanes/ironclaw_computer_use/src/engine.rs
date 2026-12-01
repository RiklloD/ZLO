//! One computer-use engine package (`zlo.computer_use_engine.v1`, see
//! `ENGINE_PACKAGE.md`): its manifest read and checked, its tool catalog,
//! its guidance, and how to start it. Nothing about a particular engine is
//! compiled in; everything comes from the package on disk.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use ironclaw_product_contracts::computer_use::{
    ComputerUseEngineBinding, ComputerUseToolEffect, ComputerUseToolSpec,
};
use serde::{Deserialize, Serialize};

/// The manifest at a package's root.
pub(crate) const MANIFEST_FILE: &str = "zlo-engine.json";
const SCHEMA: &str = "zlo.computer_use_engine.v1";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_CATALOG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_GUIDANCE_BYTES: u64 = 64 * 1024;
const MAX_POINTER_CHARS: usize = 300;
const MAX_TOOLS: usize = 128;

/// An engine's id (`open-computer-use`, `cua-driver`): `[a-z0-9-]`, at most
/// 48 characters, starting with a letter.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct EngineId(String);

impl EngineId {
    fn validate(raw: &str) -> Result<(), EngineError> {
        let ok = !raw.is_empty()
            && raw.len() <= 48
            && raw.starts_with(|c: char| c.is_ascii_lowercase())
            && raw
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if ok {
            Ok(())
        } else {
            Err(EngineError::new(format!("invalid engine id {raw:?}")))
        }
    }

    pub fn new(raw: impl Into<String>) -> Result<Self, EngineError> {
        let raw = raw.into();
        Self::validate(&raw)?;
        Ok(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for EngineId {
    type Error = EngineError;
    fn try_from(value: String) -> Result<Self, EngineError> {
        Self::new(value)
    }
}

impl std::fmt::Display for EngineId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Operating system and CPU an engine package is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum EnginePlatform {
    #[serde(rename = "macos-arm64")]
    MacosArm64,
    #[serde(rename = "macos-x86_64")]
    MacosX86_64,
    #[serde(rename = "linux-x86_64")]
    LinuxX86_64,
    #[serde(rename = "linux-arm64")]
    LinuxArm64,
    #[serde(rename = "windows-x86_64")]
    WindowsX86_64,
    #[serde(rename = "windows-arm64")]
    WindowsArm64,
}

impl EnginePlatform {
    /// The platform this backend runs on, when engines exist for it.
    pub fn current() -> Option<Self> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => Some(Self::MacosArm64),
            ("macos", "x86_64") => Some(Self::MacosX86_64),
            ("linux", "x86_64") => Some(Self::LinuxX86_64),
            ("linux", "aarch64") => Some(Self::LinuxArm64),
            ("windows", "x86_64") => Some(Self::WindowsX86_64),
            ("windows", "aarch64") => Some(Self::WindowsArm64),
            _ => None,
        }
    }

    pub fn is_macos(self) -> bool {
        matches!(self, Self::MacosArm64 | Self::MacosX86_64)
    }
}

/// How the host reads the app, window and element labels out of an
/// engine's results for the live view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResultDialect {
    /// Open Computer Use's state headers and indexed accessibility tree, its
    /// `get_app_state` / `list_apps` tools and its turn-ended notification.
    OpenComputerUse,
    /// Screenshots only.
    #[default]
    Generic,
}

/// A package refused, in words for the debug log (never shown verbatim).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("computer-use engine package refused: {reason}")]
pub struct EngineError {
    reason: String,
}

impl EngineError {
    pub(crate) fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    engine: EngineId,
    name: String,
    version: String,
    platform: EnginePlatform,
    launch: Launch,
    #[serde(default)]
    macos_app: Option<String>,
    catalog: String,
    guidance: String,
    pointer: String,
    #[serde(default)]
    result_dialect: ResultDialect,
    #[serde(default)]
    session_env: SessionEnvNames,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Launch {
    executable: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionEnvNames {
    #[serde(default)]
    pub(crate) cursor_observation_file: Option<String>,
    #[serde(default)]
    pub(crate) action_screenshots: Option<String>,
}

/// The catalog's `tools`, each read with its MCP `annotations`. Its
/// `instructions` (the server's own) are not read: the package's guidance is
/// what ZLO hands on.
#[derive(Deserialize)]
struct Catalog {
    tools: Vec<CatalogTool>,
}

#[derive(Deserialize)]
struct CatalogTool {
    #[serde(flatten)]
    spec: ComputerUseToolSpec,
    #[serde(default)]
    annotations: Option<serde_json::Value>,
}

/// Tools an engine marks read-only that ZLO still asks about: what they read
/// is not on the screen the person sees, and can hold secrets.
///
/// - `clipboard_read`: the clipboard holds passwords, one-time codes and
///   tokens copied minutes ago from another app.
/// - `get_browser_state`: a browser tab's DOM, which carries form values
///   (password fields included), hidden inputs and off-screen content.
pub(crate) const READS_NEEDING_APPROVAL: [&str; 2] = ["clipboard_read", "get_browser_state"];

/// A tool's effect as the host decides it: `Read` only for a tool whose
/// catalog entry says `annotations.readOnlyHint: true` (a JSON `true`, not
/// a string) and which is not on [`READS_NEEDING_APPROVAL`]. Anything
/// unmarked, malformed or denied is `Act`: it asks.
fn tool_effect(name: &str, annotations: Option<&serde_json::Value>) -> ComputerUseToolEffect {
    let marked_read = annotations
        .and_then(|annotations| annotations.get("readOnlyHint"))
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    if marked_read && !READS_NEEDING_APPROVAL.contains(&name) {
        ComputerUseToolEffect::Read
    } else {
        ComputerUseToolEffect::Act
    }
}

/// An engine package, read and checked. Immutable; a host swaps the whole
/// value when the person installs or switches engines.
#[derive(Debug)]
pub struct Engine {
    pub(crate) id: EngineId,
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) root: PathBuf,
    pub(crate) executable: PathBuf,
    pub(crate) args: Vec<String>,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) macos_app: Option<PathBuf>,
    pub(crate) tools: Arc<[ComputerUseToolSpec]>,
    pub(crate) guidance: String,
    pub(crate) pointer: String,
    pub(crate) dialect: ResultDialect,
    pub(crate) session_env: SessionEnvNames,
    /// The plugin generation folder it was installed as, if it was.
    pub(crate) generation: Option<String>,
    /// Held while the engine is in use, so no sweep deletes its folder.
    pub(crate) lease: Option<crate::plugin::EngineLease>,
}

impl Engine {
    /// Read the package at `root`. `expect` is the engine the caller asked
    /// for (a package for another one is refused); `platform` the platform
    /// it must be built for.
    pub fn load(
        root: &Path,
        expect: Option<&EngineId>,
        platform: EnginePlatform,
    ) -> Result<Self, EngineError> {
        let root = std::fs::canonicalize(root)
            .map_err(|error| EngineError::new(format!("package folder unreadable: {error}")))?;
        let manifest: Manifest = serde_json::from_slice(&read_bounded(
            &root.join(MANIFEST_FILE),
            MAX_MANIFEST_BYTES,
        )?)
        .map_err(|error| EngineError::new(format!("manifest: {error}")))?;
        if manifest.schema != SCHEMA {
            return Err(EngineError::new(format!(
                "manifest schema {:?}",
                manifest.schema
            )));
        }
        if let Some(expect) = expect
            && *expect != manifest.engine
        {
            return Err(EngineError::new(format!(
                "package is for engine {}, not {expect}",
                manifest.engine
            )));
        }
        if manifest.platform != platform {
            return Err(EngineError::new("package is built for another platform"));
        }
        let text = |value: &str, what: &str, max: usize| {
            let ok = !value.trim().is_empty()
                && value.chars().count() <= max
                && !value.chars().any(char::is_control);
            ok.then_some(())
                .ok_or_else(|| EngineError::new(format!("{what} is empty, too long or not text")))
        };
        text(&manifest.name, "name", 80)?;
        text(&manifest.version, "version", 64)?;
        text(&manifest.pointer, "pointer", MAX_POINTER_CHARS)?;
        let executable = inside(&root, &manifest.launch.executable)?;
        if !is_regular_file(&executable) {
            return Err(EngineError::new("launch.executable is not a file"));
        }
        let macos_app = manifest
            .macos_app
            .as_deref()
            .map(|app| inside(&root, app))
            .transpose()?;
        for arg in &manifest.launch.args {
            if arg.len() > 512 || arg.contains('\0') {
                return Err(EngineError::new("launch.args holds an invalid argument"));
            }
        }
        let mut env = Vec::new();
        for (name, value) in &manifest.launch.env {
            env_name(name)?;
            if value.len() > 4096 || value.contains('\0') {
                return Err(EngineError::new(format!("launch.env {name} is invalid")));
            }
            env.push((name.clone(), value.clone()));
        }
        for name in [
            &manifest.session_env.cursor_observation_file,
            &manifest.session_env.action_screenshots,
        ]
        .into_iter()
        .flatten()
        {
            env_name(name)?;
        }
        let catalog: Catalog = serde_json::from_slice(&read_bounded(
            &inside(&root, &manifest.catalog)?,
            MAX_CATALOG_BYTES,
        )?)
        .map_err(|error| EngineError::new(format!("catalog: {error}")))?;
        let tools: Vec<ComputerUseToolSpec> = catalog
            .tools
            .into_iter()
            .map(|entry| {
                let mut tool = entry.spec;
                tool.effect = tool_effect(&tool.name, entry.annotations.as_ref());
                tool.engine = Some(manifest.engine.to_string());
                tool
            })
            .collect();
        check_tools(&tools)?;
        let guidance = String::from_utf8(read_bounded(
            &inside(&root, &manifest.guidance)?,
            MAX_GUIDANCE_BYTES,
        )?)
        .map_err(|_not_utf8| EngineError::new("guidance is not UTF-8"))?;
        if guidance.trim().is_empty() {
            return Err(EngineError::new("guidance is empty"));
        }
        Ok(Self {
            id: manifest.engine,
            name: manifest.name,
            version: manifest.version,
            root,
            executable,
            args: manifest.launch.args,
            env,
            macos_app,
            tools: tools.into(),
            guidance: guidance.trim().to_string(),
            pointer: manifest.pointer.trim().to_string(),
            dialect: manifest.result_dialect,
            session_env: manifest.session_env,
            generation: None,
            lease: None,
        })
    }

    pub fn id(&self) -> &EngineId {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// The program the host starts.
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    pub fn tools(&self) -> &Arc<[ComputerUseToolSpec]> {
        &self.tools
    }

    pub(crate) fn tool(&self, name: &str) -> Option<&ComputerUseToolSpec> {
        self.tools.iter().find(|tool| tool.name == name)
    }

    /// The sentence the system prompt carries while this engine is on.
    pub fn pointer(&self) -> &str {
        &self.pointer
    }

    /// The usage guide handed to the agent with a session's first result.
    pub fn guidance(&self) -> &str {
        &self.guidance
    }

    /// `expected` names this engine (and, when it names a build, this very
    /// install of it).
    pub(crate) fn answers_to(&self, expected: &ComputerUseEngineBinding) -> bool {
        expected.engine == self.id.as_str()
            && expected
                .generation
                .as_deref()
                .is_none_or(|generation| self.generation.as_deref() == Some(generation))
    }

    pub(crate) fn speaks_open_computer_use(&self) -> bool {
        self.dialect == ResultDialect::OpenComputerUse
    }
}

/// `relative` (forward slashes, no `..`, not absolute) under `root`, and
/// still under it once links are resolved.
fn inside(root: &Path, relative: &str) -> Result<PathBuf, EngineError> {
    let bad = || EngineError::new(format!("path {relative:?} leaves the package"));
    if relative.is_empty() || relative.contains('\\') || relative.contains('\0') {
        return Err(bad());
    }
    let path = Path::new(relative);
    if !path
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(bad());
    }
    let joined = root.join(path);
    let real = std::fs::canonicalize(&joined)
        .map_err(|error| EngineError::new(format!("{relative:?} is missing: {error}")))?;
    if !real.starts_with(root) {
        return Err(bad());
    }
    Ok(real)
}

fn is_regular_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

fn read_bounded(path: &Path, max: u64) -> Result<Vec<u8>, EngineError> {
    let file = std::fs::File::open(path)
        .map_err(|error| EngineError::new(format!("{} unreadable: {error}", display_name(path))))?;
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| EngineError::new(format!("{} unreadable: {error}", display_name(path))))?;
    if bytes.len() as u64 > max {
        return Err(EngineError::new(format!(
            "{} is too large",
            display_name(path)
        )));
    }
    Ok(bytes)
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || "file".to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn env_name(name: &str) -> Result<(), EngineError> {
    let ok = !name.is_empty()
        && name.len() <= 128
        && name.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    ok.then_some(())
        .ok_or_else(|| EngineError::new(format!("invalid environment variable name {name:?}")))
}

/// Tool names are what the model calls (`computer_use_<name>`): lowercase
/// letters, digits and `_`, unique, and a bounded set.
fn check_tools(tools: &[ComputerUseToolSpec]) -> Result<(), EngineError> {
    if tools.is_empty() || tools.len() > MAX_TOOLS {
        return Err(EngineError::new("catalog has no tools or too many"));
    }
    let mut seen = HashSet::new();
    for tool in tools {
        let name = tool.name.as_str();
        let ok = !name.is_empty()
            && name.len() <= 48
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !ok || !seen.insert(name) {
            return Err(EngineError::new(format!("catalog tool name {name:?}")));
        }
        if !tool.input_schema.is_object() {
            return Err(EngineError::new(format!(
                "catalog tool {name} has no schema"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
