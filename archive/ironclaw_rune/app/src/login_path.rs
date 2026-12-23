//! The PATH a terminal would have. An app opened from the Finder or the Dock
//! inherits launchd's `/usr/bin:/bin:/usr/sbin:/sbin`, so the backend it
//! starts would not find the coding-agent CLIs installed through npm, nvm,
//! bun or Homebrew, nor import their sessions. The login shell's PATH is
//! asked once (t3code does the same), merged ahead of this process's own,
//! and handed to the backend.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// How long the login shell may take (a slow `.zshrc` must not hold up the
/// backend's start).
const SHELL_TIMEOUT: Duration = Duration::from_secs(3);
const MARK: &str = "__ZLO_LOGIN_PATH__";
const CACHE_VERSION: u32 = 2;
/// Maximum age of a cached login `PATH` before a synchronous re-probe runs
/// even if watched top-level rc files are unchanged (catches edits to sourced
/// files like `~/.cargo/env`, `brew shellenv`, or version-manager configs).
const CACHE_MAX_AGE_SECS: u64 = 24 * 60 * 60;

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone)]
struct FileStamp {
    path: String,
    /// `None` when absent at probe time so creating a new rc/paths file invalidates.
    mtime_secs: Option<i64>,
    mtime_nanos: Option<u32>,
    len: Option<u64>,
}

#[derive(Serialize, Deserialize, Debug)]
struct CachedLoginPath {
    version: u32,
    shell: String,
    login_path: String,
    cached_at_secs: u64,
    stamps: Vec<FileStamp>,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The PATH to start the backend with: the login shell's entries first,
/// then this process's, each once. Asked once per app run, and reused from
/// disk across launches when the login shell's startup files and `/etc/paths*`
/// have not changed (with a background stale-while-revalidate refresh so edits
/// in sourced files like `~/.cargo/env` or `brew shellenv` are picked up).
pub fn path() -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| {
        let shell = crate::system::login_shell();
        let own = std::env::var("PATH").unwrap_or_default(); // silent-ok: no PATH merges the shell's alone
        let cache = cache_file();
        let watch = watched_paths(
            &shell,
            dirs::home_dir().as_deref(),
            std::env::var_os("ZDOTDIR").map(PathBuf::from).as_deref(),
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .as_deref(),
            Path::new("/etc"),
        );
        let (merged, from_cache) = backend_path_with_cache(
            &shell,
            &own,
            SHELL_TIMEOUT,
            cache.as_deref(),
            &watch,
            now_unix_secs(),
            login_shell_path,
        );
        if from_cache && let Some(cache_path) = cache {
            // Stale-while-revalidate: launch stays instant on the cached PATH,
            // while a one-shot background probe refreshes the cache on disk so
            // PATH changes inside sourced files take effect on the next start
            // or backend restart.
            let _ = std::thread::Builder::new()
                .name("zlo-login-path-refresh".into())
                .spawn(move || {
                    let stamps = collect_stamps(&watch);
                    if let Some(fresh) = login_shell_path(&shell, SHELL_TIMEOUT) {
                        write_cached_login_path(
                            &cache_path,
                            &shell,
                            &fresh,
                            now_unix_secs(),
                            stamps,
                        );
                    }
                });
        }
        merged
    })
}

fn cache_file() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("ZLO").join("login-path.json"))
}

fn shell_name(shell: &str) -> &str {
    Path::new(shell)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
}

/// Startup files and system path configs whose creation, modification, or
/// deletion can alter the login shell's `PATH`.
fn watched_paths(
    shell: &str,
    home: Option<&Path>,
    zdotdir: Option<&Path>,
    xdg_config: Option<&Path>,
    etc_dir: &Path,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let name = shell_name(shell);

    if let Some(home) = home {
        match name {
            "zsh" => {
                let zdir = zdotdir.unwrap_or(home);
                for f in [".zshenv", ".zprofile", ".zshrc", ".zlogin"] {
                    paths.push(zdir.join(f));
                }
                paths.push(home.join(".profile"));
            }
            "bash" => {
                for f in [".bash_profile", ".bash_login", ".profile", ".bashrc"] {
                    paths.push(home.join(f));
                }
            }
            "fish" => {
                let fish_dir = xdg_config
                    .map(|p| p.join("fish"))
                    .unwrap_or_else(|| home.join(".config").join("fish"));
                paths.push(fish_dir.join("config.fish"));
                paths.push(fish_dir.join("fish_variables"));
                paths.push(fish_dir.join("conf.d"));
            }
            "nu" => {
                let nu_dir = xdg_config
                    .map(|p| p.join("nushell"))
                    .unwrap_or_else(|| home.join(".config").join("nushell"));
                paths.push(nu_dir.join("env.nu"));
                paths.push(nu_dir.join("config.nu"));
                #[cfg(target_os = "macos")]
                {
                    let app_sup = home
                        .join("Library")
                        .join("Application Support")
                        .join("nushell");
                    paths.push(app_sup.join("env.nu"));
                    paths.push(app_sup.join("config.nu"));
                }
            }
            _ => {
                paths.push(home.join(".profile"));
                paths.push(home.join(".shrc"));
            }
        }
        // Common version-manager default alias that alters PATH without editing rc files.
        paths.push(home.join(".nvm").join("alias").join("default"));
    }

    paths.push(etc_dir.join("paths"));
    let paths_d = etc_dir.join("paths.d");
    if let Ok(entries) = std::fs::read_dir(&paths_d) {
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        paths.push(paths_d);
        paths.extend(children);
    } else {
        paths.push(paths_d);
    }
    paths.push(etc_dir.join("profile"));
    if name == "zsh" {
        for f in ["zshenv", "zprofile", "zshrc"] {
            paths.push(etc_dir.join(f));
        }
    }
    paths
}

fn collect_stamps(paths: &[PathBuf]) -> Vec<FileStamp> {
    paths
        .iter()
        .map(|path| {
            let (mtime_secs, mtime_nanos, len) = match std::fs::metadata(path) {
                Ok(meta) => {
                    let (secs, nanos) = meta
                        .modified()
                        .ok()
                        .map(|t| match t.duration_since(UNIX_EPOCH) {
                            Ok(d) => (i64::try_from(d.as_secs()).ok(), Some(d.subsec_nanos())),
                            Err(e) => {
                                let d = e.duration();
                                (
                                    i64::try_from(d.as_secs()).ok().map(|s| -s),
                                    Some(d.subsec_nanos()),
                                )
                            }
                        })
                        .unwrap_or((None, None));
                    (secs, nanos, Some(meta.len()))
                }
                Err(_) => (None, None, None),
            };
            FileStamp {
                path: path.to_string_lossy().into_owned(),
                mtime_secs,
                mtime_nanos,
                len,
            }
        })
        .collect()
}

fn read_cached_login_path(
    cache: &Path,
    shell: &str,
    stamps: &[FileStamp],
    now_secs: u64,
) -> Option<String> {
    let raw = std::fs::read_to_string(cache).ok()?;
    let cached: CachedLoginPath = serde_json::from_str(&raw).ok()?;
    let age_secs = now_secs.saturating_sub(cached.cached_at_secs);
    if cached.version != CACHE_VERSION
        || cached.shell != shell
        || cached.login_path.is_empty()
        || cached.cached_at_secs == 0
        || age_secs > CACHE_MAX_AGE_SECS
        || cached.stamps != stamps
    {
        return None;
    }
    Some(cached.login_path)
}

fn write_cached_login_path(
    cache: &Path,
    shell: &str,
    login_path: &str,
    now_secs: u64,
    stamps: Vec<FileStamp>,
) {
    let Some(parent) = cache.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let payload = CachedLoginPath {
        version: CACHE_VERSION,
        shell: shell.to_string(),
        login_path: login_path.to_string(),
        cached_at_secs: now_secs,
        stamps,
    };
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return;
    };
    let tmp = cache.with_extension("json.tmp");
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, cache);
    }
}

/// Returns `(merged_path, hit_disk_cache)`.
fn backend_path_with_cache(
    shell: &str,
    own: &str,
    timeout: Duration,
    cache: Option<&Path>,
    watched: &[PathBuf],
    now_secs: u64,
    probe: impl FnOnce(&str, Duration) -> Option<String>,
) -> (String, bool) {
    let stamps = cache.map(|_| collect_stamps(watched));
    if let (Some(cache_path), Some(stamps)) = (cache, stamps.as_deref())
        && let Some(cached) = read_cached_login_path(cache_path, shell, stamps, now_secs)
    {
        tracing::debug!("reusing cached login shell PATH");
        return (merge(&cached, own), true);
    }
    let login = probe(shell, timeout);
    if let Some(ref found) = login {
        if let (Some(cache_path), Some(stamps)) = (cache, stamps) {
            write_cached_login_path(cache_path, shell, found, now_secs, stamps);
        }
    } else {
        tracing::debug!("login shell did not answer; backend keeps the app's PATH");
    }
    (merge(login.as_deref().unwrap_or_default(), own), false)
}

/// `shell`'s login PATH ahead of `own`; `own` alone when the shell gives
/// none in `timeout`.
#[cfg(test)]
fn backend_path(shell: &str, own: &str, timeout: Duration) -> String {
    backend_path_with_cache(
        shell,
        own,
        timeout,
        None,
        &[],
        now_unix_secs(),
        login_shell_path,
    )
    .0
}

/// Shell command that prints `PATH` colon-separated between two [`MARK`]s.
/// POSIX shells already store `$PATH` colon-separated; `fish` and `nu` store
/// it as a list and would otherwise print spaces or structured text.
fn path_script(shell: &str) -> String {
    let name = std::path::Path::new(shell)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    match name {
        "fish" => format!("printf '%s%s%s' '{MARK}' (string join : -- $PATH) '{MARK}'"),
        "nu" => format!("print --no-newline $\"{MARK}($env.PATH | str join ':'){MARK}\""),
        _ => format!("printf '%s%s%s' '{MARK}' \"$PATH\" '{MARK}'"),
    }
}

#[cfg(unix)]
fn kill_process_group(pgid: u32) {
    // silent-ok: the shell may already have exited.
    let _ = Command::new("/bin/kill")
        .args(["-KILL", "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// `shell -ilc` printing PATH between marks. The whole probe has `timeout`:
/// stdout is read on its own thread (a chatty `.zshrc` cannot fill the
/// pipe), the answer is taken as soon as both marks are in (a background
/// job keeping stdout open does not hold it up), and the shell's whole
/// process group is killed when it is not done in time.
fn login_shell_path(shell: &str, timeout: Duration) -> Option<String> {
    let script = path_script(shell);
    let mut cmd = Command::new(shell);
    cmd.args(["-ilc", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| tracing::debug!(error = %e, "login shell did not start"))
        .ok()?;
    let pid = child.id();
    let stdout = child.stdout.take()?;
    let answer = read_marked(stdout, Instant::now() + timeout);
    // Done with it either way; kill the whole process group so any
    // descendant started by a slow profile cannot leak or hold stdout open.
    #[cfg(unix)]
    kill_process_group(pid);
    let _ = child.kill();
    let _ = child.wait();
    answer
}

/// Output read while waiting for the marks; past it the probe gives up.
const OUTPUT_MAX: usize = 1024 * 1024;

/// The marked PATH read from `from` on a thread, by `deadline`. The thread
/// parses as it reads and sends one answer; it is left behind when a
/// descendant keeps the pipe open, and ends with the pipe.
fn read_marked(mut from: impl Read + Send + 'static, deadline: Instant) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Option<String>>(1);
    std::thread::spawn(move || {
        let _ = tx.send(scan_marked(&mut from));
    });
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
        .flatten()
}

/// Read until the text between the first two marks is in (each byte looked
/// at about once), the stream ends, or [`OUTPUT_MAX`].
fn scan_marked(from: &mut impl Read) -> Option<String> {
    let mark = MARK.as_bytes();
    let overlap = mark.len() - 1;
    let mut out: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    // Where the next search starts, and where the PATH starts once the
    // first mark is found.
    let mut seek = 0;
    let mut start: Option<usize> = None;
    loop {
        let n = from.read(&mut buf).ok()?;
        out.extend_from_slice(buf.get(..n)?);
        if n == 0 || out.len() > OUTPUT_MAX {
            return None;
        }
        if start.is_none() {
            match find(out.get(seek..)?, mark) {
                Some(at) => {
                    start = Some(seek + at + mark.len());
                    seek = seek + at + mark.len();
                }
                None => {
                    seek = out.len().saturating_sub(overlap);
                    continue;
                }
            }
        }
        let from_ix = start?;
        match find(out.get(seek..)?, mark) {
            Some(at) => {
                let path = String::from_utf8_lossy(out.get(from_ix..seek + at)?);
                let path = path.trim();
                return (!path.is_empty()).then(|| path.to_string());
            }
            None => seek = out.len().saturating_sub(overlap).max(from_ix),
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The PATH between the marks (an interactive shell may print around it).
#[cfg(test)]
fn extract(output: &str) -> Option<String> {
    let start = output.find(MARK)? + MARK.len();
    let len = output[start..].find(MARK)?;
    let path = output[start..start + len].trim();
    (!path.is_empty()).then(|| path.to_string())
}

/// `first`'s entries, then `second`'s, empty and repeated ones dropped.
fn merge(first: &str, second: &str) -> String {
    let mut seen = std::collections::HashSet::new();
    first
        .split(':')
        .chain(second.split(':'))
        .filter(|dir| !dir.is_empty() && seen.insert(*dir))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that answers, then never ends (a background job holding
    /// the shell's stdout open).
    struct ThenHang(Option<Vec<u8>>);

    impl Read for ThenHang {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.take() {
                Some(bytes) => {
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    Ok(bytes.len())
                }
                None => {
                    std::thread::sleep(Duration::from_secs(60));
                    Ok(0)
                }
            }
        }
    }

    #[test]
    fn the_answer_is_taken_without_waiting_for_the_pipe_to_close() {
        let answer = format!("{MARK}/a/bin{MARK}").into_bytes();
        let started = Instant::now();
        let path = read_marked(
            ThenHang(Some(answer)),
            Instant::now() + Duration::from_secs(5),
        );
        assert_eq!(path.as_deref(), Some("/a/bin"));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_silent_shell_gives_up_at_the_deadline() {
        let started = Instant::now();
        let path = read_marked(ThenHang(None), Instant::now() + Duration::from_millis(200));
        assert_eq!(path, None);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_cli_folder_only_the_login_shell_knows_reaches_the_backend() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        // A stand-in login shell whose profile adds a folder of its own.
        let shell = dir.path().join("sh");
        std::fs::write(
            &shell,
            "#!/bin/sh\necho 'Welcome back'\nPATH=/only/from/login:$PATH\neval \"$2\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = backend_path(
            shell.to_str().unwrap(),
            "/usr/bin:/bin",
            Duration::from_secs(5),
        );
        assert!(path.starts_with("/only/from/login:"), "{path}");
        let dirs: Vec<&str> = path.split(':').collect();
        assert!(
            dirs.contains(&"/usr/bin") && dirs.contains(&"/bin"),
            "{path}"
        );
        // No shell: the app's own PATH.
        assert_eq!(
            backend_path("/nonexistent/shell", "/usr/bin", Duration::from_secs(1)),
            "/usr/bin"
        );
    }

    #[test]
    fn a_mark_split_across_reads_is_still_found() {
        struct Trickle(Vec<u8>, usize);
        impl Read for Trickle {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let Some(&b) = self.0.get(self.1) else {
                    return Ok(0);
                };
                buf[0] = b;
                self.1 += 1;
                Ok(1)
            }
        }
        let bytes = format!("noise{MARK}/a/bin{MARK}tail").into_bytes();
        assert_eq!(
            scan_marked(&mut Trickle(bytes, 0)).as_deref(),
            Some("/a/bin")
        );
    }

    #[test]
    fn chatty_output_ahead_of_the_answer_is_read_through() {
        // More than a pipe buffer of noise before the marks.
        let mut out = "x".repeat(200 * 1024).into_bytes();
        out.extend(format!("{MARK}/a/bin:/usr/bin{MARK}").into_bytes());
        let path = read_marked(
            std::io::Cursor::new(out),
            Instant::now() + Duration::from_secs(5),
        );
        assert_eq!(path.as_deref(), Some("/a/bin:/usr/bin"));
    }

    #[test]
    fn the_path_is_read_between_the_marks() {
        let noisy = format!("Last login: today\n{MARK}/a/bin:/usr/bin{MARK}\nbye");
        assert_eq!(extract(&noisy).as_deref(), Some("/a/bin:/usr/bin"));
        assert_eq!(extract("no marks"), None);
        assert_eq!(extract(&format!("{MARK}{MARK}")), None);
    }

    #[test]
    fn the_shell_path_comes_first_and_nothing_repeats() {
        assert_eq!(
            merge(
                "/Users/me/.nvm/versions/node/v22/bin:/usr/bin",
                "/usr/bin:/bin::/usr/sbin"
            ),
            "/Users/me/.nvm/versions/node/v22/bin:/usr/bin:/bin:/usr/sbin"
        );
        assert_eq!(merge("", "/usr/bin:/bin"), "/usr/bin:/bin");
    }

    #[test]
    fn fish_shell_uses_colon_joined_path_script() {
        let fish = path_script("/opt/homebrew/bin/fish");
        assert!(fish.contains("string join : -- $PATH"), "{fish}");
        assert!(fish.contains(MARK), "{fish}");
        let zsh = path_script("/bin/zsh");
        assert!(zsh.contains("\"$PATH\""), "{zsh}");
    }

    #[cfg(unix)]
    #[test]
    fn a_timed_out_shell_kills_its_descendants() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let pgid_file = dir.path().join("pgid");
        let shell = dir.path().join("slow-sh");
        std::fs::write(
            &shell,
            format!(
                "#!/bin/sh\necho $$ > {}\nsleep 30 &\nwait\n",
                pgid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();

        let started = Instant::now();
        let path = login_shell_path(shell.to_str().unwrap(), Duration::from_millis(250));
        assert_eq!(path, None);
        assert!(started.elapsed() < Duration::from_secs(2));

        if let Ok(raw) = std::fs::read_to_string(&pgid_file)
            && let Ok(pgid) = raw.trim().parse::<u32>()
        {
            // Give the kernel a moment to reap the killed process group.
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut alive = true;
            while Instant::now() < deadline {
                alive = Command::new("/bin/kill")
                    .args(["-0", "--", &format!("-{pgid}")])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if !alive {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(!alive, "descendant process group {pgid} leaked");
        }
    }

    #[test]
    fn cached_path_reused_when_rc_and_etc_paths_unchanged_and_invalidated_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let etc = dir.path().join("etc");
        let paths_d = etc.join("paths.d");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&paths_d).unwrap();
        std::fs::write(home.join(".zshrc"), "export PATH=/opt/a/bin:$PATH\n").unwrap();
        std::fs::write(etc.join("paths"), "/usr/local/bin\n").unwrap();
        let cache = dir.path().join("cache").join("login-path.json");

        let mut probes = 0usize;
        let t0 = 1_700_000_000u64;
        let watch1 = watched_paths("/bin/zsh", Some(&home), None, None, &etc);
        let (first, hit1) = backend_path_with_cache(
            "/bin/zsh",
            "/usr/bin",
            Duration::from_secs(1),
            Some(&cache),
            &watch1,
            t0,
            |_, _| {
                probes += 1;
                Some("/opt/a/bin:/usr/bin".to_string())
            },
        );
        assert_eq!(first, "/opt/a/bin:/usr/bin");
        assert!(!hit1);
        assert_eq!(probes, 1);

        // Second call with unchanged files within max age hits cache without probing.
        let watch2 = watched_paths("/bin/zsh", Some(&home), None, None, &etc);
        let (second, hit2) = backend_path_with_cache(
            "/bin/zsh",
            "/usr/bin",
            Duration::from_secs(1),
            Some(&cache),
            &watch2,
            t0 + 60,
            |_, _| {
                probes += 1;
                Some("/should/not/be/called".to_string())
            },
        );
        assert_eq!(second, "/opt/a/bin:/usr/bin");
        assert!(hit2);
        assert_eq!(probes, 1);

        // Exceeding CACHE_MAX_AGE_SECS expires the cache even when stamps match
        // (catches changes in sourced files like ~/.cargo/env or brew shellenv).
        let (aged, hit_aged) = backend_path_with_cache(
            "/bin/zsh",
            "/usr/bin",
            Duration::from_secs(1),
            Some(&cache),
            &watch2,
            t0 + CACHE_MAX_AGE_SECS + 1,
            |_, _| {
                probes += 1;
                Some("/opt/aged/bin:/usr/bin".to_string())
            },
        );
        assert_eq!(aged, "/opt/aged/bin:/usr/bin");
        assert!(!hit_aged);
        assert_eq!(probes, 2);

        // Editing .zshrc invalidates the cache (length/mtime changes).
        std::fs::write(
            home.join(".zshrc"),
            "export PATH=/opt/b/bin:/opt/a/bin:$PATH\n",
        )
        .unwrap();
        let watch3 = watched_paths("/bin/zsh", Some(&home), None, None, &etc);
        let (third, hit3) = backend_path_with_cache(
            "/bin/zsh",
            "/usr/bin",
            Duration::from_secs(1),
            Some(&cache),
            &watch3,
            t0 + CACHE_MAX_AGE_SECS + 10,
            |_, _| {
                probes += 1;
                Some("/opt/b/bin:/opt/a/bin".to_string())
            },
        );
        assert_eq!(third, "/opt/b/bin:/opt/a/bin:/usr/bin");
        assert!(!hit3);
        assert_eq!(probes, 3);

        // Creating a previously absent .zprofile invalidates the cache.
        std::fs::write(home.join(".zprofile"), "export PATH=/opt/c/bin:$PATH\n").unwrap();
        let watch4 = watched_paths("/bin/zsh", Some(&home), None, None, &etc);
        let (fourth, hit4) = backend_path_with_cache(
            "/bin/zsh",
            "/usr/bin",
            Duration::from_secs(1),
            Some(&cache),
            &watch4,
            t0 + CACHE_MAX_AGE_SECS + 20,
            |_, _| {
                probes += 1;
                Some("/opt/c/bin".to_string())
            },
        );
        assert_eq!(fourth, "/opt/c/bin:/usr/bin");
        assert!(!hit4);
        assert_eq!(probes, 4);

        // Adding a file to /etc/paths.d invalidates the cache.
        std::fs::write(paths_d.join("99-extra"), "/opt/extra/bin\n").unwrap();
        let watch5 = watched_paths("/bin/zsh", Some(&home), None, None, &etc);
        let (fifth, hit5) = backend_path_with_cache(
            "/bin/zsh",
            "/usr/bin",
            Duration::from_secs(1),
            Some(&cache),
            &watch5,
            t0 + CACHE_MAX_AGE_SECS + 30,
            |_, _| {
                probes += 1;
                Some("/opt/extra/bin".to_string())
            },
        );
        assert_eq!(fifth, "/opt/extra/bin:/usr/bin");
        assert!(!hit5);
        assert_eq!(probes, 5);

        // Changing shell invalidates the cache even with identical stamps.
        let (sixth, hit6) = backend_path_with_cache(
            "/bin/bash",
            "/usr/bin",
            Duration::from_secs(1),
            Some(&cache),
            &watch5,
            t0 + CACHE_MAX_AGE_SECS + 40,
            |_, _| {
                probes += 1;
                Some("/opt/bash/bin".to_string())
            },
        );
        assert_eq!(sixth, "/opt/bash/bin:/usr/bin");
        assert!(!hit6);
        assert_eq!(probes, 6);
    }

    #[test]
    fn failed_probe_does_not_populate_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("login-path.json");
        let (res, hit) = backend_path_with_cache(
            "/bin/zsh",
            "/usr/bin",
            Duration::from_secs(1),
            Some(&cache),
            &[],
            1_700_000_000,
            |_, _| None,
        );
        assert_eq!(res, "/usr/bin");
        assert!(!hit);
        assert!(!cache.exists());
    }
}
