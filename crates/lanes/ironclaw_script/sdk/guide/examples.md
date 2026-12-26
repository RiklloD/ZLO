# Examples

Each is a whole script. The first line says how it is meant to run.

## 1. A CI run turns red: wake the agent

Automation, every minute. Input: `{"branch": "main"}`.

```blood
let branch = zlo.input().at("args").str("branch")
let runs = zlo.sh_json("gh run list --branch ${zlo.quote(branch)} --limit 1 --json databaseId,status,conclusion,url")?
let run = runs.nth(0)
if run.str("status") != "completed" { return }
if !zlo.once("run ${run.str("databaseId")}")? { return }
if run.str("conclusion") == "failure" {
    let trace = zlo.sh("gh run view ${run.int("databaseId")} --log-failed | tail -n 80")?
    zlo.wake("CI failed on $branch: ${run.str("url")}\n\nEnd of the log:\n${trace.stdout}\n\nFind the cause and fix it.")?
}
```

## 2. A meeting moves: move the snooze with it

Automation, every five minutes. Input: `{"event": "<event id>", "thread": "<thread id>"}`.

```blood
let args = zlo.input().at("args")
let answer = zlo.tool("google-calendar.get_event", zlo.obj().set("event_id", args.str("event")))?
// Some tools wrap what they answer: look at one answer before you write the script.
let event = if answer.has("event") { answer.at("event") } else { answer.clone() }
let start = zlo.parse_time(event.at("start").str("dateTime"))?
if start < zlo.now()?.ms {
    zlo.stop("the meeting has begun")?
    return
}
if zlo.kv_get("start")?.as_int() != start {
    zlo.snooze(args.str("thread"), start - zlo.minutes(10))?
    zlo.kv_set("start", start)?
}
```

## 3. A page changed: tell the person, no model

Automation, every hour.

```blood
let page = zlo.get("https://example.com/pricing")?
if !page.ok() { return }
// Compare what matters, not the whole page, or every advert is a change.
let prices: Vec<str> = []
for line in page.body.lines() {
    if line.contains("CHF") { prices.push(line.trim()) }
}
let now = std.text.join(prices, "\n")
if zlo.changed("prices", now)? { zlo.notify("The prices changed", now)? }
```

## 4. Join two sources

Run once.

```blood
let issues = zlo.sh_json("gh issue list --json number,title,assignees --limit 200")?
let branches = zlo.sh_ok("git branch -r --format '%(refname:short)'")?
let idle = zlo.list()
for issue in issues.items() {
    let number = issue.int("number")
    if issue.at("assignees").len() > 0 && !branches.contains("issue-$number") {
        let who = issue.at("assignees").nth(0).str("login")
        idle.push(zlo.obj().set("issue", number).set("title", issue.str("title")).set("who", who))
    }
}
zlo.out(idle)
```

## 5. Many pages side by side

Run once. Input: `{"packages": ["react", "vue"]}`. The registry's address stands in the script, so its host is declared by itself.

```blood
let names = zlo.input().at("packages").items()
let b = zlo.batch()
for name in names { b.add(zlo.get_call("https://registry.npmjs.org/$name/latest")) }
let answers = b.run()?
let versions = zlo.obj()
for i in 0..names.len() {
    let got = answers[i]
    if got.ok() && got.value.int("status") == 200 {
        versions.put(names[i].as_str(), got.body_json().str("version"))
    } else {
        zlo.log("${names[i]}: ${got.message}")
    }
}
zlo.out(versions)
```

## 6. A webhook

Automation with a webhook. A deploy service posts `{"state": "failed", "service": "api", "url": "..."}`.

```blood
let hook = zlo.input().at("webhook")
let body = hook.at("body")
let service = body.str("service")
match body.str("state") {
    "failed" => zlo.wake("The deploy of $service failed: ${body.str("url")}. Find out why.")?,
    "succeeded" => {
        if zlo.kv_get("last $service")?.as_str() == "failed" { zlo.notify("$service is up again", body.str("url"))? }
    }
    _ => zlo.log("nothing to do for ${body.str("state")}")
}
zlo.kv_set("last $service", body.str("state"))?
```

## 7. A loop that sets its own pace

Automation with the schedule `{type: "manual"}`: it runs when started, then as often as it asks for.

```blood
let r = zlo.sh_json("gh pr view 128 --json state,mergeStateStatus,url")?
if r.str("state") == "MERGED" {
    zlo.notify("PR 128 is merged", r.str("url"))?
    zlo.stop("merged")?
    return
}
if r.str("mergeStateStatus") == "BEHIND" && zlo.once("behind")? {
    zlo.wake("PR 128 is behind its base branch. Update it.")?
}
// Often while people work, seldom at night.
let hour = zlo.now()?.hour()
let pause = if hour >= 8 && hour < 20 { zlo.minutes(2) } else { zlo.minutes(30) }
zlo.again(pause)?
```

## 8. A model for the hard part only

Run once, with `timeout_s: 600`. The script gathers and sorts, the model judges, the script checks.

```blood
let commits = zlo.sh_ok("git log --since=1.week --format='%h %s'")?
if commits.is_empty() {
    zlo.say("no commits this week")
    return
}
let said = zlo.ask("Sort these commits into features, fixes and chores. Answer only with JSON such as {\"features\": [\"abc123\"], \"fixes\": [], \"chores\": []}.\n\n$commits")?
let groups = zlo.find_json(said)?
for kind in ["features", "fixes"] {
    zlo.say("$kind: ${groups.at(kind).len()}")
    for hash in groups.at(kind).items() {
        // A hash the model made up is not in the log.
        for line in commits.lines() {
            if line.starts_with(hash.as_str()) && !hash.as_str().is_empty() { zlo.say("- $line") }
        }
    }
}
```

## 9. Tidy the inbox

Automation, every morning.

```blood
let old = zlo.now()?.ms - zlo.days(7)
let count: i64 = 0
for row in zlo.inbox()?.items() {
    if row.str("state") == "inbox" && row.str("status") == "done" && row.int("last_activity_at") < old {
        zlo.settle(row.str("thread_id"))?
        count += 1
    }
}
if count > 0 { zlo.log("settled $count threads") }
```

## 10. Wait for something in the middle of a turn

Run once, with `timeout_s: 600`: one call in place of twenty checks.

```blood
for _ in 0..50 {
    let r = zlo.sh("curl -sf http://localhost:8080/health")?
    if r.ok() {
        zlo.say("up")
        return
    }
    zlo.sleep(zlo.seconds(5))?
}
fail zlo.Failed { code: "not_up", message: "the server did not answer in four minutes" }
```
