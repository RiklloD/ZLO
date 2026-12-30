# The gateway as the Blood app uses it

The desktop uses the product contracts and orchestrator routes through the
authenticated gateway on the computer running the thread.

## Thread files

Pasting or dropping files stages a draft on the sending device. Send uses
the thread's connection, including a linked computer's own client and
session channel in Mission Control. If it goes offline, a file reply stays
together in the draft. Local files on the engine's own computer go by path.

When the receiving session advertises `attachment_chunk_bytes` of 4194304,
the desktop sends regular files in raw 4 MiB parts. Small supported files
up to 2 KiB can travel inline. Older gateways keep the existing inline
budgets. No SSH login or shared drive is required.

Each part carries its own SHA-256. A repeated first part returns the next
verified offset for that upload. Retries keep the upload ID and require
the same source file, size and modification time. An interrupted upload
can resume while its temporary file remains. Starting an upload reclaims
staging entries older than 24 hours. The receiving filesystem must have
room for the remaining bytes plus 256 MiB on Unix. The count limit is
shared by inline uploads and completed transfers. Large files are made
available by path on that machine, outside the model's inline byte budget.

## Rules of every call

- **Where:** `IRONCLAW_DESKTOP_URL`, else the address in the data folder's `config.toml`, else
  `http://127.0.0.1:3000` (`client/connection.blood`, the same order as the Rune client).
- **Who:** `Authorization: Bearer`, from the variable `[webui] env_token_var` names or `webui-token`.
- **Limits:** connect 5 s; 30 s until an answer begins and between any two pieces of it, unless a call says otherwise, and none on the whole; 64 MiB per answer, unpacked.
- **Bytes:** calls ask for gzip. `/inbox` and `/mission/map` answer with an `ETag`; the app names it on the next read (`If-None-Match`) and keeps what it shows on a 304. A mark (`POST /inbox/{thread_id}`) answers with the list under the list's own tag. An engine without the tag is read whole each time.
- **429** is tried again up to 6 times, after `Retry-After` or a growing pause.
- **Actions** that must happen once carry a `client_action_id`.
- **Refusals with 200** (`{"ok": false, "error": code, "message": text}`) from the orchestrator's routes are
  failures with that code and text.
- **Unknown** enum values and fields from a newer gateway are kept apart or skipped, never an error.

## Streams

Server-sent events for the inbox, each open thread, Mission Control and the run inspector. After a break the
app asks again with growing pauses and `Last-Event-ID`, then reads the subject anew. A line above 1 MiB cannot
be read by Blood's reader; the app reads the timeline instead.

An open thread asks with `text=added`: a growing text comes whole once per connection and then as
`text_added` frames, "from byte N, these words". `thread_stream` puts the text together again, so nothing after it
knows. Words that do not fit are not shown; the app connects anew with `text=whole`. An older gateway knows
neither and sends whole texts.

## Differences from the Rune client

- `traces/account-login-link` and `traces/holds/{id}/authorize` refuse any body. The Rune client sends `{}`
  and gets 413; this one sends none.
- Wire types are written by hand here, where the Rune client shares the contract crates. They are checked by
  decoding real answers in the tests, not by the compiler.

## Addresses

<!-- routes: dev/routes --write -->
| Module | Addresses |
|---|---|
| `app_settings` | `/api/webchat/v2/app/settings/answer` |
| `auth` | `/api/reborn/product-auth/manual-token/submit`<br>`/api/webchat/v2/threads/{thread_id}/runs/{run_id}/gates/{gate_ref}/resolve` |
| `cli_update` | `/api/webchat/v2/cli-updates` |
| `computer_use` | `/api/webchat/v2/computer-use/plugin`<br>`/api/webchat/v2/computer-use/readiness`<br>`/api/webchat/v2/computer-use?viewer={viewer}`<br>`/api/webchat/v2/threads/{thread_id}/computer-use` |
| `config_sync_engine` | `/api/webchat/v2/operator/config-sync` |
| `connect` | `/api/reborn/product-auth/oauth/flow/{flow_id}/reconcile?invocation_id={invocation_id}`<br>`/api/webchat/v2/extensions/{id}/setup/oauth/start` |
| `environment_access` | `/.well-known/ironclaw/environment`<br>`/api/auth/devices`<br>`/api/auth/environment/label`<br>`/api/auth/pair`<br>`/api/auth/pair/tailnet`<br>`/api/auth/pairing-codes` |
| `history` | `/api/webchat/v2/history/search{mark}{query}`<br>`/api/webchat/v2/threads/{thread_id}/timeline?limit={limit}` |
| `inbox` | `/api/webchat/v2/inbox`<br>`/api/webchat/v2/inbox/{thread_id}`<br>`/api/webchat/v2/llm/task-models`<br>`/api/webchat/v2/session-imports`<br>`/api/webchat/v2/session-imports/projects`<br>`/api/webchat/v2/threads/{thread_id}/goal`<br>`/api/webchat/v2/threads?limit={FALLBACK_THREADS}` |
| `inbox_stream` | `/api/webchat/v2/inbox/events` |
| `inspector` | `/api/webchat/v2/operator/inspector/threads/{thread_id}/runs/{run_id}` |
| `key` | `/api/webchat/v2/keys`<br>`/api/webchat/v2/keys/import`<br>`/api/webchat/v2/keys/remove`<br>`/api/webchat/v2/memory/wiki`<br>`/api/webchat/v2/memory/wiki/init` |
| `memory` | `/api/webchat/v2/hooks`<br>`/api/webchat/v2/memory/documents`<br>`/api/webchat/v2/memory/documents/archive`<br>`/api/webchat/v2/memory/documents/content?path={path}`<br>`/api/webchat/v2/memory/search?q={query}&limit={limit}`<br>`/api/webchat/v2/memory/supermemory`<br>`/api/webchat/v2/memory/supermemory/documents/delete`<br>`/api/webchat/v2/memory/supermemory/documents?page={page}`<br>`/api/webchat/v2/memory/supermemory/memories/forget`<br>`/api/webchat/v2/memory/supermemory/search?q={query}` |
| `mission` | `/api/webchat/v2/mission/attention`<br>`/api/webchat/v2/mission/attention/mark`<br>`/api/webchat/v2/mission/keep`<br>`/api/webchat/v2/mission/ledger?{join}`<br>`/api/webchat/v2/mission/map`<br>`/api/webchat/v2/mission/nova/model`<br>`/api/webchat/v2/mission/nova/thread`<br>`/api/webchat/v2/mission/present`<br>`/api/webchat/v2/mission/projects/read`<br>`/api/webchat/v2/mission/projects/settle`<br>`/api/webchat/v2/mission/start` |
| `mission_stream` | `/api/webchat/v2/mission/events` |
| `operator` | `/api/webchat/v2/logs`<br>`/api/webchat/v2/operator/config`<br>`/api/webchat/v2/operator/config/{key}`<br>`/api/webchat/v2/operator/diagnostics`<br>`/api/webchat/v2/operator/extension-configuration`<br>`/api/webchat/v2/operator/extension-configuration/{group_id}`<br>`/api/webchat/v2/operator/logs`<br>`/api/webchat/v2/operator/service`<br>`/api/webchat/v2/operator/setup`<br>`/api/webchat/v2/operator/status` |
| `orchestration` | `/api/webchat/v2/tasks/{task_id}`<br>`/api/webchat/v2/tasks/{task_id}/cancel`<br>`/api/webchat/v2/threads/{thread_id}{rest}` |
| `orchestration_route` | `/api/webchat/v2/providers`<br>`/api/webchat/v2/providers/rescan` |
| `pages` | `/api/webchat/v2/automations/{id}`<br>`/api/webchat/v2/automations?run_limit=5&include_completed=true`<br>`/api/webchat/v2/channels/{channel}/notifications`<br>`/api/webchat/v2/fs/content?{query}`<br>`/api/webchat/v2/fs/list?{mount_query}`<br>`/api/webchat/v2/fs/mounts`<br>`/api/webchat/v2/fs/stat?{query}`<br>`/api/webchat/v2/notifications/read-all`<br>`/api/webchat/v2/notifications/{id}/archive`<br>`/api/webchat/v2/notifications/{id}/read`<br>`/api/webchat/v2/notifications?limit={limit}`<br>`/api/webchat/v2/outbound/notification-channels`<br>`/api/webchat/v2/outbound/targets`<br>`/api/webchat/v2/projects`<br>`/api/webchat/v2/projects/{id}`<br>`/api/webchat/v2/projects?limit=200`<br>`/api/webchat/v2/threads/{thread_id}/files` |
| `pairing` | `/api/webchat/v2/session` |
| `peer` | `/api/agent-requests`<br>`/api/peer-links`<br>`/api/peer/v1/resources` |
| `plugins` | `/api/webchat/v2/extensions/{extension_id}/consent`<br>`/api/webchat/v2/extensions/{extension_id}/settings`<br>`/api/webchat/v2/extensions/{extension_id}/settings/{setting_id}`<br>`/api/webchat/v2/plugin-ui/event`<br>`/api/webchat/v2/plugin-ui/render`<br>`/api/webchat/v2/plugin-ui/slots` |
| `profile` | `/api/webchat/v2/profiles`<br>`/api/webchat/v2/profiles/create/fresh`<br>`/api/webchat/v2/profiles/import/hermes`<br>`/api/webchat/v2/profiles/{profile_id}` |
| `repo_calls` | `/api/webchat/v2/threads/{thread_id}/git` |
| `schedules` | `/api/webchat/v2/schedules` |
| `settings` | `/api/webchat/v2/extensions`<br>`/api/webchat/v2/extensions/import`<br>`/api/webchat/v2/extensions/install`<br>`/api/webchat/v2/extensions/register-hosted-mcp`<br>`/api/webchat/v2/extensions/registry`<br>`/api/webchat/v2/extensions/{id}`<br>`/api/webchat/v2/llm/active`<br>`/api/webchat/v2/llm/codex/login`<br>`/api/webchat/v2/llm/list-models`<br>`/api/webchat/v2/llm/model-policy`<br>`/api/webchat/v2/llm/model-preference`<br>`/api/webchat/v2/llm/models`<br>`/api/webchat/v2/llm/providers`<br>`/api/webchat/v2/llm/providers/{id}/delete`<br>`/api/webchat/v2/llm/test-connection`<br>`/api/webchat/v2/settings/tools`<br>`/api/webchat/v2/settings/tools/{capability_id}`<br>`/api/webchat/v2/skills`<br>`/api/webchat/v2/skills/auto-activate-learned`<br>`/api/webchat/v2/skills/install`<br>`/api/webchat/v2/skills/search`<br>`/api/webchat/v2/skills/{name}`<br>`/api/webchat/v2/traces/account`<br>`/api/webchat/v2/traces/account-login-link`<br>`/api/webchat/v2/traces/credit`<br>`/api/webchat/v2/traces/holds/{submission_id}/authorize` |
| `skill_listing` | `/api/webchat/v2/skill-listing`<br>`/api/webchat/v2/skill-listing/{name}/pin` |
| `stream` | `/.well-known/ironclaw/environment` |
| `thread_move` | `/api/webchat/v2{path}` |
| `thread_stream` | `/api/webchat/v2/threads/{thread_id}/events?text={text}` |
| `threads` | `/api/webchat/v2/automations?run_limit=5&include_completed=true`<br>`/api/webchat/v2/channels/{channel}/messages`<br>`/api/webchat/v2/commands`<br>`/api/webchat/v2/session`<br>`/api/webchat/v2/threads`<br>`/api/webchat/v2/threads/{thread_id}`<br>`/api/webchat/v2/threads?limit={limit}` |
| `update` | `/api/operator/update` |
| `uploads` | `/api/webchat/v2/threads/{thread}/uploads/{id}/{offset}/{size}` |
| `usage` | `/api/webchat/v2/providers`<br>`/api/webchat/v2/threads/{thread_id}/context`<br>`/api/webchat/v2/threads/{thread_id}/route`<br>`/api/webchat/v2/threads/{thread_id}/telemetry`<br>`/api/webchat/v2/threads?limit=20`<br>`/api/webchat/v2/usage`<br>`/api/webchat/v2/usage/history?days={days}` |
<!-- end of routes -->

A module may append to an address (`/pause`, `/resume`, `?limit=`); the table shows what stands in the code.
