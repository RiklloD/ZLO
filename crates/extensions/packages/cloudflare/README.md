# cloudflare — Cloudflare connector

Inspect and manage Workers, DNS, storage and the rest of your Cloudflare account. The tools are discovered from the vendor's own hosted MCP server
(`https://mcp.cloudflare.com/mcp`); nothing of theirs is copied here. This is a **data-only package**.

- **Surfaces:** `[mcp]` hosted server (no static `[[tools]]`) + `[auth.cloudflare]`
- **Vendor (credential authority):** `cloudflare`
- **Sign-in:** OAuth with a client registered automatically (RFC 7591)
- **Embedded by:** `ironclaw_extension_support::packages::hosted_mcp`

How these connectors work and how to add one: `docs/internal/reborn/extension-runtime/hosted-connectors.md`.
Family model and the package rules: `crates/extensions/AGENTS.md`.
