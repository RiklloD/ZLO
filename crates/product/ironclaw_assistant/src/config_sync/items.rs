//! What the itemized domains (`skills`, `memory`) share: how a page is cut
//! and how items are hashed, so both ends agree on "the same".

use std::collections::BTreeMap;

use base64::Engine as _;
use ironclaw_product_contracts::config_sync::{
    ConfigSyncDomain, ConfigSyncItem, ConfigSyncItemFile, ConfigSyncItemPart, ItemizedDomainPayload,
};
use sha2::{Digest as _, Sha256};

use super::{ConfigSyncError, hex_lower};

/// What one page may weigh once encoded (keys, hashes, base64 content and
/// their JSON), leaving room for the snapshot and apply envelopes under the
/// snapshot limit.
pub const PAGE_ENCODED_BYTES: usize = 3 * 1024 * 1024;
/// An item larger than this (before base64) is not carried at all: alone
/// in a page it still fits.
pub const ITEM_CONTENT_BYTES: usize = 2 * 1024 * 1024;
/// Lines a page carries about what it left out; the rest are counted.
pub const PAGE_NOTES: usize = 60;
/// Items listed in one page, with or without content.
pub const PAGE_ITEMS: usize = 2_000;
/// A skill larger than [`ITEM_CONTENT_BYTES`] travels in parts, one page
/// each, when both ends can ([`PageRequest::parts`]); one larger than this
/// is not carried at all.
pub const PARTED_ITEM_BYTES: usize = 256 * 1024 * 1024;
/// What one part may hold before base64: its bytes, plus each file's path
/// as JSON and a little for its fields. Base64 makes that at most 4/3,
/// well under [`PAGE_ENCODED_BYTES`].
pub const PART_CONTENT_BYTES: usize = 2 * 1024 * 1024;
/// Most parts one item is cut into.
pub const MAX_PARTS: u32 = 1_024;
/// A file is not cut so that a piece of it smaller than this ends a part:
/// it starts the next one instead.
const MIN_PIECE_BYTES: usize = 64 * 1024;
/// What a piece costs in a part besides its path and bytes.
const PIECE_FIELDS_BYTES: usize = 48;
/// Between an item's key and a part number in a page cursor: below every
/// character a key is made of, so the cursor sorts after the key and
/// before any later key.
const PART_CURSOR: char = '\u{1}';
/// After [`PART_CURSOR`]: the item's last part went, the page goes on
/// after it. Sorts after every part number.
const PARTS_DONE: &str = "~";

/// Stands where an item's digest would be when the sender no longer holds
/// it (skills): no content comes with it, and its `base` is the digest of
/// what was removed. A backend that predates it sees an item it is not
/// given and leaves it.
pub const REMOVED: &str = "removed";

/// An item's files: path inside the item, and bytes.
pub type Files = Vec<(String, Vec<u8>)>;

/// How one export call cuts its page.
#[derive(Debug, Clone, Default)]
pub struct PageRequest {
    pub index_only: bool,
    pub have: BTreeMap<String, String>,
    pub after: Option<String>,
    /// `have` says nothing about keys after this one: the page ends here.
    pub until: Option<String>,
    /// The installation the page is for.
    pub peer: Option<String>,
    /// An item too large for one page may be cut into parts.
    pub parts: bool,
}

/// The item and part a cursor resumes from, when it points inside an item
/// sent in parts. A cursor past an item's last part ([`PARTS_DONE`]), like
/// a plain key, resumes after it.
fn resumes_part(after: &str) -> Option<(&str, u32)> {
    let (key, part) = after.split_once(PART_CURSOR)?;
    let index = part.parse::<u32>().ok()?;
    Some((key, index.saturating_add(1)))
}

/// The cursor after part `index` of `key`.
pub fn part_cursor(key: &str, index: u32) -> String {
    format!("{key}{PART_CURSOR}{index:06}")
}

/// The cursor after the last part of `key`.
fn parts_done(key: &str) -> String {
    format!("{key}{PART_CURSOR}{PARTS_DONE}")
}

/// A stretch of one file in a part: `files[file]`, bytes `start..end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Piece {
    file: usize,
    start: usize,
    end: usize,
}

/// How an item's files are cut into parts: by path, each part filled up to
/// [`PART_CONTENT_BYTES`], a file too large for the room left cut into
/// pieces. The same files always cut the same way, so each page can cut
/// again and send the part it is at. `None`: a path alone does not fit a
/// part.
fn plan_parts(files: &[(String, Vec<u8>)]) -> Option<Vec<Vec<Piece>>> {
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by(|a, b| files[*a].0.cmp(&files[*b].0));
    let mut parts = Vec::new();
    let mut part: Vec<Piece> = Vec::new();
    let mut room = PART_CONTENT_BYTES;
    for file in order {
        let (path, bytes) = &files[file];
        let fixed = serde_json::to_string(path).map_or(6 * path.len() + 2, |s| s.len())
            + PIECE_FIELDS_BYTES;
        if fixed > PART_CONTENT_BYTES / 2 {
            return None;
        }
        let mut start = 0usize;
        loop {
            let left = bytes.len() - start;
            let space = room.saturating_sub(fixed);
            if !part.is_empty() && (room < fixed || space < left.min(MIN_PIECE_BYTES)) {
                parts.push(std::mem::take(&mut part));
                room = PART_CONTENT_BYTES;
                continue;
            }
            let take = left.min(space);
            part.push(Piece {
                file,
                start,
                end: start + take,
            });
            room -= fixed + take;
            start += take;
            if start >= bytes.len() {
                break;
            }
        }
    }
    if !part.is_empty() || parts.is_empty() {
        parts.push(part);
    }
    Some(parts)
}

/// One part's files, as sent: a piece that is not a whole file says where
/// it starts.
fn encode_part(files: &[(String, Vec<u8>)], pieces: &[Piece]) -> Vec<ConfigSyncItemFile> {
    pieces
        .iter()
        .map(|piece| {
            let (path, bytes) = &files[piece.file];
            let whole = piece.start == 0 && piece.end == bytes.len();
            ConfigSyncItemFile {
                path: path.clone(),
                data_b64: base64::engine::general_purpose::STANDARD
                    .encode(&bytes[piece.start..piece.end]),
                offset: (!whole).then_some(piece.start as u64),
            }
        })
        .collect()
}

/// An item arriving in parts, joined as they come, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Joining {
    /// The whole item's digest, which every part carries.
    pub hash: String,
    pub count: u32,
    /// The part expected next.
    pub next: u32,
    files: Vec<(String, Vec<u8>)>,
    at: BTreeMap<String, usize>,
    /// Bytes joined so far.
    pub bytes: usize,
}

/// What a part did to an item arriving in parts.
#[derive(Debug, PartialEq, Eq)]
pub enum Joined {
    /// More parts are to come.
    Pending,
    /// A part already joined (two carriers at once, or a pass resumed).
    Again,
    /// That was the last part: the whole item.
    Whole(Files),
}

impl Joining {
    /// Starts an item from its first part.
    pub fn new(item: &ConfigSyncItem, part: ConfigSyncItemPart) -> Self {
        Self {
            hash: item.hash.clone(),
            count: part.count,
            next: 0,
            files: Vec::new(),
            at: BTreeMap::new(),
            bytes: 0,
        }
    }

    /// Whether `item`'s part belongs to this item (same digest, same cut).
    pub fn same_item(&self, item: &ConfigSyncItem, part: ConfigSyncItemPart) -> bool {
        self.hash == item.hash && self.count == part.count
    }

    /// Joins one part. An error says why the item cannot be joined: it is
    /// then dropped, and sent again whole next time.
    pub fn add(
        &mut self,
        item: &ConfigSyncItem,
        part: ConfigSyncItemPart,
    ) -> Result<Joined, String> {
        if !self.same_item(item, part) {
            return Err("its parts were from different versions".into());
        }
        if part.index < self.next {
            return Ok(Joined::Again);
        }
        if part.index > self.next {
            return Err(format!(
                "part {} of {} came before part {}",
                part.index + 1,
                part.count,
                self.next + 1
            ));
        }
        for file in item.files.as_deref().unwrap_or_default() {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&file.data_b64)
                .map_err(|error| format!("a part is not valid base64: {error}"))?;
            self.bytes += bytes.len();
            if self.bytes > PARTED_ITEM_BYTES {
                return Err(format!(
                    "it is larger than {} MiB",
                    PARTED_ITEM_BYTES / (1024 * 1024)
                ));
            }
            let offset = file.offset.unwrap_or(0);
            match self.at.get(&file.path) {
                Some(&at) if self.files[at].1.len() as u64 == offset => {
                    self.files[at].1.extend_from_slice(&bytes);
                }
                None if offset == 0 => {
                    self.at.insert(file.path.clone(), self.files.len());
                    self.files.push((file.path.clone(), bytes));
                }
                _ => {
                    return Err(format!("the pieces of `{}` did not line up", file.path));
                }
            }
        }
        self.next += 1;
        if self.next < self.count {
            return Ok(Joined::Pending);
        }
        let files = std::mem::take(&mut self.files);
        if files_hash(&files) != self.hash {
            return Err("its parts did not join into the skill that was sent".into());
        }
        Ok(Joined::Whole(files))
    }
}

/// A file name under which a key, a certificate bundle, a cluster sign-in
/// or a program's environment is conventionally kept. Judged on the
/// lowercased name. A template (`.env.example`) is an ordinary file.
pub fn key_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let (stem, extensions) = lower.split_once('.').unwrap_or((lower.as_str(), ""));
    const STEMS: [&str; 6] = [
        "id_rsa",
        "id_dsa",
        "id_ecdsa",
        "kubeconfig",
        "netrc",
        "npmrc",
    ];
    const EXTENSIONS: [&str; 16] = [
        "pem", "key", "p12", "pfx", "jks", "keystore", "kdbx", "ppk", "gpg", "asc", "der", "p8",
        "netrc", "npmrc", "pypirc", "env",
    ];
    const TEMPLATES: [&str; 5] = ["example", "sample", "template", "dist", "md"];
    if extensions
        .rsplit('.')
        .next()
        .is_some_and(|last| TEMPLATES.contains(&last))
    {
        return false;
    }
    STEMS.contains(&stem)
        || stem.starts_with("id_ed25519")
        || extensions.split('.').any(|ext| EXTENSIONS.contains(&ext))
}

/// The value written after a field name at `from`: past an optional
/// closing quote, a `:` or `=`, and an optional opening quote, up to the
/// next quote, whitespace or line end.
fn value_after(bytes: &[u8], from: usize) -> &[u8] {
    let rest = bytes.get(from..).unwrap_or_default();
    let skip = |rest: &[u8], what: &[u8]| -> usize {
        rest.iter().take_while(|b| what.contains(b)).count()
    };
    let mut at = skip(rest, b"\"' \t");
    if !rest.get(at).is_some_and(|b| matches!(b, b':' | b'=')) {
        return &[];
    }
    at += 1;
    at += skip(&rest[at..], b" \t");
    at += skip(&rest[at..], b"\"'");
    let len = rest[at..]
        .iter()
        .take_while(|b| !matches!(b, b'"' | b'\'' | b' ' | b'\t' | b'\r' | b'\n' | b','))
        .count();
    &rest[at..at + len]
}

/// A value that is a real secret rather than a placeholder in an example:
/// long, and made only of the characters keys and tokens are made of.
fn looks_real(value: &[u8]) -> bool {
    const PLACEHOLDERS: [&[u8]; 5] = [
        b"your",
        b"example",
        b"placeholder",
        b"redacted",
        b"changeme",
    ];
    value.len() >= 20
        && value
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+/=:~".contains(b))
        && !value
            .windows(3)
            .any(|w| w == b"..." || w.eq_ignore_ascii_case(b"xxx"))
        && !PLACEHOLDERS.iter().any(|word| {
            value
                .windows(word.len())
                .any(|w| w.eq_ignore_ascii_case(word))
        })
}

/// Whether what follows a key block's header line is a key's body: after
/// any blank lines and `Name: value` lines (an encrypted key has
/// `Proc-Type` and `DEK-Info`), a full line of base64. A heading rule, a
/// sentence or a short hash after a quoted header is not one.
fn key_body_follows(after: &[u8]) -> bool {
    let stretch = after.get(..after.len().min(2048)).unwrap_or_default();
    // A key inside JSON has its line ends written out as `\n`.
    let text = String::from_utf8_lossy(stretch).replace("\\n", "\n");
    for line in text.lines().skip(1).map(str::trim) {
        if line.is_empty() {
            continue;
        }
        let header = line
            .split_once(": ")
            .is_some_and(|(name, _)| name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
        if header {
            continue;
        }
        let base64 = line
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b));
        let letters = line.bytes().filter(u8::is_ascii_alphanumeric).count();
        return base64 && line.len() >= 60 && letters >= 40;
    }
    false
}

/// Where each occurrence of `mark` in `bytes` ends.
fn found<'a>(bytes: &'a [u8], mark: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    bytes
        .windows(mark.len())
        .enumerate()
        .filter(move |(_, window)| *window == mark)
        .map(move |(at, _)| at + mark.len())
}

/// Bytes that hold a secret in one of the forms tools write them: a
/// private key block with a body, or a sign-in field (a cluster's, a
/// cloud's, a stored token, a provider key in an environment file) with a
/// real value. A document that only names such a field, or shows a
/// placeholder, is an ordinary file.
pub fn secret_bytes(bytes: &[u8]) -> bool {
    const BLOCK: &[u8] = b"PRIVATE KEY-----";
    const FIELDS: [&[u8]; 12] = [
        b"client-key-data",
        b"aws_secret_access_key",
        b"access_token",
        b"refresh_token",
        b"accessToken",
        b"refreshToken",
        b"client_secret",
        b"private_key",
        b"API_KEY",
        b"_TOKEN",
        b"_SECRET",
        b"api_key",
    ];
    let block =
        found(bytes, BLOCK).any(|after| key_body_follows(bytes.get(after..).unwrap_or_default()));
    block
        || FIELDS
            .iter()
            .any(|field| found(bytes, field).any(|after| looks_real(value_after(bytes, after))))
}

/// `sha256:<hex>` of bytes.
pub fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex_lower(&Sha256::digest(bytes)))
}

/// A bundle's digest: its files by path, each by content.
pub fn files_hash(files: &[(String, Vec<u8>)]) -> String {
    let mut sorted: Vec<&(String, Vec<u8>)> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (path, bytes) in sorted {
        hasher.update(path.as_bytes());
        hasher.update([0]);
        hasher.update(Sha256::digest(bytes));
    }
    format!("sha256:{}", hex_lower(&hasher.finalize()))
}

/// [`domain_hash`] of a domain that also has something to say about what
/// it left out. The notes are part of the digest, so the two sides differ
/// while there is something to tell and a pass is made that tells it.
pub fn domain_hash_with_notes(items: &BTreeMap<String, String>, notes: &[String]) -> String {
    if notes.is_empty() {
        return domain_hash(items);
    }
    let mut hasher = Sha256::new();
    hasher.update(domain_hash(items).as_bytes());
    for note in notes {
        hasher.update([0]);
        hasher.update(note.as_bytes());
    }
    format!("sha256:{}", hex_lower(&hasher.finalize()))
}

/// The domain's digest: every item's key and hash, in key order.
pub fn domain_hash(items: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    for (key, hash) in items {
        hasher.update(key.as_bytes());
        hasher.update([0]);
        hasher.update(hash.as_bytes());
        hasher.update([0]);
    }
    format!("sha256:{}", hex_lower(&hasher.finalize()))
}

pub fn encode(files: Vec<(String, Vec<u8>)>) -> Vec<ConfigSyncItemFile> {
    files
        .into_iter()
        .map(|(path, bytes)| ConfigSyncItemFile {
            path,
            data_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
            offset: None,
        })
        .collect()
}

pub fn decode(
    domain: ConfigSyncDomain,
    item: &ConfigSyncItem,
) -> Result<Option<Files>, ConfigSyncError> {
    let Some(files) = &item.files else {
        return Ok(None);
    };
    files
        .iter()
        .map(|file| {
            base64::engine::general_purpose::STANDARD
                .decode(&file.data_b64)
                .map(|bytes| (file.path.clone(), bytes))
                .map_err(|error| {
                    ConfigSyncError::validation(
                        format!("{domain}.items"),
                        format!("item `{}` is not valid base64: {error}", item.key),
                    )
                })
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

/// Shared payload checks: bounded, decodable.
pub fn validate(
    domain: ConfigSyncDomain,
    page: &ItemizedDomainPayload,
) -> Result<(), ConfigSyncError> {
    if page.items.len() > PAGE_ITEMS {
        return Err(ConfigSyncError::validation(
            format!("{domain}.items"),
            format!("more than {PAGE_ITEMS} items in one page"),
        ));
    }
    // In key order, each once: a page is cut that way, and a key twice
    // would be judged twice against one reading of what is held.
    if page.items.windows(2).any(|pair| pair[0].key >= pair[1].key) {
        return Err(ConfigSyncError::validation(
            format!("{domain}.items"),
            "items are not in key order, or a key appears twice",
        ));
    }
    // Parts are a skills page's alone, one per page, and a part that is not
    // an item's last ends its page (the next page continues it).
    let mut parted = 0usize;
    for (at, item) in page.items.iter().enumerate() {
        let Some(part) = item.part else {
            if item
                .files
                .iter()
                .flatten()
                .any(|file| file.offset.is_some())
            {
                return Err(ConfigSyncError::validation(
                    format!("{domain}.items"),
                    format!(
                        "item `{}` has a piece of a file but is not a part",
                        item.key
                    ),
                ));
            }
            continue;
        };
        let field = format!("{domain}.items");
        if domain != ConfigSyncDomain::Skills {
            return Err(ConfigSyncError::validation(
                field,
                "only skills travel in parts",
            ));
        }
        parted += 1;
        if parted > 1 {
            return Err(ConfigSyncError::validation(
                field,
                "more than one part in one page",
            ));
        }
        if part.count < 2 || part.count > MAX_PARTS || part.index >= part.count {
            return Err(ConfigSyncError::validation(
                field,
                format!(
                    "item `{}` has part {} of {}",
                    item.key, part.index, part.count
                ),
            ));
        }
        if item.files.is_none() {
            return Err(ConfigSyncError::validation(
                field,
                format!("part of item `{}` has no content", item.key),
            ));
        }
        if part.index + 1 < part.count && at + 1 != page.items.len() {
            return Err(ConfigSyncError::validation(
                field,
                "a part that is not its item's last must end its page",
            ));
        }
    }
    if page.not_carried.len() > PAGE_NOTES + 2 {
        return Err(ConfigSyncError::validation(
            format!("{domain}.not_carried"),
            format!("more than {PAGE_NOTES} notes in one page"),
        ));
    }
    for item in &page.items {
        if let Some(files) = decode(domain, item)? {
            let bytes: usize = files.iter().map(|(_, b)| b.len()).sum();
            if bytes > ITEM_CONTENT_BYTES {
                return Err(ConfigSyncError::validation(
                    format!("{domain}.items"),
                    format!(
                        "item `{}` is larger than {ITEM_CONTENT_BYTES} bytes",
                        item.key
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Cuts a page from a domain's items (key to hash, all of them) under
/// `request`. `load` reads one item's files; an item it cannot give a
/// content for (`None`: gone meanwhile) is left out.
pub async fn page<F, Fut>(
    all: &BTreeMap<String, String>,
    request: &PageRequest,
    mut load: F,
) -> Result<ItemizedDomainPayload, ConfigSyncError>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<Files>, ConfigSyncError>>,
{
    let mut out = ItemizedDomainPayload {
        hash: domain_hash(all),
        items: Vec::new(),
        next: None,
        not_carried: Vec::new(),
    };
    // The page's weight as it will be sent: each item is measured in its
    // JSON form, so a key the encoding inflates counts for what it costs.
    let mut weight = 0usize;
    let mut unsaid = 0usize;
    let mut say = |out: &mut ItemizedDomainPayload, weight: &mut usize, line: String| {
        if out.not_carried.len() < PAGE_NOTES {
            *weight += 2 * line.len() + 4;
            out.not_carried.push(line);
        } else {
            unsaid += 1;
        }
    };
    let sent =
        |item: &ConfigSyncItem| serde_json::to_vec(item).map_or(usize::MAX / 2, |b| b.len() + 1);
    // The last key dealt with, carried or not: where the next page starts.
    let mut consumed: Option<String> = None;
    // The page goes on with an item sent in parts: from this part.
    let resume = request.after.as_deref().and_then(resumes_part);
    for (key, hash) in all {
        let resuming = resume.and_then(|(at, index)| (at == key.as_str()).then_some(index));
        if resuming.is_none() && request.after.as_ref().is_some_and(|after| key <= after) {
            continue;
        }
        // What `next` says once this item is dealt with: past its parts
        // when the page began inside them, so the cursor still advances.
        let past = if resuming.is_some() {
            parts_done(key)
        } else {
            key.clone()
        };
        if let Some(until) = &request.until
            && key > until
        {
            out.next = Some(until.clone());
            break;
        }
        let mut item = ConfigSyncItem {
            key: key.clone(),
            hash: hash.clone(),
            files: None,
            base: None,
            stamp: None,
            part: None,
        };
        if out.items.len() >= PAGE_ITEMS || weight + sent(&item) > PAGE_ENCODED_BYTES {
            out.next = consumed.clone();
            break;
        }
        let named_only =
            request.index_only || hash == REMOVED || request.have.get(key) == Some(hash);
        if resuming.is_some() || !named_only {
            let Some(files) = load(key.clone()).await? else {
                // Gone or changed since it was listed: said, so the pass
                // is not taken for a clean one.
                say(
                    &mut out,
                    &mut weight,
                    format!("{key} (changed while syncing)"),
                );
                consumed = Some(past.clone());
                continue;
            };
            let bytes: usize = files.iter().map(|(_, b)| b.len()).sum();
            if bytes > ITEM_CONTENT_BYTES && request.parts && bytes <= PARTED_ITEM_BYTES {
                // In parts, one page each: it starts a page of its own.
                if !out.items.is_empty() {
                    out.next = consumed.clone();
                    break;
                }
                let from = resuming.unwrap_or(0);
                let plan = plan_parts(&files).filter(|plan| plan.len() as u64 <= MAX_PARTS as u64);
                // Each page cuts again: what it cuts must be what was
                // listed, or the parts would not join up.
                let changed = files_hash(&files) != *hash;
                let Some(plan) = plan.filter(|plan| !changed && (from as usize) < plan.len())
                else {
                    let line = if changed || resuming.is_some() {
                        format!("{key} (changed while syncing)")
                    } else {
                        format!("{key} (too large, {} KiB)", bytes.div_ceil(1024))
                    };
                    say(&mut out, &mut weight, line);
                    consumed = Some(parts_done(key));
                    continue;
                };
                let count = plan.len() as u32;
                item.part = Some(ConfigSyncItemPart { index: from, count });
                item.files = Some(encode_part(&files, &plan[from as usize]));
                if sent(&item) > PAGE_ENCODED_BYTES {
                    say(
                        &mut out,
                        &mut weight,
                        format!("{key} (too large once encoded)"),
                    );
                    consumed = Some(parts_done(key));
                    continue;
                }
                weight += sent(&item);
                out.items.push(item);
                if from + 1 < count {
                    out.next = Some(part_cursor(key, from));
                    break;
                }
                consumed = Some(parts_done(key));
                continue;
            }
            if bytes > ITEM_CONTENT_BYTES {
                let line = format!("{key} (too large, {} KiB)", bytes.div_ceil(1024));
                say(&mut out, &mut weight, line);
                consumed = Some(past.clone());
                continue;
            }
            item.files = Some(encode(files));
            let cost = sent(&item);
            // Alone it does not fit a request at all (its key and paths
            // inflate too far): said, and the page moves on past it.
            if cost > PAGE_ENCODED_BYTES {
                say(
                    &mut out,
                    &mut weight,
                    format!("{key} (too large once encoded)"),
                );
                consumed = Some(past.clone());
                continue;
            }
            // The first item of a page always goes: the notes ahead of it
            // are few and short, and a page must move the cursor on.
            if !out.items.is_empty() && weight + cost > PAGE_ENCODED_BYTES {
                out.next = consumed.clone();
                break;
            }
        }
        weight += sent(&item);
        consumed = Some(past.clone());
        out.items.push(item);
    }
    if unsaid > 0 {
        out.not_carried.push(format!("{unsaid} more items"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(keys: &[&str]) -> BTreeMap<String, String> {
        keys.iter()
            .map(|key| ((*key).to_string(), format!("h-{key}")))
            .collect()
    }

    async fn cut(all: &BTreeMap<String, String>, request: PageRequest) -> ItemizedDomainPayload {
        page(all, &request, |key| async move {
            Ok((key != "gone").then(|| vec![(String::new(), key.into_bytes())]))
        })
        .await
        .expect("page")
    }

    fn keys(page: &ItemizedDomainPayload) -> Vec<&str> {
        page.items.iter().map(|item| item.key.as_str()).collect()
    }

    #[tokio::test]
    async fn a_page_carries_content_only_for_what_the_receiver_lacks() {
        let all = index(&["a", "b", "c"]);
        let request = PageRequest {
            have: BTreeMap::from([("b".to_string(), "h-b".to_string())]),
            ..PageRequest::default()
        };
        let page = cut(&all, request).await;
        assert_eq!(keys(&page), ["a", "b", "c"]);
        assert!(page.items[0].files.is_some());
        assert!(page.items[1].files.is_none(), "the receiver holds b");
        assert!(page.items[2].files.is_some());
        assert_eq!(page.next, None);
    }

    #[tokio::test]
    async fn a_page_stops_where_the_receivers_index_window_ends_and_resumes_there() {
        let all = index(&["a", "b", "c", "d"]);
        let first = cut(
            &all,
            PageRequest {
                until: Some("b".to_string()),
                ..PageRequest::default()
            },
        )
        .await;
        assert_eq!(keys(&first), ["a", "b"]);
        assert_eq!(first.next.as_deref(), Some("b"));
        let rest = cut(
            &all,
            PageRequest {
                after: first.next,
                ..PageRequest::default()
            },
        )
        .await;
        assert_eq!(keys(&rest), ["c", "d"]);
        assert_eq!(rest.next, None);
        // A window that covers everything leaves no cursor behind.
        let whole = cut(
            &all,
            PageRequest {
                until: Some("z".to_string()),
                ..PageRequest::default()
            },
        )
        .await;
        assert_eq!(whole.next, None);
    }

    #[tokio::test]
    async fn an_index_lists_every_item_without_content() {
        let all = index(&["a", "b"]);
        let page = cut(
            &all,
            PageRequest {
                index_only: true,
                ..PageRequest::default()
            },
        )
        .await;
        assert!(page.items.iter().all(|item| item.files.is_none()));
        assert_eq!(page.hash, domain_hash(&all));
    }

    #[tokio::test]
    async fn an_item_that_went_away_is_named_and_long_keys_cut_the_page() {
        let all = index(&["a", "gone"]);
        let page = cut(&all, PageRequest::default()).await;
        assert_eq!(keys(&page), ["a"]);
        assert_eq!(page.not_carried, ["gone (changed while syncing)"]);

        // Two thousand items with long keys and a kilobyte each stay under
        // the item count and the content size, and would not fit a request.
        let many: BTreeMap<String, String> = (0..2_000)
            .map(|n| {
                (
                    format!("{n:05}-{}", "k".repeat(740)),
                    "sha256:h".to_string(),
                )
            })
            .collect();
        let first = super::page(&many, &PageRequest::default(), |_| async {
            Ok(Some(vec![(String::new(), vec![7u8; 1_048])]))
        })
        .await
        .expect("page");
        assert!(first.next.is_some(), "the page was cut");
        let encoded = serde_json::to_vec(&first).expect("json").len();
        assert!(encoded < 4 * 1024 * 1024 - 64 * 1024, "{encoded}");

        // Keys JSON inflates sixfold, and more notes than a page says.
        let odd: BTreeMap<String, String> = (0..1_000)
            .map(|n| {
                (
                    format!("{n:04}{}", "\u{1}".repeat(700)),
                    "sha256:h".to_string(),
                )
            })
            .collect();
        let page = super::page(&odd, &PageRequest::default(), |key| async move {
            Ok((!key.starts_with("00")).then(|| vec![(String::new(), vec![7u8; 64])]))
        })
        .await
        .expect("page");
        let encoded = serde_json::to_vec(&page).expect("json").len();
        assert!(encoded < 4 * 1024 * 1024 - 64 * 1024, "{encoded}");
        assert_eq!(page.not_carried.len(), PAGE_NOTES + 1);
        assert!(page.not_carried[PAGE_NOTES].ends_with("more items"));
        assert!(validate(ConfigSyncDomain::Memory, &page).is_ok());
    }

    #[tokio::test]
    async fn a_page_that_skips_its_first_items_still_moves_the_cursor_on() {
        // Two items go away, then two that each fill most of a page.
        let all = index(&["a-gone", "b-gone", "c", "d"]);
        let load = |key: String| async move {
            Ok((!key.ends_with("gone")).then(|| vec![(String::new(), vec![7u8; 1_500_000])]))
        };
        let first = super::page(&all, &PageRequest::default(), load)
            .await
            .expect("page");
        assert_eq!(keys(&first), ["c"]);
        assert_eq!(first.next.as_deref(), Some("c"));
        // And when nothing at all could be carried before the cut.
        let none: BTreeMap<String, String> = (0..PAGE_ITEMS + 5)
            .map(|n| (format!("{n:05}-gone"), "h".to_string()))
            .collect();
        let page = super::page(&none, &PageRequest::default(), load)
            .await
            .expect("page");
        assert!(page.items.is_empty());
        assert_eq!(page.next, None, "every key was dealt with");
    }

    #[test]
    fn a_secret_is_a_field_with_a_real_value_not_the_mention_of_one() {
        for secret in [
            "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtz\n",
            "users:\n- user:\n    client-key-data: LS0tLS1CRUdJTiBSU0EgUFJJVkFURSBLRVktLS0tLQ==\n",
            "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,2F1A9C0B7D3E4F5A6B7C8D9E0F1A2B3C\n\nMIIEpAIBAAKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0tRgeLezV6ffAt0gun\n",
            "{\"access_token\": \"ya29.a0AfH6SMBx7r3kQ9vT2uYp1LzWqE8\"}",
            "OPENAI_API_KEY=sk-proj-9f8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c\n",
            "export GITHUB_TOKEN='ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8'\n",
            "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYzQ9v8u7t6s5r4\n",
        ] {
            assert!(secret_bytes(secret.as_bytes()), "{secret}");
        }
        for ordinary in [
            "The response has an `access_token` and a `refresh_token`.",
            "{\"access_token\": \"<token>\"}",
            "{\"access_token\": \"YOUR_ACCESS_TOKEN_GOES_HERE_PLEASE\"}",
            "OPENAI_API_KEY=your-key-here\n",
            "OPENAI_API_KEY=\n",
            "Paste the block that starts with -----BEGIN PRIVATE KEY----- into the field.",
            "Paste the block that starts with -----BEGIN PRIVATE KEY-----\n\nNext section\n========================================================================\n",
            "It begins with -----BEGIN PRIVATE KEY-----\ncommit 3f2a9c0b7d3e4f5a6b7c8d9e0f1a2b3c4d5e6f70\n",
            "set API_KEY to the value from the dashboard",
        ] {
            assert!(!secret_bytes(ordinary.as_bytes()), "{ordinary}");
        }
        for (name, kept) in [
            (".env", true),
            ("prod.env", true),
            (".env.example", false),
            ("env.md", false),
            ("deploy.pem", true),
            ("id_ed25519", true),
            ("environment.md", false),
        ] {
            assert_eq!(key_file_name(name), kept, "{name}");
        }
    }

    /// Bytes that are not all alike, so a bad join shows.
    fn noise(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|n| (n as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3] ^ seed)
            .collect()
    }

    /// A skill of about 8 MiB: many small files and one file larger than a
    /// whole part.
    fn large_bundle() -> Files {
        let mut files = vec![("SKILL.md".to_string(), b"---\nname: big\n---\n".to_vec())];
        for n in 0..300 {
            files.push((format!("assets/icons/{n:03}.svg"), noise(4_000, n as u8)));
        }
        files.push(("assets/photo.webp".into(), noise(5 * 1024 * 1024 + 17, 7)));
        files.push(("assets/empty.txt".into(), Vec::new()));
        files.push(("references/guide.md".into(), noise(900 * 1024, 9)));
        files
    }

    /// Every page of `all` under `request`, following each page's cursor;
    /// `big` is the content of the item `big`.
    async fn every_page(
        all: &BTreeMap<String, String>,
        big: &Files,
        mut request: PageRequest,
    ) -> Vec<ItemizedDomainPayload> {
        let mut pages = Vec::new();
        loop {
            let page = page(all, &request, |key| {
                let big = big.clone();
                async move {
                    Ok(Some(if key == "big" {
                        big
                    } else {
                        vec![(String::new(), key.into_bytes())]
                    }))
                }
            })
            .await
            .expect("page");
            if let (Some(next), Some(after)) = (&page.next, &request.after) {
                assert!(next > after, "the cursor advances: {after:?} then {next:?}");
            }
            request.after = page.next.clone();
            pages.push(page);
            if request.after.is_none() {
                return pages;
            }
        }
    }

    #[tokio::test]
    async fn a_large_item_travels_in_parts_that_join_into_it() {
        let big = large_bundle();
        let mut all = index(&["a", "c"]);
        all.insert("big".into(), files_hash(&big));
        let request = PageRequest {
            parts: true,
            ..PageRequest::default()
        };
        let pages = every_page(&all, &big, request).await;
        let mut joining: Option<Joining> = None;
        let mut whole = None;
        let mut keys = Vec::new();
        for page in &pages {
            validate(ConfigSyncDomain::Skills, page).expect("a valid page");
            let sent = serde_json::to_vec(page).expect("json").len();
            assert!(sent <= PAGE_ENCODED_BYTES + 64 * 1024, "{sent}");
            for item in &page.items {
                keys.push(item.key.clone());
                let Some(part) = item.part else { continue };
                assert_eq!(item.hash, all["big"], "every part carries the whole digest");
                let into = joining.get_or_insert_with(|| Joining::new(item, part));
                match into.add(item, part).expect("joins") {
                    Joined::Whole(files) => whole = Some(files),
                    Joined::Pending => {}
                    Joined::Again => panic!("no part twice"),
                }
            }
        }
        let parts = keys.iter().filter(|key| *key == "big").count();
        assert!(parts >= 4, "{parts} parts");
        keys.dedup();
        assert_eq!(keys, ["a", "big", "c"], "the items after it still go");
        let mut whole = whole.expect("the last part arrived");
        let mut expected = big.clone();
        whole.sort();
        expected.sort();
        assert_eq!(whole, expected);
        // The large file went in pieces, each saying where it starts.
        let pieces = pages
            .iter()
            .flat_map(|page| &page.items)
            .flat_map(|item| item.files.iter().flatten())
            .filter(|file| file.path == "assets/photo.webp")
            .count();
        assert!(pieces >= 3, "{pieces}");
    }

    #[tokio::test]
    async fn without_parts_a_large_item_is_left_out_and_said() {
        let big = large_bundle();
        let mut all = index(&["a"]);
        all.insert("big".into(), files_hash(&big));
        let pages = every_page(&all, &big, PageRequest::default()).await;
        let items: Vec<&ConfigSyncItem> = pages.iter().flat_map(|page| &page.items).collect();
        assert_eq!(items.len(), 1);
        assert!(items.iter().all(|item| item.part.is_none()));
        assert!(pages[0].not_carried[0].starts_with("big (too large"));
    }

    #[tokio::test]
    async fn a_page_cut_inside_an_item_resumes_at_its_next_part() {
        let big = large_bundle();
        let mut all = index(&["a"]);
        all.insert("big".into(), files_hash(&big));
        let request = PageRequest {
            parts: true,
            ..PageRequest::default()
        };
        let first = every_page(&all, &big, request.clone()).await;
        // A later request from the second page's cursor cuts the same parts.
        let resumed = every_page(
            &all,
            &big,
            PageRequest {
                after: first[1].next.clone(),
                ..request
            },
        )
        .await;
        assert_eq!(resumed[..], first[2..]);
        // An item that changed under the pass is not resumed: its parts
        // would not join up.
        let changed = page(
            &all,
            &PageRequest {
                after: first[1].next.clone(),
                parts: true,
                ..PageRequest::default()
            },
            |_| async { Ok(Some(vec![("SKILL.md".to_string(), noise(3 << 20, 1))])) },
        )
        .await
        .expect("page");
        assert!(changed.items.is_empty());
        assert_eq!(changed.not_carried, ["big (changed while syncing)"]);
    }

    #[test]
    fn parts_join_only_in_order_whole_and_as_sent() {
        let files = large_bundle();
        let hash = files_hash(&files);
        let plan = plan_parts(&files).expect("plan");
        let count = plan.len() as u32;
        let part = |index: u32| {
            (
                ConfigSyncItem {
                    key: "big".into(),
                    hash: hash.clone(),
                    files: Some(encode_part(&files, &plan[index as usize])),
                    base: None,
                    stamp: None,
                    part: Some(ConfigSyncItemPart { index, count }),
                },
                ConfigSyncItemPart { index, count },
            )
        };
        // Out of order.
        let (first, at) = part(0);
        let mut joining = Joining::new(&first, at);
        assert_eq!(joining.add(&first, at), Ok(Joined::Pending));
        assert_eq!(joining.add(&first, at), Ok(Joined::Again));
        let (third, at3) = part(2);
        assert!(joining.add(&third, at3).is_err());
        // A part that was changed on the way: the join is refused at the end.
        let mut joining = Joining::new(&first, at);
        for index in 0..count {
            let (mut item, at) = part(index);
            if index == 1 {
                let files = item.files.as_mut().expect("files");
                files[0].data_b64 = base64::engine::general_purpose::STANDARD.encode(b"other");
            }
            let joined = joining.add(&item, at);
            if index + 1 < count {
                assert!(matches!(joined, Ok(Joined::Pending) | Err(_)), "{joined:?}");
                if joined.is_err() {
                    return;
                }
            } else {
                assert!(joined.is_err(), "a changed part never joins");
            }
        }
    }

    #[test]
    fn parts_are_for_skills_only_one_a_page_and_a_middle_part_ends_its_page() {
        let part = |key: &str, index: u32, count: u32| ConfigSyncItem {
            key: key.into(),
            hash: "h".into(),
            files: Some(Vec::new()),
            base: None,
            stamp: None,
            part: Some(ConfigSyncItemPart { index, count }),
        };
        let whole = |key: &str| ConfigSyncItem {
            part: None,
            ..part(key, 0, 2)
        };
        let page = |items: Vec<ConfigSyncItem>| ItemizedDomainPayload {
            hash: String::new(),
            items,
            next: None,
            not_carried: Vec::new(),
        };
        let skills = ConfigSyncDomain::Skills;
        assert!(validate(skills, &page(vec![whole("a"), part("b", 0, 2)])).is_ok());
        assert!(validate(skills, &page(vec![part("b", 1, 2), whole("c")])).is_ok());
        assert!(validate(ConfigSyncDomain::Memory, &page(vec![part("b", 0, 2)])).is_err());
        assert!(validate(skills, &page(vec![part("b", 0, 2), whole("c")])).is_err());
        assert!(validate(skills, &page(vec![part("b", 1, 2), part("c", 0, 2)])).is_err());
        assert!(validate(skills, &page(vec![part("b", 2, 2)])).is_err());
        assert!(validate(skills, &page(vec![part("b", 0, 1)])).is_err());
        let mut piece = whole("a");
        piece.files = Some(vec![ConfigSyncItemFile {
            path: "x".into(),
            data_b64: String::new(),
            offset: Some(4),
        }]);
        assert!(
            validate(skills, &page(vec![piece])).is_err(),
            "a piece outside a part"
        );
    }

    #[test]
    fn a_page_with_a_key_twice_or_out_of_order_is_refused() {
        let item = |key: &str| ConfigSyncItem {
            key: key.into(),
            hash: "h".into(),
            files: None,
            base: None,
            stamp: None,
            part: None,
        };
        let page = |keys: &[&str]| ItemizedDomainPayload {
            hash: String::new(),
            items: keys.iter().map(|key| item(key)).collect(),
            next: None,
            not_carried: Vec::new(),
        };
        assert!(validate(ConfigSyncDomain::Memory, &page(&["a", "b"])).is_ok());
        assert!(validate(ConfigSyncDomain::Memory, &page(&["a", "a"])).is_err());
        assert!(validate(ConfigSyncDomain::Memory, &page(&["b", "a"])).is_err());
    }
}
