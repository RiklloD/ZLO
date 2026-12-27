# ZLO on Windows

What is different there, and what does not work there yet. Building and testing
it is `.github/workflows/windows.yml`; the desktop app's own notes are in
[`blood-desktop/platform-matrix.md`](blood-desktop/platform-matrix.md).

## Where things are

| What | Where |
| --- | --- |
| The app | `%LOCALAPPDATA%\Programs\ZLO\ZLO.exe`, with `zlo-backend.exe` beside it |
| The `zlo` command | `bin\zlo.exe` below it, a hard link to `zlo-backend.exe`; `bin` is on the user's `PATH` |
| Data | `%USERPROFILE%\.zlo`, or `ZLO_HOME` |
| The app's settings and log | `%APPDATA%\ZLO`, `%LOCALAPPDATA%\ZLO\Logs\zlo.log` |
| What `zlo service` runs | `%LOCALAPPDATA%\ZLO\service.json`, started by a value under `HKCU\…\CurrentVersion\Run` |

`zlo.exe` is not in the folder of `ZLO.exe`: Windows would take them for one file.

## How it works

- **The shell is `sh`.** Agents' commands, hooks and project scripts are
  written and quoted for a POSIX shell. `ironclaw_host_os::shell` runs them in
  Git for Windows' `sh.exe`, never in `cmd`, which would read the same text as
  another command. Without Git for Windows a command fails and says so.
- **Stopping a turn ends its whole tree.** Each child leads a job object, which
  stands in for a Unix process group. It is started paused, so that all it
  starts is in there, and nothing may leave: Git's `sh` would put every program
  outside. Only the group of `zlo service` lets one go, the updater.
- **Stopping ZLO.** There is no `SIGTERM`. A running backend listens on the
  named event `Local\zlo-stop-<pid>`; the app, `zlo service stop` and
  `zlo update` set it.
- **Paths** never carry `\\?\`, which Git, Node and most agents refuse:
  `ironclaw_host_os::file::real_path` replaces `std::fs::canonicalize`.
- **Private files** rely on the user profile's access list, which Windows
  applies to everything in it. The master key gets a list of its own.
- **`zlo update`** installs the prebuilt release. A program that runs cannot be
  overwritten but can be renamed, so the old one is moved aside
  (`<name>.zlo-old-<n>`) and deleted at a later start.

## Not there yet

- The programs are not signed, so SmartScreen may ask before the first start.
- There is a build for x86_64 only. Windows on Arm runs it through emulation.
- Reading Antigravity's conversations (import, picking a turn up after an error)
  needs `sqlite3.exe` on `PATH`; Windows has none of its own.
- Antigravity's own rules files are copied, not linked, each time ZLO starts it:
  a file link needs a right most accounts lack. An edit made meanwhile shows at
  the next start.
- Settings sync leaves out the coding agents' own rules and skills files
  (`config_sync/cli_home.rs`), whose guard against links is written for Unix.
- `zlo update` run by an agent ends with that agent's turn. From the app or a
  terminal it goes on by itself.
- `zlo triage` does not offer to install a missing coding agent.
- The service panel of the web interface says the service is unsupported. The
  commands (`zlo service …`) do the same work.
- Blood scripts have no filesystem sandbox on Windows (only job-object resource
  limits), so running them requires setting `ZLO_SCRIPT_ALLOW_UNSANDBOXED=1`.
