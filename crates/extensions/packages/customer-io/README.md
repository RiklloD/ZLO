# customer-io — Customer.io connector

Work with campaigns, segments and people in Customer.io. The tools are discovered from the vendor's own hosted MCP server
(`https://mcp.customer.io/mcp`); nothing of theirs is copied here. This is a **data-only package**.

- **Surfaces:** `[mcp]` hosted server (no static `[[tools]]`) + `[auth.customer_io]`
- **Vendor (credential authority):** `customer_io`
- **Sign-in:** OAuth with a client registered automatically (RFC 7591)
- **Embedded by:** `ironclaw_extension_support::packages::hosted_mcp`

How these connectors work and how to add one: `docs/internal/reborn/extension-runtime/hosted-connectors.md`.
Family model and the package rules: `crates/extensions/AGENTS.md`.
