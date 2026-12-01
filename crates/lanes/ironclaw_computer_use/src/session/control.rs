//! Stop, take over / hand back, turn end and the session status: what the
//! viewer's and the thread's controls do to a session.

use std::sync::Arc;

use ironclaw_host_api::ids::{TenantId, ThreadId};
use ironclaw_product_contracts::computer_use::ComputerUseSession;

use super::{ComputerUse, Session, SessionState, SessionStatus, TURN_ENDED_TIMEOUT};
use crate::live::desk;
use crate::stops::StopKey;

impl ComputerUse {
    /// Stop: abort the call in flight, kill the process, refuse new actions
    /// for the hold time (the thread's, whatever engine runs it). Take over is
    /// cleared; the user ended the session.
    pub async fn stop(&self, key: &ComputerUseSession) -> SessionStatus {
        self.live.hand_back(&desk(key));
        let session = {
            let sessions = self.sessions();
            // The caller's own session only: one person's Stop never holds
            // another user's session of the thread.
            self.record_stop(StopKey::Session(key.clone()));
            sessions.get(key).cloned()
        };
        match session {
            Some(session) => self.stop_session(key, &session).await,
            None => self.status(key),
        }
    }

    /// The thread's Stop fired: end its session, whoever's run it was.
    pub async fn stop_thread(&self, tenant_id: &TenantId, thread_id: &ThreadId) {
        let stopped: Vec<(ComputerUseSession, Arc<Session>)> = {
            let sessions = self.sessions();
            // The thread's own Stop (its run journal, or a cancel its owner
            // had accepted): the whole thread holds.
            self.record_stop(StopKey::Thread(tenant_id.clone(), thread_id.clone()));
            sessions
                .iter()
                .filter(|(key, _)| &key.tenant_id == tenant_id && &key.thread_id == thread_id)
                .map(|(key, session)| (key.clone(), Arc::clone(session)))
                .collect()
        };
        for (key, session) in stopped {
            self.stop_session(&key, &session).await;
        }
    }

    fn matching(
        &self,
        tenant_id: &TenantId,
        thread_id: &ThreadId,
    ) -> Vec<(ComputerUseSession, Arc<Session>)> {
        self.sessions()
            .iter()
            .filter(|(key, _)| &key.tenant_id == tenant_id && &key.thread_id == thread_id)
            .map(|(key, session)| (key.clone(), Arc::clone(session)))
            .collect()
    }

    /// The process side of Stop (the hold is already recorded).
    async fn stop_session(&self, key: &ComputerUseSession, session: &Session) -> SessionStatus {
        session.stop.send_modify(|epoch| *epoch += 1);
        // A call in flight owns the process and kills it itself.
        if let Ok(mut slot) = session.server.try_lock()
            && let Some(server) = slot.take()
        {
            server.shutdown().await;
            session.flags().process_running = false;
        }
        SessionStatus {
            read_only: self.read_only(key),
            ..session.status(self.stopped(key), self.taken_over(key))
        }
    }

    /// A turn on the thread ended: Open Computer Use's
    /// `notifications/turn-ended` (the engine puts its cursor away). Skipped
    /// while a call is running, and for engines that do not speak it.
    pub async fn turn_ended(&self, tenant_id: &TenantId, thread_id: &ThreadId) {
        for (_, session) in self.matching(tenant_id, thread_id) {
            if !session.engine.speaks_open_computer_use() {
                continue;
            }
            // Subscribed before taking the process: a Stop made while this
            // holds it (and so could not end it) is seen once it lets go.
            let stop = session.stop.subscribe();
            let mut held = false;
            if let Ok(mut slot) = session.server.try_lock()
                && let Some(server) = slot.as_mut()
                && server.alive()
            {
                held = true;
                let sent = tokio::time::timeout(
                    TURN_ENDED_TIMEOUT,
                    server.notify("notifications/turn-ended"),
                )
                .await;
                if !matches!(sent, Ok(Ok(()))) {
                    tracing::debug!(?sent, "computer-use turn-ended notification failed");
                    if let Some(server) = slot.take() {
                        server.shutdown().await;
                    }
                    session.flags().process_running = false;
                }
            }
            // Checked after the process went back: a Stop before this point
            // is seen here, one after it finds the process free.
            let stop_unseen = stop.has_changed().unwrap_or(true); // silent-ok: the session's sender only goes with the session
            if held && stop_unseen {
                if let Some(server) = session.server.lock().await.take() {
                    server.shutdown().await;
                }
                session.flags().process_running = false;
            }
        }
    }

    /// The user takes the desktop: every session of theirs is refused until
    /// hand back. `viewer` names the viewer holding it (released if that
    /// viewer stops polling).
    pub fn take_over_as(&self, key: &ComputerUseSession, viewer: &str) -> SessionStatus {
        self.live.take_over(&desk(key), viewer);
        self.status(key)
    }

    /// [`Self::take_over_as`] from a caller that names no viewer. `None`
    /// is kept for the port's busy answer; a take over always fits.
    pub fn take_over(&self, key: &ComputerUseSession) -> Option<SessionStatus> {
        Some(self.take_over_as(key, "route"))
    }

    pub fn hand_back(&self, key: &ComputerUseSession) -> SessionStatus {
        self.live.hand_back(&desk(key));
        self.status(key)
    }

    pub fn status(&self, key: &ComputerUseSession) -> SessionStatus {
        let taken_over = self.taken_over(key);
        let stopped = self.stopped(key);
        let status = match self.existing(key) {
            Some(session) => session.status(stopped, taken_over),
            None if stopped => SessionStatus {
                state: SessionState::Stopped,
                ..SessionStatus::none(taken_over)
            },
            None => SessionStatus::none(taken_over),
        };
        SessionStatus {
            read_only: self.read_only(key),
            ..status
        }
    }
}
