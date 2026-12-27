# ironclaw_script

The script lane: compiles a short program in Blood, runs it in a closed box,
and hands everything it wants done to the host. Agents use it to make many
tool calls in one step (`zlo_script`); automations use it to run without a
model (`t3_schedule` with a `script`).

- **Family / layer:** `lanes` / `runtimes` · **Package:** `ironclaw_script`
- **Contract:** `ironclaw_host_api::script`
- **Use this when:** an approved script must be compiled or run, or the
  program's side of the protocol (the SDK in `sdk/`) changes.
- **Don't use this when:** you are deciding what a script may do. Its uses are
  fixed at approval and checked in `ironclaw_orchestrator`; tools, the shell,
  the inbox and notices are answered there and in `ironclaw_assistant`.

## Public surface

- `BloodScriptRunner::for_host(cache_dir)`: the `ScriptRunner`. Nothing is
  touched before the first script; `warm()` compiles a program that does
  nothing, so that the first real script is quick.
- `HttpScriptOps::for_host()`: the `ScriptOps` with id `http`, which answers
  the `http` operation over `ironclaw_network`.

## How a script runs

| Step | File | What happens |
|---|---|---|
| Refuse | `scan.rs`, `wrap.rs` | Empty, too large, or reaching out of the box by its text (`fn main`, `extern`, `@export`, `std.Unsafe`, `provide { std... }`). Strings and comments do not count. |
| Wrap | `wrap.rs` | A body goes between `sdk/wrap_head.txt` and `sdk/wrap_tail.txt`; a file with its own `fn run(` gets `namespace script` if it has none. Lines in diagnostics are counted in the script as given. |
| Compile | `toolchain.rs`, `compile.rs`, `cache.rs` | A program compiled before starts at once. Any other is built in one of two slots, each with its own store, for 120 seconds at most. |
| Box | `sandbox.rs`, `spawn.rs` | `bwrap` on Linux and `sandbox-exec` on macOS, where they start; resource limits, an empty environment and an empty folder everywhere. |
| Serve | `process.rs`, `calls.rs` | One JSON object a line. `batch`, `sleep` and `now` are answered here, the rest by the `ScriptHost`. |
| Tell | `report.rs` | Diagnostics and traps in words about the script, without paths of this computer. |

Dropping the future of a run or a compile ends the process group.

## The compiler

`ZLO_BLOOD` names one outright. Otherwise the first that runs of
`~/.local/blood-0.0.23`, `~/.local/blood-0.0.19`, other `~/.local/blood-X.Y.Z`
(newest first), `~/.blood/bin`, `~/.local/blood` and `PATH`. Clang 16 or newer
links the program. `tools/ironclaw_blood/bootstrap.sh --install` puts the
compiler there.

## The cache folder

```text
programs/<key>   finished programs, 512 MB at most, the last used kept
slots/<0|1>/     workspace, store and temporary files of one build slot
blood/           the compiler's own object cache
run/             the empty folders programs run in
```

`<key>` is a SHA-256 of the SDK, the compiler's version, the kind of build and
the source. The folder can be deleted while ZLO is not running.

## Rules

- A script's safety does not rest on one layer: the compiler (`caps: []`), the
  box and the host's checks each have to hold alone.
- Where no sandbox starts, scripts are refused. On Linux that means installing
  bubblewrap (`bwrap`). `ZLO_SCRIPT_ALLOW_UNSANDBOXED=1` runs them under the
  resource limits alone instead.
- A file added to `sdk/zlo/` has to be added to `FILES` in `src/sdk.rs`.
