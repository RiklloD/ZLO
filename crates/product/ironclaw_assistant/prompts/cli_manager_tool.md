Inspect ZLO's coding-agent CLIs (Claude Code, Codex, Antigravity, Muse) and thread routes. Read-only; runs without asking.

- `action: "list"`: every provider a thread can run on (models, efforts, sign-in state, worktree support), the model-picker preferences, and whether each supported CLI's program is installed on this machine.
- `action: "get_route"`: a thread's provider, model and reasoning effort (this thread unless `thread_id` names another of the person's threads), with the providers it could switch to.

To register CLIs installed since ZLO started, or to switch a thread's provider/model/effort, use `zlo_cli_manager_change` (the person approves each call).

For ZLO's own settings (models, profiles, permissions, skills, notifications), use `zlo_settings`.
