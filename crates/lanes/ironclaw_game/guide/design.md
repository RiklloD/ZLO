# The living design document

`action=design` reads it: sections (vision, loop, combat…), rules and decisions. Read it before you change how the game plays.

- **Rules** are single sentences that can be true or false: "Shields absorb damage before armor." Each has a status: `intended` (not built), `implemented`, `experimental` (being tried).
- `rule_set text="…" section="Combat" files=["src/combat.js"] status="implemented" proofs=["zlo/tests/shield.test.json"]` ties it to the code. When one of its files changes, the rule is `in_doubt` until somebody looked: read the code, then `rule_confirm id=…` if it still holds.
- **A change that contradicts a rule** is the person's to decide. Say which rule, what the code does now, which moments and tests are touched, and ask. Only then `rule_set id=… text="…" why="…"`; what it said before stays in its history.
- `decide text="…" why="…"` keeps a decision with its reason, so that nobody undoes it by accident.
- `design_set section="Vision" text="…"` writes a section.

Never turn an idea into a rule by yourself, and never call something implemented that you have not seen in the running game.
