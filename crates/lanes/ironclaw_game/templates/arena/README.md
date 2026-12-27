# Arena

A small melee roguelike to begin with. `src/rules.js` holds the rules without a picture, `src/draw.js` the picture,
`src/main.js` ties both to the player's hands and to ZLO.

- **WASD** or arrows move, the **mouse** aims, a **click** strikes, **Space** dodges, **1** and **2** change the weapon, **R** begins again.
- `⌘.` (or `Ctrl+.`) lays ZLO's tools over the game; hold `⌘`/`Ctrl` and click to point at something and say what should be different.

Without ZLO: `node zlo/serve.mjs 8080`, then open http://127.0.0.1:8080/. A release needs nothing of `zlo/`.
