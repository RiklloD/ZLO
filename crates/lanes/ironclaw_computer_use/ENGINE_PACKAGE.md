# Computer use engine packages (`zlo.computer_use_engine.v1`)

ZLO drives desktop apps through an *engine*: a program that speaks MCP over
stdio (`initialize`, `tools/list`, `tools/call`) and acts on the desktop of the
machine it runs on. ZLO offers several engines as Computer Use plugins
(Settings → Plugins → Computer Use); the person installs the one they want and
can switch at any time. This file is the contract between ZLO and an engine's
release. An engine repository that follows it can be offered by adding one
descriptor to `engines/` in this crate. Nothing about an engine is compiled into
ZLO.

## What ZLO knows about an engine (in this repository)

`engines/<engine>.json`, one per engine, data only:

```json
{
  "engine": "cua-driver",
  "name": "Cua Driver",
  "summary": "One line for the plugin card.",
  "source": "https://github.com/<owner>/<repo>",
  "release": "<git tag>",
  "assets": {
    "macos-arm64":   { "url": "https://github.com/.../<file>.zip", "sha256": "<hex>" },
    "linux-x86_64":  { "url": "...", "sha256": "..." },
    "windows-x86_64": { "url": "...", "sha256": "..." }
  },
  "hosts": ["github.com", "release-assets.githubusercontent.com", "objects.githubusercontent.com"]
}
```

Platforms: `macos-arm64`, `macos-x86_64`, `linux-x86_64`, `linux-arm64`,
`windows-x86_64`, `windows-arm64`. A platform without an asset shows the engine
as unavailable there. The SHA-256 pin is the trust anchor: ZLO refuses any
other bytes.

## Updates without a new ZLO

Publish the same descriptor, for the new release, as a release asset named
`<engine>.json` (both engine repositories' release workflows already do). When
the person opens Settings → Plugins, ZLO reads
`<source>/releases/latest/download/<engine>.json` (at most once an hour, ten
minutes after a failed read) and offers that release in place of the shipped
one when:

- it passes the same checks as a shipped descriptor;
- `engine` and `source` are the shipped ones;
- every asset URL is a file of that release:
  `<source>/releases/download/<release>/<file>`;
- `release` sorts after the shipped one (digit runs compare as numbers), so a
  "latest" that points back never offers a downgrade.

`hosts` is always the shipped list: a release cannot widen where ZLO
downloads from. The installed engine then shows **Update**, which installs the
new release exactly like Install (checksum from the release's descriptor,
archive bounds, manifest, executable, macOS code signature, atomic switch).
For an update the trust anchor is therefore the engine repository's releases,
fetched over HTTPS through the policy-checked egress, not a pin compiled into
ZLO. Shipping a new `engines/<engine>.json` with ZLO still works and wins when
it is the newer release.

## The release asset

One `.zip` per platform. At its root, `zlo-engine.json`; everything the engine
needs beside it. Bounds: at most 256 MiB downloaded, 1 GiB unpacked, 20 000
entries. Entries must stay inside the package. Symbolic links are allowed only
when relative and resolving inside the package (macOS frameworks need them);
devices, pipes and absolute links are refused.

### `zlo-engine.json`

```json
{
  "schema": "zlo.computer_use_engine.v1",
  "engine": "cua-driver",
  "name": "Cua Driver",
  "version": "0.69.1-zlo.1",
  "platform": "macos-arm64",
  "launch": {
    "executable": "CuaDriver.app/Contents/MacOS/cua-driver",
    "args": ["mcp", "--direct"],
    "env": { "SOME_FIXED_SWITCH": "1" }
  },
  "macos_app": "CuaDriver.app",
  "catalog": "catalog.json",
  "guidance": "guidance.md",
  "pointer": "One sentence ZLO puts in the system prompt while this engine is on.",
  "result_dialect": "generic",
  "session_env": {
    "cursor_observation_file": "SOME_ENGINE_VARIABLE",
    "action_screenshots": "OTHER_ENGINE_VARIABLE"
  }
}
```

| Field | Meaning |
|---|---|
| `engine` | Same id as the descriptor (`[a-z0-9-]`, ≤ 48). A package for another engine is refused. |
| `platform` | Must equal the platform the descriptor listed it under. |
| `launch.executable` | Relative path (forward slashes) to the program ZLO starts. Must be a regular executable file inside the package. It may be a script that `exec`s the MCP server; any helper it starts must exit with it. |
| `launch.args` | Arguments that start the MCP server on stdio. ZLO starts the executable with the package root as its working directory, so relative paths work. |
| `launch.env` | Fixed, non-secret variables. The process otherwise gets a scrubbed environment (`HOME`, `USER`, `LOGNAME`, `PATH`, `TMPDIR`, locale; on Linux also `DISPLAY`, `WAYLAND_DISPLAY`, `XAUTHORITY`, `XDG_RUNTIME_DIR`, `XDG_SESSION_TYPE`, `XDG_CURRENT_DESKTOP`, `DBUS_SESSION_BUS_ADDRESS`; on Windows also `SystemRoot`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `TEMP`, `TMP`). |
| `macos_app` | Optional. On macOS ZLO runs `codesign --verify --strict` on this bundle before switching to the package. |
| `catalog` | File with `{"instructions": "<the server's initialize instructions>", "tools": [<tools/list entries verbatim>]}`. ZLO offers these tools without starting the engine; generate it from the built engine, never by hand. |
| `guidance` | Markdown usage guide written for ZLO. ZLO hands it to the agent once per session, with the first result, so it costs nothing in threads that never use computer use. Write it for a model that sees each tool as `computer_use_<name>`. |
| `pointer` | One sentence for the system prompt (≤ 300 characters), naming the first tool to call. When a thread has many tools, ZLO defers computer use behind `tool_search` like any other tool group; the pointer should say to search for "computer use" when the tools are not listed. |
| `result_dialect` | How ZLO reads the app, window and element labels out of results for its live view: `open_computer_use`, or `generic` (screenshots only). |
| `session_env.cursor_observation_file` | Optional. A variable ZLO sets per session to a private file path; the engine writes the pointer position there (`{"x","y"}` JSON) for ZLO's live view. |
| `session_env.action_screenshots` | Optional. A variable ZLO sets to `1` when the session's model can see images and `0` when it cannot, so the engine can skip capturing screenshots nobody reads. |

Unknown fields are refused, so a newer package fails clearly on an older ZLO.

### Results

`tools/call` results are ordinary MCP content: `text` parts and at most one
`image` part (`image/png` or `image/jpeg`, base64). ZLO shows that image in its
live view and gives it to vision models with the result. A result with
`isError: true` is model-visible, never a host failure.

### Process model

ZLO starts one engine process per thread when the thread first uses computer
use, kills it on Stop, after 15 minutes idle, or when the person switches or
removes the engine. On macOS and Linux the engine starts as the leader of its
own process group, and ZLO kills the whole group, so a helper the engine left
behind goes with it. The process runs as a child of ZLO's backend, so on macOS
the Accessibility and Screen Recording grants belong to ZLO. An engine that
needs a daemon must still answer on stdio and must not ask for its own grants.
