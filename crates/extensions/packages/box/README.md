# box — Box connector

Search, read and organize files and folders in Box, and ask about their content. The tools are discovered from the vendor's own hosted MCP server
(`https://mcp.box.com`); nothing of theirs is copied here. This is a **data-only package**.

- **Surfaces:** `[mcp]` hosted server (no static `[[tools]]`) + `[auth.box]`
- **Vendor (credential authority):** `box`
- **Sign-in:** OAuth with the client an operator adds under `[admin_configuration]`
- **Embedded by:** `ironclaw_extension_support::packages::hosted_mcp`

How these connectors work and how to add one: `docs/internal/reborn/extension-runtime/hosted-connectors.md`.
Family model and the package rules: `crates/extensions/AGENTS.md`.
