// Ties the rules to the picture, the hands of the player, and ZLO.
import { Picture } from './draw.js';
import { H, Hands, NUMBERS, W, begin, name, step } from './rules.js';

// Without ZLO beside it the game runs all the same.
const ZLO = globalThis.ZLO ?? { linked: false, tune: (_, value) => value, event() {}, time: (_, work) => work(), game() {} };

const canvas = document.getElementById('game');
const picture = new Picture(canvas);
const numbers = {};
const readNumbers = () => { for (const [key, [value, how]] of Object.entries(NUMBERS)) numbers[key] = ZLO.tune(key, value, how); return numbers; };
let hands = new Hands();
let state = begin();

const place = e => { const r = canvas.getBoundingClientRect(); return { x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height, button: e.button }; };
addEventListener('keydown', e => {
  if (e.repeat) return;
  if (e.code === 'KeyR') restart();
  if (e.code === 'Digit1' || e.code === 'Digit2') state.weapon = e.code === 'Digit1' ? 'sword' : 'hammer';
  if (['Space', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight'].includes(e.code)) e.preventDefault();
  hands.input({ k: 'key', type: 'keydown', code: e.code });
});
addEventListener('keyup', e => hands.input({ k: 'key', type: 'keyup', code: e.code }));
addEventListener('blur', () => hands.keys.clear());
canvas.addEventListener('pointermove', e => hands.input({ k: 'pointer', type: 'move', ...place(e) }));
canvas.addEventListener('pointerdown', e => hands.input({ k: 'pointer', type: 'down', ...place(e) }));
canvas.addEventListener('contextmenu', e => e.preventDefault());

function restart(wave = 1) { state = begin({ weapon: state.weapon, wave }); hands = new Hands(); }

const STEP = 1000 / 60;
let last = null, owed = 0;
function frame(now) {
  requestAnimationFrame(frame);
  owed = Math.min(owed + (last === null ? STEP : now - last), 100);
  last = now;
  const n = readNumbers();
  // Whole steps only: the rules come out the same on every screen.
  while (owed >= STEP - 0.01) {
    owed -= STEP;
    const said = ZLO.time('rules', () => step(state, hands.take(state.player), STEP, n));
    for (const e of said) ZLO.event(e.kind, e.text, e.data);
    picture.happened(said, n);
  }
  ZLO.time('picture', () => picture.draw(state, n, STEP));
}
requestAnimationFrame(frame);

ZLO.game({
  name: 'Arena', canvas, width: W, height: H, schema: 1,
  scene: () => (state.over ? `Arena, ${state.over}` : `Arena, wave ${Math.max(state.wave, 1)}`),
  goto: scene => restart(Number(/\d+/.exec(scene)?.[0] ?? 1)),
  restart: () => restart(),
  snapshot: () => state,
  restore(s) { state = s; hands = new Hands(); last = null; owed = 0; },
  entities: () => [
    ...state.enemies.map(e => ({ id: e.id, type: e.type, name: name(e), x: e.x - e.r - 4, y: e.y - e.r - 12, w: e.r * 2 + 8, h: e.r * 2 + 14, source: 'src/rules.js', state: { health: e.hp, doing: e.act ? (e.act.done ? 'recovering' : 'about to strike') : 'closing in', x: e.x, y: e.y, velocity: [e.vx, e.vy] } })),
    { id: 'player', type: 'player', name: 'Player', x: state.player.x - 24, y: state.player.y - 30, w: 48, h: 48, source: 'src/rules.js', state: { health: state.player.hp, weapon: state.weapon, swinging: !!state.player.swing, dodging: state.player.dodge > 0, safe_ms: state.player.safe, x: state.player.x, y: state.player.y, velocity: [state.player.vx, state.player.vy] } },
    { id: 'health', type: 'interface', name: 'Health bar', x: 40, y: 34, w: 264, h: 26, source: 'src/draw.js', state: { health: state.player.hp } },
  ],
  actions: { weapon: a => { state.weapon = a?.name === 'hammer' ? 'hammer' : 'sword'; }, wave: a => restart(a?.number ?? 1) },
});
