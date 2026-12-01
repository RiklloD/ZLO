//! Pictures for the live view (the Hermes plugin's `live.capture_*` and
//! `stream._Producer`). The primary path is macOS's own window capture
//! (`screencapture -l <window>`), which reads one window even when it is
//! covered; when that fails, the agent's latest screenshot of that window is
//! shown instead (`snapshot`), never the whole desktop. Capture never talks
//! to the Open Computer Use server, so the model's element indices survive.
//!
//! One producer per (session, window, width) captures for every reader at
//! the fastest rate any of them asked for, and stops a second after the last
//! read. Each picture is fenced by the desktop lease: nothing is captured
//! while a person holds the desktop, and a picture taken across a takeover
//! (the epoch moved) is dropped.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat, imageops::FilterType};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::leftovers::Leftovers;
use crate::live::{Live, WatchedWindow, desk};
use crate::private_dir::{
    CAPTURE_DIR, PrivateDir, PrivateDirRemover, current_uid, is_capture_file_name,
    is_legacy_capture_file_name, new_capture_file_name,
};

pub(crate) const MAX_FPS: f64 = 10.0;
/// A producer with no reader for this long stops.
const PRODUCER_IDLE: Duration = Duration::from_secs(1);
/// macOS window capture is retried this long after it failed for a window.
const CAPTURE_RETRY: Duration = Duration::from_secs(10);
const SCREENCAPTURE_TIMEOUT: Duration = Duration::from_secs(4);
/// A reader waits this long for a picture newer than the one it has.
const LONG_POLL: Duration = Duration::from_millis(1000);
const MAX_PRODUCERS: usize = 6;
const JPEG_QUALITY: u8 = 72;
/// A capture file older than this at startup is a leftover of an earlier
/// process (a capture lives at most `SCREENCAPTURE_TIMEOUT` plus decoding).
const STALE_CAPTURE_AGE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    Window,
    Snapshot,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Snapshot => "snapshot",
        }
    }
}

#[derive(Debug)]
pub(crate) struct Shot {
    pub seq: u64,
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub method: Method,
    pub epoch: u64,
    pub at: Instant,
}

impl Shot {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "seq": self.seq,
            "mimeType": "image/jpeg",
            "data": base64::engine::general_purpose::STANDARD.encode(&self.jpeg),
            "width": self.width,
            "height": self.height,
            "method": self.method.as_str(),
            "ageMs": u64::try_from(self.at.elapsed().as_millis()).unwrap_or(u64::MAX),
        })
    }
}

/// Why a window has no picture right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    Ended,
    HumanHasControl,
    CaptureFailed,
}

impl Refusal {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ended => "ended",
            Self::HumanHasControl => "human_has_control",
            Self::CaptureFailed => "capture_failed",
        }
    }
}

type ProducerKey = (WatchedWindow, u32);

struct Producer {
    latest: watch::Sender<Option<Arc<Shot>>>,
    refusal: Mutex<Option<Refusal>>,
    last_read: Mutex<Instant>,
    fps: Mutex<f64>,
}

impl Producer {
    fn read(&self, fps: f64) {
        *lock(&self.last_read) = Instant::now();
        let mut current = lock(&self.fps);
        *current = current.max(fps);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Capture {
    producers: Mutex<HashMap<ProducerKey, Arc<Producer>>>,
    /// The validated, descriptor-held capture directory, or why there is
    /// none (window capture is then off).
    dir: Result<Arc<PrivateDir>, String>,
    leftovers: Arc<Leftovers>,
}

impl Capture {
    /// Captures go to `$ZLO_HOME/cache/computer-use/captures` (see
    /// [`crate::private_dir`]). At startup, stale captures of an earlier
    /// process are deleted there, fd-relative and only once the directory
    /// checks out, and in the shared temp dir where earlier builds wrote
    /// them, limited to regular files this user owns.
    pub(crate) fn new(zlo_home: Option<&Path>) -> Self {
        let owner_uid = current_uid();
        Leftovers::new().sweep_stale(
            &std::env::temp_dir(),
            &is_legacy_capture_file_name,
            STALE_CAPTURE_AGE,
            Some(owner_uid),
        );
        let dir = match zlo_home {
            Some(zlo_home) => PrivateDir::open(zlo_home, &CAPTURE_DIR, owner_uid)
                .map(Arc::new)
                .map_err(|error| error.to_string()),
            None => Err("no ZLO home".to_string()),
        };
        let leftovers = match &dir {
            Ok(dir) => {
                Leftovers::with_default_backoff(Arc::new(PrivateDirRemover(Arc::clone(dir))))
            }
            Err(reason) => {
                tracing::debug!(%reason, "computer-use window capture is off");
                Leftovers::new()
            }
        };
        Self::with(dir, Arc::new(leftovers), STALE_CAPTURE_AGE)
    }

    pub(crate) fn with(
        dir: Result<Arc<PrivateDir>, String>,
        leftovers: Arc<Leftovers>,
        stale: Duration,
    ) -> Self {
        if let Ok(dir) = &dir {
            for name in dir.stale_files(&is_capture_file_name, stale) {
                leftovers.remove_soon(&dir.path().join(name));
            }
        }
        Self {
            producers: Mutex::new(HashMap::new()),
            dir,
            leftovers,
        }
    }

    /// The directory and a fresh unpredictable file name for the next window
    /// capture. Retries any screenshot an earlier capture could not delete
    /// first. Refuses — no capture at all — when there is no directory or the
    /// held one no longer checks out.
    fn next_capture(&self) -> Result<(Arc<PrivateDir>, String), String> {
        self.leftovers.sweep();
        let dir = self
            .dir
            .as_ref()
            .map_err(|reason| format!("window capture is off: {reason}"))?;
        dir.verify()
            .map_err(|error| format!("window capture refused: {error}"))?;
        Ok((Arc::clone(dir), new_capture_file_name()))
    }

    /// Delete a finished capture; a failed delete is retried, then swept.
    async fn discard_capture(&self, path: &Path) {
        self.leftovers.remove(path).await;
    }

    /// The newest picture of `window` after `after_seq`, waiting briefly for
    /// one. `Err` names why there is none.
    pub(crate) async fn frame(
        self: &Arc<Self>,
        live: &Arc<Live>,
        window: WatchedWindow,
        width: u32,
        fps: f64,
        after_seq: Option<u64>,
    ) -> Result<Option<Arc<Shot>>, Refusal> {
        let desk = desk(&window.session);
        if live.lease(&desk).0 {
            return Err(Refusal::HumanHasControl);
        }
        let producer = self.producer(live, window.clone(), width)?;
        producer.read(fps.clamp(0.2, MAX_FPS));
        let mut rx = producer.latest.subscribe();
        let newer = |shot: &Option<Arc<Shot>>| {
            shot.as_ref()
                .is_some_and(|shot| after_seq.is_none_or(|after| shot.seq > after))
        };
        if !newer(&rx.borrow()) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a timeout means nothing newer yet, which is answered below"
            )]
            let _ = tokio::time::timeout(LONG_POLL, rx.wait_for(newer)).await;
        }
        let shot = rx.borrow().clone();
        // Publication fence: nothing goes out while a person holds the
        // desktop or after the lease changed since the picture was taken.
        let (held, epoch) = live.lease(&desk);
        if held {
            return Err(Refusal::HumanHasControl);
        }
        // Nor once the session that used the window was replaced.
        if !still_watched(live, &window) {
            return Err(Refusal::Ended);
        }
        match shot {
            Some(shot) if shot.epoch == epoch && newer(&Some(Arc::clone(&shot))) => Ok(Some(shot)),
            Some(_) => Ok(None),
            None => match *lock(&producer.refusal) {
                Some(refusal) => Err(refusal),
                None => Ok(None),
            },
        }
    }

    fn producer(
        self: &Arc<Self>,
        live: &Arc<Live>,
        window: WatchedWindow,
        width: u32,
    ) -> Result<Arc<Producer>, Refusal> {
        let mut producers = lock(&self.producers);
        let key = (window, width);
        if let Some(producer) = producers.get(&key) {
            return Ok(Arc::clone(producer));
        }
        if producers.len() >= MAX_PRODUCERS {
            return Err(Refusal::CaptureFailed);
        }
        let producer = Arc::new(Producer {
            latest: watch::Sender::new(None),
            refusal: Mutex::new(None),
            last_read: Mutex::new(Instant::now()),
            fps: Mutex::new(1.0),
        });
        producers.insert(key.clone(), Arc::clone(&producer));
        drop(producers);
        tokio::spawn(produce(
            Arc::clone(self),
            Arc::clone(live),
            key,
            Arc::clone(&producer),
        ));
        Ok(producer)
    }

    fn remove(&self, key: &ProducerKey, producer: &Arc<Producer>) {
        let mut producers = lock(&self.producers);
        if producers.get(key).is_some_and(|p| Arc::ptr_eq(p, producer)) {
            producers.remove(key);
        }
    }
}

/// Picture numbers, rising across every producer of the process: a viewer
/// carrying `after_seq` from an earlier stream never waits past a new one.
static NEXT_SHOT: AtomicU64 = AtomicU64::new(1);

/// `window` is still watchable and still its session's (the same engine
/// session, not a later one on the same window).
fn still_watched(live: &Live, window: &WatchedWindow) -> bool {
    live.watched(&window.session, window.window_id)
        .is_some_and(|now| now.owner == window.owner)
}

async fn produce(
    capture: Arc<Capture>,
    live: Arc<Live>,
    key: ProducerKey,
    producer: Arc<Producer>,
) {
    let (window, width) = &key;
    let desk = desk(&window.session);
    loop {
        if lock(&producer.last_read).elapsed() > PRODUCER_IDLE {
            break;
        }
        let started = Instant::now();
        let fps = *lock(&producer.fps);
        if !still_watched(&live, window) {
            *lock(&producer.refusal) = Some(Refusal::Ended);
            break;
        }
        let (held, epoch) = live.lease(&desk);
        if held {
            *lock(&producer.refusal) = Some(Refusal::HumanHasControl);
            // Never keep (or show) what was on screen around a takeover.
            producer.latest.send_replace(None);
        } else {
            match capture_window(&capture, &live, window, *width).await {
                Some((jpeg, w, h, method)) => {
                    let (held_after, epoch_after) = live.lease(&desk);
                    if held_after || epoch_after != epoch {
                        *lock(&producer.refusal) = Some(Refusal::HumanHasControl);
                        producer.latest.send_replace(None);
                    } else {
                        *lock(&producer.refusal) = None;
                        let changed = producer
                            .latest
                            .borrow()
                            .as_ref()
                            .is_none_or(|last| last.jpeg != jpeg);
                        if changed {
                            producer.latest.send_replace(Some(Arc::new(Shot {
                                seq: NEXT_SHOT.fetch_add(1, Ordering::SeqCst),
                                jpeg,
                                width: w,
                                height: h,
                                method,
                                epoch,
                                at: Instant::now(),
                            })));
                        }
                    }
                }
                None => *lock(&producer.refusal) = Some(Refusal::CaptureFailed),
            }
        }
        let period = Duration::from_secs_f64(1.0 / fps.clamp(0.2, MAX_FPS));
        tokio::time::sleep(
            period
                .saturating_sub(started.elapsed())
                .max(Duration::from_millis(20)),
        )
        .await;
    }
    capture.remove(&key, &producer);
}

/// (jpeg, width, height, method) of one window, or `None`. Health is kept
/// per window, so one failing window never pushes the others onto the
/// fallback.
async fn capture_window(
    capture: &Capture,
    live: &Live,
    window: &WatchedWindow,
    max_width: u32,
) -> Option<(Vec<u8>, u32, u32, Method)> {
    let window_id = window.window_id;
    let health = live.health(window_id);
    // An agent-view window has no real window to capture: only the
    // engine's own screenshots show it.
    if cfg!(target_os = "macos")
        && window_id < crate::live::AGENT_VIEW_BASE
        && health
            .failed_until
            .is_none_or(|until| Instant::now() >= until)
    {
        match screencapture(capture, window_id, max_width).await {
            Ok((jpeg, w, h)) => {
                live.set_health(window_id, |health| {
                    health.method = Some("window");
                    health.error = None;
                    health.at = Some(Instant::now());
                    health.failed_until = None;
                });
                return Some((jpeg, w, h, Method::Window));
            }
            Err(error) => live.set_health(window_id, |health| {
                health.error = Some(error);
                health.failed_until = Some(Instant::now() + CAPTURE_RETRY);
            }),
        }
    }
    let Some(picture) = live.snapshot_picture(&window.session, window_id) else {
        live.set_health(window_id, |health| {
            health.error.get_or_insert_with(|| {
                "no window capture and no agent screenshot of this window yet".to_string()
            });
        });
        return None;
    };
    let encoded = tokio::task::spawn_blocking(move || {
        // PNG or JPEG, as the engine sent it.
        let image = image::load_from_memory(&picture)
            .map_err(|error| format!("agent screenshot unreadable: {error}"))?;
        encode(image, max_width)
    })
    .await;
    match encoded {
        Ok(Ok((jpeg, w, h))) => {
            live.set_health(window_id, |health| {
                health.method = Some("snapshot");
                health.at = Some(Instant::now());
            });
            Some((jpeg, w, h, Method::Snapshot))
        }
        Ok(Err(error)) => {
            live.set_health(window_id, |health| health.error = Some(error));
            None
        }
        Err(error) => {
            tracing::debug!(%error, "computer-use snapshot encode task failed");
            None
        }
    }
}

fn encode(image: DynamicImage, max_width: u32) -> Result<(Vec<u8>, u32, u32), String> {
    let image = if image.width() > max_width {
        let height = (u64::from(image.height()) * u64::from(max_width)
            / u64::from(image.width().max(1)))
        .max(1);
        image.resize_exact(
            max_width,
            u32::try_from(height).unwrap_or(1),
            FilterType::Triangle,
        )
    } else {
        image
    };
    let rgb = image.to_rgb8();
    let mut out = Cursor::new(Vec::new());
    JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
        .encode_image(&rgb)
        .map_err(|error| format!("frame encode failed: {error}"))?;
    Ok((out.into_inner(), rgb.width(), rgb.height()))
}

/// A window capture without Screen Recording permission comes back as one
/// flat colour.
fn looks_blank(image: &DynamicImage) -> bool {
    let small = image.resize_exact(16, 16, FilterType::Nearest).to_luma8();
    let (lo, hi) = small.pixels().fold((u8::MAX, u8::MIN), |(lo, hi), pixel| {
        (lo.min(pixel[0]), hi.max(pixel[0]))
    });
    hi.saturating_sub(lo) < 3
}

/// macOS window capture by CGWindowID: works for covered windows, needs
/// Screen Recording for the IronClaw process.
async fn screencapture(
    capture: &Capture,
    window_id: u32,
    max_width: u32,
) -> Result<(Vec<u8>, u32, u32), String> {
    let (dir, name) = capture.next_capture()?;
    // The tool writes by path into the validated directory; we read back
    // fd-relative and check the file before trusting it.
    let path = dir.path().join(&name);
    let run = tokio::process::Command::new("/usr/sbin/screencapture")
        .arg("-x")
        .arg("-o")
        .arg(format!("-l{window_id}"))
        .args(["-t", "jpg"])
        .arg(&path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output();
    let result = match tokio::time::timeout(SCREENCAPTURE_TIMEOUT, run).await {
        Err(_elapsed) => Err("screencapture timed out".to_string()),
        Ok(Err(error)) => Err(format!("screencapture failed: {error}")),
        Ok(Ok(done)) => {
            let read_dir = Arc::clone(&dir);
            let read_name = name.clone();
            let bytes =
                tokio::task::spawn_blocking(move || read_dir.read_owned_file(&read_name, true))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default(); // silent-ok: a missing or unreadable file is reported below
            if !done.status.success() || bytes.len() < 1000 {
                let stderr = String::from_utf8_lossy(&done.stderr);
                let mut message: String = stderr.trim().chars().take(200).collect();
                if message.is_empty() {
                    message = "screencapture produced no image".to_string();
                }
                if message.contains("could not create image") {
                    message.push_str(
                        " (window closed, minimized, on another Space, or the screen is locked)",
                    );
                }
                Err(message)
            } else {
                tokio::task::spawn_blocking(move || {
                    let image = image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg)
                        .map_err(|error| format!("screencapture image unreadable: {error}"))?;
                    if looks_blank(&image) {
                        return Err("the window capture came back blank: IronClaw may lack \
                                    Screen Recording permission, or the screen is locked"
                            .to_string());
                    }
                    encode(image, max_width)
                })
                .await
                .map_err(|error| format!("frame encode task failed: {error}"))?
            }
        }
    };
    // The capture file may not exist when screencapture failed. Any other
    // delete failure is retried, then swept by the next capture.
    capture.discard_capture(&path).await;
    result
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::leftovers::{FileRemover, Leftovers};

    /// Fails the first four deletions (one attempt + three retries), then
    /// deletes for real.
    struct FailingFirst4(AtomicU64);

    impl FileRemover for FailingFirst4 {
        fn remove(&self, path: &Path) -> std::io::Result<()> {
            if self.0.fetch_add(1, Ordering::SeqCst) < 4 {
                return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
            }
            std::fs::remove_file(path)
        }
    }

    fn open_dir(zlo_home: &Path) -> Arc<PrivateDir> {
        Arc::new(PrivateDir::open(zlo_home, &CAPTURE_DIR, current_uid()).unwrap())
    }

    fn screenshot(path: &Path) {
        std::fs::write(path, b"a screenshot").unwrap();
    }

    /// A generic engine's agent-view window shows its own screenshot, PNG
    /// or JPEG, and only to the session that took it.
    #[tokio::test]
    async fn an_agent_view_window_shows_the_sessions_own_screenshot_in_either_format() {
        use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
        use ironclaw_product_contracts::computer_use::ComputerUseSession;
        let session = |user: &str| ComputerUseSession {
            tenant_id: TenantId::new("t").unwrap(),
            user_id: UserId::new(user).unwrap(),
            thread_id: ThreadId::new("th").unwrap(),
        };
        let (alice, bob) = (session("alice"), session("bob"));
        let live = Live::new(true);
        let capture = Capture::new(None);
        let window_id = crate::live::agent_view_window(3);
        let target = crate::live::WindowTarget {
            pid: 0,
            window_id,
            app: "Engine",
            title: "",
            bounds: None,
            size: None,
        };
        live.set_target(&alice, 3, target);
        for format in [ImageFormat::Png, ImageFormat::Jpeg] {
            let mut picture = std::io::Cursor::new(Vec::new());
            DynamicImage::new_rgb8(64, 48)
                .write_to(&mut picture, format)
                .unwrap();
            live.remember_snapshot(&alice, 3, window_id, picture.into_inner());
            let watched = WatchedWindow {
                session: alice.clone(),
                owner: 3,
                pid: 0,
                window_id,
            };
            let (_, width, height, method) = capture_window(&capture, &live, &watched, 640)
                .await
                .unwrap_or_else(|| panic!("{format:?} screenshot not shown"));
            assert_eq!((width, height), (64, 48));
            assert!(matches!(method, Method::Snapshot));
        }
        let other = WatchedWindow {
            session: bob,
            owner: 3,
            pid: 0,
            window_id,
        };
        assert!(capture_window(&capture, &live, &other, 640).await.is_none());
    }

    /// A window's stream belongs to the engine session that used it: once
    /// a later session of the thread uses the same window, the old stream
    /// ends, and the new one's pictures number past the old ones (a viewer
    /// carrying the old `after_seq` still sees them).
    #[tokio::test]
    async fn a_replaced_sessions_window_stream_ends_and_the_next_numbers_past_it() {
        use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
        use ironclaw_product_contracts::computer_use::ComputerUseSession;
        let alice = ComputerUseSession {
            tenant_id: TenantId::new("t").unwrap(),
            user_id: UserId::new("alice").unwrap(),
            thread_id: ThreadId::new("th").unwrap(),
        };
        let live = Arc::new(Live::new(true));
        let capture = Arc::new(Capture::new(None));
        let window_id = crate::live::agent_view_window(9);
        let picture = |shade: u8| {
            let mut bytes = std::io::Cursor::new(Vec::new());
            DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 8, image::Rgb([shade; 3])))
                .write_to(&mut bytes, ImageFormat::Png)
                .unwrap();
            bytes.into_inner()
        };
        let use_window = |owner: u64, shade: u8| {
            live.set_target(
                &alice,
                owner,
                crate::live::WindowTarget {
                    pid: 0,
                    window_id,
                    app: "Engine",
                    title: "",
                    bounds: None,
                    size: None,
                },
            );
            live.remember_snapshot(&alice, owner, window_id, picture(shade));
        };
        use_window(3, 10);
        let old = live.watched(&alice, window_id).unwrap();
        let first = capture
            .frame(&live, old.clone(), 640, 5.0, None)
            .await
            .unwrap()
            .expect("the first session's picture");

        use_window(4, 200);
        assert!(matches!(
            capture.frame(&live, old, 640, 5.0, None).await,
            Err(Refusal::Ended)
        ));
        // Its stream also ends the moment the session itself ends.
        let ending = live.watched(&alice, window_id).unwrap();
        live.ended(&alice, 4);
        assert!(live.watched(&alice, window_id).is_none());
        assert!(matches!(
            capture.frame(&live, ending, 640, 5.0, None).await,
            Err(Refusal::Ended)
        ));
        use_window(5, 120);
        let new = live.watched(&alice, window_id).unwrap();
        let next = capture
            .frame(&live, new, 640, 5.0, Some(first.seq))
            .await
            .unwrap()
            .expect("the new session's picture");
        assert!(next.seq > first.seq);
        assert_ne!(next.jpeg, first.jpeg);
    }

    #[tokio::test]
    async fn an_undeletable_capture_is_swept_by_the_next_capture() {
        let home = tempfile::tempdir().unwrap();
        let leftovers = Arc::new(Leftovers::with_remover(
            Arc::new(FailingFirst4(AtomicU64::new(0))),
            vec![Duration::from_millis(1); 3],
        ));
        let capture = Capture::with(Ok(open_dir(home.path())), leftovers, STALE_CAPTURE_AGE);

        let (dir, name) = capture.next_capture().unwrap();
        let first = dir.path().join(&name);
        screenshot(&first);
        capture.discard_capture(&first).await;
        assert!(first.exists(), "the injected failure kept the screenshot");

        let (_, second) = capture.next_capture().unwrap();

        assert_ne!(name, second);
        assert!(
            !first.exists(),
            "the next capture must delete the leftover screenshot"
        );
    }

    #[test]
    fn capture_names_are_fresh_and_unpredictable() {
        let home = tempfile::tempdir().unwrap();
        let capture = Capture::new(Some(home.path()));

        let (_, first) = capture.next_capture().unwrap();
        let (_, second) = capture.next_capture().unwrap();

        assert_ne!(first, second);
        assert!(is_capture_file_name(&first), "{first}");
    }

    #[test]
    fn startup_deletes_stale_captures_fd_relative() {
        let home = tempfile::tempdir().unwrap();
        let dir = open_dir(home.path());
        let leftover = dir.path().join(new_capture_file_name());
        screenshot(&leftover);
        let unrelated = dir.path().join("notes.jpg");
        screenshot(&unrelated);
        let leftovers = Arc::new(Leftovers::with_default_backoff(Arc::new(
            PrivateDirRemover(Arc::clone(&dir)),
        )));

        let _capture = Capture::with(Ok(dir), leftovers, Duration::ZERO);

        assert!(!leftover.exists());
        assert!(
            unrelated.exists(),
            "only our capture naming pattern is swept"
        );
    }

    #[test]
    fn a_refused_capture_directory_turns_capture_off_and_is_never_swept() {
        let home = tempfile::tempdir().unwrap();
        // A symlink planted where the capture directory goes.
        let elsewhere = home.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let victim = elsewhere.join(new_capture_file_name());
        screenshot(&victim);
        std::fs::create_dir_all(home.path().join("cache/computer-use")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.path().join("cache/computer-use/captures"))
            .unwrap();

        let capture = Capture::new(Some(home.path()));

        assert!(victim.exists(), "a refused directory is never swept");
        let refused = capture.next_capture();
        assert!(refused.is_err(), "{:?}", refused.map(|(_, name)| name));
    }

    #[test]
    fn without_a_zlo_home_window_capture_is_off() {
        let capture = Capture::new(None);

        assert!(capture.next_capture().is_err());
    }
}
