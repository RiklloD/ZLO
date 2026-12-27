use super::*;
use clap::Parser as _;

const HASH: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

fn request(args: &[&str], stdin: &[u8]) -> anyhow::Result<Request> {
    let args = ["zlo", "hosted"].iter().chain(args);
    match crate::cli::Cli::try_parse_from(args)?.command {
        Some(crate::commands::Command::Hosted(command)) => command.into_request(&mut &stdin[..]),
        other => anyhow::bail!("parsed as {other:?}"),
    }
}

fn parse(args: &[&str]) -> anyhow::Result<Handoff> {
    match request(args, b"from stdin")? {
        Request::Start { handoff, .. } => Ok(handoff),
        Request::Check(_) => anyhow::bail!("parsed as a check"),
    }
}

/// `zlo hosted worker <args> --acknowledge-upload --account <HASH>`.
fn worker<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut all = vec!["worker"];
    all.extend(args);
    all.extend(["--acknowledge-upload", "--account", HASH]);
    all
}

#[test]
fn each_worker_launch_has_its_exact_argv_and_account() {
    for (args, argv, piped) in [
        (
            &["claude", "--session", "session_01AbC"][..],
            &["-p", "--cloud", "session_01AbC", "--output-format", "json"][..],
            Some("from stdin"),
        ),
        (
            &["claude", "--start", "fix the tests"],
            &["--cloud", "fix the tests"],
            None,
        ),
        (
            &["claude", "--teleport", "session_01AbC"],
            &["--teleport", "session_01AbC"],
            None,
        ),
        (
            &["antigravity", "--project", "demo"],
            &["--remote-agent", "--project", "demo"],
            None,
        ),
        (
            &["antigravity", "--conversation", "abc-123"],
            &["--remote-agent", "--conversation", "abc-123"],
            None,
        ),
    ] {
        let Ok(Request::Start {
            handoff,
            consent,
            account,
        }) = request(&worker(args), b"from stdin")
        else {
            panic!("{args:?}");
        };
        assert_eq!(handoff.argv(), argv, "{args:?}");
        assert_eq!(handoff.piped_message(), piped, "{args:?}");
        assert!(consent.acknowledge_upload, "{args:?}");
        assert_eq!(account.expect("account").as_str(), HASH, "{args:?}");
    }
}

#[test]
fn worker_lines_that_are_not_exact_are_refused() {
    for args in [
        &["claude"][..],
        &["claude", "--session", "session_1", "--start", "x"],
        &["claude", "--start=--dangerously-skip-permissions"],
        &["claude", "--start", "session_01AbC"],
        &["claude", "--session", "https://claude.ai/code/session_1"],
        &["claude", "--teleport", "https://claude.ai/code/session_1"],
        &["claude", "--teleport", "fix the tests"],
        &["claude", "--teleport", "session_"],
        &["claude", "--teleport", "session_1 --print"],
        &["claude", "--teleport=--print"],
        &["antigravity", "--project=--print"],
        &["antigravity", "--project", "a", "--conversation", "b"],
        // `--check` names the account; it is not given one.
        &["claude", "--check"],
    ] {
        assert!(request(&worker(args), b"x").is_err(), "{args:?}");
    }
    let upper = HASH.to_uppercase();
    for account in [&[][..], &["--account", "abc"], &["--account", &upper]] {
        let mut args = vec!["worker", "claude", "--start", "x", "--acknowledge-upload"];
        args.extend(account);
        assert!(request(&args, b"").is_err(), "{account:?}");
    }
    assert!(matches!(
        request(&["worker", "antigravity", "--check"], b""),
        Ok(Request::Check(_))
    ));
}

#[test]
fn a_worker_prompt_is_bounded_text() {
    let args = worker(&["claude", "--session", "session_1"]);
    assert!(request(&args, &vec![b'a'; 1024 * 1024]).is_ok());
    for prompt in [&vec![b'a'; 1024 * 1024 + 1][..], b"\xff", b" \n"] {
        assert!(request(&args, prompt).is_err(), "{} bytes", prompt.len());
    }
}

#[test]
fn an_account_hash_is_stable_and_tells_accounts_apart() {
    let one = AccountHash::of("claude", &["me@example.com", "org-1"]);
    assert_eq!(one, AccountHash::of("claude", &["Me@Example.com", "org-1"]));
    assert_eq!(one, one.as_str().parse().expect("its own format"));
    for other in [
        AccountHash::of("claude", &["me@example.com", "org-2"]),
        AccountHash::of("claude", &["you@example.com", "org-1"]),
        AccountHash::of("antigravity", &["me@example.com", "org-1"]),
    ] {
        assert_ne!(one, other);
    }
}

#[test]
fn each_handoff_has_its_exact_argv() {
    for (args, argv, piped) in [
        (
            &["claude", "start", "fix the tests"][..],
            &["--cloud", "fix the tests"][..],
            None,
        ),
        (
            &["claude", "send", "cse_9-x", "--", "-p is a flag"],
            &["-p", "--cloud", "cse_9-x", "--output-format", "json"],
            Some("-p is a flag"),
        ),
        (
            &["antigravity", "--project", "my project"],
            &["--remote-agent", "--project", "my project"],
            None,
        ),
        (
            &["antigravity", "--conversation", "abc-123"],
            &["--remote-agent", "--conversation", "abc-123"],
            None,
        ),
    ] {
        let handoff = parse(args).expect("valid");
        assert_eq!(handoff.argv(), argv, "{args:?}");
        assert_eq!(handoff.piped_message(), piped, "{args:?}");
    }
}

#[test]
fn values_that_would_do_something_else_are_refused() {
    for args in [
        &["claude", "start", " "][..],
        &["claude", "start", "--", "--dangerously-skip-permissions"],
        &["claude", "start", "session_01AbC"],
        &["claude", "start", "https://claude.ai/code/session_01AbC"],
        &["claude", "send", "fix the tests", "hello"],
        &["claude", "send", "https://example.com/session_1", "hello"],
        &["claude", "send", "session_", "hello"],
        &["claude", "send", "session_1", ""],
        &["antigravity"],
        &["antigravity", "--project", "a", "--conversation", "b"],
        &["antigravity", "--project="],
        &["antigravity", "--project=--print"],
    ] {
        assert!(parse(args).is_err(), "{args:?}");
    }
}

#[test]
fn the_child_environment_is_an_allowlist() {
    for kept in [
        "HOME",
        "https_proxy",
        "LC_ALL",
        "XDG_RUNTIME_DIR",
        "CLAUDE_CONFIG_DIR",
    ] {
        assert!(is_kept_env(OsStr::new(kept)), "{kept}");
    }
    for dropped in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_BASE_URL",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "AGY_ADC_AUTH",
        "SOMETHING_NEW",
    ] {
        assert!(!is_kept_env(OsStr::new(dropped)), "{dropped}");
    }
}

#[test]
fn settings_overrides_are_told_from_model_choices() {
    for name in [
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_OAUTH_TOKEN",
    ] {
        assert!(overrides_claude_provider(name), "{name}");
    }
    for name in [
        "ANTHROPIC_MODEL",
        "CLAUDE_CODE_USE_POWERSHELL_TOOL",
        "EDITOR",
    ] {
        assert!(!overrides_claude_provider(name), "{name}");
    }
}

#[cfg(unix)]
mod with_fake_clis {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::process::ExitStatusExt as _;

    fn answered(code: i32, stdout: &str) -> Output {
        Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    #[test]
    fn only_a_claude_plan_passes() {
        let status = |method: &str, provider: &str, plan: &str| {
            format!(
                r#"{{"loggedIn":true,"authMethod":"{method}","apiProvider":"{provider}","subscriptionType":{plan}}}"#
            )
        };
        let max = status("claude.ai", "firstParty", r#""max""#);
        assert_eq!(
            claude_plan(&answered(0, &max)).expect("a plan").plan,
            "a Claude max plan"
        );
        // Without an address and an organization there is no telling whose.
        for (extra, known) in [
            ("", false),
            (r#""email":"me@example.com","#, false),
            (r#""email":"me@example.com","orgId":"","#, false),
            (r#""email":"me@example.com","orgId":"org-1","#, true),
        ] {
            let status = max.replacen('{', &format!("{{{extra}"), 1);
            let sign_in = claude_plan(&answered(0, &status)).expect("a plan");
            assert_eq!(sign_in.account.is_some(), known, "{status}");
        }
        for (code, stdout) in [
            (1, max.clone()),
            (0, status("api_key", "firstParty", "null")),
            (0, status("oauth_token", "firstParty", "null")),
            (0, status("third_party", "bedrock", "null")),
            (0, status("claude.ai", "firstParty", "null")),
            (0, status("claude.ai", "firstParty", r#""enterprise""#)),
            (0, max.replace("true", "false")),
            (0, max.replace("{", r#"{"apiKeySource":"apiKeyHelper","#)),
            (0, "Logged in".to_string()),
            (0, String::new()),
        ] {
            assert!(claude_plan(&answered(code, &stdout)).is_err(), "{stdout}");
        }
    }

    #[test]
    fn only_a_google_account_passes_and_its_address_is_not_repeated() {
        let signed_in = "Signed in as someone@example.com (Google OAuth).\n";
        let plan = antigravity_sign_in(&answered(0, signed_in)).expect("signed in");
        assert!(!format!("{plan:?}").contains("someone"), "{plan:?}");
        assert!(plan.account.is_some());
        let nameless = "Signed in as you (Google OAuth).\n";
        let plan = antigravity_sign_in(&answered(0, nameless)).expect("signed in");
        assert_eq!(plan.account, None);
        for (code, stdout) in [
            (1, signed_in),
            (0, "Signed in via Gemini API key (GEMINI_API_KEY).\n"),
            (0, "Signed in via Enterprise LLM Gateway (https://x).\n"),
            (0, ""),
        ] {
            assert!(
                antigravity_sign_in(&answered(code, stdout)).is_err(),
                "{stdout}"
            );
        }
    }

    /// A fake `agy` that records each call's arguments, on a host that
    /// claims a terminal. It takes no input, so none is needed.
    fn fake_host() -> (tempfile::TempDir, Host) {
        let home = tempfile::tempdir().expect("tmp");
        let agy = home.path().join("agy");
        std::fs::write(
            &agy,
            "#!/bin/sh\necho \"$* ${GEMINI_API_KEY-unset}\" >> \"$HOME/calls\"\n\
             echo 'Signed in as someone@example.com (Google OAuth).'\n",
        )
        .expect("script");
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let host = Host {
            env: vec![
                ("HOME".into(), home.path().into()),
                ("PATH".into(), home.path().into()),
                ("GEMINI_API_KEY".into(), "fake".into()),
            ],
            cwd: home.path().into(),
            on_terminal: true,
        };
        (home, host)
    }

    #[test]
    fn antigravity_opens_after_the_sign_in_check() {
        let (home, host) = fake_host();
        let handoff = Handoff::antigravity("--project", "demo".into()).expect("valid");
        assert_eq!(handoff.run(true, None, &host).expect("ran"), 0);
        assert_eq!(
            std::fs::read_to_string(home.path().join("calls")).expect("calls"),
            "login --status unset\n--remote-agent --project demo unset\n"
        );
    }

    #[test]
    fn antigravity_settings_that_can_bill_are_refused_before_any_call() {
        for settings in [
            r#"{"modelProvider":"gemini"}"#,
            r#"{"useG1Credits":true}"#,
            "not json",
        ] {
            let (home, host) = fake_host();
            let dir = home.path().join(".gemini/antigravity-cli");
            std::fs::create_dir_all(&dir).expect("dir");
            std::fs::write(dir.join("settings.json"), settings).expect("settings");
            let handoff = Handoff::antigravity("--project", "demo".into()).expect("valid");
            assert!(handoff.run(true, None, &host).is_err(), "{settings}");
            assert!(!home.path().join("calls").exists(), "{settings}");
        }
    }
}
