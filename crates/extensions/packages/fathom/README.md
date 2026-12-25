# fathom — Fathom connector

Search recordings, transcripts and summaries of your meetings in Fathom. The tools are discovered from the vendor's own hosted MCP server
(`https://api.fathom.ai/mcp`); nothing of theirs is copied here. This is a **data-only package**.

- **Surfaces:** `[mcp]` hosted server (no static `[[tools]]`) + `[auth.fathom]`
- **Vendor (credential authority):** `fathom`
- **Sign-in:** OAuth with a client registered automatically (RFC 7591)
- **Embedded by:** `ironclaw_extension_support::packages::hosted_mcp`

How these connectors work and how to add one: `docs/internal/reborn/extension-runtime/hosted-connectors.md`.
Family model and the package rules: `crates/extensions/AGENTS.md`.
