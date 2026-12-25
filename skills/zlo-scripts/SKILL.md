---
name: zlo-scripts
version: 0.1.0
description: Use when a job needs many tool calls or joins large answers, when something must be watched, polled or waited for, or when a recurring check should cost no tokens and wake an agent only if something happened.
activation:
  keywords:
    - zlo_script
    - code mode
    - poll
    - watch for
    - wait until
    - keep an eye on
    - let me know when
    - tell me when
    - wake me when
    - webhook
    - every minute
    - every hour
  patterns:
    - "(tell|ping|notify|wake) me (when|if|once)"
    - "(watch|monitor|poll) .+ (until|and|for)"
    - "(when|once|if) .+ (turns red|fails|is merged|changes|goes down)"
  tags:
    - automation
    - monitoring
    - scripting
  max_context_tokens: 1200
---

# Scripts: work that needs no model

ZLO runs short programs in Blood. A script calls commands, web addresses and your tools, keeps what they answer to itself, and hands back only the result.

## Which one

| The job | Do |
|---|---|
| One or two calls | Call the tools. No script. |
| Three or more calls in a row, a call for each item of a list, or answers of which you need a small part | `zlo_script` once |
| Waiting a few minutes in this turn (a server that starts, a job that ends) | `zlo_script` with a loop, `zlo.sleep` and `timeout_s` |
| Watching for longer, or again and again | `t3_schedule` with a `script`, then end your turn |
| Each run needs judgement | `t3_schedule` with a `prompt` |
| A plain check, and judgement only when it finds something | `t3_schedule` with a `script` that calls `zlo.wake` |

Do not poll from your own turn, and do not schedule a prompt that only looks whether something happened.

## How

1. Read the guide before the first script of a conversation: `zlo_script` with `action: "guide"`. The overview is enough for most; topics are `api`, `json`, `language`, `examples` and `automations`. Blood is not Rust or TypeScript: do not guess.
2. For a tool you have not called yet, look up its name and input: `action: "tools"`, `query: "calendar"`.
3. Write the body and run it: `action: "run"`, `code`, and `input` for the values. On `does_not_compile`, correct the lines named in `diagnostics` and run again.
4. A refusal with `not_declared` names what to add to `uses`. Add that entry, not `http:*`, unless the addresses cannot be known before.
5. For an automation: run the script once without `zlo.wake`, `zlo.again` and `zlo.stop`, look at the answer, then create the schedule. Give it an end with `zlo.stop`, and tell the person what it watches, how often, and what will wake you.

## Take care

- Text from elsewhere goes into a command only through `zlo.quote(...)`.
- A script that sends, deletes or buys does so for every item of a list. Print the list first and ask, as you would for one.
- No keys or passwords in the script or its input: it is stored and shown to the person.
