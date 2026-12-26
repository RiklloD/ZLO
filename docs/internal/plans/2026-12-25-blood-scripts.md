# Blood scripts: code mode and automations without a model

**Date:** 2026-12-25 · **Status:** being built · **Contract:** `crates/contracts/ironclaw_host_api/src/script.rs`

## What it is for

Two wishes, one mechanism.

1. **Code mode.** An agent that needs ten tool calls today makes ten round trips, and every answer
   lands in its context. With code mode it writes one short program that makes the calls, filters
   and joins the answers, and hands back only the result.
2. **Automations that cost nothing.** Watching a build, moving a snooze, checking a page: today an
   agent is woken each time to look. With a script the check runs by itself, on a clock, a webhook
   or an event, and an agent is woken only when there is something for it to do.

Both are a **program in Blood** that ZLO compiles, runs in a closed box, and answers calls for.

## Decisions

| Question | Decision | Why |
|---|---|---|
| A workflow entity of its own? | No. An automation (`orch_schedules` row, `t3_schedule`) carries a `script` in place of a `prompt`. | Clocks, webhooks, signatures, sync, "run now" and the Automations page exist already. "There is no second scheduler." |
| Where do agents meet it? | One new tool, `zlo_script`, in `ironclaw_orchestrator::tools::TOOLS`; and `script` on `t3_schedule`. | That list reaches ZLO's own loop *and* every CLI agent (Claude Code, Codex, ...) through the loopback MCP route. |
| Native program or WebAssembly? | Native. | Wasm needs `wasm-ld`, which a Mac with Apple's tools does not have; a native build needs only what building ZLO's app needs. |
| What keeps a script in? | Three layers: the script's package has `caps: []` and no `ffi`, so the compiler refuses any host access; the process is started with an empty environment in an OS sandbox where there is one (`bwrap`, `sandbox-exec`) and under resource limits; and every effect is a call the host answers or refuses. | Blood is pre-alpha and its ownership checker has known gaps: the compiler alone is not a boundary. |
| Who approves? | The call that carries the program (`zlo_script`, `t3_schedule`) passes the approval gate every tool passes. What the program may then reach is fixed at that moment: its **uses**. | A person approves what they can read. Data a script reads later cannot widen it. |
| Durable replay of half-done scripts? | No. A run cut by a restart is recorded as cut; the next slot runs it again. State lives in `zlo.kv`. | Simple to reason about; a monitor is idempotent by nature. |

## The parts

```
agent ── zlo_script / t3_schedule ──► orchestrator engine
                                        │  scripts/  (uses, host, runs, state, events)
                                        ├──► ScriptRunner  = lane `ironclaw_script` (compile, cache, run, box)
                                        │        └── the program, linked with the `zlo` SDK (Blood)
                                        └──► ScriptOps     = plugged in by the host
                                                 ├── assistant: plugins, inbox, notify
                                                 └── lane: http over `ironclaw_network`
```

### Protocol between host and program

One JSON object per line over the program's stdin and stdout. stderr is the runtime's trap text.

| Direction | Line | Meaning |
|---|---|---|
| host → program, first line | `{"input": <json>}` | what `zlo.input()` answers |
| program → host | `{"id": 1, "op": "sh", "args": {...}}` | a call; the program then reads one answer |
| host → program | `{"id": 1, "ok": <json>}` or `{"id": 1, "err": {"code": "...", "message": "..."}}` | its answer |
| program → host | `{"log": "text"}` | a line for the run's log; no answer |
| program → host | `{"out": <json>}` | the run's answer so far; the last one counts; no answer |
| program → host | `{"fail": {"code": "...", "message": "..."}}` | the program failed by itself; it exits 1 next |

The program is single-threaded and has at most one line in flight. Parallel work is one call:
`{"op": "batch", "args": {"calls": [{"op", "args"}, ...]}}` answers
`[{"ok": ...} | {"err": {...}}, ...]` in order; the host runs them together. The runner itself
splits a batch (at most 64 calls) and runs at most 16 at once. The runner also answers `sleep`
(`{"ms"}`, at most the time the run has left) and `now`
(`{}` → `{"ms": unix ms, "iso": "...Z", "local": "YYYY-MM-DDTHH:MM:SS", "offset_minutes": 60}`).
Every other op goes to `ScriptHost::call`.

### Operations

| op | args → answer | Declared use | Answered by |
|---|---|---|---|
| `tool` | `{"name", "input"}` → the tool's JSON | `tool:<name>` | engine (`t3_*`), then providers (`<plugin capability id>`) |
| `tools` | `{"query"?, "limit"?}` → `[{"name","description","input_schema"}]` | none | engine + providers |
| `sh` | `{"command", "timeout_ms"?}` → `{"code", "stdout", "stderr", "timed_out"}` | `sh` | engine, over the console's `HostCommandRunner`, in the thread's folder |
| `http` | `{"method"?, "url", "headers"?: {}, "body"?: str}` → `{"status", "headers", "body"}` | `http:<host>` or `http:*` | lane provider `HttpScriptOps` |
| `kv.get` `kv.set` `kv.delete` `kv.all` | `{"key"}`, `{"key","value"}`, `{"key"}`, `{}` | none | engine (`orch_script_state`) |
| `again` | `{"in_ms"}` → `{"at"}` | none | engine: the automation's next run |
| `stop` | `{"reason"?}` → `{}` | none | engine: switches the automation off |
| `wake` | `{"message"}` → `{"threadId"}` | `wake` | engine: a turn in the automation's thread (or a fresh one per its setting) |
| `inbox.list` | `{}` → `InboxListResponse` | `inbox` | assistant, over `INBOX_VIEW` |
| `inbox.mark` | `{"thread", "action", "until"?}` → `{"ok": true}` | `inbox` | assistant, over `INBOX_MUTATE_COMMAND` |
| `notify` | `{"title", "body"?}` → `{}` | `notify` | assistant: a notice in the person's inbox, with the words |

`again`, `stop` and `wake` fail with `not_an_automation` in code mode. `sh` fails with
`unavailable` where the policy gives agents no host shell. A script can never call `zlo_script`,
`t3_request_secret` or `t3_environment_link`.

### Uses

What a program may reach, as a sorted set of the strings above. `uses` on the tool call is optional:
the engine reads the program (`scripts/uses.rs`) and infers it from what is written there: the SDK
functions it calls, tool names and `https://host` it spells out in string literals. Something the
program works out at run time (a tool name from data, a link it follows) is not in the text, so it
is refused with `not_declared` and a message that names the entry to add; the agent then passes
`uses: ["http:*"]`, which the person sees in the approval. `check` and the stored automation show
the set, so an approval card and the Automations page can say "Runs commands · api.github.com".

### Automations

- `t3_schedule create {title, schedule, script, uses?, input?}`: `script` and `prompt` exclude each
  other. The script is compiled before it is stored: one that does not compile is refused with its
  diagnostics.
- New schedule kinds, for scripts and prompts alike: `{type:'manual'}` (only "run now", or
  `zlo.again` from the script itself) and
  `{type:'event', on:'turn_completed'|'turn_stopped', thread?: id}`. Scripts may use
  `{type:'interval', everyMs}` from 5 000 up; prompts keep 60 000.
- The input of a run: `{"trigger": "interval"|"fixed_time"|"cron"|"webhook"|"event"|"manual",
  "at": unix ms, "automation": {"id","title"}, "args": <the stored input>, "webhook"?: {"method",
  "path","headers","query","body"}, "event"?: {"kind","thread","title"}}`.
- One run at a time per automation: a slot that comes due while the last run still works is let go.
- Runs are kept in `orch_script_runs`. A run with nothing to say (completed, no output, no log, no
  wake) is folded into the quiet row before it (`quiet_count`, `ended_at`), so a monitor that looks
  every minute does not fill the database and nothing is deleted.
- **A script that breaks calls its agent.** After 3 failures in a row the automation pauses and its
  thread is woken once with the error and what it takes to repair it.
- An event never starts from a turn nobody started by hand, so a script that wakes an agent cannot
  set itself off.

### Code mode

`zlo_script` with `action`:

- `run` (default): `{code, input?, uses?, timeout_s? (default 120, at most 600)}` →
  `{ok, status, output, log, calls, compileMs, runMs}`, or
  `{ok:false, error:"does_not_compile", diagnostics:[...], hint}`.
- `check`: compile only, and say what the program would use.
- `tools`: `{query}` → tools a script can call, with their schemas.
- `guide`: `{topic?}` → the reference (`overview`, `api`, `json`, `language`, `examples`, `automations`).

`code` is the body of the program; a full file (one that has `fn run(`) works too.

```blood
// Which of my open pull requests are red, and why.
let prs = zlo.sh_json("gh pr list --author @me --json number,title,statusCheckRollup")?
let red = zlo.list()
for pr in prs.items() {
    let bad = pr.at("statusCheckRollup").items().filter { c => c.str("conclusion") == "FAILURE" }
    if bad.len() > 0 { red.push(zlo.obj().set("pr", pr.int("number")).set("check", bad[0].str("name"))) }
}
zlo.out(red)
```

(The exact SDK surface is the SDK's own to settle against what Blood allows; its `guide` is the
reference.)

## Who builds what

Files are owned by one worker each; nobody edits another's. Nothing is compiled or tested in this
pass, at the person's wish: every worker reads the real signatures it calls and names what it could
not verify.

| Worker | Owns |
|---|---|
| **sdk** | `crates/lanes/ironclaw_script/sdk/**` (Blood packages, guides) and the runtime skill `skills/zlo-scripts/SKILL.md` |
| **lane** | the rest of `crates/lanes/ironclaw_script/**`, root `Cargo.toml` (member), `crates/lanes/AGENTS.md` |
| **engine** | `crates/domains/ironclaw_orchestrator/**` |
| **surface** | `crates/contracts/ironclaw_product_contracts/**`, `crates/product/ironclaw_webui/**`, `crates/domains/ironclaw_notifications/**`, and in `crates/product/ironclaw_assistant/` everything but the files of **wiring** |
| **wiring** | `crates/product/ironclaw_assistant/src/orchestration/script_ops.rs` (new), `.../orchestration/mod.rs`, `.../src/host_tools.rs`, `crates/domains/ironclaw_cli_providers/**`, `crates/app/ironclaw_composition/**` |
| **app** | `tools/ironclaw_blood/**` |
| **gates and docs** (after the others) | architecture-test inventories, `scripts/ci/*` budgets and tree, contracts and READMEs outside the crates above, `CHANGELOG.md` |

### Fixed interfaces between them

- **sdk ↔ lane.** `sdk/` holds: `workspace.blood` (members `zlo`, `script`, `runner`),
  `zlo/package.blood` + `zlo/*.blood` (namespace `zlo`, `caps: []`), `script/package.blood`
  (`caps: []`, no `ffi`, depends on `zlo`), `script/script.blood` (a placeholder the lane replaces),
  `runner/package.blood` (`caps: [.Stdio]`) + `runner/main.blood` (entry `runner.main`, the only root;
  it provides the transport and calls `script.run()`), and `guide/{overview,api,json,language,examples,automations}.md`.
  The lane embeds them with `include_str!`, writes them to its build folder, and writes the program to
  `script/script.blood`:
  body form is wrapped in the text of `sdk/wrap_head.txt` + body + `sdk/wrap_tail.txt`, a full file
  gets `namespace script` in front when it has no `namespace`. `wrap_head.txt` ends in one newline, so
  a diagnostic's line minus the head's lines is the line in the body. Compiled with
  `blood build runner.main -o OUT --db STORE --color never` plus `--dev` for `ScriptBuild::Once`.
- **lane → composition.** `ironclaw_script::BloodScriptRunner::for_host(cache_dir: PathBuf) -> Self`
  (`impl ScriptRunner`), `BloodScriptRunner::warm(&self)` (async, builds the placeholder once per SDK
  version), `ironclaw_script::HttpScriptOps::for_host() -> Self` (`impl ScriptOps`, id `http`).
- **engine → composition/assistant.** `Engine::set_script_runner(&self, Arc<dyn ScriptRunner>)` (first
  call wins), `Engine::add_script_ops(&self, Arc<dyn ScriptOps>)` (same id replaces),
  `Engine::schedule_runs(&self, &ThreadScope, &ScheduleId, limit: usize) -> Result<Value>`
  (`{"ok":true,"runs":[...]}`), `Engine::script_check(&self, &CallContext, source: &str, uses:
  Option<Vec<String>>) -> Result<Value>`.
- **wiring ↔ surface.** `script_ops.rs` holds `ProductScriptOps` (`impl ScriptOps`, id `product`):
  plugin tools through `PluginHost`, `inbox.list`/`inbox.mark` through the `ProductSurface`, `notify`
  through `NotificationInboxStorePort::publish` with the new kind and `note`.
- **Schedule JSON** (`schedule_view`, camelCase as today) gains `kind: "prompt"|"script"`, `script`
  (source, `null` for prompts), `uses: [str]`, `input`, `scriptFailures`, `lastRun` (a run or `null`).
  A run: `{id, trigger, startedAt, endedAt, status: "running"|"completed"|"failed"|"timed_out"|"cut",
  output, error: {code,message}|null, log: [str], calls, runMs, quietCount, woke: bool}`.
- **Schedule mutation** (`OrchestratorScheduleMutationRequest`, `t3_schedule`) gains `script: string?`,
  `uses: [string]?`, `input: any?`. The preview request gains `script?` and `uses?`, and its answer
  `uses` and `diagnostics` (`[{line,column,code,message,hint}]`, `ok:false, error:"does_not_compile"`).
- **Gateway.** `GET /api/webchat/v2/schedules/{schedule_id}/runs?limit=50` → `{"ok":true,"runs":[...]}`.
- **Notices.** `NotificationKind::AutomationNote` (`automation_note`, stable key `note`) and an optional
  `note: {title, body}` on the record and on `ProductNotification`, bounded to 120 and 500 characters.

## Rollback

The orchestrator's database goes to schema version 10; an older ZLO refuses to open it (as with
every version before). `~/.zlo-backups` is the way back. A schedule without a script reads and runs
exactly as before.
