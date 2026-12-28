# ironclaw_host_os

What the operating system does differently, in one place: process groups,
finding and starting programs, the POSIX shell, file identity and links,
stopping another ZLO, and the few machine facts only Windows needs code for.

- **Family / layer:** `substrates` / `substrates` · **Package:**
  `ironclaw_host_os` · **Manifest:**
  `crates/substrates/ironclaw_host_os/Cargo.toml`
- **Use this when:** the same step needs one call on Unix and another on
  Windows.
- **Don't use this when:** only one crate needs it and it says something about
  that crate's own domain. Then a `#[cfg]` beside the code is clearer.

## Public surface

| Module | What it answers |
| --- | --- |
| `process` | Start a child as the leader of a group, end the group, ask whether a process runs. A Unix process group; a Windows job object. |
| `program` | Find a program on `PATH` (with `PATHEXT` on Windows), the variables a cleared environment still needs. |
| `shell` | The POSIX shell and how a script reaches it. On Windows the `sh` of Git for Windows, never `cmd`. |
| `battery` | Whether the computer has a battery of its own (Linux, macOS; not known on Windows). |
| `file` | A file's identity and link count, its real path without `\\?\`, folder links (junctions on Windows), private files, opening without following links, replacing a program that runs. |
| `stop` | Ask another ZLO process to stop: `SIGTERM`, or a named event on Windows. |
| `machine`, `power` | Windows only: load, memory, disk, other accounts, and staying awake. |

## Depends on / consumed by

- **Depends on:** nothing in the workspace; external: `tokio`, `tracing`, and
  per system `libc` or `windows-sys` and `dunce`.
- **Consumed by:** every crate that starts programs or compares files; list
  them with `grep -rl '^ironclaw_host_os' --include=Cargo.toml crates`.

## Tests

```bash
cargo test -p ironclaw_host_os
```

The Windows halves run in `.github/workflows/windows.yml`.

## See also

Working rules: [`AGENTS.md`](./AGENTS.md). Family boundary:
[`crates/substrates/AGENTS.md`](../AGENTS.md).
