# The gateway as the Blood app uses it

The gateway is unchanged: the app speaks the same contracts as the Rune app
(`crates/contracts/ironclaw_product_contracts`, `ironclaw_host_api`, `ironclaw_extension_contracts`, and the
orchestrator's routes). No route, field or behaviour was added for it.

## Rules of every call

- **Where:** `IRONCLAW_DESKTOP_URL`, else the address in the data folder's `config.toml`, else
  `http://127.0.0.1:3000` (`client/connection.blood`, the same order as the Rune client).
- **Who:** `Authorization: Bearer`, from the variable `[webui] env_token_var` names or `webui-token`.
- **Limits:** connect 5 s, answer 30 s unless a call says otherwise, 64 MiB per answer.
- **429** is tried again up to 6 times, after `Retry-After` or a growing pause.
- **Actions** that must happen once carry a `client_action_id`.
- **Refusals with 200** (`{"ok": false, "error": code, "message": text}`) from the orchestrator's routes are
  failures with that code and text.
- **Unknown** enum values and fields from a newer gateway are kept apart or skipped, never an error.

## Streams

Server-sent events for the inbox, each open thread, Mission Control and the run inspector. After a break the
app asks again with growing pauses and `Last-Event-ID`, then reads the subject anew. A line above 1 MiB cannot
be read by Blood's reader; the app reads the timeline instead.

## Differences from the Rune client

- `traces/account-login-link` and `traces/holds/{id}/authorize` refuse any body. The Rune client sends `{}`
  and gets 413; this one sends none.
- Wire types are written by hand here, where the Rune client shares the contract crates. They are checked by
  decoding real answers in the tests, not by the compiler.

## Addresses

<!-- routes: dev/routes --write -->
<!-- end of routes -->

A module may append to an address (`/pause`, `/resume`, `?limit=`); the table shows what stands in the code.
