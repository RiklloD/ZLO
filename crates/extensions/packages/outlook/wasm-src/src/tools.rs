//! What each Outlook tool asks of Graph and what it makes of the answer.

use serde_json::{json, Value};

use crate::exports::near::agent::tool::GuestFailure;
use crate::graph::{self, compact, encode, input_failure, page_of, Args, Call};

const MESSAGE_FIELDS: &str = "id,conversationId,subject,from,toRecipients,ccRecipients,receivedDateTime,isRead,isDraft,hasAttachments,bodyPreview,webLink";
const EVENT_FIELDS: &str = "id,subject,start,end,isAllDay,location,organizer,attendees,bodyPreview,isCancelled,onlineMeeting,webLink,showAs";
/// Ids that survive a move between folders, so a sent draft keeps its own.
const STABLE_IDS: &str = "IdType=\"ImmutableId\"";
const TEXT_BODY: &str = "outlook.body-content-type=\"text\"";

pub(crate) fn run(tool: &str, args: &Args) -> Result<Value, GuestFailure> {
    match tool {
        "list_messages" => {
            let answer = graph::send(&list_messages(args)?)?;
            Ok(page_of("messages", &answer, message))
        }
        "get_message" => {
            let answer = graph::send(&get_message(args)?)?;
            let attachments = match answer.get("hasAttachments").and_then(Value::as_bool) {
                Some(true) => graph::send(&list_attachments(args)?)?,
                _ => Value::Null,
            };
            Ok(full_message(&answer, &attachments))
        }
        "create_draft" => {
            let draft = graph::send(&create_draft(args)?)?;
            Ok(
                json!({ "message_id": id(&draft)?, "status": "draft", "web_link": draft["webLink"] }),
            )
        }
        "send_message" => {
            if recipients(args, "to").is_empty() {
                return Err(input_failure("missing_parameter", "to needs an address"));
            }
            deliver(&graph::send(&create_draft(args)?)?)
        }
        "reply_to_message" => deliver(&graph::send(&create_reply(args)?)?),
        "trash_message" => {
            let moved = graph::send(&trash_message(args)?)?;
            Ok(json!({ "message_id": id(&moved)?, "status": "in Deleted Items" }))
        }
        "list_events" => {
            let answer = graph::send(&list_events(args)?)?;
            Ok(page_of("events", &answer, event))
        }
        "create_event" => {
            for name in ["subject", "start", "end"] {
                args.need(name)?;
            }
            let call = Call::post("/me/events", &event_body(args)?);
            Ok(event(&graph::send(&call)?))
        }
        "update_event" => Ok(event(&graph::send(&update_event(args)?)?)),
        "delete_event" => {
            let event_id = args.segment("event_id")?;
            graph::send(&Call::new("DELETE", &format!("/me/events/{event_id}")))?;
            Ok(json!({ "event_id": args.need("event_id")?, "deleted": true }))
        }
        "search_people" => {
            let answer = graph::send(&search_people(args)?)?;
            Ok(page_of("people", &answer, person))
        }
        _ => Err(input_failure(
            "unsupported_capability",
            "not an Outlook tool",
        )),
    }
}

/// Sends a draft. The draft's own id is the evidence: Graph answers the send
/// itself with nothing, so what is reported is that it was accepted.
fn deliver(draft: &Value) -> Result<Value, GuestFailure> {
    let message_id = id(draft)?;
    let call = Call::new("POST", &format!("/me/messages/{}/send", encode(message_id)));
    graph::send(&call).map_err(|mut failure| {
        let why = failure.message.take().unwrap_or_default();
        failure.message = Some(graph::bounded(&format!(
            "It was not sent; it waits as a draft (message_id {message_id}). {why}"
        )));
        failure
    })?;
    Ok(json!({ "message_id": message_id, "status": "accepted" }))
}

fn id(answer: &Value) -> Result<&str, GuestFailure> {
    answer
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| GuestFailure {
            kind: crate::exports::near::agent::tool::ErrorKind::Executor,
            code: Some("missing_provider_id".to_string()),
            message: Some("Microsoft Graph answered without an id".to_string()),
        })
}

fn list_messages(args: &Args) -> Result<Call, GuestFailure> {
    if let Some(url) = args.page()? {
        let mut call = Call::get("").prefer(STABLE_IDS);
        call.url = url.to_string();
        return Ok(call);
    }
    let within = match args.text("folder") {
        Some(folder) => format!("/me/mailFolders/{}/messages", encode(folder)),
        None => "/me/messages".to_string(),
    };
    let count = args.count("max_results", 20, 100);
    let mut path = format!("{within}?$top={count}&$select={MESSAGE_FIELDS}");
    match (args.text("query"), args.flag("unread_only")) {
        (Some(_), true) => {
            return Err(input_failure(
                "invalid_parameters",
                "unread_only cannot be combined with query",
            ))
        }
        // A search is ranked by Graph itself, newest first; it takes no order.
        (Some(query), false) => {
            let quoted = format!("\"{}\"", query.replace('\\', "\\\\").replace('"', "\\\""));
            path.push_str(&format!("&$search={}", encode(&quoted)));
        }
        (None, true) => path.push_str(
            "&$filter=receivedDateTime%20ge%201900-01-01T00%3A00%3A00Z%20and%20isRead%20eq%20false&$orderby=receivedDateTime%20desc",
        ),
        (None, false) => path.push_str("&$orderby=receivedDateTime%20desc"),
    }
    Ok(Call::get(&path).prefer(STABLE_IDS))
}

fn get_message(args: &Args) -> Result<Call, GuestFailure> {
    let message_id = args.segment("message_id")?;
    Ok(Call::get(&format!(
        "/me/messages/{message_id}?$select={MESSAGE_FIELDS},body,replyTo"
    ))
    .prefer(STABLE_IDS)
    .prefer(TEXT_BODY))
}

fn list_attachments(args: &Args) -> Result<Call, GuestFailure> {
    let message_id = args.segment("message_id")?;
    Ok(Call::get(&format!(
        "/me/messages/{message_id}/attachments?$select=id,name,contentType,size"
    ))
    .prefer(STABLE_IDS))
}

fn recipients(args: &Args, name: &str) -> Vec<Value> {
    args.0
        .get(name)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|address| !address.is_empty())
        .map(|address| json!({ "emailAddress": { "address": address } }))
        .collect()
}

fn create_draft(args: &Args) -> Result<Call, GuestFailure> {
    let body = json!({
        "subject": args.0.get("subject").and_then(Value::as_str).unwrap_or_default(),
        "body": {
            "contentType": if args.flag("html") { "HTML" } else { "Text" },
            "content": args.need("body")?,
        },
        "toRecipients": recipients(args, "to"),
        "ccRecipients": recipients(args, "cc"),
        "bccRecipients": recipients(args, "bcc"),
    });
    Ok(Call::post("/me/messages", &body).prefer(STABLE_IDS))
}

fn create_reply(args: &Args) -> Result<Call, GuestFailure> {
    let message_id = args.segment("message_id")?;
    let action = if args.flag("reply_all") {
        "createReplyAll"
    } else {
        "createReply"
    };
    let body = json!({ "comment": args.need("body")? });
    Ok(Call::post(&format!("/me/messages/{message_id}/{action}"), &body).prefer(STABLE_IDS))
}

fn trash_message(args: &Args) -> Result<Call, GuestFailure> {
    let message_id = args.segment("message_id")?;
    Ok(Call::post(
        &format!("/me/messages/{message_id}/move"),
        &json!({ "destinationId": "deleteditems" }),
    )
    .prefer(STABLE_IDS))
}

/// A zone's name inside a quoted header value.
fn zone(args: &Args) -> Result<&str, GuestFailure> {
    let zone = args.text("time_zone").unwrap_or("UTC");
    let plain = |c: char| c.is_ascii_alphanumeric() || " /_+-.():".contains(c);
    if zone.chars().all(plain) {
        Ok(zone)
    } else {
        Err(input_failure(
            "invalid_time_zone",
            "time_zone is not a zone's name",
        ))
    }
}

fn list_events(args: &Args) -> Result<Call, GuestFailure> {
    let preference = format!("outlook.timezone=\"{}\"", zone(args)?);
    if let Some(url) = args.page()? {
        let mut call = Call::get("").prefer(preference);
        call.url = url.to_string();
        return Ok(call);
    }
    Ok(Call::get(&format!(
        "/me/calendarView?startDateTime={}&endDateTime={}&$top={}&$orderby=start/dateTime&$select={EVENT_FIELDS}",
        args.segment("start")?,
        args.segment("end")?,
        args.count("max_results", 50, 200),
    ))
    .prefer(preference))
}

fn event_body(args: &Args) -> Result<Value, GuestFailure> {
    let zone = zone(args)?;
    let mut body = serde_json::Map::new();
    if let Some(subject) = args.text("subject") {
        body.insert("subject".into(), subject.into());
    }
    for name in ["start", "end"] {
        if let Some(at) = args.text(name) {
            if at.ends_with('Z') || at.get(10..).is_some_and(|time| time.contains(['+', '-'])) {
                return Err(input_failure(
                    "invalid_parameters",
                    format!("{name} is a local time in time_zone, without Z or an offset"),
                ));
            }
            body.insert(name.into(), json!({ "dateTime": at, "timeZone": zone }));
        }
    }
    if let Some(notes) = args.text("body") {
        body.insert(
            "body".into(),
            json!({ "contentType": "Text", "content": notes }),
        );
    }
    if let Some(place) = args.text("location") {
        body.insert("location".into(), json!({ "displayName": place }));
    }
    if args.0.get("attendees").is_some() {
        let invited: Vec<Value> = recipients(args, "attendees")
            .into_iter()
            .map(|mut person| {
                person["type"] = "required".into();
                person
            })
            .collect();
        body.insert("attendees".into(), Value::Array(invited));
    }
    if let Some(all_day) = args.0.get("all_day").and_then(Value::as_bool) {
        body.insert("isAllDay".into(), all_day.into());
    }
    if let Some(online) = args.0.get("online_meeting").and_then(Value::as_bool) {
        body.insert("isOnlineMeeting".into(), online.into());
    }
    Ok(Value::Object(body))
}

fn update_event(args: &Args) -> Result<Call, GuestFailure> {
    let event_id = args.segment("event_id")?;
    let body = event_body(args)?;
    if body.as_object().is_none_or(|fields| fields.is_empty()) {
        return Err(input_failure(
            "missing_parameter",
            "nothing to change was given",
        ));
    }
    Ok(Call::new("PATCH", &format!("/me/events/{event_id}")).json(&body))
}

fn search_people(args: &Args) -> Result<Call, GuestFailure> {
    let quoted = format!("\"{}\"", args.need("query")?.replace('"', " "));
    Ok(Call::get(&format!(
        "/me/people?$search={}&$top={}&$select=displayName,scoredEmailAddresses,jobTitle,companyName",
        encode(&quoted),
        args.count("max_results", 10, 50),
    )))
}

fn address(value: &Value) -> Value {
    let mail = &value["emailAddress"];
    match (mail["name"].as_str(), mail["address"].as_str()) {
        (Some(name), Some(at)) if !name.is_empty() && name != at => format!("{name} <{at}>").into(),
        (_, Some(at)) => at.into(),
        (Some(name), None) => name.into(),
        (None, None) => Value::Null,
    }
}

fn addresses(value: &Value) -> Value {
    let all: Vec<Value> = value
        .as_array()
        .into_iter()
        .flatten()
        .map(address)
        .collect();
    if all.is_empty() {
        Value::Null
    } else {
        Value::Array(all)
    }
}

fn message(value: &Value) -> Value {
    compact(json!({
        "message_id": value["id"],
        "conversation_id": value["conversationId"],
        "subject": value["subject"],
        "from": address(&value["from"]),
        "to": addresses(&value["toRecipients"]),
        "cc": addresses(&value["ccRecipients"]),
        "received": value["receivedDateTime"],
        "is_read": value["isRead"],
        "is_draft": value["isDraft"],
        "has_attachments": value["hasAttachments"],
        "preview": value["bodyPreview"],
        "web_link": value["webLink"],
    }))
}

fn full_message(value: &Value, attachments: &Value) -> Value {
    let mut out = message(value);
    if let Some(fields) = out.as_object_mut() {
        fields.remove("preview");
        fields.insert("body".into(), value["body"]["content"].clone());
        let files: Vec<Value> = graph::list(attachments)
            .iter()
            .map(|file| {
                json!({ "name": file["name"], "content_type": file["contentType"], "size": file["size"] })
            })
            .collect();
        if !files.is_empty() {
            fields.insert("attachments".into(), Value::Array(files));
        }
    }
    out
}

fn event(value: &Value) -> Value {
    let when = |side: &str| match (
        value[side]["dateTime"].as_str(),
        value[side]["timeZone"].as_str(),
    ) {
        (Some(at), zone) => {
            // Graph writes seven zeros after the seconds.
            let at = at.trim_end_matches('0').trim_end_matches('.');
            let at = if at.len() < 19 {
                value[side]["dateTime"]
                    .as_str()
                    .unwrap_or(at)
                    .get(..19)
                    .unwrap_or(at)
            } else {
                at
            };
            json!({ "at": at, "time_zone": zone })
        }
        _ => Value::Null,
    };
    let invited: Vec<Value> = value["attendees"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|person| json!({ "who": address(person), "answer": person["status"]["response"] }))
        .collect();
    compact(json!({
        "event_id": value["id"],
        "subject": value["subject"],
        "start": when("start"),
        "end": when("end"),
        "all_day": value["isAllDay"],
        "location": value["location"]["displayName"].as_str().filter(|place| !place.is_empty()),
        "organizer": address(&value["organizer"]),
        "attendees": if invited.is_empty() { Value::Null } else { Value::Array(invited) },
        "notes": value["bodyPreview"].as_str().filter(|notes| !notes.is_empty()),
        "cancelled": value["isCancelled"].as_bool().filter(|cancelled| *cancelled),
        "meeting_link": value["onlineMeeting"]["joinUrl"],
        "shows_as": value["showAs"],
        "web_link": value["webLink"],
    }))
}

fn person(value: &Value) -> Value {
    let mails: Vec<&Value> = value["scoredEmailAddresses"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|mail| &mail["address"])
        .collect();
    compact(json!({
        "name": value["displayName"],
        "addresses": mails,
        "job_title": value["jobTitle"],
        "company": value["companyName"],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Args {
        Args(value)
    }

    fn body(call: &Call) -> Value {
        serde_json::from_slice(call.body.as_deref().unwrap()).unwrap()
    }

    #[test]
    fn a_search_is_quoted_and_takes_no_order() {
        let call = list_messages(&args(
            json!({ "query": "say \"hi\" & more", "folder": "inbox" }),
        ))
        .unwrap();
        assert!(call.url.starts_with(
            "https://graph.microsoft.com/v1.0/me/mailFolders/inbox/messages?$top=20&"
        ));
        assert!(call
            .url
            .ends_with("&$search=%22say%20%5C%22hi%5C%22%20%26%20more%22"));
        assert!(!call.url.contains("orderby"));
        assert!(list_messages(&args(json!({ "query": "x", "unread_only": true }))).is_err());
    }

    #[test]
    fn only_graphs_own_pages_are_followed() {
        let next = "https://graph.microsoft.com/v1.0/me/messages?$skip=20";
        let call = list_messages(&args(json!({ "page_token": next }))).unwrap();
        assert_eq!(call.url, next);
        for bad in [
            "https://evil.example/v1.0/",
            "https://graph.microsoft.com.evil.example/v1.0/",
        ] {
            assert!(list_messages(&args(json!({ "page_token": bad }))).is_err());
        }
    }

    #[test]
    fn ids_cannot_leave_their_place_in_the_path() {
        let call = get_message(&args(json!({ "message_id": "../../users?x=1" }))).unwrap();
        assert!(call
            .url
            .contains("/me/messages/..%2F..%2Fusers%3Fx%3D1?$select="));
        assert_eq!(encode(".."), "%2E%2E");
    }

    #[test]
    fn a_draft_names_everyone_once() {
        let call = create_draft(&args(json!({
            "to": ["a@x.test", " "], "cc": ["b@x.test"], "subject": "S", "body": "B"
        })))
        .unwrap();
        let body = body(&call);
        assert_eq!(
            body["toRecipients"],
            json!([{ "emailAddress": { "address": "a@x.test" } }])
        );
        assert_eq!(
            body["ccRecipients"][0]["emailAddress"]["address"],
            "b@x.test"
        );
        assert_eq!(
            body["body"],
            json!({ "contentType": "Text", "content": "B" })
        );
        assert_eq!(call.prefer, [STABLE_IDS]);
    }

    #[test]
    fn times_are_local_to_their_zone() {
        let made = event_body(&args(json!({
            "subject": "S", "start": "2026-01-31T09:00:00", "end": "2026-01-31T10:00:00",
            "time_zone": "Europe/Zurich", "attendees": ["a@x.test"]
        })))
        .unwrap();
        assert_eq!(
            made["start"],
            json!({ "dateTime": "2026-01-31T09:00:00", "timeZone": "Europe/Zurich" })
        );
        assert_eq!(made["attendees"][0]["type"], "required");
        for at in ["2026-01-31T09:00:00Z", "2026-01-31T09:00:00+01:00"] {
            assert!(event_body(&args(json!({ "start": at }))).is_err());
        }
        assert!(zone(&args(json!({ "time_zone": "UTC\", evil=\"1" }))).is_err());
        assert!(update_event(&args(json!({ "event_id": "e" }))).is_err());
    }

    #[test]
    fn an_event_reads_plainly() {
        let shown = event(&json!({
            "id": "e1", "subject": "Standup",
            "start": { "dateTime": "2026-01-31T09:00:00.0000000", "timeZone": "UTC" },
            "end": { "dateTime": "2026-01-31T09:15:30.0000000", "timeZone": "UTC" },
            "isCancelled": false, "location": { "displayName": "" },
            "attendees": [{ "emailAddress": { "name": "Ana", "address": "a@x.test" }, "status": { "response": "accepted" } }]
        }));
        assert_eq!(
            shown,
            json!({
                "event_id": "e1", "subject": "Standup",
                "start": { "at": "2026-01-31T09:00:00", "time_zone": "UTC" },
                "end": { "at": "2026-01-31T09:15:30", "time_zone": "UTC" },
                "attendees": [{ "who": "Ana <a@x.test>", "answer": "accepted" }]
            })
        );
    }

    #[test]
    fn a_read_message_names_its_files() {
        let shown = full_message(
            &json!({ "id": "m1", "bodyPreview": "p", "body": { "content": "text" }, "from": { "emailAddress": { "address": "a@x.test" } } }),
            &json!({ "value": [{ "name": "a.pdf", "contentType": "application/pdf", "size": 3 }] }),
        );
        assert_eq!(shown["body"], "text");
        assert_eq!(shown["from"], "a@x.test");
        assert_eq!(shown["attachments"][0]["name"], "a.pdf");
        assert!(shown.get("preview").is_none());
        assert!(id(&json!({})).is_err());
    }
}
