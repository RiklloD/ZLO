# Nova and Garden compute placement

Nova decides who owns the work. Each profile retains its own access, model
defaults, folder and project history. The orchestrator decides where each new
piece of portable work can begin. A cloud session belongs to a project inside
a planet. It never becomes another planet, a linked ZLO computer, or a new
owner of the conversation.

## From a message to a result

1. Nova reads the current Garden, the place the person came from, pending
   questions and recent work. When the owner is implicit, `mission_read`
   with `what=place` compares the relevant profiles and projects. It can
   inspect tool availability, defaults and coverage on linked computers.
   It asks a short question for genuinely competing matches. An old snapshot
   can explain what happened on a sleeping computer but cannot admit work.
2. Nova continues the matching project with `mission_tell` or starts a
   project with `mission_start`. A self-contained coding or review task can
   carry `work=code` or `work=review`. Missing hints mean local. A request
   that needs the current working tree, attachments, personal files, local
   tools or a decision stays with its current computer. A schedule or an
   unconfirmed suggestion grants no new cloud access.
3. A profile can independently offer a new child with
   `t3_delegate(remote_checkout=true)` and role `implementation`, `test`
   or `review`. Use a brief and omit the target. The child keeps that
   profile. Only profiles that see `remoteCheckout` in `t3_capabilities`
   should request it. An unavailable managed route refuses that request.
   A named target, inherited context, worktree, peer delivery,
   unattended run or file-dependent brief is incompatible. A hosted child
   gets a self-contained task. Claude may also upload the approved
   repository. The provider's report returns through normal task settlement.
   ZLO does not independently check a remote commit or PR. Give reviewers
   a pushed branch or commit.
4. The host checks the signed-in subscription and picks the configured
   model for that role when the CLI supports it. Claude and Antigravity
   use their own cloud defaults. A hidden,
   unavailable or unauthenticated choice is refused. No paid API fallback
   is part of this routing decision.
5. Garden shows the actual runtime and model on the project and its tasks.
   Nova receives the placement at submission and a fresh capacity reading
   when available. A submission and a verified result are separate events.
   A new location never migrates an existing thread.

## The switch

Cloud runs are off until the person allows them, profile by profile: Settings,
Profiles, the profile, **Cloud**. The Profiles page also offers one yes for
every profile that only waits for it. ZLO shows what the yes means first
(what leaves the computer, whose plan it counts against, that the agent there
does not ask), then does the rest:

| Step | Claude | Antigravity | Codex |
|---|---|---|---|
| Cloud | The one of the profile's own provider. A full or missing one never moves work to another. | same | same |
| Repository | The working folder (`~/` and links resolved). It must be the main checkout. | same | same |
| Subscription | Checked with the CLI, account pinned. | same | ChatGPT plan, pinned per thread |
| Where in the cloud | Nothing to name. | The remote project's exact name. Guessed from the folder. | The environment's id. |
| First-use questions | Trust is noted in Claude Code's login file (`hasTrustDialogAccepted`, as its permissions guide says to do by hand). The upload runs with `CLAUDE_CODE_ASK_BEFORE_CLOUD_UPLOAD=0`, the switch the CLI names in its own refusal. | Answered in a terminal if the CLI asks. | None |
| Reading results | A clone under `readers/`, made in the background and again when missing. | None | None |

It takes effect at once, without a restart, and so does turning it off.
Work already in the cloud goes on. Turning off the last profile of a
repository also forgets the agreement to upload it. Claude Code keeps its
own note of trust.

The permission lives in the machine's records below, not in the profile, so
it does not sync. The routes are for the operator only
(`profiles.cloud`, `profiles.cloud_set`), and no agent has a tool for them:
Nova can say that a cloud is waiting to be allowed, and nothing more. A yes
names the cloud and folder that were shown. If either changed since, it is
refused (`cloud_changed`).

What keeps a profile here, and is said beside the switch:

- it asks before it acts (nobody could answer in the cloud);
- it is kept from Nova;
- it has a list of tools or MCP servers (a cloud cannot be held to one);
- no folder, no Git repository, a subfolder or a linked worktree;
- no subscription sign-in, or a settings file that sets another provider;
- another account than the one it was allowed for. Its work then stays here
  until the person allows it for this account. Other profiles allowed for the
  old account are asked about again.

Hidden skills do not keep a profile here once the person said yes: the terms
say that they are a choice for this computer. In a record written by hand,
`"skills_stay_here": true` on the profile says the same. Without it, a
profile with hidden skills stays local.

New work spills from three local turns on, and a cloud runs two turns at a
time. Change `local_slots` and `cloud_slots` in the record for other limits.
The switch keeps them.

Limits: the switch needs a Unix host. A second Claude account
(`claude-cli-2`) has no cloud lane. Reading a result opens the session's
branch in the clone, which Claude Code trusts as it trusts the repository,
so project hooks of that branch can run there.

## Setup by hand

The switch writes these records. Writing them yourself does the same, for a
headless host or for other limits. A mapping is permission for one planet to
send work from a specific Git folder to a specific cloud destination. No
other planet or folder inherits it, and a Git remote alone grants none.

Each cloud has its own machine record, read again whenever it changes. One
that other users can write is not used. The owner, profile ID and absolute
repository root must match. A profile whose repository is gone is off the
lane, and the others stay on it. The hosted agent has its provider's own
permissions. Turn off provider overages and paid credits first if you do not
want them. The subscription checks exclude API keys but cannot see every
billing setting of an account.

### Codex Cloud

Map a profile to a saved Codex Cloud environment. Use the same account that owns the environment.
The Codex CLI needs ChatGPT sign-in, a local file-backed login, and support
for `codex exec --cloud --json` and `codex exec resume --cloud --json`.
Choose a profile already intended for repository work with the local
`codex` provider and an explicit absolute working folder. The profile
must allow unattended tool execution through its effective Full Access
setting. Keep Ask First for work requiring approval. The hosted environment
has its own permissions and cannot use ZLO's approval bridge.

The record is `~/.ironclaw/codex-cloud/config.json`.
Use the owning OS user's private directory and file (0700 and 0600).
Replace the example values with the Garden owner's tenant and user IDs,
profile slug, canonical repository root, and the ID of the provider's saved
environment containing that repository. The host is responsible for
verifying that pairing. The environment controls which remote branch is
available. Never put credentials in this file.

For a local `zlo serve`, use the tenant from `[identity].tenant` and the
authenticated user's ID. The latter comes from the configured WebUI user
environment variable (normally `ZLO_WEBUI_USER_ID`) or
`[identity].default_owner`. Both identifiers default to `reborn-cli`.
Check the [accepted Codex sign-ins](../../../crates/domains/ironclaw_cli_providers/README.md#codex-cloud-codex-cloud).

```json
{
  "repositories": [
    {"root": "/home/example/work", "environment_id": "asenvcfg_example"}
  ],
  "garden": {
    "tenant_id": "example-tenant",
    "user_id": "example-user",
    "local_slots": 3,
    "cloud_slots": 2,
    "profiles": [
      {"profile_id": "builder", "root": "/home/example/work", "cloud_slots": 1}
    ]
  }
}
```

Each profile can also set `code_model` and `review_model` to exact model
IDs from the local CLI catalog. Cloud availability can differ. A rejected
cloud model ends the attempt. Account-level overage or credit settings
remain the provider's responsibility. ZLO does not enable them.

### Claude Code and Antigravity

Use the same `garden` object as above. Set the planet's local provider
to `claude-cli` or `antigravity`. Create the corresponding folder with mode
0700 and its config with mode 0600. Pin the account using the value of
`account` printed by `zlo hosted worker claude --check` or
`zlo hosted worker antigravity --check`. These checks submit no work.
No model or profile may authorize uploads. The machine owner's file authorizes automatic launches.

For **Claude**, use `~/.ironclaw/claude-cloud/config.json`.

```json
{
  "account": "replace-with-the-64-character-account-hash",
  "repositories": [
    {"root": "/home/example/work", "allow_repository_upload": true, "reader": "work"}
  ],
  "garden": {
    "tenant_id": "example-tenant", "user_id": "example-user",
    "local_slots": 3, "cloud_slots": 1,
    "profiles": [{"profile_id": "builder", "root": "/home/example/work"}]
  }
}
```

Claude may upload history, unpushed commits and tracked changes. Only map
a repository whose contents are approved for this. ZLO clones it to
`~/.ironclaw/claude-cloud/readers/work` when that is missing. Claude can
fetch and switch branches there, so keep personal work out of it. Trust both
folders in Claude Code once. ZLO presses no key at a prompt. It launches with `--cloud`,
shows the session URL, and periodically uses `--teleport` to read a local
snapshot without sending further prompts. Resume the original session at
the URL, since new work typed into the local copy stays local.

For **Antigravity**, use `~/.ironclaw/antigravity-cloud/config.json` with
its own account hash and the same schema except for the repository entry.

```json
{"root": "/home/example/work", "project": "Example Project"}
```

Use the exact visible project name, including case. Open the project once
with `zlo hosted antigravity --project "Example Project" --acknowledge-upload`
in the mapped repository to check it and resolve first-use prompts.
ZLO requires a Google AI Pro or Ultra remote workspace, the matching project
in the footer and a ready editor. A missing project may cause the CLI to
open a default project. ZLO withholds the task on that screen. The answer
comes from the remote terminal. Use the conversation command in the result
or open Agent View to continue.

Each managed terminal handles one autonomous brief per ZLO thread. For
follow-ups, use the provider's session or start a fresh Garden project with
the relevant context. The model must return a short, uniquely marked final
report. Terminal layout changes, unanswered prompts, missing markers or
an hour without a result can leave a task unverified. Inspect it at the
provider before trying again. The terminal never answers approval prompts.
No raw terminal screen or interactive shell is exposed over the gateway.

## Capacity and recovery

- `local_slots` is a spill threshold for new eligible work. It counts active
  local turns on this host, including Nova. A live sample can also trigger
  spill at 95% CPU, normalized one-minute load or memory pressure, 95°C,
  or less than 1 GiB of available space on the home volume. Missing
  measurements alone never trigger placement. There is no migration or
  periodic bouncing between destinations.
- `cloud_slots` limits concurrent hosted turns watched by this engine.
  The optional per-profile limit leaves room for other planets. Admission
  checks both limits under the same dispatch lock used for active turns.
  Garden starts wait in the durable queue if full. A delegate with no
  available slot receives a refusal before starting work. Local tasks
  needing this machine are never forced into the cloud by a threshold.
- An armed usage-limit recovery on the paired CLI blocks new managed work
  until its reset. A hosted usage-limit failure without a reset time
  pauses the managed pair for 15 minutes. That pause never replays the
  failed request. These signals do not estimate remaining credits.
- Hosted prompts skip local mentions, profile handoffs and attachments.
  Stop and restart cannot guarantee that the remote worker stopped. Check
  the provider's thread before starting replacement work. Lost observation
  leaves a run unverified and can free a local slot even if the provider
  continues running. Remote output is never merged automatically.
- Claude and Antigravity have explicit [CLI handoffs](../../../crates/app/ironclaw_cli/README.md).
  Their automatic slots are independent of those commands. Each provider
  compares its own spill threshold with one shared count of local work.
  A full lane never switches providers. Linked computers keep their
  independent selection and transfer rules.
- To disable new hosted runs, turn the switches off, or move the record out
  of the provider directory. Keep the session records and the
  orchestrator database. Existing hosted threads need the same mapping
  and account to resume. There is no database schema change. Older clients
  can omit the new fields and older servers may ignore placement hints.
