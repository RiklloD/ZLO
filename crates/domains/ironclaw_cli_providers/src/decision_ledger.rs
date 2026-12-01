//! What a driver decided at the CLI's ask for each computer-use call, held
//! until that call reaches the route.
//!
//! Codex asks before every MCP tool call of ZLO's route (an elicitation:
//! the route's tools carry no annotations, so Codex's `auto` mode always
//! asks) and its reply has no message field: a decline would reach the
//! model as a bare "declined". So Codex is always answered "accept", and the
//! decision is held here: allowed (by the bridge or the thread's owner), or
//! refused with the reason the model reads (refused by the bridge, or
//! declined by the owner). The route's `tools/call` takes that call's own
//! entry first; a refused one is answered with its reason, never reaching
//! the provider, whatever changed since the ask (settings, read-only, a
//! failed settings read).
//!
//! Matching: entries are keyed by the session grant (one run of a thread)
//! and the MCP tool name, and each carries the call's arguments, which
//! Codex puts in the ask (`_meta.tool_params`) exactly as it sends them on
//! `tools/call` (both are its `invocation.arguments`; Codex's elicitation
//! carries no call id). A call takes the oldest entry whose arguments are
//! the same JSON, so parallel calls whose asks were decided differently
//! (one refused, the person then changes a setting, the next allowed) each
//! get their own decision whatever order they arrive in. Two calls with the
//! same tool and arguments are the same action, so swapping their entries
//! changes nothing.
//!
//! Fail closed: once a session is registered as asking before each call
//! ([`DecisionLedger::asks_each_call`], Codex's turns), a computer-use call
//! with no matching entry is refused ([`NOT_ASKED_REFUSAL`]) instead of
//! falling to the weaker call-time check, which would run an act whose
//! setting is unset with nobody asked. Calls of other sessions (Claude,
//! whose hook answers carry the decision) find no entry and are not
//! touched.
//!
//! An entry is dropped only when it is taken or its turn ends (the run's
//! token is revoked first, so no call of that run can follow), or, as a leak
//! bound for runs that never report an end, after [`DECISION_TTL`]. Age
//! never lets a call through: a refused entry refuses however late its call
//! arrives.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ironclaw_host_api::ids::ThreadId;
use serde_json::{Value, json};

use crate::bridge::SessionGrant;

/// How long an entry is kept at most when its run never reports an end
/// (a leak bound, far beyond any turn; the turn's end drops it first).
pub(crate) const DECISION_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// The answer to a computer-use call that no ask decided.
pub(crate) const NOT_ASKED_REFUSAL: &str = "{\"ok\":false,\"code\":\"not_asked\",\"error\":\"This computer-use call does not match any call that was asked about, so nobody approved it. Make the call again.\"}";

/// Whether calls of the route's tool `name` are decided at the ask and held
/// here (computer use; anything else Codex accepts at once).
pub(crate) fn decided_at_ask(name: &str) -> bool {
    name.starts_with("computer_use_")
}

/// A call's arguments as the route reads them: absent or `null` is `{}`.
pub(crate) fn call_arguments(arguments: Option<&Value>) -> Value {
    match arguments {
        None | Some(Value::Null) => json!({}),
        Some(arguments) => arguments.clone(),
    }
}

/// What was decided at the ask for one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HeldDecision {
    /// It may run (the call-time checks still apply).
    Allowed,
    /// It is answered with this reason and never runs.
    Refused(String),
}

/// The reason the model reads for a call the thread's owner declined.
pub(crate) fn declined_reason(feedback: Option<&str>) -> String {
    let error = match feedback.map(str::trim).filter(|text| !text.is_empty()) {
        Some(feedback) => format!("The person declined this call. Their feedback: {feedback}"),
        None => "The person declined this call.".to_string(),
    };
    json!({"ok": false, "code": "declined", "error": error}).to_string()
}

/// The reason a plain "no" from the person carries (`bridge`).
pub(crate) const DECLINED: &str = "The user declined this call.";

/// A route call nobody approved (the ask timed out, the turn was gone): the
/// bridge's own reason, never "the person declined".
pub(crate) fn not_approved_reason(reason: &str) -> String {
    json!({"ok": false, "code": "not_approved", "error": reason}).to_string()
}

type Key = (SessionGrant, String);

struct Entry {
    at: Instant,
    arguments: Value,
    decision: HeldDecision,
}

#[derive(Default)]
struct Held {
    /// Sessions whose CLI asks before each call, since when.
    asking: HashMap<SessionGrant, Instant>,
    entries: HashMap<Key, VecDeque<Entry>>,
}

impl Held {
    fn expire(&mut self, now: Instant) {
        self.asking
            .retain(|_, at| now.duration_since(*at) < DECISION_TTL);
        self.entries.retain(|_, queue| {
            queue.retain(|entry| now.duration_since(entry.at) < DECISION_TTL);
            !queue.is_empty()
        });
    }
}

#[derive(Default)]
pub(crate) struct DecisionLedger {
    held: Mutex<Held>,
}

impl DecisionLedger {
    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        // A poisoned map only follows a panic elsewhere; its entries are intact.
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `grant`'s CLI asks before each call (Codex): from now on a
    /// computer-use call of it must find its own entry or is refused.
    pub(crate) fn asks_each_call(&self, grant: &SessionGrant) {
        let now = Instant::now();
        let mut held = self.held();
        held.expire(now);
        held.asking.insert(grant.clone(), now);
    }

    /// Hold `decision` for the call of `name` with `arguments` from
    /// `grant`'s session.
    pub(crate) fn hold(
        &self,
        grant: &SessionGrant,
        name: &str,
        arguments: Value,
        decision: HeldDecision,
    ) {
        let now = Instant::now();
        let mut held = self.held();
        held.expire(now);
        held.entries
            .entry((grant.clone(), name.to_string()))
            .or_default()
            .push_back(Entry {
                at: now,
                arguments,
                decision,
            });
    }

    /// The decision for this call of `name` with `arguments` from `grant`'s
    /// session, taken: the oldest entry with the same arguments. A session
    /// that asks before each call gets [`NOT_ASKED_REFUSAL`] when none
    /// matches; `None` for a call nothing was held for (another CLI, or a
    /// tool decided only at call time).
    pub(crate) fn take(
        &self,
        grant: &SessionGrant,
        name: &str,
        arguments: &Value,
    ) -> Option<HeldDecision> {
        let key = (grant.clone(), name.to_string());
        let mut held = self.held();
        let asking = held.asking.contains_key(grant);
        let taken = held.entries.get_mut(&key).and_then(|queue| {
            // Never skipped for its age: a late call is decided as its ask was.
            // Among equal arguments a refusal goes first: equal calls are
            // the same action, so the counts come out the same, and an old
            // allow Codex never used can never beat a newer decline.
            let same = |entry: &Entry| entry.arguments == *arguments;
            let at = queue
                .iter()
                .position(|entry| same(entry) && matches!(entry.decision, HeldDecision::Refused(_)))
                .or_else(|| queue.iter().position(same))?;
            queue.remove(at).map(|entry| entry.decision)
        });
        if held.entries.get(&key).is_some_and(VecDeque::is_empty) {
            held.entries.remove(&key);
        }
        let ledgered = asking || held.entries.contains_key(&key);
        match taken {
            Some(decision) => Some(decision),
            None if ledgered && decided_at_ask(name) => {
                Some(HeldDecision::Refused(NOT_ASKED_REFUSAL.to_string()))
            }
            None => None,
        }
    }

    /// The run is over: its held decisions go with it.
    pub(crate) fn clear_run(&self, thread: &ThreadId, run_id: &str) {
        let mut held = self.held();
        let of_run = |grant: &SessionGrant| grant.thread_id == *thread && grant.run_id == run_id;
        held.asking.retain(|grant, _| !of_run(grant));
        held.entries.retain(|(grant, _), _| !of_run(grant));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(run: &str) -> SessionGrant {
        SessionGrant {
            thread_id: ThreadId::new("t").unwrap(),
            run_id: run.into(),
        }
    }

    const CLICK: &str = "computer_use_click";

    fn refused(reason: &str) -> Option<HeldDecision> {
        Some(HeldDecision::Refused(reason.into()))
    }

    /// Each held decision decides exactly one call of its tool, arguments
    /// and run, oldest first; another tool or run is untouched; a turn's end
    /// drops its run's entries.
    #[test]
    fn each_decision_decides_one_call_of_its_tool_arguments_and_run() {
        let ledger = DecisionLedger::default();
        let a = json!({"x": 1});
        ledger.hold(
            &grant("r1"),
            CLICK,
            a.clone(),
            HeldDecision::Refused("first".into()),
        );
        ledger.hold(
            &grant("r1"),
            CLICK,
            a.clone(),
            HeldDecision::Refused("second".into()),
        );
        ledger.hold(
            &grant("r2"),
            CLICK,
            a.clone(),
            HeldDecision::Refused("other run".into()),
        );
        assert_eq!(
            ledger.take(&grant("r1"), "computer_use_type_text", &a),
            None
        );
        assert_eq!(ledger.take(&grant("r1"), CLICK, &a), refused("first"));
        assert_eq!(ledger.take(&grant("r1"), CLICK, &a), refused("second"));
        assert_eq!(ledger.take(&grant("r1"), CLICK, &a), None);
        ledger.clear_run(&ThreadId::new("t").unwrap(), "r2");
        assert_eq!(ledger.take(&grant("r2"), CLICK, &a), None);
    }

    /// Codex's swap: `click(A)` is refused at its ask (read-only on), the
    /// person turns read-only off, `click(B)` is allowed; B's call arrives
    /// first. Each call takes its own decision: B runs, A stays refused.
    /// Under a FIFO by tool name B took A's refusal and A ran unasked.
    #[test]
    fn parallel_calls_take_their_own_decisions_in_any_order() {
        let ledger = DecisionLedger::default();
        let session = grant("r1");
        ledger.asks_each_call(&session);
        let a = json!({"x": 1, "y": 2});
        let b = json!({"x": 300, "y": 40});
        ledger.hold(
            &session,
            CLICK,
            a.clone(),
            HeldDecision::Refused("read-only".into()),
        );
        ledger.hold(&session, CLICK, b.clone(), HeldDecision::Allowed);
        assert_eq!(
            ledger.take(&session, CLICK, &b),
            Some(HeldDecision::Allowed)
        );
        assert_eq!(ledger.take(&session, CLICK, &a), refused("read-only"));
    }

    /// In a session that asks before each call, a computer-use call nothing
    /// was decided for (or whose arguments differ from every ask) is
    /// refused, never handed to the weaker call-time check; other tools and
    /// other sessions are untouched.
    #[test]
    fn an_unasked_call_is_refused_in_a_session_that_asks() {
        let ledger = DecisionLedger::default();
        let session = grant("r1");
        ledger.asks_each_call(&session);
        ledger.hold(&session, CLICK, json!({"x": 1}), HeldDecision::Allowed);
        assert_eq!(
            ledger.take(&session, CLICK, &json!({"x": 2})),
            refused(NOT_ASKED_REFUSAL)
        );
        assert_eq!(
            ledger.take(&session, "computer_use_screenshot", &json!({})),
            refused(NOT_ASKED_REFUSAL)
        );
        assert_eq!(ledger.take(&session, "t3_thread", &json!({})), None);
        assert_eq!(ledger.take(&grant("claude"), CLICK, &json!({})), None);
        assert_eq!(
            ledger.take(&session, CLICK, &json!({"x": 1})),
            Some(HeldDecision::Allowed)
        );
        ledger.clear_run(&ThreadId::new("t").unwrap(), "r1");
        assert_eq!(ledger.take(&session, CLICK, &json!({})), None);
    }

    /// A call that arrives long after its ask is still refused: age never
    /// hands it to the weaker call-time check.
    #[test]
    fn a_late_call_is_still_refused() {
        let ledger = DecisionLedger::default();
        let long_ago = Instant::now()
            .checked_sub(Duration::from_secs(10 * 60))
            .unwrap();
        ledger
            .held()
            .entries
            .entry((grant("r1"), CLICK.to_string()))
            .or_default()
            .push_back(Entry {
                at: long_ago,
                arguments: json!({}),
                decision: HeldDecision::Refused("refused at the ask".into()),
            });
        assert_eq!(
            ledger.take(&grant("r1"), CLICK, &json!({})),
            refused("refused at the ask")
        );
    }

    #[test]
    fn a_decline_reads_as_the_persons_with_their_feedback() {
        let plain: Value = serde_json::from_str(&declined_reason(None)).unwrap();
        assert_eq!(plain["code"], "declined");
        assert_eq!(plain["error"], "The person declined this call.");
        let said: Value = serde_json::from_str(&declined_reason(Some(" use the menu "))).unwrap();
        assert_eq!(
            said["error"],
            "The person declined this call. Their feedback: use the menu"
        );
    }

    /// An allow Codex never used is never taken ahead of a newer decline of
    /// the same call.
    #[test]
    fn a_stale_allow_never_beats_a_newer_decline() {
        let ledger = DecisionLedger::default();
        let session = grant("r");
        ledger.hold(&session, CLICK, json!({"x": 1}), HeldDecision::Allowed);
        ledger.hold(
            &session,
            CLICK,
            json!({"x": 1}),
            HeldDecision::Refused("declined".into()),
        );
        assert_eq!(
            ledger.take(&session, CLICK, &json!({"x": 1})),
            refused("declined")
        );
    }
}
