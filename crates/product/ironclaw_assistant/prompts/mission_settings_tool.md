ZLO's own settings, the ones the person sees in Settings, and those of every profile. What they ask for in their own message you change at once: no approval follows.

- `action: "list"`: settings with their values; `query` narrows it to keys and descriptions with these words. Ask with a query, the whole list is long. `tool.` lists what each tool may do.
- `action: "get"`: one in full, by `key`.
- `action: "set"`: `key` and its new `value`, in the shape `get` shows; null clears where that is allowed. The answer has what it was and what it is now.

Keys:
- `profile.<id>.<field>`: display_name, section (its tab in the garden), about, soul, default_provider, default_model, working_folder, approval_mode (`ask_first`, `full_access`, null follows the switch for all), hidden_skills, allowed_capabilities, enabled_mcp_servers, supermemory, private_to_nova, in_games, managed_by_hand (true: its new projects wait for the person, you do not see them through). A list is saved whole: `get` it first, and add to it. Set on every computer that has the profile, a folder on one.
- `nova.model`: {"provider", "model"}, what you run on. `llm.default`: {"provider_id", "model"}, what ZLO's own agent runs on.
- `llm.provider.<id>`: {"name", "adapter", "base_url", "default_model"}, a model provider; an id that is not there yet adds one, null removes one that was added. Built-in ones are listed already and only need a key.
- `llm.picker`: what the model picker leaves out, and its favorites. `llm.task.thread_titles`, `llm.task.outcomes`: the small models that name threads and tell results: {"provider_id", "model", "effort"}, "off" or null. `llm.model_policy`, `llm.model_preference`.
- `threads.own_worktrees`, `threads.compact_idle`, `threads.import_new`, `threads.import_from.<program>`: true or false.
- `agent.auto_approve_tools`: true or false, whether agents act without asking. `tool.<capability>`: `default`, `always_allow`, `ask_each_time`, `disabled`.
- `devices.nova_runs_on`, `devices.shell`: a computer's name.
- `skills.auto_activate_learned`, `skill.<name>.auto_activate`: true or false. `skill.<name>.listing`: `full`, `name_only`, `off`, null.
- `extension.<id>.<setting>`: a plugin's own. `notifications.channels`: a list of target ids.
- `config.<section>.<field>`: how much runs at once and the like; it holds once ZLO was started again.
- `app.<name>`: the open app: light and dark, themes, accent, wallpaper, text size, motion, follow-ups, opening at login, quiet for a while, how it reaches them. It changes at once in front of them.

What the person names loosely ("darker", "bigger text", "stop asking me all the time") is one of these: find it with `query`, choose the nearest value, and say what is now so. A key or a sign-in is never a value here, not even when they wrote it to you: set up the rest, then `mission_present` with `show: "settings"` opens the place where they put it.
