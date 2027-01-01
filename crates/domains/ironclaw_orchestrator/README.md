# ironclaw_orchestrator

The engine that owns every orchestrated thread: a Rust port of the t3code
Hermes plugin's orchestrator v2 (T3 Code's orchestration model). It holds the
delegation tree, the durable per-thread queue, turn admission for automatic
turns, forks and merge-back, Stop propagation, restart continuation and
usage-limit resume. Turns run on `TurnRuntime` implementations; IronClaw's
agent loop is the first (`ironclaw_assistant::orchestration`).

- **Family / layer:** `domains` / `substrates` · **Package:** `ironclaw_orchestrator`
- **Use this when:** you change orchestration semantics (tasks, queue, holds,
  forks, recovery) or add a runtime (stage 4 CLI drivers implement `TurnRuntime`).
- **Don't use this when:** you change transcripts (`ironclaw_threads`), turn
  admission inside one runtime (`ironclaw_turns`), or schedules
  (`ironclaw_triggers` routines: there is no second scheduler).

## Public surface

- `engine::Engine` — `open(store, default_runtime)`, `register_runtime`,
  `start(period)` (2 s tick while busy; idle it sleeps to the next durable
  deadline, at most 30 s, and any store write wakes it — `tick_pacing`),
  `tick`, `prepare_for_shutdown`, the product
  hooks `on_user_prompt` / `on_user_stop` / `ensure_thread` /
  `take_next_message_context`, and the operations behind the tools and
  routes (`delegate`, `task_status`, `task_list`, `cancel_task`, `queue_*`,
  `send`, `runs`, `fork`, `merge_back`, `lineage`, `capabilities`, `status`).
  It implements `runtime::TurnEventSink`. Steering follows t3code:
  every input (user send, `t3_thread send`, `t3_queue promote`, deferred
  steers, automatic steers, queue drains) goes through one per-thread
  admission path (`admission`): a durable delivery row in `orch_queue`
  (monotonic `seq`) is inserted or claimed by compare-and-set before any
  runtime call and settled after it, so one message is never sent twice
  across fallbacks. Runtime callbacks never take that lock; they record
  facts. Each steer attempt gets a `SteerId` and an `orch_steers` row
  ("Steer · waiting to be read" until `steer_updated` reports it read, on
  runtimes with `reports_steer_reads`). Stop is recorded against its run
  (`orch_run_stops`) and checked on every attempt and fallback; readiness
  (`turn_ready`) is recorded per run and wakes delivery from its own task.
  A steer still unread once its run ended is requeued, in one transaction,
  ahead of messages enqueued after it; after a Stop it becomes a "Steer
  delivery not confirmed" notice. Boot settles claims a crash left (an
  in-flight steer becomes unconfirmed, never replayed). `NotReady` steers
  wait as deferred queue items; `TurnEnded` ones start the next turn right
  away. Unattended input (an unattended run's message, a schedule's
  queued fire) joins a running turn only when that turn is unattended with
  exactly the sender's declared computer-use reads
  (`Engine::keeps_out_of_turn`); otherwise it waits as its own turn. A
  run nobody started by hand never takes a person's turn or hold from
  them, each refusal model-visible: its restart (`t3_thread send
  mode=restart`, `t3_queue promote how=restart`; checked in
  `attempt_steer`) is refused (`restart_refused`) unless both it and the
  words may join the running turn; its `t3_task cancel` is refused
  (`cancel_refused`), checked under `dispatch` across the child thread and
  every thread beneath it, while any of them runs a turn not surely
  unattended, carries a hold the person put (a hold, a Stop), or carries
  a quit's `Interrupted` hold over a thread that is not surely an
  unattended run's (`Engine::thread_surely_unattended`: its running turn
  named by the mark or, idle, its last logged run named by it; a quit
  over the run's own subagent run does not refuse it). A task cancel
  never replaces a person's own `User` hold with `Cancelled`, and a remote
  task's cancel carries the canceller's mark, OR-ed with the launch's
  (`orch_remote_tasks.cancel_unattended`), unless a person asked it too
  (`cancel_attended`): a person's ask always goes out attended and ends
  the task here at once. An unattended remote cancel waits for the other
  computer's answer (`awaits_remote_cancel`, within the cancel grace)
  instead of ending the task here, and one it refuses (`cancel_refused`
  in a successful answer) is withdrawn: the task stays live and
  followed, its cancel cleared and the refusal on its `error` (`t3_task
  status`). A refusal never withdraws a person's ask: one made while the
  unattended cancel was out is sent again at once, attended, and a
  refused attended cancel ends the task here as before. Its `t3_thread merge_worktree |
  remove_worktree` is refused (`worktree_refused`) unless the thread is
  surely an unattended run's (the same check). Its
  `t3_queue release` of a hold the person put (a hold, a Stop) or a quit
  left (`Interrupted`) is refused (`release_refused`), and its own hold
  never replaces one already there. Its `t3_queue edit | remove | reorder
  | promote` act only on items an unattended run queued
  (`orch_queue.unattended`) or a schedule's own fire; anything a person or
  an attended agent queued is refused (`queue_refused`); its `clear`
  cancels only those items and reports how many it kept; its `reorder`
  never puts its item ahead of one it may not touch that was ahead of it.
  "May an unattended caller touch this turn" (join, restart, cancel) asks
  `UnattendedRuns::run_surely_unattended`: only a run the mark names; a
  start still waiting for its run, an unnamed run, and an unbound or
  unreadable mark (`Mark::Unbound`) may be the person's and answer no.
  "What may this run do" (`run_unattended`) still counts every doubt as
  unattended. A person's restart over an unattended start still waiting
  for its run turns that mark `Unbound`: nothing binds to the person's run
  and no declared reads reach it (it counts as unattended, without reads,
  until the person's next started turn). The engine's own follow-ups
  (auto-continue, a delegated result, a handoff) on an `Unbound` thread
  keep it `Unbound` (they may continue the person's turn), so no
  unattended caller may cut them. The person's own actions are not
  checked. A
  person's "send now" of a fire puts it at the head of the queue, and it
  starts once that turn ends even past a hold the person put on the queue
  (`orch_queue.send_next`; every other item stays held; a Stop, or the
  person's hold after it, takes it back). A fire
  sent now on an idle thread starts as its own unattended turn with its
  reads (`deliver_queued`), and its steer row keeps them
  (`orch_steers.declared_reads`). Delegated results and context handoffs steer a busy parent only
  when its runtime's `steer_interrupts_tools` is false.
  Each tick wakes threads one by one (queue drains, results, handoffs,
  restart and usage-limit continuations; due schedules likewise): a wake
  that fails is backed off per thread and path (`wake_backoff`, 15 s
  doubling to 10 min, after t3code's `_idle_session`) and the pass goes
  on, so one thread no runtime can start never holds back another
  parent's results. Any turn starting on the thread clears its back-off.
  A peer link's hidden parent (verified through `orch_link_origins`)
  never receives result turns, even for a child's late reply.
  The same per-item isolation covers cancels, steer recovery, deferred
  steers, goal checks and request expiry. Once a runtime accepted a wake
  (a turn started, a steer landed), bookkeeping writes are logged on
  failure and boot repair reconciles any interrupted claim.
  `profile_runtime::UserTurn` is the typed delivery (started / steered /
  queued / restarted); `Engine::user_turn_once` answers a retried client
  action id without reaching the runtime again.
- `care`: the projects Nova sees through until they are merged and pushed
  (`orch_care`, her steps in `orch_care_steps`), how her decision is read, and
  `Engine::landing`, what git says of how far a thread's work is out. One
  without a worktree from ZLO may have made a branch by itself: a commit made
  in a turn of its own tells (`Store::made_branch`). A
  decision is kept only for the round it was made in
  (`Store::care_decided`): the person's word meanwhile drops it. The product
  tier asks and acts (`ironclaw_assistant::orchestration::nova_tools::care`).
- `profile_reach::ProfileReach` — read-only: what a new thread of a profile
  gets on this computer (provider and model by the same `starting_route` a
  thread takes, whether that is signed in, access, own files, worktrees). Nova
  reads it before she hands work out (`mission_read` what=place); it places
  nothing. `Engine::named_model` finds the provider and model a person means
  by "opus 5.6" or "codex", for a profile she makes (`mission_profile`).
- `runtime::TurnRuntime` — the runtime seam (create thread, start turn,
  steer, cancel, history, optional native fork, catalog, and
  `thread_action` for runtime-native operations — Codex review and
  compaction; `Engine::thread_action` answers `busy` while a turn runs) with
  `RuntimeCapabilities { native_fork, steer_in_turn,
  reports_restart_cuts }` and
  `TurnOutcome { status, final_text, error, usage: TurnUsage,
  usage_limit_resets_at, cut_by_restart }`.
- `tools::TOOLS` + `Engine::call_tool` — `t3_capabilities`, `t3_delegate`,
  `t3_task`, `t3_thread`, `t3_queue`, `t3_schedule`, `t3_request_secret`,
  `t3_environment_link`, `zlo_script` schemas and dispatch. Every tool but the
  last three takes `environment` (a linked machine's id or label; `t3_delegate` also
  `auto`) and then runs there. A task view of a task still running carries
  `next` (as t3code's does) for the thread its result goes to: completion
  wakes that thread, so the model ends its turn instead of polling (pending
  cancels and usage-limit parks get their own step). `prompts/delegation.md`
  follows t3code's orchestration block: short imperative rules, one per
  known failure.
- `peer` — several machines. Linking side: `Engine::set_peer_links`, tool
  forwarding, remote delegation (a local task without a child thread, an
  `orch_remote_tasks` row, and a follower on the tick that polls the remote
  task, backs off while unreachable, carries Stop across via
  `cancel_pending`, and finalizes the task here), and `environment: auto`
  load balancing (`resources::probe` × each link's `BalancePreference`).
  Receiving side: `PeerReceiver` (`PeerToolHandler`) — one hidden parent
  thread per link (`peer-link-<device>`), so a link's tasks are its children;
  below full access every thread-targeting call is fenced to threads the
  link started, schedules are refused, linked calls never hop further, and
  `orch_link_origins` clamps read-only link work to "ask first" while
  `Operate` and `Full` links honor the thread's profile approval mode
  directly (so a profile running on Full access runs without prompting). The hidden parent takes no turns
  (`link_parent`), has no inbox row, and gives each calling thread
  (`caller_key`) its own share of the task cap (`peer_receiver`).
  `peer_arrive`: a delegation's `workspace` becomes a worktree of a local
  checkout holding its base commit (else `workspace_unsupported`, and the
  caller resends without it, saying so), `attachments` are staged for the
  child, and `t3_task action="changes"` / the status's `work` send the
  child's edits back for `peer_land`. `peer_remote`: the caller keeps the
  remote child's `awaiting` (task `waiting_for_input`, inbox `NeedsInput`),
  exposes `environmentId`/`remoteThreadId`/`remoteTaskId` in task views, and
  follows a follow-up's late reply back. `thread_reads`: `t3_thread
  action="list"` / `"read"`, fenced like every other link call.
- `agent_requests` — `t3_request_secret` / `t3_environment_link`
  (`orch_agent_requests`, never a value) and `AgentRequestService` for the
  clients that answer them. Secrets go to the host's `SecretVault`: a one-use
  `secretref:` a tool spends (`t3_schedule` signature `secret_ref`), or an
  owner-only file deleted after 24 h. `op://` answers are read once through
  the vault's `SecretReferenceReader`.
- `store::Store` — the `orch_*` tables (ADR 0005).
- `handoff` — bounded portable context and merge-back deltas.
- `profiles` — stage 3 profile records (`ProfileOwner`, `ProfileRecord`,
  slug and settings validation) and their `Store` methods. Settings are the
  `ironclaw_product_contracts::profiles::ProfileSettings` wire shape.
- `schedules` + `schedule_webhooks` — `t3_schedule`: clock schedules fire
  on the engine tick through the host's `SchedulePlanner`; `{type:'webhook'}`
  schedules fire per request to their loopback URL
  (`/api/orchestrator/webhooks/<id>.<token>`, mounted by composition) with
  optional HMAC-SHA256 signatures, request placeholders in the prompt and
  the planner's unattended-prompt scan on the rendered text. A run posts
  into the schedule's thread, or into a fresh thread per run
  (`bind_to_current_thread=false`) on the same runtime, profile and model.
  The desktop's Automations page reads the same rows through
  `schedule_list_for` (webhook URLs masked), previews specs
  (`schedule_preview`), and reveals or rotates a webhook's signing secret
  (`schedule_reveal` / `schedule_rotate_secret`) only on explicit request;
  each row records its last run's thread and the last webhook request's
  outcome (only requests bearing the URL's token are recorded).
  The model (`t3_schedule`) may add a signature to an unsigned webhook but
  never replace, regenerate or remove an existing one (`ScheduleAuthority`);
  `signature: null` removes it on the owner's path.
  `schedule_kinds` holds what needs no planner: `{type:'manual'}` (run now, or
  its script's `zlo.again`), `{type:'event', on:'turn_completed'|'turn_stopped',
  thread?}` (never for a turn nobody started by hand) and a script's intervals
  from 5 000 to 60 000 ms; a prompt's start at 60 000.
- `games` — the tool `zlo_game`: a game under development on this computer
  (`ironclaw_product_contracts::games`; the lane `ironclaw_game` is the
  bridge). The host plugs it in with `Engine::set_game_bridge` (first call
  wins); without it the tool answers `games_unavailable`. The engine adds the
  caller's thread and folder and knows nothing else of games. Never over a
  link. Contract: `docs/internal/reborn/contracts/game-bridge.md`.
- `scripts` — programs in Blood that work without a model
  (`ironclaw_host_api::script`; the lane `ironclaw_script` compiles and runs
  them). The host plugs in `Engine::set_script_runner` (first call wins) and
  `Engine::add_script_ops` (same id replaces); without a runner scripts answer
  `scripts_unavailable`.
  - **The tool** `zlo_script`: `run` (one program inside a turn, 120 s, at most
    600), `check`, `tools`, `guide`. It never runs over a link, and not in a
    thread held to ZLO's own tools (Nova).
  - **Uses** (`uses`): `sh`, `http:<host>`, `http:*`, `tool:<name>`, `inbox`,
    `notify`, `wake`. Read from the program's text and joined with the `uses`
    passed beside it; everything else is refused with `not_declared`. No use
    opens `zlo_script`, `t3_request_secret` or `t3_environment_link`, and a
    script cannot give an automation a script.
  - **Script automations**: a schedule with `script` in place of `prompt`,
    compiled before it is stored. A run works off the tick for at most 10
    minutes, one per automation and 8 in all; a slot that comes due meanwhile is
    let go, a webhook then answers 503. `Engine::schedule_runs` lists the runs:
    quiet ones (no output, log or wake) are counted into one row
    (`quietCount`), one a restart cut reads `cut`. `zlo.again` is stored at
    once and wins when it is sooner than the clock's next slot. A script wakes
    its agent through the queue, unattended, after the unattended-prompt scan,
    at most 5 times a run.
  - Three failures in a row pause the automation and post
    `prompts/script_repair.md` to its thread once. A run nobody started by hand
    (that one too) never makes, changes, switches on or runs a script
    automation: the person has to be there.
  - Config sync carries the program in the definition's `spec.script`, so a ZLO
    from before scripts refuses that one automation and not the whole exchange.
- Reverting a turn inside a runtime's own session (Codex `thread/revert`)
  is a follow-up, deliberately not a `ThreadAction` yet: paired with the
  app's file restore it needs a crash-safe two-phase record (intent pending
  → confirmed, reconciled when the session reopens), retries that do not
  inherit an earlier failure, the session held until the files are
  restored, and a checkpoint bound to the exact turn it was taken for.
- `cli_approvals` — `orch_cli_approvals`, the durable record of CLI tool
  approvals the `ironclaw_cli_providers` bridge asks; open rows are closed
  as `interrupted` when the engine opens.
- `session_imports` — the terminal-session import ledger: `record_imported_thread`
  writes the thread, its ledger row and a settled, seen inbox record in one
  transaction (`INSERT OR IGNORE`, so reruns change nothing and a deleted
  thread is never recreated); `advance_import` moves the watermark and keeps
  a still-settled, never-continued thread settled. Session parsing lives in
  `ironclaw_cli_providers::session_import`.
- `goals` — `orch_goals`; the active goal rides every turn
  (`TurnInput.goal`, and the profile SOUL context on IronClaw's loop). A goal
  may carry a check (`check_*` columns, added in place on open; older goals
  read with none).
- `goal_checks` — goals that are verified: a completed turn on any runtime
  arms the goal's check; the tick runs it on an idle, unheld thread through
  the host's `GoalCheckRunner` (`Engine::set_goal_check_runner`; composition
  wires the shell's process port and approval settings). Ask first asks once
  per command (or every run under a per-tool `ask_each_time`), a disabled
  shell refuses. Exit 0 marks the goal done; non-zero queues a bounded
  follow-up (`Author::System`) on the thread's queue until `max_attempts`,
  then the check needs the person. Each change to a check is a new
  revision: "Run check now" must name the revision it approves, and only the
  execution in flight (its run id) may record a result; a failure and its
  follow-up commit in one transaction. Launches happen under `dispatch` and
  the goal-check gate (a starting turn's cancel takes only the gate);
  Stop and a starting turn cancel a run (back to `pending`), automatic turns
  wait for it, shutdown cancels it and boot runs it again. A folder that
  cannot be resolved blocks the check instead of falling back. At most four
  run at once.
- `efforts` — the reasoning effort of a turn: the thread's pick
  (`orch_thread_efforts`), else `medium` where its model offers it
  (`DEFAULT_EFFORT`), on every runtime but a provider's cloud. Nova may set
  one of `NOVA_EFFORTS` for work she starts, never the lightest or heaviest.
- `worktree` — worktree isolation: `t3_delegate isolation='worktree'` (and
  `Engine::start_worktree` for a user thread) runs `git worktree add -b
  zlo/<slug>-<id>` from the thread folder's HEAD, records a
  `WorktreeBinding` in `orch_worktrees` and hands its path to every turn as
  `TurnInput.work_dir` (runtimes opt in with `supports_work_dir`; admission
  and route switches refuse runtimes that do not). A `shared` child of a
  worktree thread works in that worktree (`orch_worktree_shares`) without
  owning it. A child's task end settles it (clean and on its branch →
  removed with its branch, else kept); `t3_thread worktree_status |
  merge_worktree | remove_worktree` act on it. `.zlo/worktree.toml`
  `on_create` / `on_settle` hooks are snapshotted from the source checkout
  and run only once the person approved that exact content through the
  `HookApprover` gate; a script longer than the gate shows in full
  (`HOOK_SCRIPT_MAX_CHARS`) is never offered. Approvals are keyed by the
  repository's identity (git dir device+inode and root commits) and the
  content hash (`orch_worktree_hook_approvals`), never by path. Git and the
  approved hooks run through the host's `HostCommandRunner`
  (`Engine::set_worktree_host`; composition wires the host process port and
  the CLI bridge as approver). Shared children bind to the binding row
  (`orch_worktree_shares.owner_binding`), so a recreated worktree never
  becomes theirs. A new project (`mission.start`) of a profile whose folder
  is the top of a repository gets one by default (`Engine::own_worktree`,
  `Settings::own_worktrees`, per start `own_worktree`), branched from
  `origin`'s default branch, or from the local one when that has commits
  `origin` lacks; where it cannot have one it starts in the folder. Its
  agent is told each turn where it is. `Engine::unmerged_projects` lists the
  ones whose branch is not in the default branch yet.
- **Git trust boundary.** Orchestration git runs with the repository's hooks
  and fsmonitor off and with every network path closed
  (`GIT_NO_LAZY_FETCH=1`, `protocol.allow=never`, ssh/askpass/credential
  helpers neutralized): a missing object fails the command. The one
  exception is a user thread's new worktree, which first fetches `origin`'s
  default branch (8 s at most, best effort, no prompt, and not at all when
  the repository's own config names a transport program). The
  repository's own local config (`.git/config`) is trusted: filters
  (smudge/clean, e.g. git-lfs) and merge drivers named in `.gitattributes`
  run as configured, because they can only be defined in that local config,
  which a clone never brings — the same trust the person gives their own
  git.

## Tables

`orch_threads` (thread registry: scope, nullable `profile_id`, runtime,
route, turn state), `orch_tasks`, `orch_queue`, `orch_holds`,
`orch_transfers`, `orch_recoveries`, `orch_live_work`, `orch_turns`
(per-turn status and usage), `orch_profiles` (per user: settings JSON,
`archived_at`; last use and thread count derive from `orch_threads`),
`orch_settings`, `orch_meta`, `orch_schedules`, `orch_script_runs` (never deleted, not
even with their automation; a counted quiet run leaves its row as the
automation's `spare` one for the next run), `orch_script_state` (what programs
keep, per `schedule:<id>` or `thread:<id>`: 256 keys of 64 KiB), `orch_inbox`, `orch_goals`,
`orch_cli_approvals`, `orch_session_imports` (imported terminal sessions: caller, source, native session id → thread, file watermark), `orch_session_import_state` (per-user import settings and last run), `orch_worktrees` (append-only; a thread's newest row is
its binding), `orch_worktree_hook_approvals`, `orch_worktree_shares`, `orch_child_settles`
(owed child settles, see Invariants; `Store::upgrade_worktree_schema` brings older databases up in place; the
path-keyed `orch_worktree_hook_trust` of an earlier build is left unread). First open imports
the legacy `ironclaw_threads` thread records once (marker
`legacy_threads_imported_v1`).

The schema carries its own version in `orch_meta` (`schema_version`,
`store_schema::CURRENT_SCHEMA_VERSION`; never `PRAGMA user_version`, which the
filesystem owns). A database at the current version skips every schema batch
and upgrade routine on open; an older or unstamped one runs them all and is
stamped last; a newer one is refused. **Any schema change bumps the
version** — a test pins the schema's fingerprint to it. Rollback: an older
build ignores the key and re-runs its idempotent schema.

## Invariants

- A turn's start writes the running state and its `orch_live_work` marker in
  one transaction (`Store::start_turn`); its end writes the turn log, the
  ended state and the removal of that run's marker in one
  (`Store::end_turn`). A late end of an older run never removes a newer
  run's marker. Boot idles a thread left running, since before the engine
  opened, with no marker (runtimes that report their own restart cuts keep
  theirs).
- Automatic turns start only on an idle, unheld thread, decided under the
  dispatch lock Stop also takes.
- A start holds `dispatch` across the runtime's `start_turn`, and for
  IronClaw's loop that commits to the process journal, which waits for the
  observers that call the turn event sink: no turn event callback waits on
  `dispatch`. `turn_started` cancels a goal check under the goal-check gate
  only; `turn_finished` settles a delegated child's task inside
  `worktree::in_turn_event`, where settling the child's own worktree
  (`reserve_worktree`) takes `dispatch` only when it is free. `finalize`
  settles the worktree before its one terminal write (which also carries
  the turn's usage), so when a start holds the lock nothing was written:
  the settle is owed in `orch_child_settles` with the turn's outcome and
  paid from a task of its own (which waits for the start), by the tick, or
  by the next engine after a quit or crash. A child that owes a settle owes
  its later turn ends behind it, and a child running again keeps them owed
  until that turn ends (`worktree::in_owed_settle`), so its turns settle in
  order and never around a running turn. Paid rows are marked, never
  deleted; a row whose outcome cannot be read is marked paid with a `note`
  and fails its task ("settle record unreadable"). Whether the child runs
  again (a restart continuation, or Continue after a quit: its
  `Interrupted` hold) is recorded at the turn end, never read when the
  settle is paid. A settle is paid exactly once: every turn end has a
  settle key (`settle_<turn log id>`, kept on its owed row), every task write a settle makes (the
  terminal write, a wait, a late reply, an owed turn's usage) records it
  in `orch_tasks.settle_key`, and a settle whose key the task already
  carries writes nothing, so a retry after an error that followed its
  write, or a re-payment after its paid mark failed, never counts usage
  twice nor sends the turn's text again as a late reply. The terminal
  write and the result's transfer are one transaction. A store error at
  the turn end never skips the turn's other steps (goal
  check, listeners, memory; an unreadable hold reads as none, so the task
  settles as not resumed and a later Continue's turn is a late reply). An
  owed check that fails defers the settle (owed behind any earlier one,
  so order holds). A direct settle that fails, or an owe that fails, is
  retried from memory (`SettleRetries`, one worker per child): 5
  attempts, back-off 200 ms doubling, while the task exists (an unreadable
  task is retried, not taken as ended); each attempt owes the settle
  behind an earlier owed one when the check reads, and settles directly
  when none is owed. While a child has a settle retried from memory, its
  later turn ends queue behind it there, in order, never settling ahead
  of it. Retries that give up make a last attempt to owe the settle
  durably; when that fails too, the child's queue stops there (the turn
  ends behind it are dropped, logged at warn, never settled directly
  ahead of the lost one) and the sweep below settles the task from the
  child's last turn. One case is best effort: the last attempt, if the owed check
  still cannot be read, settles directly (it may land ahead of an earlier
  owed turn, which then arrives as a late reply). A settle lost anyway (a
  quit before its retries land, a store down throughout) is found by the
  tick (`sweep_lost_child_settles`): a running task whose child has been
  idle for 60 s with a turn ended since the task started, nothing owed,
  retried or being drained, no turn end of it in flight
  (`TurnEndsInFlight`: from its turn log row until its settle lands or is
  handed to an owed row or a retry, so a replayed old turn end at boot is
  never settled around), and no restart, usage-limit resume or quit's
  hold pending is settled from the child's last turn log row (8 per
  tick), under the same key a live settle of that turn uses, so whichever
  lands second writes nothing. An owed settle paid after its task already ended adds its
  turn's usage to the task (the terminal write did not carry it); a
  direct settle of an ended task adds none (that turn ran after the
  task's end). A drain that finds another drain running, the child
  running again, or its pass cap reached is a deferral: only an error
  grows the tick's back-off. A drain repeats until no row is owed (bounded), so
  rows owed while it ran are paid by it. Still open:
  `child_settle_drains` and `SettleRetries` are per process, so two
  engines on one database can pay one owed row at the same time (its
  settle key keeps the second from writing again unless both read the
  task before either wrote); and a Stop between
  the deferral and the payment ends the task cancelled, not completed (the
  finished turn's text is its result, or a late reply when the tick's
  cancel enforcement finalized it first). Rollback: a binary from before
  `orch_child_settles` ignores owed rows (the task stays live until the
  child's next turn end settles it); after upgrading again the owed first
  turn is paid and arrives as a late reply behind whatever settled
  meanwhile. A binary from before settle keys ignores
  `orch_tasks.settle_key` and `orch_child_settles.settle_key` (added
  columns); rows it owes carry no key and are paid under `owed_<id>`.
- A task reaches a terminal state exactly once (conditional updates).
- Stop and cancel write durable intent across the whole subtree before
  enforcing it.
- Restart continuation fires at most `MAX_CONTINUATION_CHAIN` (3) times in a
  row, never after a newer user message, a Stop, or six hours. It covers
  crashes only: a clean quit (`prepare_for_shutdown`, called from the
  runtime's shutdown) holds running threads as `interrupted`, their child
  tasks stay live, and nothing runs until the user releases the hold
  (Continue), which resumes the cut turn before the queue drains.

- Every subagent is an orchestrator thread (`t3_delegate`). Two kinds:
  `context: "inherit"` (a subagent on the caller's task: the parent's
  conversation rides ahead of the brief as a portable handoff, same profile)
  and `context: "brief"` (default: a side task, `target.profile` allowed).
  Runtimes switch off their agents' own subagent tools and add
  `tools::DELEGATION_PROMPT` (`prompts/delegation.md`) to the system prompt;
  IronClaw's loop (native API models) hides `builtin.spawn_subagent` on
  orchestrated turns and carries the same prompt in the turn's SOUL.md
  context.

- Worktree work is never lost: nothing runs with `--force` and nothing is
  committed for anyone; uncommitted changes block merge and removal, a HEAD
  off its branch is archived, a branch with unmerged commits is kept (plus
  `refs/zlo/archive/<branch>`), and a merge that does not finish is rolled
  back and verified against the saved HEAD (`merge_rollback_failed` when it
  cannot be). Lifecycle steps hold a reservation taken under the dispatch
  lock, so no turn starts in a worktree being merged or removed, nor in the
  checkout a merge is writing into.

- A thread's profile is set once (`profile_id IS NULL` guard) and never
  changes; a thread without one runs as `default`. Delegated children inherit
  the parent's profile unless `target.profile` names another; forks keep it.
  Archiving a profile hides it from the list, its threads keep resolving it.

- A finished task's result is always written due for delivery; a
  `mode=wait` call that answers it inline acknowledges it, and the tick holds
  the card back only while a wait is registered (`WaiterGuard`, released
  however the call ends), and an answer acknowledges only once it is built.
  So a result goes inline or as a card, never neither; a tick that loaded
  the row just before an inline answer can rarely send both. Only the
  parent's `t3_task status` read acknowledges it; an ancestor looking in
  leaves it due to the child it belongs to.

## Open items

- A remote task's local copy ends `cancelled` once the far side accepts
  the cancel, while its child may still be stopping there
  (`peer::end_remote_cancel`); follow it to a confirmed stop instead.
- The local copy of a remote task does not carry the far side's
  usage-limit park (`Waiting`, reset time, resume setting), so its `next`
  says it is running.

## Check diagnostics

When check output exceeds the feedback budget, preserve early compiler
errors, panic sites and failed-test lines alongside the end of the captured
output. Compare the bounded excerpt with the previous attempt on the same
goal revision. A changed excerpt alone cannot establish that a test passed.
This reuses `check_output` and the existing approval and attempt limits.
Rollback needs no schema migration.

## Tests

```bash
cargo test -p ironclaw_orchestrator
cargo clippy -p ironclaw_orchestrator --all-targets -- -D warnings
```

## Garden placement

Nova resolves the profile and project. `placement` selects the subscription
CLI and model for eligible new repository work, including profile-initiated
delegations. The existing admission path enforces capacity and preserves
the selected thread route. Several hosted runtimes can serve one person. A
profile uses only the one it is mapped to whose `garden_local_provider` is its
default provider. With no such pair, or two of them, its portable work is
refused instead of moving to another account. Local turns are counted once for
all providers and never include hosted ones. Slots and quota pauses belong to
each hosted runtime (`placement::GardenLane`). A runtime that cannot pick a
model per turn says so with `garden_model`. See [Garden placement](../../../docs/internal/blood-desktop/garden-placement.md)
for host opt-in, access, pressure thresholds, queue behavior and rollback.
