# Inventory: the first day, the engine, and what answers hold

Setup in the garden, starting and keeping this computer's engine, and the blocks of an answer that are
drawn instead of written, feature by feature.

Paths: Rune under `tools/ironclaw_rune/app/src/`, Blood under `tools/ironclaw_blood/app/`. "Picture"
means the scene was drawn at 1440x900 and compared by eye with the Rune app's picture of the same name.
"Live" means driven against an isolated data folder and gateway (backend 13, port 33113) with stand-in
command-line agents on 2026-12-23. Everything runs on Linux. On macOS the engine was driven with `dev/engine-check` and
setup from the first launch to the garden with `dev/first-day`, both with stand-ins, the same day.

PARITY_VERIFIED: tests, seen live, and beside Rune's picture where Rune has one. TESTED: tests, and seen in a
picture or live, or a part of it not seen (the Gaps column says which). IMPLEMENTED: written, compiled and
seen, but without a test of its own.

## The engine of this computer

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| ENG-01 | Finds the engine: beside the app, the installed one, the one a build made; an app without one of its own never starts one | `service.rs` (`paths`, `backend_binary`, `light_bundle`) | - | `engine/finding.blood` | PARITY_VERIFIED | `engine_tests` | live; macOS: `dev/engine-check` | all |  |
| ENG-02 | Starts it when nothing answers and this computer's is meant: not with `IRONCLAW_DESKTOP_URL`, an unreadable list, an old pairing not moved yet, or the switch off | `service.rs` (`start`, `set_allowed`), `main.rs` | ENG-01, computers | `engine/engine.blood` (`sync`, `allow`), `link/link.blood` (`begin`), `computers/computers.blood` (`runs_here`) | PARITY_VERIFIED | `engine_tests`, `computers_tests` | live | all |  |
| ENG-03 | One engine for both desktop apps: one that is there is used, never doubled and never signalled; one left behind by a dead app is replaced | `service.rs` (`stop_stale`, `supervise`) | - | `engine/keeper.blood` | PARITY_VERIFIED | `engine_tests` | live; macOS: `dev/engine-check` (the app killed, launchd has the engine, the next launch replaces it) | all | On macOS `ps` tells the whole path, so only the file name says whether it is an engine: a program in a folder named "ironclaw" was one before |
| ENG-04 | One that ends by itself starts again, later each time; its own error is said at once | `service.rs` (`classify_exit`, `startup_error`) | ENG-02 | `engine/engine.blood` (`ended`), `engine/keeper.blood` | PARITY_VERIFIED | `engine_tests` | live: killed, and one whose settings it refuses | all |  |
| ENG-05 | The first start is waited for: 45 seconds, knocked at often, before anything is called a failure | `state.rs`, `service.rs` | ENG-02 | `link/link.blood` (`knock_after`) | PARITY_VERIFIED | `link_tests` | live | all |  |
| ENG-06 | Restart (Settings, after an agent is installed, after Tailscale access) and what waits for it | `service.rs` (`restart`), `cli_install.rs` (`restart_now`, `poll_restarted`) | ENG-03 | `engine/engine.blood` (`restart`), `providers/install.blood` (`restart`, `came_back`), `plugins/computer.blood` ("Restart ZLO backend") | PARITY_VERIFIED | `engine_tests`, `plugins_tests` | live: from an installed agent | all | The button of Computer Use was not pressed live: that needs its engine installed |
| ENG-07 | Closing the app stops the engine it started and only that; SIGTERM waits for it | `service.rs` (`stop`, `stop_on_terminate`, `shut_down`) | - | `engine/engine.blood` (`leave`, `wait_gone`), `core/loop.blood` | PARITY_VERIFIED | `engine_tests` | live; macOS: `dev/engine-check` | all |  |
| ENG-08 | One window for a data folder: a second launch brings the first one forward and ends | `main.rs` | host patch 0003, 0004 | `engine/single.blood`, `main.blood` | TESTED | `single_tests` | live: the second launch ends in 10 ms, one engine; macOS: in 50 ms, from the program itself | all | Whether the compositor brings the first window forward was not seen: neither test screen has one |
| ENG-09 | The search path of the person's own shell, read once and kept until a start-up file changes | `login_path.rs` | - | `engine/login_path.blood` | PARITY_VERIFIED | `login_path_tests` | live: a folder an installer added to the login path is there after the restart | all |  |
| ENG-10 | Files, folders and links open in the app the system picks; one that does not open says why | `system.rs` (`open`, `open_told`) | - | `engine/system.blood`, `link/link.blood`, `link/opening.blood` | TESTED | `opening_tests` | live, with a stand-in opener | Linux; macOS with a stand-in | "Show in the file manager" is Classic's and left out. On macOS nothing real was opened: it would come up on the person's screen |
| ENG-11 | Folders ZLO may read on macOS: bookmarks kept, handed to the engine, "Restart to use" | `folder_access.rs` | macOS security scope | `mac/folders.blood`, `host/folders_mac.m`, `engine/keeper.blood` (`Order.grants`) | TESTED | `folders_tests`, `engine_tests`, `dev/host-check` | live: a folder added, "Restart ZLO's backend" pressed, the new engine opened it, the next launch handed it over at once; its bookmark in no argument, environment or log (`dev/engine-check`) | macOS only | The panel itself was never opened: `--drive` answers for it (`folder:PATH`) |
| ENG-12 | launchd: jobs of an older ZLO retired at the first start | `service.rs` (`retire_launchd_jobs`) | - | `engine/keeper.blood` (`retire_jobs`) | TESTED | `engine_tests` (a stand-in `launchctl`, a folder of its own) | none | macOS only | Never with the real launchd: this Mac has no such job |
| ENG-13 | A new version of the app reopens itself | `relaunch.rs` | updates | `updates/relaunch.blood` | PARITY_VERIFIED | `relaunch_tests` | live | Linux | Counted as U6 in `inbox-and-frame.md` |
| ENG-14 | Signing in to the desktop without a password | `auto_login.rs` | - | `general/startup.blood` | PARITY_VERIFIED | `startup_tests` | picture settings | Linux | Counted as GEN-02 in `settings.md` |
| ENG-15 | "Run ZLO on this computer" where nothing answers and the switch is off | `disconnected.rs` | computers | `frame/away.blood`, `computers/computers.blood` (`run_here`) | PARITY_VERIFIED | `computers_tests` | live | all |  |

## Agents' command-line programs

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| CLI-01 | Installs in the row, its last line shown, cancelled with everything it started | `cli_install.rs` | - | `providers/install.blood` (settings worker) | PARITY_VERIFIED | `install_tests` | live, with a stand-in installer; macOS: `dev/first-day` | all |  |
| CLI-02 | Looks for the agent after an install, says when a restart of the engine is needed, restarts it and looks again | `cli_install.rs` (`find`, `needs_restart`, `poll_restarted`) | ENG-06 | `providers/install.blood` | PARITY_VERIFIED | `install_tests` | live: "Restart ZLO's backend", then "Not signed in" | all |  |
| CLI-03 | An install made in a terminal is noticed | `cli_install.rs` (`after_terminal_install`) | - | `providers/install.blood` (`after_terminal`) | TESTED | `install_tests` | none | all | Not seen live |
| CLI-04 | An agent that arrives runs in every install at once: its sessions come in, setup lists it | `cli_install.rs` (`installed`, `landed`) | link, welcome | `providers/install.blood` (`installed`) | TESTED | `welcome_tests`, `install_tests` | live: the list of agents | all |  |

## Setup, in the garden

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| DAY-01 | Shows once, on an engine with no conversations where setup was never done; the record is shared with the Rune app | `onboarding/mod.rs` (`resolve`, `decide`) | link | `welcome/welcome.blood` | PARITY_VERIFIED | `welcome_tests` | live; macOS: `dev/first-day` | all |  |
| DAY-02 | Stands beside the garden, covers it in a small window; "Not now" puts it off; Nova says what each step is | `mission/first_day.rs`, `onboarding/view.rs` | pane | `mission/setup.blood`, `welcome/welcome.blood` (`word`) | TESTED | `welcome_tests` | pictures mission-first-day*, live, also in a small window; macOS: `dev/first-day` | all | In a small window Rune lets the buttons of a long step lie on Nova's sentence; here they end above it |
| DAY-03 | The four steps on top, the one that is on highlighted, any earlier one a press away | `onboarding/stepper.rs` | - | `welcome/stepper.blood` | TESTED | `welcome_tests` | pictures, live; macOS: `dev/first-day` | all | The highlight fades where Rune's glides from step to step |
| DAY-04 | Computers: this one and every saved one, how each is, picking one moves there | `onboarding/gateway.rs` | computers | `welcome/connect.blood`, `welcome/far.blood` | PARITY_VERIFIED | `welcome_tests` | `onboarding-connect-access`; live, `dev/tailnet --fresh`: Studio added, there and back | all |  |
| DAY-05 | This computer's name | `onboarding/gateway.rs` | - | `welcome/connect.blood` | PARITY_VERIFIED | `welcome_tests` | pictures, live; macOS: `dev/first-day` | all |  |
| DAY-06 | "Let your other computers use this one" over Tailscale | `onboarding/tailnet_access.rs` | computers | `welcome/connect.blood`, `welcome/far.blood` | PARITY_VERIFIED | `welcome_tests` | `onboarding-connect-access`; live with a played tailnet | all | A real tailnet was never asked |
| DAY-07 | Add a computer, in place | `onboarding/gateway.rs` | computers | `computers/add_view.blood` | PARITY_VERIFIED | `welcome_tests` | `onboarding-pairing`; live: one click over a played tailnet | all |  |
| DAY-08 | Agents: Codex, Claude Code, Antigravity, Muse once found; each Ready, Checking, Removed, Install or Sign in | `onboarding/agents.rs`, `onboarding/agents/*` | orchestration catalog | `welcome/agents.blood` | PARITY_VERIFIED | `welcome_tests` | pictures, live; macOS: `dev/first-day` | all |  |
| DAY-09 | A sign-in opens a terminal with the command shown, which runs on Enter; Antigravity signs in here; the ones waited for are looked at every two seconds | `onboarding/agents.rs` | CLI-01, `providers/agy.blood` | `welcome/agents.blood`, `engine/system.blood` | TESTED | `install_tests` ("a terminal shows the command and waits for Enter") | picture, live with a stand-in terminal and agent; macOS: `dev/first-day`, the line of the Terminal window run by zsh | all | No real sign-in was made; Antigravity's was not tried. On macOS Terminal itself never came up |
| DAY-10 | A provider instead: the key, or ChatGPT's sign-in | `onboarding/agents/providers.rs` | providers | `welcome/offers.blood` | PARITY_VERIFIED | `welcome_tests`; the sign-in itself `providers_tests` | `mission-first-day-providers`; live: a made-up key saved and in use | all | ChatGPT's page was opened by a stand-in; nobody signed in |
| DAY-11 | Memory: a Supermemory key (pasted, or the one Hermes holds), or a local wiki | `onboarding/memory.rs` | - | `welcome/memory.blood` | PARITY_VERIFIED | `welcome_tests` | picture, live: the wiki is built; macOS: `dev/first-day` | all | No Supermemory key was saved live |
| DAY-12 | Projects: folders by repository, all picked, some or none; the import's progress and what did not come in | `onboarding/projects.rs`, `onboarding/projects/*` | inbox | `welcome/projects.blood`, `welcome/folders.blood` | PARITY_VERIFIED | `welcome_tests` | pictures, live: two folders brought in, and none; macOS: `dev/first-day` | all |  |
| DAY-13 | Sessions are not imported while setup is open | `onboarding/mod.rs` (`holds_launch_import`) | link | `welcome/welcome.blood` (`holds_import`) | TESTED | `welcome_tests` | live: nothing came in before the last step; macOS: `dev/first-day` | all |  |
| DAY-14 | "Nothing here can answer yet" on a garden where no agent is signed in and no provider set | `mission/first_day.rs` | DAY-08 | `welcome/agents.blood` (`mute`) | TESTED | `welcome_tests` | picture mission-mute | all |  |
| DAY-15 | The step's body scrolls under a fixed head and foot, and fades where it goes on | `onboarding/view.rs` | - | `welcome/welcome.blood` (`step`, `settle`) | PARITY_VERIFIED | `welcome_tests`, `picking_tests` (the wheel) | `onboarding-agents-long`, live | all |  |

## What answers hold

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| RICH-01 | A bar chart: round axis, names under it, the figure of the bar under the pointer, the others dim | `chat/visual.rs`, rune-kit `chart/bar.rs` | `client/visual.blood` | `rich/visual.blood`, `rich/scale.blood` | TESTED | `scale_tests`, `visual_tests`, `pointer_tests` | pictures chat-charts, chat-charts-light, live: in an answer of Nova, the pointer and the wheel | all |  |
| RICH-02 | A line chart of up to six series: legend, guide and dots at the pointer, gaps | `chat/visual.rs`, rune-kit `chart/line.rs` | RICH-01 | `rich/visual.blood` | TESTED | `scale_tests` | pictures chat-charts, chat-charts-light | all |  |
| RICH-03 | Area and pie charts, a table, stat tiles | `chat/visual.rs` | RICH-01 | `rich/visual.blood` | TESTED | `visual_tests` | picture rich-charts | all | A slice says its figure on its name, not on itself |
| RICH-04 | "Drawing visual…" while one arrives; why one cannot be drawn, with its source | `chat/visual.rs` | - | `rich/rich.blood` | TESTED | `rich_tests` | picture rich-broken | all |  |
| RICH-05 | Callouts, facts, before and after, steps, sizes | `chat/notes.rs`, rune-kit `notes.rs` | - | `rich/notes.blood` | TESTED | `rich_tests` | pictures chat-notes, chat-notes-light | all |  |
| RICH-06 | Mermaid flowcharts: all 48 shapes, `linkStyle`, edge ids, `classDef`, `class`, `style`, `:::`; the lines of a thing, or one line, light under the pointer | rune-mermaid `graph/flowchart.rs`, `layout/*`, `canvas/hover.rs` | Blood `mermaid` | `rich/graph.blood`, `rich/layered.blood`, `rich/routes.blood`, `rich/shapes.blood`, `rich/sheet.blood` | TESTED | `rich_tests`, `layered_tests`, `pointer_tests` | pictures chat-diagram, rich-flow, rich-shapes, live: the pointer | all |  |
| RICH-07 | Mermaid sequence diagrams | rune-mermaid `sequence/*` | - | `rich/sequence.blood` | TESTED | `rich_tests` | picture rich-sequence | all |  |
| RICH-08 | Mermaid state, class and entity diagrams | rune-mermaid `graph/*` | Blood `mermaid` | `rich/graph.blood`, `rich/layered.blood`, `rich/routes.blood` | TESTED | `rich_tests`, `layered_tests` | picture rich-graphs | all |  |
| RICH-09 | Mermaid gantt and pie charts, mind maps, timelines | rune-mermaid `chart/*` | - | `rich/gantt.blood`, `rich/days.blood`, `rich/plots.blood` | TESTED | `rich_tests` | picture rich-plans | all |  |
| RICH-10 | Mermaid journeys, git graphs, quadrant and XY charts, sankey, block, requirement and C4 diagrams | rune-mermaid `chart/*`, `graph/*` | - | `rich/charts.blood`, `rich/more.blood` | TESTED | `rich_tests` (each kind draws) | pictures rich-axes, rich-git, rich-blocks, rich-c4 | all | Read beside the Rust, not beside its pictures: Rune has no scene of these |
| RICH-11 | A diagram grows while it arrives and never flashes its source | rune-mermaid `fence.rs` | - | `rich/rich.blood` (`fence`) | TESTED | `rich_tests` | none | all | It is laid out anew with each line; Rune holds what is there in its place and glides |
| RICH-12 | A diagram wider than the column: down to three quarters of its size, then its middle, fading at the sides | rune-mermaid `canvas/scene.rs` | - | `rich/figure.blood` (`card`) | PARITY_VERIFIED | `mermaid_tests` (its layout), `pointer_tests` (the card) | picture rich-wide; live in both apps, the same diagram in the sheet | all | Blood's card is 4 pt taller there |
| RICH-13 | Formulas: `math` fences, `$$` equations, `$…$` and `\(…\)` in a line | rune-kit `markdown/parser/math.rs`, ratex | Blood `math.tex` | `rich/math.blood`, `rich/math_parts.blood`, `kit/formula.blood` | TESTED | `rich_tests` | pictures chat-diagram, rich-math, rich-math-more | all | A few rare commands stay as written (known-gaps.md) |
| RICH-14 | A formula is copied, searched and read as it was written | rune-kit `markdown` | kit reader | `kit/prose.blood`, `kit/document.blood` | TESTED | `rich_tests` | pictures | all |  |
| RICH-15 | Colours of code | rune-kit syntax | Blood `syntax` | `kit/markdown.blood`, `kit/tongues.blood` | TESTED | `tongues_tests` | pictures of the chat | all | Rust, JSON, Python, shell, JavaScript and TypeScript, SQL and Blood by the `syntax` package; the other languages Rune knows by `kit/tongues.blood`, by words and marks rather than by a grammar |
| RICH-16 | The picture viewer: zoom, drag, double click, fit, keys, albums | `chat/viewer.rs` | images | `mission/pictures.blood` (pane worker) | TESTED | `making_tests` | picture chat-viewer | all | |
| RICH-17 | A staged picture, and one sent from this computer, open in the viewer | `chat/thumbs.rs`, `chat/rows.rs` | RICH-16 | `compose/files.blood`, `chat/chat.blood`, `mission/pictures.blood` (`show`) | PARITY_VERIFIED | none | live: a staged picture in the viewer; one sent before a restart opens in its own app, in both apps; picture chat-viewer | all |  |
| RICH-18 | Attachments are fetched into the download folder, whole or not at all | `chat/downloads.rs` | - | `chat/chat.blood` | PARITY_VERIFIED | `tail_tests` | live in both apps: a sent picture was fetched into a folder of its own under `/tmp/zlo` and is byte for byte the one sent | all |  |
| RICH-19 | Paths in an answer are links | `chat/file_links.rs` | - | `chat/links.blood` | TESTED | `links_tests` | live: the link drawn | all | Counted as CHAT-34 in `chat.md` |

## Scenes

Drawn beside Rune's pictures with `dev/parity mission-first mission-mute onboarding chat-`: `mission-first-day`
and its seven steps, `mission-mute`, `onboarding-*` (Rune's stand in Classic's dialog, here they are the same steps
on the garden's pane), `chat-charts*`, `chat-notes*`, `chat-diagram`, `chat-viewer`. `mission-file` shows the map the
file in `ZLO_SCENE_MAP` holds, in the look of the one in `ZLO_SCENE_PREFS`, as in Rune; without them its garden is empty.

Dropped, because they show the opening Classic plays (`workspace/intro.rs`, which runs only when Mission Control is
not the home): `launch-0.15`, `-0.3`, `-0.45`, `-0.6`, `-0.75`, `-0.9`, `-1.05`, `-1.15`, `-1.25`, `-1.35`, `-1.5`,
`launch-wait`, `launch-0.6-light`, `-1.15-light`, `-1.35-light` and `launch-reduced`. Mission Control's own opening is
the garden's (`mission-dawn`).

## At rest

Measured on 2026-12-23 on Linux with software rendering, the window open and nobody touching it. "All" counts the
context switches of every thread, so the renderer's own are in it.

| | Window thread | All threads | Processor |
|---|---|---|---|
| The garden, over 15 s | 11 wake-ups a second | 156 a second | 9 % of one core |
| The garden with setup beside it, over 20 s | 12 a second | 194 a second | 15 % of one core |

Before `patches/0004-ui-linux-watch-fd.patch` (part of Blood itself since 0.0.23, so the patch is gone) the window's thread woke every 4 ms and drew everything again (6.5 cores, by
the measurement of the garden's worker). The patch is enough for the engine and the second launch as well: an engine that
ends, a knock and a SIGTERM all wake the window.
