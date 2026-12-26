# Automations

An automation is a schedule that carries a script in place of a prompt. It runs with nobody watching and costs no tokens until it calls `zlo.wake` or `zlo.ask`.

## Make one

Try the script first with `zlo_script` (`again`, `stop` and `wake` fail there: leave them for last), then `t3_schedule` with `action: "create"`, `title`, `script`, `schedule`, and as needed `input` (any JSON) and `uses`. `script` and `prompt` exclude each other. A script that does not compile is refused with what is wrong in it.

| `schedule` | Runs |
|---|---|
| `{type: "interval", everyMs: 60000}` | every so often, from 5000 ms up |
| `{type: "fixed_time", timeOfDay: "09:00", weekdays: [1,2,3,4,5]}` | at that time (0 is Sunday here) |
| `{type: "cron", expression: "0 9 * * MON-FRI"}` | as cron says |
| `{type: "webhook"}` | for each request to its address |
| `{type: "event", on: "turn_completed"}` | when a turn ends; also `"turn_stopped"`, and `thread` for one thread only |
| `{type: "manual"}` | by hand, or when the script asks with `zlo.again` |

## What a run is given

`zlo.input()` is

```json
{
  "trigger": "interval",
  "at": 1766650000000,
  "automation": {"id": "...", "title": "..."},
  "args": {"branch": "main"},
  "webhook": {"method": "POST", "path": "...", "headers": {}, "query": {}, "body": {}},
  "event": {"kind": "turn_completed", "thread": "...", "title": "..."}
}
```

`args` is the schedule's `input`. `webhook` and `event` are there only for those triggers. In code mode `zlo.input()` is the `input` itself, without `args`.

## Again, stop, wake

- `zlo.wake(message)?` starts a turn of the automation's agent with your message. The agent sees only that message: write what happened, where, the few lines that matter, and what to do. Wake for something to do, never to report that all is well.
- `zlo.again(ms)?` runs it again after that time, unless the schedule runs it sooner. A script that also slows itself down (often while something moves, seldom when it is quiet) needs the schedule `{type: "manual"}`: start it once with `run_now`.
- `zlo.stop(reason)?` switches the automation off. The script goes on after it, so `return` if it should not. Every watch needs an end: stop when the pull request is merged or the date has passed.

## Remember

Each run starts fresh; what must last goes into the state, which belongs to this automation.

```blood
if zlo.changed("version", zlo.get_json("https://example.com/v.json")?.str("version"))? { zlo.notify("A new version", "")? }
if zlo.once("pr 128 red")? { zlo.wake("PR 128 is red.")? }
let tries = zlo.kv_get("tries")?.as_int() + 1
zlo.kv_set("tries", tries)?
```

`changed` is false on the first run: it has nothing to compare with yet. `once` is marked before what follows it: when the call after it may fail and must be tried again, use `kv_get` first and `kv_set` last.

## When it fails

- A failed run is kept with its log and message. After 3 failures in a row the automation pauses and its agent is woken once to repair it.
- So let real trouble fail, and carry on over what passes by itself: `let r = zlo.get(url) catch { zlo.Failed { message, .. } => { zlo.log(message); return } }`.
- One run at a time. A slot that comes due while a run still works is let go.
- A run cut off by a restart is not continued; the next one starts from the top. Do the same thing twice safely.
- A turn started by an automation sets off no event, so a script cannot wake itself in circles.
- A quiet run (no answer, no log, no wake) is folded into the one before it: log what changed, not that nothing did.
