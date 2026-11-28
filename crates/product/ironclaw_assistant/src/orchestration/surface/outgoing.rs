//! A message on its way to the runtime: its files' lines, its expanded
//! @-mentions sized around them, and any handoff in front. Shared by a
//! typed submit and a queued message (prepared when it is queued).

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::model::ThreadScope;
use ironclaw_product_contracts::surface::ProductSurfaceCaller;

use super::{
    CallerThreads, HANDOFF_SEP, MENTION_CLI_LIMIT, MENTION_LOOP_LIMIT, OrchestratedProductSurface,
};

/// The most a message may hold on its runtime: IronClaw's loop or a CLI.
pub(super) fn cap(cli: bool) -> usize {
    if cli {
        MENTION_CLI_LIMIT
    } else {
        MENTION_LOOP_LIMIT
    }
}

/// Who sends a message, where, and what goes in front of it.
pub(super) struct Outgoing<'a> {
    pub(super) caller: &'a ProductSurfaceCaller,
    pub(super) scope: &'a ThreadScope,
    pub(super) id: &'a ThreadId,
    /// Folders the sender grants for file mentions.
    pub(super) roots: &'a [String],
    /// Pending next-message context, put in front of the message.
    pub(super) handoff: Option<&'a str>,
    /// The sender is known to own the thread (checked by the caller), so no
    /// read probe is needed.
    pub(super) owner: bool,
}

impl OrchestratedProductSurface {
    /// A message as it goes to the runtime: `prompt`'s text with its
    /// @-mentions expanded, the context sized so the attachment tail and any
    /// handoff in front still fit the runtime's cap, then the tail, with the
    /// handoff in front.
    pub(super) async fn finish_message(
        &self,
        out: &Outgoing<'_>,
        prompt: crate::orchestration::cli_attachments::Prompt,
        cli: bool,
    ) -> String {
        // Its own closing marker stays: it is where the carried context
        // ends (`mention::selection_text`, the history readers).
        let handoff = out
            .handoff
            .map(crate::orchestration::mentions::defuse_opener);
        let cap = cap(cli);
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
}
