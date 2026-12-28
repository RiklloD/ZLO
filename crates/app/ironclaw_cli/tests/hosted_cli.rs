//! `zlo hosted` through the real binary, with fake `claude` and `agy` on an
//! isolated `PATH` and `HOME`: no real CLI, account or cloud session is ever
//! reached. Interactive launches get a pseudo-terminal of their own.
#![cfg(unix)]

use std::io::{Read as _, Write as _};
use std::os::fd::{FromRawFd as _, OwnedFd};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const PLAN: &str = r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","email":"someone@example.com","orgId":"org-1","subscriptionType":"max"}"#;
const API_KEY: &str = r#"{"loggedIn":true,"authMethod":"api_key","apiProvider":"firstParty","subscriptionType":null,"apiKeySource":"ANTHROPIC_API_KEY"}"#;

/// `auth status` answers with `~/auth.json`; anything else is recorded in
/// `~/launch.txt`. Shell builtins only, as `PATH` holds just the fakes.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
if [ "$1" = auth ]; then
  while IFS= read -r line; do echo "$line"; done < "$HOME/auth.json"
  exit 0
fi
{
  for a in "$@"; do echo "arg:$a"; done
  if [ -t 0 ]; then
    echo "stdin is a terminal"
  else
    while IFS= read -r line || [ -n "$line" ]; do echo "stdin:$line"; done
  fi
  echo "key:${ANTHROPIC_API_KEY-unset}"
  echo "url:${ANTHROPIC_BASE_URL-unset}"
  echo "bedrock:${CLAUDE_CODE_USE_BEDROCK-unset}"
} > "$HOME/launch.txt"
echo "${CLAUDE_CODE_ASK_BEFORE_CLOUD_UPLOAD-asks}" > "$HOME/upload.txt"
echo '{"type":"result","fake":true}'
exit "${LC_FAKE_EXIT:-0}"
"#;

const FAKE_AGY: &str = r#"#!/bin/sh
echo "$@" >> "$HOME/launch.txt"
echo "Signed in as someone@example.com (Google OAuth)."
"#;

struct Fixture {
    home: tempfile::TempDir,
}

impl Fixture {
    fn new(auth: &str) -> Self {
        let home = tempfile::tempdir().expect("tmp");
        let bin = home.path().join("bin");
        std::fs::create_dir(&bin).expect("bin");
        write_script(&bin.join("claude"), FAKE_CLAUDE);
        write_script(&bin.join("agy"), FAKE_AGY);
        std::fs::write(home.path().join("auth.json"), format!("{auth}\n")).expect("auth");
        Self { home }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zlo"));
        command
            .env_clear()
            .env("PATH", self.home.path().join("bin"))
            .env("HOME", self.home.path())
            .env("IRONCLAW_DISABLE_OS_KEYCHAIN", "1")
            .current_dir(self.home.path())
            .stdin(Stdio::null())
            .arg("hosted")
            .args(args);
        command
    }

    /// Runs `zlo hosted <args>` on a terminal; what it showed goes with it.
    fn run_in_terminal(&self, args: &[&str]) -> (std::process::ExitStatus, String) {
        let (mut screen, terminal) = open_terminal();
        let mut child = self
            .command(args)
            .stdin(terminal.try_clone().expect("dup"))
            .stdout(terminal.try_clone().expect("dup"))
            .stderr(terminal)
            .spawn()
            .expect("run zlo");
        let mut shown = Vec::new();
        // Linux ends a terminal nobody holds open any more with an error.
        let mut chunk = [0; 4096];
        while let Ok(read @ 1..) = screen.read(&mut chunk) {
            shown.extend_from_slice(&chunk[..read]);
        }
        let status = child.wait().expect("wait");
        (status, String::from_utf8_lossy(&shown).into_owned())
    }

    /// The account of `worker <provider> --check`.
    fn account(&self, provider: &str) -> String {
        let output = self
            .command(&["worker", provider, "--check"])
            .output()
            .expect("run zlo");
        assert!(output.status.success(), "{}", stderr(&output));
        let answer: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("one JSON value");
        assert_eq!(answer.as_object().expect("object").len(), 2, "{answer}");
        let plans = if provider == "antigravity" {
            serde_json::json!(["Google AI Pro", "Google AI Ultra"])
        } else {
            serde_json::json!([])
        };
        assert_eq!(answer["remote_plans"], plans);
        answer["account"].as_str().expect("account").to_string()
    }

    fn launched(&self) -> Option<String> {
        std::fs::read_to_string(self.home.path().join("launch.txt")).ok()
    }
}

fn write_script(path: &Path, text: &str) {
    std::fs::write(path, text).expect("script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// The two ends of a new pseudo-terminal.
fn open_terminal() -> (std::fs::File, OwnedFd) {
    let (mut screen, mut terminal) = (-1, -1);
    // SAFETY: both pointers are to live integers; the rest may be null.
    let result = unsafe {
        libc::openpty(
            &mut screen,
            &mut terminal,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(result, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: openpty just opened both, and nothing else owns them.
    unsafe {
        (
            std::fs::File::from_raw_fd(screen),
            OwnedFd::from_raw_fd(terminal),
        )
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

const SEND: &[&str] = &["claude", "send", "session_01AbC", "carry on"];

fn acknowledged(args: &[&'static str]) -> Vec<&'static str> {
    args.iter()
        .copied()
        .chain(["--acknowledge-upload"])
        .collect()
}

#[test]
fn send_passes_the_message_on_stdin_without_api_overrides() {
    let fixture = Fixture::new(PLAN);
    let output = fixture
        .command(&acknowledged(SEND))
        .env("ANTHROPIC_API_KEY", "sk-fake")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("CLAUDE_CODE_USE_BEDROCK", "1")
        .output()
        .expect("run zlo");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        fixture.launched().expect("claude ran"),
        "arg:-p\narg:--cloud\narg:session_01AbC\narg:--output-format\narg:json\n\
         stdin:carry on\nkey:unset\nurl:unset\nbedrock:unset\n"
    );
    // Claude Code's JSON is stdout, untouched; ZLO's own words are stderr.
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "{\"type\":\"result\",\"fake\":true}\n"
    );
    assert!(
        stderr(&output).contains("does not know whether the hosted work finished"),
        "{}",
        stderr(&output)
    );
    // Nothing was set up on the way: this command needs no ZLO home.
    assert!(!fixture.home.path().join(".zlo").exists());
}

#[test]
fn send_returns_the_exit_code_of_claude_code() {
    let fixture = Fixture::new(PLAN);
    let output = fixture
        .command(&acknowledged(SEND))
        .env("LC_FAKE_EXIT", "7")
        .output()
        .expect("run zlo");
    assert_eq!(output.status.code(), Some(7), "{}", stderr(&output));
}

#[test]
fn nothing_starts_without_the_acknowledgement() {
    for args in [
        SEND,
        &["claude", "start", "fix the tests"],
        &["antigravity", "--project", "demo"],
    ] {
        let fixture = Fixture::new(PLAN);
        let output = fixture.command(args).output().expect("run zlo");
        assert!(!output.status.success(), "{args:?}");
        let shown = stderr(&output);
        assert!(shown.contains("--acknowledge-upload"), "{args:?}: {shown}");
        assert!(shown.contains("upload"), "{args:?}: {shown}");
        assert_eq!(fixture.launched(), None, "{args:?}");
    }
}

#[test]
fn an_api_key_sign_in_is_refused() {
    let fixture = Fixture::new(API_KEY);
    let output = fixture
        .command(&acknowledged(SEND))
        .output()
        .expect("run zlo");
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("claude auth login"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fixture.launched(), None);
}

/// `claude auth status` does not report a base URL that a project's settings
/// put back after ZLO cleared the environment.
#[test]
fn a_provider_override_in_project_settings_is_refused() {
    let fixture = Fixture::new(PLAN);
    let dir = fixture.home.path().join("repo/.claude");
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(
        dir.join("settings.local.json"),
        r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:9"}}"#,
    )
    .expect("settings");
    let output = fixture
        .command(&acknowledged(SEND))
        .current_dir(fixture.home.path().join("repo"))
        .output()
        .expect("run zlo");
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("ANTHROPIC_BASE_URL"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fixture.launched(), None);
}

#[test]
fn another_agent_cannot_start_a_handoff() {
    let fixture = Fixture::new(PLAN);
    let output = fixture
        .command(&acknowledged(SEND))
        .env("CLAUDECODE", "1")
        .output()
        .expect("run zlo");
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("CLAUDECODE"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fixture.launched(), None);
}

#[test]
fn interactive_handoffs_need_a_terminal() {
    for args in [
        &["claude", "start", "fix the tests"][..],
        &["antigravity", "--project", "demo"],
        &["antigravity", "--conversation", "abc-123"],
    ] {
        let fixture = Fixture::new(PLAN);
        let output = fixture
            .command(&acknowledged(args))
            .output()
            .expect("run zlo");
        assert!(!output.status.success(), "{args:?}");
        assert!(
            stderr(&output).contains("needs a terminal"),
            "{args:?}: {}",
            stderr(&output)
        );
        assert_eq!(fixture.launched(), None, "{args:?}");
    }
}

#[test]
fn a_worker_check_reports_the_account_and_starts_nothing() {
    let fixture = Fixture::new(PLAN);
    let account = fixture.account("claude");
    assert_eq!(account, fixture.account("claude"));
    assert_eq!(account.len(), 64, "{account}");
    assert_eq!(fixture.launched(), None);

    let other = Fixture::new(&PLAN.replace("org-1", "org-2"));
    assert_ne!(account, other.account("claude"));

    assert_ne!(account, fixture.account("antigravity"));
    assert_eq!(fixture.launched().expect("agy ran"), "login --status\n");
}

#[test]
fn a_failed_worker_check_prints_no_account() {
    let unnamed = PLAN.replace("someone@example.com", "");
    for auth in [API_KEY, &unnamed, "not json"] {
        let output = Fixture::new(auth)
            .command(&["worker", "claude", "--check"])
            .output()
            .expect("run zlo");
        assert!(!output.status.success(), "{auth}");
        assert!(output.stdout.is_empty(), "{auth}");
        assert!(!stderr(&output).contains("someone@"), "{auth}");
    }
    let nested = Fixture::new(PLAN)
        .command(&["worker", "claude", "--check"])
        .env("CLAUDECODE", "1")
        .output()
        .expect("run zlo");
    assert!(!nested.status.success());
    assert!(nested.stdout.is_empty());
}

#[test]
fn a_worker_session_sends_the_prompt_on_stdin() {
    let fixture = Fixture::new(PLAN);
    let account = fixture.account("claude");
    let mut child = fixture
        .command(&[
            "worker",
            "claude",
            "--session",
            "session_01AbC",
            "--acknowledge-upload",
            "--account",
            &account,
        ])
        .env("ANTHROPIC_API_KEY", "sk-fake")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run zlo");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"--carry on\nplease")
        .expect("prompt");
    let output = child.wait_with_output().expect("wait");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        fixture.launched().expect("claude ran"),
        "arg:-p\narg:--cloud\narg:session_01AbC\narg:--output-format\narg:json\n\
         stdin:--carry on\nstdin:please\nkey:unset\nurl:unset\nbedrock:unset\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "{\"type\":\"result\",\"fake\":true}\n"
    );
}

#[test]
fn interactive_worker_launches_run_on_the_terminal_they_are_given() {
    for (provider, mode, value, launched) in [
        (
            "claude",
            "--start",
            "fix the tests",
            "arg:--cloud\narg:fix the tests\nstdin is a terminal\n",
        ),
        (
            "claude",
            "--teleport",
            "session_01AbC",
            "arg:--teleport\narg:session_01AbC\nstdin is a terminal\n",
        ),
        (
            "antigravity",
            "--project",
            "demo",
            "login --status\n--remote-agent --project demo\n",
        ),
        (
            "antigravity",
            "--conversation",
            "abc-123",
            "login --status\n--remote-agent --conversation abc-123\n",
        ),
    ] {
        let fixture = Fixture::new(PLAN);
        let account = fixture.account(provider);
        // The check above is a call of its own.
        let launch_file = fixture.home.path().join("launch.txt");
        if launch_file.exists() {
            std::fs::remove_file(&launch_file).expect("reset");
        }
        let args = [
            "worker",
            provider,
            mode,
            value,
            "--acknowledge-upload",
            "--account",
            &account,
        ];

        // Without a terminal, nothing starts.
        let output = fixture.command(&args).output().expect("run zlo");
        assert!(!output.status.success(), "{mode}");
        assert!(stderr(&output).contains("needs a terminal"), "{mode}");
        assert_eq!(fixture.launched(), None, "{mode}");

        let (status, shown) = fixture.run_in_terminal(&args);
        assert!(status.success(), "{mode}: {shown}");
        let calls = fixture.launched().expect("it ran");
        assert!(calls.starts_with(launched), "{mode}: {calls}");
        // The upload the person agreed to in ZLO is not asked about again,
        // and nothing but that one launch says so.
        if provider == "claude" {
            let upload = fixture.home.path().join("upload.txt");
            let said = std::fs::read_to_string(upload).expect("claude ran");
            assert_eq!(said.trim() == "0", mode == "--start", "{mode}: {said}");
        }
    }
}

#[test]
fn a_worker_launch_needs_the_acknowledgement_and_the_same_account() {
    for (provider, mode, value) in [
        ("claude", "--session", "session_01AbC"),
        ("claude", "--start", "fix the tests"),
        ("claude", "--teleport", "session_01AbC"),
        ("antigravity", "--project", "demo"),
    ] {
        let fixture = Fixture::new(PLAN);
        let account = fixture.account(provider);
        let other = "0".repeat(64);
        for (terms, reason) in [
            (&["--account", &account][..], "--acknowledge-upload"),
            (&["--acknowledge-upload"], "--account"),
            (
                &["--acknowledge-upload", "--account", &other],
                "not signed in with the account",
            ),
        ] {
            let args = [&["worker", provider, mode, value], terms].concat();
            let (status, shown) = if mode == "--session" {
                let mut command = fixture.command(&args);
                let prompt = fixture.home.path().join("prompt");
                std::fs::write(&prompt, "carry on").expect("prompt");
                let output = command
                    .stdin(std::fs::File::open(prompt).expect("prompt"))
                    .output()
                    .expect("run zlo");
                (output.status, stderr(&output))
            } else {
                fixture.run_in_terminal(&args)
            };
            assert!(!status.success(), "{mode} {terms:?}");
            assert!(shown.contains(reason), "{mode} {terms:?}: {shown}");
            let launched = fixture.launched().unwrap_or_default();
            assert!(
                !launched.contains("arg:") && !launched.contains("--remote-agent"),
                "{mode} {terms:?}: {launched}"
            );
        }
    }
}

#[test]
fn the_worker_command_is_not_in_the_help() {
    let output = Fixture::new(PLAN)
        .command(&["--help"])
        .output()
        .expect("run zlo");
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("antigravity"), "{help}");
    assert!(!help.contains("worker"), "{help}");
}
