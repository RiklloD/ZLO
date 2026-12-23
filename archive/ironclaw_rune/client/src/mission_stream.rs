//! Live Mission Control hint stream over SSE (`GET /api/webchat/v2/mission/events`).
//!
//! Delivers typed [`MissionHintEvent`] frames (`structure`, `attention`,
//! `outcome`, `activity`, `present`) with monotonic revision tracking so the
//! desktop store applies live verbs locally and refetches `mission.map` on
//! structural/attention changes or revision gaps. Quietly retries on drops
//! with no banner (ARCHITECTURE.md §3).

use std::time::Duration;

use eventsource_stream::Eventsource;
use futures::StreamExt;
use ironclaw_product_contracts::mission::MissionHintEvent;
use reqwest::{Method, StatusCode};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::api::{Client, V2, seg};
use crate::stream::{
    BACKOFF_STEPS, Close, RESPONSE_TIMEOUT, StreamStatus, back_off, close_after, jitter,
    with_activity_timeout,
};
use crate::wire::StreamErrorFrame;

const MISSION_ACTIVITY_TIMEOUT: Duration = Duration::from_secs(75);
const CHANNEL_DEPTH: usize = 64;
const MISSION_HINT_EVENT_NAME: &str = "mission_hint";

#[derive(Debug, Clone)]
pub enum MissionStreamMessage {
    Status(StreamStatus),
    Hint(Box<MissionHintEvent>),
    /// Older gateway without `/mission/events`.
    Unsupported,
    /// Terminal refusal (401/403 or non-retryable stream_error).
    Closed {
        reason: String,
    },
}

/// Owns the background SSE task; dropping it cancels the subscription.
pub struct MissionEventStream {
    task: JoinHandle<()>,
}

impl Drop for MissionEventStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Client {
    /// Subscribe to caller-scoped Mission Control hints.
    pub fn subscribe_mission(&self) -> (MissionEventStream, mpsc::Receiver<MissionStreamMessage>) {
        let (tx, rx) = mpsc::channel(CHANNEL_DEPTH);
        let task = tokio::spawn(run(self.clone(), tx));
        (MissionEventStream { task }, rx)
    }
}

enum Ended {
    Resume,
    Retry {
        stable: bool,
        retry_after: Option<u64>,
        listener_down: bool,
    },
    Unsupported,
    Stop(Option<String>),
}

async fn run(client: Client, tx: mpsc::Sender<MissionStreamMessage>) {
    let connection_id = format!("desktop-mission-{}", uuid::Uuid::new_v4().simple());
    let mut generation: u64 = 0;
    let mut attempt: u32 = 0;

    if tx
        .send(MissionStreamMessage::Status(StreamStatus::Connecting))
        .await
        .is_err()
    {
        return;
    }

    loop {
        generation += 1;
        let ended = connect_once(&client, &connection_id, generation, &tx).await;

        let (retry_after, listener_down) = match ended {
            Ended::Unsupported => {
                let _ = tx.send(MissionStreamMessage::Unsupported).await;
                return;
            }
            Ended::Stop(reason) => {
                if let Some(reason) = reason {
                    let _ = tx.send(MissionStreamMessage::Closed { reason }).await;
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

        let step = BACKOFF_STEPS[(attempt as usize).min(BACKOFF_STEPS.len() - 1)];
        let delay = retry_after.unwrap_or(step).max(step);
        attempt = attempt.saturating_add(1);
        let status = StreamStatus::Reconnecting {
            attempt,
            delay_secs: delay,
        };
        let wait = jitter(Duration::from_secs(delay));
        if !back_off(
            &client,
            wait,
            listener_down,
            status,
            &tx,
            MissionStreamMessage::Status,
        )
        .await
        {
            return;
        }
    }
}

async fn connect_once(
    client: &Client,
    connection_id: &str,
    generation: u64,
    tx: &mpsc::Sender<MissionStreamMessage>,
) -> Ended {
    let path = format!(
        "{V2}/mission/events?connection_id={}&connection_generation={generation}",
        seg(connection_id),
    );
    let req = client
        .request(Method::GET, &path)
        .header(reqwest::header::ACCEPT, "text/event-stream");

    let resp = match tokio::time::timeout(RESPONSE_TIMEOUT, req.send()).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) => {
            tracing::debug!(error = %e, "mission event stream connect failed");
            return Ended::Retry {
                stable: false,
                retry_after: None,
                listener_down: e.is_connect(),
            };
        }
        Err(_) => {
            tracing::debug!("mission event stream got no response in time");
            return Ended::Retry {
                stable: false,
                retry_after: None,
                listener_down: false,
            };
        }
    };

    match resp.status() {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND => return Ended::Unsupported,
        StatusCode::NO_CONTENT => {
            return Ended::Retry {
                stable: false,
                retry_after: None,
                listener_down: false,
            };
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            return Ended::Stop(Some(format!(
                "the gateway refused the mission stream ({})",
                resp.status()
            )));
        }
        status => {
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok());
            tracing::debug!(%status, "mission event stream rejected, retrying");
            return Ended::Retry {
                stable: false,
                retry_after,
                listener_down: false,
            };
        }
    }

    if tx
        .send(MissionStreamMessage::Status(StreamStatus::Live))
        .await
        .is_err()
    {
        return Ended::Stop(None);
    }
    let connected_at = Instant::now();
    let events = with_activity_timeout(resp.bytes_stream(), MISSION_ACTIVITY_TIMEOUT).eventsource();
    futures::pin_mut!(events);

    let mut clean_end = false;
    loop {
        let next = events.next().await;
        let event = match next {
            Some(Ok(event)) => event,
            Some(Err(e)) => {
                tracing::debug!(error = %e, "mission event stream read failed");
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
                .unwrap_or_else(|| "mission stream error".into());
            return Ended::Stop(Some(reason));
        }

        if event.event == MISSION_HINT_EVENT_NAME || event.event.is_empty() {
            match serde_json::from_str::<MissionHintEvent>(&event.data) {
                Ok(hint) => {
                    if tx
                        .send(MissionStreamMessage::Hint(Box::new(hint)))
                        .await
                        .is_err()
                    {
                        return Ended::Stop(None);
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, "unrecognized mission_hint payload");
                }
            }
        }
    }

    match close_after(connected_at, clean_end) {
        Close::Resume => Ended::Resume,
        Close::Retry { stable } => Ended::Retry {
            stable,
            retry_after: None,
            listener_down: false,
        },
    }
}
