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
  approval request (once per task) and reaches this crate only through the
  `ironclaw_product_contracts::computer_use::ComputerUseSessions` port.

## How it runs

| Piece | Behaviour |
|---|---|
| Engines | A package (`zlo-engine.json` + `catalog.json` + guide + the program) carries everything engine-specific: how to start it, its tools, its guide, its one-line system-prompt pointer, how to read its results (`result_dialect`), and its per-session variables. `Engine::load` checks it: schema, engine id, platform, paths inside the package, valid tool names (≤ 128), bounded files. Nothing about an engine is compiled in. |
| Offers | `engines/<engine>.json` (`descriptor.rs`): name, line, release, the pinned SHA-256 of each platform's package (macOS, Linux, Windows; arm64 and x86_64), and the hosts a download may touch. |
| Updates | `updates.rs`: when Plugins opens (`ComputerUsePluginHost::check_for_updates`, at most hourly, waiting ≤ 4 s), each engine's `<source>/releases/latest/download/<engine>.json` is read; a newer release of the same engine and repository, whose packages all belong to that release and whose `<engine>.json.sig` verifies against the shipped descriptor's `signing_keys` (Ed25519), replaces the shipped offer (shipped hosts and keys kept; no keys, no checks), and the installed engine shows Update. See `ENGINE_PACKAGE.md`. |
| Config | `ComputerUse::for_host(zlo_home)`: host settings from the environment (timeouts, live view, trace); `COMPUTER_USE_ENABLED=false` turns it off. The engine is the package bundled in ZLO.app (`../Helpers/computer-use-engine`, only `ZLO_ENGINE_PACKAGE` builds of `tools/ironclaw_rune/bundle.sh`), the one `COMPUTER_USE_ENGINE_DIR` names (development), or the plugin's under `<ZLO_HOME>/plugins/computer-use`. `COMPUTER_USE_BINARY` and `ZLO_ENGINE_APP` are no longer read and fail loudly. Malformed config fails startup. The host is built whether or not an engine exists. |
| Plugin | `HostComputerUsePlugin` (`plugin.rs`): Install (an engine id; the default engine without one), switch, Remove. One `engines/<engine>-<release>-<id>/` per install, a `current` file switched by rename, a `.lock` so two backends never race, and a shared lease every backend holds on the generation it runs so no sweep deletes an engine in use (std file locks: macOS, Linux, Windows). Download through the injected `EngineDownloader` (composition's, over the policy-checked egress; this crate holds no network path), SHA-256 checked, unpacked in-process with every entry checked (nothing outside the folder, links only relative and inside it, created last; no devices or pipes; bounded size and count), the manifest read and the executable checked while still staged, `codesign --verify --strict` on a macOS package's app, then `current` switches and the engine is **attached at once**: no restart. A legacy install without a manifest reads as not installed. Every plugin folder must be a real folder of this user, not writable by others, before it is written or started from; the executable and every folder down to it too. Served operator-only as `computer_use.plugin` by `ironclaw_assistant`; a paired device needs `settings:manage` to change it. |
| Attach | `ComputerUse` holds the attached engine. Install attaches; Remove detaches and ends every session; a session of a replaced engine ends on its next call and a fresh one starts. Another backend's switch of `current` is followed on the next tool listing, prompt or call. `tools()` and `pointer()` read the engine attached now, so the next run and the next CLI turn see a change. |
| Process | Spawned on first use per (tenant, user, thread) in the package folder, as leader of its own process group (Unix), with a scrubbed environment (`HOME`, `USER`, `PATH`, `TMPDIR`, locale; Linux display and session-bus variables; Windows profile variables) plus the package's own variables and this session's (`session_env`: cursor file, screenshot switch). The whole group is killed on drop, so a helper the engine started dies with it. |
| Protocol | MCP `initialize` / `notifications/initialized`, then `tools/call`. Lines are bounded (32 MiB) before buffering. A JSON-RPC error keeps the process; a timeout, exit, oversize line or Stop kills it and the next call restarts it. |
| Tools | The package's catalog, offered without starting the process. A tool outside it is refused. Not core under tool disclosure: with many tools they are deferred like any group (namespace `computer_use`), and the pointer says to search for them. |
| Guide | The package's guide goes out once per session, ahead of the first result, so a thread that never uses computer use pays nothing for it. The system prompt carries only the package's one-line pointer (composition, via `ironclaw_assistant::computer_use::ComputerUsePointer`), and the CLI bridge sends the same pointer as its MCP `instructions`. |
| Dialect | `open_computer_use`: state headers and element lines feed the live view, an unchanged re-read is answered with a note, `include_screenshot:false` is added for a model that cannot see images (when the schema takes it), and turn end sends `notifications/turn-ended`. `generic`: results pass as they are; screenshots still become frames. |
| Stop | Aborts the call in flight, kills the process, refuses new actions for 15 s. Fired by the user (route) or by the thread's Stop (process-journal observer in `ironclaw_assistant`). |
| Take over | Per desktop (tenant, user), as in Hermes: every session of that user answers `human_has_control` until hand back. A running action finishes. A viewer that stops polling for 30 s loses its hold. |
| Frames | The latest screenshot from the server's own results, per session, with the target app and window, plus the newest 3 tied to the tool result each came with. |
| Live view | Per session: the windows used (CGWindowList on macOS), the action label, status, the pointer (coordinate targets, and the native cursor followed from the session's observation file), typing. Window pictures come from `screencapture -l` while a viewer asks (one shared producer per window, stopped 1 s after the last read), else the agent's own screenshot; none while a person holds the desktop, and one taken across a takeover is dropped. |
| Trace | One JSON line per call in `COMPUTER_USE_TRACE_FILE` (default `~/.ironclaw/logs/computer-use.jsonl`): tool, ok, code, seconds. Never arguments or screen content. |
| Bounds | 4 live sessions, 15 min idle reap, 90 s per call, 256 KiB of tree text stored; the model sees up to 20 KiB inline (`ironclaw_assistant::computer_use`). Vision models see each of the newest 3 results with its own screenshot (composition's `LoopToolImagePort`): inside the tool output for the Codex providers, as a user image after the tool results elsewhere. Frames are not persisted. |

## Seams

- `ironclaw_mcp::McpClient` — the MCP lane's client contract. The lane's own
  `McpRuntime` refuses stdio by charter ("unsupported until process-level
  egress controls land"), so only the client seam is shared; the engine comes
  from the host's attachment, never from the request.
- `ironclaw_product_contracts::computer_use::ComputerUseSessions` — the port
  product calls; its tool calls go through the `McpClient` seam.

## Tests

```bash
cargo test -p ironclaw_computer_use   # fake engine packages (a POSIX shell script); no screen access
```
