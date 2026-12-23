# Platforms

| | Linux x86-64, X11 | Linux x86-64, Wayland | Linux arm64 | macOS, Apple silicon |
|---|---|---|---|---|
| Builds | yes | yes (same program) | not tried | in work |
| Runs | yes, in Xvfb with software Vulkan | not tried | not tried | in work |
| Window drawn by the app (move, resize, buttons) | built, being tested | built, being tested | | native title bar |
| https | yes, 14 cases | same | not tried | in work |
| Installer | `install-linux.sh` | same | not tried | bundle in work |

Windows: Blood has a Windows host for its `ui`, but ZLO's desktop app has no Windows version, and none is
planned here.

A Linux build needs at run time: a Vulkan driver, fontconfig, freetype, harfbuzz, xkbcommon, wayland-client,
xcb, and OpenSSL 3 or 4. wgpu-native comes with the installed copy. The program needs the glibc of the system
it was built on, or a newer one: build on the oldest system it should run on.
