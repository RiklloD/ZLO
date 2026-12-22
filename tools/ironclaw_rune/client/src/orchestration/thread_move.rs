//! "Continue on another computer", carried by this client
//! (`ironclaw_product_contracts::thread_move`): the source's export read
//! part by part over the source's connection and posted to the target over
//! the target's, as configuration sync carries settings. The backends never
//! talk to each other. Once the target holds the whole thread the source is
//! told where it went, and keeps every row.
//!
//! Before anything lands the carrier asks the target which providers are
//! signed in there: a thread whose provider is not gets a note in its
//! timeline there (and in [`Moved::notes`]). A send that stops tells the
//! source ([`THREAD_MOVE_NOT_LANDED_PART`]) so the thread is free there
//! again at once, unless the target may hold it.

use ironclaw_product_contracts::thread_move::{
    THREAD_MOVE_ABORT_PART, THREAD_MOVE_MAX_ROWS_PER_PART, THREAD_MOVE_NOT_LANDED_PART,
    ThreadMoveExportPage, ThreadMoveHeader, ThreadMoveImportRequest, ThreadMoveImportResponse,
};
use serde_json::{Value, json};

use super::{ProviderCatalog, decode};
use crate::api::{Client, V2, seg};
use crate::error::ClientError;

/// Most parts one thread is read in (rows pages plus chunked attachments/files).
const MAX_PARTS: u32 = 2048;

/// One computer as the carrier names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveEnd {
    pub environment_id: String,
    pub label: String,
}

/// What a move did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    /// The thread's id on the target.
    pub thread_id: String,
    /// The target already held it whole: this send wrote nothing there.
    pub already_here: bool,
    /// What did not come across as it was.
    pub notes: Vec<String>,
}

impl Client {
    /// One part of a thread for another computer (`POST
    /// /threads/{id}/move/export`). A running thread is refused.
    pub async fn move_export(
        &self,
        thread_id: &str,
        part: u32,
    ) -> Result<ThreadMoveExportPage, ClientError> {
        let path = format!("{V2}/threads/{}/move/export", seg(thread_id));
        decode(
            self.post::<_, Value>(&path, &json!({ "part": part }))
                .await?,
        )
    }

    /// One part of a thread arriving here (`POST /thread-arrivals`).
    pub async fn move_import(
        &self,
        request: &ThreadMoveImportRequest,
    ) -> Result<ThreadMoveImportResponse, ClientError> {
        decode(
            self.post::<_, Value>(&format!("{V2}/thread-arrivals"), request)
                .await?,
        )
    }

    /// The thread now continues on `to` as `to_thread_id` (`POST
    /// /threads/{id}/move/done`): marked moved and settled here.
    pub async fn move_done(
        &self,
        thread_id: &str,
        to: &MoveEnd,
        to_thread_id: &str,
    ) -> Result<(), ClientError> {
        let path = format!("{V2}/threads/{}/move/done", seg(thread_id));
        let body = json!({
            "to_environment_id": to.environment_id,
            "to_label": to.label,
            "to_thread_id": to_thread_id,
        });
        decode::<Value>(self.post::<_, Value>(&path, &body).await?).map(|_| ())
    }
}

/// Carry `thread_id` from `source` (the computer `from`) to `target` (the
/// computer `to`), then mark it moved on the source. The header comes on
/// part 0 and goes with every part. Sending a thread the target already
/// holds whole stops after the first part and still marks the source, so a
/// send cut short before its last step can be finished; one cut short
/// earlier starts over on the target from part 0.
pub async fn move_thread(
    source: &Client,
    target: &Client,
    thread_id: &str,
    from: &MoveEnd,
    to: &MoveEnd,
) -> Result<Moved, ClientError> {
    let carried = carry(source, target, thread_id, from, to).await;
    let moved = match carried {
        Ok(moved) => moved,
        Err((error, stopped)) => {
            // An older source knows only the abort.
            let parts: &[u32] = match stopped {
                Stopped::Unstarted => &[],
                Stopped::NotLanded => &[THREAD_MOVE_NOT_LANDED_PART, THREAD_MOVE_ABORT_PART],
                Stopped::Unknown => &[THREAD_MOVE_ABORT_PART],
            };
            for part in parts {
                match source.move_export(thread_id, *part).await {
                    Ok(_) => break,
                    // Best effort: the hold also lapses on its own.
                    Err(abort) => {
                        tracing::debug!(%abort, "thread move: the source was not told it stopped");
                    }
                }
            }
            return Err(error);
        }
    };
    if let Err(err) = source.move_done(thread_id, to, &moved.thread_id).await {
        return Err(ClientError::Config(format!(
            "Thread landed on {}, but marking the copy here failed ({err}). Send again to finish.",
            to.label
        )));
    }
    Ok(moved)
}

/// The note a thread gets when its provider is set up on the target but
/// signed in nowhere there. (One not set up there at all the target notes
/// itself, as it moves the thread to its default engine.)
pub fn readiness_note(
    catalog: &ProviderCatalog,
    header: &ThreadMoveHeader,
    to_label: &str,
) -> Option<String> {
    let on_runtime: Vec<_> = catalog
        .providers
        .iter()
        .filter(|p| p.runtime == header.runtime_id)
        .collect();
    let same: Vec<_> = on_runtime
        .iter()
        .filter(|p| header.provider.as_deref() == Some(p.provider.as_str()))
        .collect();
    let candidates = if same.is_empty() {
        on_runtime.iter().collect()
    } else {
        same
    };
    let first = candidates.first()?;
    if candidates.iter().any(|p| p.authenticated) {
        return None;
    }
    Some(format!(
        "{} is not signed in on {to_label}. Sign in there before this thread's next turn.",
        first.name
    ))
}

/// Where a send stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopped {
    /// Before part 0 was served: the source holds nothing for it.
    Unstarted,
    /// The target does not have the thread.
    NotLanded,
    /// The last part went out and nobody said what became of it.
    Unknown,
}

/// Whether the target, asked to finish, did nothing of the kind: it was
/// never reached, or it refused.
fn not_taken(error: &ClientError) -> bool {
    match error {
        ClientError::Network(error) => error.is_connect() || error.is_builder(),
        ClientError::Api { status, .. } => (400..500).contains(status),
        ClientError::Refused { .. }
        | ClientError::Config(_)
        | ClientError::NoToken(_)
        | ClientError::Away(_) => true,
        ClientError::Decode(_) => false,
    }
}

/// Every part, source to target; `Err` says where it stopped.
async fn carry(
    source: &Client,
    target: &Client,
    thread_id: &str,
    from: &MoveEnd,
    to: &MoveEnd,
) -> Result<Moved, (ClientError, Stopped)> {
    let mut part = 0;
    let mut header: Option<ThreadMoveHeader> = None;
    let mut readiness: Option<String> = None;
    let mut moved: Option<Moved> = None;
    let mut compat = CompatStrip::default();
    let mut accepted = CompatStrip::default();
    loop {
        let before = if header.is_some() {
            Stopped::NotLanded
        } else {
            Stopped::Unstarted
        };
        let page = source
            .move_export(thread_id, part)
            .await
            .map_err(|e| (e, before))?;
        let next = page.next_part;
        if let Some(first) = page.header {
            // Best effort: an older target or a failed read leaves no note.
            readiness = match target.providers().await {
                Ok(catalog) => readiness_note(&catalog, &first, &to.label),
                Err(error) => {
                    tracing::debug!(%error, "thread move: target providers unread");
                    None
                }
            };
            header = Some(first);
        }
        let mut rows = page.rows;
        if next.is_none()
            && rows.len() < THREAD_MOVE_MAX_ROWS_PER_PART
            && let Some(note) = &readiness
        {
            rows.push(json!({"kind": "system", "content": note}));
        }
        let mut request = ThreadMoveImportRequest {
            from_environment_id: from.environment_id.clone(),
            from_label: from.label.clone(),
            header: header.clone().ok_or_else(|| {
                (
                    ClientError::Decode("the first part had no header".into()),
                    Stopped::Unstarted,
                )
            })?,
            first_row: page.first_row,
            rows,
            file: page.file,
            done: next.is_none(),
        };
        compat.apply(&mut request);
        let answer = loop {
            let carried = CompatStrip::present(&request);
            match target.move_import(&request).await {
                Ok(answer) => {
                    accepted.record_accepted(&carried);
                    break answer;
                }
                Err(ClientError::Api {
                    status: 400 | 422,
                    ref message,
                    ..
                }) if message.to_ascii_lowercase().contains("unknown field")
                    && compat.strip_for_error(message, &carried, &accepted) =>
                {
                    compat.apply(&mut request);
                }
                Err(e) => {
                    let stopped = if request.done && !not_taken(&e) {
                        Stopped::Unknown
                    } else {
                        Stopped::NotLanded
                    };
                    return Err((e, stopped));
                }
            }
        };
        let already_here = answer.already_here;
        let first = moved.get_or_insert_with(|| Moved {
            thread_id: answer.thread_id.clone(),
            already_here,
            notes: answer.notes.clone(),
        });
        if answer.thread_id != first.thread_id {
            return Err((
                ClientError::Decode("the other computer answered with a different thread".into()),
                Stopped::Unknown,
            ));
        }
        match next {
            Some(n) if !already_here && n < MAX_PARTS => part = n,
            Some(_) if !already_here => {
                return Err((
                    ClientError::Decode("this thread has too many parts".into()),
                    Stopped::NotLanded,
                ));
            }
            _ => break,
        }
    }
    let mut moved = moved.ok_or_else(|| {
        (
            ClientError::Decode("nothing was carried".into()),
            Stopped::NotLanded,
        )
    })?;
    moved.notes.extend(readiness);
    Ok(moved)
}

#[derive(Default)]
struct CompatStrip {
    workspace: bool,
    sha256: bool,
    walked: bool,
}

impl CompatStrip {
    fn present(req: &ThreadMoveImportRequest) -> Self {
        Self {
            workspace: req.header.workspace.is_some(),
            sha256: req.file.as_ref().is_some_and(|f| f.sha256.is_some()),
            walked: req.file.as_ref().is_some_and(|f| f.walked),
        }
    }

    fn record_accepted(&mut self, carried: &Self) {
        self.workspace |= carried.workspace;
        self.sha256 |= carried.sha256;
        self.walked |= carried.walked;
    }

    /// Enable stripping for the specific unsupported field named by `message`
    /// (never stripping a field the target already accepted). Returns `true` if
    /// at least one new strip flag was enabled.
    fn strip_for_error(&mut self, message: &str, carried: &Self, accepted: &Self) -> bool {
        let lower = message.to_ascii_lowercase();
        let mut changed = false;
        let named_workspace = lower.contains("workspace");
        let named_sha256 = lower.contains("sha256");
        let named_walked = lower.contains("walked");
        let named_any = named_workspace || named_sha256 || named_walked;
        if (named_workspace || !named_any)
            && carried.workspace
            && !accepted.workspace
            && !self.workspace
        {
            self.workspace = true;
            changed = true;
        }
        if (named_sha256 || !named_any) && carried.sha256 && !accepted.sha256 && !self.sha256 {
            self.sha256 = true;
            changed = true;
        }
        if (named_walked || !named_any) && carried.walked && !accepted.walked && !self.walked {
            self.walked = true;
            changed = true;
        }
        changed
    }

    fn apply(&self, req: &mut ThreadMoveImportRequest) {
        if self.workspace {
            req.header.workspace = None;
        }
        if let Some(file) = req.file.as_mut() {
            if self.sha256 {
                // Never forward the `"gone"` walked-file sentinel when the
                // target cannot read `sha256` to discard it.
                if file.sha256.as_deref() == Some("gone") {
                    req.file = None;
                    return;
                }
                file.sha256 = None;
            }
            if self.walked {
                file.walked = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(base: &str) -> Client {
        Client::new(crate::connection::Connection {
            base_url: base.to_string(),
            token: crate::connection::Token::new("t").unwrap(),
            token_source: "test".into(),
        })
        .unwrap()
    }

    fn ends() -> (MoveEnd, MoveEnd) {
        (
            MoveEnd {
                environment_id: "env-studio".into(),
                label: "Studio".into(),
            },
            MoveEnd {
                environment_id: "env-laptop".into(),
                label: "Laptop".into(),
            },
        )
    }

    const PAGE: &str = r#"{"header":{"source_thread_id":"t1","runtime_id":"ironclaw","handoff":"Context handoff (x).","rows":1},
        "first_row":0,"rows":[{"kind":"user","content":"hi"}]}"#;
    /// The target's providers: the thread's engine there, signed out.
    const SIGNED_OUT: &str = r#"{"providers":[{"provider":"nearai","name":"NEAR AI","runtime":"ironclaw","authenticated":false}]}"#;

    fn posts(seen: &[crate::test_http::Seen]) -> Vec<Value> {
        seen.iter()
            .filter(|s| s.line.starts_with("POST"))
            .map(|s| serde_json::from_str(&s.body).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn a_thread_is_read_from_one_computer_posted_to_the_other_and_marked() {
        let (source_base, source_seen) = crate::test_http::serve_routes(vec![
            ("/move/export", 200, PAGE),
            ("/move/done", 200, r#"{"ok":true}"#),
        ])
        .await;
        let (target_base, target_seen) = crate::test_http::serve_routes(vec![
            ("/providers", 200, SIGNED_OUT),
            (
                "",
                200,
                r#"{"thread_id":"t9","notes":["The folder ~/x is not on this computer"]}"#,
            ),
        ])
        .await;
        let (from, to) = ends();
        let moved = move_thread(
            &client(&source_base),
            &client(&target_base),
            "t1",
            &from,
            &to,
        )
        .await
        .unwrap();
        assert_eq!(moved.thread_id, "t9");
        // The target's note, then the carrier's: NEAR AI is signed out there.
        assert_eq!(moved.notes.len(), 2, "{:?}", moved.notes);
        assert!(moved.notes[1].contains("NEAR AI is not signed in on Laptop"));
        let target = target_seen.lock().unwrap();
        assert!(target[0].line.starts_with("GET /api/webchat/v2/providers"));
        assert!(
            target[1]
                .line
                .starts_with("POST /api/webchat/v2/thread-arrivals")
        );
        let posted = &posts(&target)[0];
        assert_eq!(posted["from_label"], "Studio");
        assert_eq!(posted["done"], true);
        assert_eq!(posted["rows"][0]["content"], "hi");
        // The note lands in the thread there, after its rows.
        assert_eq!(posted["rows"][1]["kind"], "system");
        assert!(
            posted["rows"][1]["content"]
                .as_str()
                .is_some_and(|c| c.contains("not signed in on Laptop"))
        );
        let source = source_seen.lock().unwrap();
        assert!(
            source[1]
                .line
                .starts_with("POST /api/webchat/v2/threads/t1/move/done")
        );
        let done: Value = serde_json::from_str(&source[1].body).unwrap();
        assert_eq!(
            done,
            json!({"to_environment_id": "env-laptop", "to_label": "Laptop", "to_thread_id": "t9"})
        );
    }

    /// Part 0 carries the header, later parts none: the carrier sends part
    /// 0's with each. A computer that says "too many requests" is waited
    /// out, never a failed send.
    #[tokio::test]
    async fn the_first_header_goes_with_every_part_and_a_busy_computer_is_waited_for() {
        const FIRST: &str = r#"{"header":{"source_thread_id":"t1","runtime_id":"ironclaw","handoff":"Context handoff (x).","rows":2},
            "first_row":0,"rows":[{"kind":"user","content":"hi"}],"next_part":1}"#;
        const SECOND: &str = r#"{"first_row":1,"rows":[{"kind":"assistant","content":"yo"}]}"#;
        const BUSY: &str = r#"{"error":"rate_limited","kind":"rate_limited","retryable":true}"#;
        let (source_base, source_seen) = crate::test_http::serve_scripted(vec![
            (
                "/move/export",
                vec![(200, FIRST), (429, BUSY), (200, SECOND)],
            ),
            ("/move/done", vec![(429, BUSY), (200, r#"{"ok":true}"#)]),
        ])
        .await;
        let (target_base, target_seen) = crate::test_http::serve_scripted(vec![
            ("/providers", vec![(200, "{}")]),
            (
                "",
                vec![
                    (200, r#"{"thread_id":"t9"}"#),
                    (429, BUSY),
                    (200, r#"{"thread_id":"t9"}"#),
                ],
            ),
        ])
        .await;
        let (from, to) = ends();
        let moved = move_thread(
            &client(&source_base),
            &client(&target_base),
            "t1",
            &from,
            &to,
        )
        .await
        .unwrap();
        assert_eq!(moved.thread_id, "t9");
        let target = target_seen.lock().unwrap();
        let posted = posts(&target);
        assert_eq!(posted.len(), 3, "the second part was posted again");
        assert_eq!(posted[2]["header"]["source_thread_id"], "t1");
        assert_eq!(posted[2]["first_row"], 1);
        assert_eq!(posted[2]["done"], true);
        assert_eq!(posted[0]["done"], false);
        let source = source_seen.lock().unwrap();
        assert_eq!(
            source
                .iter()
                .filter(|s| s.line.contains("/move/done"))
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn a_running_thread_is_refused_before_anything_reaches_the_target() {
        let (source_base, _) = crate::test_http::serve(
            200,
            r#"{"ok":false,"error":"thread_running","message":"This thread is still working. Send it once the turn ends."}"#,
        )
        .await;
        let (target_base, target_seen) = crate::test_http::serve(200, "{}").await;
        let (from, to) = ends();
        let err = move_thread(
            &client(&source_base),
            &client(&target_base),
            "t1",
            &from,
            &to,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&err, ClientError::Refused { code, .. } if code == "thread_running"),
            "{err:?}"
        );
        assert!(target_seen.lock().unwrap().is_empty());
    }

    /// A send the target refuses part way tells the source it stopped, so
    /// the thread is free there again at once (not after the hold lapses).
    #[tokio::test]
    async fn a_send_that_stops_part_way_releases_the_source() {
        const FIRST: &str = r#"{"header":{"source_thread_id":"t1","runtime_id":"ironclaw","handoff":"Context handoff (x).","rows":2},
            "first_row":0,"rows":[{"kind":"user","content":"hi"}],"next_part":1}"#;
        let (source_base, source_seen) = crate::test_http::serve_scripted(vec![(
            "/move/export",
            vec![(200, FIRST), (200, "{}")],
        )])
        .await;
        let (target_base, _) = crate::test_http::serve_routes(vec![
            ("/providers", 200, "{}"),
            (
                "",
                200,
                r#"{"ok":false,"error":"move_file_damaged","message":"n.txt arrived damaged."}"#,
            ),
        ])
        .await;
        let (from, to) = ends();
        let err = move_thread(
            &client(&source_base),
            &client(&target_base),
            "t1",
            &from,
            &to,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&err, ClientError::Refused { code, .. } if code == "move_file_damaged"),
            "{err:?}"
        );
        let source = source_seen.lock().unwrap();
        assert_eq!(source.len(), 2, "part 0, then that it did not land");
        let abort: Value = serde_json::from_str(&source[1].body).unwrap();
        assert_eq!(abort["part"], json!(THREAD_MOVE_NOT_LANDED_PART));
        assert!(!source.iter().any(|s| s.line.contains("/move/done")));
    }

    /// An older target (axum 0.8 `deny_unknown_fields` -> HTTP 422 with
    /// "unknown field") still receives the thread after stripping `workspace`
    /// and `sha256`.
    #[tokio::test]
    async fn older_target_422_strips_newer_fields_and_succeeds() {
        const PART0: &str = r#"{"header":{"source_thread_id":"t1","runtime_id":"ironclaw","handoff":"Context handoff (x).","rows":1,"workspace":{"remote":"https://example.invalid/repo.git","branch":"main","head":"abc"}},"first_row":0,"rows":[{"kind":"user","content":"hi"}],"next_part":null}"#;
        let (source_base, _) = crate::test_http::serve_routes(vec![
            ("/move/export", 200, PART0),
            ("/move/done", 200, r#"{"ok":true}"#),
        ])
        .await;
        let (target_base, target_seen) = crate::test_http::serve_scripted(vec![
            ("/providers", vec![(200, "{}")]),
            (
                "/thread-arrivals",
                vec![
                    (
                        422,
                        "Failed to deserialize the JSON body into the target type: unknown field `workspace`",
                    ),
                    (200, r#"{"thread_id":"t-arrived","already_here":false,"notes":[]}"#),
                ],
            ),
        ])
        .await;
        let (from, to) = ends();
        let moved = move_thread(
            &client(&source_base),
            &client(&target_base),
            "t1",
            &from,
            &to,
        )
        .await
        .unwrap();
        assert_eq!(moved.thread_id, "t-arrived");
        let arrivals: Vec<_> = target_seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.line.contains("/thread-arrivals"))
            .cloned()
            .collect();
        assert_eq!(arrivals.len(), 2);
        let first: Value = serde_json::from_str(&arrivals[0].body).unwrap();
        let retry: Value = serde_json::from_str(&arrivals[1].body).unwrap();
        assert!(first["header"]["workspace"].is_object());
        assert!(retry["header"].get("workspace").is_none());
    }
}
