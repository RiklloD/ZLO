---
name: zlo-games
version: 0.1.0
description: Use when the work is on a game that runs on this computer (browser, Godot, Bevy, Unity, Unreal), such as starting a new one, changing how it plays or feels, finding a bug seen while playing, playtesting, balancing, frame drops, multiplayer desync, or its art and sound.
activation:
  keywords:
    - zlo_game
    - video game
    - gameplay
    - playtest
    - game feel
    - pixijs
    - phaser
    - three.js
    - godot
    - bevy
    - unity
    - unreal
    - hitbox
    - frame drops
    - desync
    - boss fight
    - platformer
    - roguelike
  patterns:
    - "(make|build|start|create) .*\\bgame\\b"
    - "(balance|playtest|tune|rebalance) .+"
    - "(hero|weapon|enemy|enemies|boss|level|wave|combat) .*(feels?|too (strong|weak|slow|fast|easy|hard))"
  tags:
    - games
    - playtesting
    - balancing
  max_context_tokens: 1400
---

# Games: play it, do not guess

`zlo_game` links you to the running game. Its entities, state, clock, input and the last minute of play are a call away, so do not work from the code or a screenshot alone.

## Which way

| The job | Do |
|---|---|
| Nothing there yet | `action=new name="…"`: a playable arena with everything linked. Then make it theirs |
| A game ZLO does not know | `action=setup` in its folder, then tell it of entities and state (`guide topic=web` or `engines`) |
| "That felt wrong" | `events`, `inspect`, and `replay` of the moment they kept, before you read any code |
| A bug seen while playing | `replay moment=…`, `step` to where the number goes wrong, fix, `moment_test`, `replay` again |
| "Too strong", "too hard" | `simulate` with candidates; say what the numbers do not know |
| "Make it feel heavier" | Put the numbers behind `ZLO.tune`, try values with `tune`, let the person turn them |
| Two good ideas | `variant_add` for each, so that they play both |
| Slow | `profile`, the largest span first, `profile` again with the same scene |
| Playtest | `guide topic=playtest`. A finding needs the moment it happened in |

## How

1. `action=status`, then `action=guide` once in a conversation: the overview, and the topic you need.
2. `action=play` starts it without a window. If it runs already, the person may be playing: look, but hold or restart it only when they asked for something that needs it.
3. After a change the game loads itself again and stays where it was. Prove the change: `replay` of the moment, and `check`.
4. `action=ready note="…"` puts "Try changes" before the person. Say in one or two sentences what is different, not how you did it.

## Take care

- `action=design` holds what the game is meant to be. A change that contradicts a rule there is the person's to decide.
- An asset gets its origin and licence with `asset_note` when you add it, not later.
- Whether it is fun is theirs to judge. Simulations show who wins, not who enjoys it.
