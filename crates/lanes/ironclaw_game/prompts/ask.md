The person is playing {name} (game `{id}`, in `{dir}`) and said this while pointing at the running game:

> {text}

What they pointed at, as the game knows it:

```json
{selection}
```

{moment}

How to go about it:

1. Look before you change: `zlo_game` action=inspect and action=events tell you what the state and the last seconds were, action=shot shows what the player sees, action=design holds what the game is meant to be. `likely_files` and `source` name where to read first.
2. Make the change in the code. Give numbers that decide how it feels a name with `ZLO.tune`, so the person can turn them while they play.
3. Play it: the game loads your change by itself. {replay} Check that nothing else broke (action=check).
4. Say what you changed in one or two plain sentences with action=ready, so the person gets "Try changes" in the game. A rule of the design that your change contradicts is theirs to decide: say so instead of changing the rule.
