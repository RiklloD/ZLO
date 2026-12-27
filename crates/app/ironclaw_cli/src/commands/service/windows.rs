//! The Windows side of `zlo service`: a program that starts when the person
//! signs in and keeps `serve` running.
//!
//! Real Windows services run as another account or need the person's
//! password, and a logon task needs an administrator, so ZLO uses what every
//! per-user app uses: a value under `HKCU\…\CurrentVersion\Run`, which also
//! shows up in Settings > Apps > Startup. It starts `zlo service run`
//! without a window. That supervisor reads `service.json` (what to run, with
//! which data folder), restarts `serve` when it ends, and stops it when
//! [`STOP_NAME`] is set. That name exists exactly while a supervisor runs,
//! so it is also how the other verbs see that the service runs.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use ironclaw_host_os::process::{self, GroupCommand as _};
use ironclaw_host_os::stop;
use serde::{Deserialize, Serialize};

use super::{ServiceCommandRunner, ServiceState, restart_generic, status_label};
use crate::context::RebornCliContext;
use crate::serve_invocation::ServeInvocation;

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
/// The entry's name, as Settings shows it.
const RUN_VALUE: &str = "ZLO backend";
/// Windows starts no `Run` command longer than this.
const RUN_COMMAND_LIMIT: usize = 260;
const STOP_NAME: &str = "zlo-service-stop";
/// How long `serve` gets to stop before it is ended.
const STOP_GRACE: Duration = Duration::from_secs(20);
/// The pause before `serve` is started again, as systemd's `RestartSec`.
const RESTART_PAUSE: Duration = Duration::from_secs(3);

/// What the supervisor runs: `service.json`.
#[derive(Debug, Serialize, Deserialize)]
struct Definition {
    exe: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
    working_directory: PathBuf,
    logs: PathBuf,
}

/// `%LOCALAPPDATA%\ZLO`: facts about this computer, not data to back up.
fn folder() -> Result<PathBuf> {
    let local = match std::env::var_os("LOCALAPPDATA").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => super::home_dir()?.join("AppData").join("Local"),
    };
    Ok(local.join("ZLO"))
}

pub(super) fn definition_file() -> Result<PathBuf> {
    Ok(folder()?.join("service.json"))
}

fn read_definition() -> Result<Definition> {
    let file = definition_file()?;
    let text = std::fs::read(&file)
        .with_context(|| format!("read {}; run `zlo service install` first", file.display()))?;
    serde_json::from_slice(&text).with_context(|| format!("read {}", file.display()))
}

fn reg() -> Command {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Command::new(PathBuf::from(root).join(r"System32\reg.exe"))
}

/// The command Windows runs at sign-in. `conhost --headless` gives the
/// console program its console without showing a window for it.
fn run_command(exe: &Path) -> Result<String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()); // silent-ok: every Windows has it there
    let command = format!(
        r#"{root}\System32\conhost.exe --headless "{}" service run --detach"#,
        exe.display()
    );
    if command.chars().count() > RUN_COMMAND_LIMIT {
        bail!(
            "{} is too long a path for a program that starts at sign-in; install ZLO in a shorter one",
            exe.display()
        );
    }
    Ok(command)
}

/// Whether the sign-in entry exists. `reg query` fails when it does not,
/// which is no error here.
fn is_installed(runner: &mut dyn ServiceCommandRunner) -> Result<bool> {
    let entry =
        runner.run_capture_checked("reg query", reg().args(["query", RUN_KEY, "/v", RUN_VALUE]));
    if let Err(error) = &entry {
        tracing::debug!(%error, "no sign-in entry for the ZLO backend");
    }
    Ok(entry.is_ok() && definition_file()?.is_file())
}

pub(super) fn install_with_runner(
    context: &RebornCliContext,
    invocation: &ServeInvocation,
    runner: &mut dyn ServiceCommandRunner,
) -> Result<()> {
    let home = context.boot_config().home().path();
    let logs = home.join("logs");
    std::fs::create_dir_all(&logs).with_context(|| format!("create {}", logs.display()))?;
    let definition = Definition {
        exe: invocation.exe.clone(),
        args: invocation.args.clone(),
        env: invocation.env.clone(),
        working_directory: super::ensure_service_working_directory(home)?,
        logs,
    };
    let command = run_command(&definition.exe)?;
    let file = definition_file()?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    super::write_atomic(&file, &serde_json::to_vec_pretty(&definition)?)?;
    runner.run_checked(
        "reg add",
        reg().args([
            "add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &command, "/f",
        ]),
    )?;
    println!("Installed the ZLO backend; it starts when you sign in.");
    println!("  Definition: {}", file.display());
    if stop::is_listening(STOP_NAME) {
        println!("  It is running; it keeps the OLD definition until `zlo service restart`.");
    } else {
        println!("  Start it now: zlo service start");
    }
    Ok(())
}

pub(super) fn start_with_runner(runner: &mut dyn ServiceCommandRunner) -> Result<()> {
    if !is_installed(runner)? {
        bail!("Service not installed. Run `zlo service install` first.");
    }
    if stop::is_listening(STOP_NAME) {
        println!("Service is already running");
        return Ok(());
    }
    let exe = read_definition()?.exe;
    runner.run_checked(
        "zlo service run",
        Command::new(exe)
            .args(["service", "run", "--detach"])
            .apart(),
    )?;
    println!("Service started");
    Ok(())
}

pub(super) fn stop_with_runner(runner: &mut dyn ServiceCommandRunner) -> Result<()> {
    if !end_supervisor()? {
        let state = if is_installed(runner)? {
            "not running"
        } else {
            "not installed"
        };
        println!("Service is {state}");
        return Ok(());
    }
    println!("Service stopped");
    Ok(())
}

/// Ask the supervisor to stop and wait until it is gone. `false` when none
/// ran.
fn end_supervisor() -> Result<bool> {
    if !stop::request_named(STOP_NAME).context("ask the ZLO service to stop")? {
        return Ok(false);
    }
    let deadline = std::time::Instant::now() + STOP_GRACE + Duration::from_secs(10);
    while stop::is_listening(STOP_NAME) {
        if std::time::Instant::now() >= deadline {
            bail!("the ZLO service did not stop in time");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(true)
}

pub(super) fn restart_with_runner(runner: &mut dyn ServiceCommandRunner) -> Result<()> {
    let installed = is_installed(runner)?;
    restart_generic(
        runner,
        installed,
        stop::is_listening(STOP_NAME),
        stop_with_runner,
        start_with_runner,
    )
}

pub(super) fn status_with_runner(runner: &mut dyn ServiceCommandRunner) -> Result<()> {
    let installed = is_installed(runner)?;
    println!(
        "Service: {}",
        status_label(installed, stop::is_listening(STOP_NAME))
    );
    println!("Definition: {}", definition_file()?.display());
    Ok(())
}

pub(super) fn current_state_with_runner(
    runner: &mut dyn ServiceCommandRunner,
) -> Result<ServiceState> {
    let installed = is_installed(runner)?;
    Ok(ServiceState::from_installed_running(
        installed,
        stop::is_listening(STOP_NAME),
    ))
}

pub(super) fn uninstall_with_runner(runner: &mut dyn ServiceCommandRunner) -> Result<()> {
    let was_installed = is_installed(runner)?;
    end_supervisor()?;
    if was_installed {
        runner.run_checked(
            "reg delete",
            reg().args(["delete", RUN_KEY, "/v", RUN_VALUE, "/f"]),
        )?;
    }
    let file = definition_file()?;
    match std::fs::remove_file(&file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("remove {}", file.display()))
        }
        _ => {
            println!("Service uninstalled");
            Ok(())
        }
    }
}

// ── The supervisor ──────────────────────────────────────────────

/// `zlo service run --detach`: start the supervisor without a window, on its
/// own, and return once it is there.
pub(super) fn run_detached() -> Result<()> {
    if stop::is_listening(STOP_NAME) {
        return Ok(());
    }
    let exe = std::env::current_exe().context("find this program")?;
    let mut command = Command::new(exe);
    command
        .args(["service", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut supervisor = command
        .detach()
        .spawn()
        // Inside something that lets no program leave it.
        .or_else(|_| command.apart().spawn())
        .context("start the ZLO service")?;
    for _ in 0..100 {
        if stop::is_listening(STOP_NAME) {
            return Ok(());
        }
        if let Some(status) = supervisor.try_wait().context("watch the ZLO service")? {
            bail!("the ZLO service ended at once ({status})");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("the ZLO service did not start in time")
}

/// `zlo service run`: keep `serve` running until asked to stop.
pub(super) fn run() -> Result<()> {
    let definition = read_definition()?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start the ZLO service")?
        .block_on(supervise(&definition))
}

async fn supervise(definition: &Definition) -> Result<()> {
    let pid_file = folder()?.join("service.pid");
    end_leftover(&pid_file).await;
    let mut asked = std::pin::pin!(stop::requested_as(STOP_NAME));
    loop {
        let mut serve = tokio::process::Command::from(serve_command(definition)?);
        let mut child = serve.lead_group().spawn().context("start `zlo serve`")?;
        let group = process::group_of(&child);
        // An update started by the backend goes on while it is replaced.
        if let Some(group) = group
            && let Err(error) = process::let_leave(group)
        {
            tracing::debug!(%error, "an update will end with the backend");
        }
        if let Some(pid) = child.id()
            && let Err(error) = std::fs::write(&pid_file, pid.to_string())
        {
            tracing::debug!(%error, "could not note the backend's process id");
        }
        tokio::select! {
            asked = &mut asked => {
                if let Some(pid) = child.id() {
                    end_backend(pid).await;
                }
                if let Some(group) = group {
                    process::kill_group(group).context("end `zlo serve`")?;
                }
                child.wait().await.context("wait for `zlo serve`")?;
                return asked.context("listen for `zlo service stop`");
            }
            ended = child.wait() => {
                ended.context("wait for `zlo serve`")?;
            }
        }
        tokio::select! {
            asked = &mut asked => return asked.context("listen for `zlo service stop`"),
            () = tokio::time::sleep(RESTART_PAUSE) => {}
        }
    }
}

fn serve_command(definition: &Definition) -> Result<Command> {
    let log = |name: &str| {
        let file = definition.logs.join(name);
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .with_context(|| format!("open {}", file.display()))
    };
    let mut command = Command::new(&definition.exe);
    command
        .args(&definition.args)
        .envs(definition.env.iter().map(|(name, value)| (name, value)))
        .current_dir(&definition.working_directory)
        .stdin(Stdio::null())
        .stdout(log("serve.stdout.log")?)
        .stderr(log("serve.stderr.log")?);
    Ok(command)
}

/// Ask a backend to stop and give it [`STOP_GRACE`].
async fn end_backend(pid: u32) {
    match stop::request(pid) {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => tracing::debug!(%error, "could not ask the backend to stop"),
    }
    let deadline = tokio::time::Instant::now() + STOP_GRACE;
    while process::is_running(pid) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A supervisor that was ended by force leaves its backend behind, which
/// would keep the port. The process id cannot mean another program: only a
/// ZLO backend listens under it.
async fn end_leftover(pid_file: &Path) {
    let Ok(text) = std::fs::read_to_string(pid_file) else {
        return; // silent-ok: no backend was started yet
    };
    if let Ok(pid) = text.trim().parse::<u32>() {
        end_backend(pid).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_in_command_quotes_the_program_and_keeps_to_windows_limit() {
        let command = run_command(Path::new(r"C:\Users\A B\ZLO\bin\zlo.exe")).unwrap();
        assert!(
            command.ends_with(
                r#"\System32\conhost.exe --headless "C:\Users\A B\ZLO\bin\zlo.exe" service run --detach"#
            ),
            "{command}"
        );
        let long = format!(r"C:\{}\zlo.exe", "a".repeat(250));
        assert!(run_command(Path::new(&long)).is_err());
    }

    /// `serve` ends by itself, is started again, and is ended on request.
    #[tokio::test]
    async fn the_backend_is_started_again_until_the_service_is_stopped() {
        let _lock = crate::runtime::test_env::lock_runtime_env();
        let dir = tempfile::tempdir().unwrap();
        let before = std::env::var_os("LOCALAPPDATA");
        // SAFETY: the lock above keeps other tests off the environment.
        unsafe { std::env::set_var("LOCALAPPDATA", dir.path()) };
        std::fs::create_dir_all(folder().unwrap()).unwrap();
        let definition = Definition {
            exe: "cmd.exe".into(),
            args: ["/D", "/C", "echo started"].map(String::from).to_vec(),
            env: Vec::new(),
            working_directory: dir.path().into(),
            logs: dir.path().into(),
        };
        let log = dir.path().join("serve.stdout.log");
        let supervisor = supervise(&definition);
        let stopper = async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
            loop {
                let starts = std::fs::read_to_string(&log)
                    .unwrap_or_default()
                    .lines()
                    .count();
                if starts >= 2 {
                    break;
                }
                assert!(tokio::time::Instant::now() < deadline, "not started again");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(stop::request_named(STOP_NAME).unwrap());
        };
        let (ended, ()) = tokio::join!(supervisor, stopper);
        // SAFETY: as above.
        unsafe {
            match before {
                Some(value) => std::env::set_var("LOCALAPPDATA", value),
                None => std::env::remove_var("LOCALAPPDATA"),
            }
        }
        ended.unwrap();
        assert!(!stop::is_listening(STOP_NAME));
    }
}
