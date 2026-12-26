# Contract: Blood scripts (code mode and automations without a model)

**Status:** first version, 2026-12-25 · **Types:** `ironclaw_host_api::script` ·
**How it came to be:** [`docs/internal/plans/2026-12-25-blood-scripts.md`](../../plans/2026-12-25-blood-scripts.md)

A script is a short program in Blood that an agent or the person writes so that work needs no
model. An agent runs one in its turn (`zlo_script`), or an automation carries one in place of a
prompt (`t3_schedule` with `script`).

Not to be confused with [`scripts.md`](scripts.md): that is the lane that runs an *extension's*
packaged command in a container (`RuntimeKind::Script`, `ironclaw_sandbox`).

## Owners

| Part | Owner | Never does |
|---|---|---|
| Compiling, the program cache, the box, the line protocol, the `zlo` SDK and its guide | `crates/lanes/ironclaw_script` | Decide what a program may reach |
| The tool, uses, runs, kept state, triggers, pausing and repair | `crates/domains/ironclaw_orchestrator/src/scripts/` | Compile, open a socket, call a plugin |
| HTTP | `ironclaw_script::HttpScriptOps` over `ironclaw_network` | Reach a host outside the call's policy |
| Plugin tools, the inbox, notes | `ironclaw_assistant::orchestration::ProductScriptOps` | Go around `PluginHost` or `ProductSurface` |
| Asking the person, for CLI agents | `ironclaw_cli_providers::script_approval`, on ZLO's own MCP route | Show a program in part |
| Asking the person, for ZLO's own loop | the synthetic approval gate; the program is in the request's reason (`ironclaw_capabilities::add_capability_input_display_hint`) | Show a program in part |
| Wiring | `ironclaw_composition::modules::scripts` | Own any of the above |

## Invariants

1. **A program reaches nothing by itself.** Its package has `caps: []` and no `ffi`, its process
   has an empty environment, limits, and an OS sandbox where the system has one. Every effect is a
   call its `ScriptHost` answers or refuses. The compiler is one of the layers, not the boundary:
   Blood's ownership checker has known gaps.
2. **What it may reach is fixed when it is approved.** A program's uses are what its text spells
   out plus what was passed as `uses`. Something it works out at run time is refused with
   `not_declared`. Data a script reads never widens them.
3. **The person approves the whole program.** No surface that asks may cut it. Reading actions
   (`guide`, `tools`, `check`) do not ask. A stored program was approved with its uses: running it
   by hand or switching it on again is no new program, and asks only as that agent's other calls do.
4. **An unattended run never stores, changes or switches on a script automation**, and a script
   never gives an automation a script. The repair of a broken one is proposed to the person.
5. **A script calls no tool that always asks**, and never `zlo_script`, `t3_request_secret` or
   `t3_environment_link`.
6. **An event automation never follows a turn nobody started by hand**, so one that wakes an agent
   cannot set itself off. One run wakes at most 5 turns; a wake's text passes the scan every
   unattended prompt passes.
7. **One run at a time per automation.** A slot that comes due meanwhile is let go. A run a restart
   cut is recorded as `cut`, never resumed; what must survive is in `zlo.kv`.
8. **Three failures in a row pause the automation** and wake its thread once.
9. **No run is deleted.** Runs with nothing to say are counted into one quiet row.
10. **Scripts do not cross a link** between computers, neither to run nor to be stored or widened. An automation's script travels with
    configuration sync, switched off, and is switched on by the person there.

11. **Commands run where the thread works**: its own folder, else the workspace its agent's shell
    has (`ScriptOps::shared_folder`).

## What agents are told

An agent that has to look for scripts first has already made the calls one by one, so each is told
when to use one before it starts:

| Who | Where |
|---|---|
| Every agent of every profile, CLI or ZLO's own loop | "Programs instead of turns" in `ironclaw_orchestrator/prompts/delegation.md` (Antigravity's names for the tools: `ironclaw_cli_providers/prompts/antigravity_tools.md`) |
| ZLO's own loop | `zlo_script` is among the tools that are never behind `tool_search` (`CORE_TOOL_NAMES`) |
| Nova | `prompts/nova.md` and the description of `mission_schedule`: she runs no scripts herself (she has no approval cards and no shell), so she has a project set up a watch, and pauses, runs or removes it afterwards like any routine |
| Whoever writes one | `zlo_script` `action=guide`, and the skill `zlo-scripts` |

The guide's whole programs are compiled by `ironclaw_script/tests/scripts.rs`: an example that does
not compile teaches every script wrong.

## Changing it

- A new operation needs its line in `crates/domains/ironclaw_orchestrator/src/scripts/uses.rs` (what it must declare), a provider that
  `handles` it, a function in `sdk/zlo/api.blood`, and its place in `sdk/guide/`.
- A new SDK function that reaches something must be known to the inference in `crates/domains/ironclaw_orchestrator/src/scripts/uses.rs`, or
  every script that calls it is refused.
- The protocol is internal: SDK and lane ship in one binary and are versioned by the SDK digest.
