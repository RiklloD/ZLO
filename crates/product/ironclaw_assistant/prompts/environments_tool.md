Inspect the computers linked to this ZLO (other machines whose agents this one can run work on). Read-only; runs without asking.

- `action: "list"`: this computer and every linked one (id, label, access, addresses, preference, linked/expiry time, whether the link was revoked), plus this computer's headroom (CPU load, memory, running turns).
- `action: "resources"`: this computer's headroom; with `environment` (a linked computer's id or label), that computer's headroom too.

To link a new computer, call `t3_environment_link` (the person pairs it). To forget a linked computer, use `zlo_environments_forget` (the person approves each call). Pass `environment` to any `t3_*` tool to run it on a linked computer.
