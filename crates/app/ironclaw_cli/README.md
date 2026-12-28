# ironclaw (the CLI crate)

The shipped binary — the one directory whose name and package name differ:
the directory is `crates/app/ironclaw_cli`, the **package is `ironclaw`** (PROPOSAL
§5.1) and the **binary is `zlo`**, the command ZLO users type. It owns the command surface, the serve-loop
sequence (assemble a deployment, obtain a product surface, start the web
gateway), the binding tables that link concrete extension packages, a small
set of first-party registrars, credential-visibility policy, and the
administrative token minter. It is the leaf of every dependency chain: nothing
in the workspace imports it.

- **Family / layer:** `app` / `app` · **Package:** `ironclaw` (binary
  `zlo`) · **Manifest:** `crates/app/ironclaw_cli/Cargo.toml`
- **Use this when:** adding a command, changing serve wiring, linking a
  concrete extension package, or changing what the binary registers.
- **Don't use this when:** the change is domain behavior — every command is a
  thin caller into `ironclaw_composition` or a family crate, never a
  reimplementation; and never construct a wiring path composition could
  instead be asked to build.

## Public surface

None consumed in the workspace — it is a binary. Its own structure:

- `src/cli.rs` — the clap root; `src/commands/` — one command per file,
  dispatched through `Command::execute`; `src/context.rs` —
  `RebornCliContext` boot state.
- `src/commands/serve.rs` — `zlo serve`, driving
  `ironclaw_composition::build_reborn_runtime` and
  `ironclaw_webui::serve_webui_v2`.
- `src/runtime/native_extensions.rs` — the sanctioned concrete-extension
  binding table (the only place `ironclaw_slack_extension` /
  `ironclaw_telegram_extension` are linked), supplied to composition via
  `with_native_extension_factories` / `with_channel_extension_bindings`.
- The `AdminApiTokenMinter` implementation (`SignedSessionTokenMinter` in
  `src/commands/serve.rs`) — the sanctioned inversion of the port composition
  defines.

## Hosted sessions (`zlo hosted`)

Hands work to a cloud session of Claude Code or Antigravity, on your own
subscription. These commands are for you to run; ZLO's own runtimes use the
hidden `zlo hosted worker` below.

```bash
# New Claude Code cloud session from this folder, in this terminal
zlo hosted claude start "Fix the failing parser tests" --acknowledge-upload
# One message to an existing session; Claude Code's JSON goes to stdout
zlo hosted claude send session_01AbC "Also update the docs" --acknowledge-upload
# Antigravity remote agent, in this terminal
zlo hosted antigravity --project my-project --acknowledge-upload
zlo hosted antigravity --conversation <id> --acknowledge-upload
```

These run `claude --cloud <prompt>`, `claude -p --cloud <session>
--output-format json` (message on stdin) and `agy --remote-agent --project |
--conversation <value>`. The flags were read from Claude Code 2.1.358 and
Antigravity 1.6.4.

- **Upload:** without `--acknowledge-upload` it says what may be uploaded and
  stops.
- **Subscription only:** Claude Code must report a claude.ai login with a Pro,
  Max or Team plan (`claude auth status`); Antigravity must report a Google
  account (`agy login --status`), which does not say which plan it has. The CLI
  gets an allowlisted environment without API keys or provider overrides, and
  settings files that put one back are refused.
- **What ZLO cannot rule out:** the vendor billing past the plan's limits
  (Claude's extra usage, Google's AI credits). Turn those off in your account.
  ZLO refuses only when Antigravity's `settings.json` turns credits on.
- **Interactive sessions stay yours:** `start` and `antigravity` need a real
  terminal, and ZLO adds no permission flag and answers no question. All of
  `zlo hosted` refuses to run inside a Claude Code or Antigravity session.
- **No completion claim:** the exit code is the CLI's own. ZLO does not track
  the hosted run; look at claude.ai/code or in Antigravity.

### `zlo hosted worker` (hidden)

The same launches for a ZLO runtime that starts this binary as a child. Every
check above applies here too.

| `zlo hosted worker …` | Runs | Needs |
| --- | --- | --- |
| `<claude\|antigravity> --check` | the CLI's sign-in status | — |
| `claude --session <id>` | `claude -p --cloud <id> --output-format json` | prompt on stdin, closed after it (UTF-8, at most 1 MiB) |
| `claude --start <brief>` | `claude --cloud <brief>` | a terminal |
| `claude --teleport <id>` | `claude --teleport <id>` | a terminal |
| `antigravity --project <id>` or `--conversation <id>` | `agy --remote-agent …` | a terminal |

- **Account:** `--check` prints JSON containing `account` (64 lowercase hex digits)
  and `remote_plans` (allowed plan names to check on the remote terminal,
  empty when the sign-in report already proves the plan). It exits non-zero
  with the reason on stderr when sign-in cannot be confirmed. The hash
  covers the address and, for Claude Code, the organization. It is not a
  secret, but not anonymous either: whoever knows those can compute it.
- **Every launch** needs `--acknowledge-upload`, which stands for consent the
  operator gave the runtime, and `--account <hash>`. `claude --start` passes
  that consent on (`CLAUDE_CODE_ASK_BEFORE_CLOUD_UPLOAD=0`), so Claude Code
  does not ask about the upload again. The operator's own `claude start` still
  lets it ask. Another account signed in
  since then stops it. The sign-in is read just before the launch, not held.
- **Ids:** `--session` and `--teleport` take `session_…` or `cse_…` only, no
  URL.
- **Same folder:** `--check` also reads the settings files that apply in the
  current folder, so run it where the launch will run. `--teleport` opens the
  session in the current folder and may switch branches. Use a dedicated
  disposable checkout of the same repo, separate from the working folder.
  See [Garden placement](../../../docs/internal/blood-desktop/garden-placement.md#claude-code-and-antigravity).
- **Stopping:** signal the whole process group. The CLI is a child of this
  command and there is no time limit.

## Depends on / consumed by

- **Normal workspace deps (14):** `ironclaw_composition`, `ironclaw_config`,
  `ironclaw_operator`, `ironclaw_webui`, `ironclaw_auth`,
  `ironclaw_host_api`, `ironclaw_product_contracts`,
  `ironclaw_extension_contracts`, `ironclaw_trace_commons`, and — uniquely in
  the workspace — the concrete extension packages and hosting crates the
  binary links directly: `ironclaw_extension_host`,
  `ironclaw_extension_manager`, `ironclaw_extension_support`,
  `ironclaw_slack_extension`, `ironclaw_telegram_extension`. Re-derive with
  `grep -n '^ironclaw' crates/app/ironclaw_cli/Cargo.toml`.
- **Consumed by:** nothing (asserted — the dependency set is pinned
  *exactly* by `assert_workspace_deps_exactly` for package `ironclaw` in
  `reborn_dependency_boundaries.rs`; a new dependency is a reviewed gate
  change).

## Invariants

- **Only the binary names a concrete extension package** — composition
  receives bindings as opaque, pre-built handles.
- **`main` stays a thin bootstrap**:
  `reborn_composition_boundaries.rs::reborn_binary_main_is_thin_bootstrap`.
- **`AGENTS.md` beside this file is gate-pinned**:
  `reborn_dependency_boundaries.rs` requires it to exist and to keep the
  phrases "one command per file", "RebornCliContext", and "no v1 runtime
  imports" — and asserts the one-command-per-file layout by path.
- Commands that need boot config receive `RebornCliContext` from dispatch;
  pure commands must not force Reborn home resolution.

## Tests

```bash
cargo test -p ironclaw                     # incl. tests/smoke.rs binary smoke tests
cargo test -p ironclaw_architecture_tests reborn
cargo clippy -p ironclaw --all-targets -- -D warnings
```

## See also

Working rules (command layout, adding a command, the serve subcommand):
`AGENTS.md` · family rules: `crates/app/AGENTS.md` · design record:
`docs/internal/reborn/target-architecture/families/app.md` (§6.10.2).
