//! Warm start: a session's engine process started in the background ahead of
//! a call about to come (an approval the person is answering, a CLI turn of
//! a thread that used computer use), so that call does not spend the
//! engine's start-up time.

use std::sync::Arc;
use std::time::Instant;

use ironclaw_product_contracts::computer_use::ComputerUseSession;

use super::{ComputerUse, Session};
use crate::stdio::StdioServer;

impl ComputerUse {
    /// Start `key`'s engine process in the background, unless it runs
    /// already. Nothing happens when no engine is attached, when the call
    /// to come (`tool`, when the caller knows it) would be refused anyway
    /// (Stop, take over, an acting tool on a read-only thread, a tool the
    /// engine lacks, a thread whose engine was switched), or when the
    /// session limit is reached. A call made meanwhile waits for the start
    /// and uses the same process; Stop or an engine switch ends it like a
    /// call's. A session warmed but never called is reaped after
    /// `warm_idle_reap` (2 min by default), not the full idle timeout.
    pub fn prewarm(&self, key: &ComputerUseSession, tool: Option<&str>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        // No `refresh_from_disk` here: callers must not block (an approval
        // being raised), and the listing that offered the tool just
        // followed `current`. A warm start of an engine switched since only
        // costs a process: the call refreshes and retires that session.
        let Some(engine) = self.attached() else {
            return;
        };
        let acts = match tool {
            Some(tool) => match engine.tool(tool) {
                Some(spec) => !spec.reads_only(),
                None => return,
            },
            None => false,
        };
        if self.stopped(key)
            || self.taken_over(key)
            || (acts && self.read_only(key))
            || self.switched().contains(key)
        {
            return;
        }
        let Ok(session) = self.session(key, &engine) else {
            return;
        };
        // Counts as use, so the idle reaper leaves it for the call to come.
        session.flags().last_used = Some(Instant::now());
        let config = self.config.clone();
        runtime.spawn(start(session, config));
    }
}

/// Start the session's process if nobody holds it and none runs.
async fn start(session: Arc<Session>, config: crate::config::ComputerUseConfig) {
    let mut stop = session.stop.subscribe();
    // A call holding it starts (or uses) the process itself.
    let Ok(mut slot) = session.server.try_lock() else {
        return;
    };
    if session.retired() || slot.as_mut().is_some_and(StdioServer::alive) {
        return;
    }
    let env = session.server_env(true);
    let started = tokio::select! {
        biased;
        _ = stop.changed() => return,
        started = StdioServer::start(&session.engine, &config, &env) => started,
    };
    match started {
        // A Stop or switch while it started: its call would have ended it.
        // silent-ok: the session's sender only goes with the session
        Ok(server) if !session.retired() && !stop.has_changed().unwrap_or(true) => {
            *slot = Some(server);
            session.flags().process_running = true;
        }
        Ok(server) => {
            server.shutdown().await;
            return;
        }
        Err(error) => {
            tracing::debug!(%error, "computer-use warm start failed");
            return;
        }
    }
    drop(slot);
    end_if_never_called(session, config.warm_idle_reap.min(config.idle_reap)).await;
}

/// The call it was warmed for never came within `limit` (an approval
/// denied, a CLI run that never used computer use): end the process, so it
/// is not kept until the next session is opened. Its slot goes at that
/// next opening (`idle_for`'s short limit).
async fn end_if_never_called(session: Arc<Session>, limit: std::time::Duration) {
    let mut stop = session.stop.subscribe();
    let mut wait = limit;
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => return,
            () = tokio::time::sleep(wait) => {}
        }
        let (called, since) = {
            let flags = session.flags();
            let called = flags.last_tool.is_some() || flags.current_tool.is_some();
            (called, flags.last_used.map(|at| at.elapsed()))
        };
        if called {
            return;
        }
        // Warmed again meanwhile: wait out only the rest of its limit.
        if let Some(rest) = since.and_then(|since| limit.checked_sub(since))
            && !rest.is_zero()
        {
            wait = rest;
            continue;
        }
        // A call holding the process now uses it.
        let Ok(mut slot) = session.server.try_lock() else {
            return;
        };
        if let Some(server) = slot.take() {
            session.flags().process_running = false;
            server.shutdown().await;
        }
        return;
    }
}
