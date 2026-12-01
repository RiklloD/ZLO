//! Host-owned configuration: timeouts, bounds, the live view, the trace, and
//! where the engine comes from. The engine itself is a package
//! (`crate::engine`): the one bundled inside ZLO.app next to the backend, the
//! one `COMPUTER_USE_ENGINE_DIR` names (development), or the one the Computer
//! Use plugin installed in the ZLO data folder. `COMPUTER_USE_ENABLED=false`
//! turns computer use off. Nothing about the engine comes from a tool call.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::engine::{Engine, EnginePlatform};
use crate::error::ComputerUseError;

/// Host environment variables the engine process inherits. Everything else
/// is scrubbed.
pub(crate) const INHERITED_ENV: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "PATH",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    // Linux desktops: where the display and the accessibility bus are.
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "DBUS_SESSION_BUS_ADDRESS",
    // Windows: what any process needs to start.
    "SystemRoot",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
];

/// The engine package bundled by `tools/ironclaw_rune/bundle.sh`, relative to
/// the backend executable (`ZLO.app/Contents/MacOS/zlo-backend`).
const BUNDLED_ENGINE_DIR: &str = "../Helpers/computer-use-engine";

#[derive(Debug, Clone)]
pub struct ComputerUseConfig {
    pub start_timeout: Duration,
    pub call_timeout: Duration,
    /// A session unused this long loses its process (it restarts on next use).
    pub idle_reap: Duration,
    /// A session warmed ahead of a call (an approval, a CLI run) that never
    /// made one is reaped after this instead, so a denied approval or an
    /// unused CLI run does not hold a process and a session slot for long.
    pub warm_idle_reap: Duration,
    /// After Stop, new actions on that thread are refused this long.
    pub stop_hold: Duration,
    /// Largest JSON-RPC line read from the engine (screenshots are inline).
    pub max_message_bytes: usize,
    /// Largest base64 screenshot kept as a session frame.
    pub max_frame_bytes: usize,
    pub max_sessions: usize,
    /// Screen-share the windows the agent drives to a viewer (on by default).
    pub live_preview: bool,
    /// One JSON line per tool call (tool, ok, code, seconds; never arguments).
    pub trace_path: Option<PathBuf>,
    /// The ZLO data folder, as resolved by the host's boot configuration
    /// (with the legacy-folder migration applied) and passed in by
    /// composition — the lane never derives it from the environment. Window
    /// captures (screenshots), each session's native-cursor observation file
    /// and the Computer Use plugin's engines live under it. `None` (the
    /// default) turns window capture, cursor following and the plugin off.
    pub zlo_home: Option<PathBuf>,
}

impl Default for ComputerUseConfig {
    fn default() -> Self {
        Self {
            live_preview: true,
            trace_path: None,
            zlo_home: None,
            start_timeout: Duration::from_secs(20),
            call_timeout: Duration::from_secs(90),
            idle_reap: Duration::from_secs(15 * 60),
            warm_idle_reap: Duration::from_secs(2 * 60),
            stop_hold: Duration::from_secs(15),
            max_message_bytes: 32 * 1024 * 1024,
            max_frame_bytes: 16 * 1024 * 1024,
            max_sessions: 4,
        }
    }
}

impl ComputerUseConfig {
    /// Root the private capture and cursor directories, and the plugin's
    /// engines, at the host-resolved ZLO home.
    pub fn with_zlo_home(mut self, zlo_home: PathBuf) -> Self {
        self.zlo_home = Some(zlo_home);
        self
    }

    /// The host settings from the environment.
    pub fn from_env() -> Result<Self, ComputerUseError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub(crate) fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ComputerUseError> {
        let invalid = |reason: String| ComputerUseError::InvalidConfig { reason };
        let mut config = Self::default();
        if let Some(raw) = lookup("COMPUTER_USE_LIVE_PREVIEW") {
            config.live_preview = match raw.trim().to_ascii_lowercase().as_str() {
                "" | "1" | "true" | "yes" | "on" => true,
                "0" | "false" | "no" | "off" => false,
                other => return Err(invalid(format!("COMPUTER_USE_LIVE_PREVIEW={other}"))),
            };
        }
        config.trace_path = lookup("COMPUTER_USE_TRACE_FILE")
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                lookup("HOME")
                    .map(|home| PathBuf::from(home).join(".ironclaw/logs/computer-use.jsonl"))
            });
        if let Some(raw) = lookup("COMPUTER_USE_CALL_TIMEOUT_SECS") {
            let secs = raw
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|secs| (1..=600).contains(secs))
                .ok_or_else(|| invalid(format!("COMPUTER_USE_CALL_TIMEOUT_SECS={raw}")))?;
            config.call_timeout = Duration::from_secs(secs);
        }
        Ok(config)
    }
}

/// Where this backend's engine comes from, decided once at startup.
#[derive(Debug)]
pub(crate) enum EngineSource {
    /// `COMPUTER_USE_ENABLED=false`: never attached.
    TurnedOff,
    /// Bundled into the app or named by `COMPUTER_USE_ENGINE_DIR`: attached
    /// for the backend's life, never installed or removed by the plugin.
    BuiltIn(Box<Engine>),
    /// The Computer Use plugin's engine under the ZLO home, if one is
    /// installed (read separately, since it can change while running).
    Plugin,
}

/// Decide [`EngineSource`] from `lookup` (the environment), the bundled
/// package folder if there is one, and the ZLO home.
pub(crate) fn engine_source(
    lookup: impl Fn(&str) -> Option<String>,
    bundled: Option<PathBuf>,
    zlo_home: Option<&Path>,
    platform: Option<EnginePlatform>,
) -> Result<EngineSource, ComputerUseError> {
    let invalid = |reason: String| ComputerUseError::InvalidConfig { reason };
    let enabled = lookup("COMPUTER_USE_ENABLED").unwrap_or_default();
    match enabled.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "no" | "off" => return Ok(EngineSource::TurnedOff),
        // `true` never requires an engine at startup: the Computer Use
        // plugin installs one at runtime.
        "" | "1" | "true" | "yes" | "on" => {}
        other => return Err(invalid(format!("COMPUTER_USE_ENABLED={other}"))),
    }
    // The old binary override is no longer read (an engine is a package
    // now, `COMPUTER_USE_ENGINE_DIR`); an install that still sets it starts
    // as usual and takes its engine from the plugin.
    if lookup("COMPUTER_USE_BINARY").is_some_and(|raw| !raw.trim().is_empty()) {
        tracing::debug!(
            "COMPUTER_USE_BINARY is no longer read; set COMPUTER_USE_ENGINE_DIR to an engine package folder"
        );
    }
    let named = lookup("COMPUTER_USE_ENGINE_DIR").filter(|raw| !raw.trim().is_empty());
    if let Some(raw) = named {
        let dir = PathBuf::from(raw.trim());
        if !dir.is_absolute() || !dir.is_dir() {
            return Err(invalid(
                "COMPUTER_USE_ENGINE_DIR must be an absolute path to an engine package folder"
                    .to_string(),
            ));
        }
        // An override never points into the plugin's managed engines: those
        // are leased and swept by generation, which an override bypasses.
        if let Some(home) = zlo_home
            && crate::plugin::is_managed(home, &dir)
        {
            return Err(invalid(
                "COMPUTER_USE_ENGINE_DIR must not point into the Computer Use plugin's folder; install or switch engines from Settings → Plugins instead"
                    .to_string(),
            ));
        }
        let platform = platform.ok_or_else(|| {
            invalid("COMPUTER_USE_ENGINE_DIR is set, but no engine runs on this platform".into())
        })?;
        let engine = Engine::load(&dir, None, platform)
            .map_err(|error| invalid(format!("COMPUTER_USE_ENGINE_DIR: {error}")))?;
        return Ok(EngineSource::BuiltIn(Box::new(engine)));
    }
    if let (Some(dir), Some(platform)) = (bundled, platform) {
        match Engine::load(&dir, None, platform) {
            Ok(engine) => return Ok(EngineSource::BuiltIn(Box::new(engine))),
            // A broken bundle is a build mistake; the plugin still works.
            Err(error) => tracing::error!(%error, "the bundled computer-use engine is unusable"),
        }
    }
    Ok(EngineSource::Plugin)
}

/// The engine package inside ZLO.app next to the running backend, if any.
pub(crate) fn bundled_engine_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(BUNDLED_ENGINE_DIR)))
        .filter(|path| path.join(crate::engine::MANIFEST_FILE).is_file())
}
