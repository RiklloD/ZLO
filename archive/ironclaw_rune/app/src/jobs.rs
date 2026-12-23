//! Background work and the way back to the UI thread.
//!
//! Rune runs every handler on the UI thread with `&mut State`. Anything slow
//! (gateway requests, file reads, timers) runs elsewhere and lands through
//! the app's [`AppHandle`], whose `update` queues a closure that runs on the
//! UI thread with `&mut State` before the next frame.
//!
//! There is no per-view entity, so `done` receives the whole `State` and must
//! find its own sub-state again (and check it is still the one that asked,
//! e.g. the same thread id; see [`Generation`]).

use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use rune::{AppHandle, Tx};
use zlo_client::{Backend, Client, ClientError};

use crate::state::State;

/// The runtime services every handler can reach through `State::rt`.
///
/// Deliberately not `Clone`: `Backend` owns a Tokio runtime that must only
/// drop on the UI thread. Background workers take [`Rt::delivery`] instead.
pub struct Rt {
    /// Queue work onto the UI thread from any thread.
    pub handle: AppHandle<State>,
    /// The gateway, once connected.
    pub backend: Option<Backend>,
    /// Standing polls resting while the window is in the back or idle
    /// ([`when_awake`]); [`wake_parked`] runs them once it is in use again.
    parked: Vec<Parked>,
    /// Tests: where this module's completions go instead of the app's
    /// queue, so a test runs them ([`harness::Pump`]).
    #[cfg(test)]
    pub(crate) sink: Option<harness::Sink>,
}

/// UI-thread delivery handle for background workers: holds only the Rune
/// `AppHandle` and the test sink — never a `Backend` (Tokio runtime).
#[derive(Clone)]
pub(crate) struct Deliver {
    handle: AppHandle<State>,
    #[cfg(test)]
    sink: Option<harness::Sink>,
}

impl Deliver {
    /// Queue `f` for the UI thread (`AppHandle::update_if`).
    pub(crate) fn deliver(&self, f: impl FnOnce(&mut State, &mut Tx) -> bool + Send + 'static) {
        #[cfg(test)]
        if let Some(sink) = &self.sink {
            sink.push(Box::new(f));
            return;
        }
        self.handle.update_if(f);
    }
}

impl Rt {
    pub fn new(handle: AppHandle<State>) -> Self {
        Self {
            handle,
            backend: None,
            parked: Vec::new(),
            #[cfg(test)]
            sink: None,
        }
    }

    /// A cloneable delivery handle for background workers (no `Backend`).
    pub(crate) fn delivery(&self) -> Deliver {
        Deliver {
            handle: self.handle.clone(),
            #[cfg(test)]
            sink: self.sink.clone(),
        }
    }

    /// Queue `f` for the UI thread (`AppHandle::update_if`).
    pub(crate) fn deliver(&self, f: impl FnOnce(&mut State, &mut Tx) -> bool + Send + 'static) {
        self.delivery().deliver(f);
    }
}

/// A handle a worker thread keeps to queue several updates onto the UI
/// thread (a long command's progress), where [`blocking`] has one reply.
/// Updates are dropped in a headless scene's fixture state.
#[derive(Clone)]
pub struct UiQueue(Deliver);

impl UiQueue {
    pub fn deliver(&self, f: impl FnOnce(&mut State, &mut Tx) -> bool + Send + 'static) {
        self.0.deliver(move |s, tx| {
            crate::energy::hit(crate::energy::C::UpdateBlocking);
            !s.fixture && f(s, tx)
        });
    }
}

pub fn ui_queue(s: &State) -> UiQueue {
    UiQueue(s.rt.delivery())
}

pub fn flatten<T>(
    joined: Result<Result<T, ClientError>, tokio::task::JoinError>,
) -> Result<T, ClientError> {
    joined.map_err(|e| ClientError::Config(format!("background task failed: {e}")))?
}

/// `f` runs on the network runtime; `done` runs on the UI thread with the
/// whole state. `label` names the caller in the log when the request fails.
/// A reply asked on an earlier connection (another computer) is dropped.
/// Without a backend (not connected yet) `done` gets a `Config` error at once,
/// on the next frame.
pub fn run<F, Fut, T>(
    s: &State,
    label: &'static str,
    f: F,
    done: impl FnOnce(&mut State, Result<T, ClientError>, &mut Tx) + Send + 'static,
) where
    F: FnOnce(Client) -> Fut,
    Fut: Future<Output = Result<T, ClientError>> + Send + 'static,
    T: Send + 'static,
{
    run_rerouted(s, label, f, move |s, reply, tx| match reply {
        Reply::Fresh(result) => {
            done(s, result, tx);
            true
        }
        // Not this caller's answer any more: nothing changed, no redraw.
        Reply::Rerouted => false,
    });
}

/// [`run`] for a poll whose reply often changes nothing the view reads:
/// `done` returns whether it did, and on false the view doesn't re-run and
/// the window doesn't redraw (`AppHandle::update_if`).
pub fn run_if<F, Fut, T>(
    s: &State,
    label: &'static str,
    f: F,
    done: impl FnOnce(&mut State, Result<T, ClientError>, &mut Tx) -> bool + Send + 'static,
) where
    F: FnOnce(Client) -> Fut,
    Fut: Future<Output = Result<T, ClientError>> + Send + 'static,
    T: Send + 'static,
{
    run_rerouted(s, label, f, move |s, reply, tx| match reply {
        Reply::Fresh(result) => done(s, result, tx),
        Reply::Rerouted => false,
    });
}

/// A standing poll's next step, held while the window rests.
type Parked = Box<dyn FnOnce(&mut State) + Send>;

/// The window is not in use: in the background, or the battery saver
/// holds (no input for a while). Standing polls rest meanwhile.
pub(crate) fn resting(s: &State) -> bool {
    !crate::workspace::window_active(s) || crate::design::look::saving(s)
}

/// Run a standing poll's next step `f` now, or, while the window
/// [`resting`], hold it (no timer, no request, no wake) until
/// [`wake_parked`] runs it once the window is in use again. `f` re-checks
/// that its poll is still wanted, as it would after a timer.
pub(crate) fn when_awake(s: &mut State, f: impl FnOnce(&mut State) + Send + 'static) {
    if resting(s) {
        s.rt.parked.push(Box::new(f));
    } else {
        f(s);
    }
}

/// Run every parked poll step if the window is in use again. Cheap when
/// none is parked; called before every frame (`workspace::poll`).
pub(crate) fn wake_parked(s: &mut State) {
    if s.rt.parked.is_empty() || resting(s) {
        return;
    }
    for f in std::mem::take(&mut s.rt.parked) {
        f(s);
    }
}

/// How many poll steps are parked (tests).
#[cfg(test)]
pub(crate) fn parked(s: &State) -> usize {
    s.rt.parked.len()
}

/// How a [`run_rerouted`] request ended.
pub enum Reply<T> {
    /// Answered on the connection in use.
    Fresh(Result<T, ClientError>),
    /// The same computer moved to another of its routes while the request
    /// was out: its answer is the old connection's and is not used, but
    /// the computer is still the one that asked, so a poll goes on (asks
    /// again) rather than stopping.
    Rerouted,
}

/// [`run`] for a loop that must survive the computer in use changing
/// route mid-request (`remote::connect::refresh`): such a reply lands as
/// [`Reply::Rerouted`] instead of being dropped. A reply from another
/// computer is still dropped. `done` returns whether the window redraws.
///
/// Only for idempotent reads: a caller answers `Rerouted` by sending the
/// request again, so a side-effecting request could run twice.
pub fn run_rerouted<F, Fut, T>(
    s: &State,
    label: &'static str,
    f: F,
    done: impl FnOnce(&mut State, Reply<T>, &mut Tx) -> bool + Send + 'static,
) where
    F: FnOnce(Client) -> Fut,
    Fut: Future<Output = Result<T, ClientError>> + Send + 'static,
    T: Send + 'static,
{
    // A fixture scene's state is not the gateway's: never send its requests
    // (their replies would be dropped anyway).
    if s.fixture {
        return;
    }
    let delivery = s.rt.delivery();
    // Asked on this connection: a reply that lands after a switch to
    // another computer (or a reconnect) is dropped (`remote::lands`).
    let tag = s.remote.tag.clone();
    let Some(backend) = s.rt.backend.as_ref() else {
        delivery.deliver(move |s, tx| {
            if s.fixture {
                return false;
            }
            if crate::remote::lands(s, &tag) {
                done(
                    s,
                    Reply::Fresh(Err(ClientError::Away(crate::remote::silence::who(s)))),
                    tx,
                )
            } else if crate::remote::same_computer(s, &tag) {
                done(s, Reply::Rerouted, tx)
            } else {
                false
            }
        });
        return;
    };
    let job = backend.spawn(f);
    backend.spawn(move |_| async move {
        let result = flatten(job.await);
        if let Err(e) = &result {
            if expected_failure(label, e) {
                tracing::debug!(view = label, error = %e, "gateway request refused as expected");
            } else {
                tracing::warn!(view = label, error = %e.detail(), "gateway request failed");
            }
        }
        delivery.deliver(move |s, tx| {
            crate::energy::hit(crate::energy::C::UpdateJob);
            if s.fixture {
                return false;
            }
            if crate::remote::lands(s, &tag) {
                // Whether it answered at all is news about the computer.
                let told = crate::remote::silence::listen(s, &result);
                done(s, Reply::Fresh(result), tx) || told
            } else if crate::remote::same_computer(s, &tag) {
                tracing::debug!(view = label, "reply from the computer's earlier route");
                done(s, Reply::Rerouted, tx)
            } else {
                tracing::debug!(view = label, "reply from an earlier connection dropped");
                false
            }
        });
    });
}

/// A refusal a view expects and handles quietly, logged at debug rather
/// than warn: a computer without link limits (a plain ZLO, or an older
/// backend) answers "link limits" with 409, 404 or 501.
fn expected_failure(label: &str, e: &ClientError) -> bool {
    matches!(
        (label, e),
        (
            "link limits",
            ClientError::Api {
                status: 404 | 409 | 501,
                ..
            }
        )
    )
}

/// Run blocking work (disk, decoding) on the shared blocking thread pool, then land it.
pub fn blocking<T: Send + 'static>(
    s: &State,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut State, T, &mut Tx) + Send + 'static,
) {
    let delivery = s.rt.delivery();
    let task = move || {
        let out = work();
        delivery.deliver(move |s, tx| {
            crate::energy::hit(crate::energy::C::UpdateBlocking);
            if !s.fixture {
                done(s, out, tx)
            }
            true
        });
    };
    if let Err(task) = zlo_client::spawn_blocking(task) {
        std::thread::spawn(task);
    }
}

/// Run `f` on the UI thread after `delay`. For polls and retries; check in
/// `f` that the state still wants it (a [`Generation`] does that cheaply).
/// For per-frame or debounce timing prefer `tx.wake_after` plus `poll`.
///
/// The wait is an entry in the app's one timer queue ([`timers`]), not a
/// thread of its own. The queue belongs to the process, not to a gateway
/// connection: a timer set before the first connection, or across a switch
/// to another computer, still fires.
pub fn after(s: &State, delay: Duration, f: impl FnOnce(&mut State, &mut Tx) + Send + 'static) {
    after_if(s, delay, move |s, tx| {
        f(s, tx);
        true
    });
}

/// [`after`] for a timer that often changes nothing the view reads (a
/// debounced save, a stale poll): `f` returns whether it did, and on false
/// the view doesn't re-run and the window doesn't redraw
/// (`AppHandle::update_if`).
pub fn after_if(
    s: &State,
    delay: Duration,
    f: impl FnOnce(&mut State, &mut Tx) -> bool + Send + 'static,
) {
    let delivery = s.rt.delivery();
    timers::schedule(delay, move || {
        delivery.deliver(move |s, tx| {
            crate::energy::hit(crate::energy::C::UpdateTimer);
            !s.fixture && f(s, tx)
        });
    });
}

/// The app's timer queue: every pending [`after`] is one entry, and one
/// thread sleeps until the earliest is due. It starts with the first timer
/// and lives as long as the process.
mod timers {
    use std::cmp::Ordering;
    use std::collections::BinaryHeap;
    use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    type Job = Box<dyn FnOnce() + Send>;

    struct Entry {
        at: Instant,
        /// Order of asking: timers due at the same instant run in it.
        seq: u64,
        job: Job,
    }

    impl PartialEq for Entry {
        fn eq(&self, other: &Self) -> bool {
            self.at == other.at && self.seq == other.seq
        }
    }

    impl Eq for Entry {}

    impl PartialOrd for Entry {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    // Reversed: `BinaryHeap` is a max-heap and the earliest entry goes first.
    impl Ord for Entry {
        fn cmp(&self, other: &Self) -> Ordering {
            (other.at, other.seq).cmp(&(self.at, self.seq))
        }
    }

    #[derive(Default)]
    struct Queue {
        entries: BinaryHeap<Entry>,
        next_seq: u64,
    }

    struct Timers {
        queue: Mutex<Queue>,
        changed: Condvar,
    }

    fn timers() -> &'static Timers {
        static TIMERS: OnceLock<Timers> = OnceLock::new();
        static STARTED: OnceLock<()> = OnceLock::new();
        let timers = TIMERS.get_or_init(|| Timers {
            queue: Mutex::new(Queue::default()),
            changed: Condvar::new(),
        });
        STARTED.get_or_init(|| {
            let spawned = std::thread::Builder::new()
                .name("zlo-timers".into())
                .spawn(move || run(timers));
            if let Err(e) = spawned {
                tracing::error!(error = %e, "timer thread not started: delayed work will not run");
            }
        });
        timers
    }

    /// Run `job` on the timer thread once `delay` has passed. Keep `job`
    /// short (hand the work to the UI thread): every timer shares the thread.
    pub(super) fn schedule(delay: Duration, job: impl FnOnce() + Send + 'static) {
        let timers = timers();
        let mut queue = timers.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let seq = queue.next_seq;
        queue.next_seq += 1;
        queue.entries.push(Entry {
            at: Instant::now() + delay,
            seq,
            job: Box::new(job),
        });
        drop(queue);
        // The new entry may be the earliest: the sleeper re-reads its wait.
        timers.changed.notify_one();
    }

    fn run(timers: &'static Timers) {
        let mut queue = timers.queue.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let now = Instant::now();
            match queue.entries.peek().map(|e| e.at) {
                Some(at) if at <= now => {
                    let Some(entry) = queue.entries.pop() else {
                        continue;
                    };
                    // Jobs run unlocked, so one may set the next timer.
                    drop(queue);
                    (entry.job)();
                    queue = timers.queue.lock().unwrap_or_else(PoisonError::into_inner);
                }
                Some(at) => {
                    queue = timers
                        .changed
                        .wait_timeout(queue, at - now)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
                None => {
                    queue = timers
                        .changed
                        .wait(queue)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::mpsc;
        use std::thread::ThreadId;

        use super::*;

        const SOON: Duration = Duration::from_secs(5);

        #[test]
        fn timers_fire_by_deadline_whatever_order_they_were_set_in() {
            let (tx, rx) = mpsc::channel();
            for ms in [120u64, 20, 70] {
                let tx = tx.clone();
                schedule(Duration::from_millis(ms), move || {
                    let _ = tx.send(ms);
                });
            }
            let fired: Vec<u64> = (0..3).filter_map(|_| rx.recv_timeout(SOON).ok()).collect();
            assert_eq!(fired, [20, 70, 120]);
        }

        #[test]
        fn a_timer_never_fires_before_its_delay() {
            let (tx, rx) = mpsc::channel();
            let delay = Duration::from_millis(60);
            let set = Instant::now();
            schedule(delay, move || {
                let _ = tx.send(Instant::now());
            });
            let fired = rx.recv_timeout(SOON).expect("the timer fires");
            assert!(fired - set >= delay);
        }

        /// A short timer set while the queue sleeps toward a long one (a
        /// debounce beside a minute-long poll) is not held up by it.
        #[test]
        fn a_short_timer_set_behind_a_long_one_fires_on_time() {
            let (tx, rx) = mpsc::channel();
            let long = tx.clone();
            schedule(Duration::from_secs(600), move || {
                let _ = long.send("long");
            });
            schedule(Duration::from_millis(30), move || {
                let _ = tx.send("short");
            });
            assert_eq!(rx.recv_timeout(SOON), Ok("short"));
        }

        /// The point of the queue: timers are entries, not threads. A job
        /// may set the next timer (every poll loop does).
        #[test]
        fn every_timer_runs_on_the_one_timer_thread() {
            let (tx, rx) = mpsc::channel::<ThreadId>();
            for ms in 1..=20u64 {
                let tx = tx.clone();
                schedule(Duration::from_millis(ms), move || {
                    let again = tx.clone();
                    let _ = tx.send(std::thread::current().id());
                    schedule(Duration::from_millis(1), move || {
                        let _ = again.send(std::thread::current().id());
                    });
                });
            }
            let ids: Vec<ThreadId> = (0..40).filter_map(|_| rx.recv_timeout(SOON).ok()).collect();
            assert_eq!(ids.len(), 40, "every timer fired");
            assert!(ids.iter().all(|id| *id == ids[0]));
            assert_ne!(ids[0], std::thread::current().id());
        }
    }
}

/// Tests: run the completions this module queues ([`run`], [`after`],
/// [`blocking`]) on the test's own thread, with the real timer queue and
/// real HTTP behind them. Install a [`Pump`] on a state, then
/// [`Pump::until`] a condition.
#[cfg(test)]
pub mod harness {
    use std::collections::VecDeque;
    use std::sync::{Arc, Condvar, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use rune::Tx;

    use crate::state::State;

    type Update = Box<dyn FnOnce(&mut State, &mut Tx) -> bool + Send>;

    #[derive(Clone, Default)]
    pub struct Sink(Arc<(Mutex<VecDeque<Update>>, Condvar)>);

    impl Sink {
        pub(super) fn push(&self, f: Update) {
            let (queue, ready) = &*self.0;
            queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push_back(f);
            ready.notify_all();
        }

        fn next(&self, until: Instant) -> Option<Update> {
            let (queue, ready) = &*self.0;
            let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(f) = q.pop_front() {
                    return Some(f);
                }
                let now = Instant::now();
                if now >= until {
                    return None;
                }
                q = ready
                    .wait_timeout(q, until - now)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }
    }

    pub struct Pump {
        sink: Sink,
        /// How many completions ran.
        pub ran: usize,
        /// How many of them asked for a view run (returned true).
        pub redrew: usize,
        /// Whether any completion asked for motion (`tx.animated()`).
        pub asked_motion: bool,
    }

    impl Pump {
        /// Route `s`'s completions to this pump.
        pub fn install(s: &mut State) -> Pump {
            let sink = Sink::default();
            s.rt.sink = Some(sink.clone());
            Pump {
                sink,
                ran: 0,
                redrew: 0,
                asked_motion: false,
            }
        }

        /// Run completions as they arrive until `done(s)` holds (checked
        /// before each wait); false when `timeout` passed first.
        pub fn until(
            &mut self,
            s: &mut State,
            timeout: Duration,
            mut done: impl FnMut(&State) -> bool,
        ) -> bool {
            let until = Instant::now() + timeout;
            loop {
                if done(s) {
                    return true;
                }
                let Some(f) = self.sink.next(until) else {
                    return done(s);
                };
                let mut tx = Tx::default();
                if f(s, &mut tx) {
                    self.redrew += 1;
                }
                if crate::workspace::asked_motion(&tx) {
                    self.asked_motion = true;
                }
                self.ran += 1;
            }
        }

        /// Run whatever arrives for `period`.
        pub fn run_for(&mut self, s: &mut State, period: Duration) {
            self.until(s, period, |_| false);
        }
    }
}

/// A token that invalidates earlier async replies: bump it when the thing
/// that asked goes away (thread switched, page closed, query changed), and
/// compare the captured value in `done`.
///
/// Every bump (and [`Generation::unique`]) takes the next value of one
/// app-wide counter, so values are never reused, not even by a slot that was
/// dropped and created again: a chat closed and reopened (A → B → A) starts
/// from a fresh value, and a reply or timer of the old one can never match.
/// `Default` (0) is never handed out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Generation(pub u64);

impl Generation {
    /// A value no other `Generation` in this process has held.
    pub fn unique() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }

    pub fn bump(&mut self) -> Self {
        *self = Self::unique();
        *self
    }
}

/// Names one instance of a slot (a chat's extras, say) for its timers and
/// replies: a fresh [`Generation::unique`] each time the slot is created,
/// never bumped. A timer that captured it stops once the slot it belongs to
/// was replaced, even by one for the same thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instance(Generation);

impl Default for Instance {
    fn default() -> Self {
        Self(Generation::unique())
    }
}

/// "just now", "5 min ago", "3 h ago", then a local date.
pub fn ago(at: DateTime<Utc>) -> String {
    let secs = (Utc::now() - at).num_seconds();
    match secs {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        _ => when(at),
    }
}

/// Local wall-clock time, e.g. "23.10. 14:05".
pub fn when(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local).format("%d.%m. %H:%M").to_string()
}

#[cfg(test)]
mod tests {
    use super::{Generation, Instance};

    #[test]
    fn a_computer_without_link_limits_is_not_a_warning() {
        let api = |status| zlo_client::ClientError::Api {
            status,
            message: "no limits".into(),
            body: Box::default(),
        };
        assert!(super::expected_failure("link limits", &api(409)));
        assert!(super::expected_failure("link limits", &api(404)));
        assert!(!super::expected_failure("link limits", &api(500)));
        assert!(!super::expected_failure("set link limits", &api(409)));
        assert!(!super::expected_failure("links", &api(409)));
    }

    #[test]
    fn every_instance_is_distinct() {
        assert_ne!(Instance::default(), Instance::default());
    }

    #[test]
    fn a_recreated_slot_never_repeats_an_earlier_generation() {
        let mut first = Generation::default();
        let old = first.bump();
        // The slot is dropped and made again from its default.
        let mut second = Generation::default();
        assert_ne!(second.bump(), old);
        assert_ne!(Generation::unique(), Generation::default());
    }

    /// A standing poll's next step waits, with no timer, while the window
    /// is in the back, and runs once it is in front again.
    #[test]
    fn a_poll_parked_in_the_back_runs_once_the_window_is_back() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut s = crate::chat::fixtures::test_state();
        let ran = Arc::new(AtomicUsize::new(0));
        s.workspace.window_active = false;
        s.look.battery.set_active(false);
        assert!(super::resting(&s));
        let counter = ran.clone();
        super::when_awake(&mut s, move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(super::parked(&s), 1);
        super::wake_parked(&mut s);
        assert_eq!(ran.load(Ordering::Relaxed), 0, "still in the back");

        s.workspace.window_active = true;
        s.look.battery.set_active(true);
        super::wake_parked(&mut s);
        assert_eq!(ran.load(Ordering::Relaxed), 1);
        assert_eq!(super::parked(&s), 0);
        // In front, a step runs at once.
        let counter = ran.clone();
        super::when_awake(&mut s, move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(ran.load(Ordering::Relaxed), 2);
    }

    /// P1-B: a worker's delivery handle must never hold a `Backend` (Tokio
    /// runtime), otherwise dropping it inside an async context panics.
    #[test]
    fn ui_queue_never_holds_backend_runtime() {
        let mut s = crate::chat::fixtures::test_state();
        let conn = zlo_client::Connection {
            base_url: "http://127.0.0.1:9".into(),
            token: zlo_client::Token::new("t").expect("token"),
            token_source: "test".into(),
        };
        let backend = zlo_client::Client::new(conn)
            .and_then(zlo_client::Backend::new)
            .expect("backend");
        s.rt.backend = Some(backend);
        let q = super::ui_queue(&s);
        // Drop the UI thread's reference to the backend; `q` must not keep it alive.
        s.rt.backend = None;
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("tokio rt");
        rt.block_on(async move {
            drop(q);
        });
    }
}
