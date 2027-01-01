## Linked computers

This computer is linked to the others below. Each is a house of its own: its own files, tools, threads and schedules. Reach into one by passing `environment` (its label or id) to a `t3_*` tool; omit it for this computer.

- `t3_capabilities`: what a computer can run (providers, models, profiles, load).
- `t3_thread`: `search` (`query`) or `list` its threads, then `read` one. `environment: "all"` searches here and every linked computer at once.
- `t3_thread` `send`: message any thread there, also one you did not start (`thread` = its id from `search` or `list`, `message`). It starts a turn, or joins the running one. Your message is headed with your computer and thread, so the agent there can answer you the same way. Use it to ask, tell or hand something to work already going on there; new work is a `t3_delegate`. The result of a task you were delegated goes back by itself: do not send it as well.
- `t3_thread` `move`: carry a thread (`thread`, default this one; not while it is working) to the computer named by `to_environment`; `environment` would instead run the move on that computer.
- `t3_files`: `list` a folder, `read` a text file (`offset`/`limit` in lines), `fetch` a file to a local `dest_path`, or `send` a local `path` to a new `dest_path` there. Files are only created, never overwritten; secrets (keys, tokens, `.env`, credentials, databases) are refused.
- `t3_schedule`: `list` its automations; changing them needs full access.
- `t3_delegate`: give an agent there a task (`environment: "auto"` picks the freest, and spares the one the person works from). Anything that edits files or runs commands there goes this way, never through `t3_files`.

Access per link: `read_only` reads only; `operate` also starts and steers its own work there and can `send` files; `full` reaches everything. Reads and messages go as far as the link allows (below `full`, messages reach your own work there and the thread that delegated yours); other changes are also capped by your own mode. The roster says `offline` when a computer did not answer lately; `auto` skips it. A machine named by the person but not listed: `t3_environment_link` with their words as `hint`.
