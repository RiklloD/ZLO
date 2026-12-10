# ZLO secret card: t3code parity

Status: built 2026-12-10 (steps 1-5). Scenes: `chat-secret`, `chat-secret-fields`.

Date: 2026-12-10. Source: t3code screenshot (@maria_rcks, 2026-12-06) of an
agent stopping to ask for a Google Colab OAuth code.

## What t3code shows

In the transcript, at the point where the agent stopped:

1. A timeline row: `T3  Asking for a secret`.
2. A card directly below it:
   - Header: amber **key** icon, the label ("Google Colab OAuth code (Sub 1)"),
     and on the right a muted chip with a shield: **"Private file, 24 hours"**
     (the delivery mode).
   - An inset, darker panel with the reason text. The setup URL is shown inline
     at the end as a link with only its host (`accounts.google.com ↗`).
   - One row: a masked input with the placeholder ("4/0A...") and an **eye**
     toggle, a **Save securely** button with a `↵` keycap, and a text-style
     **Decline**.
3. The run is blocked until the person answers, declines or the request times out.

## What ZLO already has

The backend is done and matches t3code's semantics:

- Tool `t3_request_secret` (`crates/domains/ironclaw_orchestrator/src/tools.rs:164`),
  with label, reason, url, placeholder, delivery `secretRef|file`, value and timeout.
- Durable `orch_agent_requests` rows, vault/file delivery, a 24-hour file TTL,
  1Password `op://` references, and answering from any linked device
  (`agent_requests.rs`, `operator_vault.rs`).
- The thread is marked awaiting (`AwaitingKind::Question`), so it shows as
  needing the person.
- Rune card (`tools/ironclaw_rune/app/src/pages/agent_requests.rs`) with a secure
  `TextEdit`, Enter to submit, Save securely and Decline.

The gap is the UI. The card is a **banner pinned above the transcript**
(`chat/view.rs:150`), not a timeline item. Its layout also differs: shield icon,
a "Secret" tag, an extra paragraph explaining the delivery, a separate "Open
setup page" button, and no eye toggle or keycap.

## Plan

### 1. Move the card into the transcript (Rune)

- Draw pending secret requests for the thread at the transcript tail, the way
  `question_form::render_question` is drawn (`chat/view/transcript.rs:405`),
  under a work-log row `ZLO  Asking for a secret` that uses the existing
  one-line tool-row style.
- Remove the `agent-requests` banner block from `chat/view.rs`. Environment-link
  requests go to the tail too, so there is a single placement. The Computers page
  keeps using `agent_requests::cards(s, k, None)` unchanged.
- (Not built: auto-focus on appear. Enter in the field saves.)

### 2. Restyle the secret card to match

All of this is in `pages/agent_requests.rs`, Secret arm only:

- Header row: `icons::KEY` (add it if missing) in the warning/amber palette
  token, label in `sm_medium`, and a right-aligned muted chip with
  `SHIELD_CHECK` plus the delivery text: `Private file, 24 hours` (File) or
  `Used once, never shown` (SecretRef).
- Drop the "Secret" tag and the delivery paragraph; the chip replaces them.
- Reason goes in an inset panel (`p.surface_sunken` or the nearest token,
  radius 8). If there is a `url`, it is appended inline as a link showing the
  host plus `↗`, opened with `controls::open_url`. Remove the "Open setup page"
  button.
- Action row:
  - The secure input gets a trailing eye toggle. That needs a
    `secret_revealed: HashSet<String>` in `remote::linked` state that flips
    `TextEdit` secure on and off.
  - Save securely (Secondary style, as in the screenshot, not Primary) with a
    `↵` keycap glyph (reuse the composer's keycap if one exists).
  - Decline in ghost/text style.
- Follow the flat look: no gradients or extra colours. Amber is used only on
  the key icon.

### 3. The answered state stays in the timeline

Built as: the agent's own `t3_request_secret` tool row reads "Asking for a
secret" while it waits (the line over the card, as in t3code) and "Asked for a
secret" once settled; `t3_environment_link` reads "Asking to link a computer".
The card leaves the tail when the request closes. No list or schema change:
the tool row is already the durable timeline record.

### 4. Multi-field requests (t3code's `fields`)

t3code's tool takes `fields: [{name, label, placeholder, secret}]` (up to 8)
for values that belong together, such as an email and a password.
`secret:false` shows the typed value.

- Contract: add `fields: Vec<SecretField>` to `AgentRequestKind::Secret` with
  `#[serde(default)]`, so old rows still read. The single-field form stays the
  default.
- Tool: accept `fields`, validate the count (≤8), unique names and the size
  limit per value. `delivery:file` writes one file per field and returns
  `files: {name: path}`. `secretRef` returns one ref per field.
- Card: one input row per field. Save is enabled when all of them are filled.
- If this grows the scope too much, ship 1–3 first and do this as a follow-up.

### 5. Tests

- Orchestrator: extend the existing `agent_requests` tests for `fields`
  (round-trip, file-per-field, limits, old rows without `fields`).
- Rune: add scene fixtures (`chat/fixtures.rs`) for pending (File and
  SecretRef, with and without url), revealed and settled states. Check them
  with the scene contact sheet against the screenshot.
- Integration: one test that drives `t3_request_secret` through the harness,
  answers it through the peer route and asserts the file/ref delivery seam.
  Add it only if one doesn't already exist; extend it for `fields`.

## Out of scope

- Backend delivery semantics, vault, TTL, 1Password: unchanged.
- WebUI frontend: Rune is the only UI that counts.
- Renaming the tool to t3code's `request_secret`. The `t3_` prefix matches
  ZLO's other orchestration tools.

## Order

Steps 1 and 2 together in one worktree (UI only, `cargo check -p` the Rune
app), then step 3, then step 4. Gemini reviews before merge, with a brief
scoped to this plan.
