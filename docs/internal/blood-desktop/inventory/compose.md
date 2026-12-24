# Inventory: the composer

What the Rune app's composer does, feature by feature, and where the Blood app has it. Only the new
interface is ported (see "What this app is" in `tools/ironclaw_blood/AGENTS.md`): the composer stands
under a whole conversation in Mission Control's right pane, and every open thread has its own. What
belongs to Classic alone is listed under the table.

Paths: Rune under `tools/ironclaw_rune/app/src/`, Blood under `tools/ironclaw_blood/app/compose/`
unless a folder is named. "Live" means driven with the pointer and the keyboard against an isolated
gateway with a scripted model on 2026-12-23. "Picture" means the scene was drawn and compared by eye
with the Rune app's picture of the same name; a name ending in `-slim` is the same scene in a pane
440 points wide, which has no Rune picture. macOS was not tried anywhere; where the code differs
there, the Platform column says so.

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| COMP-01 | A composer for each open thread: card, field, controls, at any width | `chat/composer.rs` | `zlo.chat` | `compose.blood`, `card.blood` | PARITY_VERIFIED | `steer_tests` | pictures chat-steering, chat-long-draft; live | Linux, macOS untried | The card has no motion of its own when it grows a line |
| COMP-02 | Multi-line field with chips as single characters, selection, undo, word moves, input methods | `chat/composer.rs`, `chat/inline_files.rs` | `kit/editor.blood` | `kit/editor.blood`, `inline.blood` | TESTED | `kit` editor tests, `inline_tests` | picture chat-long-draft; live | same | Input methods: [feel.md](feel.md), FEEL-20 |
| COMP-03 | Enter sends, Shift or Alt with Enter breaks the line, a held key acts once, the other chords | `chat/dispatch.rs` | | `dispatch.blood`, `compose.blood` (`chord`) | TESTED | `dispatch_tests` | live | same | |
| COMP-04 | Send, Steer, Queue, Resume and Stop as the button names them; Ctrl with a click does the other | `chat/dispatch.rs`, `chat/composer.rs` | | `dispatch.blood` (`send_look`), `card.blood` (`sends`) | TESTED | `dispatch_tests`, `steer_tests` | pictures chat-steering, chat-steering-queue-default; live | same | The label does not flip while Ctrl is held: Blood tells an app about modifiers only with a key or a press |
| COMP-05 | Steering the running turn, and how each typed answer of the gateway settles the row | `chat/steer.rs` | `zlo.client.threads` | `send.blood` | TESTED | `steer_tests` (12 cases) | live | same | |
| COMP-06 | No words are lost: an outbox on disk, words and files back below a newer draft, a note after a quit | `chat/steer.rs`, `drafts.rs` | drafts | `send.blood` (`take`, `rescue`, `recover`) | TESTED | `steer_tests` | none | same | A refusal was provoked in tests only |
| COMP-07 | Queued messages over the composer: dashed bubbles, captions, "Show all n queued" | `chat/orchestration/view.rs` | `zlo.chat.work` reads the queue | `panel.blood` | PARITY_VERIFIED | `steer_tests`, `dispatch_tests` | pictures chat-steering, orchestration; live | same | Send now, Edit and Remove show only under the pointer; the keyboard reaches them by its chords |
| COMP-08 | Sending a queued message now, removing it, editing it in the composer with the draft set aside | `chat/steer.rs`, `chat/orchestration.rs` | `zlo.client.orchestration` | `queue.blood` | TESTED | `steer_tests` | live (edit and save) | same | |
| COMP-09 | Where the thread came from, usage limits, a queue on hold, Merge back | `chat/orchestration/view.rs` | | `app/chat/delegates.blood` (the conversation's) | PARITY_VERIFIED | conversation tests | pictures orchestration, chat-moved; live (hold, Resume) | same | |
| COMP-10 | Stop, and no send from a double click on it | `chat/steer.rs` | `zlo.chat.stop` | `compose.blood` (`stop`) | TESTED | `steer_tests` | live | same | |
| COMP-11 | Up in an empty field brings the last message back | `chat/actions.rs` | `zlo.chat.last_words` | `compose.blood` (`recall`) | TESTED | `steer_tests` | live | same | |
| COMP-12 | Saved drafts for each thread and computer, in the files the Rune app uses | `drafts.rs` | `~/.config/ZLO/drafts` | `drafts.blood` | TESTED | `drafts_tests`, `steer_tests` (another computer) | live (a draft came back after a restart) | same | Only files whose draft changed here are written; a draft of a new thread is never touched. Two apps open on one draft: the last writer wins, as in Rune |
| COMP-13 | The `/` menu: commands, tools and skills | `chat/menu.rs` | `zlo.client.commands` | `menu.blood` | PARITY_VERIFIED | `menu_tests`, client tests | picture chat-menu; live | same | |
| COMP-14 | The `@` menu: files and folders ranked off the window's thread, threads, profiles, tools, skills | `chat/menu.rs` | `zlo.client.mentions`, `file_index` | `menu.blood` | TESTED | `menu_tests`, client tests | live | same | The Rune menu also offers lines picked in the diff viewer; that is the side pane's area and has no place here yet |
| COMP-15 | A picked mention as a chip, sent as a link the engine reads the file from | `chat/menu.rs`, `chat/inline_files.rs` | `zlo.client.mention` | `menu.blood` (`pick`), `files.blood` (`roots`) | TESTED | `menu_tests`, `files_tests` | live | same | |
| COMP-16 | Attaching with the system's file dialog | `chat/composer.rs` | `zenity` or `kdialog`; `osascript` | `files.blood` (`dialog`) | TESTED | none | live, with a stand-in for `zenity`: three files picked at once, staged, sent, and read back equal | Linux needs one of the two programs and says so; macOS untried | The Rune app asks the desktop's portal, so the two dialogs are not the same one. The real one opens on the person's screen and was left to them |
| COMP-17 | Pasting files and pictures | `chat/inline_files.rs` | `wl-paste` or `xclip`; `osascript` | `files.blood` (`pasted`) | TESTED | `files_tests` | live | Linux needs `wl-paste` or `xclip`, else text alone is pasted; macOS untried | |
| COMP-18 | Dropping files on the window | `chat/composer.rs` | `Input.Files` (patch 0009); macOS: `app/mac/hands.blood` (MAC-28) | `files.blood` (`DroppedOne`, `Dropped`), `mission/sheet.blood` | PARITY_VERIFIED | `files_tests`, `hands_tests`, host check | live from a GTK program on X11 and Wayland, and on macOS (`dev/first-day`) | all | see [feel.md](feel.md), FEEL-19 |
| COMP-19 | The session's limits on count, size and type; for this computer's engine by path, for another uploaded | `chat/actions.rs` | `zlo.client.attachments` | `files.blood` (`stage`) | TESTED | `files_tests`, client tests | none | same | |
| COMP-20 | Pictures as thumbnails with Remove; a press opens them | `chat/composer.rs` | `zlo.images` | `card.blood` (`thumbs`) | PARITY_VERIFIED | `files_tests` (what is staged) | live: two pictures and a table attached, one opened in the viewer over the window and closed | same |  |
| COMP-21 | The model pill: logo, model, level | `chat/model_picker/view.rs` | `zlo.brands` | `model_view.blood` (`pill`) | PARITY_VERIFIED | `model_tests` | picture model-picker; live | same | The label changes without rolling |
| COMP-22 | The model sheet: rail of providers, search, recent, favourites, stars | `chat/model_picker.rs`, `model_picker/view.rs` | `zlo.client.orchestration` (`edit_model_picker`) | `model.blood`, `model_view.blood` | PARITY_VERIFIED | `model_tests` | pictures model-picker, -effort, -large-type; live (open, search) | same | Headings do not stick while the list scrolls, and its ends do not fade. A star is saved under the same lock as the Providers page's changes |
| COMP-23 | Dragging a provider along the rail | `model_picker/view.rs` | prefs | `model.blood` (`reorder`) | TESTED | `model_tests` | none | same | |
| COMP-24 | Number keys pick a row | `chat/model_picker.rs` | | `model_view.blood` (`keys`) | TESTED | `model_tests` | none | same | The numbers do not show while Ctrl is held (see COMP-04) |
| COMP-25 | The thinking slider, by pointer and Tab | `model_picker/view.rs` | | `model_view.blood` (`thinking`) | TESTED | `model_tests` | picture model-picker-effort | same | |
| COMP-26 | The matrix of price and score | `model_picker/matrix.rs` | the table in it | `matrix.blood` | PARITY_VERIFIED | `model_tests` (9 cases) | pictures model-picker-matrix, -light | same | |
| COMP-27 | Picking a model: in place, moved, or in a fork that opens | `chat/model_picker.rs` | gateway route | `model.blood` | TESTED | `model_tests` | live (another model of the same provider, with the line in the conversation) | same | A move to another engine and a fork were not provoked: only the stand-in provider was there |
| COMP-29 | Access: Full access, Ask first, Follow global setting | `chat/approval_mode.rs` | `zlo.client.profile`, `settings` | `access.blood` | TESTED | `offload_tests` | scene composer-access (Rune's menu is the system's, so it has no picture); live | same | |
| COMP-30 | Computer use, Read only, for the thread | `chat/approval_mode.rs`, `chat/computer.rs` | `zlo.client.computer_use` | `access.blood` | TESTED | `offload_tests` | scene composer-access | same | No engine was installed to try it on |
| COMP-31 | `/goal`, with a check, its attempts and timeout | `chat/goals.rs` | `zlo.client.inbox` | `goals.blood` | TESTED | `goals_tests`, `steer_tests` | live (the check ran and passed) | same | |
| COMP-32 | The goal at the end of the whole conversation, its actions and its editor | `chat/goals.rs` | `zlo.chat` | `goals.blood` (`strip`, `editor`) | PARITY_VERIFIED | `goals_tests` | picture goals, scene goals-editor; live | same | |
| COMP-33 | How full the context window is, speed and cache | `workspace/status.rs`, `workspace/context.rs` | `zlo.client.usage` | `context.blood` (`meter`) | PARITY_VERIFIED | `context_tests` | picture context-meter; live | same | It stands under the card: the new interface has no status bar |
| COMP-34 | What fills the window | `workspace/context.rs` | `zlo.client.usage` | `context.blood` (`draw`) | PARITY_VERIFIED | `context_tests` | picture context-meter; live | same | |
| COMP-35 | The line over a conversation from 80 %: Compact now, New thread from summary | `workspace/context.rs` | | `context.blood` (`banner`) | PARITY_VERIFIED | `context_tests` | pictures context-meter, chat-context-banner | same | The scripted model never fills a window, so its two buttons were not pressed against a gateway |
| COMP-36 | Handing a thread to a linked computer as a task, with the plugins' own buttons | `chat/offload.rs` | `zlo.computers.linked`, plugin slots | `offload.blood` | TESTED | `offload_tests` | pictures chat-offload, chat-plugin-offload | same | No second computer was there to send to |
| COMP-37 | "Continue on …" another connected computer, why not now, and "Open on …" | `chat/side/details/continue_on.rs` | `zlo.computers.moving` (`menu`) | `offload.blood` (`places`) | TESTED | `offload_tests`, the computers' tests | pictures continue-on-menu, -blocked, -failed, continue-on-moved | same | No second computer was there to send to live. The menu opens with `zlo.compose.runs_on`; the thread's sheet has to call it |
| COMP-38 | A moved thread's composer closes and leads to the live copy | `chat/moved.rs` | `zlo.computers.moving` | `offload.blood` (`closed`) | PARITY_VERIFIED | none | picture chat-moved | same | |
| COMP-39 | The microphone and voice's pill beside Send | `chat/composer.rs` | `zlo.voice` | `card.blood`, `app/voice/controls.blood` | PARITY_VERIFIED | `flow_tests` of `app/voice` | picture chat; live | shown on macOS | See [voice.md](voice.md) |
| COMP-40 | A follow-up with a mention names the folder the engine may read | `chat/side.rs` | prefs `project_folders` | `files.blood` (`roots`, `folder`) | TESTED | `files_tests` | live | same | |

## Left out on purpose

The new-thread screen and what only it used: the place bar, the worktree and "runs on" menus of a
draft, triage, the quick composer and their scenes (`draft-*`, `chat-place-local`). The composer
of a side chat goes with the side pane. COMP-28, the picker for something
without a thread (`model_picker/slot.rs`), served that screen; the automations page has its own.
