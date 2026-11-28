//! Host-owned configuration. Computer use is on when the engine ships inside
//! ZLO.app (next to the backend), the Computer Use plugin installed it in
//! the ZLO data folder (`plugin`), or `COMPUTER_USE_BINARY` names one, and
//! `COMPUTER_USE_ENABLED=false` turns it off. The binary path comes from the
//! host, never from a tool call.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::ComputerUseError;

/// Host environment variables the server process inherits. Everything else is
/// scrubbed.
pub(crate) const INHERITED_ENV: &[&str] = &[
    "HOME", "USER", "LOGNAME", "PATH", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE",
];

/// The engine bundled by `tools/ironclaw_rune/bundle.sh`, relative to the
/// backend executable (`ZLO.app/Contents/MacOS/zlo-backend`).
const BUNDLED_ENGINE: &str = "../Helpers/ZLO Computer Use.app/Contents/MacOS/OpenComputerUse";

/// The engine runs in-process instead of proxying to its own app agent. Its
/// macOS permission checks then fall on the app that started the backend
/// (ZLO), so one grant to ZLO covers clicks, typing and screenshots.
const IN_PROCESS_ENV: (&str, &str) = ("OPEN_COMPUTER_USE_DISABLE_APP_AGENT_PROXY", "1");

#[derive(Debug, Clone)]
pub struct ComputerUseConfig {
    /// The `OpenComputerUse` executable.
    pub binary: PathBuf,
    /// Arguments that start it as an MCP server (`mcp`).
    pub args: Vec<String>,
    /// Extra environment for the server, on top of [`INHERITED_ENV`].
    pub env: Vec<(String, String)>,
    pub start_timeout: Duration,
    pub call_timeout: Duration,
    /// A session unused this long loses its process (it restarts on next use).
    pub idle_reap: Duration,
    /// After Stop, new actions on that thread are refused this long.
    pub stop_hold: Duration,
    /// Largest JSON-RPC line read from the server (screenshots are inline).
    pub max_message_bytes: usize,
    /// Largest base64 screenshot kept as a session frame.
    pub max_frame_bytes: usize,
    pub max_sessions: usize,
    /// The patched fork (`Open Computer Use (Dev).app`): its extra tools, tree
    /// diffs and `OPEN_COMPUTER_USE_ACTION_*` switches.
    pub fork: bool,
    /// Screen-share the windows the agent drives to a viewer (on by default).
    pub live_preview: bool,
    /// One JSON line per tool call (tool, ok, code, seconds; never arguments).
    pub trace_path: Option<PathBuf>,
    /// The ZLO data folder, as resolved by the host's boot configuration
    /// (with the legacy-folder migration applied) and passed in by
    /// composition — the lane never derives it from the environment. Window
    /// captures (screenshots) and each session's native-cursor observation
    /// file live in private directories under it
    /// (`cache/computer-use/{captures,cursor}`), validated from here down.
    /// `None` (the default) turns window capture and cursor following off.
    pub zlo_home: Option<PathBuf>,
    /// The Computer Use plugin's hold on the engine generation this backend
    /// started with: while computer use lives, no sweep deletes it.
    pub(crate) engine_lease: Option<std::sync::Arc<crate::plugin::EngineLease>>,
}

impl ComputerUseConfig {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        let binary = binary.into();
        Self {
            fork: is_fork(&binary),
            live_preview: true,
            trace_path: None,
            zlo_home: None,
            engine_lease: None,
            binary,
            args: vec!["mcp".to_string()],
            env: vec![(IN_PROCESS_ENV.0.to_string(), IN_PROCESS_ENV.1.to_string())],
            start_timeout: Duration::from_secs(20),
            call_timeout: Duration::from_secs(90),
            idle_reap: Duration::from_secs(15 * 60),
            stop_hold: Duration::from_secs(15),
            max_message_bytes: 32 * 1024 * 1024,
            max_frame_bytes: 16 * 1024 * 1024,
            max_sessions: 4,
        }
    }

    /// Root the private capture and cursor directories at the host-resolved
    /// ZLO home.
    pub fn with_zlo_home(mut self, zlo_home: PathBuf) -> Self {
        self.zlo_home = Some(zlo_home);
        self
    }

    /// `None` when computer use is off: no engine found, or turned off. An
    /// engine bundled next to the backend wins over the plugin's copy under
    /// `zlo_home` (the host-resolved ZLO data folder).
    pub fn from_env(zlo_home: Option<&Path>) -> Result<Option<Self>, ComputerUseError> {
        let (found, lease) = match bundled_engine() {
            Some(engine) => (Some(engine), None),
            None => match zlo_home.and_then(crate::plugin::open_installed_engine) {
                Some((engine, lease)) => (Some(engine), Some(std::sync::Arc::new(lease))),
                None => (None, None),
            },
        };
        // An override never points into the plugin's managed engines: those
        // are leased and swept by generation, which an override bypasses.
        let turned_off = std::env::var("COMPUTER_USE_ENABLED").is_ok_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        });
        if !turned_off
            && let (Some(raw), Some(home)) = (std::env::var_os("COMPUTER_USE_BINARY"), zlo_home)
            && crate::plugin::is_managed(home, Path::new(&raw))
        {
            return Err(ComputerUseError::InvalidConfig {
                reason: "COMPUTER_USE_BINARY must not point into the Computer Use plugin's folder; install or remove the plugin from Settings → Plugins instead".to_string(),
            });
        }
        let config = Self::from_lookup(|name| std::env::var(name).ok(), found.clone())?;
        // The lease only matters when the plugin's engine is the one in use
        // (`COMPUTER_USE_BINARY` wins over it).
        Ok(config.map(|mut config| {
            if found.as_ref() == Some(&config.binary) {
                config.engine_lease = lease;
            }
            config
        }))
    }

    pub(crate) fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
        bundled: Option<PathBuf>,
    ) -> Result<Option<Self>, ComputerUseError> {
        let invalid = |reason: String| ComputerUseError::InvalidConfig { reason };
        let enabled = lookup("COMPUTER_USE_ENABLED").unwrap_or_default();
        match enabled.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "no" | "off" => return Ok(None),
            // `true` no longer requires an engine at startup: the Computer
            // Use plugin installs one at runtime, and its Install route must
            // stay reachable.
            "" | "1" | "true" | "yes" | "on" => {}
            other => return Err(invalid(format!("COMPUTER_USE_ENABLED={other}"))),
        }
        let binary = match lookup("COMPUTER_USE_BINARY").filter(|v| !v.trim().is_empty()) {
            Some(raw) => {
                let binary = PathBuf::from(raw);
                if !binary.is_absolute() || !binary.is_file() {
                    return Err(invalid(
                        "COMPUTER_USE_BINARY must be an absolute path to the OpenComputerUse executable"
                            .to_string(),
                    ));
                }
                binary
            }
            None => match bundled {
                Some(binary) => binary,
                None => {
                    tracing::debug!("computer use is off: no engine bundled or installed");
                    return Ok(None);
                }
            },
        };
        let mut config = Self::new(binary);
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
        Ok(Some(config))
    }
}

/// The engine inside ZLO.app next to the running backend, if there is one.
pub(crate) fn bundled_engine() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(BUNDLED_ENGINE)))
        .filter(|path| path.is_file())
}

/// The patched fork: the engine bundled into ZLO, or the Hermes build.
fn is_fork(binary: &std::path::Path) -> bool {
    let path = binary.to_string_lossy();
    path.contains("ZLO Computer Use.app")
        || path.contains("Numoh Computer Use.app")
        || path.contains("(Dev).app")
}
