# What of the backend could move to Blood

State of 2026-12-28: ZLO at `0aa83b9b3`, Blood 0.0.25 and its `dev` branch at `3cb25c3a`. The requests to Blood are listed in [anomalyco/blood#10136](https://github.com/anomalyco/blood/issues/10136), with #10126 to #10135 for what nobody had asked for yet.

The sorting is a judgement from each crate's dependencies and a scan of its code, not from porting it. Lines are Rust without tests; the architecture tests are left out.

| | Crates | Lines | Share |
|---|---|---|---|
| Now | 8 | 15,739 | 2% |
| Now, but as a group | 28 | 175,948 | 23% |
| With a native piece | 23 | 253,945 | 33% |
| Not yet | 14 | 332,014 | 43% |

## What was run on Blood 0.0.25, Linux x86-64

- **Rust calls Blood:** a Blood `staticlib` linked into a Rust program works. A trap inside it came back as an error code, and the program went on. Nothing can be kept between calls (blood#9228), and what the trapped call held leaks (blood#950).
- **Traps:** an integer overflow in a forked task ended the whole process with 101.
- **`dyn`:** refused. Our code has about 3,700 uses of it.
- **ZLO's schema in `bsqlite`:** `open_rw` fails with `Error.Corrupt` because of the triggers `rfs_ordered_projection_v3_ai` and `_au`, which use `WITH RECURSIVE`. Without those two it opens.
- **ZLO's SQL in `bsqlite`:** 337 of 356 statements ran on an empty copy of the schema. Refused: 7 `INSERT ... VALUES` with a subquery (fixed on `dev`, blood#5699, not run here), 7 with `pragma_table_info()`, 4 with correlated subqueries, 1 recursive. Statements the code builds at run time were not covered.

## Now

Pure logic. Can be a Blood static library that the Rust server calls.

| Crate | Lines | Note |
|---|---|---|
| `config` | 5,276 | `toml` keeps comments |
| `safety` | 3,875 | `regex`; it covers the multi-word search too |
| `memory` | 2,154 | types and rules |
| `common` | 1,799 | hashing, ids, paths |
| `trust` | 1,506 | pure rules |
| `runtime_policy` | 777 | pure rules |
| `prompt_envelope` | 279 | text only |
| `observability` | 73 | `std.Log` |

## Now, but as a group

Blood has what they need, mostly through its packages. They lean on each other through async traits, which become Blood services, so they move together rather than one by one.

| Crate | Lines | Note |
|---|---|---|
| `product_contracts` | 21,794 | the desktop client already has many of these types |
| `threads` | 17,697 |  |
| `host_api` | 16,042 | needs a JSON Schema validator, which would have to be written |
| `extension_support` | 12,917 | HTML to Markdown has to be written |
| `extension_registry` | 11,544 | `toml` |
| `loop_contracts` | 10,482 | traits become services |
| `extension_contracts` | 9,531 | traits become services |
| `openai_compat` | 8,570 | `http` with SSE |
| `slack` | 8,356 | `std.json` |
| `memory-native` | 7,030 |  |
| `capabilities` | 6,291 |  |
| `outbound` | 5,952 |  |
| `resources` | 5,626 |  |
| `skills` | 4,548 | `yaml`, `regex` |
| `conversations` | 4,400 |  |
| `approvals` | 3,496 |  |
| `identity` | 3,368 |  |
| `mcp` | 3,239 | `pkg/mcp` is a server only; the client has to be written over `http` |
| `supermemory` | 2,868 |  |
| `event_log` | 2,189 |  |
| `event_streams` | 2,081 |  |
| `event_projections` | 1,970 |  |
| `authorization` | 1,601 |  |
| `notifications` | 1,485 |  |
| `mem0` | 1,255 |  |
| `attachments` | 980 |  |
| `web-app` | 528 | follows `web_app` |
| `host_ingress` | 108 | `http` routes |

## With a native piece

Portable if a C library or a small C shim stands in for what Blood lacks.

| Crate | Lines | Note |
|---|---|---|
| `orchestrator` | 37,875 | SQLite's C library for 19 refused statements |
| `cli_providers` | 35,412 | `pty`, `vt`; C shim for process groups |
| `cli` | 32,127 | `std.cli`; child processes |
| `llm` | 27,291 | system TLS; Bedrock signing and event stream to write by hand |
| `auth` | 18,494 | an audited crypto library |
| `filesystem` | 14,637 | `bsqlite` cannot open it: two triggers use `WITH RECURSIVE`; Postgres through `pg` |
| `trace_commons` | 11,745 | an audited crypto library |
| `computer_use` | 10,062 | child process over stdio; `image` |
| `triggers` | 9,245 | SQLite; `schedule` and `time` cover cron and time zones |
| `operator` | 9,040 | child processes |
| `game` | 8,124 | child processes; `image` |
| `telegram` | 7,842 | no MTProto library: the linked-account part stays Rust |
| `sandbox` | 7,487 | Docker over a Unix socket, by hand |
| `usage` | 6,024 | reads other programs' SQLite files |
| `secrets` | 4,206 | an audited crypto library; Keychain and Secret Service through C |
| `documents` | 3,101 | `zip`, `xml`; no PDF writer from scratch |
| `script` | 2,999 | C shim for resource limits |
| `event_store` | 2,698 | SQLite's C library, `pg` |
| `host_os` | 1,682 | C shim for process groups and Windows job objects |
| `network` | 1,444 | system TLS, as the desktop app does; IPv6 and TLS 1.2 missing in `http` |
| `extractors` | 859 | `pdf` cannot read many embedded fonts |
| `web_app` | 822 | P-256 is in `pkg/tls`, unaudited |
| `libsql_runtime` | 729 | SQLite's C library; no driver for remote Turso |

## Not yet

Waits for Blood itself.

| Crate | Lines | Note |
|---|---|---|
| `assistant` | 97,476 | run-time interfaces (661 uses of `dyn`) |
| `loop_host` | 37,789 | traps, run-time interfaces |
| `extension_host` | 34,132 | an open set of extensions chosen at run time |
| `composition` | 33,358 | wires all of it together |
| `host_runtime` | 30,576 | traps, run-time interfaces, WebAssembly |
| `webui` | 25,920 | a trap in one request ends the server |
| `agent_loop` | 16,290 | traps, run-time interfaces |
| `processes` | 12,938 | traps: it catches a panic per process |
| `hooks` | 12,535 | no WebAssembly host |
| `turn_runner` | 11,079 | traps, run-time interfaces |
| `extension_manager` | 10,685 | follows `extension_host` |
| `turns` | 7,363 | traps, run-time interfaces |
| `wasm` | 1,764 | no WebAssembly host |
| `wasm_limiter` | 109 | no WebAssembly host |

## The plan

The owner's decision of 2026-12-28: port the whole backend at once, as soon as that is possible, written only in Blood. No C library, no shim and no Rust piece stays. So "With a native piece" above means "not yet" for this plan: those crates wait for Blood too.

Not asked of Blood, because they are ours to write in it: Telegram's MTProto, Amazon Bedrock's signing and event stream, the protocol of remote Turso databases, the old Office formats. Calls to the operating system through Blood's `ffi` count as Blood.
