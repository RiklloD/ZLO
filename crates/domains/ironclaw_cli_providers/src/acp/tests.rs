use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::slot::test_support::{Recorder, finished, thread_and_input};

/// Asks once for a shell command and says which option it was given.
const AGENT: &str = r#"#!/bin/sh
LOG='__LOG__'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$1"; }
  options='"configOptions":[{"id":"model","currentValue":"m1","options":[{"value":"m1"},{"value":"m2"}]}]'
  case "$line" in
    *'"method":"initialize"'*) reply '{"agentCapabilities":{"loadSession":true}}' ;;
    *'"method":"session/new"'*) reply "{\"sessionId\":\"s1\",$options}" ;;
    *'"method":"session/load"'*)
      printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"REPLAYED"}}}}'
      reply "{$options}" ;;
    *'"method":"session/set_config_option"'*) reply "{$options}" ;;
    *'"method":"session/prompt"'*)
      prompt=$id
      printf '%s\n' '{"jsonrpc":"2.0","id":"p","method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"c1","name":"shell","title":"rm x"},"options":[{"optionId":"yes","kind":"allow_once"},{"optionId":"no","kind":"reject_once"}]}}' ;;
    *'"optionId"'*)
      said=$(printf '%s' "$line" | sed -n 's/.*"optionId":"\([a-z]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"told %s"}}}}\n' "$said"
      id=$prompt; reply '{"stopReason":"end_turn"}' ;;
  esac
done
"#;

fn runtime(dir: &Path, recorder: &Arc<Recorder>) -> AcpRuntime {
    let binary = dir.join("agent");
    let log = dir.join("log").display().to_string();
    std::fs::write(&binary, AGENT.replace("__LOG__", &log)).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = AcpConfig::new(dir, agents::AGENTS[0], binary);
    AcpRuntime::new(config, recorder.sink(), None, &Default::default()).unwrap()
}

/// Models come from the agent; with nobody to ask, its tool call is refused;
/// the next turn resumes the session, on the model picked, without taking the
/// replayed history for its answer.
#[tokio::test]
async fn a_turn_asks_before_it_acts_and_the_next_one_resumes_it() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let rt = runtime(dir.path(), &recorder);
    let (thread, mut input) = thread_and_input(&rt).await;

    let listed = rt.catalog(&thread.scope).await.unwrap();
    assert!(listed[0].authenticated);
    assert_eq!(listed[0].models, ["m1", "m2"]);

    rt.start_turn(&thread, input.clone()).await.unwrap();
    let outcome = finished(&recorder, 1).await.remove(0);
    assert_eq!(outcome.status, TurnEndStatus::Completed, "{outcome:?}");
    assert_eq!(outcome.final_text.as_deref(), Some("told no"));

    // `turn_finished` comes after the slot is free.
    input.model = Some("m2".into());
    rt.start_turn(&thread, input).await.unwrap();
    let outcome = finished(&recorder, 2).await.remove(1);
    assert_eq!(outcome.final_text.as_deref(), Some("told no"));
    let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
    assert!(log.contains(r#""method":"session/load""#), "{log}");
    assert!(log.contains(r#""value":"m2""#), "{log}");
    let said = rt.history(&thread, 10).await.unwrap();
    assert_eq!(said.len(), 4, "{said:?}");
}

/// A long history takes longer to replay than a request may take: the wait
/// counts from the last thing the agent sent (t3code #66261).
#[tokio::test]
async fn a_long_replay_does_not_time_out_and_silence_does() {
    const REPLAY: &str = r#"#!/bin/sh
read -r line
for n in 1 2 3 4 5 6; do
  echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{}}}'
  sleep 0.1
done
echo '{"jsonrpc":"2.0","id":1,"result":{}}'
read -r line
sleep 5
"#;
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("agent");
    std::fs::write(&binary, REPLAY).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = AcpConfig::new(dir.path(), agents::AGENTS[0], binary);
    let mut host = Host::start(&config, dir.path(), &Reach::Folder).unwrap();
    let mut session = Session::default();
    let patience = Duration::from_millis(400);
    let loaded = host
        .ask(&mut session, "session/load", json!({}), patience)
        .await;
    assert_eq!(loaded, Ok(json!({})));
    let silent = host.ask(&mut session, "x", json!({}), patience).await;
    assert_eq!(silent, Err(RpcError::Timeout));
    host.close().await;
}
