# Inventory: the first day, the engine, and what answers hold

Setup in the garden, starting and keeping this computer's engine, and the blocks of an answer that are
drawn instead of written, feature by feature.

Paths: Rune under `tools/ironclaw_rune/app/src/`, Blood under `tools/ironclaw_blood/app/`. "Picture"
means the scene was drawn at 1440x900 and compared by eye with the Rune app's picture of the same name.
"Live" means driven against an isolated data folder and gateway (backend 13, port 33113) with stand-in
command-line agents on 2026-12-23. Everything runs on Linux; macOS was not tried anywhere, and what is
only for it is marked.

PARITY_VERIFIED: tested, and seen both live and beside Rune's picture. TESTED: tests, and one of the two.
IMPLEMENTED: written and compiled, with less than that; the Gaps column says what was not seen.

## The engine of this computer

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| ENG-01 | Finds the engine: beside the app, the installed one, the one a build made; an app without one of its own never starts one | `service.rs` (`paths`, `backend_binary`, `light_bundle`) | - | `engine/finding.blood` | @ENG01 | `engine_tests` | live | Linux; macOS bundle rules ported, untried | |
| ENG-02 | Starts it when nothing answers and this computer's is meant: not with `IRONCLAW_DESKTOP_URL`, an unreadable list, an old pairing not moved yet, or the switch off | `service.rs` (`start`, `set_allowed`), `main.rs` | ENG-01, computers | `engine/engine.blood` (`sync`, `allow`), `link/link.blood` (`begin`), `computers/computers.blood` (`runs_here`) | @ENG02 | `engine_tests`, `computers_tests` | live | all | |
| ENG-03 | One engine for both desktop apps: one that is there is used, never doubled and never signalled; one left behind by a dead app is replaced | `service.rs` (`stop_stale`, `supervise`) | - | `engine/keeper.blood` | @ENG03 | `engine_tests` | live | Linux; on macOS the process list is read by `ps` | |
| ENG-04 | One that ends by itself starts again, later each time; its own error is said at once | `service.rs` (`classify_exit`, `startup_error`) | ENG-02 | `engine/engine.blood` (`ended`), `engine/keeper.blood` | @ENG04 | `engine_tests` | live | all | |
| ENG-05 | The first start is waited for: 45 seconds, knocked at often, before anything is called a failure | `state.rs`, `service.rs` | ENG-02 | `link/link.blood` (`knock_after`) | @ENG05 | `link_tests` | live | all | |
| ENG-06 | Restart (Settings, after an agent is installed, after Tailscale access) and what waits for it | `service.rs` (`restart`), `cli_install.rs` (`restart_now`, `poll_restarted`) | ENG-03 | `engine/engine.blood` (`restart`), `providers/install.blood` (`restart`, `came_back`) | @ENG06 | `engine_tests` | none | all | |
| ENG-07 | Closing the app stops the engine it started and only that; SIGTERM waits for it | `service.rs` (`stop`, `stop_on_terminate`, `shut_down`) | - | `engine/engine.blood` (`leave`, `wait_gone`), `core/loop.blood` | @ENG07 | `engine_tests` | live | all | |
| ENG-08 | One window for a data folder: a second launch brings the first one forward and ends | `main.rs` | host patch 0003, 0004 | `engine/single.blood`, `main.blood` | @ENG08 | `single_tests` | live | Linux; on macOS the system does it for a bundle | |
| ENG-09 | The search path of the person's own shell, read once and kept until a start-up file changes | `login_path.rs` | - | `engine/login_path.blood` | @ENG09 | `login_path_tests` | live | all | |
| ENG-10 | Files, folders and links open in the app the system picks; the file manager shows one | `system.rs` (`open`, `reveal`) | - | `engine/system.blood` | @ENG10 | `engine_tests` | none | all | |
| ENG-11 | Folders ZLO may read on macOS: bookmarks kept, handed to the engine, "Restart to use" | `folder_access.rs` | macOS security scope | none | BLOCKED | none | none | macOS only | Blood has no bridge to `NSURL` bookmarks; on Linux nothing asks for it |
| ENG-12 | launchd: jobs of an older ZLO retired at the first start | `service.rs` (`retire_launchd_jobs`) | - | `engine/keeper.blood` | IMPLEMENTED | `engine_tests` (the names) | none | macOS only | untried |
| ENG-13 | A new version of the app reopens itself | `relaunch.rs` | updates | `updates/relaunch.blood` (settings worker) | see `settings.md` | | | Linux | |
| ENG-14 | Signing in to the desktop without a password | `auto_login.rs` | - | `general/startup.blood` (settings worker) | see `settings.md` | | | Linux | |
| ENG-15 | "Run ZLO on this computer" where nothing answers and the switch is off | `disconnected.rs` | computers | `frame/away.blood`, `computers/computers.blood` (`run_here`) | @ENG15 | `computers_tests` | none | all | |

## Agents' command-line programs

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| CLI-01 | Installs in the row, its last line shown, cancelled with everything it started | `cli_install.rs` | - | `providers/install.blood` (settings worker) | @CLI01 | `install_tests` | live, with a stand-in installer | all | |
| CLI-02 | Looks for the agent after an install, says when a restart of the engine is needed, restarts it and looks again | `cli_install.rs` (`find`, `needs_restart`, `poll_restarted`) | ENG-06 | `providers/install.blood` | @CLI02 | `install_tests` | live | all | |
| CLI-03 | An install made in a terminal is noticed | `cli_install.rs` (`after_terminal_install`) | - | `providers/install.blood` (`after_terminal`) | @CLI03 | none | none | all | |
| CLI-04 | An agent that arrives runs in every install at once: its sessions come in, setup lists it | `cli_install.rs` (`installed`, `landed`) | link, welcome | `providers/install.blood` (`installed`) | @CLI04 | `welcome_tests` | none | all | |

## Setup, in the garden

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| DAY-01 | Shows once, on an engine with no conversations where setup was never done; the record is shared with the Rune app | `onboarding/mod.rs` (`resolve`, `decide`) | link | `welcome/welcome.blood` | @DAY01 | `welcome_tests` | live | all | |
| DAY-02 | Stands beside the garden, covers it in a small window; "Not now" and Escape put it off; Nova says what each step is | `mission/first_day.rs`, `onboarding/view.rs` | pane | `mission/setup.blood`, `welcome/welcome.blood` (`word`) | @DAY02 | `welcome_tests` | pictures | all | |
| DAY-03 | The four steps on top, the one that is on highlighted, any earlier one a press away | `onboarding/stepper.rs` | - | `welcome/stepper.blood` | @DAY03 | `welcome_tests` | pictures | all | The highlight fades where Rune's glides from step to step |
| DAY-04 | Computers: this one and every saved one, how each is, picking one moves there | `onboarding/gateway.rs` | computers | `welcome/connect.blood`, `welcome/far.blood` | @DAY04 | none | pictures | all | |
| DAY-05 | This computer's name | `onboarding/gateway.rs` | - | `welcome/connect.blood` | @DAY05 | none | pictures | all | |
| DAY-06 | "Let your other computers use this one" over Tailscale | `onboarding/tailnet_access.rs` | computers | `welcome/connect.blood`, `welcome/far.blood` | @DAY06 | none | picture | all | Not switched on for real |
| DAY-07 | Add a computer, in place | `onboarding/gateway.rs` | computers | `computers/add_view.blood` | @DAY07 | see computers | picture | all | |
| DAY-08 | Agents: Codex, Claude Code, Antigravity, Muse once found; each Ready, Checking, Removed, Install or Sign in | `onboarding/agents.rs`, `onboarding/agents/*` | orchestration catalog | `welcome/agents.blood` | @DAY08 | `welcome_tests` | pictures | all | |
| DAY-09 | A sign-in opens a terminal with the command shown, which runs on Enter; Antigravity signs in here; the ones waited for are looked at every two seconds | `onboarding/agents.rs` | CLI-01, `providers/agy.blood` | `welcome/agents.blood`, `engine/system.blood` | @DAY09 | none | picture | all | No real sign-in was made |
| DAY-10 | A provider instead: the key, or ChatGPT's sign-in | `onboarding/agents/providers.rs` | providers | `welcome/offers.blood` | @DAY10 | none | picture | all | |
| DAY-11 | Memory: a Supermemory key (pasted, or the one Hermes holds), or a local wiki | `onboarding/memory.rs` | - | `welcome/memory.blood` | @DAY11 | `welcome_tests` | picture | all | |
| DAY-12 | Projects: folders by repository, all picked, some or none; the import's progress and what did not come in | `onboarding/projects.rs`, `onboarding/projects/*` | inbox | `welcome/projects.blood`, `welcome/folders.blood` | @DAY12 | `welcome_tests` | pictures | all | |
| DAY-13 | Sessions are not imported while setup is open | `onboarding/mod.rs` (`holds_launch_import`) | link | `welcome/welcome.blood` (`holds_import`) | @DAY13 | `welcome_tests` | none | all | |
| DAY-14 | "Nothing here can answer yet" on a garden where no agent is signed in and no provider set | `mission/first_day.rs` | DAY-08 | `welcome/agents.blood` (`mute`) | @DAY14 | `welcome_tests` | picture | all | |
| DAY-15 | The step's body scrolls under a fixed head and foot, and fades where it goes on | `onboarding/view.rs` | - | `welcome/welcome.blood` (`step`, `settle`) | @DAY15 | none | pictures | all | |

## What answers hold

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| RICH-01 | A bar chart: round axis, names under it, the figure of the bar under the pointer, the others dim | `chat/visual.rs`, rune-kit `chart/bar.rs` | `client/visual.blood` | `rich/visual.blood`, `rich/scale.blood` | @RICH01 | `scale_tests`, `visual_tests` | pictures chat-charts, dark and light | all | |
| RICH-02 | A line chart of up to six series: legend, guide and dots at the pointer, gaps | `chat/visual.rs`, rune-kit `chart/line.rs` | RICH-01 | `rich/visual.blood` | @RICH02 | `scale_tests` | pictures chat-charts | all | |
| RICH-03 | Area and pie charts, a table, stat tiles | `chat/visual.rs` | RICH-01 | `rich/visual.blood` | @RICH03 | `visual_tests` | picture rich-charts | all | A slice says its figure on its name, not on itself |
| RICH-04 | "Drawing visual…" while one arrives; why one cannot be drawn, with its source | `chat/visual.rs` | - | `rich/rich.blood` | @RICH04 | `rich_tests` | picture rich-broken | all | |
| RICH-05 | Callouts, facts, before and after, steps, sizes | `chat/notes.rs`, rune-kit `notes.rs` | - | `rich/notes.blood` | @RICH05 | `rich_tests` | pictures chat-notes, dark and light | all | |
| RICH-06 | Mermaid flowcharts | rune-mermaid `graph/flowchart.rs` | Blood `mermaid` | `rich/graph.blood` | @RICH06 | `rich_tests` | picture chat-diagram, rich-flow | all | The shapes of `@{ shape: … }`, `linkStyle` and edge ids are read past |
| RICH-07 | Mermaid sequence diagrams | rune-mermaid `sequence/*` | - | `rich/sequence.blood` | @RICH07 | `rich_tests` | picture rich-sequence | all | Boundary, control, entity, database, collections and queue heads are drawn as boxes |
| RICH-08 | Mermaid state, class and entity diagrams | rune-mermaid `graph/*` | Blood `mermaid` | `rich/graph.blood` | @RICH08 | `rich_tests` | picture rich-graphs | all | `classDef` and `style` tints are read past |
| RICH-09 | Mermaid gantt and pie charts, mind maps, timelines | rune-mermaid `chart/*` | - | `rich/gantt.blood`, `rich/days.blood`, `rich/plots.blood` | @RICH09 | `rich_tests` | picture rich-plans | all | |
| RICH-10 | Mermaid journeys, git graphs, quadrant and XY charts, sankey, block, requirement and C4 diagrams | rune-mermaid `chart/*`, `graph/*` | - | none | INVENTORIED | none | none | all | Shown as their source, as both apps do for a kind they do not know |
| RICH-11 | A diagram grows while it arrives and never flashes its source | rune-mermaid `fence.rs` | - | `rich/rich.blood` (`fence`) | @RICH11 | `rich_tests` | none | all | It is laid out anew with each line; Rune holds what is there in its place and glides |
| RICH-12 | A diagram wider than the column | rune-mermaid | - | `rich/figure.blood` (`card`) | @RICH12 | none | picture rich-graphs | all | Drawn smaller; Rune scrolls it sideways below 3/4 size |
| RICH-13 | Formulas: `math` fences, `$$` equations, `$…$` and `\(…\)` in a line | rune-kit `markdown/parser/math.rs`, ratex | Blood `math.tex` | `rich/math.blood`, `kit/formula.blood` | @RICH13 | `rich_tests` | pictures chat-diagram, rich-math | all | `\underbrace`, `\dot`, `array` with its own columns and colours stay as written |
| RICH-14 | A formula is copied, searched and read as it was written | rune-kit `markdown` | kit reader | `kit/prose.blood`, `kit/document.blood` | @RICH14 | `rich_tests` | none | all | |
| RICH-15 | Colours of code | rune-kit syntax | Blood `syntax` | `kit/markdown.blood` | @RICH15 | none | pictures of the chat | all | see below |
| RICH-16 | The picture viewer: zoom, drag, double click, fit, keys, albums | `chat/viewer.rs` | images | `mission/pictures.blood` (pane worker) | @RICH16 | `making_tests` | picture chat-viewer | all | |
| RICH-17 | A staged picture, and one sent from this computer, open in the viewer | `chat/thumbs.rs`, `chat/rows.rs` | RICH-16 | `compose/files.blood`, `chat/chat.blood`, `mission/pictures.blood` (`show`) | @RICH17 | none | none | all | |
| RICH-18 | Attachments are fetched into the download folder, whole or not at all | `chat/downloads.rs` | - | `chat/chat.blood` (chat worker) | see `chat.md` | | | all | |
| RICH-19 | Paths in an answer are links | `chat/file_links.rs` | - | `chat/links.blood` (chat worker) | see `chat.md` | | | all | |
