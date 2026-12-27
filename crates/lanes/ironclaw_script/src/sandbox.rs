//! The closed box a program runs in: `bwrap` on Linux, `sandbox-exec` on
//! macOS, and resource limits everywhere (on Windows those of a job object,
//! see `ProcessGroup::limit`).
//!
//! It is the second of three layers. The compiler already refuses a script
//! any host access (`caps: []`), and every effect goes through the host; the
//! box is there for the day a hole is found in the compiler's checks.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use tokio::sync::OnceCell;

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// What a program may map: enough for the largest replies many times over.
pub(crate) const ADDRESS_SPACE_BYTES: u64 = 1024 * 1024 * 1024;
#[cfg(unix)]
const OPEN_FILES: u64 = 64;

/// What this computer can lock a program in with.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Bwrap(PathBuf),
    Seatbelt,
    /// Only the resource limits and the empty environment.
    Limits,
}

/// Finds out once what works here.
#[derive(Default)]
pub(crate) struct Sandbox {
    kind: OnceCell<Kind>,
}

impl Sandbox {
    /// The command that runs `program` in the box, with an empty environment
    /// and `folder` (empty, private) as its working directory.
    pub(crate) async fn command(
        &self,
        program: &Path,
        folder: &Path,
        timeout: Duration,
    ) -> io::Result<Command> {
        let kind = self.kind.get_or_init(detect).await;
        let mut command = boxed(kind, program)?;
        command.env_clear().current_dir(folder);
        // Windows starts nothing that uses its libraries without `SystemRoot`.
        if cfg!(windows)
            && let Some(root) = std::env::var_os("SystemRoot")
        {
            command.env("SystemRoot", root);
        }
        limit(&mut command, timeout, matches!(kind, Kind::Limits));
        Ok(command)
    }
}

async fn detect() -> Kind {
    let wanted = if cfg!(target_os = "linux") {
        ["/usr/bin/bwrap", "/usr/local/bin/bwrap", "/bin/bwrap"]
            .iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())
            .map(Kind::Bwrap)
    } else if cfg!(target_os = "macos") && Path::new(SANDBOX_EXEC).is_file() {
        Some(Kind::Seatbelt)
    } else {
        None
    };
    let Some(kind) = wanted else {
        tracing::debug!("no sandbox program here; scripts run under resource limits alone");
        return Kind::Limits;
    };
    match probe(&kind).await {
        Ok(()) => kind,
        Err(reason) => {
            tracing::debug!(?kind, %reason, "the sandbox does not start here; scripts run under resource limits alone");
            Kind::Limits
        }
    }
}

/// Runs a program that does nothing in the box. Where user namespaces are
/// switched off, `bwrap` is installed and cannot start.
async fn probe(kind: &Kind) -> Result<(), String> {
    let nothing = ["/usr/bin/true", "/bin/true"]
        .iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .ok_or("no `true` to try it with")?;
    let mut command = boxed(kind, nothing).map_err(|error| error.to_string())?;
    command
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    limit(&mut command, PROBE_TIMEOUT, false);
    let (child, _group) = crate::spawn::spawn(command)
        .await
        .map_err(|error| error.to_string())?;
    let output = tokio::time::timeout(PROBE_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "{}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

fn boxed(kind: &Kind, program: &Path) -> io::Result<Command> {
    Ok(match kind {
        Kind::Bwrap(bwrap) => bwrap_command(bwrap, program)?,
        Kind::Seatbelt => seatbelt_command(program)?,
        Kind::Limits => Command::new(program),
    })
}

/// Where the dynamic loader and the C library live, and nothing else of the
/// computer: no home, no `/etc` beyond the loader's cache, no `/proc`.
const LIBRARY_DIRS: [&str; 4] = ["/usr/lib", "/usr/lib64", "/usr/lib32", "/nix/store"];
const ROOT_LIBRARY_DIRS: [&str; 3] = ["/lib", "/lib64", "/lib32"];

fn bwrap_command(bwrap: &Path, program: &Path) -> io::Result<Command> {
    // It keeps its own name inside, for programs that go by it.
    let name = program.file_name().unwrap_or(OsStr::new("program"));
    let inside = Path::new("/").join(name);
    let mut command = Command::new(bwrap);
    command.args([
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--clearenv",
    ]);
    for dir in LIBRARY_DIRS {
        command.args(["--ro-bind-try", dir, dir]);
    }
    for dir in ROOT_LIBRARY_DIRS {
        match std::fs::read_link(dir) {
            // `/lib64 -> usr/lib64` on every system with a merged `/usr`.
            Ok(target) => {
                command.arg("--symlink").arg(target).arg(dir);
            }
            // A folder of its own, or not there: `-try` covers both.
            Err(_) => {
                command.args(["--ro-bind-try", dir, dir]);
            }
        }
    }
    command
        .args(["--ro-bind-try", "/etc/ld.so.cache", "/etc/ld.so.cache"])
        .args(["--dev", "/dev"])
        .args(["--dir", "/box"])
        .arg("--ro-bind")
        .arg(program)
        .arg(&inside)
        .args(["--remount-ro", "/", "--chdir", "/box", "--"])
        .arg(&inside);
    Ok(command)
}

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Deny everything, then allow what the loader reads to start a program.
const SEATBELT_PROFILE: &str = r#"(version 1)
(deny default)
(allow process-exec (literal (param "PROGRAM")))
(allow file-read* (literal (param "PROGRAM")))
(allow file-read-metadata)
(allow file-read*
    (literal "/")
    (literal "/dev/null")
    (literal "/dev/random")
    (literal "/dev/urandom")
    (subpath "/usr/lib")
    (subpath "/System/Library")
    (subpath "/System/Volumes/Preboot/Cryptexes")
    (subpath "/private/var/db/dyld"))
(allow sysctl-read)
(allow process-info* (target self))
(allow signal (target self))
"#;

fn seatbelt_command(program: &Path) -> io::Result<Command> {
    // Seatbelt compares real paths, and `/var` is a link to `/private/var`.
    let program = ironclaw_host_os::file::real_path(&program)?;
    let mut definition = std::ffi::OsString::from("PROGRAM=");
    definition.push(&program);
    let mut command = Command::new(SANDBOX_EXEC);
    command
        .arg("-D")
        .arg(definition)
        .args(["-p", SEATBELT_PROFILE])
        .arg(&program);
    Ok(command)
}

/// Resource limits, set in the child before the program starts. `alone`: no
/// sandbox program stands in between, which would have to start a process of
/// its own.
#[cfg(unix)]
fn limit(command: &mut Command, timeout: Duration, alone: bool) {
    let cpu_seconds = timeout.as_secs().saturating_add(1);
    // SAFETY: between fork and exec the closure only calls `getrlimit`,
    // `setrlimit` and `prctl` on values it owns; it neither allocates nor
    // takes a lock.
    unsafe {
        command.pre_exec(move || {
            // The resource's type differs between C libraries, so this is a
            // macro and not a function.
            macro_rules! cap {
                ($resource:expr, $value:expr) => {{
                    let mut now = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    if libc::getrlimit($resource, &mut now) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    // Never above what we have: raising it is refused.
                    let value = now.rlim_max.min($value as libc::rlim_t);
                    now.rlim_cur = value;
                    now.rlim_max = value;
                    libc::setrlimit($resource, &now)
                }};
            }
            if cap!(libc::RLIMIT_CORE, 0) != 0
                || cap!(libc::RLIMIT_CPU, cpu_seconds) != 0
                || cap!(libc::RLIMIT_NOFILE, OPEN_FILES) != 0
            {
                return Err(io::Error::last_os_error());
            }
            // macOS knows this one and may refuse it: the program is
            // boxed in there and still bounded in time.
            if cap!(libc::RLIMIT_AS, ADDRESS_SPACE_BYTES) != 0 && cfg!(target_os = "linux") {
                return Err(io::Error::last_os_error());
            }
            if alone {
                // No files written and no process or thread started.
                if cap!(libc::RLIMIT_FSIZE, 0) != 0 || cap!(libc::RLIMIT_NPROC, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            #[cfg(target_os = "linux")]
            {
                let on: libc::c_ulong = 1;
                let off: libc::c_ulong = 0;
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, on, off, off, off) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// Set on the started program instead: `ProcessGroup::limit`.
#[cfg(not(unix))]
fn limit(_command: &mut Command, _timeout: Duration, _alone: bool) {}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    use super::*;

    /// A profile this macOS refuses would run every script outside the box,
    /// with no more than a debug line to say so.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn the_seatbelt_profile_starts_a_program_here() {
        assert!(matches!(detect().await, Kind::Seatbelt), "no box");
    }
}
