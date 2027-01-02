# Device roles: shell, COO, workers

Status: contract, written 2026-12-28. How several linked computers act as one
ZLO. Code follows this file.

## The rule everything rests on

**Every conversation lives on exactly one computer, and every app reads and
writes it there directly.** Nothing is copied between computers and merged, so
there is nothing to conflict.

| Conversation | Lives on | How an app elsewhere shows it |
| --- | --- | --- |
| Nova's chat | the COO | streamed from the COO over the app's own connection |
| A project, a task | the computer it was started on | streamed from there |
| A project's side chat | the computer of its project | streamed from there |

A project has one side chat. Its computer finds or makes it
(`POST /threads/{id}/fork` with `side_chat: true`), so apps that ask at the same
moment get the same one. A question Nova passes on reaches every open app; each
puts it under the id of her hint, and the computer takes it once.

What *is* the same on every computer (profiles, settings, skills, memory, keys)
travels by configuration sync, as before. Supermemory is one store for all.

## The roles

| Role | How many | What it means |
| --- | --- | --- |
| **COO** | at most one | The only computer where Nova runs: her chat, her decisions about projects she looks after, her routines. From there she reaches every other computer. It also runs normal projects. |
| **Shell** | at most one | The computer the person works from. It is spared: new work goes there only when it is named, when the profile is nowhere else, or when every other computer is full. |
| **Worker** | the rest | Runs projects. |

One computer can be both COO and shell (a single computer is, without anyone
choosing). An app always works from the computer it runs on, whatever the
roles are; it opens Nova on the COO. The person never picks a backend.

## The record

`DeviceRoles { coo, shell, term, set_at }` (`ironclaw_product_contracts::device_roles`),
one register, replaced as a whole. `coo` and `shell` are environment ids or
nothing.

- **Order.** `term` counts up by one with every change; the higher term wins
  everywhere, then the later `set_at`, then the larger ids. Clocks of two
  computers may disagree, so time alone never decides.
- **Kept** per installation beside the sync notes (`/system/settings/config-sync/roles`),
  with one word more: whether Nova's one chat is on this computer. No table, no
  schema version. Which of her threads is that chat is a key of `orch_meta`.
- **Written** by an operator of any computer: the app, or the settings tool
  after the person approved that very change. A write that does not supersede
  the held record is refused with the held one (`409`). Offering the record
  that is held already is no refusal: it may have been spread there first.
- **Spread** three ways, all taking only a superseding record: the app writes
  it to every computer it reaches; the engine that took it, from whomever,
  tells it over its `Full` links at once (`t3_mission` with `op: roles`, which
  an older engine refuses unread); configuration sync carries it like the main computer
  (manifest and apply), which reaches a computer that was off.
- **Seen** in every mission map (`MissionMap.devices`), so an app learns of it
  on the read it makes anyway. A change is a structure hint.

An engine that knows nothing of roles has no `devices` in its map and no
`roles` in its manifest, and is never sent one.

## Who becomes COO

1. One computer, or none linked: it is the COO. Nothing is stored.
2. Several, `term` 0: every engine keeps its own Nova, as before, until the app
   decides. It does so when every saved computer has answered: exactly one that
   is not portable (no battery) becomes COO, exactly one portable becomes the
   shell, and the person is told in one line. It does so once, and only when
   that COO and every other computer hold `Full` links to each other
   (`MapDevices.manages`). Otherwise the person says: on the last screen of setup
   where a new computer just joined (the other one is picked, for she is there
   already), else in Nova's pane, with the computers as buttons. The computer a first choice is made at becomes the shell.
3. Later: Settings → Nova, "Nova runs on", and Settings → Computers, "You work from". A portable
   COO is allowed and says that Nova rests while it sleeps.

## What the COO does, and what the others do not

`nova_lives_here = coo is this computer, or nothing is stored`.

| | COO | Others |
| --- | --- | --- |
| `mission.nova.thread` | her thread, made on first use | refused: `409` with `field: nova_elsewhere`; the client names the COO from `MissionMap.devices` |
| A turn in a thread of the `nova` profile | runs | refused: `nova_elsewhere`. The old chat stays readable in the history |
| `MissionMap.nova_thread_id` | hers | absent |
| Deciding about a project Nova looks after | decides | builds the question where the project is, asks the COO (`NovaOp::Decide`), carries the answer out here |

So there is one mind and many hands: git, the transcript and the answer to a
question stay on the computer with the project; the judgement and the model
sign-in are the COO's alone. While the COO is away nothing is decided in its
place. The project waits, and is looked at again after five minutes, or as soon
as the COO is heard from. A link that does not let the COO decide
(`peer_refused`, not linked, too old) is no absence: after four tries the
project is handed back to the person with the reason, and a decision that took
over 45 seconds counts as a try too. What the person said holds (rules) reaches the other
computers from the COO's look at them (`NovaOp::Rules`), as only she looks.

**The fence.** A request of Nova's (`NovaOp`) from another computer is taken
only when the sender is the COO this computer knows, or none is stored. A
refusal (`not_the_coo`) carries the record held. Who sends it and
what it holds go beside the request (`PeerToolRequest.devices`); a link that was
paired from a named computer speaks only for that one. Whichever side has the
older record takes the newer one, and the sender tries once more if it still is
the COO. So a former COO that was cut off stops at the first computer it reaches.

## When the COO does not answer

There is **no automatic failover**. With two computers a laptop on a train
cannot tell "fedora is off" from "I am offline"; if it promoted itself there
would be two Novas deciding on the same projects. Instead:

- Nova's pane keeps what was read and says that her computer is not answering
  and since when. Words written to her wait on this computer and go out, once
  and in order, when it is back. If she runs elsewhere by then they go to her
  there: a map is read for its roles before anything held goes out.
- Everything else goes on: projects on computers that answer, the garden,
  settings.
- One press, **Run Nova here**, moves the role (`term` + 1). The former COO
  hears of it from the first computer it reaches and stops.

## Her model

What Nova runs on is a setting of her own (`ironclaw_product_contracts::nova_model`), kept on the COO per person
(`orch_meta`, no schema version). No profile's model and no default of ZLO's changes it, and it changes none of
theirs. The app reads and sets it on the COO; agents through the setting `nova.model`.

- Until one is chosen she runs where a thread of a bare profile would, and her first message makes that hers. A Nova
  from before the setting keeps the one she ran on, fixed within a minute of the first start.
- Her chat follows it before each message. When it cannot run (signed out, removed) something stands in; the choice
  stays, and she is back on it as soon as it can.
- Only runtimes that can hold her to ZLO's own tools are offered (`runs_host_tools_only`): ZLO's own loop (the ChatGPT
  plan, an API key), Claude Code (`--tools ""`), Codex (each source of its own tools off for the thread,
  `codex/closed.rs`), Antigravity (an agent file without tools; the turn ends if it calls one all the same) and, in
  `acp/closed.rs`, OpenCode (`permission: {"*": "deny"}` but for ZLO's server), Kimi Code from 2.12 (an agent file
  whose `tools` names only ZLO's server; a new session after each start of ZLO) and Gemini CLI from 0.74.1 (a system
  settings file without core tools, skills and hooks, no extensions, no other server; refused where an administrator
  has a settings file of their own). Kimi and Gemini CLI were read in their source, not yet run live.
- An ACP agent of hers that completes a call of its own all the same has its turn ended.
- Not offered, and named in the picker (`NovaModelView.left_out`), as of January 2027: Cursor (permission rules only),
  Copilot CLI (`--available-tools` does not say how it names an MCP server's tools), Grok Build (a model can bring its
  own toolset over the profile's list), Qwen Code (an empty list is ignored, and some tools pass a full one), Kiro (V3
  takes no agent at launch, and its docs do not say what a list leaves), Muse Code (its switches leave reading, search
  and web).
- Her background decisions are single questions. Antigravity and OpenCode take none, so there the first other provider
  she could run on answers them.
- It is no part of configuration sync. It goes with her chat (`ThreadMoveHeader.nova_model`).

## Moving Nova

When the role goes from A to B, A carries her chat to B with the thread move
that projects use (`t3_thread move`): it is closed on A, whole on B. This runs
from A, on hearing the new record and again, after one minute and then up to ten,
until it is done; a turn under way is let finish first. A tells B the record
before the first part. Words that waited in A's queue go along in what the chat
takes with it, and are not run on A.

- B's live chat is the one that arrived, unless the person has already written
  to Nova on B under the new term. Then B's goes on and the arrived one is in
  the history.
- A chat Nova had on B from an earlier time is never deleted. It is in the
  history.
- The first assignment (from `term` 0) moves nothing: the COO's own chat goes
  on, every other computer's stays in its history.
- "Has already written" is the word kept beside the record, set when the person
  writes to her on the COO or her chat lands there: no two clocks are compared.
- What is Nova's besides the chat needs no move: her memory is synced, days and
  words kept for the person are with the profiles, and projects she looks after
  are asked about by the computer they are on.

## Trust

- Linked computers already trust each other by link access and device tokens;
  roles add no new secret and no new door. The COO needs a `Full` link to every
  computer it is to manage, and every computer one to the COO. When the person
  chooses a COO in the app it makes the links that are missing and raises the
  supervised ones (`operate`), as the row says; it is signed in to both ends.
  One that may only read stays, for the app never makes such a link by itself,
  and so does one the person unlinked.
- The link to the COO cannot be removed on another computer until she runs
  elsewhere.
- A role by itself never widens what a link allows. A computer linked `read_only` or
  `operate` is shown to Nova as not in view, as before.
- Stream slots are counted per paired device, not per person: several apps of
  one person watch the COO at once.

## In the app

- **Home.** The app talks to the engine of the computer it runs on. Without one
  (ZLO Light, engine switched off) it talks to the COO, else to the first saved
  computer. A pick saved by an older version is dropped.
- **Settings** have two sections. *All computers*: what sync keeps the same or what shows all of them (Nova,
  Computers, Profiles, Threads, Memory, Skills, Permissions, Notifications, Usage). *One computer*: what belongs to
  one (Providers, Plugins, Keys, Hooks, Automations, Projects, Files, traces, Operator), with the computers over it; a press
  on one turns the whole section to it. Looking at another one's settings is a visit: back in the garden the app is
  home again.
- **Nova's chat** is a conversation with `Talk.on` = the COO, the same way a side
  chat on a linked computer is shown. Her directives (`present`, held words,
  proposed starts) are taken from the COO's hint stream and from no other.
- **"This"**: what the person has before them is told to the COO with the
  computer it is on (`GardenPlace.computer`).
- **New work** from the writing line goes to the COO when the profile is there,
  unless a computer is picked.

- **Files** for a message to another computer may have been added before it was known where it goes. The path stays on
  this computer and the file is uploaded when the message is sent (`attachments.carry_over`).

## Not covered

- More than one person on the same computers.
- The phone and the browser client: `nova_elsewhere` tells them where she is;
  following it is theirs to add.
