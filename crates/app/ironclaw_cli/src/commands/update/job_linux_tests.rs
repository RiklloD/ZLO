//! `job.rs`: the Linux desktop install's restart (`restart_linux_app`).

use std::cell::RefCell;

use super::stale_windows::{relaunch_waiter, runs_replaced};
use super::*;

#[test]
fn only_the_windows_own_backend_is_stopped_for_a_restart() {
    let home = tempfile::tempdir().expect("home");
    let paths = UpdatePaths::new(home.path());
    let pid_file = paths.desktop_backend_pid_file();
    assert_eq!(
        pid_file,
        home.path().join(ironclaw_config::DESKTOP_BACKEND_PID_FILE)
    );
    let backend = Path::new("/home/me/.local/share/zlo/app/zlo-backend");
    let runs = |exe: &'static str| move |pid: u32| (pid == 4242).then(|| PathBuf::from(exe));

    // No window ran a backend here.
    assert_eq!(window_backend_pid(&pid_file, backend, runs("/x")), None);

    std::fs::write(&pid_file, "4242\n").expect("pid");
    assert_eq!(
        window_backend_pid(&pid_file, backend, runs(backend.to_str().expect("utf8"))),
        Some(4242)
    );
    // Replaced by the install a moment ago: still that process.
    assert_eq!(
        window_backend_pid(
            &pid_file,
            backend,
            runs("/home/me/.local/share/zlo/app/zlo-backend (deleted)")
        ),
        Some(4242)
    );
    // A stale pid now taken by another program, or a gone process.
    assert_eq!(
        window_backend_pid(&pid_file, backend, runs("/usr/bin/vim")),
        None
    );
    assert_eq!(window_backend_pid(&pid_file, backend, |_| None), None);
    // Garbage, and pids that never name one backend.
    for text in ["", "abc", "0", "1"] {
        std::fs::write(&pid_file, text).expect("pid");
        assert_eq!(
            window_backend_pid(&pid_file, backend, |_| Some(backend.to_path_buf())),
            None,
            "{text:?}"
        );
    }
}

/// Linux: the backend that served the job is retired on every path, not
/// only when the window's pid file names it. A window that crashed (no pid
/// file) or a stale pid file left the old backend serving the old build.
#[test]
fn linux_install_retires_the_serving_backend_on_every_path() {
    let calls = RefCell::new(Vec::<String>::new());
    let go = |window: Option<u32>, serving: Option<u32>, service: bool| {
        calls.borrow_mut().clear();
        let restarted = restart_linux_app(
            window,
            serving,
            &mut |pid| {
                calls.borrow_mut().push(format!("terminate {pid}"));
                Ok(())
            },
            &mut |pid| {
                calls.borrow_mut().push(format!("retire {pid}"));
                true
            },
            &mut || {
                calls.borrow_mut().push("service".into());
                Ok(service)
            },
        )
        .expect("restart");
        (restarted, calls.borrow().clone())
    };
    // The window's own backend: the window restarts it; nothing retired twice.
    assert_eq!(
        go(Some(10), Some(10), false),
        (Restarted::ByWindow, vec!["terminate 10".to_string()])
    );
    // Another backend held on beside the window's.
    assert_eq!(
        go(Some(10), Some(11), false),
        (
            Restarted::ByWindow,
            vec!["terminate 10".to_string(), "retire 11".to_string()]
        )
    );
    // Service installed, no window: let systemd restart cleanly without
    // pre-killing its MainPID (which would cause a double restart).
    assert_eq!(
        go(None, Some(11), true),
        (Restarted::Service, vec!["service".to_string()])
    );
    // No window, no service: leave the sole serving backend alive so the
    // remote updater can still read the outcome and the box doesn't go dark.
    assert_eq!(
        go(None, Some(11), false),
        (Restarted::OpenWindow, vec!["service".to_string()])
    );
    // Nothing named the serving backend (an older backend started the job).
    assert_eq!(
        go(None, None, false),
        (Restarted::OpenWindow, vec!["service".to_string()])
    );
}

#[test]
fn only_a_window_on_the_replaced_binary_is_stale() {
    let window = Path::new("/home/me/.local/share/zlo/app/zlo");
    assert!(runs_replaced(
        Path::new("/home/me/.local/share/zlo/app/zlo (deleted)"),
        window
    ));
    // The new window, the backend, a dev build: none of them.
    assert!(!runs_replaced(window, window));
    assert!(!runs_replaced(
        Path::new("/home/me/.local/share/zlo/app/zlo-backend (deleted)"),
        window
    ));
    assert!(!runs_replaced(
        Path::new("/home/me/src/target/release/zlo (deleted)"),
        window
    ));
}

/// Drive the fallback with `alive[i]`: the stale pids the i-th look finds
/// (the last entry repeats). Answers (reopened, reopen calls, time slept).
fn fallback(alive: &[Vec<u32>], fail: Option<u32>) -> (Vec<u32>, Vec<u32>, Duration) {
    let looks = RefCell::new(0usize);
    let slept = RefCell::new(Duration::ZERO);
    let calls = RefCell::new(Vec::new());
    let reopened = reopen_stale_windows_with(
        Duration::from_secs(15),
        Duration::from_millis(500),
        &mut || {
            let mut n = looks.borrow_mut();
            let found = alive[(*n).min(alive.len() - 1)].clone();
            *n += 1;
            found
        },
        &mut |d| *slept.borrow_mut() += d,
        &mut |pid| {
            calls.borrow_mut().push(pid);
            if Some(pid) == fail {
                anyhow::bail!("no waiter");
            }
            Ok(())
        },
    );
    (reopened, calls.into_inner(), slept.into_inner())
}

/// A window that reopens by itself within the grace period is left to it:
/// never armed twice, never stopped.
#[test]
fn a_window_that_reopens_itself_is_not_reopened_again() {
    // None at all: no wait.
    assert_eq!(fallback(&[vec![]], None), (vec![], vec![], Duration::ZERO));
    // Gone after 4 s (8 looks): nothing armed, no more waiting.
    let mut alive = vec![vec![42]; 8];
    alive.push(vec![]);
    let (reopened, calls, slept) = fallback(&alive, None);
    assert!(reopened.is_empty() && calls.is_empty());
    assert_eq!(slept, Duration::from_secs(4));
}

/// A window still on the replaced binary after the grace period (older
/// than `relaunch.blood`, or hung) is reopened from here, once.
#[test]
fn a_window_that_outlives_the_grace_period_is_reopened() {
    let (reopened, calls, slept) = fallback(&[vec![42]], None);
    assert_eq!(slept, Duration::from_secs(15), "the full grace first");
    assert_eq!((reopened, calls), (vec![42], vec![42]));
    // One exited meanwhile; one could not be armed (it keeps running).
    let (reopened, calls, _) = fallback(&[vec![41, 42, 43], vec![42, 43]], Some(43));
    assert_eq!(calls, vec![42, 43]);
    assert_eq!(reopened, vec![42]);
}

#[test]
fn the_updaters_waiter_outlives_the_job_and_takes_no_shell_input() {
    let exe = Path::new("/home/me/my apps/zlo");
    let (program, args) = relaunch_waiter(42, exe, true, "zlo-relaunch-1-42");
    assert_eq!(program, "systemd-run");
    assert_eq!(
        &args[..4],
        ["--user", "--collect", "--quiet", "--unit=zlo-relaunch-1-42"]
    );
    assert_eq!(&args[args.len() - 2..], ["42", "/home/me/my apps/zlo"]);
    assert!(!args[6].contains("my apps"));
    let (program, args) = relaunch_waiter(42, exe, false, "u");
    assert_eq!(program, "/bin/sh");
    assert_eq!(args[0], "-c");
    assert!(args[1].contains("kill -KILL"));
}

#[test]
fn parse_gui_env_requires_a_display_and_drops_secrets() {
    let raw = b"HOME=/home/me\0WAYLAND_DISPLAY=wayland-0\0XDG_RUNTIME_DIR=/run/user/1000\0OPENAI_API_KEY=sk-secret\0";
    let env = stale_windows::parse_gui_env(raw).expect("has WAYLAND_DISPLAY");
    assert_eq!(
        env,
        vec![
            ("WAYLAND_DISPLAY".into(), "wayland-0".into()),
            ("XDG_RUNTIME_DIR".into(), "/run/user/1000".into()),
        ]
    );
    assert!(
        stale_windows::parse_gui_env(b"HOME=/home/me\0XDG_RUNTIME_DIR=/run/user/1000\0").is_none(),
        "no display variable must refuse to stop the window"
    );
}

#[test]
fn failed_desktop_restart_restores_binaries_assets_and_removes_new_files() {
    let tmp = tempfile::tempdir().expect("scratch");
    let dir = tmp.path().join("app");
    let stage = tmp.path().join("stage");
    std::fs::create_dir_all(dir.join("assets")).expect("app");
    std::fs::create_dir_all(stage.join("window/assets")).expect("stage");
    for path in ["zlo", "zlo-backend", "assets/old"] {
        std::fs::write(dir.join(path), "old").expect("old file");
    }
    for path in ["window/zlo", "zlo-backend", "window/assets/new"] {
        std::fs::write(stage.join(path), "new").expect("new file");
    }
    let kind = InstallKind::LinuxApp { dir: dir.clone() };
    let error = rollback::replace(&kind, &stage, || {
        install_linux_app(&dir, &stage)?;
        assert_eq!(std::fs::read(dir.join("zlo"))?, b"new");
        anyhow::bail!("window did not start")
    })
    .expect_err("restart fails");
    assert!(error.to_string().contains("restored"));
    for path in ["zlo", "zlo-backend", "assets/old"] {
        assert_eq!(std::fs::read(dir.join(path)).expect("restored"), b"old");
    }
    assert!(!dir.join("assets/new").exists());
}
