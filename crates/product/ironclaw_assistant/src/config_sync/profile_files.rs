//! `profile_files` domain: the files of a profile's folder, copied once to
//! a computer the profile has just arrived on.
//!
//! This is no continuous sync. A computer that took a profile whose folder
//! it has nothing of (`profiles.rs`) keeps a note that it waits for the
//! files ([`wait_for`]). Only such notes make the domain's digest, so it is
//! carried while one is open and costs nothing after. The files gather in
//! ZLO's data folder and go to the profile's folder when the last is there;
//! what is in that folder by then is never replaced. An interrupted copy
//! goes on where it stopped.
//!
//! On the wire (an itemized domain):
//! - `<profile>/<U+10FFFF>`, hash `wanted:<last key held>`: the receiver
//!   waits. The key sorts after every file of the profile.
//! - `<profile>/<path>\u{1}<piece>`, hash `file` or `program`: a stretch of
//!   one file, `stamp` its modification time.
//! - `<profile>/<U+10FFFF>`, hash `done` or `left:<why>`: nothing follows.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::profiles::{ProfileSyncRecord, parse_profile_slug};
use ironclaw_product_contracts::config_sync::{
    ConfigSyncDomain, ConfigSyncDomainDigest, ConfigSyncDomainPayload, ConfigSyncItem,
    ConfigSyncItemFile, ItemizedDomainPayload,
};

use super::items::{PAGE_ENCODED_BYTES, PAGE_ITEMS};
use super::profiles::{folder_of, records_of};
use super::{
    ConfigSyncContext, ConfigSyncDomainHandler, ConfigSyncError, DomainApplyResult,
    canonical_json_sha256,
};

const DOMAIN: ConfigSyncDomain = ConfigSyncDomain::ProfileFiles;
const END: &str = "\u{10FFFF}";
const PIECE: char = '\u{1}';
const WANTED: &str = "wanted:";
/// In a note: this run of ZLO clones the folder. From an earlier run it means
/// the clone was cut off, and the files are waited for instead.
const CLONING: &str = "cloning:";
const LEFT: &str = "left:";
const DONE: &str = "done";
const FILE: &str = "file";
const PROGRAM: &str = "program";

const PIECE_BYTES: u64 = 1024 * 1024;
/// A folder past either is not copied: the person moves it by other means.
const FOLDER_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const FOLDER_FILES: usize = 50_000;
/// Made again by the tools that made them, and often useless on another
/// system.
const NOT_COPIED: &[&str] = &[
    ".DS_Store",
    ".next",
    ".turbo",
    ".venv",
    "__pycache__",
    "node_modules",
    "venv",
];

fn note(id: &str) -> [&str; 2] {
    ["folders", id]
}

/// Remember that this computer waits for the files of profile `id`.
pub(super) async fn wait_for(ctx: &ConfigSyncContext, id: &str) -> Result<(), ConfigSyncError> {
    clear(staged(ctx, id)).await?;
    clear(staged(ctx, &format!("{id}.clone"))).await?;
    ctx.notes.write(&note(id), WANTED.as_bytes()).await
}

/// This run of ZLO, as its notes name it.
fn this_run() -> &'static str {
    static RUN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RUN.get_or_init(|| {
        format!(
            "{CLONING}{}-{}",
            std::process::id(),
            super::stamps::now_ms()
        )
    })
}

/// Remember that the folder of profile `id` is being cloned. Returns where
/// the clone gathers.
pub(super) async fn cloning(ctx: &ConfigSyncContext, id: &str) -> Result<PathBuf, ConfigSyncError> {
    ctx.notes.write(&note(id), this_run().as_bytes()).await?;
    let aside = staged(ctx, &format!("{id}.clone"));
    clear(aside.clone()).await?;
    Ok(aside)
}

/// The clone at `aside` is whole: it goes to `folder`.
pub(super) async fn cloned(
    ctx: &ConfigSyncContext,
    id: &str,
    aside: PathBuf,
    folder: PathBuf,
) -> Result<(), ConfigSyncError> {
    blocking(move || settle(&aside, &folder)).await?;
    ctx.notes.write(&note(id), &[]).await
}

async fn clear(folder: PathBuf) -> Result<(), ConfigSyncError> {
    match tokio::fs::remove_dir_all(&folder).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(io(error)),
        _ => Ok(()),
    }
}

/// Where an arriving folder gathers.
fn staged(ctx: &ConfigSyncContext, id: &str) -> PathBuf {
    Path::new(&ctx.data_folder)
        .join("arriving-folders")
        .join(id)
}

fn io(source: std::io::Error) -> ConfigSyncError {
    ConfigSyncError::Io {
        domain: DOMAIN,
        source,
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T, ConfigSyncError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| ConfigSyncError::Unavailable {
            reason: error.to_string(),
        })?
        .map_err(io)
}

pub struct ProfileFilesDomainHandler {
    engine: Arc<Engine>,
}

impl ProfileFilesDomainHandler {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self { engine }
    }

    async fn records(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<Vec<ProfileSyncRecord>, ConfigSyncError> {
        let mut records = records_of(&self.engine, ctx).await?;
        records.retain(|r| r.archived_at.is_none());
        Ok(records)
    }

    /// The profiles whose files this computer waits for, as wire items.
    async fn wanted(
        &self,
        ctx: &ConfigSyncContext,
        records: &[ProfileSyncRecord],
    ) -> Result<Vec<ConfigSyncItem>, ConfigSyncError> {
        let mut wanted = Vec::new();
        for record in records {
            let id = record.profile_id.as_str();
            let Some(bytes) = ctx.notes.read(&note(id)).await? else {
                continue;
            };
            let hash = String::from_utf8_lossy(&bytes);
            if hash.starts_with(WANTED) {
                wanted.push(end_item(id, hash.into_owned(), None));
            } else if hash.starts_with(CLONING) && hash != this_run() {
                wanted.push(end_item(id, WANTED.to_string(), None));
            }
        }
        wanted.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(wanted)
    }

    fn digest(wanted: &[ConfigSyncItem]) -> Result<String, ConfigSyncError> {
        let ids: Vec<&str> = wanted.iter().map(|item| item.key.as_str()).collect();
        canonical_json_sha256(DOMAIN, &serde_json::json!(ids))
    }
}

fn end_item(id: &str, hash: String, files: Option<Vec<ConfigSyncItemFile>>) -> ConfigSyncItem {
    ConfigSyncItem {
        key: format!("{id}/{END}"),
        hash,
        files,
        base: None,
        stamp: None,
        part: None,
    }
}

/// A page being filled.
#[derive(Default)]
struct Page {
    items: Vec<ConfigSyncItem>,
    bytes: usize,
    /// It is full, and goes on after this key.
    next: Option<String>,
}

struct Found {
    /// Below the folder, with `/`.
    path: String,
    size: u64,
    program: bool,
    modified: Option<i64>,
}

/// Every file to copy, in the order of the wire keys; or why none is.
fn walk(root: &Path) -> std::io::Result<Result<Vec<Found>, String>> {
    let mut found = Vec::new();
    let mut bytes = 0u64;
    let mut open = vec![(root.to_path_buf(), String::new())];
    while let Some((folder, below)) = open.pop() {
        let entries: Vec<_> = match std::fs::read_dir(&folder) {
            Ok(entries) => entries.flatten().collect(),
            Err(error) if below.is_empty() => return Err(error),
            // Gone or closed to ZLO: the others still arrive.
            Err(error) => {
                tracing::debug!(%error, "config sync: a folder in a profile folder was left out");
                continue;
            }
        };
        // Cargo's build folder, next to its manifest.
        let cargo = entries.iter().any(|e| e.file_name() == "Cargo.toml");
        for entry in entries {
            // A name that is not text, or a link, has no sure counterpart
            // on another system.
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if NOT_COPIED.contains(&name.as_str())
                || (cargo && name == "target")
                || name.contains(|c: char| c.is_control() || c == '\\')
            {
                continue;
            }
            let path = format!("{below}{name}");
            let Ok(meta) = entry.metadata() else {
                continue; // silent-ok: gone since it was listed
            };
            let kind = meta.file_type();
            if kind.is_dir() {
                open.push((entry.path(), format!("{path}/")));
            } else if kind.is_file() {
                bytes += meta.len();
                found.push(Found {
                    path,
                    size: meta.len(),
                    program: is_program(&meta),
                    modified: meta.modified().ok().and_then(|at| {
                        let at = at.duration_since(std::time::UNIX_EPOCH).ok()?; // silent-ok: a file from before 1970 arrives with today's date
                        i64::try_from(at.as_millis()).ok()
                    }),
                });
                if bytes > FOLDER_BYTES || found.len() > FOLDER_FILES {
                    return Ok(Err(format!(
                        "it holds more than {} GB or {FOLDER_FILES} files",
                        FOLDER_BYTES >> 30
                    )));
                }
            }
        }
    }
    found.sort_by_cached_key(|f| format!("{}{PIECE}", f.path));
    Ok(Ok(found))
}

#[cfg(unix)]
fn is_program(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_program(_: &std::fs::Metadata) -> bool {
    false
}

/// The files of `id` after the key `after`, as far as the page has room.
fn fill(page: &mut Page, id: &str, root: Option<&Path>, after: &str) -> std::io::Result<()> {
    let walked = match root {
        Some(root) if root.is_dir() => walk(root)?,
        _ => Ok(Vec::new()),
    };
    let (root, files) = match (root, walked) {
        (Some(root), Ok(files)) => (root, files),
        (None, _) => {
            page.items
                .push(end_item(id, DONE.to_string(), Some(Vec::new())));
            return Ok(());
        }
        (_, Err(why)) => {
            page.items
                .push(end_item(id, format!("{LEFT}{why}"), Some(Vec::new())));
            return Ok(());
        }
    };
    for file in files {
        let whole = format!("{id}/{}{PIECE}", file.path);
        if format!("{whole}~").as_str() <= after {
            continue;
        }
        let path_bytes = serde_json::to_string(&file.path).map_or(6 * file.path.len(), |s| s.len());
        let mut opened = None;
        for piece in 0..file.size.div_ceil(PIECE_BYTES).max(1) {
            let key = format!("{whole}{piece:08}");
            if key.as_str() <= after {
                continue;
            }
            let start = piece * PIECE_BYTES;
            let room = (file.size - start).min(PIECE_BYTES) as usize;
            let cost = room.div_ceil(3) * 4 + 2 * path_bytes + 256;
            if !page.items.is_empty()
                && (page.bytes + cost > PAGE_ENCODED_BYTES || page.items.len() >= PAGE_ITEMS)
            {
                page.next = page.items.last().map(|item| item.key.clone());
                return Ok(());
            }
            if opened.is_none() {
                opened = match std::fs::File::open(root.join(&file.path)) {
                    Ok(open) => Some(open),
                    // Gone or closed to ZLO: the others still arrive.
                    Err(error) => {
                        tracing::debug!(%error, "config sync: a file of a profile folder was left out");
                        break;
                    }
                };
            }
            let mut data = Vec::with_capacity(room);
            if let Some(open) = opened.as_mut() {
                open.seek(SeekFrom::Start(start))?;
                open.take(room as u64).read_to_end(&mut data)?;
            }
            page.bytes += cost;
            page.items.push(ConfigSyncItem {
                key,
                hash: if file.program { PROGRAM } else { FILE }.to_string(),
                files: Some(vec![ConfigSyncItemFile {
                    path: file.path.clone(),
                    data_b64: base64::engine::general_purpose::STANDARD.encode(&data),
                    offset: (start > 0).then_some(start),
                }]),
                base: None,
                stamp: file.modified,
                part: None,
            });
        }
    }
    page.items
        .push(end_item(id, DONE.to_string(), Some(Vec::new())));
    Ok(())
}

/// Whether `path` stays inside the folder it is joined to, on any system.
fn stays_inside(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(|c: char| c.is_control() || c == '\\')
        && !(cfg!(windows) && path.contains(':'))
        && path.split('/').all(|name| !name.is_empty())
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// One stretch of a file, written where the folder gathers.
struct Stretch {
    path: PathBuf,
    offset: u64,
    data: Vec<u8>,
    program: bool,
    modified: Option<i64>,
}

fn write(stretch: Stretch) -> std::io::Result<()> {
    if let Some(parent) = stretch.path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&stretch.path)?;
    file.set_len(stretch.offset)?;
    file.seek(SeekFrom::Start(stretch.offset))?;
    file.write_all(&stretch.data)?;
    #[cfg(unix)]
    if stretch.program {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = file.metadata()?.permissions().mode();
        file.set_permissions(std::fs::Permissions::from_mode(mode | 0o111))?;
    }
    #[cfg(not(unix))]
    let _ = stretch.program;
    if let Some(at) = stretch.modified.and_then(|at| u64::try_from(at).ok()) {
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(at))?;
    }
    Ok(())
}

/// Hand what gathered to the profile's folder. What is there already stays.
fn settle(staged: &Path, folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    if !staged.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(staged)? {
        let entry = entry?;
        let to = folder.join(entry.file_name());
        if std::fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        if std::fs::rename(entry.path(), &to).is_err() {
            // Another disk. Copied beside its place first, so a copy cut
            // short is never taken for the whole.
            let mut beside = entry.file_name();
            beside.push(".zlo-arriving");
            let beside = folder.join(beside);
            copy(&entry.path(), &beside)?;
            std::fs::rename(&beside, &to)?;
        }
    }
    std::fs::remove_dir_all(staged)
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    if !from.is_dir() {
        return std::fs::copy(from, to).map(|_| ());
    }
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        copy(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(())
}

/// The profile and the path below its folder an item is for.
fn parse(item: &ConfigSyncItem) -> Option<(&str, &str)> {
    let (id, path) = item.key.split_once('/')?;
    parse_profile_slug(id).ok()?; // silent-ok: the caller refuses what is not a profile's file
    Some((id, path))
}

/// A folder never copied whole: one that holds the home folder or ZLO's own
/// data, or is part of that data.
fn off_limits(ctx: &ConfigSyncContext, folder: &Path) -> bool {
    let real = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    [&ctx.home_dir, &ctx.data_folder].iter().any(|own| {
        let own = std::fs::canonicalize(own).unwrap_or_else(|_| PathBuf::from(own));
        own.starts_with(&real)
    }) || std::fs::canonicalize(&ctx.data_folder).is_ok_and(|data| real.starts_with(data))
}

#[async_trait]
impl ConfigSyncDomainHandler for ProfileFilesDomainHandler {
    fn domain(&self) -> ConfigSyncDomain {
        DOMAIN
    }

    async fn manifest(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainDigest, ConfigSyncError> {
        let wanted = self.wanted(ctx, &self.records(ctx).await?).await?;
        Ok(ConfigSyncDomainDigest {
            hash: Self::digest(&wanted)?,
            updated_at: None,
            item_count: wanted.len() as u64,
        })
    }

    async fn export(
        &self,
        ctx: &ConfigSyncContext,
    ) -> Result<ConfigSyncDomainPayload, ConfigSyncError> {
        let records = self.records(ctx).await?;
        let wanted = self.wanted(ctx, &records).await?;
        let hash = Self::digest(&wanted)?;
        let mut page = Page::default();
        let after = ctx.page.after.clone().unwrap_or_default();
        for (key, asked) in &ctx.page.have {
            let (Some(id), Some(held)) = (
                key.strip_suffix(END).and_then(|k| k.strip_suffix('/')),
                asked.strip_prefix(WANTED),
            ) else {
                continue;
            };
            if ctx.page.index_only
                || key.as_str() <= after.as_str()
                || wanted.iter().any(|item| &item.key == key)
            {
                continue;
            }
            let Some(record) = records.iter().find(|r| r.profile_id.as_str() == id) else {
                continue;
            };
            let folder = folder_of(ctx, record);
            if off_limits(ctx, &folder) {
                let why = format!("{LEFT}it holds the home folder or ZLO's own data");
                page.items.push(end_item(id, why, Some(Vec::new())));
                continue;
            }
            let after = after.as_str().max(held).to_string();
            let id = id.to_string();
            page = blocking(move || {
                fill(&mut page, &id, Some(&folder), &after)?;
                Ok(page)
            })
            .await?;
            if page.next.is_some() {
                break;
            }
        }
        if page.next.is_none() {
            page.items.extend(
                wanted
                    .into_iter()
                    .filter(|item| !ctx.page.index_only || item.key > after),
            );
            // What the receiver holds beyond this key was not named.
            page.next = ctx.page.until.clone().filter(|until| *until > after);
        }
        Ok(ConfigSyncDomainPayload::ProfileFiles(
            ItemizedDomainPayload {
                hash,
                items: page.items,
                next: page.next,
                not_carried: Vec::new(),
            },
        ))
    }

    fn validate(&self, payload: &ConfigSyncDomainPayload) -> Result<(), ConfigSyncError> {
        let ConfigSyncDomainPayload::ProfileFiles(p) = payload else {
            return Err(ConfigSyncError::validation(
                "profile_files",
                "expected profile files",
            ));
        };
        for item in &p.items {
            let named = parse(item).is_some_and(|(_, path)| {
                path == END
                    || item.files.as_deref().is_some_and(|files| {
                        files.len() == 1
                            && files.iter().all(|f| {
                                stays_inside(&f.path)
                                    && path
                                        .strip_prefix(f.path.as_str())
                                        .is_some_and(|rest| rest.starts_with(PIECE))
                                    && f.offset.unwrap_or(0) <= FOLDER_BYTES
                            })
                    })
            });
            if !named {
                return Err(ConfigSyncError::validation(
                    "profile_files.items",
                    "an item is not a file of a profile's folder",
                ));
            }
        }
        Ok(())
    }

    async fn apply(
        &self,
        ctx: &ConfigSyncContext,
        payload: &ConfigSyncDomainPayload,
    ) -> Result<DomainApplyResult, ConfigSyncError> {
        let ConfigSyncDomainPayload::ProfileFiles(p) = payload else {
            return Err(ConfigSyncError::validation(
                "profile_files",
                "expected profile files",
            ));
        };
        let records = self.records(ctx).await?;
        let mut open: std::collections::BTreeMap<String, String> = self
            .wanted(ctx, &records)
            .await?
            .into_iter()
            .filter_map(|item| Some((item.key.split_once('/')?.0.to_string(), item.hash)))
            .collect();
        let mut arrived = std::collections::BTreeMap::<String, String>::new();
        let mut warnings = Vec::new();
        let mut written = 0u64;
        for item in &p.items {
            let Some((id, path)) = parse(item) else {
                continue;
            };
            // Only what this computer still waits for, and only onwards.
            let Some(held) = open.get(id).and_then(|h| h.strip_prefix(WANTED)) else {
                continue;
            };
            if item.key.as_str() <= held {
                continue;
            }
            if path != END {
                for file in item.files.iter().flatten() {
                    let data = base64::engine::general_purpose::STANDARD
                        .decode(&file.data_b64)
                        .map_err(|error| {
                            ConfigSyncError::validation("profile_files.data_b64", error.to_string())
                        })?;
                    let stretch = Stretch {
                        path: staged(ctx, id).join(&file.path),
                        offset: file.offset.unwrap_or(0),
                        data,
                        program: item.hash == PROGRAM,
                        modified: item.stamp,
                    };
                    blocking(move || write(stretch)).await?;
                    written += 1;
                }
                arrived.insert(id.to_string(), item.key.clone());
                continue;
            }
            let why = item.hash.strip_prefix(LEFT);
            if item.hash != DONE && why.is_none() {
                continue;
            }
            if let Some(record) = records.iter().find(|r| r.profile_id.as_str() == id) {
                let (from, folder) = (staged(ctx, id), folder_of(ctx, record));
                if let Some(why) = why {
                    // What came before it stopped is not the folder.
                    clear(from).await?;
                    warnings.push(format!(
                        "the files of {} were not copied to {}: {}",
                        record.settings.display_name,
                        ctx.here,
                        why.chars().take(200).collect::<String>()
                    ));
                } else {
                    blocking(move || settle(&from, &folder)).await?;
                }
            }
            ctx.notes.write(&note(id), &[]).await?;
            open.remove(id);
            arrived.remove(id);
            written += 1;
        }
        // Written after the files: a copy cut short here repeats a page.
        for (id, key) in arrived {
            ctx.notes
                .write(&note(&id), format!("{WANTED}{key}").as_bytes())
                .await?;
        }
        let mut result = if written == 0 {
            DomainApplyResult::unchanged(p.items.len() as u64)
        } else {
            DomainApplyResult::applied(written, 0)
        };
        result.outcome.warnings = warnings;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_never_leaves_its_folder() {
        assert!(stays_inside("a/b c/é.txt"));
        for bad in ["", "/etc/x", "../x", "a/../x", "a//b", "a\\b", "a/", "./a"] {
            assert!(!stays_inside(bad), "{bad}");
        }
    }

    #[test]
    fn what_is_in_the_folder_stays_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        std::fs::create_dir_all(from.join("sub")).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("a"), "theirs").unwrap();
        std::fs::write(from.join("sub/b"), "b").unwrap();
        std::fs::write(to.join("a"), "mine").unwrap();
        settle(&from, &to).unwrap();
        assert_eq!(std::fs::read_to_string(to.join("a")).unwrap(), "mine");
        assert_eq!(std::fs::read_to_string(to.join("sub/b")).unwrap(), "b");
        assert!(!from.exists());
    }
}
