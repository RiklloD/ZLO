//! Bridges the client's tokio world to any other executor (Rune's).
//!
//! reqwest needs a tokio reactor; the UI runs its own executor. Every backend
//! (the gateway in use and each warm peer) shares one process-wide tokio
//! runtime on two background threads ([`shared_runtime`]), so a second
//! computer costs no extra threads or idle wakeups. Callers get back a
//! `JoinHandle`, a plain `Future` that any executor can await, so the UI
//! thread never blocks and never needs tokio itself.

use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::api::Client;
use crate::error::ClientError;
use crate::inbox_stream::{InboxEventStream, InboxStreamMessage};
use crate::stream::{EventStream, StreamMessage};

/// The one network runtime every [`Backend`] runs on. Built on first use and
/// never dropped (a static), so a backend may be dropped from any thread,
/// async context included. A failure to start is remembered and reported to
/// every caller rather than retried on each connection.
pub(crate) fn shared_runtime() -> Result<&'static Runtime, ClientError> {
    static NET: OnceLock<Result<Runtime, String>> = OnceLock::new();
    NET.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("ironclaw-net")
            .enable_all()
            .build()
            .map_err(|e| e.to_string())
    })
    .as_ref()
    .map_err(|e| ClientError::Config(format!("cannot start network runtime: {e}")))
}

/// Run a blocking closure on the shared runtime's blocking thread pool,
/// reusing worker threads instead of spawning a fresh OS thread per job.
/// Returns the unconsumed closure on error so callers can fall back to
/// `std::thread::spawn` without dropping the job.
pub fn spawn_blocking<F, T>(f: F) -> Result<JoinHandle<T>, F>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    match shared_runtime() {
        Ok(rt) => Ok(rt.spawn_blocking(f)),
        Err(_) => Err(f),
    }
}

#[derive(Clone)]
pub struct Backend {
    runtime: &'static Runtime,
    client: Client,
}

impl Backend {
    pub fn new(client: Client) -> Result<Self, ClientError> {
        Ok(Self {
            runtime: shared_runtime()?,
            client,
        })
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Run `f(client)` on the network runtime.
    pub fn spawn<F, Fut, T>(&self, f: F) -> JoinHandle<T>
    where
        F: FnOnce(Client) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.runtime.spawn(f(self.client.clone()))
    }

    pub fn subscribe(&self, thread_id: &str) -> (EventStream, mpsc::Receiver<StreamMessage>) {
        let _guard = self.runtime.enter();
        self.client.subscribe(thread_id)
    }

    /// [`Client::subscribe_in`] on the network runtime.
    pub fn subscribe_in(
        &self,
        thread_id: &str,
        lane: &crate::StreamLane,
    ) -> (EventStream, mpsc::Receiver<StreamMessage>) {
        let _guard = self.runtime.enter();
        self.client.subscribe_in(thread_id, lane)
    }

    pub fn subscribe_inbox(&self) -> (InboxEventStream, mpsc::Receiver<InboxStreamMessage>) {
        let _guard = self.runtime.enter();
        self.client.subscribe_inbox()
    }

    pub fn subscribe_mission(
        &self,
    ) -> (
        crate::mission_stream::MissionEventStream,
        mpsc::Receiver<crate::mission_stream::MissionStreamMessage>,
    ) {
        let _guard = self.runtime.enter();
        self.client.subscribe_mission()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::{Connection, Token};

    fn backend() -> Backend {
        let conn = Connection {
            base_url: "http://127.0.0.1:9".into(),
            token: Token::new("t").expect("token"),
            token_source: "test".into(),
        };
        Backend::new(Client::new(conn).expect("client")).expect("backend")
    }

    /// Each peer used to start its own two-thread runtime; they now share one.
    #[test]
    fn every_backend_shares_one_runtime() {
        let a = backend();
        let b = backend();
        assert!(std::ptr::eq(a.runtime, b.runtime));
    }

    /// Dropping a backend inside an async context must not tear a runtime
    /// down there (tokio panics on that).
    #[test]
    fn a_backend_drops_inside_async_code() {
        let b = backend();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("rt");
        rt.block_on(async move { drop(b) });
    }
}
