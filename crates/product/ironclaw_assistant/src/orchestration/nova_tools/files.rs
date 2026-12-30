//! The files of the person's message, handed on with the work Nova gives out.
//!
//! Nova sees them in her conversation, but a project does not: it gets only
//! her words. So what the person sent goes along by itself, and she names the
//! ones that belong there when they are for different projects.
//!
//! Only files the person sent to her thread go: uploads that thread keeps,
//! and copies landed for it in the attachments folder. A path written in a
//! message names nothing else.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use ironclaw_host_api::ids::ActivityId;
use ironclaw_orchestrator::handoff::strip_context;
use ironclaw_product_contracts::inbound_requests::ProductInboundAttachment;
use ironclaw_product_contracts::product_wire::{RebornAttachmentBytes, RebornAttachmentRequest};
use ironclaw_product_contracts::surface::{BoundProductSurface, ProductSurfaceQueryRequest};
use serde::Deserialize;
use serde_json::json;

use super::garden::{Garden, Refusal};
use super::promises::FROM_ZLO;
use crate::orchestration::cli_attachments::{safe_segment, saved_files};
use crate::reborn_services::{ATTACHMENT_READ_COMMAND, TIMELINE_VIEW};
use crate::scoped_fs::project_filesystem_reader::mime_for_path;

/// Messages read back to find what the person sent.
const LOOK_BACK: u64 = 40;
/// Characters of the person's words kept beside what Nova makes of them.
const WORDS_MAX: usize = 2_000;
/// What a linked computer takes in one request, before base64 (its tool route
/// holds 12 MiB).
const LINK_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    messages: Vec<Message>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    message_id: Option<String>,
    #[serde(default)]
    attachments: Vec<Upload>,
}

#[derive(Deserialize)]
struct Upload {
    id: String,
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    mime_type: String,
}

/// One file the person sent, and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Sent {
    /// Kept by IronClaw's own loop.
    Upload {
        message: String,
        id: String,
        name: Option<String>,
        mime: String,
    },
    /// Landed for a CLI agent, as its message names it.
    Landed { name: String, path: PathBuf },
}

fn sent_in(message: Message) -> Vec<Sent> {
    let of = message.message_id.unwrap_or_default();
    let uploads = message.attachments.into_iter().map(|file| Sent::Upload {
        message: of.clone(),
        id: file.id,
        name: file.filename,
        mime: file.mime_type,
    });
    let text = message.content.unwrap_or_default();
    let landed = saved_files(&text)
        .into_iter()
        .map(|(name, path)| Sent::Landed {
            name,
            path: PathBuf::from(path),
        });
    uploads.chain(landed).collect()
}

/// The files of what the person said last: every message of theirs since an
/// answer, for a second one often only adds to the first. `earlier`: when
/// there are none, those of the last time they sent some.
fn last_sent(messages: Vec<Message>, earlier: bool) -> Vec<Sent> {
    let mut said: Vec<Vec<Sent>> = Vec::new();
    for message in messages.into_iter().rev() {
        match message.kind.as_str() {
            "user" => said.push(sent_in(message)),
            "assistant" if !said.is_empty() => {
                if !earlier || said.iter().any(|files| !files.is_empty()) {
                    break;
                }
                said.clear();
            }
            _ => {}
        }
    }
    said.into_iter().rev().flatten().collect()
}

/// The person's words since the last answer. A side chat takes words only.
fn asked(messages: Vec<Message>) -> Result<String, Refusal> {
    let mut said: Vec<String> = Vec::new();
    for message in messages.into_iter().rev() {
        match message.kind.as_str() {
            "user" => {
                let words = message.content.clone().unwrap_or_default();
                if !sent_in(message).is_empty() {
                    return Err(Refusal::new(
                        "has_files",
                        "Files came with the question, and a side chat takes words only. Answer it \
                         yourself.",
                    ));
                }
                let words = strip_context(&words).unwrap_or(&words).trim().to_string();
                if !words.is_empty() {
                    said.push(words);
                }
            }
            "assistant" if !said.is_empty() => break,
            _ => {}
        }
    }
    if said.is_empty() {
        return Err(Refusal::new(
            "no_question",
            "There is no question of the person's to pass on.",
        ));
    }
    said.reverse();
    Ok(said.join("\n\n"))
}

/// The ones `wanted` names, counted from 1.
fn chosen(sent: Vec<Sent>, wanted: Option<&[usize]>) -> Result<Vec<Sent>, Refusal> {
    let Some(wanted) = wanted else {
        return Ok(sent);
    };
    let mut out: Vec<Sent> = Vec::with_capacity(wanted.len());
    for &n in wanted {
        let file = n.checked_sub(1).and_then(|i| sent.get(i));
        let Some(file) = file else {
            return Err(Refusal::new(
                "no_such_file",
                format!(
                    "Nothing was sent: there is no file {n}. The person sent {} with it.",
                    count(sent.len())
                ),
            ));
        };
        if !out.contains(file) {
            out.push(file.clone());
        }
    }
    Ok(out)
}

/// "1 file", "3 files".
pub(super) fn count(n: usize) -> String {
    match n {
        0 => "no files".to_string(),
        1 => "1 file".to_string(),
        n => format!("{n} files"),
    }
}

fn unreadable(name: &str) -> Refusal {
    Refusal::new(
        "file_unreadable",
        format!(
            "Nothing was sent: the file {name} can no longer be read. Ask the person to send it \
             again, or pass files=[] to send the words alone."
        ),
    )
}

/// `path`, when it is a file landed under `folder`.
async fn landed_in(folder: &Path, path: &Path) -> Option<PathBuf> {
    let real = |path: PathBuf| async move {
        match tokio::fs::canonicalize(&path).await {
            Ok(real) => Some(real),
            Err(error) => {
                tracing::debug!(%error, "a file sent to Nova is not there");
                None
            }
        }
    };
    let (folder, path) = (
        real(folder.to_path_buf()).await?,
        real(path.to_path_buf()).await?,
    );
    (path.starts_with(&folder) && path.is_file()).then_some(path)
}

impl Garden<'_> {
    /// What goes with the words she hands out. `wanted`: the numbers she
    /// named; `None` is everything the person just sent. `linked`: they go to
    /// another computer, which cannot read this one's disk.
    pub(super) async fn files(
        &self,
        wanted: Option<&[usize]>,
        linked: bool,
    ) -> Result<Vec<ProductInboundAttachment>, Refusal> {
        // Without the person's own message there is nothing they sent along.
        if self.unattended || wanted.is_some_and(<[usize]>::is_empty) {
            return Ok(Vec::new());
        }
        let (surface, messages) = self.said_to_nova().await?;
        let mut out = Vec::new();
        let mut total = 0u64;
        for file in chosen(last_sent(messages, wanted.is_some()), wanted)? {
            let (file, size) = self.carried(&surface, file, linked).await?;
            total = total.saturating_add(size);
            if linked && total > LINK_BYTES {
                return Err(Refusal::new(
                    "files_too_large",
                    format!(
                        "Nothing was sent: at most {} MB of files go to another computer at once.",
                        LINK_BYTES / (1024 * 1024)
                    ),
                ));
            }
            out.push(file);
        }
        Ok(out)
    }

    /// The newest messages of Nova's own conversation, oldest first.
    async fn said_to_nova(&self) -> Result<(BoundProductSurface, Vec<Message>), Refusal> {
        let surface = self
            .handle
            .upgrade()
            .ok_or_else(|| Refusal::new("unavailable", "Mission Control is not running yet."))?;
        let surface = BoundProductSurface::new(surface, self.caller.clone());
        let page = surface
            // safety: ProductSurface::query is a read-only view fetch, not a DB transaction
            .query(ProductSurfaceQueryRequest {
                view_id: TIMELINE_VIEW.id.to_string(),
                input: json!({"thread_id": self.thread.as_str(), "limit": LOOK_BACK}),
                cursor: None,
                limit: None,
            })
            .await
            .map_err(|error| {
                tracing::debug!(?error, "Nova's own messages could not be read");
                Refusal::new(
                    "message_unknown",
                    "Nothing was sent: the person's message could not be read back. Try again.",
                )
            })?;
        let messages = match page.items.into_iter().next() {
            Some(item) => {
                serde_json::from_value::<Page>(item)
                    .map_err(|error| {
                        tracing::debug!(%error, "Nova's own messages did not read");
                        Refusal::new("message_unknown", "Nothing was sent: try again.")
                    })?
                    .messages
            }
            None => Vec::new(),
        };
        Ok((surface, messages))
    }

    /// What the person just asked, in their own words: every message of
    /// theirs since an answer.
    pub(super) async fn question(&self) -> Result<String, Refusal> {
        let (_, messages) = self.said_to_nova().await?;
        asked(messages)
    }

    /// [`Self::question`], to be kept beside what she makes of it. `None` when
    /// ZLO woke her, or it cannot be read.
    pub(super) async fn their_words(&self) -> Option<String> {
        if self.unattended {
            return None;
        }
        let messages = match self.said_to_nova().await {
            Ok((_, messages)) => messages,
            Err(refusal) => {
                tracing::debug!(why = %refusal.message, "the person's own words not kept");
                return None;
            }
        };
        let since = messages.iter().rposition(|m| m.kind == "assistant");
        let said: Vec<&str> = messages[since.map_or(0, |at| at + 1)..]
            .iter()
            .filter(|m| m.kind == "user")
            .filter_map(|m| m.content.as_deref())
            .map(|text| strip_context(text).unwrap_or(text).trim())
            .filter(|text| !text.is_empty() && !text.starts_with(FROM_ZLO))
            .collect();
        let said: String = said.join("\n\n").chars().take(WORDS_MAX).collect();
        (!said.is_empty()).then_some(said)
    }

    /// One file as a message carries it, and its size where it was read.
    async fn carried(
        &self,
        surface: &BoundProductSurface,
        file: Sent,
        linked: bool,
    ) -> Result<(ProductInboundAttachment, u64), Refusal> {
        let inline = |mime_type: String, filename: Option<String>, bytes: &[u8]| {
            let file = ProductInboundAttachment {
                mime_type,
                filename,
                data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                path: None,
            };
            (file, bytes.len() as u64)
        };
        match file {
            Sent::Upload {
                message,
                id,
                name,
                mime,
            } => {
                let request = RebornAttachmentRequest {
                    thread_id: self.thread.to_string(),
                    message_id: message,
                    attachment_id: id,
                };
                let read: RebornAttachmentBytes = ATTACHMENT_READ_COMMAND
                    .invoke_on(surface, request, ActivityId::new())
                    .await
                    .map_err(|error| {
                        tracing::debug!(?error, "a file sent to Nova could not be read back");
                        unreadable(name.as_deref().unwrap_or("they sent"))
                    })?;
                Ok(inline(mime, name.or(read.filename), &read.bytes))
            }
            Sent::Landed { name, path } => {
                let folder = self
                    .handle
                    .home()
                    .map(|home| home.attachments().join(safe_segment(self.thread.as_str())))
                    .ok_or_else(|| unreadable(&name))?;
                let path = landed_in(&folder, &path)
                    .await
                    .ok_or_else(|| unreadable(&name))?;
                let mime = mime_for_path(&name);
                if !linked {
                    let file = ProductInboundAttachment {
                        mime_type: mime,
                        filename: Some(name),
                        data_base64: String::new(),
                        path: Some(path.to_string_lossy().into_owned()),
                    };
                    return Ok((file, 0));
                }
                let size = tokio::fs::metadata(&path).await.map(|meta| meta.len());
                if matches!(size, Ok(size) if size > LINK_BYTES) {
                    return Err(Refusal::new(
                        "files_too_large",
                        format!("Nothing was sent: {name} is too large for another computer."),
                    ));
                }
                let bytes = tokio::fs::read(&path).await.map_err(|error| {
                    tracing::debug!(%error, "a file sent to Nova could not be read");
                    unreadable(&name)
                })?;
                Ok(inline(mime, Some(name), &bytes))
            }
        }
    }
}
