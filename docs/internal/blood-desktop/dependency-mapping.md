# What stands in place of the Rust crates

| Rune app uses | Blood app uses | Note |
|---|---|---|
| `rune` (UI toolkit) | Blood's `ui` 0.0.19, patched | Linux: X11 and Wayland, wgpu-native; macOS: Metal |
| `reqwest` + `rustls` | Blood's `http` + `zlo.tls` | TLS is the system's OpenSSL (Linux) or its counterpart on macOS, not Blood's own, which calls itself unaudited |
| `serde`, `serde_json` | `std.Json` derive | Fields that may be missing need a declared default |
| `tokio` | `std.tasks` on threads | 24 fixed workers, channels, cancel sources |
| `pulldown-cmark` | Blood's `md` | |
| `syntect` | `zlo.kit` code colours | |
| `resvg`, `image` | Blood's `svg`, `image` | |
| `toml` | Blood's `toml` | Reads the gateway's `config.toml`, never writes it |

## Exceptions: native code

The app is Blood throughout. Native code outside Blood's own `ui` host is limited to what the language or its
library cannot do, and is written down here:

| What | Where | Why |
|---|---|---|
| TLS shim, C | `tls/tls_shim.c` | An audited TLS library is a hard requirement. Six functions; it can only make verified connections |
| A pipe and `fcntl` | `host/host.blood` | Wakes the window from a worker |
| Window host changes, C | `patches/0001-ui-linux-host.patch` | Moving, resizing and naming a window that draws its own title bar |

Not used: the Rust client through FFI, hidden Rust processes, web views, Electron, Tauri.

## Build-time tools

clang and lld (Blood's linker step), the Blood compiler, and on Linux wgpu-native v29.0.1.1. All versions are
pinned in `bootstrap.sh`, with checksums for what it downloads.
