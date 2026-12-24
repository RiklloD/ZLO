# What stands in place of the Rust crates

| Rune app uses | Blood app uses | Note |
|---|---|---|
| `rune`, `rune-kit` (UI, Markdown, mermaid, math) | Blood's `ui` 0.0.19 (patched), `md`, and `zlo.kit` | Linux: X11 and Wayland over wgpu-native; macOS: Metal |
| `rune-knobs` (tuning panel) | see `inventory/settings.md` | |
| `rune-notify` | the system's own notification command or bus | |
| `rune-update` | see `inventory/inbox-and-frame.md` | |
| `reqwest` with `rustls` | Blood's `http` + `zlo.tls` | TLS is the operating system's library, not Blood's own, which calls itself unaudited |
| `eventsource-stream` | Blood's `http` SSE reader | Refuses lines above 1 MiB; the app then reads the timeline |
| `serde`, `serde_json` | `std.Json` derive | Fields that may be missing need a declared default |
| `ironclaw_product_contracts`, `ironclaw_host_api`, `ironclaw_extension_contracts` | wire types in `client/*.blood` | Ported by hand, checked by decoding real answers: a contract change no longer fails the build here |
| `ironclaw_config` | `client/connection.blood` | Same rules for finding the data folder; it only reads, and never migrates |
| `tokio`, `futures` | `std.tasks` on threads | 24 fixed workers, channels, cancel sources |
| `chrono`, `iana-time-zone` | `Stamp` (milliseconds), `std.time` | |
| `image`, `qrcode` | Blood's `image`; the system's librsvg with Cairo for SVG, libheif or libavif for AVIF and HEIC, loaded while it runs where they are there (macOS: AppKit and ImageIO), else Blood's `svg`; QR in `app/computers/` | Read in a process of their own |
| `accesskit_unix` | `a11y_linux.c` in Blood's host over the system's libdbus | Patch 0035 |
| `toml` | Blood's `toml` | Reads the gateway's `config.toml`, never writes it |
| `uuid`, `base64`, `dirs` | `std` | |

## Exceptions: native code

The app is Blood throughout. Native code outside Blood's own `ui` host is limited to what the language or its
library cannot do, and is written down here:

| What | Where | Why |
|---|---|---|
| TLS shim, C | `tls/tls_shim.c` | An audited TLS library is a hard requirement. Seven functions; it can only make verified connections |
| A pipe and `fcntl` | `host/host.blood` | Wakes the window from a worker |
| Reading somebody else's pictures, C and Objective-C | `host/pictures.c`, `pictures_linux.c`, `pictures_mac.m` | SVG, AVIF and HEIC by the system's libraries, in a bounded process ([security-review.md](security-review.md)) |
| The garden's shader in Metal | `patches/0011-ui-mac-shader-element.patch`, `assets/shaders/orrery.metal` | Generated from the Rune app's WGSL by `dev/metal-shader` with naga 30; naga is needed only to make it anew |
| Window on macOS, Objective-C | `host/host_mac.m`, `patches/0010-ui-mac-host.patch` | Traffic lights, menus, moving the window, the system's look; right clicks and text weight in Blood's host |
| Speech, Objective-C and C | `speech/speech_mac.m`, `queue.c`, `level.c` | Apple's recognizer, microphone, synthesizer and the push-to-talk key have no other interface. Fourteen functions; events go through a queue the window reads |
| Keychain, C | `client/keychain_mac.c` | Computers' tokens on macOS. Three operations on one service name |
| Window host changes, C | `patches/0001-ui-linux-host.patch` | Moving, resizing and naming a window that draws its own title bar |
| Screen readers on Linux, C | `patches/0035-ui-linux-screen-readers.patch` | The accessibility bus has no other interface than D-Bus |

Not used: the Rust client through FFI, hidden Rust processes, web views, Electron, Tauri.

## Build-time tools

clang and lld (Blood's linker step), the Blood compiler, and on Linux wgpu-native v29.0.1.1. All versions are
pinned in `bootstrap.sh`, with checksums for what it downloads.
