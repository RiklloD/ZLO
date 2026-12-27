# Known gaps and differences

What is missing or different and known to be, for the whole app. A feature's own gaps are in its row under
`inventory/`; `dev/inventory --open` lists every feature that is not done. State of 2026-12-24, Windows of 2026-12-27.

## Blood and its toolkit

- **Blood is pre-alpha** (0.0.23, pinned). Its authors advise against production use.
- **Screen readers on Linux** find the window, its fields with what is typed in them and the caret, headings, buttons,
  states and what changes (`patches/0035-ui-linux-screen-readers.patch`). Looked at in about 50 scenes with an AT-SPI
  client (`dev/xdrive --reader`); nobody has used it with Orca yet. Unlike the Rune app's: no landmarks, no tool bar and no
  separator; a select is a button with its value as the description, and a choice of several a selected button, not a radio
  button. No extents of single letters, so a magnifier follows the field and not the caret. Copy buttons that come under
  the pointer are there only then.
- **Screen readers on macOS** have Blood's own half, which now hears the same names, headings and fields: every control on
  thirty screens has a name (`names_tests`), VoiceOver itself was not listened to.
- **No see-through window on Linux.** Neither has the Rune app; there the setting is macOS only.
- **A picture taken off the graphics card in the moment it fades out** is gone at once. Everything else that fades out keeps
  its pictures and drawn lines (`patches/0034-ui-what-fades-out-stays-whole.patch`).
- **Scripts whose letters join** (Arabic, the Indic ones) are shaped, ordered and edited as they are read
  (`patches/0032-ui-linux-letters-that-join.patch`). What is not there: marks inside a text that force a direction, and the
  whole window laid out from right to left, which the Rune app does not do either.
- Colour emoji are drawn (`patches/0024-ui-linux-emoji.patch`), without a shadow.
- A streamed line above 1 MiB is not readable; the app reads the timeline instead.
- Text painted over a plate that is not its parent takes its weight from the parent's brightness. Where that
  matters the text is a node of its own.

- **X11 without `Xft.dpi`:** the desktop's scale is taken from that resource, which GNOME, KDE and Xfce write
  (`patches/0031-ui-linux-x11-as-the-desktop-says.patch`). A desktop that does not gets the window at 100 %; the size a
  screen claims to have in millimetres is often wrong, and nothing is guessed from it. Wayland says its scale itself
  (`patches/0026-ui-linux-fractional-scale.patch`).
- **Glass on Linux** has no "reduce transparency" to follow: the desktops there offer no such setting to read. The
  app's own switch in Appearance is the way.
- **SVG, AVIF and HEIC come from the system's libraries**, read in a process of their own (`host/pictures.c`): librsvg with
  Cairo, and libheif or libavif. All are optional and never fetched. Without librsvg an SVG is drawn by Blood's `svg`, which
  knows no dashed strokes, clip paths, masks, radial gradients or `<style>` sheets; without the others such a photo opens in
  its own app. Whether libheif reads HEIC depends on the distribution: many leave that decoder out. The Rune app reads neither.
- **Cut, Copy and Paste on a right press in a field** are not there on macOS, where the Rune app has them. The keys do it, and
  selected text in an answer or a page has its "Copy".
- **The breathing sign of work on a pane of glass** stands in a faintly darker square: what dims it is a veil in the
  glass's colour, as the toolkit cannot fade a sign by itself without a layer of its own.

## Setup, the engine and what answers hold

- **A diagram that is still arriving** glides from one layout to the next, with its lines, where it is made of things
  and lines between them (flowcharts, states, classes, entities, requirements, C4). The other kinds stand in their new
  place at once. The Rune app also holds each layout to the one before, so a thing never changes sides.
- **Formulas:** what Blood's `math.tex` does not know the app sets itself (`app/rich/math_parts.blood`). Of what the Rune app's
  engine knows, `\genfrac`, `{a \over b}`, `{n \choose k}`, `CD` diagrams, `\rule`, `\raisebox` and `\href` still stay as they were written, and so do about twenty rare signs the formulas' face has no glyph for.
  Chemistry (`\ce`) neither app draws.
- **The mark of setup's current step** fades from one to the next where the Rune app's glides.
- **The opening at launch** (`launch-*`) is Classic's and is not here; the garden opens with its own.

## macOS

- **Written on Linux and only compiled on a Mac:** the open hand over an enlarged picture (`host/host_mac.m`) and a field's caret
  for VoiceOver (`a11y_mac.m`, patch 0035). Nobody has seen the one or heard the other.
- **SVG by macOS's own drawer** differs in three ways: the purest colours of a gradient come out a little off (`#ff0000` as
  `#ff2600`; ordinary ones are exact), it makes no clouds (`feTurbulence`), and it refuses a drawing of some ten thousand
  elements, which Blood's `svg` then draws. In a drawing that names entities its style sheet stays as macOS reads it, without
  `rect.bar`, `.bar.last` and `g > rect`.
- Everything that needs a hand, a voice or an unlocked screen is untried. [mac-by-hand.md](mac-by-hand.md) is ten
  minutes of it for a person, with `dev/by-hand`.
- **Nobody has spoken to voice on macOS yet**: microphone, recognizer and loudspeaker were left out of every check.
- **Signing with the hardened runtime** needs `com.apple.security.device.audio-input`, or voice stays deaf.
- **An answer over https that ends with the connection** and is cut off reads as whole. The gateway sends none.
- **The first start of a new build** takes 0.15 to 0.25 s longer: the shaders changed with our patches, the library built into
  Blood no longer fits them, and macOS compiles them then. It keeps the result by bundle id, and `bundle.sh` draws one picture
  at its end, so an app built on the Mac it runs on has that behind it. A Mac with Apple's Metal toolchain can
  build them in with `pkg/ui/mac/build-metallib.sh`; three of Blood's own tests ask for that and fail until then.
- **On a screen with one pixel a point** the paper grain of Lamplight is about twice as strong as the Rune app's (spread 6.5 for
  3.4, a fifth lighter): what `patches/0016-ui-linux-alpha-pictures.patch` mends on Linux. On Retina it is right.
- **A build signed ad hoc** is a stranger to macOS after every build: it asks before the app reads a token from the Keychain, and
  forgets permissions. Signed with the Apple Development identity, as on this Mac, tokens, folders and permissions stay, from
  the Rune app too (`dev/takeover-check`).
- **The see-through window** was never seen over a real desktop. Cards, rows and menus let the desktop through;
  smaller plates (buttons, fields, chips) are solid where the Rune app's are washes.
- **Never pressed:** Allow, "Add folder…" and "Allow all my files…" (they open a panel or System Settings on the
  person's screen), and both Shift keys for a SnapShot. What lies behind them is tested, up to macOS's own part.
- A SnapShot taken with no thread open waits for the next one that opens.
- **The desk's web page under dialogs, notices and the update button's card**, and "Computer use on this Mac" staying
  unsaid for this Mac's own engine, are tested in the app's tests and, for the page itself, in a hidden window (`dev/host-check`: out of sight and back). To be seen by a person: open a page in the desk's Browser,
  rest the pointer on the update button, then let a notice come; the page goes out of sight each time and comes back
  0.3 seconds after. And with computer use on and no engine installed, a conversation on this Mac shows no line about it.
- **A page in the desk's Browser** was opened in a window nobody saw (`dev/host-check`), not yet in the running app:
  `dev/window-page` does that once the screen is unlocked; it was locked at every try, on 2026-12-24 too. It appears at once where the Rune app's fades in.
- "Restart to apply" after a change to the folders shows only for an engine this app started.

## Windows

- **No person has used it yet.** A build machine draws its scenes. Untried by hand: notifications, file dialogs, the clipboard, the
  terminal, dropped files, input methods, touch, two monitors of different scale and Narrator.
- **No voice.** Windows' speech engines are not wired up, so the app offers no microphone, as on Linux.
- **Words have no soft shadow**, and the frost of a pane over the window's own ground is a plain tint: Blood's Windows renderer has
  neither, and `patches/0039-ui-windows.patch` does not add them.
- **The garden's shader** (`Shader` in `host/`) is not there; its place is drawn flat, as where a shader fails to compile.
- **SVG** is drawn by Blood's `svg` (see above for what that leaves out). There is no reader for AVIF and HEIC photos.
- **A notification pressed after ZLO was closed** does nothing.
- **"Open" on a program or a script** shows it in Explorer instead, because Windows would run it.
- **`blood test` on Windows** was not run as a whole: many tests start `/bin/sh`.

## Deliberate differences from the Rune app

- Only the new interface (see [README.md](README.md)); "Open full thread" widens the right pane.
- **"Triage an issue"** in the command menu opens `zlo triage` in a terminal. In the Rune app it prepares a draft
  on Classic's screen for a new thread, which is not here.
- **The line under the composer** that says in which folder and branch a thread works belongs to Classic's chat
  and is not here.
- **No marks under misspelled words.** In the Rune app only Classic's message field has them, and its setting is not
  here. "Open full thread" keeps that field's work here, without the marks.
- **No quick composer** (⇧⌘Space, a window of its own): it belongs to Classic. Push-to-talk from another app and the wake
  word bring ZLO forward with the garden's writing line open, and that line has the mic.
- **Opening a conversation reads nothing aloud.** The Rune app reads its last answer out again when "Read replies
  aloud" is on.
- **A folder of wallpapers set to "New chat"** moves on when a project is started, since there is no screen for a
  new chat.
- **The garden's menu on a moon** also has "Continue on …": Classic had that line, and without it nothing here sends work to another computer.
- **HTML in an answer** is shown as the words it is. The Rune app drops every tag, and with them text such as
  `Vec<String>`; a `<br>` in a table is gone there and stands as written here.
- **The sheet lets a growing answer out word by word** and makes a path in it a link once it is written to its end; the
  Rune app shows both at once.
- **A prompt with files** is quoted in the sheet with their names, where the Rune app has `{{attachment:0}}`.
- **The day and the quiet** are new here: [beyond-rune.md](beyond-rune.md).
- **On X11** a window set against an edge has square corners there, and the desktop shows through the round ones, as on Wayland.
  Two exceptions: without a compositor nothing can be seen through, and what lies outside the corners is filled; and a window
  manager that says nothing about the edge leaves them round.
- **The desk's Browser on macOS holds web pages only.** An address that is not http or https goes to the program the
  system has for it, and a page that leads to one stays where it is. The Rune app hands every address to its web
  view.
- **A document in the pane also draws its charts**, as an answer does; the Rune app shows their code.
- **The sheet of a project** also shows what went wrong in its thread, and has the voice pill beside its writing line.
- A refused certificate is named instead of "isn't answering" ([security-review.md](security-review.md)).

## Conversations of great length

- **A fork is cut at one of its messages only in a conversation of up to 2,000.** The engine counts turns in the newest 2,000
  messages (`HISTORY_LIMIT` in `ironclaw_orchestrator`), so in a longer one it would cut somewhere else. The app says so and
  makes none.
- **What a fork shows of the conversation it came from** is at most its newest 200 messages, 500 with a CLI agent (`rows_of` in
  `client/orchestration.blood`), and the same goes for what was merged into one.
- **A conversation with a CLI agent that went on in several sessions** ends 2,000 messages back: the engine puts no more of
  them together (`MAX_LOOP_ITEMS` in `stitched.rs`). The line "This is where it began" stands there then.

## Found in the Rune app, and not changed there

- **The reminder of a day ahead rarely comes.** `mission::herald::remind` runs only when the unread count is
  polled (`workspace/polling.rs`), and that poll stands still while the inbox's stream is open, which is nearly
  always. Here it has a wake of its own.
- **Nova's long answer runs on to its end** although the source and its own test say that the view stops once the
  question is at the top. Here it does.
- **"Read replies aloud" reads an old answer out again** when a conversation is opened.

## Not tested yet

- A real tailnet, and real accounts of Supermemory, Trace Commons, ChatGPT, Slack and Google: all of them were played (`dev/tailnet`,
  `dev/plays`). [testing.md](testing.md) says what was. A person with those accounts can press each once.
- Pinch on a real touchpad, and typing with Fcitx, or Chinese and Japanese (Korean with IBus was tried). A graphics card other than
  this computer's Intel one and the software renderer.
- An X11 window manager other than openbox, two monitors, a Wayland screen at 200 %.
- arm64 Linux. A machine other than the one it was built on.
- A whole day of real use. 45 minutes without a pause and a conversation of 3,000 messages were measured
  ([performance.md](performance.md)).
