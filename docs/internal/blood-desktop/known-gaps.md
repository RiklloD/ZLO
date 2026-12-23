# Known gaps and differences

What is missing or different and known to be. Areas in work keep their own list in `inventory/`; this file
gathers what concerns the whole app.

## Blood and its toolkit

- **Blood is pre-alpha** (0.0.19, pinned). Its authors advise against production use.
- **No press shrink.** Rune shrinks a control a little while it is held down; Blood's `ui` cannot scale one
  element. Colour still answers the press.
- **Hover is a step, not a fade,** and a control with a gradient shows a flat fill while hovered.
- **No blur behind menus and no see-through window on Linux.** The frosted look is drawn solid.
- **Screen readers:** Blood's Linux host exposes little to them. macOS has more, untested so far.
- **Input methods** (typing Chinese, Japanese, Korean) on Linux: not tested.
- **Spell checking:** none.
- A streamed line above 1 MiB is not readable; the app reads the timeline instead.

## macOS

- Everything that needs a hand at the Mac is untried: dragging the title bar, the Dock, full screen, input
  methods, VoiceOver. The list is in [inventory/macos.md](inventory/macos.md).
- **An answer over https that ends with the connection** and is cut off reads as whole. The gateway sends none.
- **Signed ad hoc**, so macOS asks again after every build before the app reads a token from the Keychain.
- The window is never translucent.

## Deliberate differences from the Rune app

- Only the new interface (see [README.md](README.md)); "Open full thread" widens the right pane.
- A refused certificate is named instead of "isn't answering" ([security-review.md](security-review.md)).
- It installs under a name of its own, "ZLO (Blood)", until the user asks for the cutover.

## Not tested yet

- Wayland (built, not run), an open X11 window manager beside openbox, scaled displays, two monitors.
- arm64 Linux. A machine other than the one it was built on.
- A long day of real use: memory growth, thousands of messages in one thread.
