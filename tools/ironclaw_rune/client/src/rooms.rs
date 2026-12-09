//! Rooms: a container of parallel draft threads (each with its own model
//! and context) beside one Main Bot thread that stays dormant until the
//! person talks to it. The backend owns the grouping; every write answers
//! with the room as it now is, so the app never patches a room by hand.
//!
//! The request bodies are closed on the gateway (`deny_unknown_fields`):
//! only the fields a call sets are sent.

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::api::{Client, V2, seg};
use crate::error::ClientError;
use crate::orchestration::decode;

/// What the Main Bot of a room is doing. `Dormant` until its thread exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LeadState {
    #[default]
    Dormant,
    Idle,
    Running,
    Error,
    /// A state a newer gateway added.
    #[serde(other)]
    Unknown,
}

/// A draft thread's last turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DraftTurn {
    #[default]
    Idle,
    Running,
    Error,
    #[serde(other)]
    Unknown,
}

/// One draft thread of a room, in tab order.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomDraft {
    pub thread_id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub turn_state: DraftTurn,
    #[serde(default)]
    pub last_error: Option<String>,
    /// The Main Bot neither reads nor steers this draft.
    #[serde(default)]
    pub bot_excluded: bool,
    #[serde(default)]
    pub position: i64,
    #[serde(default)]
    pub added_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

impl RoomDraft {
    /// The tab's name: the thread's title, or a placeholder before it has one.
    pub fn label(&self) -> &str {
        self.title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or("New draft")
    }
}

/// A message the Main Bot sent into a draft.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomDispatch {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub draft_thread_id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub sent_at: i64,
    #[serde(default)]
    pub settled_at: Option<i64>,
}

/// A room with its drafts.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Room {
    pub room_id: String,
    #[serde(default)]
    pub title: String,
    /// `None` while the Main Bot is dormant.
    #[serde(default)]
    pub lead_thread_id: Option<String>,
    #[serde(default)]
    pub lead_state: LeadState,
    #[serde(default)]
    pub lead_provider: Option<String>,
    #[serde(default)]
    pub lead_model: Option<String>,
    #[serde(default)]
    pub draft_count: usize,
    #[serde(default)]
    pub running_count: usize,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub archived_at: Option<i64>,
    #[serde(default)]
    pub drafts: Vec<RoomDraft>,
    #[serde(default)]
    pub dispatches: Vec<RoomDispatch>,
}

impl Room {
    /// A draft or the Main Bot has a turn going.
    pub fn running(&self) -> bool {
        self.running_count > 0
            || self.lead_state == LeadState::Running
            || self
                .drafts
                .iter()
                .any(|d| d.turn_state == DraftTurn::Running)
    }

    /// `thread_id` is one of the room's drafts or its Main Bot.
    pub fn holds(&self, thread_id: &str) -> bool {
        self.lead_thread_id.as_deref() == Some(thread_id) || self.draft(thread_id).is_some()
    }

    pub fn draft(&self, thread_id: &str) -> Option<&RoomDraft> {
        self.drafts.iter().find(|d| d.thread_id == thread_id)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RoomList {
    #[serde(default)]
    rooms: Vec<Room>,
}

/// A draft joined a room (`POST /rooms/{id}/drafts`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftAdded {
    pub room: Room,
    pub thread_id: String,
}

/// The Main Bot's thread, created or already there (`POST /rooms/{id}/lead`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadStarted {
    pub room: Room,
    pub lead_thread_id: String,
}

/// What a new room starts with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RoomSeed {
    /// One fresh draft thread.
    #[default]
    FreshDraft,
    /// An existing thread, moved in as the first draft.
    Thread(String),
    /// No drafts.
    Empty,
}

/// A new draft's thread: an existing one to move in, or the engine a fresh
/// one starts on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DraftSpec {
    pub thread_id: Option<String>,
    pub title: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// One change to a draft's place in its room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftChange {
    /// Hide the draft from the Main Bot, or show it again.
    BotExcluded(bool),
    /// Take the draft out of the room; its thread stays.
    Detach,
    /// Move the tab.
    Position(i64),
}

/// A body of only the fields that are set.
fn body<const N: usize>(fields: [(&str, Option<Value>); N]) -> Value {
    Value::Object(
        fields
            .into_iter()
            .filter_map(|(key, value)| Some((key.to_string(), value?)))
            .collect::<Map<_, _>>(),
    )
}

fn text(value: &Option<String>) -> Option<Value> {
    value.as_deref().map(|v| json!(v))
}

impl Client {
    /// The rooms, archived ones left out.
    pub async fn rooms(&self) -> Result<Vec<Room>, ClientError> {
        let list: RoomList = decode(
            self.get(&format!("{V2}/rooms?include_archived=false"))
                .await?,
        )?;
        Ok(list.rooms)
    }

    pub async fn room(&self, room_id: &str) -> Result<Room, ClientError> {
        decode(self.get(&format!("{V2}/rooms/{}", seg(room_id))).await?)
    }

    pub async fn create_room(
        &self,
        title: Option<&str>,
        seed: &RoomSeed,
    ) -> Result<Room, ClientError> {
        let (thread, fresh) = match seed {
            RoomSeed::FreshDraft => (None, true),
            RoomSeed::Thread(id) => (Some(json!(id)), false),
            RoomSeed::Empty => (None, false),
        };
        let body = body([
            ("title", title.map(|t| json!(t))),
            ("initial_thread_id", thread),
            ("create_initial_draft", Some(json!(fresh))),
        ]);
        decode(self.post(&format!("{V2}/rooms"), &body).await?)
    }

    pub async fn rename_room(&self, room_id: &str, title: &str) -> Result<Room, ClientError> {
        self.update_room(room_id, json!({ "title": title })).await
    }

    /// Archive a room: it leaves the list, its threads stay.
    pub async fn archive_room(&self, room_id: &str) -> Result<Room, ClientError> {
        self.update_room(room_id, json!({ "archive": true })).await
    }

    async fn update_room(&self, room_id: &str, body: Value) -> Result<Room, ClientError> {
        decode(
            self.post(&format!("{V2}/rooms/{}", seg(room_id)), &body)
                .await?,
        )
    }

    /// Add a draft: a fresh thread, or `spec.thread_id` moved in.
    pub async fn add_room_draft(
        &self,
        room_id: &str,
        spec: &DraftSpec,
    ) -> Result<DraftAdded, ClientError> {
        let body = body([
            ("thread_id", text(&spec.thread_id)),
            ("title", text(&spec.title)),
            ("provider", text(&spec.provider)),
            ("model", text(&spec.model)),
            ("effort", text(&spec.effort)),
        ]);
        let path = format!("{V2}/rooms/{}/drafts", seg(room_id));
        decode(self.post(&path, &body).await?)
    }

    pub async fn update_room_draft(
        &self,
        room_id: &str,
        thread_id: &str,
        change: DraftChange,
    ) -> Result<Room, ClientError> {
        let body = match change {
            DraftChange::BotExcluded(excluded) => json!({ "bot_excluded": excluded }),
            DraftChange::Detach => json!({ "detach": true }),
            DraftChange::Position(position) => json!({ "position": position }),
        };
        let path = format!("{V2}/rooms/{}/drafts/{}", seg(room_id), seg(thread_id));
        decode(self.post(&path, &body).await?)
    }

    /// Wake the Main Bot: creates and binds its thread on the first call,
    /// answers the bound one after.
    pub async fn start_room_lead(&self, room_id: &str) -> Result<LeadStarted, ClientError> {
        let path = format!("{V2}/rooms/{}/lead", seg(room_id));
        decode(self.post(&path, &json!({})).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::{Connection, Token};
    use crate::test_http::{serve, serve_routes};

    const ROOM: &str = r#"{"roomId":"room-1","title":"Launch","leadThreadId":null,"leadState":"dormant","leadProvider":null,"leadModel":null,"draftCount":2,"runningCount":1,"createdAt":10,"updatedAt":20,"archivedAt":null,"drafts":[{"threadId":"t-a","title":"Plan","provider":"claude-cli","model":"claude-fable-5-2","turnState":"running","lastError":null,"botExcluded":false,"position":0,"addedAt":11,"updatedAt":19},{"threadId":"t-b","title":null,"provider":null,"model":null,"turnState":"error","lastError":"boom","botExcluded":true,"position":1,"addedAt":12,"updatedAt":18}],"dispatches":[{"id":7,"draftThreadId":"t-a","status":"sent","sentAt":15,"settledAt":null}]}"#;

    fn client(url: String) -> Client {
        Client::new(Connection {
            base_url: url,
            token: Token::new("icd_dev_tok").unwrap(),
            token_source: "test".into(),
        })
        .unwrap()
    }

    fn sent(seen: &crate::test_http::Seen) -> Value {
        serde_json::from_str(&seen.body).unwrap()
    }

    #[test]
    fn a_room_reads_the_engine_document() {
        let room: Room = serde_json::from_str(ROOM).unwrap();
        assert_eq!(room.lead_state, LeadState::Dormant);
        assert!(room.lead_thread_id.is_none());
        assert!(room.running(), "a draft is running");
        assert_eq!(room.drafts[0].turn_state, DraftTurn::Running);
        assert_eq!(room.drafts[0].label(), "Plan");
        assert_eq!(room.drafts[1].label(), "New draft", "no title yet");
        assert!(room.drafts[1].bot_excluded);
        assert_eq!(room.drafts[1].last_error.as_deref(), Some("boom"));
        assert_eq!(room.dispatches[0].draft_thread_id, "t-a");
        assert!(room.holds("t-b") && !room.holds("t-z"));
    }

    #[test]
    fn states_a_newer_gateway_adds_still_decode() {
        let room: Room = serde_json::from_value(json!({
            "roomId": "r", "leadThreadId": "lead", "leadState": "paused",
            "drafts": [{"threadId": "t", "turnState": "queued"}]
        }))
        .unwrap();
        assert_eq!(room.lead_state, LeadState::Unknown);
        assert_eq!(room.drafts[0].turn_state, DraftTurn::Unknown);
        assert!(room.holds("lead"), "the Main Bot's thread is the room's");
        assert!(!room.running());
    }

    #[tokio::test]
    async fn the_list_asks_for_live_rooms_only() {
        let (url, seen) = serve_routes(vec![(
            "/rooms?",
            200,
            r#"{"rooms":[{"roomId":"room-1","title":"Launch"}]}"#,
        )])
        .await;
        let rooms = client(url).rooms().await.unwrap();
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].title, "Launch");
        assert_eq!(
            seen.lock().unwrap()[0].line,
            "GET /api/webchat/v2/rooms?include_archived=false HTTP/1.1"
        );
    }

    #[tokio::test]
    async fn room_writes_hit_their_routes_with_only_the_set_fields() {
        let (url, seen) = serve(200, ROOM).await;
        let c = client(url);
        c.create_room(None, &RoomSeed::FreshDraft).await.unwrap();
        c.create_room(Some("Launch"), &RoomSeed::Thread("t 1".into()))
            .await
            .unwrap();
        c.rename_room("room/1", "Ship it").await.unwrap();
        c.archive_room("room-1").await.unwrap();
        c.update_room_draft("room-1", "t-a", DraftChange::BotExcluded(true))
            .await
            .unwrap();
        c.update_room_draft("room-1", "t-a", DraftChange::Detach)
            .await
            .unwrap();
        c.update_room_draft("room-1", "t-a", DraftChange::Position(2))
            .await
            .unwrap();
        assert_eq!(c.room("room-1").await.unwrap().room_id, "room-1");
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].line, "POST /api/webchat/v2/rooms HTTP/1.1");
        assert_eq!(sent(&seen[0]), json!({ "create_initial_draft": true }));
        assert_eq!(
            sent(&seen[1]),
            json!({ "title": "Launch", "initial_thread_id": "t 1", "create_initial_draft": false })
        );
        assert_eq!(seen[2].line, "POST /api/webchat/v2/rooms/room%2F1 HTTP/1.1");
        assert_eq!(sent(&seen[2]), json!({ "title": "Ship it" }));
        assert_eq!(sent(&seen[3]), json!({ "archive": true }));
        assert_eq!(
            seen[4].line,
            "POST /api/webchat/v2/rooms/room-1/drafts/t-a HTTP/1.1"
        );
        assert_eq!(sent(&seen[4]), json!({ "bot_excluded": true }));
        assert_eq!(sent(&seen[5]), json!({ "detach": true }));
        assert_eq!(sent(&seen[6]), json!({ "position": 2 }));
        assert_eq!(seen[7].line, "GET /api/webchat/v2/rooms/room-1 HTTP/1.1");
        assert!(
            seen.iter()
                .all(|s| s.auth.as_deref() == Some("Bearer icd_dev_tok"))
        );
    }

    #[tokio::test]
    async fn a_draft_and_the_lead_answer_with_their_thread() {
        let (url, seen) = serve_routes(vec![
            (
                "/drafts",
                200,
                r#"{"room":{"roomId":"room-1","draftCount":1},"threadId":"t-new"}"#,
            ),
            (
                "/lead",
                200,
                r#"{"room":{"roomId":"room-1","leadThreadId":"t-lead","leadState":"idle"},"leadThreadId":"t-lead"}"#,
            ),
        ])
        .await;
        let c = client(url);
        let spec = DraftSpec {
            title: Some("Second take".into()),
            ..DraftSpec::default()
        };
        let added = c.add_room_draft("room-1", &spec).await.unwrap();
        assert_eq!(added.thread_id, "t-new");
        let lead = c.start_room_lead("room-1").await.unwrap();
        assert_eq!(lead.lead_thread_id, "t-lead");
        assert_eq!(lead.room.lead_state, LeadState::Idle);
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[0].line,
            "POST /api/webchat/v2/rooms/room-1/drafts HTTP/1.1"
        );
        assert_eq!(sent(&seen[0]), json!({ "title": "Second take" }));
        assert_eq!(
            seen[1].line,
            "POST /api/webchat/v2/rooms/room-1/lead HTTP/1.1"
        );
        assert_eq!(sent(&seen[1]), json!({}));
    }

    #[tokio::test]
    async fn a_refusal_carries_its_code() {
        let (url, _) = serve(
            200,
            r#"{"ok":false,"error":"room_not_found","message":"no such room"}"#,
        )
        .await;
        let err = client(url).room("gone").await.unwrap_err();
        assert!(matches!(err, ClientError::Refused { code, .. } if code == "room_not_found"));
    }
}
