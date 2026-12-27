# `ironclaw_host_os`: one call, whatever the system

Target-architecture entry: `families/substrates.md`.

## The charter, stated as a test you can apply

> The caller asks for one thing, and the answer differs only by operating
> system.

**Never contains:** policy (what may run, which file may be read), a domain's
own paths or names, product text. A function here takes everything it needs
from its caller.

## Rules

- Both systems keep the same promise, and the doc comment on the public
  function states it once. Where Windows can only do less, the comment says
  what is missing.
- No other crate spells out `libc::kill(-pgid, …)`, a job object, `PATHEXT`, or
  `std::fs::canonicalize`. `canonicalize` returns `\\?\C:\…` on Windows, which
  Git, Node and most agents do not take: use `file::real_path`.
- Whatever is written for a shell goes through `shell::program()` with
  `Script::script`. The quoting everywhere in ZLO is `sh` quoting, so handing
  the text to `cmd` would be an injection.
- On Windows, a child started with `lead_group` belongs to its job only while
  this process holds the handle: call `group_of` right after `spawn`.
- `unsafe` stays inside this crate's private modules, each block with its
  `SAFETY` comment.
- No workspace dependency: lanes, domains and the CLI all use this crate.

## Tests

`cargo test -p ironclaw_host_os`. A Windows change is checked from Linux with
`cargo xwin check --target x86_64-pc-windows-msvc -p ironclaw_host_os --tests`
and runs in `.github/workflows/windows.yml`.
