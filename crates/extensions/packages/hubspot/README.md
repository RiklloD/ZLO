# hubspot — HubSpot connector

Search and update contacts, companies, deals and tickets in HubSpot. The tools are discovered from the vendor's own hosted MCP server
(`https://mcp.hubspot.com`); nothing of theirs is copied here. This is a **data-only package**.

- **Surfaces:** `[mcp]` hosted server (no static `[[tools]]`) + `[auth.hubspot]`
- **Vendor (credential authority):** `hubspot`
- **Sign-in:** OAuth with the client an operator adds under `[admin_configuration]`
- **Embedded by:** `ironclaw_extension_support::packages::hosted_mcp`

How these connectors work and how to add one: `docs/internal/reborn/extension-runtime/hosted-connectors.md`.
Family model and the package rules: `crates/extensions/AGENTS.md`.
