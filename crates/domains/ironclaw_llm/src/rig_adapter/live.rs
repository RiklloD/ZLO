//! Answers of rig-backed providers, shown while they are written.
//!
//! rig-core's own streams lose what makes an answer complete: the finish
//! reason, whether the stream ended or broke off, Ollama's error bodies. Its
//! buffered path loses nothing. So the streaming is done below rig: a call
//! made inside [`answered_live`] goes out as a streamed request, every
//! fragment is told to the sink as it comes, and the fragments are put
//! together ([`answer`]) into the very body a whole answer would have had.
//! rig reads that one, and everything after it is the buffered path.
//!
//! An answer that breaks off is [`LlmError::StreamInterrupted`], never a
//! short one. A server that takes no streamed request is asked again for the
//! whole answer, and from then on only for that.
//!
//! Live or whole, a tool call whose arguments are no JSON does not cost the
//! answer: rig would refuse it all, and the model never hear why.

mod answer;

pub(super) use answer::arguments;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use rig::http_client::{
    Error, HttpClientExt, LazyBody, MultipartForm, Request, Response, Result as HttpResult,
    StreamingResponse,
};
use tokio::time::{Instant, timeout, timeout_at};

use self::answer::{Answer, Said, Wire};
use crate::error::LlmError;
use crate::provider::CompletionStreamSink;

/// An answer that said it is over is given this long to say what it cost.
const LAST_WORDS: Duration = Duration::from_secs(10);

tokio::task_local! {
    /// Set while a call wants its answer live.
    static LIVE: Arc<Live>;
}

struct Live {
    sink: Arc<dyn CompletionStreamSink>,
    /// The longest the model may say nothing.
    silence: Duration,
    /// Why the answer broke off, if it did: rig has no word for it.
    broke: Mutex<Option<String>>,
}

impl Live {
    fn broken(&self, reason: impl Into<String>) -> Error {
        *self.broke.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason.into());
        Error::StreamEnded
    }

    fn silent(&self) -> Error {
        self.broken(format!(
            "the model said nothing for {} seconds",
            self.silence.as_secs()
        ))
    }
}

/// Whether the call this runs in is answered live, and so bounded here.
pub(super) fn is_live() -> bool {
    LIVE.try_with(|_| ()).is_ok()
}

/// Run `call`, one completion through a [`LiveClient`], with its answer told
/// to `sink` as it is written.
pub(super) async fn answered_live<T>(
    sink: Arc<dyn CompletionStreamSink>,
    silence: Duration,
    provider: &str,
    call: impl Future<Output = Result<T, LlmError>>,
) -> Result<T, LlmError> {
    let live = Arc::new(Live {
        sink,
        silence,
        broke: Mutex::default(),
    });
    let out = LIVE.scope(Arc::clone(&live), call).await;
    let broke = live.broke.lock().unwrap_or_else(PoisonError::into_inner);
    match (out, broke.clone()) {
        (Err(_), Some(reason)) => Err(LlmError::StreamInterrupted {
            provider: provider.to_string(),
            reason,
        }),
        (out, _) => out,
    }
}

/// The HTTP client rig's providers are given: a plain one, but for calls that
/// are answered live.
#[derive(Clone, Debug, Default)]
pub(crate) struct LiveClient {
    inner: reqwest::Client,
    /// This server takes no streamed requests.
    whole_only: Arc<AtomicBool>,
}

impl LiveClient {
    pub(crate) fn new(inner: reqwest::Client) -> Self {
        Self {
            inner,
            whole_only: Arc::default(),
        }
    }

    /// An answer that comes whole.
    async fn whole<U>(&self, request: Request<Bytes>) -> HttpResult<Response<LazyBody<U>>>
    where
        U: From<Bytes> + Send + 'static,
    {
        let answer = self.inner.send::<_, Bytes>(request).await?;
        Ok(answer.map(|body| -> LazyBody<U> {
            Box::pin(async move { body.await.map(answer::legible).map(U::from) })
        }))
    }

    /// The whole answer of a streamed request, told as it came. `None` when
    /// the server will not stream it.
    async fn live(&self, live: &Live, ask: Ask) -> HttpResult<Option<Bytes>> {
        let request = self
            .inner
            .request(ask.method, ask.uri)
            .headers(ask.headers)
            .body(ask.body);
        let response = timeout(live.silence, request.send())
            .await
            .map_err(|_| live.silent())? // silent-ok: the elapsed time is all there is to say, and said
            // Its address may hold the key.
            .map_err(|error| Error::Instance(error.without_url().into()))?;
        let status = response.status();
        if !status.is_success() {
            let said = timeout(live.silence, response.text()).await;
            let said = match said {
                Ok(Ok(said)) => said,
                Ok(Err(error)) => format!("failed to read error response body: {error}"),
                Err(_) => "failed to read error response body in time".to_string(), // silent-ok: said in the error it becomes
            };
            let refused = matches!(status.as_u16(), 400 | 404 | 405 | 415 | 422 | 501);
            if refused && said.to_lowercase().contains("stream") {
                return Ok(None);
            }
            return Err(Error::InvalidStatusCodeWithMessage(status, said));
        }
        let kind = response.headers().get(reqwest::header::CONTENT_TYPE);
        let kind = kind.and_then(|kind| kind.to_str().ok()).unwrap_or_default(); // silent-ok: an unreadable kind is not a stream's
        if ask.wire != Wire::Ollama && !kind.contains("event-stream") {
            // It answered whole, whatever it was asked.
            let body = timeout(live.silence, response.bytes()).await;
            let body = body.map_err(|_| live.silent())?; // silent-ok: as above
            return body
                .map(Some)
                .map_err(|error| Error::Instance(error.without_url().into()));
        }
        let bytes = response.bytes_stream();
        let bytes = bytes.map(|part| part.map_err(reqwest::Error::without_url));
        let whole = if ask.wire == Wire::Ollama {
            hear(live, ask.wire, lines(bytes)).await?
        } else {
            let events = bytes
                .eventsource()
                .map(|event| event.map(|event| event.data));
            hear(live, ask.wire, events).await?
        };
        Ok(Some(whole))
    }
}

/// `bytes` line by line, however the network cut them up.
fn lines<E>(
    bytes: impl futures::Stream<Item = Result<Bytes, E>> + Send + 'static,
) -> impl futures::Stream<Item = Result<String, E>> {
    let parts = (Box::pin(bytes), Vec::new());
    futures::stream::unfold(parts, |(mut bytes, mut held)| async move {
        loop {
            if let Some(end) = held.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = held.drain(..=end).collect();
                let line = String::from_utf8_lossy(&line).into_owned();
                return Some((Ok(line), (bytes, held)));
            }
            match bytes.next().await {
                Some(Ok(more)) => held.extend_from_slice(&more),
                Some(Err(error)) => return Some((Err(error), (bytes, held))),
                None if held.is_empty() => return None,
                None => {
                    let last = String::from_utf8_lossy(&std::mem::take(&mut held)).into_owned();
                    return Some((Ok(last), (bytes, held)));
                }
            }
        }
    })
}

/// Listen to `parts` until the answer is over.
async fn hear<E: std::fmt::Display>(
    live: &Live,
    wire: Wire,
    parts: impl futures::Stream<Item = Result<String, E>>,
) -> HttpResult<Bytes> {
    tokio::pin!(parts);
    let mut answer = Answer::new(wire);
    let mut until = Instant::now() + live.silence;
    loop {
        let part = match timeout_at(until, parts.next()).await {
            Ok(part) => part,
            Err(_) if answer.is_over() => None, // silent-ok: it only did not say what it cost
            Err(_) => return Err(live.silent()), // silent-ok: the elapsed time is all there is to say
        };
        let part = match part {
            Some(Ok(part)) => part,
            None if answer.is_over() => break,
            None => return Err(live.broken("the answer broke off")),
            Some(Err(_)) if answer.is_over() => break, // silent-ok: as for one that ran out of time
            Some(Err(error)) => return Err(live.broken(format!("the answer broke off: {error}"))),
        };
        if part.trim().is_empty() {
            continue;
        }
        let said = match answer.take(&part) {
            Ok(said) => said,
            Err(answer::Trouble::Refused(status, message)) => {
                return Err(Error::InvalidStatusCodeWithMessage(status, message));
            }
            Err(answer::Trouble::Garbled(why)) => {
                return Err(live.broken(format!("a part of the answer could not be read: {why}")));
            }
        };
        // Only what the model says keeps the call alive.
        if !said.is_empty() {
            until = Instant::now() + live.silence;
        }
        if answer.is_over() {
            until = until.min(Instant::now() + LAST_WORDS);
        }
        for said in said {
            match said {
                Said::Text(text) => live.sink.text_delta(text).await,
                Said::Thought(thought) => live.sink.reasoning_delta(thought).await,
                Said::Else => live.sink.progress().await,
            }
        }
        if answer.is_closed() {
            break;
        }
    }
    let whole = serde_json::to_vec(&answer.whole());
    whole
        .map(Bytes::from)
        .map_err(|error| Error::Instance(error.into()))
}

/// A request as it goes out for a live answer.
struct Ask {
    wire: Wire,
    method: rig::http_client::Method,
    uri: String,
    headers: rig::http_client::HeaderMap,
    body: Bytes,
}

impl HttpClientExt for LiveClient {
    fn send<T, U>(
        &self,
        req: Request<T>,
    ) -> impl Future<Output = HttpResult<Response<LazyBody<U>>>> + Send + 'static
    where
        T: Into<Bytes> + Send,
        U: From<Bytes> + Send + 'static,
    {
        let client = self.clone();
        let (parts, body) = req.into_parts();
        let body: Bytes = body.into();
        let live = LIVE.try_with(Arc::clone).ok(); // silent-ok: not set means nobody listens
        let live = live.filter(|_| !client.whole_only.load(Ordering::Relaxed));
        let asked = live.and_then(|live| {
            let (wire, uri, body) = answer::streamed(&parts.uri, &body)?;
            let ask = Ask {
                wire,
                method: parts.method.clone(),
                uri,
                headers: parts.headers.clone(),
                body,
            };
            Some((live, ask))
        });
        async move {
            let whole = Request::from_parts(parts, body);
            let Some((live, ask)) = asked else {
                return client.whole(whole).await;
            };
            if let Some(answer) = client.live(&live, ask).await? {
                let body: LazyBody<U> = Box::pin(async move { Ok(U::from(answer)) });
                return Response::builder().body(body).map_err(Error::Protocol);
            }
            let answer = timeout(live.silence, client.whole(whole)).await;
            let answer = answer.map_err(|_| live.silent())??; // silent-ok: the elapsed time is all there is to say
            tracing::debug!("this server does not stream answers; asking for whole ones");
            client.whole_only.store(true, Ordering::Relaxed);
            Ok(answer)
        }
    }

    fn send_multipart<U>(
        &self,
        req: Request<MultipartForm>,
    ) -> impl Future<Output = HttpResult<Response<LazyBody<U>>>> + Send + 'static
    where
        U: From<Bytes> + Send + 'static,
    {
        self.inner.send_multipart(req)
    }

    fn send_streaming<T>(
        &self,
        req: Request<T>,
    ) -> impl Future<Output = HttpResult<StreamingResponse>> + Send
    where
        T: Into<Bytes> + Send,
    {
        self.inner.send_streaming(req)
    }
}
