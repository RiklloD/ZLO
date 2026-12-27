# Working on a game with ZLO

`zlo_game` links you to the running game: its entities and their state, its clock, its input, its numbers, the last minute of play. Use it instead of guessing from code or from a screenshot.

A usual round:

1. `action=status`: the game, whether it runs, how it is launched. No game yet: `action=new name="…"` makes a playable arena, `action=setup` takes in the folder you are in.
2. `action=play` starts it without a window and links it. Leave a running game alone: the person may be playing. `confirm_launch` means the folder's command is not known yet: read it, then call again with `command` set to exactly the lines it gives, so that whoever approves the call sees them. The same goes for `simulate`, `check` and `moment_test`.
3. Look: `entities`, `inspect entity=…`, `pick x=0.5 y=0.5`, `events`, `shot` (then read the picture's file).
4. Change the code. The game loads itself again and goes on where it was, when the form of its state (`schema`) stayed the same.
5. Prove it: `replay moment=…` plays a kept moment again and says what came out differently; `check` holds budgets, the design's rules and the tests.
6. `ready note="…"` tells the person in the game itself that there is something to try.

While you act on a held game (`pause`, then `input`), it goes on just as long as your keys take. So you play step by step, with all the time you need between two moves.

Topics: `web` (link a browser game), `engines` (Godot, Bevy, Unity, Unreal), `input`, `moments`, `simulate`, `playtest`, `variants`, `design`, `assets`.

What the person sees of the game is theirs to judge: whether it is fun is not something a simulation says.
