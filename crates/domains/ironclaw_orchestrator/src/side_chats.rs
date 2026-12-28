//! Side chats: a question about a thread, answered beside it. A side chat is
//! a fork (`Engine::fork`) marked with the thread it hangs off
//! (`orch_inbox.side_chat_of`). What makes it one for its agent is here:
//! each turn is told that it only answers, and each message brings along
//! what the thread did since the one before. The thread itself hears nothing
//! of it.

use ironclaw_host_api::ids::ThreadId;
use serde_json::json;

use crate::engine::Engine;
use crate::error::OrchestratorError;
use crate::model::*;
use crate::store::{Cols, Store, s};

type Result<T> = std::result::Result<T, OrchestratorError>;

const SIDE_CHAT_PROMPT: &str = include_str!("../prompts/side_chat.md");

impl Store {
    /// The thread that `thread` is a side chat of.
    pub(crate) async fn side_chat_parent(&self, thread: &ThreadId) -> Result<Option<ThreadId>> {
        self.row(
            "SELECT side_chat_of FROM orch_inbox \
             WHERE thread_id = ?1 AND side_chat_of IS NOT NULL LIMIT 1",
            vec![s(thread.as_str())],
            |row| Cols::new(row).thread(),
        )
        .await
    }

    /// How many of `parent`'s messages its side chat `chat` has been given,
    /// as the newest transfer between them counted; `None` without any.
    async fn side_chat_has(&self, parent: &ThreadId, chat: &ThreadId) -> Result<Option<usize>> {
        let newest = self
            .lineage_rows(chat)
            .await?
            .into_iter()
            .rfind(|x| x.source_thread == *parent && x.target_thread.as_ref() == Some(chat));
        Ok(newest
            .and_then(|x| x.source_point?["messages"].as_u64())
            .map(|n| n as usize))
    }
}

impl Engine {
    /// What holds for `thread` on every turn: what the person said for all
    /// work like it, and that a side chat only answers.
    pub async fn holds_note(&self, thread: &ThreadRecord) -> Option<String> {
        let notes = [
            self.rules_note(thread).await,
            self.side_chat_note(&thread.thread_id).await,
        ];
        let notes: Vec<String> = notes.into_iter().flatten().collect();
        (!notes.is_empty()).then(|| notes.join("\n\n"))
    }

    /// What the agent of a side chat is told on every turn; `None` on any
    /// other thread.
    pub async fn side_chat_note(&self, thread: &ThreadId) -> Option<String> {
        let read = async {
            let Some(parent) = self.store().side_chat_parent(thread).await? else {
                return Ok(None);
            };
            let Some(parent) = self.store().thread(&parent).await? else {
                return Ok(None);
            };
            let title = self.name_of(&parent).await;
            // Its worktree may be gone by now: then there is nothing to name.
            let place = match self.thread_cwd(&parent).await {
                Ok(Some(folder)) => format!("The task works in {}.", folder.display()),
                Ok(None) => String::new(),
                Err(error) => {
                    tracing::debug!(%error, "a side chat is not told its task's folder");
                    String::new()
                }
            };
            Ok::<_, OrchestratorError>(Some(
                SIDE_CHAT_PROMPT
                    .trim()
                    .replace("{place}", &place)
                    .replace("{title}", title.as_deref().unwrap_or("untitled")),
            ))
        };
        match read.await {
            Ok(note) => note,
            Err(error) => {
                tracing::warn!(%error, "side chat not read; the turn runs without its note");
                None // silent-ok: additive context, the turn still runs
            }
        }
    }

    /// Before a message into the side chat `thread`: what its parent did
    /// since the side chat last heard of it goes along with that message.
    /// Nothing on any other thread, or when nothing happened.
    pub(crate) async fn catch_up_side_chat(&self, thread: &ThreadId) -> Result<()> {
        let Some(parent) = self.store().side_chat_parent(thread).await? else {
            return Ok(());
        };
        let Some(has) = self.store().side_chat_has(&parent, thread).await? else {
            return Ok(());
        };
        let Some(source) = self.store().thread(&parent).await? else {
            return Ok(());
        };
        let messages = self.history(&source).await?;
        let Some(news) = messages.get(has..).filter(|news| !news.is_empty()) else {
            return Ok(());
        };
        let budget = self.store().settings().await?.handoff_bytes;
        let Some(text) = crate::handoff::side_chat_news(news, budget) else {
            return Ok(());
        };
        self.store()
            .insert_transfer(&TransferRecord {
                id: TransferId::generate(),
                kind: TransferKind::MergeBack,
                source_thread: parent,
                target_thread: Some(thread.clone()),
                source_point: Some(json!({"messages": messages.len()})),
                base_point: Some(json!({"messages": has})),
                strategy: TransferStrategy::DeltaContext,
                status: TransferStatus::Pending,
                delivery: TransferDelivery::NextMessage,
                handoff: Some(text),
                created_by: Author::System,
                created_at: now_ms(),
                consumed_at: None,
                unattended: false,
            })
            .await
    }

    /// A side chat's agent never reaches the task it is beside.
    pub(crate) async fn refuse_from_side_chat(
        &self,
        caller: &ThreadId,
        target: &ThreadId,
    ) -> Result<()> {
        if self.store().side_chat_parent(caller).await?.as_ref() != Some(target) {
            return Ok(());
        }
        Err(OrchestratorError::request(
            "side_chat",
            "This is a side chat: it answers questions about that thread and never sends it \
             anything. The person can tell it themselves, under \"What next?\" on its card.",
        ))
    }
}
