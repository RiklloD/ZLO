//! What each OneDrive tool asks of Graph and what it makes of the answer.

use base64::Engine as _;
use serde_json::{json, Value};

use crate::exports::near::agent::tool::GuestFailure;
use crate::graph::{self, compact, encode, input_failure, page_of, Args, Call};

const FIELDS: &str = "id,name,size,file,folder,createdDateTime,lastModifiedDateTime,webUrl,parentReference,lastModifiedBy,shared";
const MAX_DOWNLOAD_BYTES: u64 = 1_000_000;

pub(crate) fn run(tool: &str, args: &Args) -> Result<Value, GuestFailure> {
    match tool {
        "search_files" => {
            let answer = graph::send(&search_files(args)?)?;
            Ok(page_of("files", &answer, item))
        }
        "list_folder" => {
            let answer = graph::send(&list_folder(args)?)?;
            Ok(page_of("files", &answer, item))
        }
        "get_file" => Ok(item(&graph::send(&get_file(args)?)?)),
        "download_file" => download(args),
        "upload_file" => Ok(item(&graph::send(&upload_file(args)?)?)),
        "create_folder" => Ok(item(&graph::send(&create_folder(args)?)?)),
        "update_file" => Ok(item(&graph::send(&update_file(args)?)?)),
        "share_file" => {
            let answer = graph::send(&share_file(args)?)?;
            let link = &answer["link"];
            if link["webUrl"].as_str().is_none_or(str::is_empty) {
                return Err(input_failure("no_link", "OneDrive made no link"));
            }
            Ok(
                json!({ "url": link["webUrl"], "can": link["type"], "who": link["scope"], "permission_id": answer["id"] }),
            )
        }
        "delete_file" => {
            let file_id = args.segment("file_id")?;
            graph::send(&Call::new("DELETE", &format!("/me/drive/items/{file_id}")))?;
            Ok(json!({ "file_id": args.need("file_id")?, "status": "in the recycle bin" }))
        }
        _ => Err(input_failure(
            "unsupported_capability",
            "not a OneDrive tool",
        )),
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

/// A folder as Graph addresses it; the top one has a name instead of an id.
fn folder(args: &Args, name: &str) -> String {
    match args.text(name) {
        Some(id) => format!("/me/drive/items/{}", encode(id)),
        None => "/me/drive/root".to_string(),
    }
}

fn search_files(args: &Args) -> Result<Call, GuestFailure> {
    paged(args, || {
        // Inside the quotes of an OData string a quote is written twice.
        let query = encode(&args.need("query")?.replace('\'', "''"));
        let count = args.count("max_results", 25, 200);
        Ok(format!(
            "/me/drive/root/search(q='{query}')?$top={count}&$select={FIELDS}"
        ))
    })
}

fn list_folder(args: &Args) -> Result<Call, GuestFailure> {
    paged(args, || {
        let count = args.count("max_results", 50, 200);
        Ok(format!(
            "{}/children?$top={count}&$select={FIELDS}",
            folder(args, "folder_id")
        ))
    })
}

fn get_file(args: &Args) -> Result<Call, GuestFailure> {
    let file_id = args.segment("file_id")?;
    Ok(Call::get(&format!(
        "/me/drive/items/{file_id}?$select={FIELDS}"
    )))
}

fn download(args: &Args) -> Result<Value, GuestFailure> {
    let about = graph::send(&get_file(args)?)?;
    if about.get("folder").is_some_and(|folder| !folder.is_null()) {
        return Err(input_failure(
            "is_a_folder",
            "this is a folder; list it instead",
        ));
    }
    if let Some(answer) = too_large(&about, about["size"].as_u64().unwrap_or(0)) {
        return Ok(answer);
    }
    let file_id = args.segment("file_id")?;
    let bytes = graph::send_bytes(&Call::get(&format!("/me/drive/items/{file_id}/content")))?;
    if let Some(answer) = too_large(&about, bytes.len() as u64) {
        return Ok(answer);
    }
    Ok(content(&about, bytes))
}

fn described(about: &Value) -> Value {
    json!({ "file_id": about["id"], "name": about["name"], "mime_type": about["file"]["mimeType"].as_str().unwrap_or("application/octet-stream") })
}

/// An honest answer in place of the content of a file that is too large.
fn too_large(about: &Value, size: u64) -> Option<Value> {
    if size <= MAX_DOWNLOAD_BYTES {
        return None;
    }
    let mut out = described(about);
    out["content"] = format!(
        "[Not read: the file has {size} bytes, and at most {MAX_DOWNLOAD_BYTES} are returned. Open it at {}]",
        about["webUrl"].as_str().unwrap_or("onedrive.com")
    )
    .into();
    Some(out)
}

/// Text as it is. Anything else goes to the host as bytes, which reads the
/// text out of documents and takes the bytes away before the model sees them.
fn content(about: &Value, bytes: Vec<u8>) -> Value {
    let mut out = described(about);
    match String::from_utf8(bytes) {
        Ok(text) => out["content"] = text.into(),
        Err(error) => {
            out["content_base64"] = base64::engine::general_purpose::STANDARD
                .encode(error.into_bytes())
                .into();
        }
    }
    out
}

/// OneDrive's own rule for names; it answers a bad one with a bare 400.
fn name(args: &Args) -> Result<&str, GuestFailure> {
    let name = args.need("name")?.trim();
    if name.is_empty()
        || name.ends_with('.')
        || name.contains(['"', '*', ':', '<', '>', '?', '/', '\\', '|'])
    {
        return Err(input_failure(
            "invalid_name",
            "a name cannot hold \" * : < > ? / \\ | or end with a dot",
        ));
    }
    Ok(name)
}

fn upload_file(args: &Args) -> Result<Call, GuestFailure> {
    let taken = if args.flag("overwrite") {
        "replace"
    } else {
        "rename"
    };
    let mut call = Call::new(
        "PUT",
        &format!(
            "{}:/{}:/content?@microsoft.graph.conflictBehavior={taken}",
            folder(args, "folder_id"),
            encode(name(args)?)
        ),
    );
    call.content_type = "text/plain";
    // An empty file is a file: `content` may be the empty string.
    let content = args
        .0
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    call.body = Some(content.as_bytes().to_vec());
    Ok(call)
}

fn create_folder(args: &Args) -> Result<Call, GuestFailure> {
    Ok(Call::post(
        &format!("{}/children", folder(args, "parent_id")),
        &json!({ "name": name(args)?, "folder": {}, "@microsoft.graph.conflictBehavior": "rename" }),
    ))
}

fn update_file(args: &Args) -> Result<Call, GuestFailure> {
    let file_id = args.segment("file_id")?;
    let mut body = serde_json::Map::new();
    if args.text("name").is_some() {
        body.insert("name".into(), name(args)?.into());
    }
    if let Some(folder_id) = args.text("folder_id") {
        body.insert("parentReference".into(), json!({ "id": folder_id }));
    }
    if body.is_empty() {
        return Err(input_failure(
            "missing_parameter",
            "give a name, a folder_id or both",
        ));
    }
    Ok(Call::new("PATCH", &format!("/me/drive/items/{file_id}")).json(&Value::Object(body)))
}

fn share_file(args: &Args) -> Result<Call, GuestFailure> {
    let file_id = args.segment("file_id")?;
    Ok(Call::post(
        &format!("/me/drive/items/{file_id}/createLink"),
        &json!({
            "type": if args.flag("can_edit") { "edit" } else { "view" },
            "scope": if args.flag("anyone") { "anonymous" } else { "organization" },
        }),
    ))
}

fn item(value: &Value) -> Value {
    let folder = value.get("folder").filter(|folder| !folder.is_null());
    compact(json!({
        "file_id": value["id"],
        "name": value["name"],
        "is_folder": folder.is_some(),
        "items": folder.map(|folder| folder["childCount"].clone()),
        "mime_type": value["file"]["mimeType"],
        "size": value["size"],
        "created": value["createdDateTime"],
        "modified": value["lastModifiedDateTime"],
        "modified_by": value["lastModifiedBy"]["user"]["displayName"],
        "folder_id": value["parentReference"]["id"],
        "shared": value.get("shared").filter(|shared| !shared.is_null()).map(|_| true),
        "web_link": value["webUrl"],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Args {
        Args(value)
    }

    #[test]
    fn a_search_cannot_end_its_own_string() {
        let call = search_files(&args(json!({ "query": "o'neil') or (1" }))).unwrap();
        assert!(call
            .url
            .contains("search(q='o%27%27neil%27%27%29%20or%20%281')"));
    }

    #[test]
    fn a_folder_defaults_to_the_top() {
        assert!(list_folder(&args(json!({})))
            .unwrap()
            .url
            .contains("/me/drive/root/children?$top=50"));
        assert!(list_folder(&args(json!({ "folder_id": "A!1" })))
            .unwrap()
            .url
            .contains("/me/drive/items/A%211/children"));
        assert!(list_folder(&args(json!({ "page_token": "https://evil.example/" }))).is_err());
    }

    #[test]
    fn an_upload_replaces_only_when_told() {
        let call = upload_file(&args(json!({ "name": "a b.md", "content": "" }))).unwrap();
        assert!(call.url.ends_with(
            "/me/drive/root:/a%20b.md:/content?@microsoft.graph.conflictBehavior=rename"
        ));
        assert_eq!(call.body.as_deref(), Some(&b""[..]));
        let call = upload_file(&args(
            json!({ "name": "a", "content": "x", "overwrite": true }),
        ))
        .unwrap();
        assert!(call.url.ends_with("=replace"));
        for bad in ["a/b", "a:b", "x.", " "] {
            assert!(
                upload_file(&args(json!({ "name": bad, "content": "x" }))).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_link_is_for_the_organization_unless_told() {
        let sent = |value| -> Value {
            serde_json::from_slice(&share_file(&args(value)).unwrap().body.unwrap()).unwrap()
        };
        assert_eq!(
            sent(json!({ "file_id": "f" })),
            json!({ "type": "view", "scope": "organization" })
        );
        assert_eq!(
            sent(json!({ "file_id": "f", "anyone": true, "can_edit": true })),
            json!({ "type": "edit", "scope": "anonymous" })
        );
    }

    #[test]
    fn content_is_text_or_handed_to_the_host() {
        let about = json!({ "id": "f", "name": "a", "file": { "mimeType": "application/pdf" }, "webUrl": "https://x.test/a" });
        assert_eq!(content(&about, b"hello".to_vec())["content"], "hello");
        let binary = content(&about, vec![0xff, 0xfe]);
        assert_eq!(binary["content_base64"], "//4=");
        assert!(binary.get("content").is_none());
        assert_eq!(binary["mime_type"], "application/pdf");
        assert!(too_large(&about, MAX_DOWNLOAD_BYTES).is_none());
        let refused = too_large(&about, MAX_DOWNLOAD_BYTES + 1).unwrap();
        assert!(refused["content"]
            .as_str()
            .unwrap()
            .contains("https://x.test/a"));
    }

    #[test]
    fn a_folder_is_told_from_a_file() {
        let shown = item(&json!({ "id": "f", "name": "Docs", "folder": { "childCount": 3 } }));
        assert_eq!(
            shown,
            json!({ "file_id": "f", "name": "Docs", "is_folder": true, "items": 3 })
        );
        assert!(update_file(&args(json!({ "file_id": "f" }))).is_err());
    }
}
