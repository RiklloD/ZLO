# Inventory: the pane, Nova and the caption

What Mission Control shows beside and under the garden, feature by feature: the right pane and
everything on it, the conversation with Nova, asking and answering, catching up, the resting
sentence, and what is said on the desktop. The garden itself is in `mission-garden.md`, the left bar
in `mission-desk.md`.

Paths: Rune under `tools/ironclaw_rune/app/src/`, Blood under `tools/ironclaw_blood/app/mission/`.
"Picture" means the scene was drawn at 1440x900 and compared by eye with the Rune app's picture of
the same name, with the made-up data both share. "Live" means driven with the pointer and the
keyboard against an isolated backend with a scripted model on 2026-12-23. All of it runs on Linux;
nothing in it is Linux only, and macOS was not tried.

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| PANE-01 | The pane beside the garden: width by what is on it, rests at the content's height, covers the garden under 860 points | `mission/pane.rs` | zlo.mission.stage | pane.blood | PARITY_VERIFIED | pane_tests | pictures light-sheet, light-result, ledger, read, change; live | Linux; macOS untried | No blur of the garden behind the glass; the smoke's colour is mixed in instead |
| PANE-02 | Closing goes one step at a time: document, whole conversation, sheet, history; Esc and the cross | `mission/pane.rs, input.rs` | - | pane.blood, mission.blood (`back`) | TESTED | pane_tests | live | Linux; macOS untried |  |
| PANE-03 | Where the subject sits (profile / project), each step a way there | `mission/pane.rs` | - | pane.blood (`head`) | PARITY_VERIFIED | none | pictures light-sheet, read | Linux; macOS untried |  |
| PANE-04 | The sheet: title, how it stands, what else holds, one live line | `mission/sheet.rs` | store | sheet.blood (`facts`, `header`) | PARITY_VERIFIED | pane_tests | pictures light-sheet, light-result; live | Linux; macOS untried |  |
| PANE-05 | The brief: the question first, what was asked, what the person decided, the answer as a page, what was made, tasks and subagents; soft at the edges where it runs on | `mission/sheet.rs, ask.rs` | zlo.chat rows, kit document | sheet.blood (`brief`, `story`, `hands`, `settle`), ask.blood | PARITY_VERIFIED | pane_tests | pictures light-sheet, light-result, sheet-long; live | Linux; macOS untried |  |
| PANE-06 | Show the work: the transcript in place | `mission/sheet.rs` | zlo.chat.transcript | sheet.blood | PARITY_VERIFIED | none | picture work; live | Linux; macOS untried |  |
| PANE-07 | Open full thread: the whole conversation over the garden with the full composer, Esc or the button narrows it again | `new (Rune left for Classic)` | zlo.chat.transcript, zlo.compose.dock | sheet.blood (`widen`, `narrow`, `follow`), pane.blood | TESTED | pane_tests | scene mission-full; live | Linux; macOS untried |  |
| PANE-08 | The sheet's field: up to six lines, sends, steers or queues, keeps a draft shared with the composer | `mission/sheet.rs` | zlo.compose | sheet.blood (`field`, `say_it`) | TESTED | pane_tests | pictures light-sheet; live | Linux; macOS untried |  |
| PANE-09 | Resume, Mark read, Settle, Keep, Reopen from the sheet's foot | `mission/sheet.rs, settling.rs` | store, live | sheet.blood (`acts`) | TESTED | pane_tests | live | Linux; macOS untried |  |
| PANE-10 | An answer that comes in on the open sheet is read when the person moves, not by itself | `mission/sheet.rs (`beheld`)` | - | sheet.blood, pane.blood | TESTED | pane_tests | none | Linux; macOS untried |  |
| PANE-11 | Settled work opened from the history, over the list | `mission/sheet.rs` | - | sheet.blood (`open_past`) | PARITY_VERIFIED | pane_tests | picture ledger-past; live | Linux; macOS untried |  |
| PANE-12 | Sign in, and pick another model, by way of the thread | `mission/queue.rs, sheet.rs` | zlo.chat, zlo.compose | sheet.blood (`sign_in`, `pick_model`) | IMPLEMENTED | nova_flow_tests (accounts) | none | Linux; macOS untried | Not driven live: the isolated backend has one model and no sign-in |
| PANE-13 | History: everybody's or one profile's, days as headings, what came of each | `mission/ledger.rs` | gateway mission ledger | ledger.blood | PARITY_VERIFIED | pane_tests | pictures ledger, ledger-all, light-ledger; live | Linux; macOS untried |  |
| PANE-14 | Search in the history, with the count in the field | `mission/ledger.rs` | - | ledger.blood (`search`) | TESTED | none | live | Linux; macOS untried |  |
| PANE-15 | Older pages come in before the end; several computers' lists merged only as far as each has told | `mission/ledger.rs` | - | ledger.blood (`Shelf`, `gather`, `ask_older`) | TESTED | pane_tests | live: 46 rows in two pages of 40, on one computer | Linux; macOS untried | Several computers' lists merged was tested, not seen live |
| PANE-16 | Reopen, keep, and the line with Undo after settling | `mission/ledger.rs, mod.rs` | - | ledger.blood, nova.blood (`passing`) | TESTED | pane_tests | picture ledger; live | Linux; macOS untried |  |
| PANE-17 | Reading a written document as a page: headings, lists, tables, quotes, links | `mission/reader.rs` | kit document | reader.blood | PARITY_VERIFIED | pane_tests | pictures read, read-light; live | Linux; macOS untried |  |
| PANE-18 | Tables from .csv and .tsv | `mission/tables.rs` | - | tables.blood | PARITY_VERIFIED | tables_tests | picture table | Linux; macOS untried |  |
| PANE-19 | Its field asks the agent for something different; Open in its app | `mission/reader.rs` | - | reader.blood (`foot`) | IMPLEMENTED | none | picture read | Linux; macOS untried |  |
| PANE-20 | What changed in the code: files with counts, the diff, picking lines to speak about | `mission/changes.rs` | kit diff | changes.blood, kit/diff_view.blood | PARITY_VERIFIED | changes test, pane_tests | pictures change, change-light, change-undone; live, on a real git repository | Linux; macOS untried |  |
| PANE-21 | Commit it, Undo this change, Put it back | `mission/changes.rs` | gateway undo | changes.blood (`acts`, `undo`) | PARITY_VERIFIED | pane_tests | picture change-undone; live: git confirms the undo and the return, and a refusal while an agent works there is said in words | Linux; macOS untried |  |
| PANE-22 | An edit in an approval as lines out and in | `mission/edit.rs` | - | edit.blood | PARITY_VERIFIED | edit_tests | scene ask-change | Linux; macOS untried |  |
| PANE-23 | What was made: slips, opened here or in the person's app, fetched from another computer first | `mission/made.rs` | gateway files | made.blood | TESTED | made_tests, pane_tests, herald_tests | picture light-result; live | Linux; macOS untried | On Linux the opener is asked for up to 3 seconds whether it failed; as in Rune |
| PANE-24 | A picture that was made is shown with its result, and at full size: zoom, drag, the next one, Open in its app | `mission/made.rs, chat/viewer.rs, thumbs.rs` | zlo.images | pictures.blood | PARITY_VERIFIED | pane_tests | pictures look, sheet-picture, round-picture | Linux; macOS untried | No blur behind it: the shade is darker instead. The picture does not fly from its place |
| PANE-25 | Words and starts for a computer that is away wait, go out once each, in order, and can be taken back | `mission/held.rs` | prefs, live | held.blood | PARITY_VERIFIED | pane_tests (ids equal to Rune's) | picture later; live with a second engine that was stopped and started: kept, shown with Take back, sent once | Linux; macOS untried |  |
| PANE-26 | A thread on a linked computer, read and answered in its sheet; "Open on NAME" goes to that computer and shows the whole conversation | `mission/afar.rs, sheet.rs` | zlo.mission.live, zlo.computers | afar.blood, sheet.blood (`open_there`) | TESTED | pane_tests, computers_tests | live with a second engine | Linux; macOS untried |  |
| PANE-27 | Nova's caption: at rest, asking, telling, listening, talking, folded; the garden makes room for each | `mission/nova.rs` | rig | nova.blood | PARITY_VERIFIED | nova_flow_tests, stage_tests | all pictures of the overview; live | Linux; macOS untried |  |
| PANE-28 | The passing line with Undo or Try again | `mission/nova.rs` | - | nova.blood (`passing`) | PARITY_VERIFIED | nova_flow_tests | pictures refused, begun, ledger; live | Linux; macOS untried |  |
| PANE-29 | A planet pointed at is answered in Nova's place, a quiet one with where it stands | `mission/rest.rs` | - | rest.blood (`pointed`) | PARITY_VERIFIED | nova_flow_tests, finding_tests | pictures rest-point, stands-point; live | Linux; macOS untried |  |
| PANE-30 | The resting sentence: what stopped, what is new, who works, what comes next (a day of the person's own this week, else a routine); names are ways there | `mission/rest.rs` | desk routines, ahead | rest.blood | PARITY_VERIFIED | nova_flow_tests, finding_tests | pictures rest, -still, -broken, -next, -offline, -empty; live | Linux; macOS untried |  |
| PANE-31 | While you were away: an absence told once | `mission/rest.rs` | - | rest.blood (`poll`) | TESTED | nova_flow_tests (words) | picture rest-away | Linux; macOS untried | The watch itself was not waited for live |
| PANE-32 | The introduction of a garden where nothing was asked yet | `mission/rest.rs` | - | rest.blood (`introduce`) | IMPLEMENTED | none | live | Linux; macOS untried |  |
| PANE-33 | Read next (R) | `mission/rest.rs` | - | rest.blood (`read_next`) | TESTED | keys_tests | live | Linux; macOS untried |  |
| PANE-34 | The conversation with Nova over the garden: her answers as pages, the person's words above them | `mission/talk.rs` | zlo.chat | talk.blood | PARITY_VERIFIED | nova_flow_tests | pictures talk, talk-light, nova, talk-first; live | Linux; macOS untried |  |
| PANE-35 | Her answer streams in; it is followed until its question is at the top, then read from its beginning | `mission/talk.rs` | zlo.chat pace | talk.blood (`settle`) | IMPLEMENTED | none | live | Linux; macOS untried | New words do not fade in one by one |
| PANE-36 | A chart, a note or steps in her answer are drawn as the conversation draws them | `mission/talk.rs (`told`)` | zlo.chat (`answer`) | talk.blood (`Read.drawn`) | TESTED | nova_flow_tests | none | Linux; macOS untried | The conversation itself still draws those blocks as code (`zlo.chat.rich_block`) |
| PANE-37 | Names in an answer lead into the garden, and the talk folds to the line that named it | `mission/talk.rs` | - | talk.blood (`names`, `linked`, `go`, `fold`) | PARITY_VERIFIED | nova_flow_tests | picture talk-fold; live | Linux; macOS untried |  |
| PANE-38 | Words said before her thread is there wait, go once, and wait again when refused; Try again | `mission/talk.rs` | live | talk.blood (`say`, `deliver`, `unsaid`) | TESTED | nova_flow_tests | picture error | Linux; macOS untried |  |
| PANE-39 | No AI account: said in one sentence, with the way to Providers | `mission/talk.rs, phrase.rs` | - | talk.blood, measure.blood (`stopped`) | PARITY_VERIFIED | nova_flow_tests | picture talk-no-account | Linux; macOS untried |  |
| PANE-40 | Stop, and how long she has been thinking | `mission/talk.rs, rest.rs` | - | talk.blood (`stop`), rest.blood | TESTED | nova_flow_tests | picture talk-busy; live | Linux; macOS untried |  |
| PANE-41 | Her answer heard while a page about something else is open | `mission/talk.rs (`overhear`)` | live | talk.blood | TESTED | nova_flow_tests | none | Linux; macOS untried |  |
| PANE-42 | Nova shows something herself: flies, opens a sheet, the history, a file, a change; the talk folds | `mission/live.rs (`present`)` | live | talk.blood (`led`), live.blood | TESTED | nova_flow_tests, live_tests | live | Linux; macOS untried |  |
| PANE-43 | A question over the garden: who asks, the question, why, its answers with their digits | `mission/asking.rs, queue.rs` | - | asking.blood, queue.blood | PARITY_VERIFIED | nova_flow_tests | pictures ask-many, ask-many-light; live | Linux; macOS untried |  |
| PANE-44 | Approvals, also stacked, one by one, with exactly what a yes lets through | `mission/asking.rs, queue.rs` | - | asking.blood, queue.blood | PARITY_VERIFIED | nova_flow_tests | pictures ask-approval, ask-change; live | Linux; macOS untried |  |
| PANE-45 | No key ever answers an approval, a sign-in, a secret or a link | `mission/queue.rs` | - | queue.blood (`numbered`, `enter`) | TESTED | nova_flow_tests | live | Linux; macOS untried |  |
| PANE-46 | The answer stands lit a moment before the next question rises; a second tap answers nothing | `mission/asking.rs` | - | asking.blood (`hold`), queue.blood (`too_soon`) | PARITY_VERIFIED | nova_flow_tests | picture ask-answered; live | Linux; macOS untried |  |
| PANE-47 | An answer in the person's own words | `mission/asking.rs, bar.rs` | - | asking.blood (`write`, `written`) | PARITY_VERIFIED | nova_flow_tests | picture ask-write; live | Linux; macOS untried |  |
| PANE-48 | A start Nova proposes waits for the person's press | `mission/queue.rs` | - | queue.blood (`propose`, `confirm_start`) | TESTED | nova_flow_tests | none | Linux; macOS untried |  |
| PANE-49 | The same questions on the open sheet | `mission/ask.rs` | - | ask.blood | PARITY_VERIFIED | nova_flow_tests | picture light-sheet; live | Linux; macOS untried |  |
| PANE-50 | Space catches up: every stop in turn, read by moving on; what comes in joins | `mission/round.rs` | rig | round.blood | PARITY_VERIFIED | pane_tests | picture round; live | Linux; macOS untried |  |
| PANE-51 | Its keys and buttons: Next, open what it points at, read it all, reply, put away; a reply written on the way goes on to the next; the end with Put them all away | `mission/round.rs` | - | round.blood (`acts`, `closing`) | TESTED | pane_tests | picture round, scene round-end; live | Linux; macOS untried |  |
| PANE-52 | The writing line: as large as Nova's words, steps down when long, then scrolls; to whom, and Send | `mission/listen.rs, bar.rs` | kit editor (centred) | listen.blood | PARITY_VERIFIED | nova_flow_tests | pictures listen, listen-long, listen-long-light; live | Linux; macOS untried |  |
| PANE-53 | Who it goes to, and on which computer it starts | `mission/listen.rs, bar.rs` | - | listen.blood | PARITY_VERIFIED | nova_flow_tests | pictures listen-who, listen-on | Linux; macOS untried |  |
| PANE-54 | System notifications while ZLO is in the back: a question with its answers as buttons, a result in its own words, several as one | `mission/herald.rs` | zlo.notify | herald.blood | TESTED | herald_tests (all ten of Rune's, one more) | live | Linux; macOS untried | Pressed through a stand-in for the desktop's notification service on a private bus: words and buttons as Rune's, and the press answered the question. Not seen in GNOME itself |
| PANE-55 | The gateway's own notice waits for the garden's better words | `mission/herald.rs` | zlo.alerts | herald.blood (`takes`), alerts.blood | IMPLEMENTED | alerts_tests | none | Linux; macOS untried |  |
| PANE-56 | Nova answered, a run that ended, and an answer that did not get through, told where the person is; a run the person stopped is told to nobody | `mission/herald.rs, workspace.rs` | zlo.alerts | herald.blood (`run_ended`, `nova_answered`, `undone`) | TESTED | herald_tests | none | Linux; macOS untried |  |
| PANE-57 | Refusals in plain words, never a code or a field; balanced lines; numbers as words | `mission/phrase.rs` | - | phrase.blood, measure.blood | TESTED | pane_tests, live_tests | none | Linux; macOS untried |  |
| PANE-58 | Where a profile stands, when that was written, its next day, and up to three things that could come next | `mission/rest.rs` | store, ahead, bar | rest.blood (`introduction`, `introduce`, `next_step`) | PARITY_VERIFIED | finding_tests (pressed in a drawn window) | picture stands | Linux; macOS untried | No engine wrote one in a live run here |
| PANE-59 | Nothing new and nobody asking: one next step in each of up to three quiet profiles; a press writes it, addressed | `mission/rest.rs` | store, bar | rest.blood (`could_come`) | PARITY_VERIFIED | finding_tests (pressed in a drawn window) | picture could-come | Linux; macOS untried | As above |
| PANE-60 | "Not this" on a next step: gone for good, the last 200 remembered | `mission/rest.rs` | prefs `mission_declined` | rest.blood (`.NotThis`, `steps`) | TESTED | finding_tests (pressed in a drawn window) | none: it comes with the pointer | Linux; macOS untried | As above |
| PANE-61 | What could follow a result, numbered, over the sheet's field and in the round; a press or its number writes it, Enter sends | `mission/moves.rs, sheet.rs` | PANE-08, PANE-50 | moves.blood, sheet.blood (`node`) | PARITY_VERIFIED | pane_tests | pictures sheet-result, light-result, sheet-long, round | Linux; macOS untried | As above. Not over the whole conversation, which has its own composer |
| PANE-62 | Questions the person settled stand under what was asked; an answer that began a turn is not shown as what was asked | `mission/sheet.rs` | store | story.blood (`settled`, `answers`, `of`), sheet.blood (`read`) | PARITY_VERIFIED | pane_tests | pictures sheet-result, sheet-long | Linux; macOS untried | As above |
| PANE-63 | A long report begins with what it comes to, when somebody put that in words | `mission/sheet.rs` | store | story.blood (`in_words`), sheet.blood (`read`) | PARITY_VERIFIED | pane_tests | picture sheet-long | Linux; macOS untried | As above |
| PANE-64 | Five or more new results of one profile are one stop: a line each, opened by a press or its number, one by one, or put away together | `mission/together.rs, round.rs` | PANE-50, PANE-51 | together.blood, round.blood (`Many`, `joined`, `one_by_one`) | PARITY_VERIFIED | together_tests (pressed in a drawn window) | pictures round-many, round-many-light | Linux; macOS untried | As above |

## Gaps

- **Blur.** Neither the pane nor the viewer can blur what is behind it on Linux. The pane is opaque in
  the colour Rune's glass comes to; the viewer's shade is darker.
- **Motion.** No entrances one after another, no picture flying from its place into the viewer, no
  fade of each new word in a streamed answer.
- **Letter spacing.** The two large sizes use cuts of the face with closer letters
  (`assets/make_faces.py`); 15 point text is about 0.3 % wider than Rune's.
- **`mission-file`**, Rune's scene that reads a map from a file named in the environment, is not here: it
  is a tool of that app's development, not a screen.

## Left out on purpose

What only led to Classic: its button in the title bar, the hand-over of a thread to the Classic page,
and the shared chat that both pages took turns with.
