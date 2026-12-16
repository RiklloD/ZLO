//! "Continue on another computer", carried by this client
//! (`ironclaw_product_contracts::thread_move`): the source's export read
//! part by part over the source's connection and posted to the target over
//! the target's, as configuration sync carries settings. The backends never
//! talk to each other. Once the target holds the whole thread the source is
//! told where it went, and keeps every row.

use ironclaw_product_contracts::thread_move::{
    ThreadMoveExportPage, ThreadMoveImportRequest, ThreadMoveImportResponse,
};
use serde_json::{Value, json};

use super::decode;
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

/// How long the carrier waits when a computer says "too many requests"
/// (its routes allow 60 a minute), and how many times before giving up.
#[cfg(not(test))]
const RATE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(test)]
const RATE_WAIT: std::time::Duration = std::time::Duration::from_millis(5);
const RATE_WAITS: u32 = 90;

/// `call`, again after a wait while the computer answers 429: a long
/// thread is many parts, and a send never fails for being long.
async fn patiently<T, F, Fut>(mut call: F) -> Result<T, ClientError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, ClientError>>,
{
    let mut waits = 0;
    loop {
        match call().await {
            Err(ClientError::Api { status: 429, .. }) if waits < RATE_WAITS => {
                waits += 1;
                tokio::time::sleep(RATE_WAIT).await;
            }
            other => return other,
        }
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
    let mut part = 0;
    let mut header = None;
    let mut moved: Option<Moved> = None;
    loop {
        let page = patiently(|| source.move_export(thread_id, part)).await?;
        let next = page.next_part;
        if let Some(first) = page.header {
            header = Some(first);
        }
        let request = ThreadMoveImportRequest {
            from_environment_id: from.environment_id.clone(),
            from_label: from.label.clone(),
            header: header
                .clone()
                .ok_or_else(|| ClientError::Decode("the first part had no header".into()))?,
            first_row: page.first_row,
            rows: page.rows,
            file: page.file,
            done: next.is_none(),
        };
        let answer = patiently(|| target.move_import(&request)).await?;
        let already_here = answer.already_here;
        let first = moved.get_or_insert_with(|| Moved {
            thread_id: answer.thread_id.clone(),
            already_here,
            notes: answer.notes.clone(),
        });
        if answer.thread_id != first.thread_id {
            return Err(ClientError::Decode(
                "the other computer answered with a different thread".into(),
            ));
        }
        match next {
            Some(n) if !already_here && n < MAX_PARTS => part = n,
            Some(_) if !already_here => {
                return Err(ClientError::Decode("this thread has too many parts".into()));
            }
            _ => break,
        }
    }
    let moved = moved.ok_or_else(|| ClientError::Decode("nothing was carried".into()))?;
    patiently(|| source.move_done(thread_id, to, &moved.thread_id)).await?;
    Ok(moved)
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

    #[tokio::test]
    async fn a_thread_is_read_from_one_computer_posted_to_the_other_and_marked() {
        let (source_base, source_seen) = crate::test_http::serve_routes(vec![
            ("/move/export", 200, PAGE),
            ("/move/done", 200, r#"{"ok":true}"#),
        ])
        .await;
        let (target_base, target_seen) = crate::test_http::serve(
            200,
            r#"{"thread_id":"t9","notes":["The folder ~/x is not on this computer"]}"#,
        )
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
        assert_eq!(moved.notes.len(), 1);
        let target = target_seen.lock().unwrap();
        assert!(
            target[0]
                .line
                .starts_with("POST /api/webchat/v2/thread-arrivals")
        );
        let posted: Value = serde_json::from_str(&target[0].body).unwrap();
        assert_eq!(posted["from_label"], "Studio");
        assert_eq!(posted["done"], true);
        assert_eq!(posted["rows"][0]["content"], "hi");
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
        let (target_base, target_seen) = crate::test_http::serve_scripted(vec![(
            "",
            vec![
                (200, r#"{"thread_id":"t9"}"#),
                (429, BUSY),
                (200, r#"{"thread_id":"t9"}"#),
            ],
        )])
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
        let posted: Vec<Value> = target
            .iter()
            .map(|seen| serde_json::from_str(&seen.body).unwrap())
            .collect();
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
}
