# Components

What the interface is made of, and where each piece lives in both apps. Rune paths are under
`tools/ironclaw_rune/app/src/`, Blood paths under `tools/ironclaw_blood/`. A screen's own parts are in the
feature tables; this page holds what screens share.

The rule in both apps: a screen never picks a size, a colour or a radius itself. It asks the design kit.

## Foundations

| Component | Rune | Blood | Notes |
|---|---|---|---|
| Colours, derived shades, contrast | `design/mod.rs`, rune-kit's palette | `kit/palette.blood` | same numbers, OKLab mixing written out; pinned by tests |
| Themes and accents | `design/themes.rs` | `kit/themes.blood` | same list |
| Type scale, font sizes, density | `design/styles.rs`, `pages/common/ts.rs` | `kit/look.blood` | Inter, JetBrains Mono and Cormorant from the Rune app's files |
| Plates: edges, highlights, shadows | rune-kit, `design/kit.rs` | `kit/plate.blood` | |
| Springs and durations | `design/motion.rs`, `design/tune.rs` | `kit/motion.blood`, `app/general/tune.blood` | what Blood cannot move yet: [known-gaps.md](known-gaps.md) |
| Icons | `icons.rs` (Lucide), `design/brands.rs` | `kit/glyphs.blood`, `assets/` | one icon font made from the same drawings by `assets/make_icons.py` |
| Wallpapers, paper grain | `design/wallpaper.rs`, `paint.rs`, `space.rs`, `paper.rs` | `app/general/wallpaper.blood`, `paint.blood`, `space.blood`, `paper.blood` | painted on workers |
| Battery saver, less motion | `design/battery.rs`, `look.rs` | `app/general/quiet.blood`, `desktop.blood` | |

## Controls

| Component | Rune | Blood |
|---|---|---|
| Button in its looks and sizes, icon button | rune-kit, `design/kit/compact.rs`, `glyphs.rs`, `pages/common/controls.rs` | `kit/button.blood`, `kit/plain.blood` |
| Switch, checkbox, radio, segments, select | rune-kit, `design/kit/segmented.rs` | `kit/controls.blood`, `kit/plain.blood` |
| Text field, secret field | rune-kit | `kit/controls.blood` (`field`), `kit/plain.blood` (`input`), `kit/secret.blood` |
| Editor: chips, preedit, undo, wrapping | rune's editor, `design/kit/editor.rs` | `kit/editor.blood` |
| Setting row, group, page heading, card, tag, notice | `pages/common.rs`, `pages/common/controls.rs` | `kit/setting.blood`, `kit/plain.blood`, `app/pages/common.blood` |
| Keycap, badge, chip, progress | `design/kit.rs` | `kit/button.blood`, `kit/controls.blood` |
| Spinners, pulsing dots, status dot, rolling numbers | `design/kit/loops.rs` | `kit/loops.blood`, `kit/rolling.blood` |

## What lies over the page

| Component | Rune | Blood |
|---|---|---|
| Popover, menu, list box, tooltip | rune-kit, `design/kit.rs` | `kit/overlay.blood`; the one open menu is `app/core/pop.blood` |
| Dialog, sheet, confirmation | rune-kit | `kit/overlay.blood`, `app/core/pop.blood` |
| Passing notices with a way back | rune-kit's toasts | `app/core/pop.blood` |
| Command menu | `workspace/command.rs` | `app/command/` |

## Text and content

| Component | Rune | Blood |
|---|---|---|
| Markdown, tables, code with colours | rune's markdown, `design/mod.rs` | `kit/document.blood`, `kit/prose.blood`, `kit/markdown.blood` |
| Selecting and finding text across blocks | rune's reader | `kit/reader.blood` |
| A long list with rows of any height, held at its end | rune's virtual list | `kit/feed.blood` |
| Difference of a file: side by side, inline, words | rune-kit's diff | `kit/diff.blood`, `kit/diff_view.blood` |
| Pictures by address, decoded off the main thread | rune's images | `app/images/images.blood` |

## The window and the frame

| Component | Rune | Blood |
|---|---|---|
| Window without a system frame, its buttons and edges | `workspace/shell.rs`, rune's Linux host | `host/`, `app/frame/` |
| Title bar: where the camera is, search, history | `mission/titlebar.rs` | `app/mission/titlebar.blood` |
| Settings bar and its search | `workspace/settings_nav.rs` | `app/nav/nav.blood` |
| Connecting and "isn't answering" | `workspace/connection.rs`, `shell.rs` | `app/link/`, `app/frame/away.blood` |
| Strip under the settings pages | `workspace/status.rs` | `app/frame/status.blood` |

## Mission Control

One Rust module is one Blood module of the same name, under `mission/` in both. The pieces several of them share:

| Component | Rune | Blood |
|---|---|---|
| The garden: camera, springs, bodies, shader | `mission/orrery/`, `orrery.wgsl` | `app/mission/orrery/`, the same shader file |
| Names riding on the bodies | `mission/names.rs` | `app/mission/names.blood` |
| Type scale, signal inks, smoked glass | `mission/optics.rs` | `app/mission/optics.blood` |
| The right pane and its pieces | `mission/pane.rs` | `app/mission/pane.blood` |
| The desk (left bar), its rows, tabs and foot | `mission/desk/parts.rs`, `tabs.rs`, `foot.rs` | `app/mission/desk/`, same names |
| The writing line and Nova's words | `mission/listen.rs`, `nova.rs` | `app/mission/listen.blood`, `nova.blood` |
| Question cards: asking, approving, signing in | `chat/cards.rs`, `mission/asking.rs`, `ask.rs` | `app/chat/cards.blood`, `app/mission/asking.blood`, `ask.blood` |
| Transcript, its rows and steps | `chat/flow.rs`, `rows.rs` | `app/chat/` |
| Composer with its pills and menus | `chat/composer.rs`, `menu.rs`, `model_picker.rs` | `app/compose/` |
