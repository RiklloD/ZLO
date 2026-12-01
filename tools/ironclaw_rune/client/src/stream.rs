//! Live thread events over SSE, with the reconnect behavior `CONTRACT.md`
//! specifies for the browser:
//!
//! - resume with `Last-Event-ID` (keep-alives carry no id, so the last real
//!   frame stays the resume point);
//! - jittered 1/2/4/8/16/30 s backoff, honoring `Retry-After`;
//! - backoff resets after the stream stayed open 15 s, including idle streams;
//! - one stable `connection_id` per subscription with an increasing
//!   `connection_generation`, so a reconnect supersedes its own old slot
//!   instead of consuming another of the 3 per-user stream slots;
//! - an activity watchdog: the server sends `keep_alive` every 15 s, so 45 s
//!   of silence means a dead connection.
//!
//! One desktop-only shortcut: when the connect itself fails (nothing listens,
//! typically a gateway restart) the backoff wait ends early as soon as a
//! plain TCP connect to the gateway succeeds, probed once a second. A refused
//! connect costs the server nothing, and HTTP-level rejections (429/503 with
//! `Retry-After`) still wait the full backoff.
//!
//! What the person sees: the gateway closes every stream after five minutes
//! by design (`SSE_MAX_LIFETIME`), so a stream that ends cleanly after being
//! open a while resumes at once and says nothing. Any other outage is
//! reported ([`StreamStatus::Reconnecting`]) only once it has lasted
//! [`OUTAGE_GRACE`] without a break; a blip, a sleep/wake or a gateway
//! restart passes silently.
//!
//! Slots: subscriptions made through one [`StreamLane`] (one per chat pane)
//! share a `connection_id`, so opening the next thread in a pane supersedes
//! the last one's server slot at once instead of leaving it held until the
//! gateway notices the dropped socket. Without that, switching threads
//! quickly filled the 3 per-user slots and the next stream got 429s.
//!
//! Dropping the [`EventStream`] handle stops the task and frees the slot.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use eventsource_stream::Eventsource;
use futures::StreamExt;
use reqwest::{Method, StatusCode};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::api::{Client, V2, seg};
use crate::wire::{StreamErrorFrame, StreamFrame};

pub(crate) const BACKOFF_STEPS: [u64; 6] = [1, 2, 4, 8, 16, 30];
const STABLE_AFTER: Duration = Duration::from_secs(15);
const ACTIVITY_TIMEOUT: Duration = Duration::from_secs(45);
const CHANNEL_DEPTH: usize = 256;
const LISTENER_PROBE: Duration = Duration::from_secs(1);
/// How long an outage lasts, uninterrupted, before it is reported.
pub const OUTAGE_GRACE: Duration = Duration::from_secs(60);
/// The gateway answers a stream request at once; a request still waiting
/// for its headers after this is a dead connection, not a slow server.
pub(crate) const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);

/// One server stream slot reused across subscriptions: every subscription
/// through a lane sends the same `connection_id` with a higher
/// `connection_generation`, so the gateway hands the newest the slot and
/// closes the one before it. Cheap to clone; clones are the same lane.
#[derive(Debug, Clone)]
pub struct StreamLane {
    inner: Arc<LaneInner>,
}

#[derive(Debug)]
struct LaneInner {
    connection_id: String,
    generation: AtomicU64,
    /// The subscription that owns the lane now; an older one stops instead
    /// of reconnecting over it.
    owner: AtomicU64,
}

impl Default for StreamLane {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamLane {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(LaneInner {
                connection_id: format!("desktop-{}", uuid::Uuid::new_v4().simple()),
                generation: AtomicU64::new(0),
                owner: AtomicU64::new(0),
            }),
        }
    }

    fn claim(&self) -> u64 {
        self.inner.owner.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn owned_by(&self, subscription: u64) -> bool {
        self.inner.owner.load(Ordering::Acquire) == subscription
    }

    fn next_generation(&self) -> u64 {
        self.inner.generation.fetch_add(1, Ordering::AcqRel) + 1
    }
}

/// When the current outage began, and whether it has been reported.
#[derive(Debug, Default)]
pub(crate) struct Outage {
    since: Option<Instant>,
    reported: bool,
}

impl Outage {
    /// The stream is open again.
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    /// A connection failed or dropped: the outage starts now unless one is
    /// already running.
    pub(crate) fn begin(&mut self) {
        self.since.get_or_insert_with(Instant::now);
    }

    /// Wait out one backoff step. `status` is reported once the outage has
    /// lasted [`OUTAGE_GRACE`] (at that moment if it falls inside this wait),
    /// and again on every later step. False when the receiver is gone.
    pub(crate) async fn wait<M>(
        &mut self,
        client: &Client,
        wait: Duration,
        listener_down: bool,
        status: StreamStatus,
        tx: &mpsc::Sender<M>,
        wrap: impl Fn(StreamStatus) -> M,
    ) -> bool {
        let deadline = Instant::now() + wait;
        if !self.reported
            && let Some(since) = self.since
        {
            let report_at = since + OUTAGE_GRACE;
            if report_at < deadline {
                // The listener coming back first ends the outage unreported.
                if pause(client, report_at, listener_down).await {
                    return true;
                }
                self.reported = true;
            }
        }
        if self.reported && tx.send(wrap(status)).await.is_err() {
            return false;
        }
        pause(client, deadline, listener_down).await;
        true
    }
}

/// Sleep until `until`; with `listener_down`, end early (true) once the
/// gateway accepts TCP again.
async fn pause(client: &Client, until: Instant, listener_down: bool) -> bool {
    if listener_down {
        wait_for_listener(client, until).await
    } else {
        tokio::time::sleep_until(until).await;
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamStatus {
    Connecting,
    Live,
    Reconnecting { attempt: u32, delay_secs: u64 },
}

#[derive(Debug, Clone)]
pub enum StreamMessage {
    Status(StreamStatus),
    Frame(Box<StreamFrame>),
    /// A frame the client could not decode. The stream continues.
    Undecodable {
        event: String,
        error: String,
    },
    /// Terminal: the stream stopped and will not reconnect.
    Closed {
        reason: String,
    },
}

/// Owns the background task; dropping it cancels the subscription.
pub struct EventStream {
    task: JoinHandle<()>,
}

impl Drop for EventStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Client {
    /// Subscribe to one thread. Must be called inside the tokio runtime
    /// (see [`crate::Backend::subscribe`]).
    pub fn subscribe(&self, thread_id: &str) -> (EventStream, mpsc::Receiver<StreamMessage>) {
        self.subscribe_in(thread_id, &StreamLane::new())
    }

    /// Subscribe to one thread in `lane`, superseding the lane's last
    /// subscription (its task stops; the gateway frees its slot).
    pub fn subscribe_in(
        &self,
        thread_id: &str,
        lane: &StreamLane,
    ) -> (EventStream, mpsc::Receiver<StreamMessage>) {
        let (tx, rx) = mpsc::channel(CHANNEL_DEPTH);
        let subscription = lane.claim();
        let task = tokio::spawn(run(
            self.clone(),
            thread_id.to_string(),
            lane.clone(),
            subscription,
            tx,
        ));
        (EventStream { task }, rx)
    }
}

enum Ended {
    /// The stream ended cleanly after staying open (the gateway's lifetime
    /// cap): reconnect at once, nothing to report.
    Resume,
    /// Network drop, rejection or a short-lived stream. Back off and retry.
    Retry {
        stable: bool,
        retry_after: Option<u64>,
        /// The TCP connect failed: nobody is listening yet.
        listener_down: bool,
    },
    /// The receiver is gone or the gateway refused for good.
    Stop(Option<String>),
}

async fn run(
    client: Client,
    thread_id: String,
    lane: StreamLane,
    subscription: u64,
    tx: mpsc::Sender<StreamMessage>,
) {
    let mut last_event_id: Option<String> = None;
    let mut attempt: u32 = 0;
    let mut outage = Outage::default();

    if tx
        .send(StreamMessage::Status(StreamStatus::Connecting))
        .await
        .is_err()
    {
        return;
    }
    loop {
        // A newer subscription in this lane took the slot: never reconnect
        // over it.
        if !lane.owned_by(subscription) {
            return;
        }
        let ended = connect_once(
            &client,
            &thread_id,
            &lane.inner.connection_id,
            lane.next_generation(),
            &mut last_event_id,
            &mut outage,
            &tx,
        )
        .await;

        let (retry_after, listener_down) = match ended {
            Ended::Stop(reason) => {
                if let Some(reason) = reason {
                    let _ = tx.send(StreamMessage::Closed { reason }).await;
                }
                return;
            }
            Ended::Resume => {
                attempt = 0;
                continue;
            }
            Ended::Retry {
                stable,
                retry_after,
                listener_down,
            } => {
                if stable {
                    attempt = 0;
                }
                (retry_after, listener_down)
            }
        };

        outage.begin();
        let step = BACKOFF_STEPS[(attempt as usize).min(BACKOFF_STEPS.len() - 1)];
        let delay = retry_after.unwrap_or(step).max(step);
        attempt = attempt.saturating_add(1);
        let status = StreamStatus::Reconnecting {
            attempt,
            delay_secs: delay,
        };
        let wait = jitter(Duration::from_secs(delay));
        if !outage
            .wait(
                &client,
                wait,
                listener_down,
                status,
                &tx,
                StreamMessage::Status,
            )
            .await
        {
            return;
        }
    }
}

/// Sleep until `deadline`, returning early (true) once the gateway accepts
/// TCP again.
async fn wait_for_listener(client: &Client, deadline: Instant) -> bool {
    let Some(addr) = listener_addr(&client.connection().base_url) else {
        tokio::time::sleep_until(deadline).await;
        return false;
    };
    while Instant::now() < deadline {
        tokio::time::sleep(LISTENER_PROBE.min(deadline - Instant::now())).await;
        let probe = tokio::net::TcpStream::connect(addr.as_str());
        if matches!(tokio::time::timeout(LISTENER_PROBE, probe).await, Ok(Ok(_))) {
            return true;
        }
    }
    false
}

fn listener_addr(base_url: &str) -> Option<String> {
    let url = reqwest::Url::parse(base_url).ok()?;
    Some(format!(
        "{}:{}",
        url.host_str()?,
        url.port_or_known_default()?
    ))
}

async fn connect_once(
    client: &Client,
    thread_id: &str,
    connection_id: &str,
    generation: u64,
    last_event_id: &mut Option<String>,
    outage: &mut Outage,
    tx: &mpsc::Sender<StreamMessage>,
) -> Ended {
    let path = format!(
        "{V2}/threads/{}/events?connection_id={}&connection_generation={generation}",
        seg(thread_id),
        seg(connection_id),
    );
    let mut req = client
        .request(Method::GET, &path)
        .header(reqwest::header::ACCEPT, "text/event-stream");
    if let Some(id) = last_event_id.as_deref() {
        req = req.header("Last-Event-ID", id);
    }

    let resp = match tokio::time::timeout(RESPONSE_TIMEOUT, req.send()).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) => {
            tracing::debug!(error = %e, "event stream connect failed");
            return Ended::Retry {
                stable: false,
                retry_after: None,
                listener_down: e.is_connect(),
            };
        }
        Err(_) => {
            tracing::debug!("event stream got no response in time");
            return Ended::Retry {
                stable: false,
                retry_after: None,
                listener_down: false,
            };
        }
    };

    match resp.status() {
        StatusCode::OK => {}
        // A newer generation of this lane holds the slot: this
        // subscription was superseded and stops.
        StatusCode::NO_CONTENT => return Ended::Stop(None),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
            return Ended::Stop(Some(format!(
                "the gateway refused the stream ({})",
                resp.status()
            )));
        }
        status => {
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok());
            tracing::debug!(%status, "event stream rejected, retrying");
            return Ended::Retry {
                stable: false,
                retry_after,
                listener_down: false,
            };
        }
    }

    // HTTP 200 is enough to clear an old reconnect banner. An idle thread
    // need not emit a new application event before it is connected.
    outage.clear();
    if tx
        .send(StreamMessage::Status(StreamStatus::Live))
        .await
        .is_err()
    {
        return Ended::Stop(None);
    }
    let connected_at = Instant::now();
    let events = with_activity_timeout(resp.bytes_stream(), ACTIVITY_TIMEOUT).eventsource();
    futures::pin_mut!(events);

    let mut clean_end = false;
    loop {
        let next = events.next().await;
        let event = match next {
            Some(Ok(event)) => event,
            Some(Err(e)) => {
                tracing::debug!(error = %e, "event stream read failed");
                break;
            }
            None => {
                clean_end = true;
                break;
            }
        };

        if event.event == "stream_error" {
            let frame: StreamErrorFrame =
                serde_json::from_str(&event.data).unwrap_or(StreamErrorFrame {
                    error: None,
                    kind: None,
                    retryable: true,
                });
            if frame.retryable {
                break;
            }
            let reason = frame
                .kind
                .or(frame.error)
                .unwrap_or_else(|| "stream error".into());
            return Ended::Stop(Some(reason));
        }

        let message = match serde_json::from_str::<StreamFrame>(&event.data) {
            Ok(frame) => {
                if !event.id.is_empty() {
                    *last_event_id = Some(event.id.clone());
                }
                StreamMessage::Frame(Box::new(frame))
            }
            Err(e) => StreamMessage::Undecodable {
                event: event.event.clone(),
                error: e.to_string(),
            },
        };
        if tx.send(message).await.is_err() {
            return Ended::Stop(None);
        }
    }

    ended_after(connected_at, clean_end)
}

/// How a stream that reached 200 closed.
pub(crate) enum Close {
    /// Clean close after it stayed open: the gateway's lifetime cap.
    /// Reconnect at once.
    Resume,
    /// Dropped, or closed quickly (back off so a gateway that keeps closing
    /// at once is not hammered). `stable` resets the backoff.
    Retry { stable: bool },
}

pub(crate) fn close_after(connected_at: Instant, clean_end: bool) -> Close {
    let stable = connected_at.elapsed() >= STABLE_AFTER;
    if stable && clean_end {
        Close::Resume
    } else {
        Close::Retry { stable }
    }
}

fn ended_after(connected_at: Instant, clean_end: bool) -> Ended {
    match close_after(connected_at, clean_end) {
        Close::Resume => Ended::Resume,
        Close::Retry { stable } => Ended::Retry {
            stable,
            retry_after: None,
            listener_down: false,
        },
    }
}

/// Watch raw transport activity, before the SSE parser discards comment heartbeats.
pub(crate) fn with_activity_timeout<S, T, E>(
    stream: S,
    silence: Duration,
) -> impl futures::Stream<Item = Result<T, std::io::Error>>
where
    S: futures::Stream<Item = Result<T, E>>,
    E: std::error::Error + Send + Sync + 'static,
{
    futures::stream::unfold(Some(Box::pin(stream)), move |stream| async move {
        let mut stream = stream?;
        match tokio::time::timeout(silence, stream.next()).await {
            Ok(Some(item)) => Some((item.map_err(std::io::Error::other), Some(stream))),
            Ok(None) => None,
            Err(_) => Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "event stream went silent",
                )),
                None,
            )),
        }
    })
}

/// +/-20% jitter so many clients don't reconnect in lockstep.
pub(crate) fn jitter(base: Duration) -> Duration {
    let r = (uuid::Uuid::new_v4().as_u128() % 401) as f64 / 1000.0; // 0.0..=0.4
    base.mul_f64(0.8 + r)
}

#[cfg(test)]
mod tests {
    use super::{listener_addr, with_activity_timeout};
    use eventsource_stream::Eventsource;
    use futures::StreamExt;
    use std::time::Duration;

    #[tokio::test]
    async fn comment_heartbeats_keep_an_idle_stream_alive() {
        let comments = futures::stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            Some((Ok::<_, std::io::Error>(": heartbeat\n\n"), ()))
        });
        let events = with_activity_timeout(comments, Duration::from_millis(30)).eventsource();
        futures::pin_mut!(events);
        // Comments produce no application event, but they prove transport liveness.
        assert!(
            tokio::time::timeout(Duration::from_millis(100), events.next())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_silent_transport_still_times_out() {
        let bytes = futures::stream::pending::<Result<&str, std::io::Error>>();
        let watched = with_activity_timeout(bytes, Duration::from_millis(5));
        futures::pin_mut!(watched);
        assert_eq!(
            watched
                .next()
                .await
                .expect("watchdog result")
                .expect_err("silent stream")
                .kind(),
            std::io::ErrorKind::TimedOut
        );
        assert!(watched.next().await.is_none());
    }

    fn client(base_url: String) -> crate::Client {
        crate::Client::new(crate::Connection {
            base_url,
            token: crate::Token::new("test-token").expect("token"),
            token_source: "test".into(),
        })
        .expect("client")
    }

    #[test]
    fn a_clean_close_after_a_stable_stream_resumes_at_once() {
        use super::{Close, close_after};
        use tokio::time::Instant;
        let long_ago = Instant::now() - Duration::from_secs(5 * 60);
        // The gateway's five-minute cap: reconnect now, report nothing.
        assert!(matches!(close_after(long_ago, true), Close::Resume));
        // A dropped connection backs off (from the first step).
        assert!(matches!(
            close_after(long_ago, false),
            Close::Retry { stable: true }
        ));
        // A stream the gateway closes right away is not hammered.
        assert!(matches!(
            close_after(Instant::now(), true),
            Close::Retry { stable: false }
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn an_outage_is_reported_only_after_a_minute_without_a_break() {
        use super::{OUTAGE_GRACE, Outage, StreamStatus};
        let c = client("http://127.0.0.1:9".into());
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let status = StreamStatus::Reconnecting {
            attempt: 1,
            delay_secs: 1,
        };
        let mut outage = Outage::default();
        outage.begin();
        let started = tokio::time::Instant::now();
        // Backoff steps inside the grace say nothing.
        for step in [1, 2, 4, 8, 16] {
            assert!(
                outage
                    .wait(&c, Duration::from_secs(step), false, status, &tx, |s| s)
                    .await
            );
            outage.begin();
        }
        assert!(rx.try_recv().is_err(), "31 s down: still silent");
        // The step that crosses the minute reports at the minute.
        let reported = tokio::spawn(async move { rx.recv().await.map(|s| (s, rx)) });
        assert!(
            outage
                .wait(&c, Duration::from_secs(30), false, status, &tx, |s| s)
                .await
        );
        let (got, mut rx) = reported.await.expect("join").expect("reported");
        assert_eq!(got, status);
        assert!(started.elapsed() >= OUTAGE_GRACE);
        // Back online, then a new blip: silent again.
        outage.clear();
        outage.begin();
        assert!(
            outage
                .wait(&c, Duration::from_secs(1), false, status, &tx, |s| s)
                .await
        );
        assert!(
            rx.try_recv().is_err(),
            "a fresh outage starts its own grace"
        );
    }

    /// Opening the next thread in a pane takes over the pane's server slot
    /// (same `connection_id`, higher generation) instead of holding another
    /// of the gateway's three per-person slots; a superseded stream (204)
    /// stops instead of reconnecting over the new one.
    #[tokio::test]
    async fn a_lane_reuses_its_slot_across_threads() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        use super::{StreamLane, StreamMessage, StreamStatus};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (seen_tx, seen_rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let line = head.lines().next().unwrap_or_default().to_string();
                let _ = seen_tx.send(line);
                let _ = sock.write_all(
                    b"HTTP/1.1 204 No Content\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                );
            }
        });
        let c = client(format!("http://{addr}"));
        let lane = StreamLane::new();

        let query = |line: &str, key: &str| -> String {
            line.split(['?', '&', ' '])
                .find_map(|p| p.strip_prefix(&format!("{key}=")).map(str::to_string))
                .expect(key)
        };

        for (thread, generation) in [("t-a", "1"), ("t-b", "2")] {
            let (_stream, mut rx) = c.subscribe_in(thread, &lane);
            let mut messages = Vec::new();
            while let Some(m) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("ends")
            {
                messages.push(m);
            }
            // Connecting, then the 204 ends it: no reconnect, no banner.
            assert!(matches!(
                messages.as_slice(),
                [StreamMessage::Status(StreamStatus::Connecting)]
            ));
            let line = seen_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("request");
            assert!(
                line.contains(&format!("/threads/{thread}/events")),
                "{line}"
            );
            assert_eq!(query(&line, "connection_generation"), generation);
            assert_eq!(query(&line, "connection_id"), lane.inner.connection_id);
        }
    }

    #[test]
    fn listener_addr_fills_default_ports() {
        assert_eq!(
            listener_addr("http://127.0.0.1:3000").as_deref(),
            Some("127.0.0.1:3000")
        );
        assert_eq!(
            listener_addr("http://localhost").as_deref(),
            Some("localhost:80")
        );
        assert_eq!(listener_addr("not a url"), None);
    }
}
