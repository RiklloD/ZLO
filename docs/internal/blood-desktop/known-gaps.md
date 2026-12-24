# Known gaps and differences

What is missing or different and known to be, for the whole app. A feature's own gaps are in its row under
`inventory/`; `dev/inventory --open` lists every feature that is not done. State of 2026-12-23.

## Blood and its toolkit

- **Blood is pre-alpha** (0.0.19, pinned). Its authors advise against production use.
- **Screen readers:** Blood's Linux host exposes little to them, and only since D-Bus is really built in
  (`patches/0009-linux-input-methods.patch`); no reader was tried. macOS has more: every control on thirty screens has a name (`names_tests`), VoiceOver itself was not listened to.
- **No see-through window on Linux.** Neither has the Rune app; there the setting is macOS only.
- **What fades out loses its pictures and drawn lines at once;** its boxes and words fade as they should.
- **Letters of scripts that join** (Arabic, the Indic ones) stand apart when they come from a fallback font. Colour
  emoji are drawn (`patches/0024-ui-linux-emoji.patch`), without a shadow.
- A streamed line above 1 MiB is not readable; the app reads the timeline instead.
- Text painted over a plate that is not its parent takes its weight from the parent's brightness. Where that
  matters the text is a node of its own.

- **Of the motion:** a changed model name rolls over as a whole; in the Rune app only the letters that changed do.
- **A desktop scaled by a fraction on X11** gets the window at 100 %. On Wayland it is drawn at the very scale
  (`patches/0026-ui-linux-fractional-scale.patch`, checked with `dev/waydesk`).
- **Glass on Linux** has no "reduce transparency" to follow: the desktops there offer no such setting to read. The
  app's own switch in Appearance is the way.
- **Two of the toolkit's own tests fail** on Linux with our patches and without them.
- **No AVIF:** Blood's packages decode no AV1, so an AVIF picture opens in its own app and has no preview.
- **Of an SVG** Blood draws no dashed strokes, clip paths, masks, radial gradients or `<style>` sheets. Words inside one are
  drawn by neither app.
- **An enlarged picture** is cut off at the edge of its room, where the Rune app's fades out over the last 12 pt. The
  pointer over it stays an arrow: an open and a closed hand need a cursor the host does not offer (G10).
- **Selected text has no "Copy" on a right press** on macOS; the keys copy it.
- **The breathing sign of work on a pane of glass** stands in a faintly darker square: what dims it is a veil in the
  glass's colour, as the toolkit cannot fade a sign by itself without a layer of its own.

## Setup, the engine and what answers hold

- **A diagram that is still arriving** glides from one layout to the next, with its lines, where it is made of things
  and lines between them (flowcharts, states, classes, entities, requirements, C4). The other kinds stand in their new
  place at once. The Rune app also holds each layout to the one before, so a thing never changes sides.
- **Formulas** Blood's `math.tex` does not know stay as they were written: `\underbrace`, `\dot`, an `array` with columns
  of its own, colours.
- **The mark of setup's current step** fades from one to the next where the Rune app's glides.
- **The opening at launch** (`launch-*`) is Classic's and is not here; the garden opens with its own.

## macOS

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
- **On X11** a window set against an edge keeps its round corners, since nothing says so there, and what lies outside
  the corners is filled dark. On Wayland the desktop shows there (`patches/0027-ui-linux-see-through-corners.patch`).
- **The desk's Browser on macOS holds web pages only.** An address that is not http or https goes to the program the
  system has for it, and a page that leads to one stays where it is. The Rune app hands every address to its web
  view.
- **A document in the pane also draws its charts**, as an answer does; the Rune app shows their code.
- **The sheet of a project** also shows what went wrong in its thread, and has the voice pill beside its writing line.
- A refused certificate is named instead of "isn't answering" ([security-review.md](security-review.md)).

## Found in the Rune app, and not changed there

- **The reminder of a day ahead rarely comes.** `mission::herald::remind` runs only when the unread count is
  polled (`workspace/polling.rs`), and that poll stands still while the inbox's stream is open, which is nearly
  always. Here it has a wake of its own.
- **Nova's long answer runs on to its end** although the source and its own test say that the view stops once the
  question is at the top. Here it does.
- **The name of the planet in front lies over the resting sentence** when that planet has a ring and the window is
  1440 x 900. Here too: the layout is the same.
- **Neither app reads further back than the newest 200 messages** by scrolling. Older ones come only with a search
  result ("In messages" of the command menu).
- **Talk mode refuses its own message** (read in the source, not tried).
- **"Read replies aloud" reads an old answer out again** when a conversation is opened.
- **Tailscale access that was turned off still shows as on** until the engine restarts, in both apps: the engine names the
  address it had at its start. The line under the switch says "Remote access is off." The place to mend it is the engine.
- **A computer in use that does not answer is offered twice**, in both apps: "Use fedora" and "Use this computer" are the same
  when this computer's own engine is up.
- **What went wrong with Operator's extension settings** is said at the top of the page, out of sight of the Save that was pressed,
  in both apps.

## Not tested yet

- A real tailnet, and real accounts of Supermemory, Trace Commons, ChatGPT, Slack and Google: all of them were played (`dev/tailnet`,
  `dev/plays`). [testing.md](testing.md) says what was. A person with those accounts can press each once.
- Pinch on a real touchpad, and typing with Fcitx, or Chinese and Japanese (Korean with IBus was tried). A graphics card other than
  this computer's Intel one and the software renderer.
- An X11 window manager other than openbox, two monitors, a Wayland screen at 200 %.
- arm64 Linux. A machine other than the one it was built on.
- A whole day of real use. 45 minutes without a pause and a conversation of 3,000 messages were measured
  ([performance.md](performance.md)).
