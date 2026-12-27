# Moments

The last minute of play is always held (`record_seconds` in `zlo/game.json`): a snapshot each second, every input, every event, small pictures.

- `capture title="Dies with a shield" seconds=12` cuts the end of it out and keeps it in `zlo/moments/`. The person does the same with K, or by pointing at something.
- `moment moment=m-…` shows it: events, inputs, pictures (read them), the state at both ends with `full=true`.
- `replay moment=m-…` goes back to its first state in the code as it is now, presses the same keys in the same steps, and answers `same: true`, or what differs by path (`units.0.hp`) and by kind of event. The number of events of each kind is always compared. `compared: "events"` means the game tells no state, so nothing else was: that is weak proof.
- `restore at=…` takes the running game back to a time of the recording and holds it there. From there `input` branches off.

**Why did that happen?** `events from=… to=…` in the order they came, `restore` to just before, `step frames=1` with `inspect` until the number is wrong, then the code.

**A test of it.** With `zlo/headless.mjs` (topic `simulate`) a moment plays without a picture:

`moment_test moment=m-… expect=[{"path":"units.3.hp","op":">","value":0},{"event":"death","never":true}]`

`path` goes through lists by place or by `id`; `op` is `==`, `!=`, `>`, `<`, `>=`, `<=` or `near`. An event takes `never`, `times`, `at_least`, and `text` to be told apart. Write what should be true, see it fail in the old code, then fix the code: `check` runs it from then on. Then `moment_resolve`.
