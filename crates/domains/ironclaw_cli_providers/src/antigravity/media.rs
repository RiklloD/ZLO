//! Attached files as native ACP prompt content. `agy acp` 1.5 advertises
//! `agentCapabilities.promptCapabilities`: `image` takes image blocks,
//! `audio` (1.5.27 and later) audio blocks, and `embeddedContext` embedded
//! resources (video, PDFs, and audio for an agent without `audio`). The
//! prompt's text, attachment lines included, always goes first and whole,
//! so an agent that skips a block still reads the file by its path.

use std::path::Path;

use serde_json::{Value, json};

use crate::attachments::{self, InlineMedia, MediaKind};

/// The most media one prompt carries, before encoding. agy refuses a prompt
/// with over 30 MiB of images and audio (t3code 5fe5051d1c), and a
/// conversation whose media outgrow 24 MiB for good (34e6e0e058): a file
/// past this stays a path the agent can read.
const MAX_PROMPT_MEDIA: usize = 24 * 1024 * 1024;

/// Which content blocks besides text the agent's prompts take.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PromptMedia {
    pub(crate) image: bool,
    pub(crate) audio: bool,
    pub(crate) embedded_context: bool,
}

impl PromptMedia {
    /// From an `initialize` answer; an agent that lists nothing takes text only.
    pub(crate) fn of(initialize: &Value) -> Self {
        let caps = &initialize["agentCapabilities"]["promptCapabilities"];
        let flag = |key: &str| caps.get(key).and_then(Value::as_bool).unwrap_or(false);
        Self {
            image: flag("image"),
            audio: flag("audio"),
            embedded_context: flag("embeddedContext"),
        }
    }

    fn any(self) -> bool {
        self.image || self.audio || self.embedded_context
    }

    /// Whether a file of `kind` goes inline at all.
    fn takes(self, kind: MediaKind) -> bool {
        match kind {
            MediaKind::Image => self.image,
            MediaKind::Audio => self.audio || self.embedded_context,
            MediaKind::Video | MediaKind::Pdf => self.embedded_context,
        }
    }
}

/// The content blocks that follow the prompt's text block: one per
/// attached file under `root` the agent takes inline.
pub(crate) async fn blocks(root: Option<&Path>, media: PromptMedia, text: &str) -> Vec<Value> {
    let Some(root) = root.filter(|_| media.any()) else {
        return Vec::new();
    };
    let mut left = MAX_PROMPT_MEDIA;
    attachments::inline_media(root, text, |kind| media.takes(kind))
        .await
        .iter()
        .filter(|file| {
            let fits = left.checked_sub(file.base64.len() / 4 * 3);
            left = fits.unwrap_or(left);
            fits.is_some()
        })
        .map(|file| block(media, file))
        .collect()
}

fn block(media: PromptMedia, file: &InlineMedia) -> Value {
    match file.kind {
        MediaKind::Image => json!({"type": "image", "mimeType": file.mime, "data": file.base64}),
        MediaKind::Audio if media.audio => {
            json!({"type": "audio", "mimeType": file.mime, "data": file.base64})
        }
        MediaKind::Audio | MediaKind::Video | MediaKind::Pdf => json!({
            "type": "resource",
            "resource": {
                "uri": file_uri(&file.path),
                "mimeType": file.mime,
                "blob": file.base64,
            },
        }),
    }
}

/// `file://` and the path, its bytes outside the URI path characters
/// percent-encoded. `C:\a b` is `file:///C:/a%20b`.
fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    #[cfg(windows)]
    let shown = path.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    let bytes = {
        uri.push('/');
        shown.as_bytes()
    };
    for &byte in bytes {
        if byte.is_ascii_alphanumeric()
            || b"/-._~".contains(&byte)
            || (cfg!(windows) && byte == b':')
        {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    fn landed(dir: &Path) -> (std::path::PathBuf, String) {
        let root = dir.join("attachments");
        std::fs::create_dir_all(root.join("t 1")).unwrap();
        let mut text = String::from("compare these");
        for (kind, name) in [
            ("image", "a.png"),
            ("file", "b.wav"),
            ("file", "c.pdf"),
            ("file", "d.mp4"),
        ] {
            std::fs::write(root.join("t 1").join(name), name.as_bytes()).unwrap();
            text.push_str(&format!(
                "\n[Attached {kind} \"{name}\" is saved at: {}]",
                root.join("t 1").join(name).display()
            ));
        }
        (root, text)
    }

    fn types(blocks: &[Value]) -> Vec<String> {
        blocks
            .iter()
            .map(|b| match b["type"].as_str().unwrap() {
                "resource" => format!("resource:{}", b["resource"]["mimeType"].as_str().unwrap()),
                other => format!("{other}:{}", b["mimeType"].as_str().unwrap()),
            })
            .collect()
    }

    #[test]
    fn prompt_capabilities_are_read_from_initialize() {
        let init = json!({"agentCapabilities": {"promptCapabilities": {
            "image": true, "audio": false, "embeddedContext": true
        }}});
        assert_eq!(
            PromptMedia::of(&init),
            PromptMedia {
                image: true,
                audio: false,
                embedded_context: true
            }
        );
        assert_eq!(PromptMedia::of(&json!({})), PromptMedia::default());
    }

    /// t3code 5fe5051d1c: a file past what agy takes in one prompt stays a
    /// path; a smaller one after it still goes inline.
    #[tokio::test]
    async fn media_past_the_prompt_budget_stay_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("attachments");
        std::fs::create_dir_all(&root).unwrap();
        let mut text = String::new();
        for (name, mib) in [("a.wav", 13), ("b.wav", 13), ("c.wav", 1)] {
            let path = root.join(name);
            let file = std::fs::File::create(&path).unwrap();
            file.set_len(mib * 1024 * 1024).unwrap();
            text.push_str(&format!(
                "\n[Attached file \"{name}\" is saved at: {}]",
                path.display()
            ));
        }
        let media = PromptMedia {
            embedded_context: true,
            ..PromptMedia::default()
        };
        let sent = blocks(Some(&root), media, &text).await;
        let uris: Vec<_> = sent
            .iter()
            .map(|b| b["resource"]["uri"].as_str().unwrap())
            .collect();
        assert!(
            matches!(uris[..], [a, c] if a.ends_with("a.wav") && c.ends_with("c.wav")),
            "{uris:?}"
        );
    }

    #[tokio::test]
    async fn each_kind_goes_as_the_block_the_agent_takes() {
        let dir = tempfile::tempdir().unwrap();
        let (root, text) = landed(dir.path());
        let all = PromptMedia {
            image: true,
            audio: true,
            embedded_context: true,
        };
        let sent = blocks(Some(&root), all, &text).await;
        assert_eq!(
            types(&sent),
            [
                "image:image/png",
                "audio:audio/wav",
                "resource:application/pdf",
                "resource:video/mp4"
            ]
        );
        assert_eq!(sent[0]["data"], "YS5wbmc=");
        let uri = sent[2]["resource"]["uri"].as_str().unwrap();
        assert!(
            uri.starts_with("file:///") && uri.ends_with("/t%201/c.pdf"),
            "{uri}"
        );
        assert_eq!(sent[2]["resource"]["blob"], "Yy5wZGY=");

        // Before 1.5.27: no audio blocks, so audio is an embedded resource.
        let no_audio = PromptMedia {
            audio: false,
            ..all
        };
        assert_eq!(
            types(&blocks(Some(&root), no_audio, &text).await)[1],
            "resource:audio/wav"
        );
        // Images only.
        let images = PromptMedia {
            image: true,
            ..PromptMedia::default()
        };
        assert_eq!(
            types(&blocks(Some(&root), images, &text).await),
            ["image:image/png"]
        );
        // Text only, or no attachments folder: nothing inline.
        assert!(
            blocks(Some(&root), PromptMedia::default(), &text)
                .await
                .is_empty()
        );
        assert!(blocks(None, all, &text).await.is_empty());
    }
}
