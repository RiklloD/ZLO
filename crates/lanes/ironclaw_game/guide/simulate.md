# Many matches without a picture

Put the rules where they need no picture, and let `zlo/headless.mjs` offer them:

```js
export function play({ seed, params }) { … return { winner: 0, turns: 14, sides: [{ picks: ['knight', 'healer'], damage: 210 }, { picks: ['rat'] }] }; }
export function create({ seed, params }) { return { input(e) {}, step(ms) {}, snapshot() {}, restore(state) {}, events() { return [] }, order(op, args) {} }; }
```

`play` is one whole match by bots. `create` is a game steered step by step, for tests made of moments; `order` is a `restart` or a `scene` (`args.name`) that lies in one. `params` are values by the names of `ZLO.tune`. `Math.random` follows the seed. A game in another language names a command as `simulate` in `zlo/game.json`; it is given `--runs N --seed S --params FILE.json` and prints one JSON object per match.

A match: `winner` (the number or `name` of a side, `null` for a draw), `sides` with `picks` (units, cards, weapons: whatever is chosen) and numbers, and any numbers and words beside them (`turns`, `gold_at_5`, `map`, `killed_by`).

`simulate runs=2000 question="Is the hammer too strong?"` answers win and pick rates with the range the true value lies in, pairs that win more than their parts, the advantage of a seat, spreads of every number for winners and losers, and what stands out.

**Finding a better balance.** Give candidates; all play the same seeds:

`simulate runs=2000 title="Hammer" candidates=[{"name":"slower","params":{"Hammer.windup":330}},{"name":"weaker","params":{"Hammer.damage":40}}]`

Each comes back with what it changed against the game as it is (`against`). Tell the person the trade, not only the winner, and let them play the best two as variants (`variant_add … params={…}`). Bots are not players: a pick can be weak in their hands and strong in a person's.
