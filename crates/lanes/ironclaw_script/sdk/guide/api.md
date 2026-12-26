# API

Every function that shows `?` can fail with `zlo.Failed { code, message }`. `any` is a text, number, bool, `zlo.Json`, `Vec` or `Option` of those, or a struct with `@derive(std.Json)`.

## In and out

- `zlo.input() -> zlo.Json`: what the run was started with; null when nothing was.
- `zlo.out(value: any)`: the run's answer. The last one counts, also after a failure. At most 64 KB.
- `zlo.say(text: str)`: adds a line to an answer in words. Use `out` or `say` in one script, not both.
- `zlo.log(text: str)`: a line for the log, not the answer.

None of these four takes a `?`.

## Commands

They run in the thread's folder.

- `zlo.sh(command: str)? -> zlo.Ran` with `code: i64`, `stdout: str`, `stderr: str`, `timed_out: bool`, `ok() -> bool`. A code other than 0 is not a failure.
- `zlo.sh_within(command: str, limit_ms: i64)? -> zlo.Ran`
- `zlo.sh_ok(command: str)? -> str`: stdout without its last line break; fails with `command_failed` when the code is not 0.
- `zlo.sh_json(command: str)? -> zlo.Json`
- `zlo.quote(text: str) -> str`: one word for the shell. Use it for all text from elsewhere: `"git log ${zlo.quote(branch)}"`.

## Web

- `zlo.get(url: str)? -> zlo.Reply` with `status: i64`, `headers: zlo.Json`, `body: str`, `ok() -> bool` (200 to 299), `json()? -> zlo.Json`. A 404 is not a failure.
- `zlo.get_json(url: str)? -> zlo.Json`: another status than 200 to 299 fails with `http_404` and so on.
- `zlo.post_json(url: str, body: any)? -> zlo.Json`: the answer, as a text when it is not JSON.
- `zlo.http(request: zlo.Json)? -> zlo.Reply`: `url`, and `method`, `headers` (an object), `body` (a text, or JSON).

```blood
let r = zlo.http(zlo.obj()
    .set("method", "PATCH")
    .set("url", "https://api.example.com/items/7")
    .set("headers", zlo.obj().set("accept", "application/json"))
    .set("body", zlo.obj().set("done", true)))?
```

## Tools

- `zlo.tool(name: str, input: any)? -> zlo.Json`: a T3 tool by its bare name (`t3_thread`, never `mcp__...`) or a tool of your thread's plugins (`google-calendar.get_event`): what `action: "tools"` lists. Your harness's own tools (Read, Bash) are not there: use `zlo.sh` and `zlo.get`.
- `zlo.tools(query: str)? -> zlo.Json`: a list of `{name, description, input_schema}`. Look schemas up before you write the script: `zlo_script` with `action: "tools"`.
- `zlo.ask(prompt: str)? -> str`: a fresh agent does the prompt and answers. It knows nothing else, costs tokens and takes from seconds to minutes: raise `timeout_s`.
- `zlo.find_json(text: str)? -> zlo.Json`: the JSON inside a model's answer, without the words or the code fence around it.

A script cannot call `zlo_script`, `t3_request_secret` or `t3_environment_link`.

## Many calls at once

`zlo.batch()` collects calls, `run()` makes them side by side and answers in order.

- `b.add(call)` with `zlo.sh_call(command)`, `zlo.get_call(url)`, `zlo.http_call(request)`, `zlo.tool_call(name, input)`; `b.len() -> u64`
- `b.run()? -> Vec<zlo.Got>`: each with `ok() -> bool`, `value: zlo.Json`, `code: str`, `message: str`, `body_json() -> zlo.Json` (for web calls). One that fails does not stop the others.
- `value` is raw: `value.str("stdout")` and `value.int("code")` for a command, `value.int("status")` and `value.str("body")` for a page, the tool's answer for a tool.

## State

Kept per automation from run to run.

- `zlo.kv_get(key: str)? -> zlo.Json` (null when never set), `zlo.kv_set(key: str, value: any)?`, `zlo.kv_delete(key: str)?`, `zlo.kv_all()? -> zlo.Json`
- `zlo.changed(key: str, value: any)? -> bool`: differs from the value of the last run, and keeps it. False the first time.
- `zlo.once(key: str)? -> bool`: true the first time for this key, false ever after: "tell me once for each pull request".

## Time

All durations and moments are milliseconds in an `i64`.

- `zlo.now()? -> zlo.Time` with `ms`, `iso` (UTC), `local` (`2026-12-25T09:30:00`, the person's clock), `offset_minutes`, `date() -> str`, `hour() -> i64`, `weekday() -> i64` (1 Monday to 7 Sunday)
- `zlo.seconds(n) minutes(n) hours(n) days(n) -> i64`, each written `zlo.minutes(5)`
- `zlo.parse_time(text: str)? -> i64`: `2026-12-25T09:00:00+01:00` or `2026-12-25`
- `zlo.iso(ms: i64) -> str`
- `zlo.sleep(ms: i64)?`: counts against the run's time. Between checks minutes apart, use `zlo.again`.

## The person

- `zlo.notify(title: str, body: str)?`: a notice in their inbox. At most 120 and 500 characters.
- `zlo.inbox()? -> zlo.Json`: rows with `thread_id`, `title`, `state` (`inbox`, `working`, `pinned`, `snoozed`, `settled`), `status` (`done`, `needs_input`, `failed`, ...), `last_activity_at`, `snooze_until`
- `zlo.snooze(thread: str, until_ms: i64)?`, `zlo.unsnooze(thread)?`, `zlo.settle(thread)?`, `zlo.unsettle(thread)?`, `zlo.inbox_pin(thread)?`, `zlo.inbox_unpin(thread)?`

## Automations

- `zlo.wake(message: str)?`, `zlo.again(in_ms: i64)?`, `zlo.stop(reason: str)?`. See the topic `automations`. In a script you run yourself they fail with `not_an_automation`.

## Failures

A `?` that fails ends the script: the run failed, with that code and message. Common codes: `not_declared` (the message names the entry for `uses`), `unavailable`, `command_failed`, `http_...`, `not_json`, `missing`, `not_an_automation`. To carry on instead:

```blood
let page = zlo.get(url) catch { zlo.Failed { code, message } => {
    zlo.log("${code}: ${message}")
    return
} }
let text = zlo.sh_ok("git describe") ?? "no tag"
```

## Limits

2000 calls a run, 64 calls together in one step of a batch (a longer batch is split), 4 MB an answer, 120 seconds unless you pass `timeout_s` (at most 600).
