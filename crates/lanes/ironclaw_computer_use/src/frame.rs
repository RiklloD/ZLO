//! The latest screenshot per session. Frames come from the server's own
//! action results (the agent's view of the window it drives); nothing here
//! captures the screen on its own.

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Frame {
    /// Increases by one per frame within a session.
    pub seq: u64,
    pub captured_at_ms: i64,
    pub mime_type: String,
    /// Base64 image bytes as the server sent them.
    pub data: String,
    /// The tool call that produced it.
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

/// Text parts joined, plus the first image part (`(mime, base64)`). A reply
/// whose text is only an acknowledgement answers with its structured result
/// ([`structured_answer`]).
pub(crate) fn split_content(result: &Value) -> (String, Option<(String, String)>) {
    let mut texts = Vec::new();
    let mut image = None;
    for item in result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match item.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = item.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    texts.push(text);
                }
            }
            Some("image") if image.is_none() => {
                if let Some(data) = item.get("data").and_then(Value::as_str)
                    && !data.is_empty()
                {
                    let mime = item
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("image/png");
                    image = Some((mime.to_string(), data.to_string()));
                }
            }
            _ => {}
        }
    }
    let text = texts.join("\n");
    match structured_answer(result, &text) {
        Some((answer, picture)) => (answer, image.or(picture)),
        None => (text, image),
    }
}

/// The answer of a tool that puts it only in `structuredContent.result` and
/// writes a bare `ok` as text (Cua Driver's `browser_cdp`): the structured
/// content as compact JSON. A PNG or JPEG in `result.data` (a page
/// screenshot) becomes the image part; its base64 never goes into the text.
fn structured_answer(result: &Value, text: &str) -> Option<(String, Option<(String, String)>)> {
    if !text.is_empty() && !text.eq_ignore_ascii_case("ok") {
        return None;
    }
    let mut structured = result.get("structuredContent")?.clone();
    let answer = structured.get_mut("result")?.as_object_mut()?;
    let mime = match answer.get("data").and_then(Value::as_str) {
        Some(data) if data.starts_with("iVBORw0KGgo") => Some("image/png"),
        Some(data) if data.starts_with("/9j/") => Some("image/jpeg"),
        _ => None,
    };
    let picture = mime.and_then(|mime| match answer.remove("data") {
        Some(Value::String(data)) => Some((mime.to_string(), data)),
        _ => None,
    });
    Some((structured.to_string(), picture))
}
