# ZLO desktop in Blood

This folder is ZLO's desktop app, written in Blood: what `bundle.sh` (macOS),
`install-linux.sh`, `build-windows.ps1` and `zlo update` build and install. It took over from the
app in Rust with Rune, which is no longer in the repository (its last commit
as the official app is `7c5f9287b`) and which these documents call "the Rune
app". Everything that app did in Mission Control was carried over, wording and look included; where the two differ on purpose,
`docs/internal/blood-desktop/known-gaps.md` and `beyond-rune.md` say so. From
here on this app is its own measure, and new work goes only here.

## What this app is

**Only the new ZLO: Mission Control and everything reached from it** (the user's decision of
2026-12-22). The Rune app also had a second, older view called Classic. Nothing of it is here:

- no sidebar with a list of conversations, no chat page, no panes beside a chat (git, console, project,
  history, outputs, side chats), no new-thread screen, no switch between two views (`mission::classic`,
  `toggle`, ⇧⌘U, the title bar's "Classic", the `mission_home` preference);
- the app always opens on the garden. Its left bar is the desk, its right pane shows a thread's sheet, the
  history or Nova; settings pages open from it and lead back to it;
- a card's side chat (`app/mission/aside.blood`) is what is left of Classic's: the sign beside close, or a question to
  Nova about one project, turns the card to it. Its field asks, the card's "What next?" instructs; neither sends the other's words.
  A project on a linked computer is asked there (`Talk.on`, `zlo.chat.hand`): nothing goes through the engine in use;
- "Open full thread", which left for Classic, widens the right pane to the whole conversation with its full
  composer; Esc or the same button narrows it again.

What Mission Control itself uses of the older modules (the transcript's rows, the composer, the model picker,
computer use, the browser tab) is ported for it, as a part of its panes. Before porting a Rust function, check
with `rg` that `mission/`, `onboarding/`, `pages/` or `remote/` reach it. A setting or a client call that only
Classic uses is left out; a value of the shared `prefs.json` that is left out stays in the file untouched.

Read first: this file, then `docs/internal/blood-desktop/README.md` at the
repository root.

## Packages

| Folder | Package | Holds | May use |
|---|---|---|---|
| `client/` | `zlo.client` | The gateway client: discovery, calls, event streams, wire types, the transcript reducer. Nothing about windows. | `http`, `toml`, `std` |
| `kit/` | `zlo.kit` | The design system: palette, type, icons, controls, rich text, Markdown. Nothing about ZLO's data. | `ui` |
| `host/` | `zlo.host` | The few native calls ZLO makes itself (FFI): one window service, `Window`, answered by `host_linux.c`, `host_mac.m` or `host_win.c`; `Win` holds what only Windows has. | `ui` |
| `tls/` | `zlo.tls` | `http.Tls` over the system's own TLS library (a small C shim), for computers reached by https. `dev/tls-check` proves what it refuses. | `http` |
| `speech/` | `zlo.speech` | Apple's speech engines and the push-to-talk key behind a narrow C interface; elsewhere a stand-in that says there is none. Its words for a person are in `app/voice/machine.blood`. | `std` |
| `app/` | `zlo` | State, messages, screens, the window and the job crew. | all of the above |
| `gallery/` | `zlo.gallery` | Every control in one window, to check by eye (`--snap OUT.png`, `--page text`, `--film N`). | `zlo.kit` |
| `probe/` | `zlo.probe` | A command-line check of the client against a running gateway. | `zlo.client` |
| `vendor/` | (made by `bootstrap.sh`, git-ignored) | Blood's `ui` with `patches/` applied. Never edit it: change the patch. | |

## Commands

```sh
./bootstrap.sh                         # vendor/ for the pinned compiler (--install installs that too)
export PATH="$HOME/.local/blood:$PATH"
blood test client -k "words in names"  # a package's tests, or a file's
./check.sh --changed                  # before a commit: check, lint, and the tests your change can break
./check.sh                            # before a merge: everything
blood test app/chat -k words          # while iterating: one folder or file, not `blood test app`
blood build zlo.main -o build/zlo      # about five seconds
```

One syntax error or unknown name anywhere in the workspace stops every command
for the whole workspace, so keep the tree loading at all times. Never run
`blood pkg update`; versions are pinned on purpose.

## Rules

1. Preferences, tokens, drafts and the other files under `~/.config/ZLO` keep their
   form: people have them from the app before, and a save keeps every key it does not know.
2. The app's names are fixed: bundle id `com.numoh.desktop`, `zlo.desktop`, the Keychain
   service `ZLO`. macOS ties permissions and saved tokens to them.
3. No stubs. A function that does nothing yet does not get a button.
4. No mock data outside `*_tests.blood` and `app/scenes/` (fixtures for headless pictures).
5. A failure a person can act on is a `zlo.client.Failure` with its words; never
   drop one silently. `blood lint` flags catch-alls that do.
6. Secrets (tokens, keys, pairing codes) have no `Show` and are never logged.
7. Files stay under about 800 lines; split by capability.
8. Paths have `/` inside the app on every system; Windows' `\` is turned where a path comes in or goes out (`client/paths.blood`).
   A branch that calls a `@target(os: "windows")` function tests `std.os.target() is .Windows` itself, or the build for another system
   refuses it.
9. Comments say what the code cannot: why, a constraint, a source.

## Client conventions

- One Blood file per Rust module, same base name. Its namespace is
  `zlo.client.<module>`, so private helpers never collide:
  `zlo.client.inbox.list(c)?`, `zlo.client.mission.map(c)?`.
- A call is a free function whose first parameter is `c: zlo.client.Client`:
  `needs { zlo.client.Wire } fails { zlo.client.Failure }`.
- `c.get<T>(path)?`, `c.post<B, T>(path, body)?`, `c.call(.Delete, path, "")?`,
  `c.act(..)`; `zlo.client.seg(x)` encodes a path segment or query value;
  `zlo.client.V2` is the route prefix; `zlo.client.action_id()` makes a
  `client_action_id`.
- Calls ask for gzip and unpack it; streams do not. A call gives up when nothing arrives for its `timeout_ms`, never
  because the whole answer takes long.
- `/inbox` and `/mission/map` are large and read on almost every hint: read them with `list_changed` and `map_changed`,
  which name the `ETag` of what is held. `got: .None` means that it still stands. Whoever changes a held list or map by
  hand empties its tag, or the engine's "not changed" is taken for the changed one.
- Wire types keep the Rust contract's names and field names. Tests decode real
  answers (see "A backend to try things on").

### serde to `std.Json`

| Rust | Blood |
|---|---|
| `#[serde(rename_all = "snake_case")]` on an enum | `@std.Json(rename_all: "snake_case") @derive(std.Json, ..) enum` |
| externally tagged enum | the default: `"unit"` or `{"variant":{..}}` |
| `#[serde(tag = "type")]` | `@std.Json(tag: "type", rename_all: "snake_case")` |
| `#[serde(other)]`, or any enum the gateway may extend | wrap the field: `Maybe<E>`; for lists `Items<T>` drops what it cannot read |
| `#[serde(default)] x: Vec<T>` / `String` / `bool` | `x: Vec<T> = []`, `x: str = ""`, `x: bool = false`. **Every** field that may be missing needs a declared default, except `Option` |
| `skip_serializing_if = "Option::is_none"` | `@std.Json(omit_empty: true)` on the field |
| `#[serde(flatten)]` | `@std.Json(flatten: true)` |
| `DateTime<Utc>` | `Stamp` (milliseconds) |
| `serde_json::Value` | `Json` (its text); read with `.read<T>()` or `std.json.Cursor` |

Unknown object keys are skipped, as serde does. `omit_empty` is refused on a `bool`; an enum variant with
positional fields encodes as `{"0": ..}`, unlike serde; an `std.Json` impl written by hand also needs `from_json_at`.

## App conventions

One `State` (`app/core/state.blood`), one `Msg`, one `Job`. `zlo.frame.draw(s, v)` declares
the window from the state; `zlo.on(mut s, msg)` is the only place that changes it; whatever
takes time is a `Job` a worker runs (`app/core/crew.blood`), answering with messages.

Each area is a folder and a namespace (`app/memory/`, `zlo.memory`) that is already wired in.
Fill it; you rarely need to touch a shared file. An area has:

| Piece | What it is |
|---|---|
| `Part` | what it remembers, as `s.memory` |
| `Msg`, `on(mut s, msg)` | everything that can happen in it; send with `.Memory(.Saved { .. })` |
| `Job`, `run(job, c, msgs, wake, cancel)` | work off the main thread; answer with `zlo.crew.tell(msgs, wake, msg)` |
| `opened(mut s, page)` | one of its pages came to the front: read, or read again |
| `draw(s, mut v, w, h)` | its page, in a main area `w` by `h` points under the title bar |
| `Menu`, `items`, `picked`, `body` | its menus and popovers |
| `settle(mut s, scene)` | reads heights back into its long lists |

- **Asking for things.** `s.run(key, .Memory(.Load))` gives a job to the crew; a non-empty `key`
  ends an older job of that name, and `s.stop(key)` ends it for good. `s.later(name, ms, msg)` sends
  a message after a while (the same name replaces it; `s.forget(name)`). `s.acts.push(.Copy { text })`,
  `.OpenUrl`, `.Paste { to }` ... do what only the window can. `s.focus = .Some(id)` moves the keyboard.
- **Late answers.** The person may have moved on: every answer carries what it was asked for (an id, a
  `turn` counter), and `on` compares before it writes.
- **Menus.** `.Pop(.Toggle { pop: zlo.pop.Pop { what: .Memory(.Row { id }), from: v.scope_id().child("more").child("hit") } })`
  opens a menu under the button keyed `more`; `items` lists its lines, `picked` answers one, `body` draws a
  popover that is more than a menu. `zlo.pop.ask` confirms, `zlo.pop.tell` shows a notice.
- **Pages** are built from `zlo.pages` (`page`, `header`, `group`, `rows`, `setting`, `rule`, `empty`,
  `error`, `refresh`): the Rune app's `pages/common.rs`.
- **Text.** `zlo.kit.line` is one line cut with an ellipsis, `line_fill` takes the room left, `para` wraps,
  `lay` + `Laid.paint` mixes styles, `document` draws Markdown (keep the parsed `Doc` in the state).
  Type starts at `l.sm()` (14) or `l.xs()` (12, muted): `l.sm().sized(13.0).medium().tint(p.muted)`.
- **Fields.** `zlo.kit.field` for one line (the text is a `str` in your `Part`), `zlo.kit.editor` for more.
- **Colour.** Never draw a translucent colour over a surface: compose it (`Wash.on(surface)`,
  `tint(surface, ink, alpha)`), and tell a control what it lies on (`Button.on`). Blood blends in linear
  light, where the design's alphas come out wrong.
- **Hairlines and halves.** Type keeps its half points (a 14 point line is 17.5 tall); what rests is put on whole device
  pixels when it is drawn (`patches/0015`), so never round a height yourself. A raised control's line is half a point wide
  and *outside* its box: `border_w: zlo.kit.RING_W, border: .Some(zlo.kit.ring(p, on)), border_out: true` (`patches/0014`).
  A line of text finds its row of pixels as the Rune app's does (`patches/0013`), from the family's own ascent and
  descent, which `assets/make_faces.py` keeps in the faces.
- **Pictures.** `zlo.images.want` while handling a message, `zlo.images.get` while drawing.
- **Icons** are named after `assets/icons/*.svg` in capitals (`trash-2.svg` is `zlo.kit.glyphs.TRASH_2`);
  add an SVG and run `assets/make_icons.py` for a new one.
- **Long lists** go through `zlo.kit.Feed`, so only rows near the window are drawn.
- **Nova can set it.** A new preference gets a key in `app/general/asked.blood`, a new page of Settings a name in `client/mission.blood`
  (`SettingsPage`) and `app/mission/places.blood`; a test fails for one that has none.
- **Preferences**: change `s.prefs`, then `s.save_prefs(before)` with `let before = s.prefs.keys()` taken first.
- Workers may use only thread-safe services: `Wire`, `Fs`, `Process`, `Pipe`. The environment
  (`std.sys.Env`) is read at startup, on the main thread.
- Nothing wakes the app on a standing timer. Ask for one wake at the next deadline.
- What moves without end is paid for all day: `dev/power SCENE` (macOS) says what a screen takes from the battery. A screen at rest takes
  0 mW. Look at it after changing the garden, a loop, or anything that answers `true` from a `settle`.
- Nothing decorative may move a layout: loops are strokes with a `Drift` (`kit/loops.blood`).

- **Systems.** What differs between Linux and macOS goes behind `zlo.host` or an `if std.os.macos()` in one place,
  never into an area. `s.window.framed` says whether the app draws the window's frame. A new shortcut that the
  Rune app lists in its View menu also gets a line in `app/frame/menubar.blood`, which is its place in the macOS
  menu bar: picking the line presses the key.
- **Tokens.** `zlo.client.keychain` needs `zlo.client.keychain.Login`; jobs have it through `zlo.crew.Hands`, a test
  gives it with `provide { .., zlo.client.keychain.Login }` and uses `Keychain.file(dir)`, never `Keychain.at`.

### Looking at your work

```sh
blood build zlo.main -o build/zlo          # 8 s
dev/snap memory                            # a picture of scene `memory`, beside the Rune app's
dev/live /tmp/x.png 0 -- sleep:.8 click:150,220 type:hi key:Return shot:/tmp/y.png
dev/tailnet /tmp/x.png --both -- STEPS     # two computers on a played tailnet, in a network of its own
build/zlo --thread ID                      # one conversation fills the window, to work on the chat by itself
```

On macOS both work without a window: `dev/snap` compares at two pixels a point with pictures in
`~/.cache/zlo-blood-mac/ref/rune`, `dev/live` drives the app off-screen (`zlo --drive`) against
`dev/mac-backend start N`, inside `dev/apart`: a macOS sandbox in which no wrong click opens an app, asks a question,
hears the microphone, reaches Tailscale or touches the person's own ZLO. Try new things in it. `dev/engine-check` proves
the engine's keeper with the bundle, `dev/host-check` the window code, `dev/bundle-check` the
finished bundle and its installer, `dev/takeover-check` that tokens and folders outlive an update, `dev/window-check` opens the real window, and only
when nobody has touched the Mac for ten minutes.

Scenes live in `app/scenes/` (one file per area, called from `scenes.blood`) and carry the Rune app's
scene names and the same made-up data (`app/src/**/fixtures.rs`), so the two pictures can be laid side by
side. A screen is done when its picture matches the reference in layout, wording, colour and state, and
when you have driven it live against an isolated backend. Say what does not match.

## Blood, as it really behaves (0.0.29)

- `blood test FILES` loads those files and the packages they need, not another package's test files. What tests share across
  packages (`zlo.client.scripted`) is there once the store has the workspace: `blood load . --db STORE` first, as `check.sh` does.
- `std.os.Libc` and every other `extern service` can be provided in `main` alone, by a package whose manifest has `ffi`.
- `let` is mutable; there is no `let mut`. Parameters are read-only borrows
  unless `mut` or `move`; the call site repeats `mut x` or `move x`.
- `str` owns, a slice `s[a..b]` or a returned borrow is a view: `.clone()` makes
  it owned. "view_escapes" nearly always means a missing `.clone()`. A function that
  returns `view str` gives a view, and `.clone()` of that is a view still: use `.to_owned()` there.
- No `+` on text: interpolate `"$a ${b.c}"`. A literal dollar is `$$` (or `r"$"`); `\$` is a syntax error.
- No `as`: `x.to_u64()`, `.to_f32()`, `.to_i64()`. Arithmetic traps on overflow;
  use `.saturating_sub(..)`, `.wrapping_add(..)`.
- Closures cannot be stored or returned, only passed. Behaviour that waits is an
  enum value, not a callback.
- `match` must cover everything. `x is .A | .B` tests; `let .Some(v) = o else { return }`
  unwraps; `o ?? fallback`; `f() catch { E { .. } => .. }`; `f()?`.
- The body of an `@inline` function is a loop block to the compiler: a local moved into it is refused
  ("loop_move_capture"). Move it through one body at most, or `.clone()` it.
- Name the failures a `catch` expects (`std.Malformed { .. } | std.Overflow { .. }`);
  a catch-all that hides one is a lint.
- A function that takes a `body: |mut ui.View<M>| -> ()` must be `@inline`, or its
  callers cannot capture locals ("view_escapes"). A handler closure cannot use `v`:
  work out what it needs before attaching it (`zlo.kit.event_at`).
- Characters are `'a'`, for bytes and scalars alike. `for` binds one pattern: walk
  the index when you need it. A closure cannot be bound with `let`.
- Every name in a namespace is unique across the package, `priv` ones too. That
  is why each file has its own namespace.
- `for x in xs` borrows, `for x in move xs` consumes. `match` on a borrowed enum
  copies its payload.
- `Map` keeps insertion order until a `remove`; `.get_view(k)` borrows,
  `.lookup(k)` clones. `xs.sort_by { (a, b) => a.n.cmp(b.n) }`.
- `defer` runs on every way out except a trap. Linear values (`Task`, `Channel`,
  `HttpStream`) must be consumed exactly once.
- `??` binds loosest: `(x ?? "") == y`. An enum payload cannot be changed in place; take the value out
  (`std.mem.replace`), change it, put it back. A struct with `priv` fields needs a `new` outside its namespace.
- An enum of errors is matched by variant (`image.Error.Malformed`), a struct of one by `Failure { message, .. }`;
  `catch { f => .Err(f) }` keeps a whole one.
- Two `blood` commands on one store cancel each other; give a second one `--db DIR`.
  A compiler run takes 1 to 7 GB; `/tmp` may live in memory, so keep stores (`--db`) out of it. On the shared build machine `~/.local/blood/blood` is a queue in front of the
  compiler (a few at once): wait with a long timeout, never start a second run because the first is slow.
  `blood check` beside `blood test` can also refuse the test run as "superseded".
- One closure cannot be used inside two closure arguments of one call. `match try f(c) { .. }` needs
  parentheses: `match (try f(c)) { .. }`. A catch-all `catch` arm takes no guard. Ordinary functions take no
  labelled arguments. `xs.append_move(move ys)` joins two `Vec`s.
- A function that forks cannot take a closure that uses `http.Tls`; `?` is refused inside `scope` while a task lives.
- `assert v[1].field == [..]` on a `Vec` a closure changes hits a compiler error (`BorrowedDef`): clone the field first.
- `HttpStream` ignores the request's `with_max_response_bytes` (set `StreamConfig.max_body_bytes`). `Fs.stat` does not follow links: `Fs.resolve` first.
- The host thins or thickens letters by the nearest container with a `bg`, not by what is drawn under them. On a
  plate that is a sibling (`hit` under `face`) of the opposite brightness, give the stack around both the plate's
  `bg` too, or mid-grey words on it come out too thin to read.
- Links go out through `.OpenUrl` (`zlo.opening` lets only web pages and mail pass) and files through `.OpenFile`,
  which says when nothing opened them. A path another computer's engine names is not on this one: have the gateway
  hand the file over.
- A C function with a variable list of arguments (`fcntl`, `open`, `ioctl`, `printf`) must not be declared as an
  `extern service`: Apple silicon passes those arguments elsewhere, and the call reads rubbish without failing.
  Wrap it in C (`host/host_common.c`).
- An `extern service`'s symbols must link on every system: give each system a C file that answers them.
- A service cannot be provided inside an ordinary function, only at a root (`main`, a test) or carried in `needs`.
- `if x is .Some(mut y)` does not exist; a field's default must be a constant (`const A: bool = if std.os.macos() ..` is).
- Blood keeps packages under `XDG_CACHE_HOME` and objects under `BLOOD_CACHE_DIR`; set both to move its cache.
- `assets/shaders/orrery.metal` is made from `orrery.wgsl` and `prelude.wgsl`: after changing either run
  `dev/metal-shader` (needs naga 30); `check.sh` says when it was forgotten.
- A wash on the garden must let the sand through (`Wash.through`); `Wash.on` is for ground of one colour.
- An off-screen window on macOS reports no focus and no events: the loop counts it as the one in front, and asks for
  its first turn itself (`r.wake_now()`), or it waits two seconds.
- `dev/parity` works on macOS too (Pillow instead of ImageMagick; the Rune pictures at 2x in
  `~/.cache/zlo-blood-mac/ref/rune`). Run it after a change to the Mac host: it found lines of text that no test missed.
- What only macOS has goes through `zlo.host.Mac` (`host/mac.h`, one `.m` a subject, `mac_none.c` elsewhere) and the
  area `app/mac`. Its calls run on the window's thread, as an `Act.Mac`; what takes time comes back as an event
  (`zlo.mac.heard`). `dev/host-check` runs all of them without showing a window.
- macOS's own SVG drawer passes over `rect.bar`, `.bar.last`, `g > rect` and `!important` without a word: `host/pictures_mac.m`
  writes a style sheet into the elements first. A second parser there must be bounded by hand: macOS limits no process's memory.
- CoreText adds a font's leading to a line height that already has it. A wrapped text that is a little too tall is
  not to be given room; its paragraph style is to be told so (patch 0012).
- Replacing one of Apple's methods at run time does not keep macOS from asking its question: a check that must not ask
  leaves the call out of the program (`dev/speech-check`) or runs in `dev/apart`. The question is charged to the app
  the shell was started from. In a sandbox macOS makes no security-scoped bookmark.
- An engine started for a check gets its own `HOME` besides its own `ZLO_HOME`, or it reads the person's Keychain.
- A spring over a width that was just measured starts from the wrong one: spring the index and multiply.
- Scripts run under bash 3.2 and BSD tools on macOS: `sed -i.bak`, no `timeout`, no `sha256sum`.
- `ui`: `on_click`, `on_input`, `describe`, `decorative` and `heading` speak of the container just closed. `describe` on a text field replaces its text for the toolkit and
  scrambles fast typing. A one-shot timer declared again with
  the same name and deadline never fires. Negative `ui.Insets` do nothing. Transparent fills blend linearly: put
  opaque tints (`zlo.kit.tint`, `Wash.on`) under text. `with_value_mut` cannot forward a block parameter.
- `fail` is a keyword. `f(x) { ..` in the head of an `if` or `match` is read as a trailing closure: `let` first.
- A `fork` body is a call of a named function; it may borrow a bare `Mutex`, not a struct that holds one, nor an
  `Fd`. A linear value needs its `defer` before the first `?`. `priv fn T.method` is visible in its file only.
- `find`, `strip_prefix`, `split_once`, `pop`, `insert` and `remove` fail instead of answering an `Option`.
- `scroll_by` reads an infinite limit as 0: pass a large finite number. Name a text field through its label, never
  with `v.describe`. `if move x is .A(j)` moves `x` even when it does not match: use one `match move`.
- `c.base_url().clone()` stays a view; `.to_owned()`. A `Mutex` or `CancelSource` must be consumed
  (`defer std.sync.Mutex.into_inner(move m)`). A closure that takes a moved value is `{ move x => .. }`.
- `std.sys.argv_command` throws a program's output away: `zlo.startup.asking` keeps it. A program the app starts
  outlives it unless it is tied to its stdin (`desktop.follow`); a test that leaves one behind leaves it for good.
- `push_byte` traps on a byte that is not ASCII. A scroll box needs its own `max_h`.
- The toolkit answers an event by drawing only the containers around the handler. A handler that needs what its own body
  works out as it is drawn asks for the body first (`View.probe_whole`, patch 0037; `zlo.kit.look_under` for text). An
  uncaptured move reaches the handlers around the one under the pointer too, innermost first.
- `v.measure_text` of words the window never measured answers a guess (too wide) and asks for a redraw; an event gets four
  draws and then takes what it has. Ask for every width at once, never one after the other as a search does
  (`nearest` in `kit/prose.blood`: a press used to land words to the left).
- A page under
  the computer banner has another node path: `zlo.pages.place.of`. `??` on a borrowed `Option` gives a view.
- Run `./bootstrap.sh` after a merge that changes `patches/`, or linking fails.
- The window sleeps until something happens (Blood watches the wake pipe): state changed by the loop itself
  through `zlo.on` is drawn only after `r.invalidate(0)`, and what moves by itself needs a spring, a loop or a timer.
  The runner's clock is 0 until its first turn: `ui.WindowHost.now_ns()` at launch.
- Start a window move after about 3 pt of travel, or the window manager swallows the double click. Rounded clipping
  hides the corners from the pointer too. `on_input` Move and Leave reach the topmost control only.
- Pattern bindings cannot be `mut`: keep state in place with an `Idle` phase instead of an `Option<Run>`.
- Hover comes from the nearest interactive ancestor: a row whose hit button is a sibling needs an `on_click` itself.
  `clip_children` with a large radius cuts letters a few points inside the curve. The window blends in linear
  light: black at `a` over a picture is `1 - (1 - a)^2.2`. Do not edit files while `blood test` loads.
- Asking for a frame in `settle` also needs `r.wake_now()`: the runner sleeps after drawing. A press gives the
  keyboard to any `on_input` area, even one that hears no keys. A local variable hides a function of its name.
- Tests with a `TempDir` need a named helper inside `provide { std.sys.Host }`. `std.path.parent` fails instead of
  answering an `Option`. `--dev` builds are good enough for looking at screens. `dev/live` needs `XD_WM=1` for a
  clean quit.
- `inherit_hover` follows the nearest container that takes input: a row without its own lights up the whole list. A
  nested `on_input` that answers `.Pass` does not hand the event to the outer one: forward the wheel, and never
  wrap selectable text this way.
- Space arrives as `KeyIn.Space`, never as text. Keyboard focus moves one turn late: fast typing can reach the old
  control.
- The engine records what a result changed only if the profile's folder is a git repository with an identity.
- A `describe`d control shows its description as a tooltip: put press areas on their own undescribed layer. Give
  text in a row of even height an even `line`, or its descenders are cut at 1x. `x ?? y` on a borrowed field is a
  view: clone it. `xclip` answers any type asked for: ask for `TARGETS` first.
- **Several computers.** The app is at home on the computer it runs on (`zlo.computers.devices.home`); only a settings
  page visits another one. Nova is on the COO (`devices.nova_key`), and a conversation on a linked computer has `Talk.on`:
  hand its jobs to that one with `zlo.chat.hand`, a composer's with `zlo.compose.ask`, anything else with `s.run_at`.
  Contract: `docs/internal/reborn/contracts/device-roles.md`.
- A job about another computer must carry its own way to reach it (`zlo.computers.fleet.Machine`), never fall back
  to the client in use. The garden calls the computer in use by an empty key: a test of it needs
  `live.stand_in(s, "", ..)`.
- Tests that build a `State` need `provide { std.sys.Random.Fixed }`. Typing is testable off-screen with
  `ui.Scene.open`, `step_with` and `input_with(.Commit)`.
- `blood check FILE_tests.blood --all-errors` names every mistake in a test file in one go; `blood test` stops at the
  first of each test. There is no `panic` and `assert` takes no words: a helper that must have a value can end in
  `assert false; need(Option<T>.None)`.
- Defaults of parameters and fields are closed values: no tuples, no calls, no arithmetic with a constant.
- `T.method` cannot be added to a type of another package. A `type` alias needs a rule: write the type out.
- `std.sys.Command` has no stdin; `std.sys.spawn_stdin(cmd)` with `write_all` and `PipeChild.close` does.
- Every area's jobs and messages of the computer in use end when another one takes over (`zlo.crew.tied`, `tied` in
  `app/computers/focus.blood`). One that belongs to this machine (a desktop notification, a file of drafts) has to be
  named there, or a switch ends it without a word.
- What a handler asks with `s.later` counts from the moment it runs: the loop sets `s.now_ns` before each message. The
  closures given to `r.next` may use services, so a handler's facts can be read there.
- C sources of a package run in its `blood test` too. `clang -fsyntax-only` against stand-in headers finds slips in
  Objective-C on Linux, but proves nothing about Apple's.
- A stray `@derive` over a function is reported as a "derive cycle" somewhere in `std`. A list comprehension over a
  constant list of tuples can fail with an unrelated type (`expected zlo.State`): write the loop.
- Voice: `build/zlo --voice` offers its controls on Linux, `dev/live-voice` drives them with a scripted engine.
- There is no `use`: write the whole path. A tuple of slices of a local cannot be returned: bind each `.clone()` with
  a `let` first. A `Map` is walked with `for k in m.keys()`. The two arms of an `if` that hold array literals need
  a type on the `let`. `"""` must be followed by a line break.
- Within one layer everything of a kind is painted together: boxes, then triangles, then strokes, then text. A stroke
  that must go under a box is cut where the box lies (`Figure.path`); a wash over text needs `overlay: true` in its
  style. Text is clipped to the box it is painted in, also to the left: a sign without a width that lies before its pen (an accent) needs its box round it (`Sign.hangs`). A hairline between two whole points is twice as wide and pale.
- `opacity` is blended in linear light and for every child by itself: half of a pale ink is still a bright one. A
  control that takes no press is mixed with `zlo.kit.pale`.
- **Never `.Take` a wheel on a pane.** The wheel goes to the topmost `on_input` area under the pointer before any `v.scroll`,
  also when the list lies inside that area: a pane that takes it holds its own lists still. `.Pass` turns the list, and what
  is under the pane hears nothing all the same.
- An `on_input` area swallows the wheel of a list whose scrolling is a message (`zlo.kit.feed`): hand it on, as the
  blocks of an answer do (`zlo.rich.Wheel`).
- `Net.accept_nonblocking` refuses a Unix socket: poll it first. `s.run` does nothing in a scene (`s.fixture`).
- Motion is a look, not a call: `l.pop`, `l.wipe`, `l.listed`, `l.travel`, `l.fade`, `l.rise`, `l.glint` (`kit/motion.blood`)
  give a style its entrance, its exit and its numbers, and `zlo.kit.sinks` makes a plate give under the finger.
  Reduced motion turns all of them off in the toolkit. Take the numbers from the Rune app, never make them up.
- An entrance plays on the topmost new node only, and only when its parent was there before; `enter_always` lifts
  both, for a surface that comes with its layer. `v.spring` starts at rest on its first target, so it never animates
  an entrance. A row of a list that merely scrolled into view must not play one: ask `Feed.fresh`.
- `transition: .Curve(..)` also makes a node glide to a new place, as `animate` does: leave it out where the place
  must follow at once. A mark that moves between places is one node with the same `v.shared(tag)`
  (`Row.glides`), not a spring over measured positions.
- What fades out is a ghost of its boxes, text, pictures and strokes. A picture released in the same moment is gone at once.
- A name a node is only found by (`find_described`) is described with `ui.PASSED`, or a screen reader reads it out. A field an
  app paints says so with `v.describe_field`; a section's title is a `ui.HEADING`; a `Row` that is a tick or only lit by the
  keyboard says so in `told`. Listen to a new screen once: `dev/xdrive --reader .. -- heard`.
- Never start `build/zlo` by hand to try an option: whatever it does not know it passes over, and without `--scene`,
  `--drive` or a `ZLO_HOME` of its own it opens on the person's desktop with their data.
- Never paint a gradient of the ground's colour over a list's end: it is a dark patch on glass. `zlo.kit.soft` and
  `soft_feed` let the words themselves thin out.
- A blur of what lies under a box (`frost`) needs no overlay on Linux, and its fill is mixed as the eye sees (sRGB),
  where every other see-through colour is mixed in linear light: `zlo.kit.veil(on, to)` finds the veil for the rest.
- Names in a call exist only for the fields of a struct: `f(x, held: 1.0)` is refused. A parameter with a default
  goes before the closure, or the call cannot end in a block.
- `c_flags` of a package may point into `/usr/include` only. Whether an optional C library was really compiled in
  shows in `strings build/zlo`, not in the build's output.
- An overlay that blocks input (`overlay`, `blocks_input`) keeps the keys from everything under it, `on_input` areas
  too: a surface over the whole window binds its own with `v.key` inside itself.
- What the app makes of a layout (`settle`) is seen one frame late. Whatever depends on how a list fits its window,
  like the soft foot of one that follows its end, must not show that frame.
- A wake asked for in `settle` or `paint` needs a reason that ends: on Wayland every frame that was shown is a turn
  of its own, so one that is asked for on each turn never stops. Measure the rest on Wayland, with the window in
  front and in the first half minute after a touch (then `zlo.quiet` hides it); under Xvfb the window has no
  keyboard and nothing moves at all.
- A program copied out of `build/` finds no fonts and no shaders, and draws without them silently: set `ZLO_ASSETS`.
- Look things up offline: `blood map --sig 'std.text.*'`, `blood show --docs NAME`,
  `blood guide list`. Blood's own source, tests and packages at the pinned
  commit are the best examples: clone `https://github.com/anomalyco/blood` at
  `2d107f137191b2c89b36998034017627a48fbf34` outside this repository.

## A backend to try things on

Never test against the person's own ZLO (`~/.zlo`, port 3000). An isolated one
with a scripted model runs with the helpers in `~/.cache/zlo-ref/tools`
on the machine this was built on (`refback start 3`, `N=3 api GET /inbox`; use a number of
your own, and `refback stop 3` when done; 2 to 13 are taken), or with
`dev/second-backend` anywhere:

```sh
ZLO_HOME=~/.cache/zlo-ref/home0 ./build/zlo-probe 'do: shell {"command":"echo hi"} ;; say done'
```
