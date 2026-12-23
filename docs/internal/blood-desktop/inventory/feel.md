# Inventory: how it feels

What moves, gives, glides and shines in the Rune app, and where the Blood app has it. The figures are Rune's,
read from its source (`app/src/design/tune.rs`, `motion.rs`, `look.rs`, and the toolkit at the revision in
`tools/ironclaw_rune/Cargo.toml`); none is made up. Where Blood's toolkit lacked something it got a patch, one
purpose each, whose header says what it does, what it costs and what macOS needs for the same
(`tools/ironclaw_blood/patches/0005` to `0009`).

Paths: Rune under `tools/ironclaw_rune/app/src/`, Blood under `tools/ironclaw_blood/`. "X11" means the running app
in an X server of its own, filmed; "Wayland" the running app in a headless GNOME Shell 51 of its own, on the
Intel chip, both on 2026-12-23 against an isolated engine.

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| FEEL-01 | A plate gives while it is held: a control to 0.97, a row or card to 0.985, the jump pill 0.96, round buttons 0.94; down at once, up on a spring | `design/motion.rs` (`press`, `press_card`), about 200 sites | `Style.press_scale` | patch 0005; `kit/motion.blood` (`sinks`), `kit/button.blood`, the controls | PARITY_VERIFIED | `scale_tests` (patch), `motion_tests` | X11: the plate draws in 2 points a side and springs back | Linux; macOS by the same code, not run | It takes presses in its full size, as Rune's does |
| FEEL-02 | Hover, press and picked colours fade over 0.11 s; a gradient keeps its gradient | `design/motion.rs` (`hover`) | `Style.state_fade`, `hover_wash` | patch 0006; `kit/button.blood` | PARITY_VERIFIED | `state_fade_tests` (patch) | X11: a row takes its colour in 0.10 to 0.12 s | same | |
| FEEL-03 | One wash glides to the picked row or tab: navigation, command menu, desk tabs, segments | `kit` `RowPill`, `tab_slide` | `View.shared` | `Row.glides`, `kit/controls.blood`, `desk/tabs.blood` | PARITY_VERIFIED | | X11: the command menu's wash from row to row, a segment's from choice to choice | same | A list that scrolls under the wash shows it jump with its row |
| FEEL-04 | Frosted menus, dialogs and the command menu | `design/look.rs` | `Style.frost` | patch 0007; `kit/plate.blood`, `Palette.frost` | PARITY_VERIFIED | `frost_tests` (patch) | pictures of the menus; Wayland | Linux; macOS blurs overlays by itself | |
| FEEL-05 | Glass panes over the garden: sheet, history, reader, keys, drawer; plain with "Frosted menus" off | `mission/pane.rs`, `optics.rs` | FEEL-04 on the ground layer | `mission/optics.blood` (`glass`, `edge`) | PARITY_VERIFIED | | `mission-look`, `-keys`, `-broken`, `-work` side by side; Wayland | Linux; plain on macOS, whose toolkit blurs overlays only | Linux has no switch for less transparency that a program could ask |
| FEEL-06 | The picture viewer over a blurred window; Escape, the arrows and Space reach it | `chat/viewer.rs` | FEEL-04 | `mission/pictures.blood` | PARITY_VERIFIED | `pane_tests` (keys) | X11, `mission-look` | same | Only the picture in a result grows out of its place and goes back there (0.36 s); one opened by its name fades |
| FEEL-07 | A soft ground under the garden's names and the title bar's words | `mission/names.rs`, `titlebar.rs` | `Style.text_shadow`, `text_halo` | patch 0008 (text shadow); `mission/names.blood`, `titlebar.blood` | PARITY_VERIFIED | `text_shadow_tests` (patch) | every garden scene | Linux | None on macOS (the patch says what it needs) |
| FEEL-08 | Menus, popovers, dialogs and toasts grow from where they opened (0.22 s, from 0.97) and leave in three fifths of it | `design/motion.rs` (`pop`) | `Style.enter_scale`, `exit` | patch 0005; `Look.pop`, `kit/overlay.blood`, `core/pop.blood`, `command/view.blood` | PARITY_VERIFIED | `scale_tests` (patch), `motion_tests` | X11 | same | A picture or a drawn line inside fades at once, not with its surface |
| FEEL-09 | Lines, banners, errors and folds are wiped open, and shut again faster | `design/motion.rs` (`reveal`) | `Style.enter_wipe` | patch 0005; `Look.wipe`, on every page | PARITY_VERIFIED | `motion_tests` | X11 | same | What stands under it moves at once |
| FEEL-10 | Panes and sheets travel in and out: the right pane over the window's edge, keys and drawer by 24 points | `mission/pane.rs`, `keys.rs`, `drawer.rs` | `Style.enter_dx`, `exit_solid` | patch 0005; `mission/pane.blood`, `Look.travel` | PARITY_VERIFIED | `motion_tests` | X11, Wayland | same | |
| FEEL-11 | Nova's question, answers and offers come one after the other, 0.05 s apart | `mission/nova.rs` (`rise`) | `Style.enter_delay` | `mission/nova.blood` (`rise`), `asking.blood`, `rest.blood`, `round.blood` | PARITY_VERIFIED | | X11: from one question to the next | same | |
| FEEL-12 | New words of an answer fade in (0.36 s), and nothing already read does | `rune-kit` streaming markdown | | `kit/prose.blood` (`fresh_words`), `DocLook.live` | PARITY_VERIFIED | `document_tests` | X11: an answer written slowly, word by word | same | Words of the last two blocks only; a formula comes whole |
| FEEL-13 | New rows of a conversation rise 4 to 8 points; a row that was only scrolled to does not | `chat/flow.rs` (`rise`) | `Feed.fresh` | `kit/feed.blood`, `chat/transcript.blood`, `mission/talk.blood` | TESTED | `motion_tests` (which rows arrive) | X11 | same | The rows after a sent message do not wait for it to land |
| FEEL-14 | Cards and rows glide to their new place, and a card that goes is wiped shut | `kit` lists, `ROW_RESORT` | FLIP of the toolkit | `Look.listed`, `pages/common.blood`, `desk/parts.blood` | PARITY_VERIFIED | `motion_tests` | X11: the agents' column as work starts and ends | same | |
| FEEL-15 | Figures roll to their new value | `rune_kit::RollingText` | | `kit/rolling.blood` | PARITY_VERIFIED | | X11: the count of changed tools, digit by digit | same | Digits only: a model's changed name is swapped |
| FEEL-16 | The ends of a scrolling part fade where more is hidden, on any ground | `scroll_edge_fade` | `Style.scroll_fade` | patch 0008 (scroll fade); `zlo.kit.soft`, `soft_feed`: panes and history 28, conversation 24, Nova's talk 56, menus and models 16, first day 28 | PARITY_VERIFIED | `ends_tests` (patch), by pixels | Wayland | Linux; hard ends on macOS (the patch says what it needs) | Not sideways: a wide table or code block ends hard. The foot of a list that follows its end stays whole, or a growing answer would flicker there |
| FEEL-17 | Two fingers coast on after they lift; a wheel's notch eases over 0.2 s; nothing of it with less motion | the toolkit's `scroll/momentum` | host events | patch 0009 (gestures); `core/loop.blood` | PARITY_VERIFIED | `hand_linux_test` (patch) | Wayland: a notch goes 8, 45, 79, 106, 119, 120 points in 36 ms steps, a flick coasts 2.3 s; X11: a notch over 0.23 s | Linux; the system's own on macOS | No rubber band past the ends |
| FEEL-18 | Pinch over the garden and in the viewer | `mission/stage.rs`, `pictures.rs` | `Input.Pinch` | patch 0009 (gestures); `mission/stage.blood`, `pictures.blood`; macOS: `app/mac/hands.blood` | TESTED | `offer_tests` (patch), `stage_tests`, `hands_tests` | none on Linux: nothing here can feign a touchpad's pinch | X11 with XInput 2.4, Wayland; macOS, see MAC-28 | Not felt with a real hand |
| FEEL-19 | Files dropped on the full conversation are attached, in order; it is washed in the accent while they are held | `chat/composer.rs` | `Input.Files` | patch 0009 (gestures); `mission/sheet.blood`, `compose/files.blood` | PARITY_VERIFIED | `files_tests`, `offer_tests` (patch) | X11 and Wayland, from a GTK program: two files, one with a space in its name | Linux; macOS, see MAC-28 | Files only: no text, no picture without a file |
| FEEL-20 | Chinese, Japanese and Korean are typed: the text being composed is underlined at the caret, the candidates stand under it | Rune's toolkit | IBus or Fcitx, `text-input-v3` | patch 0009 (input methods); `kit/editor.blood` | PARITY_VERIFIED | `typing_tests`, `hand_linux_test` (patch) | X11 and Wayland with IBus' Hangul: composed, taken back a letter at a time, finished, switched to Latin | Linux; macOS has its own | Fcitx speaks the same and was not run. The candidates' window was not looked at |
| FEEL-21 | Letters of other scripts show | Rune's toolkit | Fontconfig | patch 0009 (letter fallback) | TESTED | `faces_linux_test` (patch) | Hangul on X11 and Wayland | Linux; macOS has its own | Arabic and Indic letters stand apart instead of joining; no colour emoji |
| FEEL-22 | A window at rest shows its last frame at once | | | patch 0009 (Wayland mailbox) | TESTED | | Wayland: a typed letter is presented after 5 ms and shown with the next refresh; before, only when something else moved | Wayland | |
| FEEL-23 | "Reduce motion", a window in the back or left alone: nothing moves by itself, nothing glides | `design/motion.rs` | | `core/state.blood` (`look_now`), `core/loop.blood` | PARITY_VERIFIED | toolkit's own | Wayland, with the desktop's animations off and in a window without the keyboard | Linux | |

## What it costs

See [performance.md](../performance.md): frame times and the cost at rest, before and after.

## Left out

- **Colours that change with the theme** cross over in Rune; here a new theme is there at once.
- **A rubber band** past the ends of a list. The toolkit has one for touch; on Linux it would need the end of a
  gesture told apart from a pause.
- **Ghosts of pictures and drawn lines.** A surface that leaves takes its boxes and words with it; the toolkit keeps
  no copy of its pictures and strokes. A deeper change than these patches.
- **The model's name rolling** letter by letter in its pill.
