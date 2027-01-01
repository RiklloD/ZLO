//! Cross-computer reads: the linked-computers prompt note, `t3_files`,
//! `t3_thread action="search"` (one computer or all of them) and
//! `t3_schedule action="list"` at `read_only` access.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_product_contracts::environment_access::{DeviceId, EnvironmentId, PeerLinkAccess};
use ironclaw_product_contracts::peer::{
    BalancePreference, EnvironmentResources, LinkEnvironmentRequest, PeerCaller, PeerLinkError,
    PeerLinkService, PeerLinkSummary, PeerToolHandler, PeerToolRequest,
};
use serde_json::{Value, json};

use crate::peer::PeerReceiver;
use crate::tests::{Harness, ctx, harness, scope, tid};

const VPS: &str = "0b7c1f6e-1a2b-4c3d-8e9f-001122334455";
const DEVICE: &str = "00112233445566778899aabbccddeeff";

fn link(label: &str, access: &str, revoked: bool, expires_at: &str) -> PeerLinkSummary {
    serde_json::from_value(json!({
        "environment_id": if label == "vps" { VPS.to_string() } else { format!("env-{label}") },
        "label": label, "urls": [], "access": access, "revoked": revoked,
        "linked_at": "2026-12-01T00:00:00Z", "expires_at": expires_at,
        "os": "linux", "arch": "x86_64", "hostname": "fedora",
    }))
    .unwrap()
}

/// This side's links; calls reach `receiver` with `access`.
struct Links {
    links: Vec<PeerLinkSummary>,
    receiver: Option<PeerReceiver>,
    access: PeerLinkAccess,
    /// Each `carry_thread` asked of these links: thread and computer.
    carried: std::sync::Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl PeerLinkService for Links {
    async fn local_environment(&self) -> Result<(EnvironmentId, String), PeerLinkError> {
        Ok((
            EnvironmentId::new("2d9e3b80-3c4d-4e5f-a0b1-223344556677").unwrap(),
            "laptop".into(),
        ))
    }
    async fn links(&self) -> Result<Vec<PeerLinkSummary>, PeerLinkError> {
        Ok(self.links.clone())
    }
    async fn link(&self, _: LinkEnvironmentRequest) -> Result<PeerLinkSummary, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
    async fn forget(&self, _: &str) -> Result<bool, PeerLinkError> {
        Ok(false)
    }
    async fn set_preference(
        &self,
        _: &str,
        _: BalancePreference,
    ) -> Result<PeerLinkSummary, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
    async fn call_tool(
        &self,
        environment_id: &str,
        tool: &str,
        request: PeerToolRequest,
    ) -> Result<Value, PeerLinkError> {
        let receiver = self
            .receiver
            .as_ref()
            .filter(|_| environment_id == VPS)
            .ok_or_else(|| PeerLinkError::Unreachable(environment_id.into()))?;
        let caller = PeerCaller {
            device_id: DeviceId::new(DEVICE).unwrap(),
            label: "laptop".into(),
            access: self.access.min(request.mode_limit),
            caller_key: request.caller_key.clone(),
            unattended: request.reads_unattended(),
            devices: None,
        };
        Ok(receiver.call_peer_tool(caller, tool, request.input).await)
    }
    async fn carry_thread(
        &self,
        thread_id: &str,
        environment: &str,
    ) -> Result<Value, PeerLinkError> {
        self.carried
            .lock()
            .unwrap()
            .push((thread_id.to_string(), environment.to_string()));
        Ok(json!({"status": "moved", "remote_thread_id": "arrived-1"}))
    }
    async fn resources(&self, environment_id: &str) -> Result<EnvironmentResources, PeerLinkError> {
        // Every answering computer is idle; one without a receiver is silent.
        if self.receiver.is_some() && environment_id == VPS {
            Ok(EnvironmentResources::default())
        } else {
            Err(PeerLinkError::Unavailable)
        }
    }
}

/// `here` linked to `there` as `vps` with `access`.
async fn linked(access: PeerLinkAccess) -> (Harness, Harness) {
    let (here, there) = (harness().await, harness().await);
    let level = access.as_str();
    here.engine.set_peer_links(Arc::new(Links {
        links: vec![link("vps", level, false, "2099-01-01T00:00:00Z")],
        receiver: Some(PeerReceiver::new(Arc::clone(&there.engine), scope())),
        access,
        carried: Default::default(),
    }));
    (here, there)
}

/// A call `there`'s receiver answers for a link with `access`.
async fn call_there(there: &Harness, access: PeerLinkAccess, tool: &str, input: Value) -> Value {
    let caller = PeerCaller {
        device_id: DeviceId::new(DEVICE).unwrap(),
        label: "laptop".into(),
        access,
        caller_key: "k".into(),
        unattended: false,
        devices: None,
    };
    PeerReceiver::new(Arc::clone(&there.engine), scope())
        .call_peer_tool(caller, tool, input)
        .await
}

async fn titled(h: &Harness, id: &str, title: &str) {
    h.engine
        .ensure_thread(&tid(id), &scope(), None)
        .await
        .unwrap();
    h.engine
        .store()
        .set_thread_route(&tid(id), None, None, Some(title))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_linked_note_is_only_there_while_a_link_is_active() {
    let h = harness().await;
    assert_eq!(
        h.engine.linked_machines_note().await,
        None,
        "no links wired"
    );

    let only_dead = harness().await;
    only_dead.engine.set_peer_links(Arc::new(Links {
        links: vec![
            link("old", "full", true, "2099-01-01T00:00:00Z"),
            link("lapsed", "full", false, "2020-01-01T00:00:00Z"),
        ],
        receiver: None,
        access: PeerLinkAccess::Full,
        carried: Default::default(),
    }));
    assert_eq!(
        only_dead.engine.linked_machines_note().await,
        None,
        "revoked and expired links leave the prompt alone"
    );

    let (here, _there) = linked(PeerLinkAccess::ReadOnly).await;
    let note = here.engine.linked_machines_note().await.expect("a note");
    assert!(note.starts_with("## Linked computers"), "{note}");
    assert!(
        note.contains("t3_files") && note.contains("t3_delegate"),
        "{note}"
    );
    assert!(
        note.contains("- vps (linux, x86_64, host fedora): read_only access"),
        "{note}"
    );
    assert!(note.contains("This computer: laptop ("), "{note}");
}

#[tokio::test]
async fn files_require_operate_access_and_secrets_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let notes = dir.path().join("notes.txt");
    std::fs::write(&notes, "one\ntwo\nthree\n").unwrap();
    std::fs::write(dir.path().join(".env"), "TOKEN=x").unwrap();
    std::fs::write(dir.path().join("id_ed25519"), "key").unwrap();

    // `ReadOnly` links stay scoped to capabilities/tasks/link-threads: no host files.
    let (ro_here, _ro_there) = linked(PeerLinkAccess::ReadOnly).await;
    let ro_refused = ro_here
        .engine
        .call_tool(
            "t3_files",
            &ctx("files-ro"),
            &json!({"action": "read", "path": notes, "environment": "vps"}),
        )
        .await;
    assert_eq!(ro_refused["error"], "peer_refused", "{ro_refused}");

    let (here, _there) = linked(PeerLinkAccess::Operate).await;
    let from = ctx("files-caller");
    let call = |input: Value| {
        let here = &here;
        let from = &from;
        async move { here.engine.call_tool("t3_files", from, &input).await }
    };

    let listed = call(json!({"action": "list", "path": dir.path(), "environment": "vps"})).await;
    let names: Vec<&str> = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert_eq!(
        names,
        ["notes.txt"],
        "secrets are not even listed: {listed}"
    );
    assert_eq!(listed["environment"], "vps");

    let read = call(json!({
        "action": "read", "path": notes, "offset": 2, "limit": 1, "environment": "vps",
    }))
    .await;
    assert_eq!(read["text"], "two\n", "{read}");
    assert_eq!(read["totalLines"], 3);

    for secret in [".env", "id_ed25519"] {
        let refused = call(json!({
            "action": "read", "path": dir.path().join(secret), "environment": "vps",
        }))
        .await;
        assert_eq!(refused["error"], "file_refused", "{secret}: {refused}");
    }
    #[cfg(unix)]
    {
        // Through a symlink too: the canonical path is what is checked.
        let alias = dir.path().join("innocent.txt");
        std::os::unix::fs::symlink(dir.path().join(".env"), &alias).unwrap();
        let via_link = call(json!({"action": "read", "path": alias, "environment": "vps"})).await;
        assert_eq!(via_link["error"], "file_refused", "{via_link}");
    }

    let dest = dir.path().join("copy.txt");
    let fetched = call(json!({
        "action": "fetch", "path": notes, "dest_path": dest, "environment": "vps",
    }))
    .await;
    assert_eq!(fetched["ok"], true, "{fetched}");
    assert_eq!(fetched["bytes"], 14);
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "one\ntwo\nthree\n");
    let again = call(json!({
        "action": "fetch", "path": notes, "dest_path": dest, "environment": "vps",
    }))
    .await;
    assert_eq!(
        again["ok"], false,
        "an existing file is never overwritten: {again}"
    );

    let here_only = call(json!({"action": "list", "path": dir.path()})).await;
    assert_eq!(here_only["ok"], false, "t3_files needs a linked computer");
}

/// "Full access" everywhere: the caller's own access no longer narrows a link.
struct AutoApprove;

#[async_trait]
impl crate::profiles::GlobalAutoApprove for AutoApprove {
    async fn enabled(&self, _: &crate::profiles::ProfileOwner) -> bool {
        true
    }
}

#[tokio::test]
async fn threads_are_searched_on_one_computer_or_all_of_them() {
    let (here, there) = linked(PeerLinkAccess::Full).await;
    here.engine
        .store()
        .set_global_auto_approve(Arc::new(AutoApprove));
    titled(&here, "here-alpha", "Alpha deploy").await;
    titled(&there, "there-alpha", "alpha build on fedora").await;
    titled(&there, "there-beta", "Beta").await;

    let searcher = ctx("searcher");
    here.engine
        .ensure_thread(&searcher.thread_id, &scope(), None)
        .await
        .unwrap();
    let found = here
        .engine
        .call_tool(
            "t3_thread",
            &searcher,
            &json!({"action": "search", "query": "ALPHA", "environment": "all"}),
        )
        .await;
    let hits: Vec<(&str, &str)> = found["threads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["threadId"].as_str().unwrap(),
                t["environment"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(hits.len(), 2, "{found}");
    assert!(hits.contains(&("here-alpha", "local")), "{found}");
    assert!(hits.contains(&("there-alpha", "vps")), "{found}");

    // A link below full access sees only the threads it started there.
    let fenced = call_there(
        &there,
        PeerLinkAccess::ReadOnly,
        "t3_thread",
        json!({"action": "search", "query": "alpha"}),
    )
    .await;
    assert_eq!(fenced["fenced"], true, "{fenced}");
    assert_eq!(fenced["threads"], json!([]), "{fenced}");

    let wildcard = call_there(
        &there,
        PeerLinkAccess::Full,
        "t3_thread",
        json!({"action": "search", "query": "%"}),
    )
    .await;
    assert_eq!(wildcard["threads"], json!([]), "LIKE wildcards are literal");
}

#[tokio::test]
async fn schedules_are_listed_at_read_only_but_not_changed() {
    let there = harness().await;
    let listed = call_there(
        &there,
        PeerLinkAccess::ReadOnly,
        "t3_schedule",
        json!({"action": "list"}),
    )
    .await;
    assert_eq!(listed["ok"], true, "{listed}");
    assert!(listed["schedules"].is_array(), "{listed}");

    let created = call_there(
        &there,
        PeerLinkAccess::Operate,
        "t3_schedule",
        json!({"action": "create", "prompt": "hi", "schedule": {"type": "interval", "everyMs": 60000}}),
    )
    .await;
    assert_eq!(created["error"], "peer_refused", "{created}");

    // Not even a full link stores a program there: nobody there has read it.
    for change in [
        json!({"action": "create", "script": "zlo.log(\"x\")", "schedule": {"type": "manual"}}),
        json!({"action": "update", "id": "s1", "uses": ["sh"]}),
    ] {
        let refused = call_there(&there, PeerLinkAccess::Full, "t3_schedule", change).await;
        assert_eq!(refused["error"], "invalid_request", "{refused}");
        assert!(
            refused["message"]
                .as_str()
                .unwrap()
                .contains("the computer it runs on"),
            "{refused}"
        );
    }
}

#[tokio::test]
async fn an_ordinary_thread_reads_and_messages_over_a_full_link_but_changes_stay_capped() {
    let (here, there) = linked(PeerLinkAccess::Full).await;
    titled(&there, "there-gamma", "gamma on fedora").await;
    // No "Full access" here: the caller's own mode is operate.
    let reader = ctx("plain-reader");
    let call = |tool: &'static str, input: Value| {
        let (here, reader) = (&here, &reader);
        async move { here.engine.call_tool(tool, reader, &input).await }
    };

    let found = call(
        "t3_thread",
        json!({"action": "search", "query": "gamma", "environment": "vps"}),
    )
    .await;
    assert_eq!(
        found["fenced"], false,
        "reads reach as far as the link: {found}"
    );
    assert_eq!(found["threads"][0]["threadId"], "there-gamma", "{found}");
    let read = call(
        "t3_thread",
        json!({"action": "read", "thread": "there-gamma", "environment": "vps"}),
    )
    .await;
    assert_eq!(read["threadId"], "there-gamma", "{read}");

    let everywhere = call(
        "t3_thread",
        json!({"action": "search", "query": "gamma", "environment": "all"}),
    )
    .await;
    assert!(everywhere.get("fenced").is_none(), "{everywhere}");

    let created = call(
        "t3_schedule",
        json!({"action": "create", "prompt": "hi", "environment": "vps",
               "schedule": {"type": "interval", "everyMs": 60000}}),
    )
    .await;
    assert_eq!(
        created["ok"], false,
        "changes stay capped by the caller: {created}"
    );
    let sent = call(
        "t3_thread",
        json!({"action": "send", "thread": "there-gamma", "message": "hi", "environment": "vps"}),
    )
    .await;
    assert_eq!(sent["status"], "started", "{sent}");
    let (thread, text) = last_turn(&there);
    assert_eq!(thread.as_str(), "there-gamma");
    assert!(text.ends_with("\n\nhi"), "{text}");
    assert!(
        text.contains("an agent on laptop") && text.contains("\"plain-reader\""),
        "says who wrote it and how to answer: {text}"
    );
}

/// Below full access a message reaches only the link's own work and the
/// thread that delegated the caller's.
#[tokio::test]
async fn linked_work_writes_back_to_the_thread_that_delegated_it_and_to_no_other() {
    let (here, there) = linked(PeerLinkAccess::Operate).await;
    let (boss, other) = ("there-boss", "there-other");
    titled(&there, boss, "boss").await;
    titled(&there, other, "other").await;
    // `there` delegated to the thread `worker` on this side.
    there.engine.set_peer_links(Arc::new(Links {
        links: vec![link("vps", "operate", false, "2099-01-01T00:00:00Z")],
        receiver: Some(PeerReceiver::new(Arc::clone(&here.engine), scope())),
        access: PeerLinkAccess::Operate,
        carried: Default::default(),
    }));
    let started = there
        .engine
        .call_tool(
            "t3_delegate",
            &ctx(boss),
            &json!({"task": "check it", "environment": "vps"}),
        )
        .await;
    assert_ne!(started["ok"], false, "{started}");
    let (worker, _) = last_turn(&here);
    let send = |from: String, to: &'static str| {
        let here = &here;
        async move {
            here.engine
                .call_tool(
                    "t3_thread",
                    &ctx(&from),
                    &json!({"action": "send", "thread": to, "message": "done",
                            "environment": "vps"}),
                )
                .await
        }
    };
    let back = send(worker.as_str().to_string(), boss).await;
    assert_eq!(back["ok"], true, "{back}");
    let refused = send(worker.as_str().to_string(), other).await;
    assert_eq!(refused["error"], "peer_refused", "{refused}");
    let stranger = send("stranger".to_string(), boss).await;
    assert_eq!(stranger["error"], "peer_refused", "{stranger}");
}

#[tokio::test]
async fn search_everywhere_says_why_a_computer_is_fenced() {
    let (here, there) = linked(PeerLinkAccess::ReadOnly).await;
    titled(&there, "there-delta", "delta").await;
    let found = here
        .engine
        .call_tool(
            "t3_thread",
            &ctx("fenced-searcher"),
            &json!({"action": "search", "query": "delta", "environment": "all"}),
        )
        .await;
    assert_eq!(found["fenced"][0]["environment"], "vps", "{found}");
    assert!(found["fenced"][0]["note"].as_str().is_some(), "{found}");
    let refused = here
        .engine
        .call_tool(
            "t3_thread",
            &ctx("fenced-searcher"),
            &json!({"action": "read", "thread": "there-delta", "environment": "vps"}),
        )
        .await;
    assert_eq!(
        refused["error"], "peer_refused",
        "below full access: {refused}"
    );
}

#[tokio::test]
async fn files_are_sent_at_operate_never_over_existing_files_or_secrets() {
    let (here, _there) = linked(PeerLinkAccess::Operate).await;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("plan.md");
    std::fs::write(&source, "ship it\n").unwrap();
    std::fs::write(dir.path().join(".env"), "TOKEN=x").unwrap();
    let from = ctx("files-sender");
    let send = |path: std::path::PathBuf, dest: std::path::PathBuf| {
        let (here, from) = (&here, &from);
        async move {
            here.engine
                .call_tool(
                    "t3_files",
                    from,
                    &json!({"action": "send", "path": path, "dest_path": dest, "environment": "vps"}),
                )
                .await
        }
    };

    let dest = dir.path().join("there").join("plan.md");
    std::fs::create_dir(dir.path().join("there")).unwrap();
    let sent = send(source.clone(), dest.clone()).await;
    assert_eq!(sent["ok"], true, "{sent}");
    assert_eq!(sent["bytes"], 8);
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "ship it\n");

    let again = send(source.clone(), dest.clone()).await;
    assert_eq!(again["error"], "write_failed", "never overwritten: {again}");
    let secret = send(dir.path().join(".env"), dir.path().join("there/env.txt")).await;
    assert_eq!(secret["error"], "file_refused", "{secret}");
    let into_secret = send(source.clone(), dir.path().join("there/.env")).await;
    assert_eq!(into_secret["error"], "file_refused", "{into_secret}");
    #[cfg(unix)]
    {
        // A symlink in the destination's place is not followed.
        let target = dir.path().join("elsewhere.txt");
        let alias = dir.path().join("there/alias.md");
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        let via_link = send(source.clone(), alias).await;
        assert_eq!(via_link["error"], "write_failed", "{via_link}");
        assert!(!target.exists());
    }

    // The receiving end refuses a database, whatever its name.
    let (_, there) = linked(PeerLinkAccess::Operate).await;
    let mut sqlite = b"SQLite format 3\0".to_vec();
    sqlite.extend_from_slice(b"rows");
    use base64::Engine as _;
    let db = call_there(
        &there,
        PeerLinkAccess::Operate,
        "t3_files",
        json!({"action": "send", "path": dir.path().join("there/notes.txt"),
               "base64": base64::engine::general_purpose::STANDARD.encode(&sqlite)}),
    )
    .await;
    assert_eq!(db["error"], "file_refused", "{db}");

    let (read_only, _ro_there) = linked(PeerLinkAccess::ReadOnly).await;
    let refused = read_only
        .engine
        .call_tool(
            "t3_files",
            &from,
            &json!({"action": "send", "path": source, "dest_path": dir.path().join("there/ro.md"),
                    "environment": "vps"}),
        )
        .await;
    assert_eq!(refused["error"], "peer_refused", "{refused}");
    assert!(!dir.path().join("there/ro.md").exists());
}

#[tokio::test]
async fn silent_computers_show_offline_and_auto_skips_them() {
    let here = harness().await;
    let there = harness().await;
    let mut silent = link("silent", "full", false, "2099-01-01T00:00:00Z");
    silent.preference = BalancePreference::Prefer;
    here.engine.set_peer_links(Arc::new(Links {
        links: vec![silent, link("vps", "full", false, "2099-01-01T00:00:00Z")],
        receiver: Some(PeerReceiver::new(Arc::clone(&there.engine), scope())),
        access: PeerLinkAccess::Full,
        carried: Default::default(),
    }));
    let from = ctx("liveness-caller");
    let note = here.engine.linked_machines_note().await.unwrap();
    assert!(
        note.contains("host fedora): full access\n") && note.ends_with("host fedora): full access"),
        "unknown yet: {note}"
    );

    let answered = here
        .engine
        .call_tool("t3_capabilities", &from, &json!({"environment": "vps"}))
        .await;
    assert_eq!(answered["environment"], "vps", "{answered}");
    let silence = here
        .engine
        .call_tool("t3_capabilities", &from, &json!({"environment": "silent"}))
        .await;
    assert_eq!(silence["ok"], false, "{silence}");

    let note = here.engine.linked_machines_note().await.unwrap();
    assert!(
        note.contains("vps (linux, x86_64, host fedora): full access, online"),
        "{note}"
    );
    assert!(
        note.contains("silent (linux, x86_64, host fedora): full access, offline"),
        "{note}"
    );

    let picked = here.engine.pick_environment(&from).await.unwrap();
    assert_eq!(
        picked.map(|l| l.label),
        Some("vps".to_string()),
        "the preferred but silent computer is skipped"
    );
}

/// The computer the person works from is taken last, however idle it is and
/// from whichever computer the work comes; and the note says which is which.
#[tokio::test]
async fn auto_spares_the_computer_the_person_works_from() {
    use crate::tests::nova_elsewhere::Register;
    let here_id = "2d9e3b80-3c4d-4e5f-a0b1-223344556677";
    for (shell, picked) in [(here_id, Some("vps")), (VPS, None)] {
        let (here, _there) = linked(PeerLinkAccess::Full).await;
        here.engine
            .set_device_roles(Register::of(here_id, Some(VPS), Some(shell)));
        let auto = here.engine.pick_environment(&ctx("caller")).await.unwrap();
        assert_eq!(auto.map(|link| link.label).as_deref(), picked);
        let note = here.engine.linked_machines_note().await.unwrap();
        assert!(note.contains(", where Nova runs"), "{note}");
        assert!(
            note.contains("the person works from: ") || note.contains("the person works from.")
        );
    }
}

/// Links that only record what `carry_thread` was asked.
fn recording_links() -> Arc<Links> {
    Arc::new(Links {
        links: vec![link("vps", "full", false, "2099-01-01T00:00:00Z")],
        receiver: None,
        access: PeerLinkAccess::Full,
        carried: Default::default(),
    })
}

/// `t3_thread action="move"` hands the named thread and `to_environment`
/// to the host's carrier; a missing target, a working thread and a thread
/// moving itself during its own turn never reach it.
#[tokio::test]
async fn move_hands_the_thread_and_target_to_the_carrier() {
    let here = harness().await;
    let links = recording_links();
    here.engine.set_peer_links(links.clone());
    titled(&here, "mover", "Mover").await;
    let caller = ctx("caller");

    let moved = here
        .engine
        .call_tool(
            "t3_thread",
            &caller,
            &json!({"action": "move", "thread": "mover", "to_environment": "vps"}),
        )
        .await;
    assert_eq!(moved["status"], "moved", "{moved}");
    assert_eq!(moved["remote_thread_id"], "arrived-1", "{moved}");

    let missing = here
        .engine
        .call_tool(
            "t3_thread",
            &caller,
            &json!({"action": "move", "thread": "mover"}),
        )
        .await;
    assert_eq!(missing["ok"], false, "{missing}");

    let mut in_turn = ctx("mover");
    in_turn.run_id = Some("run-1".into());
    let itself = here
        .engine
        .call_tool(
            "t3_thread",
            &in_turn,
            &json!({"action": "move", "to_environment": "vps"}),
        )
        .await;
    assert_eq!(itself["error"], "thread_running", "{itself}");

    assert_eq!(
        *links.carried.lock().unwrap(),
        vec![("mover".to_string(), "vps".to_string())]
    );
}

/// A linked computer may move this computer's threads only over a full
/// link: `read_only` and `operate` are refused before the carrier.
#[tokio::test]
async fn a_remote_move_needs_a_full_link() {
    let there = harness().await;
    let links = recording_links();
    there.engine.set_peer_links(links.clone());
    titled(&there, "theirs", "Theirs").await;
    let input = json!({"action": "move", "thread": "theirs", "to_environment": "vps"});
    for access in [PeerLinkAccess::ReadOnly, PeerLinkAccess::Operate] {
        let refused = call_there(&there, access, "t3_thread", input.clone()).await;
        assert_eq!(refused["error"], "peer_refused", "{refused}");
    }
    assert!(links.carried.lock().unwrap().is_empty());

    let moved = call_there(&there, PeerLinkAccess::Full, "t3_thread", input).await;
    assert_eq!(moved["status"], "moved", "{moved}");
    assert_eq!(
        *links.carried.lock().unwrap(),
        vec![("theirs".to_string(), "vps".to_string())]
    );
}

/// The thread and text of the turn `h` started last.
fn last_turn(h: &Harness) -> (ironclaw_host_api::ids::ThreadId, String) {
    h.rt.started.lock().unwrap().last().unwrap().clone()
}
