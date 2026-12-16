//! `job.rs`: the Linux desktop install's restart (`restart_linux_app`).

use std::cell::RefCell;

use super::*;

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
