// The rules of the arena, without a picture. The same code runs in the game,
// in the laboratory (zlo/headless.mjs) and in tests made of moments, so it
// draws nothing, asks for no time and keeps all its state in one plain object.

export const W = 1280, H = 720;

/** Every number that decides how it plays and feels. `main.js` gives each a slider. */
export const NUMBERS = {
  'Player.speed': [300, { max: 700, unit: 'px/s' }],
  'Player.acceleration': [2600, { max: 8000, unit: 'px/s²' }],
  'Player.friction': [12, { max: 30 }],
  'Player.health': [100, { max: 300 }],
  'Dodge.speed': [760, { max: 1600, unit: 'px/s' }],
  'Dodge.length': [180, { max: 500, unit: 'ms' }],
  'Dodge.recovery': [420, { max: 1500, unit: 'ms' }],
  'Sword.damage': [22, { max: 80 }],
  'Sword.windup': [70, { max: 400, unit: 'ms' }],
  'Sword.recovery': [230, { max: 900, unit: 'ms' }],
  'Sword.reach': [96, { max: 220, unit: 'px' }],
  'Sword.knockback': [420, { max: 1400, unit: 'px/s' }],
  'Hammer.damage': [48, { max: 140 }],
  'Hammer.windup': [260, { max: 700, unit: 'ms' }],
  'Hammer.recovery': [420, { max: 1200, unit: 'ms' }],
  'Hammer.reach': [118, { max: 240, unit: 'px' }],
  'Hammer.knockback': [820, { max: 2000, unit: 'px/s' }],
  'Impact.hitstop': [55, { max: 220, unit: 'ms' }],
  'Impact.shake': [7, { max: 30, unit: 'px' }],
  'Impact.sparks': [12, { max: 60 }],
  'Grunt.health': [66, { max: 200 }],
  'Grunt.speed': [205, { max: 400, unit: 'px/s' }],
  'Grunt.damage': [15, { max: 50 }],
  'Archer.health': [40, { max: 200 }],
  'Archer.range': [330, { max: 700, unit: 'px' }],
  'Archer.damage': [13, { max: 50 }],
  'Brute.health': [210, { max: 500 }],
  'Brute.speed': [120, { max: 300, unit: 'px/s' }],
  'Brute.damage': [32, { max: 90 }],
  'Mercy.after_hit': [450, { max: 1500, unit: 'ms' }],
};
export const plainNumbers = () => Object.fromEntries(Object.entries(NUMBERS).map(([k, [v]]) => [k, v]));

const RADIUS = { grunt: 20, archer: 17, brute: 32 };
const WAVES = [['grunt', 'grunt'], ['grunt', 'grunt', 'archer', 'archer'], ['brute', 'grunt', 'archer'], ['grunt', 'grunt', 'grunt', 'grunt', 'archer', 'archer'], ['brute', 'brute', 'archer', 'archer', 'grunt']];
export const LAST_WAVE = WAVES.length;

export function begin({ weapon = 'sword', wave = 1 } = {}) {
  const s = { time: 0, next: 1, wave: 0, over: null, weapon, stop: 0, dealt: 0, taken: 0, player: null, enemies: [], arrows: [], rest: 400, from: wave };
  s.player = { id: 'player', x: W / 2, y: H / 2, vx: 0, vy: 0, face: 0, hp: null, dodge: 0, recover: 0, swing: null, safe: 0 };
  return s;
}

const hypot = Math.hypot;
const unit = (x, y) => { const d = hypot(x, y) || 1; return [x / d, y / d]; };

/** One step. `intent` is `{x, y, aimX, aimY, attack, dodge}`; answers what happened. */
export function step(s, intent, dt, n) {
  const said = [];
  const say = (kind, text, data) => said.push({ kind, text, data });
  const p = s.player;
  if (p.hp === null) p.hp = n['Player.health'];
  if (s.over) return said;
  s.time += dt;
  // The world holds its breath when something is hit hard.
  if (s.stop > 0) { s.stop = Math.max(0, s.stop - dt); return said; }
  const t = dt / 1000;
  if (!s.enemies.length) {
    s.rest -= dt;
    if (s.rest <= 0) {
      if (s.wave >= WAVES.length) { s.over = 'won'; say('won', 'The arena is cleared'); return said; }
      s.wave = Math.max(s.wave + 1, s.from);
      for (const kind of WAVES[s.wave - 1]) spawn(s, kind, n);
      s.rest = 900;
      say('wave', `Wave ${s.wave}`, { enemies: s.enemies.length });
    }
  }
  movePlayer(s, intent, dt, t, n, say);
  for (const e of s.enemies) think(s, e, dt, t, n, say);
  apart(s.enemies);
  for (const a of s.arrows) { a.x += a.vx * t; a.y += a.vy * t; a.left -= dt; if (hypot(a.x - p.x, a.y - p.y) < 18 && hurt(s, n['Archer.damage'], a, n, say)) a.left = 0; }
  s.arrows = s.arrows.filter(a => a.left > 0);
  for (const e of s.enemies) if (e.hp <= 0) say('death', `${name(e)} falls`, { id: e.id, x: e.x, y: e.y, type: e.type });
  s.enemies = s.enemies.filter(e => e.hp > 0);
  if (p.hp <= 0) { p.hp = 0; s.over = 'lost'; say('lost', `The player falls in wave ${s.wave}`, { wave: s.wave }); }
  return said;
}

export const name = e => `${e.type[0].toUpperCase()}${e.type.slice(1)} ${e.id}`;

function spawn(s, type, n) {
  const side = Math.floor(Math.random() * 4), along = 0.15 + Math.random() * 0.7;
  const [x, y] = [[W * along, 60], [W * along, H - 60], [60, H * along], [W - 60, H * along]][side];
  s.enemies.push({ id: s.next++, type, x, y, vx: 0, vy: 0, r: RADIUS[type], hp: n[`${type[0].toUpperCase()}${type.slice(1)}.health`], act: null, wait: 500 + Math.random() * 700, hurt: 0 });
}

function movePlayer(s, i, dt, t, n, say) {
  const p = s.player;
  p.safe = Math.max(0, p.safe - dt); p.recover = Math.max(0, p.recover - dt);
  if (p.dodge > 0) p.dodge = Math.max(0, p.dodge - dt);
  else {
    if (!p.swing && (i.aimX || i.aimY)) p.face = Math.atan2(i.aimY, i.aimX);
    if (i.dodge && p.recover === 0) {
      const [dx, dy] = i.x || i.y ? unit(i.x, i.y) : [Math.cos(p.face), Math.sin(p.face)];
      p.vx = dx * n['Dodge.speed']; p.vy = dy * n['Dodge.speed'];
      p.dodge = n['Dodge.length']; p.safe = Math.max(p.safe, p.dodge); p.recover = p.dodge + n['Dodge.recovery']; p.swing = null;
      say('dodge', 'The player dodges');
    } else {
      const [dx, dy] = i.x || i.y ? unit(i.x, i.y) : [0, 0], slow = p.swing ? 0.35 : 1, a = n['Player.acceleration'] * t;
      p.vx += dx * a; p.vy += dy * a;
      const drag = Math.exp(-n['Player.friction'] * t * (dx || dy ? 0.25 : 1)); p.vx *= drag; p.vy *= drag;
      const v = hypot(p.vx, p.vy), most = n['Player.speed'] * slow;
      if (v > most) { p.vx *= most / v; p.vy *= most / v; }
    }
    const W_ = s.weapon === 'hammer' ? 'Hammer' : 'Sword';
    if (i.attack && !p.swing && p.dodge === 0) { p.swing = { at: 0, hit: false }; say('attack', `The player swings the ${s.weapon}`); }
    if (p.swing) {
      p.swing.at += dt;
      if (!p.swing.hit && p.swing.at >= n[`${W_}.windup`]) {
        p.swing.hit = true;
        const reach = n[`${W_}.reach`];
        for (const e of s.enemies) {
          const dx = e.x - p.x, dy = e.y - p.y, d = hypot(dx, dy);
          if (d > reach + e.r || Math.abs(Math.atan2(Math.sin(Math.atan2(dy, dx) - p.face), Math.cos(Math.atan2(dy, dx) - p.face))) > 1.15) continue;
          const damage = n[`${W_}.damage`], [ux, uy] = unit(dx, dy), k = n[`${W_}.knockback`] / (e.type === 'brute' ? 2.4 : 1);
          e.hp -= damage; e.vx = ux * k; e.vy = uy * k; e.hurt = 160; s.dealt += damage;
          // A heavy blow breaks off what the other was about to do.
          if (e.act && (e.type !== 'brute' || s.weapon === 'hammer')) { e.act = null; e.wait = 260; }
          s.stop = Math.max(s.stop, n['Impact.hitstop'] * (s.weapon === 'hammer' ? 1.6 : 1));
          say('hit', `The player hits ${name(e)} for ${damage}`, { id: e.id, x: e.x, y: e.y, damage, left: Math.max(0, e.hp), heavy: s.weapon === 'hammer' });
        }
      }
      if (p.swing.at >= n[`${W_}.windup`] + n[`${W_}.recovery`]) p.swing = null;
    }
  }
  p.x = Math.min(Math.max(p.x + p.vx * t, 50), W - 50); p.y = Math.min(Math.max(p.y + p.vy * t, 50), H - 50);
}

function hurt(s, damage, from, n, say) {
  const p = s.player;
  if (p.safe > 0) { if (p.dodge > 0) say('evaded', 'The player slips past a blow'); return p.dodge === 0; }
  p.hp -= damage; s.taken += damage; p.safe = n['Mercy.after_hit'];
  const [ux, uy] = unit(p.x - from.x, p.y - from.y); p.vx = ux * 380; p.vy = uy * 380;
  s.stop = Math.max(s.stop, n['Impact.hitstop'] * 0.8);
  say('hurt', `The player loses ${damage}`, { x: p.x, y: p.y, damage, left: Math.max(0, p.hp), by: from.type || 'arrow' });
  return true;
}

function think(s, e, dt, t, n, say) {
  const p = s.player, dx = p.x - e.x, dy = p.y - e.y, d = hypot(dx, dy), [ux, uy] = unit(dx, dy);
  e.hurt = Math.max(0, e.hurt - dt); e.wait = Math.max(0, e.wait - dt);
  const drag = Math.exp(-7 * t); e.vx *= drag; e.vy *= drag;
  if (e.act) {
    e.act.at += dt;
    if (!e.act.done && e.act.at >= e.act.windup) {
      e.act.done = true;
      if (e.type === 'archer') s.arrows.push({ id: `a${s.next++}`, x: e.x, y: e.y, vx: e.act.ux * 460, vy: e.act.uy * 460, left: 1800 });
      else {
        const reach = e.type === 'brute' ? 96 : 52;
        if (e.type === 'brute') say('slam', `${name(e)} slams the ground`, { x: e.x + e.act.ux * 50, y: e.y + e.act.uy * 50 });
        if (hypot(p.x - e.x, p.y - e.y) < reach + 18) hurt(s, n[e.type === 'brute' ? 'Brute.damage' : 'Grunt.damage'], e, n, say);
      }
    }
    if (e.act.at >= e.act.windup + 260) { e.act = null; e.wait = (e.type === 'brute' ? 800 : 380) + Math.random() * 400; }
  } else if (e.hurt === 0) {
    const far = e.type === 'archer' ? n['Archer.range'] : e.type === 'brute' ? 84 : 46;
    if (d < far + 12 && e.wait === 0) e.act = { at: 0, windup: { grunt: 320, archer: 520, brute: 680 }[e.type], done: false, ux, uy };
    else {
      const speed = { grunt: n['Grunt.speed'], archer: 110, brute: n['Brute.speed'] }[e.type];
      const way = d > far ? 1 : e.type === 'archer' && d < far * 0.6 ? -1 : 0;
      e.x += ux * speed * way * t; e.y += uy * speed * way * t;
    }
  }
  e.x = Math.min(Math.max(e.x + e.vx * t, 40), W - 40); e.y = Math.min(Math.max(e.y + e.vy * t, 40), H - 40);
}

function apart(all) {
  for (let i = 0; i < all.length; i++) for (let j = i + 1; j < all.length; j++) {
    const a = all[i], b = all[j], dx = b.x - a.x, dy = b.y - a.y, d = hypot(dx, dy) || 1, over = a.r + b.r - d;
    if (over > 0) { a.x -= dx / d * over / 2; a.y -= dy / d * over / 2; b.x += dx / d * over / 2; b.y += dy / d * over / 2; }
  }
}

/** Keys and pointer as intents: the same for the game and for a moment played again. */
export class Hands {
  constructor() { this.keys = new Set(); this.at = [W / 2 + 100, H / 2]; this.aims = false; this.attack = false; this.dodge = false; }
  input(e) {
    if (e.k === 'key') {
      if (e.type === 'keyup') { this.keys.delete(e.code); return; }
      this.keys.add(e.code);
      if (e.code === 'Space' || e.code === 'ShiftLeft') this.dodge = true;
      if (e.code === 'KeyJ' || e.code === 'KeyX') { this.attack = true; this.aims = false; }
    } else if (e.k === 'pointer') {
      if (e.type === 'move' || e.type === 'down') { this.at = [e.x * W, e.y * H]; this.aims = true; }
      if (e.type === 'down') { if (e.button === 2) this.dodge = true; else this.attack = true; }
    }
  }
  /** What is wanted now. A press counts once. */
  take(player) {
    const held = (...codes) => codes.some(c => this.keys.has(c));
    const x = held('KeyD', 'ArrowRight') - held('KeyA', 'ArrowLeft'), y = held('KeyS', 'ArrowDown') - held('KeyW', 'ArrowUp');
    const [aimX, aimY] = this.aims ? [this.at[0] - player.x, this.at[1] - player.y] : [x, y];
    const i = { x, y, aimX, aimY, attack: this.attack, dodge: this.dodge };
    this.attack = this.dodge = false;
    return i;
  }
}

/** A player that is neither good nor bad: goes for the nearest, dodges some of what it sees coming. */
export function bot(s, skill = 0.6) {
  const p = s.player;
  const near = s.enemies.reduce((a, e) => (!a || hypot(e.x - p.x, e.y - p.y) < hypot(a.x - p.x, a.y - p.y) ? e : a), null);
  if (!near) return { x: 0, y: 0, aimX: 1, aimY: 0, attack: false, dodge: false };
  const dx = near.x - p.x, dy = near.y - p.y, d = hypot(dx, dy);
  const danger = s.enemies.some(e => e.act && !e.act.done && e.act.at > e.act.windup - 160 && hypot(e.x - p.x, e.y - p.y) < 130) || s.arrows.some(a => hypot(a.x - p.x, a.y - p.y) < 90);
  const dodge = danger && p.recover === 0 && Math.random() < skill * 0.2;
  const reach = s.weapon === 'hammer' ? 100 : 82, way = dodge ? -1 : d > reach ? 1 : 0;
  return { x: dx * way + (dodge ? -dy * 0.6 : 0), y: dy * way + (dodge ? dx * 0.6 : 0), aimX: dx, aimY: dy, attack: d < reach + near.r && Math.random() < 0.3, dodge };
}
