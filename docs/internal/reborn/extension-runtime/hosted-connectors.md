# Hosted connectors

Most of the catalog is connectors that are a vendor's own hosted MCP server and
nothing else: `linear`, `granola`, `stripe`, `hex` and some seventy more. Each is
one `manifest.toml`. The tools come from the server once a person has signed in;
nothing of the vendor's is copied here.

## What one press does

1. The app installs the package (`POST /extensions/install`), reads what it
   needs (`/setup`) and begins the sign-in (`/setup/oauth/start`).
2. The auth engine finds the vendor's login server from the MCP server's own
   metadata (RFC 9728, then RFC 8414 or OpenID discovery), registers ZLO there
   (RFC 7591) unless it has before, and answers with the consent page's address.
   The endpoints in a manifest are placeholders for this kind of vendor.
3. The browser opens it. The vendor sends the browser back to the engine, which
   exchanges the code, stores the tokens and discovers the tools.
4. The app asks the flow's status until it is done
   (`tools/ironclaw_blood/app/plugins/connect.blood`).

No client id, no secret and no review by the vendor are involved.

## Adding one

1. Make `crates/extensions/packages/<id>/manifest.toml` after a neighbour
   (`linear/` is the plain case) and a `README.md`.
2. Add its row to `hosted_connectors!` in
   `crates/extensions/ironclaw_extension_support/src/packages/hosted_mcp.rs`.
3. `python3 scripts/check-hosted-connectors.py <id>` says whether the manifest
   fits the server. Then connect it once: some servers advertise registration
   and refuse it (below).
4. A logo is an SVG in `tools/ironclaw_blood/assets/logos/brand-<id>.svg`, a run
   of `assets/make_icons.py`, and a row in `app/plugins/brands.blood`. Without
   one the plugin shows its letter.

| Manifest field | When |
|---|---|
| `category` | Always: the shelf of the catalog |
| `[mcp].oauth_resource` | The server's metadata names another `resource` than `server`, be it by a closing slash. Compared exactly: the token is bound to it |
| `[mcp].oauth_resource_metadata` | The metadata lies at neither well-known address |
| `[auth.<vendor>].scopes` | What the resource's `scopes_supported` lists, and `offline_access` where the login server knows it: without it many issue no refresh token. Leave out what no tool should do (`ramp` asks only to read) |
| `[[mcp.credentials]].scopes` | Never: the server enforces what the person granted, per tool |

## Servers that register no clients

`hubspot`, `asana` and `box` want an app registered by hand, once for an
installation. Their manifests carry `client_credentials` and
`[admin_configuration]`, and `localhost_callback = true`: on a loopback host the
callback is then `http://localhost:<port>/…`, which is the only cleartext address
such registrations take. The app shows the form and the address where the plugin
is listed. The Microsoft packages (`outlook`, `onedrive`, `microsoft-teams`)
work the same way, over Microsoft Graph instead of MCP.

A server that registers nobody but reads OAuth Client ID Metadata Documents is
given `https://<host>/api/reborn/product-auth/oauth/<vendor>/client-metadata.json`,
which the gateway serves. That needs an address the vendor can reach, so it works
for a hosted ZLO and not for one on a laptop.

## What real servers do (measured 2026-12-24)

- Several take only confidential clients, so the engine registers with the first
  method the server lists and uses the method the registration answered with.
- Some refuse `http://127.0.0.1` as a callback and take `http://localhost`
  (Calendly), or have a firewall that refuses the literal address (Typeform).
  Registered clients therefore always use `localhost`.
- Coda refuses a request whose `User-Agent` is not `name/version`.
- The registration endpoint is often on a sibling host (`api.` beside `auth.`).
  The engine takes one of the same site, never of another.
- Not in the catalog, because they take pre-approved partners only: Figma,
  Dropbox, Gamma. Not in it either, because they read metadata documents only:
  Zendesk, Xero, PagerDuty, Dovetail.
