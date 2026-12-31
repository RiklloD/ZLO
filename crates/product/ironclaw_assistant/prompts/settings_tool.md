Read ZLO's own settings: the ones the person sees in Settings. Read-only; runs without asking.

- `action: "list"`: every setting with its value. `query` narrows it to keys and descriptions that contain the words. Tool permissions are only counted unless `query` asks for them (`tool.`).
- `action: "get"`: one setting in full, by `key`.

Keys:
- `agent.auto_approve_tools`: true or false. Whether agents run tools without asking.
- `tool.<capability>`: `default`, `always_allow`, `ask_each_time` or `disabled`.
- `profile.<id>.<field>`: display_name, section, about, soul, default_provider, default_model, hidden_skills, allowed_capabilities, enabled_mcp_servers, working_folder, supermemory, approval_mode (`ask_first`, `full_access`, null follows the global switch), private_to_nova, in_games (its planet stands in the Games view, not the main garden), managed_by_hand (its new projects wait for the person, Nova does not see them through).
- `nova.model`: {"provider", "model"}, what Nova runs on.
- `llm.default`: {"provider_id", "model"}, what ZLO's own agent runs on.
- `llm.provider.<id>`: {"name", "adapter", "base_url", "default_model"}; null removes a provider the person added.
- `llm.task.thread_titles`, `llm.task.outcomes`: the small models that name threads and tell what came of a turn: {"provider_id", "model", "effort"}, "off", or null (outcomes then use the titles' model).
- `llm.model_policy`: {"workspace_default", "allowed_models"}. `llm.model_preference`: a model id, or null.
- `threads.own_worktrees`: true or false. Whether a new project of a profile whose folder is a git repository starts in a worktree and branch of its own.
- `threads.compact_idle`, `threads.import_new`, `threads.import_from.<program>`: true or false. `llm.picker`: what the model picker leaves out, and its favorites; saved whole.
- `devices.nova_runs_on`: the linked computer Nova runs on, by its name or id. `devices.shell`: the one the person works from, which is spared, or "none". One choice for all linked computers.
- `skills.auto_activate_learned`: true or false. `skill.<name>.auto_activate`: true or false. `skill.<name>.listing`: `full`, `name_only`, `off`, or null to let use decide.
- `extension.<id>.<setting>`: a plugin's own setting; its options come with it.
- `notifications.channels`: a list of target ids.
- `config.<section>.<field>`: what ZLO reads from config.toml as it starts: how much runs at once, how often it looks for automations, when it tidies memory. null goes back to the default. A change waits for ZLO to be started again. Parts of the file that are not listed are for the person to edit.
- `app.<name>`: the open ZLO app's look and behavior (scheme, themes, accent, wallpaper, text size, layout, motion, follow-ups, quiet for a while, opening at login, spoken replies). It changes at once. The app must be open.

To change one, use `zlo_settings_change`. API keys and sign-ins are never shown here and cannot be set by an agent: ask the person to open Settings. For a thread's provider or model, use the thread tools instead.
