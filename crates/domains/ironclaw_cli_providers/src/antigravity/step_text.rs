//! What one step of agy's session log says: whether a model step is the
//! prompt's final answer (and a blank one), and the failures agy writes
//! there without an API status of their own. Pure text and bytes;
//! [`super::outcome`] reads the log.

use serde_json::Value;

use super::ownership::fields;

/// Fields of a model step's payload (`PLANNER_RESPONSE`): the reply under
/// 20, its text at 1, its tool calls at 7.
const STEP_REPLY: u64 = 20;
const REPLY_TEXT: u64 = 1;
const REPLY_TOOL_CALLS: u64 = 7;

/// What a finished model step answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Reply {
    /// It asked for tools: the turn goes on with their results.
    pub(super) calls_tools: bool,
    /// Its text is only whitespace. A step that wrote no text at all is not
    /// blank: agy asks the model again for those itself.
    pub(super) blank: bool,
}

/// A model step's reply; `None` when the payload does not read as one.
pub(super) fn reply(payload: &[u8]) -> Option<Reply> {
    let step = fields(payload)?;
    let (_, reply) = step.iter().find(|(field, _)| *field == STEP_REPLY)?;
    let parts = fields(reply)?;
    Some(Reply {
        calls_tools: parts.iter().any(|(field, _)| *field == REPLY_TOOL_CALLS),
        blank: parts
            .iter()
            .find(|(field, _)| *field == REPLY_TEXT)
            .is_some_and(|(_, text)| text.iter().all(|b| matches!(b, b' ' | 0x09..=0x0d))),
    })
}

/// The values `text` gives `key`, as a Go map (`key:value`) or as JSON
/// (`"key": "value"`), up to the next delimiter.
pub(super) fn details<'a>(text: &'a str, key: &'a str) -> impl Iterator<Item = &'a str> {
    text.match_indices(key).filter_map(move |(at, _)| {
        let rest = &text[at + key.len()..];
        let rest = rest.strip_prefix('"').unwrap_or(rest).trim_start();
        let rest = rest.strip_prefix(':')?.trim_start();
        let rest = rest.strip_prefix('"').unwrap_or(rest);
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ']' | ',' | '"' | '}'))
            .unwrap_or(rest.len());
        rest.get(..end)
    })
}

/// The account's quota is used up, whichever way the details are written.
pub(super) fn quota_exhausted(text: &str) -> bool {
    details(text, "reason").any(|reason| reason == "QUOTA_EXHAUSTED")
}

/// The saved conversation holds more inline media than one request may
/// carry: agy refuses it before any model call, on every later prompt too.
pub(super) fn media_budget_exceeded(text: &str) -> bool {
    text.contains("mediaresolve: request inline media budget exceeded")
}

/// The model rejected a media item saved in the conversation (a 400
/// `INVALID_ARGUMENT` with `message`), as it will on every later prompt. An
/// error that only quotes the reason is not one.
pub(super) fn invalid_media(text: &str, message: &str) -> bool {
    const REJECTED: &str =
        "Unable to process input: the file or media data is empty, corrupted, or malformed.";
    const GO_DETAILS: &str = "Status: INVALID_ARGUMENT, Details: [map[";
    message.starts_with(REJECTED)
        || text.split_once(GO_DETAILS).is_some_and(|(_, rest)| {
            let line = rest.lines().next().unwrap_or_default();
            details(line, "reason").any(|reason| reason == "INVALID_MEDIA")
        })
        || error_bodies(text).any(|error| {
            error["code"] == 400
                && error["details"].as_array().is_some_and(|all| {
                    all.iter().any(|d| {
                        d["@type"]
                            .as_str()
                            .is_some_and(|t| t.ends_with(".rpc.ErrorInfo"))
                            && d["reason"] == "INVALID_MEDIA"
                    })
                })
        })
}

/// Every `{"error": {...}}` HTTP body in `text`, its `error` object.
fn error_bodies(text: &str) -> impl Iterator<Item = Value> {
    text.match_indices("\"error\"").filter_map(|(at, _)| {
        let start = text.get(..at)?.trim_end().strip_suffix('{')?.len();
        let mut body = serde_json::Deserializer::from_str(text.get(start..)?).into_iter::<Value>();
        // silent-ok: text that is no JSON body is not one of these errors.
        let error = body.next()?.ok()?["error"].take();
        error.is_object().then_some(error)
    })
}

/// What a lost connection to the model says to the person, for the
/// transport drops agy logs without any HTTP status.
pub(super) fn dropped_connection(text: &str) -> Option<&'static str> {
    const CAUSES: [&str; 10] = [
        " EOF",
        "connection reset by peer",
        "broken pipe",
        "network is unreachable",
        "no such host",
        "TLS handshake timeout",
        "i/o timeout",
        "context deadline exceeded",
        "connection refused",
        "use of closed network connection",
    ];
    if text.contains("request failed: stream idle timeout") {
        return Some("the model stopped answering");
    }
    let transport = [
        "stream reading error: ",
        "request failed: Post \"http",
        "request failed: Get \"http",
    ]
    .iter()
    .flat_map(|marker| text.match_indices(marker))
    .any(|(at, _)| {
        let line = text[at..].lines().next().unwrap_or_default();
        CAUSES.iter().any(|cause| line.contains(cause))
    });
    (transport || text.contains("There was a network issue connecting to the server"))
        .then_some("the connection to the model was lost")
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A length-delimited protobuf field.
    pub(in crate::antigravity) fn field(number: u8, body: &[u8]) -> Vec<u8> {
        let key = u32::from(number) << 3 | 2;
        let mut out = Vec::new();
        for mut v in [key, u32::try_from(body.len()).unwrap()] {
            while v >= 0x80 {
                out.push((v & 0x7f) as u8 | 0x80);
                v >>= 7;
            }
            out.push(v as u8);
        }
        out.extend_from_slice(body);
        out
    }

    /// t3code 127925c624 / a578058a97: a step that calls tools is not the
    /// answer; only whitespace in the text field is a blank one.
    #[test]
    fn a_model_step_says_whether_it_answered() {
        let step = |parts: &[Vec<u8>]| reply(&field(20, &parts.concat()));
        let call = field(7, &field(1, b"call_1"));
        let read = |calls_tools, blank| Some(Reply { calls_tools, blank });
        assert_eq!(step(&[field(1, b"All done.")]), read(false, false));
        assert_eq!(
            step(&[field(1, b"Running."), call.clone()]),
            read(true, false)
        );
        assert_eq!(
            step(&[field(1, b" \n"), field(3, b"hm")]),
            read(false, true)
        );
        assert_eq!(step(&[field(1, b"\n"), call]), read(true, true));
        // Thoughts without a text field: agy retries those itself.
        assert_eq!(step(&[field(3, b"hm")]), read(false, false));
        assert_eq!(reply(b"All done"), None);
    }

    /// t3code 9b4f3fb3c6: the shapes agy 1.5.27 logs when a connection
    /// drops; a protobuf tag can follow the words directly.
    #[test]
    fn dropped_connections_are_told_from_other_errors() {
        let post = "request failed: Post \"https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse\": ";
        for text in [
            format!(
                "There was a network issue connecting to the server, please try again.\u{12}agent executor error: {post}EOF"
            ),
            format!("API error (attempt 1): {post}EOF2&419c72e6-5854"),
            "API error (attempt 1): stream reading error: unexpected EOF2'778b0295".into(),
            format!("{post}dial tcp: lookup x: no such host"),
        ] {
            assert_eq!(
                dropped_connection(&text),
                Some("the connection to the model was lost"),
                "{text}"
            );
        }
        assert_eq!(
            dropped_connection(
                "request failed: stream idle timeout (5m0s): context deadline exceeded2(5a73"
            ),
            Some("the model stopped answering")
        );
        assert_eq!(dropped_connection("tool failed: unexpected EOF"), None);
    }
}
