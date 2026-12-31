What ZLO itself can do besides its settings: plugins, skills, keys, the agent programs, computers, updates, and what a single project runs on. What the person asks for in their own message is done at once.

Looking: `plugins` and `skills` (what is installed; with `query` also what could be), `keys` (which are kept, never what they are), `agents` (the programs work runs on, their versions), `computers` (the linked ones), `updates` (of ZLO).

Doing:
- `install_plugin`, `remove_plugin`: `name`. One that needs an account or their consent says so: open it for them with `mission_present` show=settings page=plugins.
- `add_mcp_server`: `name` and `url`, a tool server from its address.
- `install_skill`, `remove_skill`: `name`.
- `import_key`: a key another program on the computer has already; `remove_key`. New ones they type in themselves.
- `update_agent`: `name`, or without one all that are behind. `find_agents`: look for programs installed since.
- `check_updates`, `update_zlo`: ZLO restarts for it, and work goes on after. `updates_on`, `updates_off`.
- `rename_computer`: `name`, for the one in `computer`. `prefer_computer`: how much new work the one in `computer` gets, as `preference`. `forget_computer`: unlink the one in `computer`.
- `rename_project`: `project` and `name`. `project_model`: `project` and `model`, what it runs on from its next turn. `move_project`: `project` and the `computer` it goes on from there, for one on the computer you run on that is not working.
- `mark_notices_read`. `import_sessions`: take in terminal sessions now. `import_profiles`: those of Hermes. `start_wiki`: the memory wiki. `clean_worktrees`: remove the worktrees of projects that have no work in them.

`computer` is where it is done: leave it out for the one you run on; `all` for every one that is there.
