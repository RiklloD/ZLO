# Inventory: the conversation

What the Rune app's chat does, feature by feature, and where the Blood app has it. Only the new
interface is ported (see "What this app is" in `tools/ironclaw_blood/AGENTS.md`), so what belongs
to Classic's page alone is not in the table; it is listed under it.

Paths: Rune under `tools/ironclaw_rune/app/src/`, Blood under `tools/ironclaw_blood/`. "Live" means
driven with the pointer and the keyboard against an isolated gateway with a scripted model on
2026-12-23. "Picture" means the scene was drawn and compared by eye with the Rune app's picture of
the same name. Everything runs on Linux; the code has no part that is Linux only unless the
Platform column says so, but macOS was not tried.

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| CHAT-01 | Several conversations open at once, each with its state and stream; two followed live, four remembered | `chat.rs` | gateway stream slots (3 a person) | `app/chat/chat.blood`, `talk.blood` | TESTED | `reading_tests` (lanes, late answers) | live | Linux, macOS untried | A third one open is read again when it comes to the front, not followed |
| CHAT-02 | Reading the stored messages, and only the newest read shown | `chat.rs` | `zlo.client.threads` | `chat.blood` (`load`, `Talk.accepts`) | TESTED | `reading_tests` | live | same | |
| CHAT-03 | Paging back to an older message a search found, opening the fold it is in | `chat.rs`, `chat/flow.rs` | `zlo.client.history` | `reading.blood` (`reveal`, `try_reveal`), `talk.blood` (`find_message`), `past.blood` (`seek`) | TESTED | `reading_tests`, `past_tests` | none; live: a result of the command menu's "In messages" 1,487 prompts back read all of it and stood there | same | Reading back by scrolling is new here: [beyond-rune.md](../beyond-rune.md) |
| CHAT-04 | Stream with reconnect, and a reload after it was down | `chat.rs`, `chat/stream_inbox.rs` | `zlo.client.thread_stream` | `chat.blood` (`follow`, `heard`) | PARITY_VERIFIED | client tests, `driven_tests` ("line was cut") | live in both apps: engine killed and restarted in mid-answer, the line cut for 9 to 36 s and silent for 60 s; sheet, whole conversation, Nova's talk and garden open | same | What was read stays, the composer says that the engine isn't answering, and the answer goes on or stands there once and whole. A run cut by a kill is begun anew by the engine itself after about three minutes |
| CHAT-05 | Work folds into quiet lines; settled turns under "Worked for", steers under "Continued for" | `chat/flow.rs`, `flow/*` | | `flow.blood`, `steps.blood`, `lines.blood` | PARITY_VERIFIED | `flow_tests` | pictures chat, chat-cli-turn, -open; live | same | |
| CHAT-06 | The live turn: working time, newest step, thinking and writing lines, thought preview | `chat/pending.rs`, `flow.rs` | | `lines.blood` | PARITY_VERIFIED | `flow_tests` | pictures chat-running, chat-cli-turn-live; live | same | Text breathes by a veil of the surface's colour; the seconds change without rolling |
| CHAT-07 | A step opens to its text and its output's last 14 lines | `flow.rs`, `flow/timeline.rs` |  | `lines.blood` (`step`, `well`) | PARITY_VERIFIED | `flow_tests` (labels), `driven_tests` (the well) | live in both apps with the same scripted events | same | A line too long for the well ends in "…" and is copied whole |
| CHAT-08 | Repeated commentary dropped | `flow/commentary.rs` | | `commentary.blood` | TESTED | `flow_tests` | scene chat-commentary-live | same | |
| CHAT-09 | Task list line, opened to every step | `chat/tasks.rs`, `flow.rs` |  | `lines.blood` (`tasks`) | PARITY_VERIFIED | `flow_tests` (label) | picture chat-running (shut); live in both apps with the same scripted events, opened | same | The room above its steps was 2 pt too large |
| CHAT-10 | Paced streaming, ending on whole words | `chat/pace.rs` | | `pace.blood` | PARITY_VERIFIED | `pace_tests`, `tail_tests` | live | same | New words fade in ([feel.md](feel.md), FEEL-12) |
| CHAT-11 | Replies as Markdown: tables, code, quotes, links | `chat/visual.rs` | `zlo.kit` Markdown | `reply.blood`, `rows.blood` | PARITY_VERIFIED | kit tests, `words_tests` | pictures chat, chat-light-theme, chat-lamplight; live | same | Links in the garden are in the ink of the words (`garden_links`), and no picture has one there. Code colours differ in places: the kit's own highlighter |
| CHAT-12 | Charts, notes, diagrams, formulas | `chat/visual.rs`, `notes.rs` | `zlo.rich` (another area) | `transcript.blood` (`rich_block`) | TESTED | `rich` tests (RICH-01 to RICH-16) | `chat-charts`, `chat-notes`, `chat-diagram` | same | Row by row in [first-day-engine-rich.md](first-day-engine-rich.md) |
| CHAT-13 | The person's bubble, with placed files, mentions and loose files | `chat/rows.rs`, `inline_files.rs` | | `rows.blood` | PARITY_VERIFIED | `words_tests` | pictures chat, chat-light-theme, chat-large-type | same | Thumbnails of pictures belong to `zlo.rich` |
| CHAT-14 | Steer marks, waiting steers, and the notice for one not confirmed | `chat/rows.rs`, `chat/steer.rs` | | `rows.blood` | PARITY_VERIFIED | `flow_tests` | picture chat-steering | same | |
| CHAT-15 | Run notices: Retry, Open Providers, Logs | `chat/rows.rs` | | `rows.blood` | PARITY_VERIFIED | | picture chat; live (401, stopped, retry) | same | Logs opens the page without a filter for the run. A retry that fails before it did anything leaves the first notice, and a second press answers "conflict": the Rune app's transcript has the same rule |
| CHAT-16 | Slash commands' answers | `chat/rows.rs` | `zlo.compose` sends them | `rows.blood` (`command`), `host.blood` | PARITY_VERIFIED | `around_tests` | scene chat-command; live in both apps: an answer with fields, a list, one the engine refused | same |  |
| CHAT-17 | The host's remedy under a failed call | `chat/fix_it.rs` |  | `rows.blood` (`fix_it`) | TESTED | client tests, `around_tests` | picture chat-sign-in | same | "Open plugin settings" leads to that plugin's own setup. Only a plugin that fails for real shows the button live, and that takes a real account |
| CHAT-18 | Model switch between two rules | `chat/rows.rs` | | `rows.blood` (`switched`) | PARITY_VERIFIED | `words_tests` | picture chat | same | |
| CHAT-19 | Approvals: the command letter for letter, the change of a file, Approve, Always, Decline, keys | `chat/cards.rs`, `mission/edit.rs` | `zlo.mission.edit` | `gate.blood`, `gates.blood`, `cards.blood` | PARITY_VERIFIED | `words_tests`, `reading_tests` | picture chat-gate; live (approve, keys, write) | same | |
| CHAT-20 | Declining with a reason | `chat/reject_feedback.rs`, `approval_reason.rs` | | `gate.blood`, `gates.blood` | PARITY_VERIFIED | | live (the reason reached the agent) | same | |
| CHAT-21 | Sign-in: browser link, pasted token, pairing code, device link | `chat/auth_gate.rs` | `zlo.kit.secret` | `gate.blood` (`sign_in`), `gates.blood` | PARITY_VERIFIED | client tests, `driven_tests` (a pasted token) | picture chat-sign-in; all four kinds pressed in both apps with scripted events: the same requests, the same pages opened | same | No real provider was signed in to: that takes a person with an account |
| CHAT-22 | Question forms: one, several, own words, yes or no, number, any that apply | `chat/question_form.rs` | | `form.blood`, `questions.blood` | PARITY_VERIFIED | `questions_tests` | pictures chat-question, -one, -one-light; live | same | |
| CHAT-23 | Secrets an agent asks for, one or several fields, with an eye | `pages/agent_requests.rs` | `zlo.kit.secret` | `asks.blood`, `ask_cards.blood` | PARITY_VERIFIED | `words_tests` (host), `around_tests`, kit `typing_tests` | pictures chat-secret, -fields; live: a missing field named, typed, shown with the eye, saved exactly as typed, and the run went on | same |  |
| CHAT-24 | Linking another computer an agent asks for | `pages/agent_requests.rs` | peers | `asks.blood`, `ask_cards.blood` | PARITY_VERIFIED | `around_tests` | live in both apps: a wrong code refused in words, a right one from a second engine linked it, a linked one picked, and the run went on | same | A new link asks for the access the person set last, as the Rune app does |
| CHAT-25 | Subagent rows: engine, status, time, preview, cancel, the way in | `chat/orchestration.rs` + folder | `zlo.brands` | `delegates.blood`, `work.blood` | PARITY_VERIFIED | `words_tests` | picture orchestration; live (start, finish, open) | same | A subagent on another computer opens nothing. Cancel was not pressed live |
| CHAT-26 | Strip: delegated from, forked from, merge back, usage limits, queue on hold | `chat/orchestration/view.rs` | | `delegates.blood` (`strip`) | PARITY_VERIFIED | `words_tests` | picture orchestration; live (delegated from, paused) | same | Merge back was not pressed live |
| CHAT-27 | Slow poll of tasks, queue and lineage, only while something moves and the window is in front | `chat/orchestration.rs` |  | `work.blood` | PARITY_VERIFIED | `words_tests` (labels), `around_tests` (when it runs) | live | same | The rules are the same in both sources |
| CHAT-28 | Selecting text with the pointer over blocks and rows, by word and block, dragging past the edge; copy | rune's own selection | `zlo.kit.Reader` | `kit/reader.blood`, `reading.blood`, `copying.blood` | TESTED | `reading_tests` | live (drag, double click, copy, paste) | same | Dragging past the edge was not driven live |
| CHAT-29 | Copy bar on hover, its check, "Fork from here", the menu of the right button | `chat/rows.rs` |  | `rows.blood` (`actions`), `reading.blood` | PARITY_VERIFIED | `flow_tests` (which answer forks) | live (bar, menu, fork: the new thread says where it was forked) | same |  |
| CHAT-30 | Find in thread, matches lit in place, steps around, the match brought into view | `chat/find.rs` |  | `find.blood`, `pins.blood`, `transcript.blood` (`settle`) | TESTED | `find_tests`, `reading_tests`, `driven_tests`, `pressed_tests` (over the garden) | scene chat-find; live | same | Over the garden the first Ctrl+F gave the keys to nobody, and what was typed went into the message |
| CHAT-31 | Prompt pinned at the top | `chat/outline.rs` | | `pins.blood` | PARITY_VERIFIED | `reading_tests` | pictures chat, chat-gate; live | same | |
| CHAT-32 | "Jump to latest" with what waits below | `chat/view.rs` |  | `pins.blood` | PARITY_VERIFIED | `words_tests` | live | same | It appears without rising in |
| CHAT-33 | A sent message climbs to the top and room is kept under it | `chat.rs` |  | `chat.blood` (`climb`, `glide`), `talk.blood` (`reserve_h`) | PARITY_VERIFIED | `flow_tests` | live | same |  |
| CHAT-34 | Paths in replies become links; files, agent's files and pages open | `chat/file_links.rs`, `chat/actions.rs` | | `links.blood`, `chat.blood` (`follow_link`, `fetch`) | TESTED | `links_tests` | live (link drawn) | same | Files on another computer over ssh are not offered. Opening a fetched file was not driven live |
| CHAT-35 | Stop, "Stopping", stopped notice | `chat/actions.rs` | | `chat.blood`, `host.blood` | PARITY_VERIFIED | client tests | live | same | |
| CHAT-36 | Error line over the composer, one that goes when the gateway answers again | `chat.rs`, `chat/view.rs` | `zlo.compose` draws it | `chat.blood` (`failed`, `forgive`) | TESTED | `flow_tests` | live (409) | same |  |
| CHAT-37 | Very long conversations: only rows near the window are drawn | `chat/view/transcript.rs` | `zlo.kit.Feed` | `kit/feed.blood`, `transcript.blood` | PARITY_VERIFIED | kit tests, `driven_tests` | picture chat-long; live: 3,000 messages, `dev/long-thread` | same | Frame times in [performance.md](../performance.md). The Rune app was read, not measured beside it |
| CHAT-38 | Any width, any surface; one reply or one card alone for Mission Control | `mission/sheet.rs`, `chat/view.rs` | the pane (`zlo.mission.sheet`) | `transcript.blood` (`transcript`, `answer`, `card`) | TESTED |  | scenes at 480 wide | same |  |
| CHAT-39 | Large type, light themes, reduced motion | everywhere |  | everywhere | PARITY_VERIFIED |  | pictures chat-large-type, chat-light-theme, chat-lamplight; live with Reduce motion on | same | With less motion every view stands at its end at once: two pictures a second apart are the same |

## Seen, not chased

Reopening a conversation whose approval was declined shows that approval as "Performed 1 action"
under the turn's answer instead of inside its fold. The order comes from the transcript model, a
port of the Rune client's; whether the Rune app shows the same was not checked.

## Not ported, because only Classic has it

The page layout and title bar, the outline at the window's right edge, the banner of a thread that
moved to another computer, reading threads ahead for the thread list, the side panes, and the
scenes that show these as whole windows.
