//! How a coding-agent CLI was installed, read from where its files are, and
//! what updates it (after t3code's provider maintenance resolver).
//!
//! A one-click update is offered only when the installation's owner is
//! proven from its path: the vendor's own installer (which updates itself),
//! or a package manager whose global install holds it. Anything else (a
//! desktop app's bundled copy, a version manager, Nix, a copy in a folder of
//! its own) is updated where it came from, and says so.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ironclaw_host_os::program;
use ironclaw_product_contracts::cli_updates::CliInstall;

use super::CliAgent;

/// The npm package each CLI is published as (for npm, pnpm and bun
/// installs, and their newest version).
pub(crate) fn npm_package(agent: CliAgent) -> Option<&'static str> {
    match agent {
        CliAgent::ClaudeCode => Some("@anthropic-ai/claude-code"),
        CliAgent::Codex => Some("@openai/codex"),
        CliAgent::Antigravity => None,
    }
}

/// Where the newest release of an installation is read.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum LatestSource {
    /// Claude's native release channel (`latest` or `stable`).
    ClaudeNative {
        channel: String,
    },
    /// The channel `codex update` installs from.
    CodexNative,
    /// Antigravity's per-platform update manifest.
    AgyManifest {
        target: String,
    },
    Npm {
        package: &'static str,
    },
    Homebrew {
        brew: PathBuf,
        name: String,
        cask: bool,
    },
    /// Not known for this installation.
    Unknown,
}

/// The command an update runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Updater {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Set on top of the backend's environment.
    pub env: Vec<(String, OsString)>,
    /// Folders put first on its `PATH` (where `node` lives for npm).
    pub path_first: Vec<PathBuf>,
    /// As people would type it.
    pub command: String,
}

/// One CLI's installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Installation {
    pub install: CliInstall,
    /// `None`: updated where it came from (`manual_reason` says how).
    pub updater: Option<Updater>,
    pub manual_reason: Option<String>,
    pub latest: LatestSource,
    /// Updates sharing a key run one at a time (one Homebrew, one npm
    /// prefix, one native installer).
    pub lock: String,
}

impl Installation {
    fn manual(install: CliInstall, latest: LatestSource, reason: impl Into<String>) -> Self {
        Self {
            install,
            updater: None,
            manual_reason: Some(reason.into()),
            latest,
            lock: String::new(),
        }
    }
}

/// Where to look for a package manager's own program.
pub(crate) trait ToolFinder {
    fn find(&self, name: &str) -> Option<PathBuf>;
}

impl<F: Fn(&str) -> Option<PathBuf>> ToolFinder for F {
    fn find(&self, name: &str) -> Option<PathBuf> {
        self(name)
    }
}

/// Classify `agent` found at `path` (what turns run), whose real file is
/// `real`. `home` is the user's home; `tools` finds `npm`, `pnpm`, `bun`.
pub(crate) fn classify(
    agent: CliAgent,
    path: &Path,
    real: &Path,
    home: &Path,
    tools: &dyn ToolFinder,
) -> Installation {
    let real_s = slash(real);
    let package = npm_package(agent);
    if real_s.starts_with("/nix/store/") || slash(path).starts_with("/nix/store/") {
        return Installation::manual(
            CliInstall::Other,
            LatestSource::Unknown,
            "Installed through Nix; update it there.",
        );
    }
    if let Some(app) = bundled_app(agent, &real_s) {
        return Installation::manual(
            CliInstall::Bundled,
            LatestSource::Unknown,
            format!("The copy inside the {app} app; it updates with that app."),
        );
    }
    if let Some(native) = native(agent, path, real, &real_s, home) {
        return native;
    }
    if let Some((prefix, name, cask)) = homebrew(&real_s) {
        let brew = PathBuf::from(&prefix).join("bin/brew");
        let latest = LatestSource::Homebrew {
            brew: brew.clone(),
            name: name.clone(),
            cask,
        };
        if !program::is_executable(&brew) {
            return Installation::manual(
                CliInstall::Homebrew,
                LatestSource::Unknown,
                "Installed with Homebrew; run `brew upgrade` there.",
            );
        }
        let mut args = vec!["upgrade".to_string()];
        if cask {
            args.push("--cask".into());
        }
        args.push(name.clone());
        return Installation {
            install: CliInstall::Homebrew,
            updater: Some(Updater {
                command: format!("brew {}", args.join(" ")),
                program: brew,
                args,
                env: vec![(
                    // Never stop to ask anything: nobody is there to answer.
                    "HOMEBREW_NO_ENV_HINTS".into(),
                    OsString::from("1"),
                )],
                path_first: Vec::new(),
            }),
            manual_reason: None,
            latest,
            lock: "homebrew".into(),
        };
    }
    let Some(package) = package else {
        return Installation::manual(
            CliInstall::Other,
            LatestSource::Unknown,
            "Update it with the tool that installed it.",
        );
    };
    let latest = LatestSource::Npm { package };
    if let Some(prefix) = npm_prefix(&real_s, package).or_else(|| npm_launcher(real, package)) {
        let npm = {
            // Windows keeps an npm prefix's programs in the prefix itself.
            let own = if cfg!(windows) { "" } else { "bin" };
            program::in_dir(&Path::new(&prefix).join(own), "npm").or_else(|| tools.find("npm"))
        };
        return match npm {
            Some(npm) => {
                let spec = format!("{package}@latest");
                let path_first = npm.parent().map(Path::to_path_buf).into_iter().collect();
                Installation {
                    install: CliInstall::Npm,
                    updater: Some(Updater {
                        command: format!("npm install -g {spec}"),
                        program: npm,
                        args: vec![
                            "install".into(),
                            "-g".into(),
                            "--prefix".into(),
                            prefix.clone(),
                            spec,
                        ],
                        env: Vec::new(),
                        path_first,
                    }),
                    manual_reason: None,
                    latest,
                    lock: format!("npm:{prefix}"),
                }
            }
            None => Installation::manual(
                CliInstall::Npm,
                latest,
                format!(
                    "Installed with npm, which is not found here; run `npm install -g {package}@latest`."
                ),
            ),
        };
    }
    if is_pnpm_global(&real_s) {
        return package_manager(
            CliInstall::Pnpm,
            "pnpm",
            &["add", "-g"],
            package,
            latest,
            tools,
        );
    }
    if is_bun_global(&real_s) {
        return package_manager(
            CliInstall::Bun,
            "bun",
            &["add", "-g"],
            package,
            latest,
            tools,
        );
    }
    Installation::manual(
        CliInstall::Other,
        latest,
        "Update it with the tool that installed it.",
    )
}

fn package_manager(
    install: CliInstall,
    tool: &str,
    verb: &[&str],
    package: &'static str,
    latest: LatestSource,
    tools: &dyn ToolFinder,
) -> Installation {
    let spec = format!("{package}@latest");
    match tools.find(tool) {
        Some(program) => {
            let mut args: Vec<String> = verb.iter().map(|s| s.to_string()).collect();
            args.push(spec.clone());
            Installation {
                install,
                updater: Some(Updater {
                    command: format!("{tool} {}", args.join(" ")),
                    path_first: program
                        .parent()
                        .map(Path::to_path_buf)
                        .into_iter()
                        .collect(),
                    program,
                    args,
                    env: Vec::new(),
                }),
                manual_reason: None,
                latest,
                lock: format!("{tool}-global"),
            }
        }
        None => Installation::manual(
            install,
            latest,
            format!(
                "Installed with {tool}, which is not found here; run `{tool} {} {spec}`.",
                verb.join(" ")
            ),
        ),
    }
}

/// The vendor's own installer, proven from the path: it updates itself.
fn native(
    agent: CliAgent,
    path: &Path,
    real: &Path,
    real_s: &str,
    home: &Path,
) -> Option<Installation> {
    match agent {
        // `~/.local/bin/claude` links into `~/.local/share/claude/versions`;
        // a plain file there is a wrapper `claude update` cannot see.
        // On Windows the program is a copy, not a link.
        CliAgent::ClaudeCode
            if real_s.contains("/.local/share/claude/")
                || real_s.contains("/claude/versions/")
                || (cfg!(windows)
                    && resolved(real) == resolved(&home.join(".local/bin/claude.exe"))) =>
        {
            Some(Installation {
                install: CliInstall::Native,
                updater: Some(Updater {
                    program: path.to_path_buf(),
                    args: vec!["update".into()],
                    env: Vec::new(),
                    path_first: Vec::new(),
                    command: "claude update".into(),
                }),
                manual_reason: None,
                latest: LatestSource::ClaudeNative {
                    channel: claude_channel(home),
                },
                lock: "claude-native".into(),
            })
        }
        // `codex update` finds its install through CODEX_HOME.
        CliAgent::Codex => {
            let codex_home = codex_standalone_home(real_s)?;
            Some(Installation {
                install: CliInstall::Native,
                updater: Some(Updater {
                    program: path.to_path_buf(),
                    args: vec!["update".into()],
                    env: vec![("CODEX_HOME".into(), OsString::from(codex_home))],
                    path_first: Vec::new(),
                    command: "codex update".into(),
                }),
                manual_reason: None,
                latest: LatestSource::CodexNative,
                lock: "codex-native".into(),
            })
        }
        // The standalone installer puts the binary itself in
        // `~/.local/bin/agy`; a script there is someone's wrapper.
        CliAgent::Antigravity => {
            let standalone = if cfg!(windows) {
                home.join("AppData/Local/agy/bin/agy.exe")
            } else {
                home.join(".local/bin/agy")
            };
            // Both resolved: a home reached through a link still matches.
            if resolved(real) != resolved(&standalone) || is_script(real) {
                return None;
            }
            Some(Installation {
                install: CliInstall::Native,
                updater: Some(Updater {
                    program: real.to_path_buf(),
                    args: vec!["update".into()],
                    env: Vec::new(),
                    path_first: Vec::new(),
                    command: "agy update".into(),
                }),
                manual_reason: None,
                latest: LatestSource::AgyManifest {
                    target: agy_target()?,
                },
                lock: "agy-native".into(),
            })
        }
        CliAgent::ClaudeCode => None,
    }
}

/// Claude's update channel: the user's `autoUpdatesChannel`, else `latest`.
fn claude_channel(home: &Path) -> String {
    let settings = home.join(".claude/settings.json");
    std::fs::read(settings)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|v| v.get("autoUpdatesChannel")?.as_str().map(str::to_string))
        .filter(|c| c == "latest" || c == "stable")
        .unwrap_or_else(|| "latest".into()) // silent-ok: no settings, or none chosen, is the default channel
}

/// `<CODEX_HOME>/packages/standalone/...` → `<CODEX_HOME>`.
fn codex_standalone_home(real_s: &str) -> Option<String> {
    let at = real_s.find("/packages/standalone/")?;
    let home = &real_s[..at]; // safety: `find` returns a char boundary
    (!home.is_empty()).then(|| home.to_string())
}

/// Antigravity's manifest name for this platform.
pub(crate) fn agy_target() -> Option<String> {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "linux" => "linux",
        "windows" => "windows",
        _ => return None,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        _ => return None,
    };
    let musl = if cfg!(target_env = "musl") {
        "_musl"
    } else {
        ""
    };
    Some(format!("{os}_{arch}{musl}"))
}

/// The desktop app whose bundled copy this is.
fn bundled_app(agent: CliAgent, real_s: &str) -> Option<&'static str> {
    match agent {
        CliAgent::ClaudeCode
            if real_s.contains("/Claude.app/")
                || real_s.contains("/Application Support/Claude/claude-code/") =>
        {
            Some("Claude")
        }
        CliAgent::Codex if real_s.contains("/ChatGPT.app/") => Some("ChatGPT"),
        CliAgent::Codex if real_s.contains("/Codex.app/") => Some("Codex"),
        _ => None,
    }
}

/// `<prefix>/(Cellar|Caskroom)/<name>/<version>/…` → (prefix, name, cask).
fn homebrew(real_s: &str) -> Option<(String, String, bool)> {
    for (marker, cask) in [("/Cellar/", false), ("/Caskroom/", true)] {
        if let Some(at) = real_s.find(marker) {
            let prefix = &real_s[..at]; // safety: `find` returns a char boundary
            let rest = &real_s[at + marker.len()..];
            let mut parts = rest.split('/');
            let name = parts.next().filter(|n| !n.is_empty())?;
            // A version folder must follow the name.
            parts.next().filter(|v| !v.is_empty())?;
            return Some((prefix.to_string(), name.to_string(), cask));
        }
    }
    None
}

/// `<prefix>/lib/node_modules/<package>/…` → `<prefix>`, when that is an
/// npm global (not a package inside another, nor a version manager's tool
/// folder other than its Node).
fn npm_prefix(real_s: &str, package: &str) -> Option<String> {
    let lower = real_s.to_ascii_lowercase();
    // On Windows the packages are in the prefix itself, without `lib`.
    let lib = if cfg!(windows) { "" } else { "/lib" };
    let segment = format!("{lib}/node_modules/{}/", package.to_ascii_lowercase());
    let at = lower.rfind(&segment)?;
    let before = &lower[..at]; // safety: `rfind` returns a char boundary
    if before.contains("/node_modules/") {
        return None;
    }
    if let Some(tool) = before
        .split("/mise/installs/")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        && tool != "node"
    {
        return None;
    }
    // Version managers that keep their own globals are updated there.
    if before.contains("/.volta/") || before.contains("/.asdf/") {
        return None;
    }
    Some(if at == 0 {
        "/".to_string()
    } else {
        // ASCII lowercasing keeps every byte offset, so `at` is a boundary of `real_s` too.
        real_s[..at].to_string() // safety: char boundary (see above)
    })
}

/// The npm prefix a Windows launcher (`<prefix>\codex.cmd`) stands in: it is
/// a file of its own, not a link into the package next to it.
fn npm_launcher(real: &Path, package: &str) -> Option<String> {
    let prefix = real.parent().filter(|_| cfg!(windows))?;
    let own = prefix.join("node_modules").join(package).is_dir();
    own.then(|| slash(prefix))
}

fn is_pnpm_global(real_s: &str) -> bool {
    let lower = real_s.to_ascii_lowercase();
    [
        "/.local/share/pnpm/",
        "/library/pnpm/",
        "/pnpm/global/",
        "/appdata/local/pnpm/",
    ]
    .iter()
    .any(|m| lower.contains(m))
}

fn is_bun_global(real_s: &str) -> bool {
    real_s.contains("/.bun/install/global/") || real_s.contains("/.bun/bin/")
}

/// A text file starting with `#!` (a wrapper), not the program itself.
fn is_script(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 2];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| &head == b"#!")
}

fn slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// `path` with its links resolved, or as written where that fails.
fn resolved(path: &Path) -> PathBuf {
    ironclaw_host_os::file::real_path(path).unwrap_or_else(|_| path.to_path_buf()) // silent-ok: a path that does not resolve is compared as written
}

/// How each CLI's own Windows installers lay it out.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    fn put(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "MZ").unwrap();
    }

    #[test]
    fn the_installation_is_read_from_where_windows_installers_put_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let none = |_: &str| None::<PathBuf>;

        let claude = home.join(".local/bin/claude.exe");
        put(&claude);
        let found = classify(CliAgent::ClaudeCode, &claude, &claude, &home, &none);
        assert_eq!(found.install, CliInstall::Native);
        assert_eq!(found.updater.unwrap().program, claude);

        let agy = home.join("AppData/Local/agy/bin/agy.exe");
        put(&agy);
        let found = classify(CliAgent::Antigravity, &agy, &agy, &home, &none);
        assert_eq!(found.install, CliInstall::Native);

        // npm's launcher is a file of its own beside `node_modules`.
        let prefix = home.join("AppData/Roaming/npm");
        let codex = prefix.join("codex.cmd");
        put(&codex);
        put(&prefix.join("node_modules/@openai/codex/package.json"));
        let npm = dir.path().join("nodejs/npm.cmd");
        put(&npm);
        let tools = |name: &str| (name == "npm").then(|| npm.clone());
        let found = classify(CliAgent::Codex, &codex, &codex, &home, &tools);
        assert_eq!(found.install, CliInstall::Npm);
        assert_eq!(found.updater.unwrap().program, npm);
    }
}
