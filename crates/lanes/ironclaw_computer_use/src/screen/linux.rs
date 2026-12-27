//! The virtual screen itself: its programs, its cookie, its folder.

use std::ffi::OsStr;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ironclaw_host_os::process::{self, GroupCommand as _};
use ironclaw_host_os::program::on_path;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::{Child, Command};

use crate::error::ComputerUseError;

/// Window managers that work without a desktop around them, best first.
const WINDOW_MANAGERS: [&str; 5] = ["openbox", "xfwm4", "marco", "metacity", "icewm"];
const SCREEN: &str = "1600x900x24";
/// How long the X server and the bus each get to say they are up.
const START_TIMEOUT: Duration = Duration::from_secs(10);
const ACCESSIBILITY_TIMEOUT: Duration = Duration::from_secs(3);
const DIR_PREFIX: &str = "zlo-screen-";
/// What the screen's programs keep of the backend's environment. No
/// provider key or token reaches them.
const KEPT_ENV: &[&str] = &[
    "HOME", "USER", "LOGNAME", "PATH", "LANG", "LC_ALL", "LC_CTYPE", "TMPDIR",
];

struct Programs {
    server: PathBuf,
    bus: PathBuf,
    manager: PathBuf,
}

impl Programs {
    fn find(path: &OsStr) -> Option<Self> {
        let find = |name: &str| on_path(Some(path), name);
        Some(Self {
            server: find("Xvfb")?,
            bus: find("dbus-daemon")?,
            manager: WINDOW_MANAGERS.iter().find_map(|name| find(name))?,
        })
    }
}

/// The programs a screen needs are installed.
pub(crate) fn available(path: &OsStr) -> bool {
    Programs::find(path).is_some()
}

/// One program of the screen, ended with its whole group.
struct Program(Child);

impl Drop for Program {
    fn drop(&mut self) {
        // `group_of` is `None` once the leader was reaped: its id could
        // name another group by then.
        if let Some(group) = process::group_of(&self.0)
            && let Err(error) = process::kill_group(group)
        {
            tracing::debug!(%error, "virtual screen program not killed");
        }
    }
}

pub(crate) struct VirtualScreen {
    /// The X server first.
    programs: Vec<Program>,
    env: Vec<(String, String)>,
    dir: ScreenDir,
}

impl VirtualScreen {
    /// Start a screen with the programs found on `path`; `None` when one
    /// of them is not installed. Dropped half-way (a Stop), it takes
    /// down what it had started.
    pub(crate) async fn start(path: &OsStr) -> Result<Option<Self>, ComputerUseError> {
        let Some(programs) = Programs::find(path) else {
            return Ok(None);
        };
        let dir = ScreenDir::create().map_err(ComputerUseError::io)?;
        let auth = dir.0.join("auth");
        write_cookie(&auth).map_err(ComputerUseError::io)?;
        let mut screen = Self {
            programs: Vec::new(),
            env: Vec::new(),
            dir,
        };

        // The server picks a free display itself and says which.
        let mut server = screen.command(&programs.server);
        server
            .args(["-displayfd", "1", "-screen", "0", SCREEN])
            .args(["-nolisten", "tcp", "-noreset", "-auth"])
            .arg(&auth);
        let display: u32 = screen
            .spawn_and_read_line(server)
            .await?
            .parse()
            .map_err(|_error| ComputerUseError::Protocol)?;
        let bus_address = format!("unix:path={}", screen.dir.0.join("bus").display());
        screen.env = [
            ("DISPLAY", format!(":{display}")),
            ("XAUTHORITY", auth.display().to_string()),
            ("XDG_RUNTIME_DIR", screen.dir.0.display().to_string()),
            ("DBUS_SESSION_BUS_ADDRESS", bus_address.clone()),
            ("XDG_SESSION_TYPE", "x11".to_string()),
            ("XDG_CURRENT_DESKTOP", file_name(&programs.manager)),
            // An app that prefers Wayland would open nowhere.
            ("GDK_BACKEND", "x11".to_string()),
            ("QT_QPA_PLATFORM", "xcb".to_string()),
            // No mounted network shares inside a folder that is deleted.
            ("GVFS_DISABLE_FUSE", "1".to_string()),
        ]
        .map(|(name, value)| (name.to_string(), value))
        .into();

        let mut bus = screen.command(&programs.bus);
        bus.args(["--session", "--nofork", "--nopidfile", "--nosyslog"])
            .arg(format!("--address={bus_address}"))
            .arg("--print-address=1");
        screen.spawn_and_read_line(bus).await?;
        screen.start_accessibility(path).await;
        let manager = screen.command(&programs.manager);
        screen.spawn(manager)?;
        Ok(Some(screen))
    }

    /// What puts a program on this screen.
    pub(crate) fn env(&self) -> &[(String, String)] {
        &self.env
    }

    /// The X server still runs; without it everything on the screen is
    /// gone.
    pub(crate) fn alive(&mut self) -> bool {
        self.programs
            .first_mut()
            .is_some_and(|server| matches!(server.0.try_wait(), Ok(None)))
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command.env_clear().current_dir(&self.dir.0);
        for name in KEPT_ENV {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .lead_group();
        command
    }

    fn spawn(&mut self, mut command: Command) -> Result<&mut Child, ComputerUseError> {
        let child = command
            .spawn()
            .map_err(|error| ComputerUseError::Spawn { kind: error.kind() })?;
        self.programs.push(Program(child));
        match self.programs.last_mut() {
            Some(program) => Ok(&mut program.0),
            None => Err(ComputerUseError::Exited),
        }
    }

    /// Start a program that prints one line once it is up.
    async fn spawn_and_read_line(
        &mut self,
        mut command: Command,
    ) -> Result<String, ComputerUseError> {
        command.stdout(Stdio::piped());
        let stdout = self.spawn(command)?.stdout.take();
        let stdout = stdout.ok_or(ComputerUseError::Exited)?;
        let mut line = String::new();
        let mut stdout = BufReader::new(stdout.take(4096));
        tokio::time::timeout(START_TIMEOUT, stdout.read_line(&mut line))
            .await
            .map_err(|_elapsed| ComputerUseError::Timeout)?
            .map_err(ComputerUseError::io)?;
        match line.trim() {
            "" => Err(ComputerUseError::Exited),
            line => Ok(line.to_string()),
        }
    }

    /// The service engines read apps through. The bus would start it on
    /// demand, but SELinux (Fedora) refuses that to a bus started by a
    /// person's program. Without it the engine still has the pictures.
    async fn start_accessibility(&mut self, path: &OsStr) {
        let Some(launcher) = on_path(Some(path), "at-spi-bus-launcher") else {
            tracing::debug!("no accessibility service found for the virtual screen");
            return;
        };
        let mut launcher = self.command(&launcher);
        launcher.arg("--launch-immediately");
        if let Err(error) = self.spawn(launcher) {
            tracing::debug!(%error, "accessibility service did not start");
            return;
        }
        let socket_dir = self.dir.0.join("at-spi");
        let up = async {
            while !std::fs::read_dir(&socket_dir).is_ok_and(|mut dir| dir.next().is_some()) {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        };
        if tokio::time::timeout(ACCESSIBILITY_TIMEOUT, up)
            .await
            .is_err()
        {
            tracing::debug!("accessibility service not up in time");
        }
        if let Some(registry) = on_path(Some(path), "at-spi2-registryd") {
            let registry = self.command(&registry);
            if let Err(error) = self.spawn(registry) {
                tracing::debug!(%error, "accessibility registry did not start");
            }
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// An X authority file with one cookie, for any display: the server
/// takes no client without it, and reads it before it has a number.
fn write_cookie(path: &Path) -> std::io::Result<()> {
    const NAME: &[u8] = b"MIT-MAGIC-COOKIE-1";
    const ANY_HOST: u16 = 0xffff;
    let cookie = uuid::Uuid::new_v4().into_bytes();
    let mut entry = Vec::new();
    entry.extend(ANY_HOST.to_be_bytes());
    for field in [b"".as_slice(), b"", NAME, &cookie] {
        // Each at most 18 bytes.
        entry.extend((field.len() as u16).to_be_bytes());
        entry.extend(field);
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(&entry)
}

/// The screen's runtime folder (`XDG_RUNTIME_DIR` of what runs on it).
/// Named after this process, so a later one can tell it was left behind.
struct ScreenDir(PathBuf);

impl ScreenDir {
    fn create() -> std::io::Result<Self> {
        let parent = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute() && dir.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        sweep(&parent);
        let id = uuid::Uuid::new_v4().simple().to_string();
        let name = format!("{DIR_PREFIX}{}-{id:.8}", std::process::id());
        let dir = parent.join(name);
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for ScreenDir {
    /// Its programs were just killed and may still be letting go of it:
    /// deleted a moment later, off this thread. What that misses, the
    /// next screen sweeps.
    fn drop(&mut self) {
        let dir = std::mem::take(&mut self.0);
        let started = std::thread::Builder::new()
            .name("zlo-screen-cleanup".to_string())
            .spawn(move || {
                for _ in 0..5 {
                    std::thread::sleep(Duration::from_millis(400));
                    if remove_dir(&dir).is_ok() {
                        return;
                    }
                }
                tracing::debug!(dir = %dir.display(), "virtual screen folder left behind");
            });
        if let Err(error) = started {
            tracing::debug!(%error, "virtual screen folder not deleted yet");
        }
    }
}

/// Delete the folders of screens whose ZLO is gone.
fn sweep(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return; // silent-ok: only tidying up
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let owner = name
            .to_str()
            .and_then(|name| name.strip_prefix(DIR_PREFIX))
            .and_then(|rest| rest.split('-').next())
            .and_then(|pid| pid.parse::<u32>().ok());
        if owner.is_some_and(|pid| !process::is_running(pid))
            && let Err(error) = remove_dir(&entry.path())
        {
            tracing::debug!(%error, "stale virtual screen folder not deleted");
        }
    }
}

/// Delete `dir`, but nothing on another file system: desktop services
/// mount the person's own documents and network shares inside a runtime
/// folder, and deleting through such a mount would delete those files.
/// Links are removed, never followed.
fn remove_dir(dir: &Path) -> std::io::Result<()> {
    fn clear(dir: &Path, device: u64) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.dev() != device {
                return Err(std::io::ErrorKind::CrossesDevices.into());
            }
            if meta.is_dir() {
                clear(&path, device)?;
            } else {
                std::fs::remove_file(&path)?;
            }
        }
        std::fs::remove_dir(dir)
    }
    let meta = match std::fs::symlink_metadata(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        meta => meta?,
    };
    if !meta.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    clear(dir, meta.dev())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_needs_every_program() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().as_os_str();
        for (name, enough) in [("Xvfb", false), ("dbus-daemon", false), ("metacity", true)] {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o755)
                .open(dir.path().join(name))
                .unwrap();
            assert_eq!(available(path), enough, "{name}");
        }
    }

    #[test]
    fn the_cookie_is_private_and_for_any_display() {
        let dir = tempfile::tempdir().unwrap();
        let auth = dir.path().join("auth");
        write_cookie(&auth).unwrap();
        let bytes = std::fs::read(&auth).unwrap();
        assert_eq!(&bytes[..8], &[0xff, 0xff, 0, 0, 0, 0, 0, 18]);
        assert_eq!(&bytes[8..26], b"MIT-MAGIC-COOKIE-1");
        assert_eq!((&bytes[26..28], bytes.len()), (&[0u8, 16][..], 44));
        let mode = std::fs::metadata(&auth).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn cleanup_never_follows_a_link_and_sweeps_only_dead_owners() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("kept");
        std::fs::create_dir(&kept).unwrap();
        std::fs::write(kept.join("file"), "x").unwrap();
        let live = dir
            .path()
            .join(format!("{DIR_PREFIX}{}-a", std::process::id()));
        // Above the largest process id Linux hands out.
        let dead = dir.path().join(format!("{DIR_PREFIX}4194305-b"));
        for screen in [&live, &dead] {
            std::fs::create_dir_all(screen.join("sub")).unwrap();
            std::os::unix::fs::symlink(&kept, screen.join("sub/link")).unwrap();
        }
        sweep(dir.path());
        assert!(live.is_dir() && !dead.exists());
        assert!(kept.join("file").is_file());
    }
}
