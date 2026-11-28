//! A message on its way to the runtime: its files' lines, its expanded
//! @-mentions sized around them, and any handoff in front. Shared by a
//! typed submit and a queued message going out ([`QueuedMentions`]).

use std::path::Path;
use std::sync::Weak;

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::{ThreadRecord, ThreadScope};
use ironclaw_orchestrator::queued_text::QueuedMessageText;
use ironclaw_product_contracts::mention::{MENTION_CONTEXT_CLOSE, MENTION_CONTEXT_OPEN};
use ironclaw_product_contracts::surface::ProductSurfaceCaller;

use super::{
    CallerThreads, HANDOFF_SEP, MENTION_CLI_LIMIT, MENTION_LOOP_LIMIT, OrchestratedProductSurface,
};

/// Who sends a message, where, and what goes in front of it.
pub(super) struct Outgoing<'a> {
    pub(super) caller: &'a ProductSurfaceCaller,
    pub(super) scope: &'a ThreadScope,
    pub(super) id: &'a ThreadId,
    /// Folders the sender grants for file mentions.
    pub(super) roots: &'a [String],
    /// Pending next-message context, put in front of the message.
    pub(super) handoff: Option<&'a str>,
    /// The caller is the thread's owner by construction (a queued message
    /// going out as its owner), so no read probe is needed.
    pub(super) owner: bool,
}

/// Expands a person's queued messages as they go out, as a typed message is
/// on submit (the engine's [`QueuedMessageText`] hook). Text that already
/// carries its expansion (a typed message the engine queued behind a busy
/// turn) goes as it is.
pub(crate) struct QueuedMentions(pub(crate) Weak<OrchestratedProductSurface>);

#[async_trait]
impl QueuedMessageText for QueuedMentions {
    async fn delivery_text(
        &self,
        thread: &ThreadRecord,
        work_dir: Option<&Path>,
        text: &str,
    ) -> String {
        let expanded = text
            .split_once(MENTION_CONTEXT_OPEN)
            .is_some_and(|(_, rest)| rest.contains(MENTION_CONTEXT_CLOSE));
        if !text.contains("[@") || expanded {
            return text.to_string();
        }
        match self.0.upgrade() {
            Some(surface) => surface.queued_delivery(thread, work_dir, text).await,
            None => text.to_string(),
        }
    }
}

impl OrchestratedProductSurface {
    /// A message as it goes to the runtime: `prompt`'s text with its
    /// @-mentions expanded, the context sized so the attachment tail and any
    /// handoff in front still fit the runtime's cap, then the tail, with the
    /// handoff (openers defused) in front.
    pub(super) async fn finish_message(
        &self,
        out: &Outgoing<'_>,
        prompt: crate::orchestration::cli_attachments::Prompt,
        cli: bool,
    ) -> String {
        let handoff = out
            .handoff
            .map(crate::orchestration::mentions::defuse_markers);
        let cap = if cli {
            MENTION_CLI_LIMIT
        } else {
            MENTION_LOOP_LIMIT
        };
        let in_front = handoff.as_ref().map_or(0, |c| c.len() + HANDOFF_SEP.len());
        let behind = if prompt.tail.is_empty() {
            0
        } else {
            prompt.tail.len() + 2
        };
        let text = self
            .expand_mentions(out, prompt.text, cli, cap.saturating_sub(in_front + behind))
            .await;
        let text = crate::orchestration::cli_attachments::join_tail(text, &prompt.tail);
        match handoff {
            Some(context) => format!("{context}{HANDOFF_SEP}{text}"),
            None => text,
        }
    }

    /// `text` with its @-mentions expanded for the sender, at most `room`
    /// bytes in all; unchanged without mentions or when the sender cannot
    /// read the thread.
    async fn expand_mentions(
        &self,
        out: &Outgoing<'_>,
        text: String,
        cli: bool,
        room: usize,
    ) -> String {
        if !text.contains("[@")
            || !(out.owner || self.caller_reads_thread(out.caller, out.id).await)
        {
            return text;
        }
        let runtime = if cli {
            crate::orchestration::mentions::MentionRuntime::Cli
        } else {
            crate::orchestration::mentions::MentionRuntime::Loop
        };
        let current_profile = if text.contains("](zlo://profile/") {
            self.engine
                .owned_thread(out.id, out.scope)
                .await
                .ok()
                .and_then(|t| t.profile_id)
        } else {
            None
        };
        let threads = CallerThreads {
            surface: self,
            caller: out.caller,
            scope: out.scope,
            current_profile: current_profile.as_ref().map(|p| p.as_str()),
        };
        let home = std::env::home_dir();
        let folder = self.workspace.host_folder(out.caller);
        let host = crate::orchestration::mentions::HostFolders {
            home: home.as_deref(),
            workspace: folder.as_deref(),
            triage: self.triage_sessions.as_deref(),
        };
        crate::orchestration::mentions::expand(&text, out.roots, host, runtime, &threads, room)
            .await
    }

    /// A queued message of `thread`'s owner as it goes out
    /// ([`QueuedMentions`]): expanded as the owner, reading files under the
    /// thread's own folder (its worktree, else its profile's folder), the
    /// root the app grants when the message is sent instead.
    async fn queued_delivery(
        &self,
        thread: &ThreadRecord,
        work_dir: Option<&Path>,
        text: &str,
    ) -> String {
        let scope = &thread.scope;
        let caller = ProductSurfaceCaller::new(
            scope.tenant_id.clone(),
            scope.user_id.clone(),
            scope.agent_id.clone(),
            scope.project_id.clone(),
        );
        let folder = match work_dir {
            Some(dir) => Some(dir.to_path_buf()),
            None => match self.engine.store().thread_profile(&thread.thread_id).await {
                Ok(Some(record)) => self.home().ok().map(|home| home.folder(&record)),
                Ok(None) => None,
                Err(error) => {
                    tracing::debug!(%error, "queued mentions: thread profile unreadable");
                    None
                }
            },
        };
        let roots: Vec<String> = folder
            .map(|f| f.to_string_lossy().into_owned())
            .into_iter()
            .collect();
        let cli = thread.runtime_id.as_str() != crate::orchestration::runtime::IRONCLAW_RUNTIME_ID;
        let out = Outgoing {
            caller: &caller,
            scope,
            id: &thread.thread_id,
            roots: &roots,
            handoff: None,
            owner: true,
        };
        let prompt = crate::orchestration::cli_attachments::Prompt {
            text: text.to_string(),
            tail: String::new(),
        };
        self.finish_message(&out, prompt, cli).await
    }
}
