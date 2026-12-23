# Inventory: Providers, Keys, Hooks, Memory, Skills, Plugins

One row per feature of the Rune app's six agent pages. Rust paths are under `tools/ironclaw_rune/app/src`,
Blood paths under `tools/ironclaw_blood/app`. "Live" means pressed in the running app against an isolated
engine; "picture" means laid beside the Rune app's picture of the same scene. Statuses: UNEXPLORED,
INVENTORIED, IN_PROGRESS, IMPLEMENTED, TESTED (by a test or live), PARITY_VERIFIED (tested, and compared with
the Rune app), BLOCKED. Platform is where it was looked at: L is Linux on X11; nothing here ran on macOS yet.

| ID | Feature | Rune source | Dependencies | Blood implementation | Status | Tests | Visual verification | Platform | Remaining gaps |
|---|---|---|---|---|---|---|---|---|---|
| PRV-01 | Connected providers, the active one first, with state, buttons that wrap under the name | `pages/providers/view.rs` | `/llm/providers` | `providers/view.blood` `card`, `head` | PARITY_VERIFIED | `providers_tests`, live | picture `providers`, `providers-large-type` | L | cards change places without a glide |
| PRV-02 | A provider's models: list, pick one, the quick switcher's default kept honest | `pages/providers.rs` | `/llm/list-models`, `/llm/active`, `/llm/model-policy`, `/llm/model-preference` | `providers/providers.blood` `.List`, `.Use` | PARITY_VERIFIED | live | picture `providers` | L | |
| PRV-03 | Connection test with its answer | `pages/providers.rs` | `/llm/test-connection` | `.Test`, `view.blood` `card` | PARITY_VERIFIED | live | picture `providers` | L | |
| PRV-04 | API key: a masked field, sent once, never kept or shown | `pages/providers.rs` | `/llm/providers`, `kit/secret.blood` | `.EditKey`, `.TypeKey`, `.SaveKey` | TESTED | `providers_tests`, `kit/secret_tests`, live | picture of `providers-catalog` alone | L | |
| PRV-05 | Remove a provider after a question | `pages/providers.rs` | `/llm/providers/{id}/delete` | `.AskRemove`, `.Remove` | TESTED | live | picture of `providers-catalog` alone | L | |
| PRV-06 | ChatGPT sign-in: device code, page opened, asked for up to 15 minutes, cancelled | `pages/providers.rs` | `/llm/codex/login` | `.SignIn`, `signed_in`, `view.blood` `device` | TESTED | `providers_tests` | not compared | L | never run against a real account; the code cannot be selected, a press copies it |
| PRV-07 | Own model server: address, its models, a typed name, why it does not answer | `pages/providers/server.rs` | `/llm/list-models`, `/llm/providers` | `providers/server.blood` | TESTED | `providers_tests`, live | not compared | L | |
| PRV-08 | Quick switch in chat: pin, unpin, add by name | `pages/providers.rs` | `/llm/models`, `/llm/model-policy` | `.Pin`, `.AddPin`, `view.blood` `quick_switch` | PARITY_VERIFIED | `providers_tests`, live | picture `providers` | L | taking a model out was not pressed live |
| PRV-09 | Models in the picker: a switch each, show all, hide all; edits stored one after another on the engine's own copy | `pages/providers.rs`, `providers/view.rs` | `/providers`, `/threads/{id}/route` | `.Edit`, `send_edits`, `view.blood` `picker_models` | PARITY_VERIFIED | `providers_tests`, live | picture `providers`, `providers-cli` | L | the composer's picker must not write at the same moment (`edit_model_picker`) |
| PRV-10 | Background jobs' models, with an agent's efforts | `pages/providers.rs`, `providers/view.rs` | `/llm/task-models` | `.Give`, `task_choices`, `view.blood` `chore` | PARITY_VERIFIED | `providers_tests`, live | picture `providers`, `providers-cli` | L | an agent's efforts were not seen live |
| PRV-11 | Add a provider: two tabs, search, one to three columns of tiles, the card over them brought into sight | `pages/providers/view.rs` | `core/loop.blood` `glide` | `view.blood` `tabs`, `accounts`, `tile`; `pages/place.blood` `show` | TESTED | `providers_tests`, live | picture of `providers-catalog` alone | L | tiles change places without a glide |
| PRV-12 | Provider names, kinds and logos | `providers/catalog.rs`, `design/brands.rs` | icon font, `images` | `providers/catalog.blood`, `providers/brands.blood` | PARITY_VERIFIED | `catalog_tests`, `brands_tests`, live | picture `providers` | L | |
| CLI-01 | Agents' rows: ready, signed out, not detected, removed and added back | `pages/providers/cli.rs` | `/providers` | `providers/cli.blood` | TESTED | `catalog_tests`, live | picture `providers-cli` | L | the engine under test had no agent installed |
| CLI-02 | Commands to copy, with a check for 1.4 s | `pages/providers/cli.rs` | | `.CopyCommand` | TESTED | `catalog_tests`, live | picture of `providers-cli-install` alone | L | a command cannot be selected |
| CLI-03 | Install from the row: last lines, Cancel, deadline, nothing left behind | `cli_install.rs` | a shell, `/providers/rescan` | `providers/install.blood` | TESTED | `install_tests`, real shells with harmless lines | picture of `providers-cli-install` alone | L | no vendor's installer was ever run |
| CLI-04 | Found after an install, asked three times, or a restart asked for | `cli_install.rs` | `/providers/rescan` | `install.blood` `found`, `looked` | TESTED | `install_tests` | not compared | L | this app starts no engine, so Restart says to do it by hand |
| CLI-05 | An agent installed elsewhere turns up while the page is open | `cli_install.rs` `watch` | `/providers/rescan` | `install.blood` `watch` | TESTED | `install_tests` | none needed | L | |
| CLI-06 | Open the installer in the person's terminal | `terminal.rs`, `pages/providers.rs` | a terminal program | `providers/shell.blood` | IMPLEMENTED | `install_tests` (the line it runs) | none needed | L | no terminal was opened |
| CLI-07 | Antigravity's sign-in in the row: link, code, expiry, refusal | `agy_login.rs` | `agy`, `host` `Line` | `providers/agy.blood` | TESTED | `agy_tests`, with a stand-in `agy` | not compared | L | never run against Google; the first-day page's own copy of it belongs to `welcome` |
| CLI-08 | The app's command beside the program (`zlo` in the PATH) | `cli_link.rs` | macOS bundle | `app/mac/command.blood` | TESTED | `app/mac/command_tests` | none | macOS | Tried from the bundle in a home of its own: made, mended, and a file of somebody else's left alone |
| CLI-09 | Start at login | `auto_login.rs` | | `general/startup.blood` | IMPLEMENTED | | | L | on the General page; that area's row |
| KEY-01 | Services with a key: stored, from where, checked, add, replace, get a key, import | `pages/keys.rs` | `/keys`, `/keys/import` | `keyring/keyring.blood` | TESTED | `keyring_tests`, live | picture `keys` | L | live only a made-up key, which the service refused; replacing and importing were not run |
| KEY-02 | A key goes from the masked field to the engine, and out of the state | `pages/keys.rs` | `kit/secret.blood` | `keyring.blood` `save` | PARITY_VERIFIED | `keyring_tests`, `kit/secret_tests`, live | picture `keys` | L | |
| KEY-03 | Remove with a question, on the button itself | `pages/keys.rs` | `/keys/remove` | `keyring.blood` | IMPLEMENTED | | picture `keys` | L | not pressed live: no service key was stored |
| KEY-04 | Provider keys and plugins that need one, with the way there | `pages/keys.rs` | `/llm/providers`, `/extensions` | `keyring.blood` | IMPLEMENTED | | picture `keys` | L | the rows of a stored key were not looked at live |
| HOK-01 | Hooks in force, by when they run, with their source | `pages/hooks.rs` | `/hooks` | `hooks/hooks.blood` | PARITY_VERIFIED | live | picture `hooks` | L | |
| MEM-01 | Memory documents: list, open, titles by thread | `pages/memory.rs` | `/memory/documents`, `/memory/documents/content` | `memory/local.blood` | PARITY_VERIFIED | `memory_tests`, live | picture `memory` | L | |
| MEM-02 | A document's draft: edit, save, kept through other answers | `pages/memory/draft.rs` | `/memory/documents/content`, `pages/note.blood` | `memory/draft.blood` | PARITY_VERIFIED | `draft_tests`, live | picture `memory-draft` | L | |
| MEM-03 | Remove a document after a question | `pages/memory.rs` | `/memory/documents/archive` | `memory/local.blood` | TESTED | live | picture `memory-remove` | L | "It goes from … too" waits for `computers/syncing.blood` |
| MEM-04 | The knowledge wiki: built or not, and building it | `pages/memory.rs` | `/memory/wiki`, `/memory/wiki/init` | `memory/local.blood` | PARITY_VERIFIED | live | picture `memory` | L | |
| MEM-05 | Search through the memory | `pages/memory.rs` | `/memory/search` | `memory/local.blood` | TESTED | live | picture `memory` | L | |
| MEM-06 | Supermemory: key, containers, search, add, forget, import | `pages/memory/supermemory.rs` | `/memory/supermemory…` | `memory/supermemory.blood` | IMPLEMENTED | live without a key | picture `memory-supermemory` | L | never run against a real account; the page number does not roll |
| SKL-01 | Skills, own first, with what each does | `pages/skills.rs` | `/skills` | `skills/skills.blood` | PARITY_VERIFIED | `skills_tests`, live | picture `skills` | L | |
| SKL-02 | Start by themselves: one switch for all, one for each | `pages/skills.rs` | `/skills/{name}`, `/skills/auto-activate-learned` | `skills.blood` | TESTED | live | picture `skills` | L | |
| SKL-03 | SKILL.md: read, edit, save, read back | `pages/skills.rs` | `/skills/{name}` | `skills.blood`, `pages/note.blood` | TESTED | live | picture of `skills-editor` alone | L | |
| SKL-04 | Remove, search, install | `pages/skills.rs` | `/skills/{name}`, `/skills/search`, `/skills/install` | `skills.blood` | TESTED | `skills_tests`, live | picture `skills` | L | "It goes from … too" waits for `computers/syncing.blood`; nothing was installed from the search: no online catalog was connected |
| SKL-05 | How each skill is listed to the models, and its pin | `pages/skills/listing.rs` | `/skill-listing`, `/skill-listing/{name}/pin` | `skills/listing.blood` | IMPLEMENTED | | picture `skills` | L | the pin was not pressed live |
| PLG-01 | Plugins installed and to install, with their state, install and removal | `pages/extensions/view.rs` | `/extensions`, `/extensions/registry` | `plugins/list.blood`, `plugins/page.blood` | PARITY_VERIFIED | `plugins_tests`, live | picture `extensions` | L | |
| PLG-02 | Set up a plugin: keys, sign-in, pairing | `pages/extensions.rs`, `extensions/view.rs` | `/extensions/{id}/setup`, `/extensions/{id}/pairing/…` | `plugins/plugins.blood`, `plugins/page.blood` | TESTED | live | picture `extensions` | L | a pairing code cannot be selected, a press copies it; live only the form of GitHub was opened, without a token |
| PLG-03 | Add an MCP server | `pages/extensions.rs` | `/extensions/register-hosted-mcp` | `plugins.blood` `.AddMcp` | TESTED | `plugins_tests`, live | not compared | L | live only refusals by the engine; no real server was added |
| PLG-04 | Add a plugin from a file | `pages/extensions.rs` | `/extensions/import`, `picker.blood` | `plugins/bundle.blood` | IMPLEMENTED | | none needed | L | the system's file window needs zenity, kdialog or macOS |
| PLG-05 | Consent: what a plugin may do, granted before it runs | `extensions/plugin.rs`, `plugin_view.rs` | `/extensions/{id}/consent` | `plugins/detail.blood` | TESTED | `plugins_tests` | picture `plugin-consent`, `plugin-consent-light` | L | the engine under test had no plugin that asks |
| PLG-06 | A plugin's page: settings by kind, saved one by one | `extensions/plugin.rs`, `plugin_view.rs` | `/extensions/{id}/settings` | `plugins/detail.blood` | TESTED | `plugins_tests` | picture `plugin-settings`, `plugin-settings-light` | L | the page fades in instead of sliding |
| PLG-07 | Pages a plugin draws itself, in Settings | `plugins.rs`, `plugins/render.rs` | `/plugin-ui/slots`, `/plugin-ui/render`, `/plugin-ui/event` | `plugins/slots.blood`, `plugins/tree.blood` | TESTED | `plugins_tests` | picture `plugin-settings` | L | |
| PLG-08 | Computer Use: install, remove, versions, restart, what is missing | `extensions/computer.rs` | `/computer-use/plugin`, `/computer-use/readiness` | `plugins/computer.blood` | IMPLEMENTED | `plugins_tests` | picture `extensions` | L | not installed live; Restart says to do it by hand |
| PLG-09 | A plugin's panel beside the chat (`plugin-panel*`) | `plugins.rs` | Classic | none | OUT OF SCOPE | | | | left out with Classic: Mission Control has no such place |
| PLG-10 | A plugin's marks on a conversation's row | `plugins/badges.rs` | Classic | none | OUT OF SCOPE | | | | left out with Classic |

## For everything above

- Lists open and pages change with a fade where the Rune app slides or wipes, and words that breathe there
  stand still here.
- A page sits 1 to 4 points higher or lower than its picture in places.
- Which computer a page is about is switched in the banner above it, which is not this area's work.
