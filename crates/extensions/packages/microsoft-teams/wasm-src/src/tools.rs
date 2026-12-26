//! What each Teams tool asks of Graph and what it makes of the answer.

use serde_json::{json, Value};

use crate::exports::near::agent::tool::{ErrorKind, GuestFailure};
use crate::graph::{self, compact, input_failure, page_of, Args, Call};

pub(crate) fn run(tool: &str, args: &Args) -> Result<Value, GuestFailure> {
    match tool {
        "list_chats" => {
            let answer = graph::send(&list_chats(args)?)?;
            Ok(page_of("chats", &answer, chat))
        }
        "list_chat_messages" => {
            let answer = graph::send(&list_chat_messages(args)?)?;
            Ok(page_of("messages", &answer, message))
        }
        "send_chat_message" => sent(&graph::send(&send_chat_message(args)?)?),
        "list_teams" => {
            let answer = graph::send(&Call::get(
                "/me/joinedTeams?$select=id,displayName,description",
            ))?;
            Ok(page_of("teams", &answer, |team| {
                compact(
                    json!({ "team_id": team["id"], "name": team["displayName"], "description": team["description"] }),
                )
            }))
        }
        "list_channels" => {
            let team_id = args.segment("team_id")?;
            let answer = graph::send(&Call::get(&format!(
                "/teams/{team_id}/channels?$select=id,displayName,description,membershipType"
            )))?;
            Ok(page_of("channels", &answer, |channel| {
                compact(
                    json!({ "channel_id": channel["id"], "name": channel["displayName"], "description": channel["description"], "kind": channel["membershipType"] }),
                )
            }))
        }
        "send_channel_message" => sent(&graph::send(&send_channel_message(args)?)?),
        _ => Err(input_failure("unsupported_capability", "not a Teams tool")),
    }
}

/// Teams answers a post with the message it stored: its id is the evidence.
fn sent(answer: &Value) -> Result<Value, GuestFailure> {
    match answer["id"].as_str().filter(|id| !id.is_empty()) {
        Some(id) => Ok(compact(json!({
            "message_id": id, "sent": answer["createdDateTime"], "web_link": answer["webUrl"]
        }))),
        None => Err(GuestFailure {
            kind: ErrorKind::Executor,
            code: Some("missing_provider_id".to_string()),
            message: Some("Teams answered without the message's id".to_string()),
        }),
    }
}

fn paged(
    args: &Args,
    path: impl FnOnce() -> Result<String, GuestFailure>,
) -> Result<Call, GuestFailure> {
    if let Some(url) = args.page()? {
        let mut call = Call::get("");
        call.url = url.to_string();
        return Ok(call);
    }
    path().map(|path| Call::get(&path))
}

fn list_chats(args: &Args) -> Result<Call, GuestFailure> {
    paged(args, || {
        Ok(format!(
            "/me/chats?$expand=members,lastMessagePreview&$orderby=lastMessagePreview/createdDateTime%20desc&$top={}",
            args.count("max_results", 20, 50)
        ))
    })
}

fn list_chat_messages(args: &Args) -> Result<Call, GuestFailure> {
    paged(args, || {
        Ok(format!(
            "/me/chats/{}/messages?$top={}",
            args.segment("chat_id")?,
            args.count("max_results", 20, 50)
        ))
    })
}

fn text_body(args: &Args) -> Result<Value, GuestFailure> {
    Ok(json!({ "body": { "contentType": "text", "content": args.need("text")? } }))
}

fn send_chat_message(args: &Args) -> Result<Call, GuestFailure> {
    let chat_id = args.segment("chat_id")?;
    Ok(Call::post(
        &format!("/chats/{chat_id}/messages"),
        &text_body(args)?,
    ))
}

fn send_channel_message(args: &Args) -> Result<Call, GuestFailure> {
    let mut path = format!(
        "/teams/{}/channels/{}/messages",
        args.segment("team_id")?,
        args.segment("channel_id")?
    );
    if args.text("reply_to").is_some() {
        path.push_str(&format!("/{}/replies", args.segment("reply_to")?));
    }
    Ok(Call::post(&path, &text_body(args)?))
}

fn chat(value: &Value) -> Value {
    let members: Vec<&str> = value["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|member| member["displayName"].as_str())
        .collect();
    let last = &value["lastMessagePreview"];
    compact(json!({
        "chat_id": value["id"],
        "topic": value["topic"],
        "kind": value["chatType"],
        "members": members,
        "last_message": last["body"]["content"].as_str().map(plain),
        "last_message_at": last["createdDateTime"],
        "web_link": value["webUrl"],
    }))
}

fn message(value: &Value) -> Value {
    let from = &value["from"];
    let files: Vec<&str> = value["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["name"].as_str())
        .collect();
    compact(json!({
        "message_id": value["id"],
        "from": from["user"]["displayName"].as_str().or_else(|| from["application"]["displayName"].as_str()),
        "sent": value["createdDateTime"],
        "text": value["body"]["content"].as_str().map(plain),
        "deleted": value.get("deletedDateTime").filter(|at| !at.is_null()).map(|_| true),
        "files": if files.is_empty() { Value::Null } else { json!(files) },
    }))
}

/// Teams keeps messages as HTML. The words of it: tags away, a break where a
/// block ends, and the entities Teams writes read back.
fn plain(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('>') else {
            // Not a tag after all.
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let tag = rest[open + 1..open + close]
            .trim_start()
            .to_ascii_lowercase();
        if ["br", "/p", "/div", "/li"]
            .iter()
            .any(|end| tag.starts_with(end))
        {
            out.push('\n');
        }
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    // `&amp;` last, or `&amp;lt;` would turn into a bracket nobody wrote.
    let read = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    read.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Args {
        Args(value)
    }

    #[test]
    fn a_reply_goes_into_its_thread() {
        let place = json!({ "team_id": "t", "channel_id": "19:c@thread.tacv2", "text": "hi" });
        let call = send_channel_message(&args(place.clone())).unwrap();
        assert!(call
            .url
            .ends_with("/teams/t/channels/19%3Ac%40thread.tacv2/messages"));
        let mut reply = place;
        reply["reply_to"] = "17".into();
        let call = send_channel_message(&args(reply)).unwrap();
        assert!(call.url.ends_with("/messages/17/replies"));
        let sent: Value = serde_json::from_slice(&call.body.unwrap()).unwrap();
        assert_eq!(
            sent,
            json!({ "body": { "contentType": "text", "content": "hi" } })
        );
    }

    #[test]
    fn a_post_without_an_id_is_not_reported_as_sent() {
        assert!(sent(&Value::Null).is_err());
        assert_eq!(
            sent(&json!({ "id": "1" })).unwrap(),
            json!({ "message_id": "1" })
        );
        assert!(send_chat_message(&args(json!({ "chat_id": "c" }))).is_err());
    }

    #[test]
    fn messages_read_as_words() {
        assert_eq!(
            plain("<p>Hi <b>Ana</b>,</p><p>1 &lt; 2 &amp;amp; ü</p>"),
            "Hi Ana,\n1 < 2 &amp; ü"
        );
        assert_eq!(plain("a <3 b"), "a <3 b");
        let shown = message(
            &json!({ "id": "1", "from": null, "body": { "content": "<div>x</div>" }, "deletedDateTime": null }),
        );
        assert_eq!(shown, json!({ "message_id": "1", "text": "x" }));
    }
}
