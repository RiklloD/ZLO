//! Jobs live inside one execution of the native driver. Dropping the driver
//! (Stop, gate suspension, unwind or shutdown) aborts its process future.
//! No handle or authority survives a restart, and no command is replayed.
use crate::{
    FirstPartyCapabilityError as Error, FirstPartyCapabilityRequest as Request,
    process_aliases::{HostWorkdirAlias, rewrite_local_host_output_aliases},
    process_output::{COMMAND_MAX_OUTPUT_SIZE, sanitize_preview_bytes},
};
use ironclaw_host_api::{
    dispatch::RuntimeDispatchErrorKind,
    ids::{RunId, UserId},
    mount::MountView,
    resource::ResourceScope,
};
use serde_json::{Value, json};
use std::sync::{Mutex, MutexGuard};
use std::{
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

tokio::task_local! {
    static SLOT: Mutex<Slot>;
    static PREVIEW: Arc<Mutex<Preview>>;
}

/// Wrap the driver future, never a global process table.
pub async fn with_shell_jobs<T>(future: impl Future<Output = T>) -> T {
    SLOT.scope(Mutex::new(Slot::default()), future).await
}

#[derive(Default)]
struct Slot {
    job: Option<Job>,
    timeout: Option<(RunId, u64, u64)>,
}

#[derive(Default)]
pub(crate) struct Preview {
    streams: [Vec<u8>; 2],
    aliases: Vec<HostWorkdirAlias>,
    capped: [bool; 2],
    last_read: String,
}

pub(crate) fn set_aliases(aliases: impl Iterator<Item = HostWorkdirAlias>) {
    // Other callers of the shared process port do not install a preview.
    if let Ok(preview) = PREVIEW.try_with(Arc::clone) {
        lock(&preview).aliases = aliases.collect();
    }
}

pub(crate) fn capture(chunk: &[u8], stderr: bool) {
    let Ok(preview) = PREVIEW.try_with(Arc::clone) else {
        return;
    };
    let mut p = lock(&preview);
    let stream = usize::from(stderr);
    if p.capped[stream] {
        return;
    }
    let available = COMMAND_MAX_OUTPUT_SIZE.saturating_sub(p.streams[stream].len());
    p.capped[stream] = available < chunk.len();
    p.streams[stream].extend_from_slice(&chunk[..available.min(chunk.len())]); // safety: chunk is raw bytes, bounded by its length
}

impl Preview {
    // Do not publish an incomplete line or a raw byte chunk. Apply the same
    // leak scan and workspace alias mapping as the final command preview.
    fn render(&self) -> String {
        let mut output = Vec::new();
        for bytes in &self.streams {
            let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
            if end > 0 && !output.is_empty() {
                output.extend_from_slice(b"\n\n--- stderr ---\n");
            }
            output.extend_from_slice(&bytes[..end]);
        }
        crate::process_output::truncate_output(&rewrite_local_host_output_aliases(
            &sanitize_preview_bytes(&output),
            &self.aliases,
        ))
    }
}

struct Job {
    id: uuid::Uuid,
    run: RunId,
    key: u64,
    timeout: u64,
    scope: ResourceScope,
    actor: Option<UserId>,
    mounts: Option<MountView>,
    started: Instant,
    preview: Arc<Mutex<Preview>>,
    result: watch::Receiver<Option<Value>>,
    cancel: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Job {
    fn owns(&self, r: &Request) -> bool {
        let mut scope = r.scope.clone();
        scope.invocation_id = self.scope.invocation_id;
        self.scope == scope
            && Some(self.run) == r.run_id
            && self.actor == r.authenticated_actor_user_id
            && self.mounts == r.mounts
    }
}

fn refused(reason: &str) -> Error {
    Error::with_safe_summary(RuntimeDispatchErrorKind::InputEncode, reason.to_owned())
}
fn unavailable() -> Error {
    refused("Shell job unavailable in this run. Check current state before starting a new command.")
}

fn fingerprint(r: &Request) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    r.input["command"].as_str().hash(&mut h);
    r.input["workdir"].as_str().hash(&mut h);
    h.finish()
}

pub(crate) async fn execute(
    r: &Request,
    timeout: u64,
    command: impl Future<Output = Result<(Value, Duration), Error>> + Send + 'static,
) -> Result<(Value, Duration), Error> {
    let run = r.run_id;
    let key = fingerprint(r);
    let background = r.input["background"] == true;
    let repeated = SLOT
        .try_with(|s| {
            let mut slot = lock(s);
            let blocked = slot.timeout.is_some_and(|(owner, last, secs)| {
                Some(owner) == run && key == last && timeout <= secs
            }) || slot.job.as_ref().is_some_and(|j| {
                j.owns(r)
                    && j.key == key
                    && timeout <= j.timeout
                    && j.result
                        .borrow()
                        .as_ref()
                        .is_some_and(|v| v["status"] == "timed_out")
            });
            if !blocked {
                slot.timeout = None;
            }
            blocked
        })
        .unwrap_or(false);
    if repeated {
        return Err(refused(
            "This command already timed out. Narrow the command or increase timeout within the shell limit.",
        ));
    }
    let preview = Arc::new(Mutex::new(Preview::default()));
    if !background {
        let result = PREVIEW.scope(preview.clone(), command).await;
        if let Err(error) = &result
            && error.kind() == Some(RuntimeDispatchErrorKind::Resource)
        {
            if let Some(run) = run
                && SLOT
                    .try_with(|s| lock(s).timeout = Some((run, key, timeout)))
                    .is_err()
            {
                tracing::trace!("standalone command without retry tracking");
            }
            let partial = lock(&preview).render();
            if !partial.is_empty() {
                return Err(Error::with_safe_summary(
                    RuntimeDispatchErrorKind::Resource,
                    format!(
                        "Shell timed out after {timeout}s. Narrow the command before retrying. Partial output: {}",
                        partial.chars().take(320).collect::<String>()
                    ),
                ));
            }
        }
        return result;
    }
    let run = run.ok_or_else(unavailable)?;
    if !r.runtime_credentials.is_empty() || !r.services.process.supports_background() {
        return Err(refused(
            "Background commands require a cancellable local process port without credentials.",
        ));
    }
    SLOT.try_with(|slot| {
        let mut slot = lock(slot);
        if slot
            .job
            .as_ref()
            .is_some_and(|job| !job.owns(r) || job.result.borrow().is_none())
        {
            return Err(refused(
                "One background command is active. Wait for it or cancel it first.",
            ));
        }
        let id = uuid::Uuid::new_v4();
        let (send, result) = watch::channel(None);
        let (cancel, mut stop) = watch::channel(false);
        let started = Instant::now();
        let live = preview.clone();
        let task = tokio::spawn(async move {
            let finished = tokio::select! {
                biased;
                outcome = PREVIEW.scope(live.clone(), command) => Some(outcome),
                _ = stop.changed() => None,
            };
            let mut value = match finished {
                Some(Ok((mut output, _))) => {
                    output["status"] = json!("completed");
                    output
                }
                Some(Err(error)) => {
                    let status = if error.kind() == Some(RuntimeDispatchErrorKind::Resource) {
                        "timed_out"
                    } else {
                        "failed"
                    };
                    json!({"status":status,"success":false,"output":lock(&live).render()})
                }
                None => json!({"status":"cancelled","success":false,"output":lock(&live).render()}),
            };
            value["elapsed_ms"] = json!(started.elapsed().as_millis());
            send.send_replace(Some(value));
        });
        slot.job = Some(Job {
            id,
            run,
            key,
            timeout,
            scope: r.scope.clone(),
            actor: r.authenticated_actor_user_id.clone(),
            mounts: r.mounts.clone(),
            started,
            preview,
            result,
            cancel,
            task,
        });
        // Charge the full requested ceiling at admission. Control calls do not spawn.
        let response = json!({"job_id":id.to_string(),"status":"running","elapsed_ms":0});
        Ok((response, Duration::from_secs(timeout)))
    })
    .map_err(|_| unavailable())?
}

pub(crate) async fn control(
    r: &Request,
    action: &str,
    timeout: u64,
) -> Result<(Value, Duration), Error> {
    let start = Instant::now();
    if !matches!(action, "read" | "status" | "wait" | "cancel")
        || !r.services.process.supports_background()
        || r.input["background"] == true
        || !r.runtime_credentials.is_empty()
    {
        return Err(refused("Use status, read, wait or cancel with job_id."));
    }
    let id = r.input["job_id"].as_str().ok_or_else(unavailable)?;
    let (mut result, started, preview, actual_id) = SLOT
        .try_with(|slot| {
            let slot = lock(slot);
            let job = slot
                .job
                .as_ref()
                .filter(|j| {
                    j.owns(r) && (j.id.to_string() == id || (id == "current" && action == "wait"))
                })
                .ok_or_else(unavailable)?;
            if action == "cancel" {
                job.cancel.send_replace(true);
            }
            Ok::<_, Error>((
                job.result.clone(),
                job.started,
                job.preview.clone(),
                job.id.to_string(),
            ))
        })
        .map_err(|_| unavailable())??;
    if matches!(action, "wait" | "cancel")
        && result.borrow().is_none()
        && let Ok(Err(_closed)) =
            tokio::time::timeout(Duration::from_secs(timeout), result.changed()).await
    {
        return Err(unavailable());
    }
    if result.has_changed().is_err() && result.borrow().is_none() {
        return Err(unavailable());
    }
    let mut value = result.borrow().clone().unwrap_or_else(|| {
        json!({"status":"running", "elapsed_ms":started.elapsed().as_millis(),
               "output":lock(&preview).render()})
    });
    value["job_id"] = json!(actual_id);
    if action == "status" {
        value["output"] = Value::Null;
    } else if let Some(text) = value["output"].as_str() {
        let offset = r.input["offset"].as_u64().unwrap_or(0) as usize;
        // Final output groups stdout and stderr and may replace a large
        // middle with a saved reference. Never silently skip a changed prefix.
        let mut preview = lock(&preview);
        let reset =
            offset > 0 && !preview.last_read.is_empty() && !text.starts_with(&preview.last_read);
        let offset = if reset { 0 } else { offset };
        let part = text
            .get(offset..)
            .ok_or_else(|| refused("Invalid output offset. Read again from zero."))?
            .to_owned();
        preview.last_read = text.to_owned();
        value["next_offset"] = json!(text.len());
        if reset {
            value["offset_reset"] = json!(true);
        }
        value["output"] = json!(part);
    }
    Ok((value, start.elapsed()))
}
