# Parity audit of 2026-12-23

Five independent readings of the Rune app (`7c5f9287b`) against the Blood app (`8e6101259`), function by function. The
pictures already matched; this is what the code did differently. An item is closed only with a test that fails without
the fix, or with the reason why none is possible. `R` is `tools/ironclaw_rune/app/src`, `B` is `tools/ironclaw_blood/app`.

Status: `[ ]` open, `[x]` fixed, `[=]` kept different on purpose (then it is in known-gaps.md).

## G: the garden, the window and the settings list

- [x] G1 What is left of a scroll undoes a key or press. R mission/stage.rs:88-92, mod.rs:612,659,693, round.rs:1027. B mission/stage.blood:219 `hand_over` has no caller; mission.blood:241,275,300, round.blood:636.
- [x] G2 Linux full screen and tiling: window buttons, round corners and hairline stay; the full-screen size is saved as the normal one. R window_frame.rs:43-66. B frame/view.blood:12,139-146, frame/frame.blood:141-147, host/host_linux.c:23-26.
- [x] G3 The battery saver skips the opening; only the person's own setting may. R mission/stage.rs:216-220. B mission/stage.blood:338, core/state.blood:245.
- [x] G4 The garden does not light up on some arrivals (lantern from dark, 9 % farther, 0.9 s). R mission/mod.rs:547-555, orrery/rig.rs:35,340-343, herald.rs:599, command.rs:206. B mission/route.blood:223-226, mission.blood:391-394.
- [x] G5 Dragging the left bar's edge: folds below 110, reopens on the way back, double click 296, a cancelled drag restores. R rune-kit pane.rs:277-333, workspace/sidebar_pane.rs:38-42. B frame/frame.blood:87-97, frame/view.blood:195-204.
- [x] G6 The folded bar's peek: 150 ms grace, 12 pt margin, ends when the window loses focus, not on the button. R rune-kit pane.rs:341-348,488-499. B frame/view.blood:111-137.
- [x] G7 A half-written answer is lost on leaving a planet. R mission/mod.rs:658-669. B mission/mission.blood:276, round.blood:636, bar.blood:201-225.
- [x] G8 Title bar crumbs do not give way in a narrow garden. R mission/titlebar.rs:37-45,80-85. B mission/titlebar.blood:36-45,62.
- [x] G9 The "Waking ZLO" window cannot be moved. R mission/stage.rs:314. B frame/view.blood:24, mission/stage.blood:425-446.
- [x] G10 No closed hand while turning the garden. R mission/stage.rs:341-345. B mission/stage.blood:279-285, core/loop.blood:315.
- [x] G11 This computer's silent engine is named after the computer. R mission/live.rs:1049-1057. B mission/live.blood:783.
- [x] G12 Shortcuts are dead without a connection. R workspace/keys.rs:143-224. B frame/keys.blood:9.
- [x] G13 A sideways flick stops dead. R mission/stage.rs:125-147. B mission/stage.blood:477.
- [x] G14 Up and Down in the settings list. R workspace/shell/sidebar.rs:275-280. B nav/nav.blood:183-231.
- [x] G15 The sheet of keys: any key puts it down, during setup and after Ctrl+1-5, Ctrl+Z, Ctrl+N too. R mission/input.rs:186-192. B mission/input.blood:64,94,121-129,184-190, route.blood:160,166.
- [x] G16 Nova moves the garden behind an open settings page. R mission/live.rs:230-238. B mission/live.blood:214.
- [x] G17 A press on a body in flight counts only if it is still under the pointer. R mission/stage.rs:165-200. B mission/stage.blood:187.
- [=] G18 Extra "Continue on …" lines in the garden's menu: kept, it is the one way there to send work to another computer. R mission/names.rs:318-330. B mission/names.blood:229-232.
- [x] G19 The status strip refreshes every 60 s for 10, and never says "Connecting". R workspace.rs:77. B frame/status.blood:7,16,46.
- [x] G20 "Searching older chats…" does not breathe. R workspace/command.rs:1124-1132. B command/view.blood:55.
- [x] G21 Map reads after 30 s without a hand: 2 s apart in Rune. R mission/live.rs:258-264. B mission/live.blood:232.
- [x] G22 The rest of the scroll and the opening of a page: every page opens at its top. R rune prune.rs:291, workspace/shell/main_area.rs:115-122. B pages/common.blood:14-29, profiles/view.blood:12-14, plugins/page.blood:99.
- [x] G23 Escape in a field leaves the field first; the next one closes settings. R rune input/keys.rs:618-645, workspace/shell/sidebar.rs:311-316. B frame/keys.blood:16, frame/frame.blood:113, pages/note.blood:43, profiles/profiles.blood:285.

## P: the pane, Nova, notifications

- [x] P1 "Nova answered" and "run ended" quote the person instead of the answer, and unshortened. R workspace.rs:591-608, voice/mod.rs:505, alerts.rs:113. B mission/herald.blood:401, chat/host.blood:84-94 (use `zlo.voice.last_reply` and `words.gist`), notices/alerts.blood:103. The test must go through `run_ended`.
- [x] P2 A result that lands in an open sheet counts as read at once. R workspace.rs:581-586, mission/sheet.rs:82-104. B mission/herald.blood:398, inbox/inbox.blood:138.
- [x] P3 Nothing can be selected or copied in Nova's conversation, the sheet's answer and cards, a document being read. R mission/talk.rs:764,848,890, mission/reader.rs:271, chat/visual.rs:260. B mission/talk.blood:603-617, mission/reader.blood:215, mission/sheet.blood:646, chat/transcript.blood:189-209 (a real `zlo.kit.Reader`, as chat/transcript.blood:62 and pages/passage.blood:60).
- [x] P4 "Sign in" opens the thread and the sign-in page at once (waits up to 20 s, asks for a fresh link). R mission/queue.rs:211-215, chat/auth_gate.rs:50-105. B mission/sheet.blood:227-230.
- [x] P5 "Another model" opens the thread with the picker open. R mission/queue.rs:206-210, chat/model_picker.rs:430-446. B mission/sheet.blood:226.
- [x] P6 A file link inside an answer opens the file in the pane or viewer. R chat/side.rs:909-930, mission/sheet.rs:197, mission/talk.rs:867-870. B chat/chat.blood:414-464, mission/talk.blood:93-96, mission/sheet.blood:82.
- [x] P7 The picture viewer: Cmd/Ctrl + - 0 and plain 0, the wheel pans, zoom about the pointer, never below fit, clamped, gliding. R chat/viewer.rs, rune-kit image_zoom/mod.rs:243-380. B mission/pictures.blood:253-272,366-387.
- [x] P8 An SVG an agent made opens; AVIF too if the toolkit can. R chat/viewer.rs:32,104. B mission/pictures.blood:89,391, images/images.blood:89-100. SVG opens. AVIF stays open: Blood's packages have no AV1 decoder, so such a file opens in its own app (known-gaps.md).
- [x] P9 "While you were away, …" is put away on coming back to the whole garden (it is inverted). R mission/mod.rs:657-669, nova_flow_tests.rs:832. B mission/rest.blood:130-133.
- [x] P10 Nova's waiting line stays "Looking into it" between two tools. R mission/talk.rs:681,725-731. B mission/talk.blood:499,517.
- [x] P11 The history across a clock change: the offset of that day, not of today. R mission/ledger.rs:111-125,360-367. B mission/ledger.blood:157-168,262,290,313,490, mission/words.blood:36-39,407-421, core/words.blood:32 and its other callers (use `s.zone`).
- [x] P12 Notifications about another computer's thread say "Conversation". R workspace/polling.rs:186-300. B notices/alerts.blood:79-97.
- [x] P13 A press on a garden notification whose thread has left the map goes to that computer. R mission/herald.rs:605-611. B mission/herald.blood:474.
- [x] P14 A notice of another computer without a thread: a press switches there, from the page and from the desktop. R pages/notifications.rs:441-446, workspace/polling.rs:341. B notices/notices.blood:252-260, notices/alerts.blood:113-119.
- [x] P15 Opening or refreshing Notifications, and reading or archiving one, reads the other computers again too. R pages/notifications.rs:165-167,503-520. B notices/notices.blood:130-137,239-249, computers/peers.blood:333.
- [x] P16 Pictures over 12 MB are not read for the small preview. R mission/pictures.rs:22,89-93. B mission/pictures.blood:109, images/images.blood:89.
- [x] P17 A clipped line's earliest sentence end. R mission/words.rs:427. B mission/words.blood:356.
- [=] P18 A document also draws charts; the sheet has the thread's error and a voice pill: more than Rune, wanted. It is under the deliberate differences in known-gaps.md.
- [x] P19 To settle: subagents on the sheet (R mission/sheet.rs:575, B mission/sheet.blood:592), "Undo this change" silent when the computer is away (B mission/changes.blood:166), Nova's "Try again" (R mission/talk.rs:314, B mission/talk.blood:250), Ctrl+Z on the page against the field's own (B mission/input.blood:186).
  Settled, all four as the Rune app does it:
  - Subagents: the sheet lists the thread's whole list, in the engine's order, also those of turns not loaded (`sheet.hands`).
  - "Undo this change" and opening one say "NAME isn't answering." when that computer is away (`changes.undo`, `changes.open`).
  - Nova's "Try again" goes the conversation's own way, so what goes wrong stands under her words (`talk.again`).
  - Ctrl+Z was right already: a field that has the keyboard hears the key before the page's own shortcut, also when it has
    nothing left to take back. A test holds that now (`keys_tests`).

## D: the desk, computers, updates, settings pages

- [x] D1 Switching computers wipes the desk (bell, usage, the Browser's page and recents, routines, loads). R mission/mod.rs:595-599, mission/desk/mod.rs:237-241. B mission/mission.blood:167-196, computers/focus.blood:372.
- [x] D2 Routine buttons and Stop for a computer that went away act on the one in use. Must refuse. R mission/desk/routines.rs:197-246, remote/peers.rs:568-594. B mission/desk/routines.blood:51-99, mission/desk/fleet.blood:49, mission/desk/agents.blood:68,74.
- [x] D3 An agent can be installed, signed in or the engine restarted on the wrong computer over an SSH tunnel. R cli_install.rs:157-167. B providers/install.blood:127,184,227,277, providers/agy.blood:74, pages/engine_host.blood:12 (guard as plugins/computer.blood:129).
- [x] D4 Pages name the wrong computer after a switch. R cli_install.rs:358-368, pages/extensions/view.rs:662,749. B general/general.blood:197-201, pages/engine_host.blood:18, providers/cli.blood:179, plugins/computer.blood:264,289, welcome/agents.blood:260.
- [x] D5 macOS: the desk's web page covers dialogs, toasts and the update card. R workspace/shell.rs:141-173, native_view.rs:193-205. B mac/page.blood:57. Tested without macOS; what is left to see on a Mac is in known-gaps.
- [x] D6 Started with another computer in use, the tailnet is never looked at. R workspace/connection.rs:43-44, remote/tailnet_offer.rs:99-115. B computers/focus.blood:351-357, computers/offer.blood:40-42.
- [x] D7 The bell: a thread outside the inbox list by its title; "N new" gone after reading another computer's notice. R pages/notifications.rs:189-196,287,516-521. B mission/desk/bell.blood:59,131-135,151.
- [x] D8 macOS: no "Computer use on this Mac" card for this Mac's own engine. R chat/computer/remote.rs:74-80. B share/share.blood:228, share/readiness.blood:51-58. The other way round: the line came for this Mac's own engine, where the Rune app says nothing. Tested without macOS; see known-gaps.
- [x] D9 The tailnet card floats over first-run setup. R remote/tailnet_offer.rs:253. B computers/offer.blood:65-69.
- [x] D10 A desk row on a computer the garden does not hear goes there and opens the thread. R mission/desk/mod.rs:362-368. B mission/desk/desk.blood:279-280.
- [x] D11 "Use a code" puts the cursor in the field. R remote/pairing.rs:432,537. B computers/pairing.blood:259,386-391.
- [x] D12 Polling slows after 30 s without a touch. R chat/side/computer.rs:208-213, remote/peers.rs:399-427, workspace/polling.rs:100-107. B mission/desk/computers.blood:45, computers/peers.blood:342-347, updates/updates.blood:512-516.
- [x] D13 Opening Agents or stopping one reads all computers, or that one, again. R mission/desk/mod.rs:292-295, mission/desk/agents.rs:113-115. B mission/desk/desk.blood:240, mission/desk/agents.blood:42.
- [x] D14 A prompt just sent counts as Working at once. R workspace/inbox.rs:217-224, chat/side/machines.rs:115-122. B inbox/inbox.blood:155.
- [x] D15 Several SSH routes are tried in turn. R remote/connect.rs:484-509. B computers/connect.blood:111-117, computers/computers.blood:444-451.
- [x] D16 "Update all" lists this computer when its engine is off. R remote/everything.rs:351-366. B updates/updates.blood:297-305.
- [x] D17 SnapShot settings and folder grants live in files of their own (known-gaps; carry the SnapShot file over). The SnapShot file is read until something is set here. Folder grants cannot move: macOS ties a bookmark to the app that made it.
- [=] D18 macOS Browser and addresses that are not web pages (known-gaps, on purpose). An address that is not http or https opens in the program the system has for it; the page never leaves the web.
- [x] D19 Tooltips on the Computers figures, the CPU line's among them. R mission/desk/computers.rs:113-114,232-233. B mission/desk/computers.blood:121-122,181.
- [x] D20 Operator > Logs: row heights are never measured. R pages/operator/logs.rs:188-222. B operator/logs.blood:193-196, kit/feed.blood:30,163 (add `aimed`/`room` as pages/place.blood:5-12).
- [x] D21 Text that cannot be selected: a memory document, a plugin's own text, a computer's address, sync notes, `zlo update enable …` (add Copy). R pages/memory.rs:831, plugins/render.rs:193,227, pages/computers.rs:202,1192. B memory/local.blood:143, plugins/tree.blood:52,62, computers/cards.blood:74,381, updates/card.blood:60. The pairing codes and links too would be easy now (`zlo.pages.words`); they have Copy.
- [x] D22 "Approve tools automatically" does not reach open conversations. R pages/settings.rs:156. B general/tools.blood:50-57, compose/access.blood:84.
- [x] D23 Selects take Home, End and typing; segments and tabs are one Tab stop with Left and Right. R rune focus.rs:353-364, rune-headless select.rs:614, segmented.rs:78. B core/pop.blood:293-295, pages/controls.blood:130-166.
- [x] D24 After switching computers the old one's settings stay. R remote/connect.rs `reset_for_switch`. B computers/focus.blood `reset` (`s.general.tools`, `.traces`, `.running`).
- [x] D25 "Remove empty worktrees" refreshes the list. R pages/settings/worktrees.rs:99-100. B general/running.blood:90-93.
- [x] D26 "Restart ZLO's backend" on a CLI agent's row says "Restarting…". R pages/providers/cli.rs:216-229. B providers/cli.blood:133.
- [x] D27 Operator > Config: invalid JSON by line and column. R pages/operator/config.rs:142,154. B operator/config.blood:41-50.

## C: the conversation, the composer, diagrams

- [x] C1 Markup flashes while a reply streams (half-written bold, code, links, tables). R chat/visual.rs:258, rune-kit markdown/stream.rs. B chat/reply.blood:49, kit/document.blood:205.
- [x] C2 Letters typed with no field focused in the whole conversation go to the composer, never to the garden ("e" settles the project!). R workspace/keys.rs:245. B mission/input.blood:121-170, mission/sheet.blood:273-278, chat/transcript.blood:75.
- [x] C3 One unreadable statement turns a whole flowchart into source; nested brackets. R rune-mermaid flowchart.rs:66-73, lex.rs:64,276. B rich/graph.blood:324, pkg/mermaid.
- [x] C4 A flowchart with a `subgraph` disappears while it streams. R rune-mermaid lib.rs:92-94, fence.rs:2-8. B rich/rich.blood:96,127.
- [x] C5 State diagrams draw a composite twice. R rune-mermaid state/composite.rs:25. B rich/graph.blood:404,536.
- [x] C6 The `/` and `@` menu: the picked row scrolls into view, hovering picks. R chat/menu.rs:210,519. B compose/menu.blood:103-106,300.
- [x] C7 A send that gets no answer: one line, the right computer's name, cleared when it is back. R chat.rs:1162,1187. B compose/send.blood:194,261, compose/card.blood:41, chat/chat.blood:226.
- [x] C8 A steer over a reply taller than the window glides to the top and holds. R chat/view/transcript.rs:294-325. B chat/host.blood:18-20, chat/chat.blood:481, chat/talk.blood:135.
- [x] C9 Diagram lines starting with "acc" are dropped. R rune-mermaid er.rs:133 and siblings. B rich/graph.blood:434,634,801, sequence.blood:80, gantt.blood:64, plots.blood:25,100,211.
- [x] C10 An agent's secret request whose save fails keeps what was typed, untrimmed. R remote/linked.rs:443-475. B chat/asks.blood:114-140, kit/secret.blood:23.
- [x] C11 `;` cuts text in diagrams. R rune-mermaid syntax.rs:80. B rich/mermaid.blood:62.
- [x] C12 Closing Find gives the caret back to the composer. R chat/find.rs:181. B chat/reading.blood:130.
- [x] C13 A path named before its file exists becomes a link later. R chat/file_links.rs:25,108. B chat/chat.blood:193,314, chat/links.blood:123.
- [x] C14 Files staged by path are refused for another computer. R chat/actions.rs:416, remote.rs:510. B client/attachments.blood:175, compose/send.blood:101.
- [x] C15 Wide tables scroll sideways. R chat/visual.rs:256. B kit/markdown.blood:195. (In conversations; Nova's talk and the garden's reader still break the words: their handlers have to set `Reader.slid` and answer `Reader.wide` as chat/transcript.blood does.)
- [x] C16 A delegated task on a linked computer opens there. R chat/orchestration/view.rs:523-537. B chat/delegates.blood:40, computers/focus.blood:97.
- [x] C17 Open `loop`/`alt` frames in a streaming sequence diagram. R rune-mermaid sequence/mod.rs:123. B rich/sequence.blood:116,395.
- [x] C18 "Forked from…" by its title. R chat/orchestration.rs:306. B chat/delegates.blood:98.
- [x] C19 Words of engine errors: the most specific code, capitalised. R client/src/error.rs:155-183. B client/failure.blood:69-95. (A sentence the engine wrote itself, as for a missing device permission, is still shown in place of its code, and one with no code says what its status means: the Rune app drops the one and says "Request failed" for the other.)
- [x] C20 Plugin buttons in the composer are read again on a connection, a plugin change and after a failure. R workspace/connection.rs:50, pages/extensions/plugin.rs:93. B compose/offload.blood:72, compose/compose.blood:137.
- [x] C21 A steer that ends queued or refused restores the room. R chat/steer.rs:441. B chat/host.blood:31.
- [x] C22 "Triage an issue" on Linux with the login shell's PATH. R terminal.rs:61-66, system.rs:231. B link/link.blood:360, link/terminal.blood:36.
- [x] C23 Many staged pictures wrap. R chat/thumbs.rs:83. B compose/card.blood:111.
- [x] C24 The approval pill's spinner can stay on. R chat/approval_mode.rs:172. B compose/access.blood:78,154.
- [x] C25 "Link a computer" cards know computers linked later. R remote/linked.rs:138-296. B chat/asks.blood:107.
- [x] C26 `%%{init}%%` over several lines. R rune-mermaid header.rs:52. B rich/mermaid.blood:51.
- [x] C27 A Gantt task with an unreadable date takes the following ones along. R rune-mermaid gantt.rs:130-185. B rich/gantt.blood:66-86.
- [x] C28 Hard-linked files in the `@` menu. R client/src/mentions.rs:295,1263. B client/file_index.blood:256.
- [x] C29 Number answers: `+3`, `007`, `.5`, `5.`. R chat/question_form.rs:81. B chat/questions.blood:61-63.
- [x] C30 "Jump to latest" is hidden while room is kept under the prompt. R chat/view.rs:180. B chat/pins.blood:35.
- [x] C31 Mind map nodes with `:::class`. R rune-mermaid mindmap.rs:82. B rich/plots.blood:79.
- [x] C32 A chart or diagram inside a block quote stays code; a diagram still arriving is laid out anew with every line (known-gaps). (What is left of the second half is in known-gaps.)

## K: from known-gaps.md, to be closed as far as the toolkit lets us

- [x] K1 A change of theme crosses over instead of jumping.
- [x] K2 A list pulled past its end gives like rubber.
- [x] K3 A changed model name rolls over.
- [x] K4 Colour emoji on Linux: `patches/0024-ui-linux-emoji.patch`, scene `rich-emoji`.
- [x] K5 A desktop scaled by a fraction (125 %) is sharp: `patches/0026-ui-linux-fractional-scale.patch`, `dev/waydesk`.
