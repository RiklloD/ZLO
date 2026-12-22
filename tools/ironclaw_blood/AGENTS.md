# ZLO desktop in Blood

This folder is ZLO's native desktop app written in Blood. It is a second
implementation of the Rune app in `../ironclaw_rune`, which stays in place as
the reference: behaviour, wording and look come from there. When the two
differ, the Rune app is right unless `docs/internal/blood-desktop/known-gaps.md`
says otherwise.

Read first: this file, then `docs/internal/blood-desktop/README.md` at the
repository root, then the Rust file you are porting, whole.

## Packages

| Folder | Package | Holds | May use |
|---|---|---|---|
| `client/` | `zlo.client` | The gateway client: discovery, calls, event streams, wire types, the transcript reducer. Nothing about windows. | `http`, `toml`, `std` |
| `kit/` | `zlo.kit` | The design system: palette, type, icons, controls, rich text, Markdown. Nothing about ZLO's data. | `ui` |
| `host/` | `zlo.host` | The few native calls ZLO makes itself (FFI). | `ui` |
| `app/` | `zlo` | State, messages, screens, the window and the job crew. | all of the above |
| `gallery/` | `zlo.gallery` | Every control in one window, to check by eye (`--snap OUT.png`, `--page text`). | `zlo.kit` |
| `probe/` | `zlo.probe` | A command-line check of the client against a running gateway. | `zlo.client` |
| `vendor/` | (made by `bootstrap.sh`, git-ignored) | Blood's `ui` with `patches/` applied. Never edit it: change the patch. | |

## Commands

```sh
./bootstrap.sh                         # vendor/ for the pinned compiler (--install installs that too)
export PATH="$HOME/.local/blood:$PATH"
blood test client -k "words in names"  # a package's tests, or a file's
blood check && blood lint              # before a commit
blood build zlo.main -o build/zlo      # about five seconds
```

One syntax error or unknown name anywhere in the workspace stops every command
for the whole workspace, so keep the tree loading at all times. Never run
`blood pkg update`; versions are pinned on purpose.

## Rules

1. Port what the Rust does, not what its file name suggests. Read the module,
   its callers and its tests. Port the tests that pin behaviour, with their names.
2. Keep the words a person reads identical, to the letter.
3. No stubs. A function that does nothing yet does not get a button.
4. No mock data outside `*_tests.blood` and `app/scenes/` (fixtures for headless pictures).
5. A failure a person can act on is a `zlo.client.Failure` with its words; never
   drop one silently. `blood lint` flags catch-alls that do.
6. Secrets (tokens, keys, pairing codes) have no `Show` and are never logged.
7. Files stay under about 800 lines; split by capability.
8. Comments say what the code cannot: why, a constraint, a source.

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

Unknown object keys are skipped, as serde does.

## App conventions

- One `State`, one `Msg`, one `Job` (`app/`): `draw(s, v)` declares the window
  from the state, `on(mut s, msg, cmds)` is the only place that changes it, and
  whatever takes time is a `Job` value pushed onto `s.jobs`. A worker runs it and
  answers with a `Msg`.
- An answer may arrive after the person moved on: every answer carries what it
  was asked for (thread id, generation), and `on` compares before it writes.
- Workers may use only thread-safe services: `Wire` and `std.sys.Fs`. Reading
  the environment (`std.sys.Env`) is not one; do it at startup.
- Nothing wakes the app on a standing timer. Ask for one wake at the next deadline.

## Blood, as it really behaves (0.0.19)

- `let` is mutable; there is no `let mut`. Parameters are read-only borrows
  unless `mut` or `move`; the call site repeats `mut x` or `move x`.
- `str` owns, a slice `s[a..b]` or a returned borrow is a view: `.clone()` makes
  it owned. "view_escapes" nearly always means a missing `.clone()`. There is no
  `.to_owned()` on `str`.
- No `+` on text: interpolate `"$a ${b.c}"`. A literal dollar is `r"$"`.
- No `as`: `x.to_u64()`, `.to_f32()`, `.to_i64()`. Arithmetic traps on overflow;
  use `.saturating_sub(..)`, `.wrapping_add(..)`.
- Closures cannot be stored or returned, only passed. Behaviour that waits is an
  enum value, not a callback.
- `match` must cover everything. `x is .A | .B` tests; `let .Some(v) = o else { return }`
  unwraps; `o ?? fallback`; `f() catch { E { .. } => .. }`; `f()?`.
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
- Look things up offline: `blood map --sig 'std.text.*'`, `blood show --docs NAME`,
  `blood guide list`. Blood's own source, tests and packages at the pinned
  commit are the best examples: clone `https://github.com/anomalyco/blood` at
  `2d107f137191b2c89b36998034017627a48fbf34` outside this repository.

## A backend to try things on

Never test against the person's own ZLO (`~/.zlo`, port 3000). An isolated one
with a scripted model runs with the helpers in `~/.cache/zlo-ref/tools`
on the machine this was built on (`refback start`, `api GET /inbox`), or with
`../ironclaw_rune/dev/second-backend.sh` anywhere:

```sh
ZLO_HOME=~/.cache/zlo-ref/home0 ./build/zlo-probe 'do: shell {"command":"echo hi"} ;; say done'
```
