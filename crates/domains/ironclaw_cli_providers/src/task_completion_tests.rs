//! `task_completion` tests: fake CLIs (shell scripts) log what they get.

use super::*;

/// A stand-in CLI: logs its arguments and stdin, then answers like the
/// real one (Codex into its `--output-last-message` file).
fn fake_cli(dir: &Path, name: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let log = dir.join("log");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{log}.args'\ncat > '{log}.stdin'\n\
         prev=''\nfor a in \"$@\"; do\n  if [ \"$prev\" = --output-last-message ]; then printf '  Codex title\\n' > \"$a\"; fi\n  prev=\"$a\"\ndone\n\
         printf '  Claude title\\n'\n",
        log = log.display()
    );
    let path = dir.join(name);
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn logged(dir: &Path) -> (Vec<String>, String) {
    let args = std::fs::read_to_string(dir.join("log.args")).unwrap();
    let stdin = std::fs::read_to_string(dir.join("log.stdin")).unwrap();
    (args.lines().map(str::to_string).collect(), stdin)
}

const ASK: CliTaskRequest<'static> = CliTaskRequest {
    model: "claude-sonnet-5-5",
    effort: Some("low"),
    system: "Name the thread.",
    prompt: "User:\nHarden fedora",
};

#[tokio::test]
async fn claude_runs_print_mode_without_tools_or_a_saved_session() {
    let dir = tempfile::tempdir().unwrap();
    let cli = fake_cli(dir.path(), "claude");
    let title = complete_with(
        CliTaskRuntime::Claude,
        &cli,
        &dir.path().join("work"),
        ASK,
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(title, "Claude title");
    let (args, stdin) = logged(dir.path());
    let expected = [
        "-p",
        "--model",
        "claude-sonnet-5-5",
        "--effort",
        "low",
        "--no-session-persistence",
        "--tools",
        "",
        "--setting-sources",
        "",
        "--output-format",
        "text",
        "--system-prompt",
        "Name the thread.",
    ];
    assert_eq!(args, expected);
    assert_eq!(stdin, "User:\nHarden fedora");
}

#[tokio::test]
async fn codex_runs_ephemeral_read_only_and_answers_from_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let cli = fake_cli(dir.path(), "codex");
    let ask = CliTaskRequest {
        model: "gpt-6.1-sol",
        ..ASK
    };
    let title = complete_with(
        CliTaskRuntime::Codex,
        &cli,
        &dir.path().join("work"),
        ask,
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(title, "Codex title");
    let (args, stdin) = logged(dir.path());
    assert_eq!(
        args.iter().take(9).map(String::as_str).collect::<Vec<_>>(),
        [
            "exec",
            "--ephemeral",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "-m",
            "gpt-6.1-sol",
            "-c",
            "model_reasoning_effort=\"low\"",
        ]
    );
    assert_eq!(args[9], "--output-last-message");
    assert_eq!(args[11], "-");
    assert!(!Path::new(&args[10]).exists(), "the answer file is removed");
    assert_eq!(stdin, "Name the thread.\n\nUser:\nHarden fedora");
}

#[tokio::test]
async fn a_failing_or_flag_shaped_call_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let cli = fake_cli(dir.path(), "claude");
    let flag = CliTaskRequest {
        effort: Some("--dangerously-skip-permissions"),
        ..ASK
    };
    let refused = complete_with(
        CliTaskRuntime::Claude,
        &cli,
        &dir.path().join("work"),
        flag,
        Duration::from_secs(20),
    )
    .await;
    assert!(matches!(refused, Err(CliTaskError::InvalidName)));
    assert!(!dir.path().join("log.args").exists(), "never started");
    let failing = dir.path().join("failing");
    std::fs::write(&failing, "#!/bin/sh\necho 'not signed in' >&2\nexit 1\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).unwrap();
    let failed = complete_with(
        CliTaskRuntime::Claude,
        &failing,
        &dir.path().join("work"),
        ASK,
        Duration::from_secs(20),
    )
    .await;
    assert!(
        matches!(&failed, Err(CliTaskError::Failed { detail, .. }) if detail == "not signed in"),
        "{failed:?}"
    );
}

#[test]
fn runtime_ids_and_names_are_checked() {
    assert_eq!(
        CliTaskRuntime::from_runtime_id("claude-cli"),
        Some(CliTaskRuntime::Claude)
    );
    assert_eq!(
        CliTaskRuntime::from_runtime_id("codex"),
        Some(CliTaskRuntime::Codex)
    );
    assert_eq!(CliTaskRuntime::from_runtime_id("inception"), None);
    assert!(is_name("claude-sonnet-5-5"));
    assert!(is_name("gpt-6.1-sol"));
    assert!(!is_name("--dangerously-skip-permissions"));
    assert!(!is_name("low\" ; x=\"1"));
    assert!(!is_name(""));
}
