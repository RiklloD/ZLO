//! Files a person attached to a CLI turn (same shape as T3 Code).
//!
//! The product layer lands each file under `~/.ironclaw/attachments/<thread>/`
//! and appends one line per file to the prompt:
//! `[Attached image "shot.jpg" is saved at: /Users/me/.ironclaw/attachments/…]`.
//! The text alone is enough for every engine (the agent reads the path with
//! its own tools), and it survives the queue and restarts. Engines that take
//! pictures natively (Claude, Codex) also get each image inline, found here
//! from those same lines. Antigravity also takes audio, video and PDFs
//! inline when its agent says it can ([`inline_media`]).

use std::path::{Path, PathBuf};

use base64::Engine as _;

const MARKER_PREFIX: &str = "[Attached image \"";
/// The line for any other file (`mime` not `image/*`).
const FILE_MARKER_PREFIX: &str = "[Attached file \"";
const MARKER_PATH: &str = "\" is saved at: ";
/// Inline pictures above this size are left to the agent's own file reading.
const MAX_INLINE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_INLINE_IMAGES: usize = 8;
/// Audio, video and PDFs above this size stay path lines only.
const MAX_INLINE_MEDIA_BYTES: u64 = 20 * 1024 * 1024;
/// All inline media of one prompt together, before encoding.
const MAX_INLINE_MEDIA_TOTAL: u64 = 32 * 1024 * 1024;

/// One picture to send inline.
pub(crate) struct InlineImage {
    pub mime: &'static str,
    pub base64: String,
}

impl InlineImage {
    pub(crate) fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.base64)
    }
}

/// What an attached file is, for an agent that takes some kinds inline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Image,
    Audio,
    Video,
    Pdf,
}

/// One attached file to send inline, with the canonical path it was read
/// from (inside the attachments folder).
pub(crate) struct InlineMedia {
    pub kind: MediaKind,
    pub mime: &'static str,
    pub base64: String,
    pub path: PathBuf,
}

/// `~/.ironclaw/attachments`, the only folder inline pictures are read from.
pub(crate) fn root() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".ironclaw/attachments"))
}

/// The pictures the prompt's attachment lines point at, read and encoded.
/// Lines naming a path outside [`root`], an unknown image type, or a file
/// that is gone are skipped: the line itself still tells the agent the path.
pub(crate) async fn inline_images(text: &str) -> Vec<InlineImage> {
    let Some(root) = root() else {
        return Vec::new();
    };
    let Ok(root) = ironclaw_host_os::file::real_path_async(&root).await else {
        return Vec::new(); // silent-ok: no attachments folder means nothing was attached
    };
    let mut out = Vec::new();
    for path in image_paths(text).into_iter().take(MAX_INLINE_IMAGES) {
        if let Some(image) = read_image(&root, &path).await {
            out.push(image);
        }
    }
    out
}

/// The attached files of `text` (image and file lines) under `root` whose
/// kind `wanted` takes, read and encoded, in the order they appear. Lines
/// naming a path outside `root`, an unknown type, a file that is gone or
/// one past the size bounds are skipped: the line itself still tells the
/// agent the path.
pub(crate) async fn inline_media(
    root: &Path,
    text: &str,
    wanted: impl Fn(MediaKind) -> bool,
) -> Vec<InlineMedia> {
    let Ok(root) = ironclaw_host_os::file::real_path_async(root).await else {
        return Vec::new(); // silent-ok: no attachments folder means nothing was attached
    };
    let mut paths = marker_paths(text, MARKER_PREFIX);
    paths.extend(marker_paths(text, FILE_MARKER_PREFIX));
    // In the order the person placed them.
    paths.sort_by_key(|(at, _)| *at);
    let mut seen = std::collections::HashSet::new();
    let (mut out, mut total) = (Vec::new(), 0u64);
    for (_, path) in paths {
        if out.len() >= MAX_INLINE_IMAGES {
            break;
        }
        let Some((kind, mime)) = media_type(&path) else {
            continue;
        };
        if !wanted(kind) {
            continue;
        }
        let max = match kind {
            MediaKind::Image => MAX_INLINE_BYTES,
            _ => MAX_INLINE_MEDIA_BYTES,
        };
        let Some((real, bytes)) = read_inside(&root, &path, max).await else {
            continue;
        };
        let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if total.saturating_add(size) > MAX_INLINE_MEDIA_TOTAL || !seen.insert(real.clone()) {
            continue;
        }
        total += size;
        out.push(InlineMedia {
            kind,
            mime,
            base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            path: real,
        });
    }
    out
}

/// Every image line's path, wherever it sits: a line may stand alone or
/// sit inside a sentence, where the person placed the picture.
fn image_paths(text: &str) -> Vec<PathBuf> {
    marker_paths(text, MARKER_PREFIX)
        .into_iter()
        .map(|(_, path)| path)
        .collect()
}

/// Each `prefix` line's path, with where the line starts.
fn marker_paths(text: &str, prefix: &str) -> Vec<(usize, PathBuf)> {
    text.match_indices(prefix)
        .filter_map(|(at, _)| {
            // The prefix is ASCII: `at + len` is a char boundary.
            let rest = &text[at + prefix.len()..];
            let rest = rest.lines().next()?;
            let (_, path) = rest.split_once(MARKER_PATH)?;
            let (path, _) = path.split_once(']')?;
            Some((at, PathBuf::from(path)))
        })
        .collect()
}

async fn read_image(root: &Path, path: &Path) -> Option<InlineImage> {
    let mime = image_mime(path)?;
    let (_, bytes) = read_inside(root, path, MAX_INLINE_BYTES).await?;
    Some(InlineImage {
        mime,
        base64: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// The file's canonical path and bytes, when it is a file inside `root`
/// (canonical) of at most `max` bytes.
async fn read_inside(root: &Path, path: &Path, max: u64) -> Option<(PathBuf, Vec<u8>)> {
    // Canonical paths: a `..` or a symlink cannot leave the attachments folder.
    let real = ironclaw_host_os::file::real_path_async(path).await.ok()?; // silent-ok: a vanished file stays a path line
    if !real.starts_with(root) {
        tracing::debug!("cli attachments: file outside the attachments folder skipped");
        return None;
    }
    let meta = tokio::fs::metadata(&real).await.ok()?; // silent-ok: as above
    if !meta.is_file() || meta.len() > max {
        return None;
    }
    match tokio::fs::read(&real).await {
        Ok(bytes) => Some((real, bytes)),
        Err(error) => {
            tracing::debug!(%error, "cli attachments: file not readable");
            None
        }
    }
}

/// The kind and media type of an attached file, by its extension.
fn media_type(path: &Path) -> Option<(MediaKind, &'static str)> {
    if let Some(mime) = image_mime(path) {
        return Some((MediaKind::Image, mime));
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "mp3" => (MediaKind::Audio, "audio/mpeg"),
        "wav" => (MediaKind::Audio, "audio/wav"),
        "m4a" => (MediaKind::Audio, "audio/mp4"),
        "ogg" => (MediaKind::Audio, "audio/ogg"),
        "mp4" => (MediaKind::Video, "video/mp4"),
        "mov" => (MediaKind::Video, "video/quicktime"),
        "webm" => (MediaKind::Video, "video/webm"),
        "pdf" => (MediaKind::Pdf, "application/pdf"),
        _ => return None,
    })
}

fn image_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_images_inside_the_root_are_inlined() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("attachments");
        std::fs::create_dir_all(root.join("t1")).unwrap();
        std::fs::write(root.join("t1/a.png"), b"png").unwrap();
        std::fs::write(dir.path().join("outside.png"), b"png").unwrap();
        std::fs::write(root.join("t1/notes.txt"), b"txt").unwrap();
        let text = format!(
            "look at [Attached image \"a.png\" is saved at: {a}] here\n\
             [Attached image \"x.png\" is saved at: {root}/../outside.png]\n\
             [Attached file \"notes.txt\" is saved at: {root}/t1/notes.txt]",
            a = root.join("t1/a.png").display(),
            root = root.display(),
        );
        let root = ironclaw_host_os::file::real_path(&root).unwrap();
        let mut found = Vec::new();
        for path in image_paths(&text) {
            if let Some(image) = read_image(&root, &path).await {
                found.push(image);
            }
        }
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].mime, "image/png");
        assert_eq!(found[0].data_url(), "data:image/png;base64,cG5n");
    }

    #[tokio::test]
    async fn media_lines_inside_the_root_are_read_in_order_and_filtered_by_kind() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("attachments");
        std::fs::create_dir_all(root.join("t1")).unwrap();
        for name in ["a.png", "b.MP3", "c.pdf", "d.mov", "e.txt"] {
            std::fs::write(root.join("t1").join(name), name.as_bytes()).unwrap();
        }
        std::fs::write(dir.path().join("outside.pdf"), b"pdf").unwrap();
        let at = |name: &str| root.join("t1").join(name).display().to_string();
        let text = format!(
            "[Attached file \"b.MP3\" is saved at: {b}]\n\
             [Attached image \"a.png\" is saved at: {a}]\n\
             [Attached file \"c.pdf\" is saved at: {c}] and again [Attached file \"c.pdf\" is saved at: {c}]\n\
             [Attached file \"d.mov\" is saved at: {d}]\n\
             [Attached file \"e.txt\" is saved at: {e}]\n\
             [Attached file \"x.pdf\" is saved at: {root}/../outside.pdf]",
            a = at("a.png"),
            b = at("b.MP3"),
            c = at("c.pdf"),
            d = at("d.mov"),
            e = at("e.txt"),
            root = root.display(),
        );
        let all = inline_media(&root, &text, |_| true).await;
        let kinds: Vec<(MediaKind, &str)> = all.iter().map(|m| (m.kind, m.mime)).collect();
        assert_eq!(
            kinds,
            [
                (MediaKind::Audio, "audio/mpeg"),
                (MediaKind::Image, "image/png"),
                (MediaKind::Pdf, "application/pdf"),
                (MediaKind::Video, "video/quicktime"),
            ],
            "ordered, deduplicated, text and outside files skipped"
        );
        assert!(all[2].path.ends_with("t1/c.pdf"));
        let images = inline_media(&root, &text, |k| k == MediaKind::Image).await;
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].base64, "YS5wbmc=");
        // A missing root reads as nothing attached.
        assert!(
            inline_media(&dir.path().join("none"), &text, |_| true)
                .await
                .is_empty()
        );
    }
}
