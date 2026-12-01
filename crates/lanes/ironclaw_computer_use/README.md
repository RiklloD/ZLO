# ironclaw_computer_use

Computer use on the backend's machine: a computer-use **engine** (a program
that speaks MCP over stdio and drives the desktop, packaged as described in
[`ENGINE_PACKAGE.md`](./ENGINE_PACKAGE.md)) run as one process per thread,
plus the layer the Hermes `computer-use-plus` plugin put on top of it, ported
to Rust: sessions, Stop, take over / hand back, and the live view for a route
to read. ZLO offers several engines as Computer Use plugins (`engines/*.json`:
Open Computer Use, Cua Driver); the person installs one and can switch while
the backend runs. No UI.

- **Family / layer:** `lanes` / `runtimes` · **Package:** `ironclaw_computer_use`
- **Use this when:** an already-approved computer-use action must run, or a
  route needs a thread's session state, frame or controls.
- **Don't use this when:** you are deciding whether an action may run. That
  is the approval gate in `ironclaw_assistant::computer_use`, which raises an
  approval request (once per task) for acting tools and reaches this crate
  only through the `ironclaw_product_contracts::computer_use::ComputerUseSessions`
  port. This crate only classifies each tool (read or act, below) and
  refuses what a thread's state forbids.

## How it runs

| Piece | Behaviour |
|---|---|
| Engines | A package (`zlo-engine.json` + `catalog.json` + guide + the program) carries everything engine-specific: how to start it, its tools, its guide, its one-line system-prompt pointer, how to read its results (`result_dialect`), and its per-session variables. `Engine::load` checks it: schema, engine id, platform, paths inside the package, valid tool names (≤ 128), bounded files. Nothing about an engine is compiled in. |
| Offers | `engines/<engine>.json` (`descriptor.rs`): name, line, release, the pinned SHA-256 of each platform's package (macOS, Linux, Windows; arm64 and x86_64), and the hosts a download may touch. |
| Config | `ComputerUse::for_host(zlo_home)`: host settings from the environment (timeouts, live view, trace); `COMPUTER_USE_ENABLED=false` turns it off. The engine is the package bundled in ZLO.app (`../Helpers/computer-use-engine`, only `ZLO_ENGINE_PACKAGE` builds of `tools/ironclaw_rune/bundle.sh`), the one `COMPUTER_USE_ENGINE_DIR` names (development), or the plugin's under `<ZLO_HOME>/plugins/computer-use`. `COMPUTER_USE_BINARY` and `ZLO_ENGINE_APP` are no longer read and fail loudly. Malformed config fails startup. The host is built whether or not an engine exists. |
| Plugin | `HostComputerUsePlugin` (`plugin.rs`): Install (an engine id; the default engine without one), switch, Remove. One `engines/<engine>-<release>-<id>/` per install, a `current` file switched by rename, a `.lock` so two backends never race, and a shared lease every backend holds on the generation it runs so no sweep deletes an engine in use (std file locks: macOS, Linux, Windows). Download through the injected `EngineDownloader` (composition's, over the policy-checked egress; this crate holds no network path), SHA-256 checked, unpacked in-process with every entry checked (nothing outside the folder, links only relative and inside it, created last; no devices or pipes; bounded size and count), the manifest read and the executable checked while still staged, `codesign --verify --strict` on a macOS package's app, then `current` switches and the engine is **attached at once**: no restart. A legacy install without a manifest reads as not installed. Every plugin folder must be a real folder of this user, not writable by others, before it is written or started from; the executable and every folder down to it too. Served operator-only as `computer_use.plugin` by `ironclaw_assistant`; a paired device needs `settings:manage` to change it. |
| Attach | `ComputerUse` holds the attached engine. Install attaches; Remove detaches and ends every session; a session of a replaced engine ends on its next call and a fresh one starts. Another backend's switch of `current` is followed on the next tool listing, prompt or call. `tools()` and `pointer()` read the engine attached now, so the next run and the next CLI turn see a change. |
| Process | Spawned on first use per (tenant, user, thread) in the package folder, as leader of its own process group (Unix), with a scrubbed environment (`HOME`, `USER`, `PATH`, `TMPDIR`, locale; Linux display and session-bus variables; Windows profile variables) plus the package's own variables and this session's (`session_env`: cursor file, screenshot switch). The whole group is killed on drop, so a helper the engine started dies with it. |
| Protocol | MCP `initialize` / `notifications/initialized`, then `tools/call`. Lines are bounded (32 MiB) before buffering. A JSON-RPC error keeps the process; a timeout, exit, oversize line or Stop kills it and the next call restarts it. |
| Tools | The package's catalog, offered without starting the process. A tool outside it is refused. Not core under tool disclosure: with many tools they are deferred like any group (namespace `computer_use`), and the pointer says to search for them. |
| Read or act | Each tool's `ComputerUseToolEffect`, decided when the engine loads (`engine.rs`): `Read` only when its catalog entry has MCP `annotations.readOnlyHint: true` (a JSON `true`) and it is not on ZLO's deny list; anything unmarked, malformed or denied is `Act`. Never read from a catalog field or a wire document. The deny list (`READS_NEEDING_APPROVAL`) is `clipboard_read` (the clipboard holds passwords, one-time codes and tokens from other apps, none of it on screen) and `get_browser_state` (a tab's DOM carries form values, password fields included, hidden inputs and off-screen content). A `Read` call never carries a file for the engine to write: `screenshot_out_file` and any `*_out_file` argument are dropped (the screenshot still comes back inline). In-app, a `Read` tool is a private-read synthetic capability (`SyntheticCapabilityEffect::PrivateRead`): it never prompts by default, but every call still passes the synthetic approval gate, so the person's per-tool setting rules: `Disabled` refuses it, `Ask each time` asks each call (a Full access only inherited from the global switch does not undo that; an explicit Full-access profile does), and unreadable settings refuse it. An `Act` tool keeps the once-per-task approval. Over the CLI bridge a `Read` tool runs without the CLI's prompt (Claude's PreToolUse hook, Codex's elicitation), decided from the catalog of the engine build that CLI run was bound to (`BridgeCallApproval::Allow`). Stop, take over and an engine switch refuse `Read` tools exactly as before. |
| Unattended runs | A run nobody can approve (a scheduled automation) is offered **no** computer use by default: with auto-approved outbound and shell, an automation reading an attacker's email could otherwise screenshot another app (Mail, Messages, a password manager) and send it out with nobody in the loop. An automation gets a `Read` tool only when it declares it by name in its declared tools (`declarations.tools`, or the run's `execution_policy.allowed_capability_ids`), e.g. `computer_use.cua-driver.get_window_state`; merely not being excluded is not enough (`SyntheticCapability::admitted_by`: the surface's capability ids must be an explicit list naming it). `Act` tools never run unattended, declared or not. Pinned by `computer_use_gate_tests.rs` in composition. |
| Read-only threads | `ComputerUseControlAction::ReadOnlyOn` / `ReadOnlyOff` on the control route. While on, every `Act` tool of that thread is refused with `read_only` (the model is told to answer from what it can read and say which action it would have taken); `Read` tools run. The refusal comes before anyone is asked: in-app the handler answers it ahead of the approval gate (`SyntheticCapabilityHandler::refusal_before_approval`, fed by `ComputerUseSessions::refusal_before_approval`), and over the CLI bridge Claude's hook denies it and Codex declines it at once (`BridgeCallApproval::Refuse`); the lane's own refusal at call time stays the authority. Kept per session (tenant, user, thread), so only the thread's own user sets it (the route keys it by the caller), in `<ZLO_HOME>/plugins/computer-use/read-only.json` (atomic private write, at most 4096 threads, survives restarts and engine switches). Backends sharing one ZLO home see each other's toggles: each answer re-reads the file once its length, time or identity changed, and a change holds an exclusive lock on `.read-only.lock` around its read and write. A file that exists but cannot be read fails closed: every thread reads as read-only until a change writes a fresh file. Shown as `readOnly` in the session view and `read_only` in the viewer state; Rune's computer-use card has a Read only toggle. |
| Warm start | `prewarm(session, tool)` starts a session's engine in the background so the call to come skips the start-up (~1 s). It never blocks its caller (no file reads; the listing that offered the tool already followed the plugin's `current`). In-app: when the approval gate parks an acting computer-use call. CLI: when a run lists tools and the same owner's session (tenant, user, thread, from the thread record) called computer use from a CLI before. Bounded by the session limit; nothing without an engine, or when that call would be refused (Stop, take over, an acting tool on a read-only thread, an unknown tool). A call made meanwhile waits for the start and uses that process. A warmed session that is never called ends its process after `warm_idle_reap` (2 min) and gives its slot back at the next session opened, instead of holding both for the full idle timeout. |
| Guide | The package's guide goes out once per session, ahead of the first result, so a thread that never uses computer use pays nothing for it. The system prompt carries only the package's one-line pointer (composition, via `ironclaw_assistant::computer_use::ComputerUsePointer`), and the CLI bridge sends the same pointer as its MCP `instructions`. |
| Dialect | `open_computer_use`: state headers and element lines feed the live view, an unchanged re-read is answered with a note, `include_screenshot:false` is added for a model that cannot see images (when the schema takes it), and turn end sends `notifications/turn-ended`. `generic`: results pass as they are, except a chain of three or more directly nested rows identical apart from indentation and `[N]` (Outlook's search field is 25 of them), which keeps its outermost and innermost rows (the innermost keeps its `[N]`) with one line saying how many were folded (`fold.rs`; only tree rows, lines shaped `- [N] ` after their indentation, ever fold, never JSON or app text); screenshots still become frames. After an acting call, a generic engine offering `get_agent_cursor_state` (read-only) is asked once (800 ms bound, best effort) where its cursor is; `structuredContent.position` (screen points) becomes the viewer's pointer on the session's picture, mapped through what that picture shows (the window its `window_id` names, or the main display for `get_desktop_state`; looked up on a blocking thread while the call runs). |
| Stop | Aborts the call in flight, kills the process, refuses new actions for the hold (15 s by default, `stop_hold`). Fired by the user (route) or by the thread's Stop (process-journal observer in `ironclaw_assistant`). The refusal keeps the code `cancelled` and says which Stop it was (the viewer's Stop button, or the thread's run being stopped), how long actions are held, and to retry after it or answer. |
| Take over | Per desktop (tenant, user), as in Hermes: every session of that user answers `human_has_control` until hand back. A running action finishes. A viewer that stops polling for 30 s loses its hold. |
| Frames | The latest screenshot from the server's own results, per session, with the target app and window, plus the newest 3 tied to the tool result each came with. |
| Live view | Per session: the windows used (CGWindowList on macOS), the action label, status, the pointer (coordinate targets, and the native cursor followed from the session's observation file), typing. Window pictures come from `screencapture -l` while a viewer asks (one shared producer per window, stopped 1 s after the last read), else the agent's own screenshot; none while a person holds the desktop, and one taken across a takeover is dropped. |
| Trace | One JSON line per call in `COMPUTER_USE_TRACE_FILE` (default `~/.ironclaw/logs/computer-use.jsonl`): tool, ok, code, seconds. Never arguments or screen content. |
| Bounds | 4 live sessions, 15 min idle reap (2 min for a warmed session never called), 90 s per call, 256 KiB of tree text stored; the model sees up to 20 KiB inline (`ironclaw_assistant::computer_use`). Vision models see each of the newest 3 results with its own screenshot (composition's `LoopToolImagePort`): inside the tool output for the Codex providers, as a user image after the tool results elsewhere. Frames are not persisted. |

## Seams

- `ironclaw_mcp::McpClient` — the MCP lane's client contract. The lane's own
  `McpRuntime` refuses stdio by charter ("unsupported until process-level
  egress controls land"), so only the client seam is shared; the engine comes
  from the host's attachment, never from the request.
- `ironclaw_product_contracts::computer_use::ComputerUseSessions` — the port
  product calls; its tool calls go through the `McpClient` seam.

## Follow-ups

- **Upstream issue draft for trycua/cua (not filed):**

  > **Title:** `get_window_state` markdown tree repeats one control as a
  > chain of identical nested rows (Outlook search field ×25)
  >
  > On macOS, Microsoft Outlook's search field comes back from
  > `get_window_state` (`tree_format: "markdown"`) as 25 rows, each the only
  > child of the one before, identical apart from indentation and index:
  > `- [N] AXTextField = "Search" (Search) [id=Search Bar actions=[confirm]]`.
  > They use 25 of the default 250-element budget and a few KB of model
  > context for one field, and push later controls past `max_elements`.
  >
  > Suggestion: when walking the AX tree, collapse a chain of nested
  > elements with the same role, label, value, identifier and actions into
  > the innermost one (keeping its token), optionally noting how many were
  > skipped, or count such a chain once against `max_elements`. ZLO folds
  > the chain client-side for now (keeping the outermost and innermost rows).
  >
  > Repro: Outlook for Mac (new Outlook), main window, `get_window_state`
  > with defaults; look for `id=Search Bar`.
- **Unattended computer use, declared.** Automations can already name a
  reading tool in their declared tools; nothing in the automation editor
  offers computer-use tools yet, so today that is a hand-written
  declaration. A picker for it is the follow-up.
- **Rune: Read only before the first call.** The card (and its Read only
  toggle) appears only once the thread has a computer-use session with a
  window; a thread cannot be set read-only before its first call. Offering
  it earlier needs a new place in the thread's UI, not a small change.
- **CLI reads and per-tool settings.** In-app a reading tool honours the
  person's per-tool Disabled / Ask each time; over the CLI bridge a reading
  tool is allowed by the bridge's catalog without consulting those settings
  (the CLI bridge's gate does not read per-tool settings at all).
- **Codex's refusal carries no reason.** A refused computer-use call is
  declined at once, but Codex's elicitation reply has no message field, so
  its model reads a plain decline (Claude's gets the lane's refusal text).

## Tests

```bash
cargo test -p ironclaw_computer_use   # fake engine packages (a POSIX shell script); no screen access
```
