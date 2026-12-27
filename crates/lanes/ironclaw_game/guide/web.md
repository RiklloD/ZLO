# A game in a browser

`action=setup` puts `zlo/zlo-game.js` into the page, before everything else. That alone gives: pause, single steps, slow motion, input that is written down and played again, console and errors, frame times, pictures, a bad network. PixiJS (`globalThis.__PIXI_APP__ = app`), three.js (by itself) and Phaser (`ZLO.phaser(game)`) also give their entities.

The rest the game tells, once, after it is ready:

```js
const ZLO = globalThis.ZLO ?? { linked: false, tune: (_, value) => value, event() {}, time: (_, work) => work(), game() {} };

ZLO.game({
  name: 'My game', canvas, width: 1280, height: 720,   // the size entities are told in
  schema: 3,                       // raise it whenever the form of the state changes
  scene: () => current.name,  goto: name => load(name),
  snapshot: () => state,           // plain data: everything that decides what happens next
  restore: s => { state = s; },    // and back
  restart: seed => begin(),
  entities: () => units.map(u => ({ id: u.id, type: u.kind, name: u.name, x: u.left, y: u.top, w: u.w, h: u.h,
    texture: u.sheet, animation: u.anim, source: 'src/units.js', state: { hp: u.hp, buffs: u.buffs } })),
  inspect: id => everythingAbout(id),      // optional: more than `state` shows
  shared: s => s.match,                    // multiplayer: what every client must agree on
  actions: { giveGold: a => gold += a.n }, // for tests: input kind=action
});
```

- **Numbers that decide how it feels** are read with `ZLO.tune('Heavy attack.hit stop', 65, { max: 200, unit: 'ms' })`, every frame. The person turns them while playing; `tune_apply` writes the value back into that very call, so give a plain number there. `{ choices: ['a','b'] }`, `true`/`false` and `'#ffcc00'` work too.
- **Things that happen**: `ZLO.event('hit', 'Knight hits Rat for 12', { damage: 12, by: 'k1' })`. They are the timeline, and what a replay is compared by. Name them by what a player would say.
- **Where time goes**: `ZLO.time('ai', () => think())`.
- Linked, the game runs in steps of 1/60 s and `Math.random`, `performance.now`, `Date.now` and timers follow the bridge. Keep game state out of promises and workers, or it cannot go back.
- For a release leave out the script tag; the line with `??` keeps the game running.
