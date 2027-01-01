# Platforms

| | Linux x86-64, X11 | Linux x86-64, Wayland | Linux arm64 | macOS, Apple silicon | Windows x86-64 |
|---|---|---|---|---|---|
| Builds | yes | yes (same program) | not tried | yes, the whole app | yes, on a GitHub runner (Windows Server 2022) and cross-built on Linux |
| Runs | yes, in Xvfb and off-screen on an Intel chip | yes, on a headless mutter and in a headless GNOME Shell 51 of its own, on the Intel chip | not tried | yes, off-screen against a real gateway; the window was opened a few times | draws a scene off-screen on the runner; no person has used it yet |
| Window drawn by the app (move, resize, buttons) | yes, with openbox | yes | | native title bar, checked in a hidden window | the system's title bar; not tried by a person |
| https | yes, 16 cases and a stress run | same | not tried | yes, 16 cases and a stress run, by Network.framework | yes, 16 cases on the runner, by Schannel |
| Files dropped on the window, input methods (Hangul, by IBus) | yes | yes | not tried | dropped files yes; input methods by Blood's own host, not tried by a person | written, not tried |
| Gliding scroll, pinch | glides; a pinch needs XInput 2.4 and was not felt with a real touchpad | glides; the same for a pinch | not tried | glides by the system; a pinch, with made-up events | written, not tried |
| Frosted panes, soft ends of lists, words on a soft ground | yes | yes | not tried | yes | panes yes; no shadow under words, and the frost on the ground itself is a plain tint |
| Notifications, file dialogs, browser, terminal | yes, over D-Bus and the desktop's own programs | same | not tried | file dialogs, browser and terminal with stand-ins; notifications never shown | written, not tried |
| Voice | not offered, as in the Rune app (`--voice` shows the controls for development) | same | same | built and checked around the microphone; nobody has spoken to it | not offered |
| Installer | `install-linux.sh` | same | not tried | `bundle.sh`, `install_app.sh` | `install.ps1` in the repository root; `build-windows.ps1` builds the window |

## Windows

- **Building:** `build-windows.ps1 -Stage DIR`, run in Windows PowerShell 5.1. It needs git, LLVM 18 or newer (`clang.exe`,
  `lld-link.exe`) and the Visual Studio C++ build tools with a Windows SDK. `bootstrap.ps1` does what `bootstrap.sh` does
  elsewhere and reads the versions from it. `windows/stamp.ps1` writes what Blood's linker does not: the icon, the version and
  that the program has no console. `assets/make_ico.py` makes the icon.
- **Cross-building on Linux** shows that it compiles and links: `blood build zlo.main --target windows-x64 -o ZLO.exe`, with `INCLUDE`
  and `LIB` naming the SDK and C runtime that `cargo xwin` unpacks. Without Microsoft's files: `--emit ir` writes the program and its
  C sources with a `MANIFEST.txt` of their flags; clang compiles both for `x86_64-w64-windows-gnu` with mingw-w64's headers and
  mingw's gcc links them (`dwmapi` before `dcomp`, and `--defsym` for the two names of `/alternatename`).
- **In Wine** (11.23, 2027-01-01, Blood 0.0.29) that program draws every scene through Direct3D 12, opens its window, and closes when
  it is asked to. 23 of the 26 tests in Blood's `win_shell_tests.blood` pass there with our patches, and the same 23 without them.
  Wine sets letters less evenly than Windows, and what is in the window does not follow a new size; 0.0.23 is the same there.
- **At run time** `vcruntime140.dll` stands beside the program. It is written for Windows 10 and 11 and was only run on Server 2022.
  Where there is no graphics chip it asks for WARP, Windows' own software renderer.
- **https:** `dev/tls-check` runs in `.github/workflows/windows.yml`. Under Wine a server with TLS 1.3 only
  fails, and one with TLS 1.1 only is refused in other words. Wine 11.23 trusts the test's authority only from its own store
  (`CertAddEncodedCertificateToSystemStoreW` in `probe/anchor.c`, for that run alone).
- **The seams:** `host/*_win.c` behind `host/win.blood` and the same `Window` service, `tls/tls_win.h`, `client/keychain_win.c`
  (Credential Manager, `ZLO/<account>`) and `client/paths.blood` (a path has `/` inside the app and is turned at the edges).
- **Ending it from outside:** the named event `Local\zlo-stop-<pid>`, the one the backend listens to as well.
- **After an update** the running `ZLO.exe` has another name and a new file has its place. `app/updates/relaunch.blood` sees that by
  the file's number, starts the new one with `--after <pid>` and quits.

## Linux and macOS

A Linux build needs at run time: a Vulkan driver, fontconfig, freetype, harfbuzz, xkbcommon, wayland-client,
xcb, dbus-1 (when it was there at the build), and OpenSSL 3 or 4. wgpu-native is linked into the program, which needs the glibc of the system
it was built on, or a newer one: build on the oldest system it should run on.

The macOS build needs nothing beside the system, 15.0 or newer. Building it needs the Xcode command line tools;
`dev/tls-check` also needs OpenSSL's own `openssl` 3.4 or newer.
