//! The virtual screen through the session layer, with stand-ins for the X
//! server, the bus and the window manager (nothing here opens a display).

use std::path::Path;
use std::time::Duration;

use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
use ironclaw_host_os::process::is_running;
use ironclaw_product_contracts::computer_use::ComputerUseSession;
use serde_json::json;

use crate::config::ComputerUseConfig;
use crate::engine::{Engine, EnginePlatform};
use crate::outcome::ComputerUseOutcome;
use crate::session::ComputerUse;
use crate::test_package::write_package;

/// Answers every call with its own pid, its display and the pid of an "app"
/// it left running in its process group.
const ENGINE: &str = r#"
sleep 300 >/dev/null 2>&1 &
app=$!
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"engine=%s app=%s display=%s bus=%s end"}]}}\n' "$id" "$$" "$app" "$DISPLAY" "$DBUS_SESSION_BUS_ADDRESS"
done
"#;

fn program(dir: &Path, name: &str, says: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let file = dir.join(name);
    let log = dir.join("log").display().to_string();
    let body = format!("#!/bin/sh\necho \"{name} $$\" >> '{log}'\n{says}\nexec sleep 300\n");
    std::fs::write(&file, body).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The pids `name` was started with, in order.
fn started(dir: &Path, name: &str) -> Vec<u32> {
    let log = std::fs::read_to_string(dir.join("log")).unwrap_or_default();
    let pid = |line: &str| line.strip_prefix(name)?.trim().parse().ok();
    log.lines().filter_map(pid).collect()
}

fn field<'a>(text: &'a str, name: &str) -> &'a str {
    let rest = text.split_once(name).unwrap().1;
    rest.split_once(' ').unwrap().0
}

async fn ends(pid: u32) {
    for _ in 0..100 {
        if !is_running(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{pid} still runs");
}

#[test]
fn only_a_backend_with_no_desktop_gives_virtual_screens() {
    let config = |display: Option<&str>| {
        ComputerUseConfig::from_lookup(|name| match name {
            "PATH" => Some("/usr/bin".to_string()),
            "DISPLAY" => display.map(str::to_string),
            _ => None,
        })
        .unwrap()
    };
    let path = config(None).virtual_screen.unwrap();
    assert!(path.starts_with("/usr/bin:/"), "{path}");
    assert_eq!(config(Some(":0")).virtual_screen, None);
}

#[tokio::test]
async fn a_screen_outlives_stop_is_replaced_when_it_dies_and_ends_with_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let programs = dir.path().join("programs");
    std::fs::create_dir(&programs).unwrap();
    program(&programs, "Xvfb", "echo 77");
    program(&programs, "dbus-daemon", "echo \"$5\"");
    program(&programs, "openbox", "");
    let package = dir.path().join("package");
    write_package(&package, "cua-driver", "generic", ENGINE, &[]);
    let engine = Engine::load(&package, None, EnginePlatform::current().unwrap()).unwrap();
    let config = ComputerUseConfig {
        stop_hold: Duration::ZERO,
        live_preview: false,
        virtual_screen: Some(programs.display().to_string()),
        ..ComputerUseConfig::default()
    };
    let cu = ComputerUse::from_engine(config, engine);
    let key = ComputerUseSession {
        tenant_id: TenantId::new("tenant").unwrap(),
        user_id: UserId::new("user").unwrap(),
        thread_id: ThreadId::new("thread").unwrap(),
    };
    let call = async || match cu.call(&key, "list_apps", json!({}), 65536).await {
        ComputerUseOutcome::Completed { text, .. } => text,
        other => panic!("{other:?}"),
    };
    let pid = |text: &str, name| field(text, name).parse::<u32>().unwrap();

    let first = call().await;
    assert!(first.contains("private virtual screen"), "{first}");
    // This package's catalog has no tool that opens an app.
    assert!(first.contains("this engine cannot open apps"), "{first}");
    assert_eq!(field(&first, "display="), ":77");
    let screen_dir = Path::new(field(&first, "bus=unix:path="))
        .parent()
        .unwrap()
        .to_path_buf();
    assert!(screen_dir.join("auth").is_file());

    // Stop ends the engine; its apps and their screen stay for the next call.
    cu.stop(&key).await;
    ends(pid(&first, "engine=")).await;
    assert!(is_running(pid(&first, "app=")));
    let second = call().await;
    assert_ne!(field(&second, "engine="), field(&first, "engine="));
    assert_eq!(field(&second, "bus="), field(&first, "bus="));
    assert_eq!(started(&programs, "Xvfb").len(), 1);

    // An X server that died takes the engine with it: both start again.
    let server = started(&programs, "Xvfb")[0];
    ironclaw_host_os::process::kill_group(i32::try_from(server).unwrap()).unwrap();
    // Not reaped, so still listed, until the next call looks at it.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let third = call().await;
    assert_ne!(field(&third, "engine="), field(&second, "engine="));
    assert_ne!(field(&third, "bus="), field(&second, "bus="));
    let servers = started(&programs, "Xvfb");
    assert_eq!(servers.len(), 2);

    cu.shutdown().await;
    ends(pid(&third, "engine=")).await;
    for name in ["Xvfb", "dbus-daemon", "openbox"] {
        for pid in started(&programs, name) {
            ends(pid).await;
        }
    }
    for _ in 0..100 {
        if !screen_dir.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!screen_dir.exists());
    // The stand-in apps are no X clients: nothing else ends them.
    for text in [&first, &second, &third] {
        let group = i32::try_from(pid(text, "engine=")).unwrap();
        ironclaw_host_os::process::kill_group(group).unwrap();
    }
}

/// The real programs and a real engine, by hand on a machine with no
/// desktop: `COMPUTER_USE_ENGINE_DIR=<package> cargo test ... -- --ignored
/// a_real_engine`. Needs GNOME Calculator.
#[tokio::test]
#[ignore = "needs Xvfb, a window manager, an engine package and GNOME Calculator"]
async fn a_real_engine_reads_and_clicks_an_app_on_a_real_screen() {
    let cu = ComputerUse::from_env(ComputerUseConfig::from_env().unwrap()).unwrap();
    let key = |thread: &str| ComputerUseSession {
        tenant_id: TenantId::new("tenant").unwrap(),
        user_id: UserId::new("user").unwrap(),
        thread_id: ThreadId::new(thread).unwrap(),
    };
    let (one, two) = (key("one"), key("two"));
    let call = async |key, tool: &str, args| match cu.call(key, tool, args, 1 << 20).await {
        ComputerUseOutcome::Completed { text, .. } => text,
        other => panic!("{tool}: {other:?}"),
    };
    let app = json!({"name": "gnome-calculator"});
    let opened = call(&one, "launch_app", app).await;
    assert!(opened.contains("computer_use_launch_app"), "{opened}");
    let mut windows = String::new();
    for _ in 0..40 {
        windows = call(&one, "list_windows", json!({})).await;
        if windows.contains("Calculator") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let number = |text: &str, name: &str| -> u64 {
        let digits = text.split_once(name).expect(name).1;
        let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap();
        digits[..end].parse().unwrap()
    };
    let (pid, window) = (number(&windows, "pid="), number(&windows, "window_id="));
    let read = |query: &str| json!({"pid": pid, "window_id": window, "query": query, "include_screenshot": false});
    let seven = call(&one, "get_window_state", read("7")).await;
    let snapshot = seven.split_once("snapshot_id=").unwrap().1;
    let snapshot = snapshot.split_whitespace().next().unwrap();
    let row = seven.lines().find(|l| l.contains("button \"7\"")).unwrap();
    let token = format!("{snapshot}:{}", number(row, "["));
    call(&one, "click", json!({"element_token": token})).await;

    // Another thread's screen is empty, and Stop keeps the first one's app.
    let other = call(&two, "list_windows", json!({})).await;
    assert!(!other.contains("Calculator"), "{other}");
    cu.stop(&one).await;
    tokio::time::sleep(cu.config().stop_hold).await;
    let after = call(&one, "get_window_state", read("7")).await;
    assert!(after.contains("value=\"7\""), "{after}");
    cu.shutdown().await;
}
