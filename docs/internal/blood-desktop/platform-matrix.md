# Platforms

| | Linux x86-64, X11 | Linux x86-64, Wayland | Linux arm64 | macOS, Apple silicon |
|---|---|---|---|---|
| Builds | yes | yes (same program) | not tried | the window, https and Keychain parts, on `blood/app-macos` |
| Runs | yes, in Xvfb and off-screen on an Intel chip | yes, on a headless mutter | not tried | first window seen; the garden's shader needs its Metal version |
| Window drawn by the app (move, resize, buttons) | yes, with openbox | yes | | native title bar |
| https | yes, 14 cases and a stress run | same | not tried | by Network.framework, uncompared |
| Notifications, file dialogs, browser, terminal | yes, over D-Bus and the desktop's own programs | same | not tried | in work |
| Voice | controls in work; the engine is macOS's, as in the Rune app | same | same | in work |
| Installer | `install-linux.sh` | same | not tried | bundle in work |

Windows: Blood has a Windows host for its `ui`, but ZLO's desktop app has no Windows version, and none is
planned here.

A Linux build needs at run time: a Vulkan driver, fontconfig, freetype, harfbuzz, xkbcommon, wayland-client,
xcb, and OpenSSL 3 or 4. wgpu-native comes with the installed copy. The program needs the glibc of the system
it was built on, or a newer one: build on the oldest system it should run on.
