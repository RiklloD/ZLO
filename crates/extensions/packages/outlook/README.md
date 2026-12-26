# outlook — Outlook connector

Read, search, draft, send and answer mail in Outlook, and manage your calendar. Works with Outlook.com, Hotmail and Microsoft 365. Extension id: `outlook`. A **data-only package** whose tools are a
WASM guest over Microsoft Graph (`https://graph.microsoft.com/v1.0`).

- **Surfaces:** 11 tools + `[auth.microsoft]`
- **Vendor (credential authority):** `microsoft`, shared by `outlook`, `onedrive` and `microsoft-teams`: their recipes are the same but for `scopes`
- **Sign-in:** OAuth with the Entra app an operator adds under `[admin_configuration]`
- **Contents:** `manifest.toml`, `prompts/`, `schemas/`, `wasm/`, `wasm-src/`; embedded by `ironclaw_extension_support::packages::microsoft`
- **Guest:** `wasm-src/src/tools.rs` turns one call into Graph requests and has the tests (`cargo test` in `wasm-src/`); `graph.rs` is the same file in the three packages

Family model and the package rules: `crates/extensions/AGENTS.md`.
