# onedrive — OneDrive connector

Find, read, upload, share and organize files in OneDrive. Works with personal and Microsoft 365 accounts. Extension id: `onedrive`. A **data-only package** whose tools are a
WASM guest over Microsoft Graph (`https://graph.microsoft.com/v1.0`).

- **Surfaces:** 9 tools + `[auth.microsoft]`
- **Vendor (credential authority):** `microsoft`, shared by `outlook`, `onedrive` and `microsoft-teams`: their recipes are the same but for `scopes`
- **Sign-in:** OAuth with the Entra app an operator adds under `[admin_configuration]`
- **Contents:** `manifest.toml`, `prompts/`, `schemas/`, `wasm/`, `wasm-src/`; embedded by `ironclaw_extension_support::packages::microsoft`
- **Guest:** `wasm-src/src/tools.rs` turns one call into Graph requests and has the tests (`cargo test` in `wasm-src/`); `graph.rs` is the same file in the three packages

Family model and the package rules: `crates/extensions/AGENTS.md`.
