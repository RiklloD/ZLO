//! Antigravity terminal sessions: `agy`'s own conversation logs
//! (`~/.gemini/antigravity-cli/conversations/<conversation id>.db`), folded
//! into the Antigravity driver's journal for the session key (the
//! conversation id itself), with the id saved as the thread's agent
//! session and the folder the session ran in recorded, so its turns run
//! there. The driver runs agy under its own profile, which does not hold
//! the terminal's conversation: the first turn's `session/resume` fails
//! and the driver starts a fresh session with a recap of the journal.
//!
//! A log is SQLite, read read-only through the system `sqlite3`
//! ([`crate::antigravity::sqlite`]); without the tool nothing is imported.
//! Its record (`trajectory_metadata_blob`) names the session and its
//! folders ([`crate::antigravity::ownership`]). Each step is a protobuf
//! (`CortexStep`): its type in field 1, its creation time in field 5.1,
//! a user prompt's text in field 19.2 (`USER_INPUT`), a model reply's in
//! field 20.8, else 20.1 (`PLANNER_RESPONSE`). Tool steps are left in the
//! log.
//!
//! The checkpoint is a step index, not a byte offset: the ledger keeps the
//! index after the last step folded and a digest of the step before it, so
//! a log whose steps were rewritten (compacted, replaced) is folded again
//! from the start into a new generation, keeping what the journal holds.
//! Journal lines carry `"import": {"g", "e"}` like the Codex copy (`e` is
//! the step index after the message), so an append interrupted before the
//! ledger moved is not written twice. A reply still being written (the
//! log's last step, not done) is left for the next run.

use std::path::{Path, PathBuf};

use ironclaw_orchestrator::runtime::HistoryRole;
use sha2::{Digest, Sha256};

use super::codex::{Cursor, Dedupe, close_torn_line, held, write_batch};
use super::*;
use crate::antigravity::{cwd_file_in, ownership, session_file_in, sqlite, transcript_in};
use crate::codex::import::Folded;

/// `CORTEX_STEP_TYPE_USER_INPUT` and `_PLANNER_RESPONSE`.
const USER_INPUT_STEP: i64 = 14;
const PLANNER_RESPONSE_STEP: i64 = 15;
/// `CORTEX_STEP_STATUS_DONE`.
const DONE_STEP_STATUS: i64 = 3;
/// A step's payload is read up to this many bytes (a prompt or reply
/// longer than that is cut, not dropped).
const STEP_PAYLOAD_CAP: usize = 256 * 1024;
/// Step rows read per query.
const STEP_ROWS: usize = 64;
/// Bytes of the step before a checkpoint that its digest covers.
const CHECKPOINT_BYTES: usize = 4096;

/// What one batch of a log said.
#[derive(Debug, Default)]
struct AgyScan {
    messages: Vec<Folded>,
    first_prompt: Option<String>,
    started_at: Option<Millis>,
    last_at: Option<Millis>,
    last_user_at: Option<Millis>,
    /// The step index after the last step this batch covers.
    end: u64,
    eof: bool,
    /// Bytes of output read, charged to the run's budget.
    read: u64,
}

impl SessionImporter {
    pub(super) async fn antigravity_candidates(&self) -> Vec<Candidate> {
        let mut out = Vec::new();
        if sqlite::tool().is_none() {
            return out; // no sqlite3: the logs cannot be read
        }
        for (path, file) in
            files::regular_files(&self.paths.antigravity_conversations, self.limits.files).await
        {
            if let Some(c) = agy_candidate(path, file).await {
                out.push(c);
            }
        }
        out
    }

    /// Agent session ids of this app's own Antigravity threads: saved ids
    /// whose key is not the id itself (imports key by the id).
    pub(super) async fn antigravity_session_ids(&self) -> HashSet<String> {
        let mut out = HashSet::new();
        let dir = self.paths.antigravity_state.join("sessions");
        for (path, _) in files::regular_files(&dir, self.limits.files).await {
            if path.extension().is_some() {
                continue; // a folder record, not a session id
            }
            let key = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if let Ok(id) = tokio::fs::read_to_string(&path).await {
                let id = id.trim();
                if !id.is_empty() && id != key {
                    out.insert(id.to_string());
                }
            }
        }
        out
    }

    /// The folder a log's record names first, `Ok(None)` without one.
    pub(super) async fn antigravity_cwd(
        &self,
        c: &Candidate,
    ) -> Result<Option<PathBuf>, ImportError> {
        self.open(c).await?;
        let record = ownership::session_record(&c.path).await?;
        Ok(record.and_then(|r| {
            if r.session_id.as_deref().is_some_and(|id| id != c.native_id) {
                return None;
            }
            r.workspaces
                .iter()
                .find_map(|uri| ownership::file_uri_path(uri))
        }))
    }

    /// The app an Antigravity session ran in: T3 Code under its folder,
    /// else the terminal.
    pub(super) fn antigravity_app(&self, cwd: Option<&Path>) -> ImportedApp {
        if cwd.is_some_and(|d| d.starts_with(&self.paths.t3_home)) {
            ImportedApp::T3Code
        } else {
            ImportedApp::Terminal
        }
    }

    /// The digest of the step before `offset` ("" at the start): the
    /// checkpoint's proof that the log still holds what was folded.
    pub(super) async fn antigravity_checkpoint(
        &self,
        c: &Candidate,
        offset: u64,
    ) -> Result<String, ImportError> {
        if offset == 0 {
            return Ok(String::new());
        }
        self.open(c).await?;
        let sql = format!(
            "SELECT idx, step_type, hex(substr(step_payload, 1, {CHECKPOINT_BYTES})) FROM steps \
             WHERE idx < {offset} ORDER BY idx DESC LIMIT 1;"
        );
        let out = sqlite::query(&c.path, &sql).await?;
        Ok(files::hex(&Sha256::digest(out.trim().as_bytes())[..16]))
    }

    pub(super) async fn antigravity(
        &self,
        pass: &mut Pass<'_>,
        c: &Candidate,
        budget: &mut Budget,
    ) -> Result<(), ImportError> {
        let journal = transcript_in(&self.paths.antigravity_state, &c.native_id);
        match self.known(pass, c, budget).await? {
            Known::Done => Ok(()),
            Known::Grew(entry) => {
                let generation = entry.watermark.generation;
                let done = held(&journal).await?.ends.get(&generation).copied();
                let cursor = Cursor {
                    from: entry.watermark.offset,
                    generation,
                    dedupe: Dedupe::After(done),
                };
                let read = self.agy_batches(pass, c, &entry, cursor, budget).await?;
                if read > 0 {
                    pass.counts.updated += 1;
                } else {
                    pass.counts.unchanged += 1;
                }
                Ok(())
            }
            Known::Rewritten(entry) => {
                let cursor = Cursor {
                    from: 0,
                    generation: entry.watermark.generation + 1,
                    dedupe: Dedupe::Content(held(&journal).await?.keys),
                };
                self.agy_batches(pass, c, &entry, cursor, budget).await?;
                pass.counts.updated += 1;
                Ok(())
            }
            Known::New => self.agy_new(pass, c, &journal, budget).await,
        }
    }

    async fn agy_new(
        &self,
        pass: &mut Pass<'_>,
        c: &Candidate,
        journal: &Path,
        budget: &mut Budget,
    ) -> Result<(), ImportError> {
        if pass.own.contains(&c.native_id) || self.known_skip(c) {
            pass.counts.skipped += 1;
            return Ok(());
        }
        let cwd = self.antigravity_cwd(c).await?;
        let scan = self.agy_scan(c, 0).await?;
        budget.take(scan.read);
        if scan.first_prompt.is_none()
            || self.own_folder(cwd.as_deref())
            || !pass.allowed(cwd.as_deref())
        {
            self.remember_skip(c);
            pass.counts.skipped += 1;
            return Ok(());
        }
        let state = &self.paths.antigravity_state;
        let session = &c.native_id;
        // As for Codex: nothing is the app's until the ledger says so. The
        // copy is written whole, the session file names itself (never
        // mistaken for the app's own), the folder record is rewritten.
        let batch: Vec<&Folded> = scan.messages.iter().collect();
        write_batch(journal, &batch, 0, false).await?;
        self.step(Step::Transcript)?;
        let session_file = session_file_in(state, session);
        if !session_file.is_file() {
            files::write_private(&session_file, session.as_bytes()).await?;
        }
        self.step(Step::ThreadFile)?;
        if let Some(cwd) = &cwd {
            crate::workspace::record(&cwd_file_in(state, session), cwd).await?;
        }
        self.step(Step::Workspace)?;
        let facts = SessionFacts {
            title: scan.first_prompt.clone(),
            created: scan.started_at,
            last: scan.last_at,
            last_user: scan.last_user_at,
            end: scan.end,
            fingerprint: self.antigravity_checkpoint(c, scan.end).await?,
            messages: scan.messages.len() as u64,
            partial: !scan.eof,
            ..SessionFacts::default()
        };
        let app = self.antigravity_app(cwd.as_deref());
        let imported = self.record(pass, c, facts, app)?;
        pass.store
            .record_imported_thread(&pass.owner, &imported)
            .await?;
        pass.counts.imported += 1;
        if !scan.eof {
            let entry = ImportLedgerEntry {
                thread_id: imported.record.thread_id.clone(),
                watermark: imported.watermark.clone(),
                messages: imported.messages,
                thread_live: true,
                adopted: false,
                app: Some(app),
            };
            let cursor = Cursor {
                from: scan.end,
                generation: 0,
                dedupe: Dedupe::After(scan.messages.last().map(|f| f.end)),
            };
            self.agy_batches(pass, c, &entry, cursor, budget).await?;
        }
        Ok(())
    }

    /// Fold from step `from` in batches, write what `dedupe` keeps, and
    /// move the ledger after each batch. Returns how many messages the log
    /// added (written now, or by an interrupted earlier attempt).
    async fn agy_batches(
        &self,
        pass: &mut Pass<'_>,
        c: &Candidate,
        entry: &ImportLedgerEntry,
        cursor: Cursor,
        budget: &mut Budget,
    ) -> Result<u64, ImportError> {
        let Cursor {
            mut from,
            generation,
            mut dedupe,
        } = cursor;
        let journal = transcript_in(&self.paths.antigravity_state, &c.native_id);
        close_torn_line(&journal).await?;
        let mut read = 0u64;
        loop {
            let scan = self.agy_scan(c, from).await?;
            budget.take(scan.read);
            let keep: Vec<&Folded> = scan.messages.iter().filter(|f| dedupe.keep(f)).collect();
            if !keep.is_empty() {
                write_batch(&journal, &keep, generation, true).await?;
            }
            self.step(Step::Appended)?;
            let facts = SessionFacts {
                last: scan.last_at,
                last_user: scan.last_user_at,
                end: scan.end,
                fingerprint: self.antigravity_checkpoint(c, scan.end).await?,
                generation,
                messages: keep.len() as u64,
                partial: !scan.eof,
                ..SessionFacts::default()
            };
            self.advance(pass, c, entry, &facts).await?;
            read += scan.messages.len() as u64;
            from = scan.end;
            if scan.eof {
                break;
            }
            if budget.spent() {
                pass.counts.deferred += 1;
                break;
            }
        }
        Ok(read)
    }

    /// One batch of message steps from index `from`.
    async fn agy_scan(&self, c: &Candidate, from: u64) -> Result<AgyScan, ImportError> {
        self.open(c).await?;
        // The newest step's index tells a reply still being written (the
        // last step, not done) from one that ended unfinished.
        let sql = format!(
            "SELECT 'L', coalesce(max(idx), -1), 0, '' FROM steps; \
             SELECT 'S', idx, status, hex(substr(step_payload, 1, {STEP_PAYLOAD_CAP})) FROM steps \
             WHERE idx >= {from} AND step_type IN ({USER_INPUT_STEP}, {PLANNER_RESPONSE_STEP}) \
             ORDER BY idx LIMIT {STEP_ROWS};"
        );
        let out = sqlite::query(&c.path, &sql).await?;
        Ok(parse_scan(&out, from))
    }
}

/// `<id>.db` with a plain id; its WAL's size and time count as the log's,
/// since agy writes there first.
async fn agy_candidate(path: PathBuf, mut file: files::FileInfo) -> Option<Candidate> {
    if path.extension().is_none_or(|e| e != "db") {
        return None;
    }
    let id = path.file_stem()?.to_str()?;
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let wal = PathBuf::from(format!("{}-wal", path.display()));
    if let Ok(meta) = tokio::fs::symlink_metadata(&wal).await
        && meta.file_type().is_file()
        && let Ok(wal) = files::info_at(&wal)
    {
        file.size += wal.size;
        file.mtime_ms = file.mtime_ms.max(wal.mtime_ms);
    }
    Some(Candidate {
        native_id: id.to_string(),
        path,
        file,
    })
}

/// `sqlite3`'s rows for [`SessionImporter::agy_scan`], folded.
fn parse_scan(out: &str, from: u64) -> AgyScan {
    let mut scan = AgyScan {
        end: from,
        read: out.len() as u64,
        ..AgyScan::default()
    };
    let mut newest: i64 = -1;
    let mut rows = 0usize;
    for line in out.lines() {
        let mut cells = line.trim().split('|');
        let (Some(kind), Some(idx), Some(status), Some(hex)) =
            (cells.next(), cells.next(), cells.next(), cells.next())
        else {
            continue; // silent-ok: a row of another shape holds no step
        };
        let Ok(idx) = idx.parse::<i64>() else {
            continue; // silent-ok: as above
        };
        if kind == "L" {
            newest = idx;
            continue;
        }
        rows += 1;
        let Ok(idx) = u64::try_from(idx) else {
            continue; // silent-ok: agy numbers steps from 0
        };
        let status = status.parse::<i64>().unwrap_or(0); // silent-ok: an unknown status reads as not done
        if status != DONE_STEP_STATUS && i64::try_from(idx).is_ok_and(|i| i >= newest) {
            // Still being written: read it next time, whole.
            scan.eof = true;
            return scan;
        }
        scan.end = idx + 1;
        let Some(step) = unhex_step(hex) else {
            continue;
        };
        let Some((role, text, at)) = step_message(&step) else {
            continue;
        };
        let mut message = crate::journal::message(role, text, Vec::new());
        message.at = at;
        if role == HistoryRole::User {
            if scan.first_prompt.is_none() {
                scan.first_prompt = Some(message.text.clone());
                scan.started_at = at;
            }
            scan.last_user_at = at.or(scan.last_user_at);
        }
        scan.last_at = at.or(scan.last_at);
        scan.messages.push(Folded {
            message,
            end: idx + 1,
        });
    }
    scan.eof = rows < STEP_ROWS;
    scan
}

fn unhex_step(hex: &str) -> Option<Vec<u8>> {
    ownership::unhex(hex.trim()).filter(|b| !b.is_empty())
}

/// A user prompt's or model reply's role, text and time; `None` for an
/// empty one (a reply that only called tools).
fn step_message(step: &[u8]) -> Option<(HistoryRole, String, Option<Millis>)> {
    let fields = proto::fields(step);
    let step_type = proto::varint_field(&fields, 1)?;
    let at = proto::bytes_field(&fields, 5)
        .map(proto::fields)
        .and_then(|meta| proto::bytes_field(&meta, 1).map(proto::fields))
        .and_then(|ts| {
            // silent-ok: an out-of-range time reads as no time
            let secs = i64::try_from(proto::varint_field(&ts, 1)?).ok()?;
            let nanos = proto::varint_field(&ts, 2).unwrap_or(0) / 1_000_000;
            secs.checked_mul(1000)?
                .checked_add(i64::try_from(nanos).ok()?) // silent-ok: as above
        });
    // silent-ok: an out-of-range type is no message step
    let (role, text) = match i64::try_from(step_type).ok()? {
        USER_INPUT_STEP => {
            let input = proto::fields(proto::bytes_field(&fields, 19)?);
            (HistoryRole::User, proto::text_field(&input, 2)?)
        }
        PLANNER_RESPONSE_STEP => {
            let reply = proto::fields(proto::bytes_field(&fields, 20)?);
            let text = proto::text_field(&reply, 8).or_else(|| proto::text_field(&reply, 1))?;
            (HistoryRole::Assistant, text)
        }
        _ => return None,
    };
    Some((role, text, at))
}

/// Just enough protobuf to read a step: top-level fields of one message,
/// read leniently (a payload cut at [`STEP_PAYLOAD_CAP`] keeps the fields
/// before the cut).
mod proto {
    pub(super) enum Field<'a> {
        Varint(u64),
        Bytes(&'a [u8]),
    }

    fn varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *bytes.get(*at)?;
            *at += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    pub(super) fn fields(bytes: &[u8]) -> Vec<(u64, Field<'_>)> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let Some(key) = varint(bytes, &mut at) else {
                break;
            };
            let field = key >> 3;
            match key & 7 {
                0 => match varint(bytes, &mut at) {
                    Some(v) => out.push((field, Field::Varint(v))),
                    None => break,
                },
                1 => at = at.saturating_add(8),
                2 => {
                    let Some(len) = varint(bytes, &mut at).and_then(|l| usize::try_from(l).ok())
                    else {
                        break;
                    };
                    // A field the cut runs through keeps what is left.
                    let end = at.saturating_add(len).min(bytes.len());
                    out.push((field, Field::Bytes(&bytes[at..end])));
                    at = end;
                }
                5 => at = at.saturating_add(4),
                _ => break,
            }
        }
        out
    }

    pub(super) fn varint_field(fields: &[(u64, Field<'_>)], n: u64) -> Option<u64> {
        fields.iter().find_map(|(f, v)| match v {
            Field::Varint(v) if *f == n => Some(*v),
            _ => None,
        })
    }

    pub(super) fn bytes_field<'a>(fields: &[(u64, Field<'a>)], n: u64) -> Option<&'a [u8]> {
        fields.iter().find_map(|(f, v)| match v {
            Field::Bytes(b) if *f == n => Some(*b),
            _ => None,
        })
    }

    /// A non-empty UTF-8 string field (a cut one is decoded lossily).
    pub(super) fn text_field(fields: &[(u64, Field<'_>)], n: u64) -> Option<String> {
        let raw = bytes_field(fields, n)?;
        let text = String::from_utf8_lossy(raw).trim().to_string();
        (!text.is_empty()).then_some(text)
    }
}
