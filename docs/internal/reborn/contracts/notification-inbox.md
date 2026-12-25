# Notification Inbox contract

The notification Inbox is durable product state: metadata only, with one
exception (automation notes, below). Record grammar,
recipient isolation, bounded retention, pagination, and orthogonal read,
resolved, and archived timestamps are owned by `ironclaw_notifications`.
Product eligibility and production belong to `ironclaw_assistant`; external
delivery attempts remain owned by `ironclaw_outbound`.

## Run outcome production

- The durable process journal is the source of truth. Delivery watchers do not
  manufacture run completion or failure facts.
- Only top-level, user-owned, thread-backed scheduled-trigger AgentTurn runs are
  eligible. Foreground WebUI runs, child runs, and ownerless runs do not create
  outcome Inbox items. Structured-output completions have no ordinary final
  assistant reply and are excluded; their terminal failures remain eligible.
- A completed run produces `run_completed` only after the thread service finds
  a finalized assistant message for the exact `turn_run_id`.
- `SuppressWhenNothingToReport` plus a durable `NothingToReport` outcome creates
  no completion item.
- Failed and recovery-required scheduled runs produce `run_failed` from their
  matching committed terminal transition.
- A failed external notification attempt may produce `delivery_failed`; it is
  not a run failure and never changes the process journal.
- IDs are derived from the run and outcome kind. Replay, retry, and restart
  therefore converge on the same record.
- Records are retained. Lifecycle cleanup means resolving or archiving, never
  deleting history.

## Automation notes

`automation_note` is the one kind that carries words: a title (at most 120
characters) and a body (at most 500), written by the person's own automation
script with `zlo.notify` (`docs/internal/plans/2026-12-25-blood-scripts.md`).
It is produced by `ironclaw_assistant::orchestration` for the script's thread
and always opens that thread. No other producer may use it, and no other kind
may carry a note.

- A reader from before the kind refuses an unknown one for the whole Inbox, so
  a note is stored as `run_completed` with the additive fields `kind_v2` and
  `note`, and its id ends in `:note`. After an older ZLO rewrote the Inbox the
  words are gone and the kind is recovered from the id.
- Unarchived notes fill at most half of the Inbox; publishing one more fails,
  so a talkative script never keeps an approval out.

## Verification

```bash
cargo test -p ironclaw_assistant run_outcome_observer
cargo test -p ironclaw_assistant --test run_delivery_contract triggered_timeout_notice_delivery_failure_records_failed
cargo test -p ironclaw_composition --features test-support --test trigger_poller_e2e scheduled_trigger_results_are_never_pushed_to_a_channel_across_restart
cargo test -p ironclaw_notifications
cargo test -p ironclaw_architecture_tests
```
