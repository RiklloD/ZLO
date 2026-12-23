# Inventory: the desk, and computer use

Mission Control's left bar ("the desk") and the screen share, feature by feature.

Paths: Rune under `tools/ironclaw_rune/app/src/`, Blood under `tools/ironclaw_blood/app/`. "Live" means
driven with the pointer and the keyboard against an isolated gateway (backend 7) with a scripted model on
2026-12-23. "Stand-in" means the same app against a small local server in front of that gateway which
answered the computer-use routes itself, with real JPEG frames: no engine for computer use was driven.
"Picture" means the scene was drawn and compared by eye with the Rune app's picture of the same name.
Platform is Linux throughout; macOS was not tried anywhere.

PARITY_VERIFIED: tested, and seen both live and beside Rune's picture. TESTED: tests, and one of the two.
IMPLEMENTED: written and compiled, with less than that; the Gaps column says what was not seen.

## The desk

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| DESK-01 | Five places in tabs, the picked one named, the wash glides, room for the longest name | `mission/desk/tabs.rs` | prefs `mission_place` | `mission/desk/tabs.blood` | PARITY_VERIFIED | `tabs_tests` | pictures, all places, dark and light; live | Linux | |
| DESK-02 | The place is kept, and comes back | `mission/desk/mod.rs` | prefs | `desk.blood` (`place`, `pick`) | PARITY_VERIFIED | `desk_tests` | live (kept between two starts) | Linux | |
| DESK-03 | Ctrl+1 to 5 go to a place and bring a folded bar back; Escape puts away what the foot opened | `mission/input.rs` | the garden's page | `desk.blood` (`keys`, `show`, `back`) | PARITY_VERIFIED | `desk_tests` | live | Linux | |
| DESK-04 | The bar peeks over the garden as glass while the pointer is at the window's edge | `mission/desk/mod.rs`, `workspace/shell` | the frame's sidebar | `desk.blood` (`peek`), `frame/view.blood` | PARITY_VERIFIED | | pictures mission-sidebar-peek, mission-light-sidebar-peek; live | Linux | |
| DESK-05 | Lists scroll and leave softly at both ends | `mission/pane.rs` (`scroll`) | | `parts.blood` (`scroll`) | TESTED | | picture mission-desk-activity | Linux |  |
| DESK-06 | Activity: what waits, stopped, new, working, strongest first, as its question, finding or doing | `mission/desk/activity.rs`, `going.rs` | the map, attention | `activity.blood`, `going.blood` | PARITY_VERIFIED | `words_tests` | pictures mission-desk-activity, -light, -bare; live | Linux | Long words are cut at a word, in Rune at a letter |
| DESK-07 | The leading sentence, and a bare day; the account hint | `activity.rs` | `zlo.mission.setup.mute` | `activity.blood` | PARITY_VERIFIED |  | pictures mission-desk-activity-bare, mission-mute; live | Linux |  |
| DESK-08 | A press goes to the planet and opens the sheet; the row of the open sheet stays lit | `activity.rs`, `mod.rs` (`visit`) | sheet, garden | `desk.blood` (`visit`) | TESTED | | live | Linux | |
| DESK-09 | Mark read without opening, under the pointer | `activity.rs` | `mission.mark_read` | `activity.blood` | TESTED | | live (it stays read after a restart) | Linux | |
| DESK-10 | Files a result made, and its change, as slips | `activity.rs`, `mission/made.rs` | `zlo.mission.made` | `activity.blood` | PARITY_VERIFIED | `made_tests` | picture mission-desk-activity; live (a slip opens its file) | Linux |  |
| DESK-11 | Projects that start later | `activity.rs`, `mission/held.rs` | `zlo.mission.held` | `activity.blood` (`starts_later`) | PARITY_VERIFIED | `away_tests`, `pane_tests` | live, `dev/tailnet`: waited for Studio, started there once when it was back | Linux | No scene has one |
| DESK-12 | Settled lately: what was put away, when, on every computer | `mission/desk/lately.rs` | ledger route | `lately.blood` | TESTED | `desk_tests`, `words_tests` | picture mission-desk-activity (scrolled out of view) | Linux | |
| DESK-13 | How to be told: here, my phone, stay quiet; behind the bell since 2026-12-23 | `mission/desk/bell.rs` (`presence`) | prefs | `bell.blood` (`presence`) | PARITY_VERIFIED | `herald_tests` | picture mission-desk-bell; live (the bell is struck, the choice is kept) | Linux |  |
| DESK-14 | Agents: who works, computer by computer, helpers under who sent them, finished lately | `mission/desk/agents.rs`, `crew.rs` | inbox, peers, map | `agents.blood`, `crew.blood` | PARITY_VERIFIED | `words_tests` (`nested`, `told`) | pictures mission-desk-agents, -light, -wide, -alone, -bare; live (one computer) | Linux | |
| DESK-15 | Stop, in two presses: by the running turn, as a helper's task, or those it waits for; a refusal is said | `agents.rs` | threads, tasks routes | `agents.blood` (`stop`, `end`) | PARITY_VERIFIED | `stop_tests`, `desk_tests` | live | Linux | |
| DESK-16 | Browser: an address or a search, opened outside | `mission/desk/browser.rs` | the kit's editor | `browser.blood` | TESTED | `links_tests`, `desk_tests` | pictures mission-desk-browser, -light, -bare; live (typing) | Linux | Enter was tested, not pressed live: it would open the person's own browser |
| DESK-17 | Pages being served on this computer | `browser.rs`, `chat/side/details` | `lsof` | `servers.blood` | PARITY_VERIFIED | `servers_tests` | picture; live | Linux, macOS | `lsof` answers the same on both; on macOS it lists what the person's own programs serve |
| DESK-18 | Links of recent work, and of the open sheet's thread; pages opened before | `browser.rs` | the map, the open conversation | `browser.blood`, `links.blood` | TESTED | `links_tests` | picture; live (recent work) | Linux | |
| DESK-19 | A page inside the window, with back, on and reload | `browser.rs`, `native_view/` | WebKit | `desk/browser.blood`, `app/mac/page.blood`, `host/page_mac.m` | TESTED | `desk_tests`, `app/mac/page_tests`, `dev/host-check` (a real page in a hidden window) | `mission-desk-browser-page` beside Rune's | macOS only | It appears at once where Rune's fades in. A page that asks something (a dialog, a file, a sign-in window) gets no answer |
| DESK-20 | The Calendar: the days ahead, then the routines of every computer as a timetable: today, tomorrow, weekdays, by a sign, paused | `mission/desk/routines.rs`, `timetable.rs` | schedules, automations routes; `zlo.local` | `routines.blood`, `timetable.blood` | PARITY_VERIFIED | `timetable_tests`, `desk_tests` | pictures mission-desk-routines, -light, -slim, -alone, -bare; live | Linux | |
| DESK-21 | Run now, Pause, Resume under the pointer; a refusal is said | `routines.rs` (`act`) | schedules, automations routes | `routines.blood` | TESTED | | live (pause, resume, run now) | Linux | Automations' own three were not driven |
| DESK-22 | A press opens its last run, else the Automations page | `routines.rs` (`open`) | | `routines.blood` | TESTED | | live (the page) | Linux | |
| DESK-23 | Computers: how each does, its last two minutes, four figures, who works there | `mission/desk/computers.rs`, `chat/side/computer.rs` | resources route | `computers.blood`, `load.blood` | PARITY_VERIFIED | `load_tests` | pictures mission-desk-computers, -light, -wide, -slim, -alone, -bare; live | Linux | |
| DESK-24 | Address, version and sync under its name; the address copies | `computers.rs` (`facts`) | `zlo.computers` | `computers.blood` (`facts`) | TESTED | | live (version) | Linux | Address and sync were not seen: no second computer |
| DESK-25 | Switch, Connect, Look again, Fix | `chat/side/machines.rs` (`take`) | `zlo.computers.focus`, `.peers` | `computers.blood` (`take`) | PARITY_VERIFIED | `away_tests` | `mission-desk-computers`; live, `dev/tailnet`: each of the four | Linux |  |
| DESK-26 | Computers found nearby that run ZLO too | `computers.rs` (`more`) | `zlo.computers.pairing` | `computers.blood` (`nearby`) | PARITY_VERIFIED | `away_tests` | live, `dev/tailnet` | Linux | A real tailnet was never asked |
| DESK-27 | What waits for a computer that is away | `computers.rs` (`held`) | `zlo.mission.held` | `computers.blood` | TESTED | `words_tests` | none | Linux | |
| DESK-28 | The foot: bell with its mark (a struck bell while quiet), usage, settings | `mission/desk/foot.rs` | | `foot.blood` | PARITY_VERIFIED | | pictures; live | Linux | |
| DESK-29 | The bell: notices of every computer, read as they are opened, mark all read | `mission/desk/bell.rs` | notifications routes | `bell.blood` | PARITY_VERIFIED | `words_tests` | picture mission-desk-bell; live (empty); stand-in (a mark that is refused comes back, all read, a press opens the sheet) | Linux |  |
| DESK-30 | Usage: each plan's windows, how fast they go, who is silent | `mission/desk/limits.rs` | usage route | `limits.blood` | TESTED | `words_tests` | pictures mission-desk-usage, -light; live (nothing said) | Linux | The desk reads for itself; in Rune it shares the page's reading |
| DESK-31 | ZLO's own update and "Update all" at the foot's left | `workspace/shell/update_button.rs`, `update_everything.rs` | `zlo.updates`, `zlo.everything` | `foot.blood` draws `zlo.updates_foot.button` | PARITY_VERIFIED | `foot_tests`, `everything_tests` | pictures update-preview, update-all-card, update-all-failed on the desk; live (updates off) | Linux | Its own rows are U1 to U7 in `inbox-and-frame.md` |
| DESK-32 | Coming up: the next days of every profile, soonest first; today and tomorrow alone, before what is new, on a busy day; "All n" leads to the Calendar | `mission/ahead.rs`, `desk/activity.rs` | the map's `dates` | `mission/ahead.blood`, `activity.blood` | PARITY_VERIFIED | `ahead_tests` | pictures mission-ahead, mission-ahead-quiet; live on the engine 7c5f9287b (a date an agent named in its report) | Linux |  |
| DESK-33 | A day leads to the work it came up in, else to its planet; "Take it off" takes it off on every computer, with undo | `mission/ahead.rs`, `settling.rs` (`undo`) | `mission/keep` | `ahead.blood` (`go`, `drop_date`, `undo`), `settling.blood` | PARITY_VERIFIED | `ahead_tests` | picture mission-ahead-calendar; live (off, and back with Ctrl+Z, both on the engine) | Linux |  |
| DESK-34 | The days ahead in the Calendar, each before what runs that day, further ones under Later with their date | `desk/routines.rs`, `ahead.rs` (`in_calendar`) | the map's `dates` | `routines.blood`, `ahead.blood` (`in_calendar`) | PARITY_VERIFIED | `ahead_tests` | picture mission-ahead-calendar; live | Linux |  |

## Computer use

The live picture of what an agent does, over every open conversation (`share/`).

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| SHARE-01 | A share for each conversation that is followed; it goes with it | `chat/computer.rs` | `zlo.chat` | `share/share.blood` | TESTED | `share_tests` | stand-in | Linux | |
| SHARE-02 | The state read every 0.7 s while an agent drives, 4 s else, 60 s when off; not while nobody looks | `computer.rs` | computer-use route | `share.blood` (`read`) | TESTED | `share_tests` | stand-in | Linux | |
| SHARE-03 | A fanned stack of up to four windows, newest in front | `computer/view.rs`, `cards.rs` | | `share/view.blood`, `cards.blood` | PARITY_VERIFIED | `share_tests` | picture computer; stand-in | Linux | |
| SHARE-04 | The front picture live, the others every 3 s; refusals asked for less and less often, and said | `cards.rs` | frame route, `zlo.images` | `cards.blood` | PARITY_VERIFIED | `share_tests` | stand-in | Linux | |
| SHARE-05 | A card behind comes forward on a press, with motion | `cards.rs` | | `cards.blood` (`click`) | PARITY_VERIFIED | `share_tests` | stand-in | Linux | In Rune a third card pressed while a second is forward brings the first: here the pressed one comes. |
| SHARE-06 | The front card enlarged out of its place and back; Escape or a press closes it | `view.rs` | | `view.blood` (`big`) | PARITY_VERIFIED | `share_tests` | picture computer-big; stand-in | Linux | The name and the age stand a little further in than Rune's, where the round corner cuts them |
| SHARE-07 | The agent's pointer: glide, ripples of clicks, the trail of a drag, what it types | `computer/pointer.rs` | | `share/pointer.blood` | PARITY_VERIFIED | `pointer_tests` | pictures; stand-in (glide, typing) | Linux | A ripple and a trail were tested, not caught in a picture |
| SHARE-08 | How it goes, in words, and the picture's age | `view.rs` | | `view.blood` (`standing`, `age`) | PARITY_VERIFIED | `share_tests` | pictures; stand-in | Linux | |
| SHARE-09 | Stop: the agent and the whole turn | `computer/control.rs` | `zlo.compose.stop` | `share/control.blood` | PARITY_VERIFIED | | stand-in | Linux | |
| SHARE-10 | Take over and Hand back; one that lands after its conversation closed is handed back | `control.rs` | control route | `control.blood` | PARITY_VERIFIED | `share_tests` | stand-in | Linux | |
| SHARE-11 | Read only for the thread, by the gateway's answer | `control.rs` | control route | `control.blood` | PARITY_VERIFIED | `share_tests` | stand-in | Linux | The composer's access menu (`compose/access.blood`) reads the setting for itself |
| SHARE-12 | Hide the share, which stops the pictures; a new session brings it back | `computer.rs` | | `share.blood` | TESTED | `share_tests` | none | Linux | Rune's button that shows it again is Classic's; here only a new session does |
| SHARE-13 | One line on what the computer lacks, naming another that can | `computer/remote.rs` | readiness route | `share/readiness.blood` | TESTED | `readiness_tests` | scene computer-lacks | Linux | |
| SHARE-14 | macOS: ZLO's own two permissions, and Allow | `permissions.rs`, `view.rs` | macOS frameworks | `share/readiness.blood` (`wants`), `share/view.blood`, `host/allow_mac.m` | TESTED | `app/mac/mac_tests` | scene `computer-permissions` | macOS | Allow itself was never pressed: it opens System Settings on the person's screen |
