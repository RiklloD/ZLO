# Platforms

| | Linux x86-64, X11 | Linux x86-64, Wayland | Linux arm64 | macOS, Apple silicon |
|---|---|---|---|---|
| Builds | yes | yes (same program) | not tried | yes, the whole app |
| Runs | yes, in Xvfb and off-screen on an Intel chip | yes, on a headless mutter and in a headless GNOME Shell 51 of its own, on the Intel chip | not tried | yes, off-screen against a real gateway; the window was opened a few times |
| Window drawn by the app (move, resize, buttons) | yes, with openbox | yes | | native title bar, checked in a hidden window |
| https | yes, 16 cases and a stress run | same | not tried | yes, 16 cases and a stress run, by Network.framework |
| Files dropped on the window, input methods (Hangul, by IBus) | yes | yes | not tried | dropped files yes; input methods by Blood's own host, not tried |
| Gliding scroll, pinch | glides; a pinch needs XInput 2.4 and was not felt with a real touchpad | glides; the same for a pinch | not tried | glides by the system; a pinch, with made-up events |
| Frosted panes, soft ends of lists, words on a soft ground | yes | yes | not tried | only the frosted menus; each patch says what is missing |
| Notifications, file dialogs, browser, terminal | yes, over D-Bus and the desktop's own programs | same | not tried | file dialogs, browser and terminal with stand-ins; notifications never shown |
| Voice | not offered, as in the Rune app (`--voice` shows the controls for development) | same | same | built and checked around the microphone; nobody has spoken to it |
| Installer | `install-linux.sh` | same | not tried | `bundle-macos.sh` |

Windows: Blood has a Windows host for its `ui`, but ZLO's desktop app has no Windows version, and none is
planned here.

A Linux build needs at run time: a Vulkan driver, fontconfig, freetype, harfbuzz, xkbcommon, wayland-client,
xcb, dbus-1 (when it was there at the build), and OpenSSL 3 or 4. wgpu-native comes with the installed copy. The program needs the glibc of the system
it was built on, or a newer one: build on the oldest system it should run on.

The macOS build needs nothing beside the system, 15.0 or newer. Building it needs the Xcode command line tools;
`dev/tls-check` also needs OpenSSL's own `openssl` 3.4 or newer.
