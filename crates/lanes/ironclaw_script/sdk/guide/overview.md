# ZLO scripts

A script is a short program in Blood, a compiled language that reads like Rust without lifetimes. You write the body; ZLO compiles it, runs it in a closed box and answers its calls. Functions come from `zlo.`, there are no imports.

## Ten rules

1. `let x = ...` is mutable. Assign again with `x = ...`. No `let mut`, no `var`, no semicolons needed.
2. **A `?` goes after every call that can fail** (marked `?` below), and only after those: `zlo.sh("ls")?`, but `zlo.out(x)`.
3. Texts: `"$name"` and `"${pr.str("title")}"`. No `+`. A dollar sign is `$$`.
4. Whole numbers need a type where nothing gives one: `let n: i64 = 0`, `.set("n", 1i64)`.
5. JSON reads never fail: `j.str("k")` is `""`, `j.int("k")` is 0, `j.at("k")` is null when missing.
6. `.len()` is a `u64`; `zlo` numbers are `i64`. Convert with `.to_i64()`, `.to_u64()`.
7. `if` and `match` take no parentheses. Bind a closure's result first: `let bad = xs.filter { x => x.int("n") > 3 }`, then `if bad.len() > 0 { }`.
8. A closure `{ x => ... }` cannot use `?`. Use a `for` loop when the body makes calls.
9. To keep a loop variable in a list, copy it: `names.push(name.clone())`. What a function returned needs no copy.
10. No `null`, no exceptions, no `async`. Stop early with `return`; fail with `fail zlo.Failed { code: "no_branch", message: "..." }`.

## Functions

| | |
|---|---|
| answer | `zlo.out(any)` (last one counts), `zlo.say(text)` (adds a line), `zlo.log(text)` |
| input | `zlo.input()` |
| commands | `zlo.sh(cmd)?` → `.code .stdout .stderr .ok()` · `zlo.sh_ok(cmd)?` → stdout, fails if the code is not 0 · `zlo.sh_json(cmd)?` · `zlo.quote(text)` |
| web | `zlo.get(url)?` → `.status .body .ok() .json()?` · `zlo.get_json(url)?` · `zlo.post_json(url, any)?` · `zlo.http(request)?` |
| tools | `zlo.tool(name, input)?` · `zlo.tools(query)?` |
| JSON | `zlo.obj().set(k, v)` · `zlo.list()`, `l.push(v)` · `zlo.parse(text)?` · `j.at(k) .str(k) .int(k) .num(k) .bool(k) .has(k) .items() .to_text()` |
| state | `zlo.kv_get(k)?` `zlo.kv_set(k, v)?` · `zlo.changed(k, v)?` · `zlo.once(k)?` |
| time, ms | `zlo.now()?` → `.ms .local .hour() .weekday()` · `zlo.minutes(5)` · `zlo.parse_time(iso)?` · `zlo.sleep(ms)?` |
| many at once | `let b = zlo.batch()`, `b.add(zlo.get_call(url))`, `b.run()?` |
| a model | `zlo.ask(prompt)?` → its answer |
| person | `zlo.notify(title, body)?` · `zlo.inbox()?` · `zlo.snooze(thread, until_ms)?` |
| automation | `zlo.wake(message)?` · `zlo.again(ms)?` · `zlo.stop(reason)?` |

## Three programs

Join and filter, answer only what matters:

```blood
let prs = zlo.sh_json("gh pr list --author @me --json number,title,statusCheckRollup")?
let red = zlo.list()
for pr in prs.items() {
    let bad = pr.at("statusCheckRollup").items().filter { c => c.str("conclusion") == "FAILURE" }
    if bad.len() > 0 {
        red.push(zlo.obj().set("pr", pr.int("number")).set("check", bad[0].str("name")))
    }
}
zlo.out(red)
```

Watch, and wake an agent only on a change (an automation):

```blood
let page = zlo.get("https://example.com/status")?
if !page.ok() {
    zlo.log("answered ${page.status}")
    return
}
if zlo.changed("status", page.body)? {
    zlo.wake("The status page changed. See https://example.com/status and tell me what is new.")?
}
```

Carry on after a failure:

```blood
let names: Vec<str> = []
for repo in zlo.input().at("repos").items() {
    let r = zlo.sh("gh repo view ${zlo.quote(repo.as_str())} --json name")?
    if r.ok() { names.push(repo.as_str()) } else { zlo.log("no ${repo}: ${r.stderr}") }
}
zlo.out(names)
```

## Uses

Commands, tools and hosts written out in the script are declared by themselves. For a tool or address worked out while it runs, pass `uses: ["http:*"]` or `["tool:<name>"]` beside `code`.

More: `guide` with topic `api`, `json`, `language`, `examples` or `automations`.
