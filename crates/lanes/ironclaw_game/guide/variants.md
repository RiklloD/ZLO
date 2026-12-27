# Playable variants

When it is a matter of taste ("make the movement more satisfying"), do not choose for the person: make two or three directions that truly differ, and let them play.

- **Numbers alone**: `variant_add label="Weighty" direction="slow start, long glide" params={"Player.acceleration":900,"Player.friction":4}`. Ready at once.
- **Other code**: `variant_add label="Dash cancel" direction="…"` makes a working copy on the branch `game/dash-cancel` and answers its `path`. Work there, commit there, then `variant_add label="Dash cancel" ready=true`. With several, give each to an agent of its own (`t3_delegate`) with the path in its brief.

Hold to one question per set, and give each a direction in words a player understands. `play variant=weighty` starts one; the person switches with 1 to 9 over the picture, `⌘1`… in the game.

Then listen: "the acceleration of B, the stopping of A". Bring the parts together in the game's own folder, `check`, `ready`, and take the rest away with `variant_remove` once they said so. A copy with work nobody committed is kept.
