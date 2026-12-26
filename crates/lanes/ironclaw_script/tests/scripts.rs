//! Scripts against a real Blood compiler. A computer without one has nothing
//! to try here, so each test ends early there and says so.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::script::{
    ScriptBuild, ScriptCallError, ScriptEnd, ScriptError, ScriptHost, ScriptRequest, ScriptRunner,
};
use ironclaw_script::BloodScriptRunner;
use serde_json::{Value, json};

/// A runner with a cache of its own, or `None` where scripts cannot run.
async fn runner() -> Option<(BloodScriptRunner, tempfile::TempDir)> {
    let cache = tempfile::tempdir().expect("a folder for the cache");
    let runner = BloodScriptRunner::for_host(cache.path().to_path_buf());
    match runner.ready().await {
        Ok(()) => Some((runner, cache)),
        Err(error) => {
            eprintln!("skipped: {error}");
            None
        }
    }
}

/// Answers `sh` with its own command and remembers every call.
#[derive(Default)]
struct Echo(Mutex<Vec<(String, Value)>>);

#[async_trait]
impl ScriptHost for Echo {
    async fn call(&self, op: &str, args: Value) -> Result<Value, ScriptCallError> {
        self.0
            .lock()
            .expect("calls")
            .push((op.to_string(), args.clone()));
        match op {
            "sh" => {
                Ok(json!({"code": 0, "stdout": args["command"], "stderr": "", "timed_out": false}))
            }
            "kv.get" => Ok(Value::Null),
            "kv.set" => Ok(json!({})),
            _ => Err(ScriptCallError::not_declared(format!("add `{op}`"))),
        }
    }
}

fn request(source: &str, input: Value) -> ScriptRequest {
    ScriptRequest {
        source: source.to_string(),
        input,
        timeout: Duration::from_secs(20),
        build: ScriptBuild::Once,
    }
}

/// Agents copy these: one that does not compile teaches every script wrong.
#[tokio::test]
async fn every_whole_program_in_the_guide_compiles() {
    let Some((runner, _cache)) = runner().await else {
        return;
    };
    let mut tried = 0;
    let mut wrong = Vec::new();
    for topic in [
        None,
        Some("examples"),
        Some("automations"),
        Some("json"),
        Some("language"),
    ] {
        let text = runner.guide(topic).expect("a topic of the guide");
        // The last two mix programs with pieces: there only whole files count.
        let pieces = matches!(topic, Some("json" | "language"));
        for block in text.split("```blood\n").skip(1) {
            let program = block.split("```").next().unwrap_or_default();
            if pieces && !program.contains("fn run(") {
                continue;
            }
            tried += 1;
            match runner.check(program, ScriptBuild::Once).await {
                Ok(()) => {}
                Err(ScriptError::DoesNotCompile { diagnostics }) => {
                    wrong.push(format!("{topic:?}:\n{program}\n{diagnostics:#?}"));
                }
                Err(error) => panic!("{topic:?}: {error}"),
            }
        }
    }
    assert!(tried >= 15, "only {tried} programs found in the guide");
    assert!(wrong.is_empty(), "{}", wrong.join("\n----\n"));
}

#[tokio::test]
async fn a_program_calls_the_host_and_hands_back_only_its_answer() {
    let Some((runner, _cache)) = runner().await else {
        return;
    };
    let source = r#"
let kept: Vec<str> = []
for name in zlo.input().at("names").items() {
    let said = zlo.sh_ok("echo ${zlo.quote(name.as_str())}")?
    if !said.contains("skip") { kept.push(said) }
}
let b = zlo.batch()
b.add(zlo.sh_call("one"))
b.add(zlo.sh_call("two"))
for got in b.run()? { kept.push(got.value.str("stdout")) }
zlo.log("kept ${kept.len()}")
zlo.out(kept)
"#;
    let host = Arc::new(Echo::default());
    let input = json!({"names": ["it's", "skip me"]});
    let first = runner
        .run(request(source, input.clone()), host.clone())
        .await
        .expect("it runs");
    assert_eq!(first.end, ScriptEnd::Completed, "{first:?}");
    assert_eq!(
        first.output,
        Some(json!([r"echo 'it'\''s'", "one", "two"])),
        "{first:?}"
    );
    assert_eq!(first.log, ["kept 3"]);
    assert_eq!(first.calls, 4);
    assert_eq!(host.0.lock().expect("calls").len(), 4);

    // The same program again is not compiled again.
    let again = runner
        .run(request(source, input), host)
        .await
        .expect("it runs");
    assert_eq!((again.compile_ms, again.output), (0, first.output));
}

#[tokio::test]
async fn what_goes_wrong_is_told_in_the_scripts_own_words() {
    let Some((runner, _cache)) = runner().await else {
        return;
    };
    let host = Arc::new(Echo::default());

    // A mistake is counted in the lines the agent wrote.
    let Err(ScriptError::DoesNotCompile { diagnostics }) = runner
        .check("let a: i64 = 1\nzlo.out(nothing_here)", ScriptBuild::Once)
        .await
    else {
        panic!("an unknown name compiles");
    };
    assert_eq!(diagnostics[0].line, Some(2), "{diagnostics:?}");

    // A refused call ends the run with its code, and keeps the answer so far.
    let refused = runner
        .run(
            request(
                "zlo.out(1i64)\nzlo.get(\"https://example.com\")?",
                Value::Null,
            ),
            host.clone(),
        )
        .await
        .expect("it runs");
    assert!(
        matches!(&refused.end, ScriptEnd::Failed { code, .. } if code == "not_declared"),
        "{refused:?}"
    );
    assert_eq!(refused.output, Some(json!(1)));

    // Nothing outlasts its time.
    let mut endless = request(
        "let n: i64 = 0\nwhile true { n = (n + 1) % 7 }",
        Value::Null,
    );
    endless.timeout = Duration::from_millis(700);
    let ended = runner.run(endless, host).await.expect("it runs");
    assert_eq!(ended.end, ScriptEnd::TimedOut, "{ended:?}");
}

/// The compiler refuses the ways around `zlo`, whatever the box does.
#[tokio::test]
async fn a_program_reaches_nothing_but_the_host() {
    let Some((runner, _cache)) = runner().await else {
        return;
    };
    for source in [
        "let home = std.sys.Env.get(\"HOME\")\nzlo.out(home)",
        "let text = std.sys.Fs.read(\"/etc/passwd\")?\nzlo.out(text)",
        "let args = std.os.args()\nzlo.out(args.len())",
    ] {
        assert!(
            runner.check(source, ScriptBuild::Once).await.is_err(),
            "compiles: {source}"
        );
    }
}
