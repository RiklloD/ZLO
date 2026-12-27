/*
 * ZLO Game Bridge for games in a browser (canvas, PixiJS, Phaser, three.js).
 *
 * Load it before the game. It does nothing at all unless ZLO started the page
 * (`?zlo=PORT.KEY`), so it is safe to leave in; a release may leave it out and
 * use the stand-in of `zlo_game action=guide topic=web`.
 *
 * Linked, the game runs on a clock of the bridge: steps of 1/60 s, chance from
 * a seed, input written down by step. That is what makes a moment of play
 * something to go back to, in any game, without its help. What only the game
 * knows (its state, its entities, its numbers) it tells with `ZLO.game` and
 * `ZLO.tune`.
 */
(() => {
  'use strict';
  const root = globalThis;
  if (root.ZLO && root.ZLO.version) return;

  // ── what works with and without ZLO ─────────────────────────────────────
  const params = new Map();
  let game = null;
  const link = parseLink();
  const ZLO = {
    version: 1,
    linked: !!link,
    player: Number(new URLSearchParams(root.location ? location.search : '').get('player') || 1),
    /** A number (or colour, switch, choice) to turn while playing; answers its value now. */
    tune(name, value, how) {
      const known = params.get(name);
      if (known) return known.value;
      const p = describe(name, value, how || {});
      params.set(name, p);
      if (link) paramsChanged();
      return p.value;
    },
    /** Something that happened: `ZLO.event('hit', 'Knight hits Rat for 12', {damage: 12})`. */
    event(kind, text, data, level) {
      if (link) say({ t: 'event', at: clock.at, kind: String(kind), text: String(text ?? kind), data: plain(data, 4), level: level || 'info' });
    },
    /** How long a part of the game took, in ms. */
    mark(name, ms) { if (link) marks.set(name, (marks.get(name) || 0) + ms); },
    time(name, work) {
      if (!link) return work();
      const from = native.now();
      try { return work(); } finally { ZLO.mark(name, native.now() - from); }
    },
    /** What the game is made of; see the guide. */
    game(what) { game = Object.assign(game || {}, what); if (link) registered(); return ZLO; },
    /** Hands over a Phaser.Game, a PIXI.Application, or `{scene, camera, renderer}` of three.js. */
    phaser(g) { adapters.phaser = g; return ZLO; },
    pixi(app) { adapters.pixi = app; return ZLO; },
    three(t) { adapters.three = Object.assign(adapters.three || {}, t); return ZLO; },
  };
  const adapters = {};
  root.ZLO = ZLO;

  function describe(name, value, how) {
    const dot = name.lastIndexOf('.');
    const kind = how.choices ? 'choice' : typeof value === 'boolean' ? 'bool' : typeof value === 'number' ? 'number' : /^#[0-9a-f]{6}$/i.test(value) ? 'color' : Array.isArray(value) ? 'curve' : 'choice';
    const size = Math.abs(value) || 1;
    return {
      name, group: how.group || (dot > 0 ? name.slice(0, dot) : 'Game'), label: how.label || words(name.slice(dot + 1)),
      value, default: value, kind,
      min: kind === 'number' ? how.min ?? (value < 0 ? -size * 3 : 0) : null,
      max: kind === 'number' ? how.max ?? size * 3 : null,
      step: kind === 'number' ? how.step ?? (Number.isInteger(value) && size >= 5 ? 1 : Number((size / 100).toPrecision(1))) : null,
      unit: how.unit || '', choices: how.choices || [], source: how.source,
    };
  }
  function words(s) { const w = s.replace(/([a-z])([A-Z])/g, '$1 $2').replace(/[_-]+/g, ' ').toLowerCase(); return w.charAt(0).toUpperCase() + w.slice(1); }
  function parseLink() {
    if (!root.location || !root.document) return null;
    const m = /^(\d{2,5})\.([0-9a-f]{32})$/.exec(new URLSearchParams(location.search).get('zlo') || '');
    return m ? { url: `http://127.0.0.1:${m[1]}/api/game/link`, key: m[2] } : null;
  }
  if (!link) return;

  // ── the clock ───────────────────────────────────────────────────────────
  const STEP = 1000 / 60;
  const native = {
    now: performance.now.bind(performance), date: Date.now.bind(Date), random: Math.random.bind(Math),
    frame: root.requestAnimationFrame.bind(root), later: root.setTimeout.bind(root), every: root.setInterval.bind(root), forget: root.clearTimeout.bind(root),
    fetch: root.fetch.bind(root), pads: navigator.getGamepads ? navigator.getGamepads.bind(navigator) : () => [],
  };
  const query = new URLSearchParams(location.search);
  const seed = Number(query.get('seed')) || (Math.floor(native.random() * 0x7fffffff) + 1);
  const clock = { at: 0, frame: 0, paused: false, speed: 1, steps: 0, owed: 0, real: 0, began: native.date(), asked: 0 };
  let chance = seed >>> 0;
  Math.random = () => {
    chance = (chance + 0x6d2b79f5) >>> 0;
    let t = chance;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  let asks = 0, askedFrom = 0;
  performance.now = () => {
    // The same all through a step; but whoever waits in a loop for it to go on is not left there.
    if (++asks > 5000) { if (!askedFrom) askedFrom = native.now(); return clock.at + (native.now() - askedFrom); }
    return clock.at;
  };
  Date.now = () => Math.round(clock.began + clock.at);

  let waiting = [], ids = 1;
  root.requestAnimationFrame = f => { const id = ids++; waiting.push({ id, f }); return id; };
  root.cancelAnimationFrame = id => { waiting = waiting.filter(w => w.id !== id); };
  const timers = new Map();
  const timer = (f, ms, args, again) => {
    const id = 1e9 + ids++;
    timers.set(id, { due: clock.at + Math.max(0, Number(ms) || 0), f, args, again: again ? Math.max(1, Number(ms) || 1) : 0 });
    return id;
  };
  root.setTimeout = (f, ms, ...args) => (typeof f === 'function' ? timer(f, ms, args, false) : native.later(f, ms));
  root.setInterval = (f, ms, ...args) => (typeof f === 'function' ? timer(f, ms, args, true) : native.every(f, ms));
  for (const name of ['clearTimeout', 'clearInterval']) {
    const own = root[name].bind(root);
    root[name] = id => { if (!timers.delete(id)) own(id); };
  }
  function ring() {
    // Before the first step (a game that loads), timers count real time.
    let left = 2000;
    for (;;) {
      let next = null, id = 0;
      for (const [k, t] of timers) if (t.due <= clock.at && (!next || t.due < next.due)) { next = t; id = k; }
      if (!next || --left < 0) return;
      if (next.again) next.due += next.again; else timers.delete(id);
      guard(() => next.f(...next.args));
    }
  }
  function guard(f) { try { f(); } catch (error) { failed(error); } }

  const sounds = new Set();
  for (const name of ['AudioContext', 'webkitAudioContext']) {
    const Own = root[name];
    if (Own) root[name] = class extends Own { constructor(...a) { super(...a); sounds.add(this); } };
  }
  function hush(on) { for (const c of sounds) (on ? c.suspend() : c.resume()).catch(() => {}); }

  let replay = null;
  const costs = [];
  function drive() {
    native.frame(drive);
    const now = native.now();
    const gone = Math.min(now - (clock.real || now), 250);
    clock.real = now;
    overlay.follow();
    if (clock.paused && !clock.steps) { clock.owed = 0; return; }
    let n = 0;
    if (clock.steps) n = Math.min(clock.steps, 240);
    else {
      clock.owed += gone * (replay ? replay.speed : clock.speed);
      n = Math.floor(clock.owed / STEP + 0.02);
      clock.owed = Math.max(0, clock.owed - n * STEP);
      // What cannot be caught up with is let go: the game is slow, not in a rush.
      n = Math.min(n, replay && replay.speed > 1 ? 40 : 4);
    }
    const until = now + 200;
    for (let i = 0; i < n; i++) {
      step(gone, n);
      if (clock.steps) clock.steps--;
      if (clock.paused && !clock.steps) break;
      if (native.now() > until && i + 1 < n && !clock.steps) break;
    }
  }
  function step(gone, n) {
    clock.frame++;
    clock.at = clock.frame * STEP;
    asks = 0; askedFrom = 0;
    const from = native.now();
    hands.play(clock.frame);
    ring();
    const due = waiting;
    waiting = [];
    for (const w of due) guard(() => w.f(clock.at));
    const cost = native.now() - from;
    costs.push(cost);
    // A step that came late counts with the time the screen waited for it.
    if (n === 1 && gone > STEP * 1.9 && clock.speed === 1 && !replay) costs[costs.length - 1] = Math.max(cost, gone);
    camera.after();
    if (clock.frame % 60 === 0) keep();
    if (replay && clock.frame >= replay.until) finish();
    for (const d of doers.splice(0)) if (!d()) doers.push(d);
  }
  const doers = [];
  /** Runs `f` after each step until it answers true. */
  const until = f => new Promise(done => doers.push(() => { const v = f(); if (v === undefined) return false; done(v); return true; }));

  function pause(on) {
    if (clock.paused === on) return;
    clock.paused = on;
    if (on) camera.take = true;
    hush(on);
    status();
  }
  function status() { say({ t: 'status', paused: clock.paused, at: clock.at, frame: clock.frame, speed: clock.speed, replaying: !!replay }, true); overlay.changed(); }

  // ── state ───────────────────────────────────────────────────────────────
  const schemaNow = () => (game && game.schema != null ? String(game.schema) : null);
  function hash(text) { let h = 0x811c9dc5; for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 0x01000193); return (h >>> 0).toString(16); }
  function snapshot() {
    if (!game || !game.snapshot) return null;
    const own = game.snapshot();
    const text = JSON.stringify(own);
    const shared = game.shared ? JSON.stringify(game.shared(own)) : text;
    return { at: clock.at, frame: clock.frame, state: { game: JSON.parse(text), chance, held: hands.held() }, hash: hash(shared) };
  }
  function keep() {
    const snap = snapshotSafely();
    if (snap) say({ t: 'snap', ...snap });
  }
  function snapshotSafely() { try { return snapshot(); } catch (error) { failed(error); return null; } }
  function restore(state, frame) {
    if (!game || !game.restore) throw new Error('the game cannot go back to a state: give ZLO.game a restore function');
    game.restore(JSON.parse(JSON.stringify(state.game)));
    chance = state.chance >>> 0;
    if (Number.isFinite(frame)) { clock.frame = frame; clock.at = frame * STEP; }
    timers.clear();
    hands.rest();
  }
  function begin(a) {
    if (a.state && a.state.game !== undefined) restore(a.state, a.frame);
    else if (game && game.restart) { game.restart(a.seed); chance = (a.seed || seed) >>> 0; }
    const last = Math.max(clock.frame + 1, Math.round(a.until / STEP));
    return new Promise(done => {
      hands.load(a.inputs || []);
      // Keys that were down when it began are down again; finishing lets go of them.
      hands.hold(a.state && a.state.held);
      replay = { until: last, speed: a.speed || 1, hold: a.hold !== false, done };
      clock.paused = false; hush(false); status();
    });
  }
  function finish() {
    const was = replay;
    replay = null;
    hands.unload();
    if (was.hold) { clock.paused = true; camera.take = true; hush(true); }
    status();
    was.done(snapshotSafely() || { at: clock.at, frame: clock.frame });
  }

  // ── hands: what is pressed, written down and played ─────────────────────
  const hands = (() => {
    const down = new Map();
    let planned = new Map(), pad = null, lastPad = '', out = [], point = null;
    const forged = new WeakSet();
    const codes = { Space: ' ', Enter: 'Enter', Escape: 'Escape', Tab: 'Tab', ArrowLeft: 'ArrowLeft', ArrowRight: 'ArrowRight', ArrowUp: 'ArrowUp', ArrowDown: 'ArrowDown', ShiftLeft: 'Shift', ControlLeft: 'Control', AltLeft: 'Alt', Backspace: 'Backspace' };
    const numbers = { ' ': 32, Enter: 13, Escape: 27, Tab: 9, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Shift: 16, Control: 17, Alt: 18, Backspace: 8 };
    const names = { space: 'Space', left: 'ArrowLeft', right: 'ArrowRight', up: 'ArrowUp', down: 'ArrowDown', enter: 'Enter', escape: 'Escape', esc: 'Escape', shift: 'ShiftLeft', ctrl: 'ControlLeft', alt: 'AltLeft', tab: 'Tab' };
    /** `Space`, `w`, `KeyW`, `left`… as a key's code and what it writes. */
    function named(key) {
      const s = String(key);
      const code = names[s.toLowerCase()] || (/^[a-z]$/i.test(s) ? 'Key' + s.toUpperCase() : /^\d$/.test(s) ? 'Digit' + s : s === ' ' ? 'Space' : s);
      return { code, key: codes[code] || (/^Key/.test(code) ? code[3].toLowerCase() : /^Digit/.test(code) ? code[5] : s) };
    }
    function forge(e) {
      if (e.k === 'pad') { pad = e.pads; return; }
      if (e.k === 'order') { guard(() => orders[e.op](e.args || {})); return; }
      if (e.k === 'action') { const f = game && game.actions && game.actions[e.name]; if (f) guard(() => f(e.args)); return; }
      const canvas = camera.main();
      if (e.k === 'key') {
        const ev = new KeyboardEvent(e.type, { code: e.code, key: e.key, bubbles: true, cancelable: true, repeat: !!e.repeat, shiftKey: !!e.shift, ctrlKey: !!e.ctrl, altKey: !!e.alt, metaKey: !!e.meta });
        const n = numbers[e.key] || (e.key.length === 1 ? e.key.toUpperCase().charCodeAt(0) : 0);
        // Phaser and older games read these two.
        for (const name of ['keyCode', 'which']) Object.defineProperty(ev, name, { get: () => n });
        forged.add(ev);
        if (e.type === 'keydown') down.set(e.code, e); else down.delete(e.code);
        (document.activeElement && document.activeElement !== document.body ? document.activeElement : canvas || document.body).dispatchEvent(ev);
        return;
      }
      const r = canvas ? canvas.getBoundingClientRect() : { left: 0, top: 0, width: innerWidth, height: innerHeight };
      const x = r.left + e.x * r.width, y = r.top + e.y * r.height;
      if (e.type !== 'wheel') point = { x: e.x, y: e.y };
      const on = document.elementFromPoint(x, y) || canvas || document.body;
      const how = { clientX: x, clientY: y, screenX: x, screenY: y, movementX: e.dx || 0, movementY: e.dy || 0, button: e.button || 0, buttons: e.buttons || 0, bubbles: true, cancelable: true, composed: true, view: root, pointerId: 1, pointerType: 'mouse', isPrimary: true, shiftKey: !!e.shift, ctrlKey: !!e.ctrl, altKey: !!e.alt };
      const fire = (Kind, type, more) => { const ev = new Kind(type, more ? { ...how, ...more } : how); forged.add(ev); on.dispatchEvent(ev); };
      if (e.type === 'wheel') { fire(WheelEvent, 'wheel', { deltaX: e.dx || 0, deltaY: e.dy || 0 }); return; }
      const part = { down: ['pointerdown', 'mousedown'], up: ['pointerup', 'mouseup'], move: ['pointermove', 'mousemove'] }[e.type];
      if (!part) return;
      fire(PointerEvent, part[0]);
      fire(MouseEvent, part[1]);
      if (e.type === 'up') fire(MouseEvent, e.button === 2 ? 'contextmenu' : 'click');
    }
    /** By the step it counts in: the next one, for what comes between two. */
    function write(e, f = clock.frame + 1) { out.push({ ...e, at: f * STEP, f }); }
    function place(ev) {
      const canvas = camera.main();
      const r = canvas ? canvas.getBoundingClientRect() : { left: 0, top: 0, width: innerWidth, height: innerHeight };
      return { x: (ev.clientX - r.left) / (r.width || 1), y: (ev.clientY - r.top) / (r.height || 1) };
    }
    const mods = ev => ({ ...(ev.shiftKey && { shift: 1 }), ...(ev.ctrlKey && { ctrl: 1 }), ...(ev.altKey && { alt: 1 }), ...(ev.metaKey && { meta: 1 }) });
    function real(ev, make) {
      if (forged.has(ev)) return;
      if (overlay.takes(ev)) { ev.stopImmediatePropagation(); return; }
      // The hands of a person do not disturb what is played back.
      if (replay || clock.paused) { ev.stopImmediatePropagation(); return; }
      const e = make();
      if (e) write(e);
    }
    const listen = (type, make) => root.addEventListener(type, ev => real(ev, () => make(ev)), { capture: true, passive: type === 'wheel' ? true : undefined });
    for (const type of ['keydown', 'keyup']) listen(type, ev => {
      if (type === 'keydown') down.set(ev.code, { code: ev.code, key: ev.key }); else down.delete(ev.code);
      return ev.repeat ? null : { k: 'key', type, code: ev.code, key: ev.key, ...mods(ev) };
    });
    let moved = -1;
    for (const [type, name] of [['pointerdown', 'down'], ['pointerup', 'up'], ['pointermove', 'move']]) listen(type, ev => {
      // One place a step is all a game sees.
      if (name === 'move') { if (moved === clock.frame && !ev.buttons) return null; moved = clock.frame; }
      point = place(ev);
      return { k: 'pointer', type: name, ...place(ev), button: Math.max(ev.button, 0), buttons: ev.buttons, dx: ev.movementX, dy: ev.movementY, ...mods(ev) };
    });
    for (const type of ['mousedown', 'mouseup', 'mousemove', 'click', 'contextmenu', 'touchstart', 'touchmove', 'touchend']) listen(type, () => null);
    listen('wheel', ev => ({ k: 'pointer', type: 'wheel', ...place(ev), dx: ev.deltaX, dy: ev.deltaY }));
    if (navigator.getGamepads) navigator.getGamepads = () => {
      if (pad) return pad.map((p, i) => p && { index: i, id: 'ZLO', connected: true, mapping: 'standard', timestamp: clock.at, axes: p.axes, buttons: p.buttons.map(v => ({ pressed: v > 0.5, touched: v > 0, value: v })) });
      return native.pads();
    };
    return {
      play(frame) {
        const due = planned.get(frame);
        if (due) { planned.delete(frame); for (const e of due) { forge(e); if (!replay) write(e, frame); } }
        if (!pad && !replay) {
          const now = [...native.pads()].map(p => p && { axes: [...p.axes].map(a => Math.round(a * 100) / 100), buttons: p.buttons.map(b => Math.round(b.value * 100) / 100) });
          if (now.some(Boolean)) { const text = JSON.stringify(now); if (text !== lastPad) { lastPad = text; write({ k: 'pad', pads: now }, frame); } }
        }
        if (out.length && (frame % 6 === 0)) { say({ t: 'input', events: out }); out = []; }
      },
      load(inputs) { planned = new Map(); for (const e of inputs) if (e.f > clock.frame) { if (!planned.has(e.f)) planned.set(e.f, []); planned.get(e.f).push(e); } },
      unload() { planned.clear(); pad = null; this.rest(); },
      /** What is pressed, for a state that is gone back to, and pressing it again. */
      held: () => ({ keys: [...down.values()].map(e => ({ code: e.code, key: e.key })), point }),
      hold(was) {
        if (!was) return;
        if (was.point) forge({ k: 'pointer', type: 'move', ...was.point, buttons: 0 });
        for (const e of was.keys || []) forge({ k: 'key', type: 'keydown', code: e.code, key: e.key });
      },
      /** What changed the game besides its hands belongs to what is played again. */
      order(op, args) { if (!replay) write({ k: 'order', op, args }); },
      /** Lets go of every key, as if the hands were taken away. */
      rest() { for (const e of [...down.values()]) forge({ k: 'key', type: 'keyup', code: e.code, key: e.key }); down.clear(); },
      /** What an agent (or the app's live picture) presses, step by step. Answers the last step of it. */
      plan(events) {
        let at = clock.frame + 1, last = at;
        const put = (f, e) => { if (!planned.has(f)) planned.set(f, []); planned.get(f).push(e); last = Math.max(last, f); };
        const frames = ms => Math.max(1, Math.round((ms || 0) / STEP));
        for (const e of events) {
          const p = { x: Number(e.x ?? 0.5), y: Number(e.y ?? 0.5), button: e.button || 0 };
          switch (e.kind) {
            case 'down': case 'up': if (e.key != null) { put(at, { k: 'key', type: 'key' + e.kind, ...named(e.key) }); } else put(at, { k: 'pointer', type: e.kind, ...p, buttons: e.kind === 'down' ? 1 << [0, 2, 1][p.button] : 0 }); break;
            case 'tap': case 'hold': { const n = frames(e.ms ?? (e.kind === 'tap' ? 80 : 500)); put(at, { k: 'key', type: 'keydown', ...named(e.key) }); put(at + n, { k: 'key', type: 'keyup', ...named(e.key) }); if (e.also !== true) at += n; break; }
            case 'text': for (const c of String(e.text)) { put(at, { k: 'key', type: 'keydown', ...named(c), key: c }); put(at + 2, { k: 'key', type: 'keyup', ...named(c), key: c }); at += 4; } break;
            case 'move': put(at, { k: 'pointer', type: 'move', ...p, buttons: e.buttons || 0, dx: e.dx, dy: e.dy }); break;
            case 'wheel': put(at, { k: 'pointer', type: 'wheel', ...p, dx: e.dx || 0, dy: e.dy || 0 }); break;
            case 'click': put(at, { k: 'pointer', type: 'move', ...p, buttons: 0 }); put(at + 1, { k: 'pointer', type: 'down', ...p, buttons: 1 }); put(at + 4, { k: 'pointer', type: 'up', ...p, buttons: 0 }); at += 5; break;
            case 'drag': {
              const n = frames(e.ms ?? 300), to = { x: Number(e.to_x), y: Number(e.to_y) };
              put(at, { k: 'pointer', type: 'move', ...p, buttons: 0 }); put(at + 1, { k: 'pointer', type: 'down', ...p, buttons: 1 });
              for (let i = 1; i <= n; i++) put(at + 1 + i, { k: 'pointer', type: 'move', x: p.x + (to.x - p.x) * i / n, y: p.y + (to.y - p.y) * i / n, buttons: 1 });
              put(at + n + 2, { k: 'pointer', type: 'up', ...to, button: 0, buttons: 0 }); at += n + 3; break;
            }
            case 'pad': { const n = frames(e.ms ?? 200); put(at, { k: 'pad', pads: [{ axes: e.axes || [0, 0, 0, 0], buttons: e.buttons || [] }] }); put(at + n, { k: 'pad', pads: [{ axes: [0, 0, 0, 0], buttons: [] }] }); at += n; break; }
            case 'action': put(at, { k: 'action', name: e.name, args: e.args }); break;
            case 'wait': at += frames(e.ms); last = Math.max(last, at); break;
            default: throw new Error(`no input is called ${e.kind}: tap, hold, down, up, text, move, click, drag, wheel, pad, action or wait`);
          }
          if (e.wait) at += frames(e.wait);
        }
        return last;
      },
    };
  })();

  // ── what is there ───────────────────────────────────────────────────────
  /** Every entity as `{id, type, name, box: [x, y, w, h] in parts of the picture, state}`. */
  function entities() {
    let found = [];
    if (game && game.entities) {
      const c = camera.main(), w = game.width || (c ? c.width : innerWidth), h = game.height || (c ? c.height : innerHeight);
      found = game.entities().map(e => {
        const { id, type, name, x, y, w: ew, h: eh, texture, animation, source, state, ...rest } = e;
        return { id: String(id), type: type || 'entity', name: name || type || String(id), box: [x / w, y / h, (ew || 0) / w, (eh || 0) / h], texture, animation, source, state: plain(state ?? rest, 5) };
      });
    } else if (adapters.pixi || root.__PIXI_APP__) found = ofPixi(adapters.pixi || root.__PIXI_APP__);
    else if (adapters.phaser) found = ofPhaser(adapters.phaser);
    else if (adapters.three && adapters.three.camera) found = ofThree(adapters.three);
    return found;
  }
  function ofPixi(app) {
    const out = [], size = app.screen || app.renderer.screen;
    const walk = (node, depth) => {
      if (out.length > 800 || !node.visible) return;
      const name = node.label || node.name;
      const picture = node.texture && (node.texture.label || (node.texture.textureCacheIds || [])[0]);
      if (depth && (name && name !== 'Container' || picture)) {
        const b = node.getBounds();
        out.push({ id: String(node.uid ?? out.length), type: node.constructor.name, name: name || picture, box: [b.x / size.width, b.y / size.height, b.width / size.width, b.height / size.height], texture: picture, animation: node.textures ? `frame ${node.currentFrame} of ${node.textures.length}` : undefined, state: { x: node.x, y: node.y, rotation: node.rotation, scale: node.scale && [node.scale.x, node.scale.y], alpha: node.alpha, ...plain(node.zlo, 4) } });
      }
      for (const c of node.children || []) walk(c, depth + 1);
    };
    walk(app.stage, 0);
    return out;
  }
  function ofPhaser(g) {
    const out = [], w = g.scale.gameSize.width, h = g.scale.gameSize.height;
    for (const scene of g.scene.getScenes(true)) {
      const cam = scene.cameras.main;
      for (const o of scene.children.list) {
        if (out.length > 800 || !o.visible || !o.getBounds) continue;
        const b = o.getBounds(), sx = o.scrollFactorX ?? 1, sy = o.scrollFactorY ?? 1;
        out.push({ id: `${scene.scene.key}:${o.name || scene.children.list.indexOf(o)}`, type: o.type, name: o.name || (o.texture && o.texture.key) || o.type, box: [((b.x - cam.scrollX * sx) * cam.zoom + cam.x) / w, ((b.y - cam.scrollY * sy) * cam.zoom + cam.y) / h, b.width * cam.zoom / w, b.height * cam.zoom / h], texture: o.texture && o.texture.key, animation: o.anims && o.anims.currentAnim && o.anims.currentAnim.key, state: { x: o.x, y: o.y, ...(o.body && { velocity: [o.body.velocity.x, o.body.velocity.y] }), ...plain(o.data && o.data.values, 4), ...plain(o.zlo, 4) } });
      }
    }
    return out;
  }
  // three.js tells every scene and renderer to its developer tools, so they are known without the game's help.
  if (!root.__THREE_DEVTOOLS__) {
    const tools = root.__THREE_DEVTOOLS__ = new EventTarget();
    tools.addEventListener('observe', ({ detail }) => {
      const t = adapters.three = adapters.three || {};
      if (detail && detail.isScene) t.scene = t.scene || detail;
      else if (detail && detail.render && !detail.zloSeen) {
        const own = detail.render; detail.zloSeen = true; t.renderer = detail;
        detail.render = function (scene, cam) { if (cam && cam.projectionMatrix && scene && scene.isScene && !this.getRenderTarget?.()) { t.camera = cam; t.scene = scene; } return own.apply(this, arguments); };
      }
    });
  }
  function ofThree({ scene, camera: cam }) {
    const out = [], by = (m, v) => { const e = m.elements; return [0, 1, 2, 3].map(i => e[i] * v[0] + e[i + 4] * v[1] + e[i + 8] * v[2] + e[i + 12] * v[3]); };
    const walk = (o, owner) => {
      if (out.length > 800 || o.visible === false) return;
      const named = o.name ? o : owner;
      if (o.isMesh && o.geometry) {
        if (!o.geometry.boundingSphere) o.geometry.computeBoundingSphere();
        const s = o.geometry.boundingSphere, m = o.matrixWorld.elements;
        const at = by(o.matrixWorld, [s.center.x, s.center.y, s.center.z, 1]);
        const eye = by(cam.matrixWorldInverse, at), clip = by(cam.projectionMatrix, eye);
        if (clip[3] > 0) {
          const size = s.radius * Math.max(Math.hypot(m[0], m[1], m[2]), Math.hypot(m[4], m[5], m[6]), Math.hypot(m[8], m[9], m[10]));
          const p = cam.projectionMatrix.elements, rx = Math.abs(p[0] * size / clip[3]) / 2, ry = Math.abs(p[5] * size / clip[3]) / 2;
          const x = clip[0] / clip[3] / 2 + 0.5, y = 0.5 - clip[1] / clip[3] / 2;
          const of = named || o;
          out.push({ id: of.uuid, type: o.type, name: of.name || o.type, depth: clip[3], box: [x - rx, y - ry, rx * 2, ry * 2], texture: o.material && o.material.map && o.material.map.name, state: { position: of.position.toArray(), rotation: of.rotation.toArray().slice(0, 3), material: o.material && o.material.name, triangles: (o.geometry.index ? o.geometry.index.count : o.geometry.attributes.position.count) / 3, ...plain(of.userData, 4) } });
        }
      }
      for (const c of o.children) walk(c, named === scene ? null : named);
    };
    walk(scene, null);
    return out.sort((a, b) => b.depth - a.depth);
  }
  function under(x, y) {
    // What is drawn last lies on top; of two, the smaller one is meant.
    let best = null, size = Infinity;
    for (const e of entities()) {
      const [bx, by, bw, bh] = e.box, area = Math.max(bw * bh, 1e-9);
      if (x < bx || y < by || x > bx + bw || y > by + bh || bw > 0.95 && bh > 0.95) continue;
      if (area <= size * 1.6) { best = e; size = area; }
    }
    return best;
  }
  function plain(v, depth) {
    if (v === undefined || v === null || typeof v === 'boolean' || typeof v === 'string') return v;
    if (typeof v === 'number') return Number.isFinite(v) ? Math.round(v * 1000) / 1000 : String(v);
    if (typeof v !== 'object') return undefined;
    if (depth <= 0) return Array.isArray(v) ? `${v.length} items` : '…';
    if (Array.isArray(v) || ArrayBuffer.isView(v)) return Array.from(v).slice(0, 60).map(x => plain(x, depth - 1));
    if (v instanceof Map) return plain(Object.fromEntries(v), depth);
    if (v instanceof Set) return plain([...v], depth);
    const out = {};
    for (const k of Object.keys(v).slice(0, 60)) { const x = plain(v[k], depth - 1); if (x !== undefined) out[k] = x; }
    return out;
  }
  const sceneNow = () => {
    if (game && game.scene) return String(game.scene());
    if (adapters.phaser) return adapters.phaser.scene.getScenes(true).map(s => s.scene.key).join(' + ');
    return (adapters.three && adapters.three.scene && adapters.three.scene.name) || document.title || 'game';
  };

  // ── pictures and numbers ────────────────────────────────────────────────
  const camera = (() => {
    let sheet = null, streamUntil = 0, every = 1000, wide = 480, last = 0, busy = false, told = false;
    const self = {
      take: false, waits: [],
      main() {
        if (game && game.canvas) return game.canvas;
        let best = null, size = 0;
        for (const c of document.querySelectorAll('canvas')) { const r = c.getBoundingClientRect(); if (r.width * r.height > size) { best = c; size = r.width * r.height; } }
        return best;
      },
      stream(a) { streamUntil = native.now() + (a.for_ms || 7000); every = 1000 / Math.min(a.fps || 30, 60); wide = a.width || 1280; self.take = true; },
      shot() { return new Promise(done => { self.waits.push(done); if (clock.paused && !clock.steps) self.grab(true); else self.take = true; }); },
      after() {
        const now = native.now(), live = now < streamUntil;
        if (self.take || (live ? now - last >= every - 2 : now - last >= 1000)) self.grab(self.take || live);
      },
      /** While the picture is still there: right after the game drew it. */
      grab(large) {
        const c = self.main();
        if (!c || !c.width || !c.height || busy) return;
        busy = true; self.take = false; last = native.now();
        // Whatever comes of it, the next picture can be taken, and who waits for this one is answered.
        const done = () => { busy = false; for (const f of self.waits.splice(0)) f(); };
        // A sheet with a foreign picture on it cannot be read again: the next one is new.
        try { self.draw(c, large, done); } catch (error) { sheet = null; done(); if (!told) { told = true; console.warn(`ZLO cannot take a picture of this game: ${error.message}`); } }
      },
      draw(c, large, done) {
        const to = Math.min(large ? wide > 480 ? wide : 1280 : 480, c.width), k = to / c.width;
        sheet = sheet || document.createElement('canvas');
        const w = Math.round(to), h = Math.max(1, Math.round(c.height * k));
        if (sheet.width !== w || sheet.height !== h) { sheet.width = w; sheet.height = h; }
        const g = sheet.getContext('2d');
        try {
          g.fillStyle = '#000'; g.fillRect(0, 0, w, h);
          const r = c.getBoundingClientRect();
          for (const other of document.querySelectorAll('canvas')) {
            const o = other.getBoundingClientRect();
            if (other !== c && (o.width < r.width * 0.05 || o.height < r.height * 0.05)) continue;
            g.drawImage(other, (o.left - r.left) / r.width * w, (o.top - r.top) / r.height * h, o.width / r.width * w, o.height / r.height * h);
          }
        } catch (_) { g.drawImage(c, 0, 0, w, h); }
        sheet.toBlob(blob => {
          if (!blob) return done();
          const head = JSON.stringify({ key: link.key, w, h }) + '\n';
          native.fetch(link.url + '/frame', { method: 'POST', body: new Blob([head, blob], { type: 'text/plain' }) })
            .catch(() => {}).finally(done);
        }, 'image/jpeg', large ? 0.78 : 0.6);
      },
    };
    return self;
  })();

  const counts = { draws: 0, triangles: 0 };
  const count = (proto, name, how) => { const own = proto && proto[name]; if (own) proto[name] = function (...a) { counts.draws++; if (how) counts.triangles += how(a); return own.apply(this, a); }; };
  for (const Kind of [root.WebGLRenderingContext, root.WebGL2RenderingContext]) {
    if (!Kind) continue;
    const of = (n, i = 1) => a => (a[0] === 4 ? a[n] / 3 * (a[i] || 1) : a[0] === 5 || a[0] === 6 ? (a[n] - 2) * (a[i] || 1) : 0);
    count(Kind.prototype, 'drawArrays', of(2, 99)); count(Kind.prototype, 'drawElements', of(1, 99));
    count(Kind.prototype, 'drawArraysInstanced', of(2, 3)); count(Kind.prototype, 'drawElementsInstanced', of(1, 4));
  }
  if (root.GPURenderPassEncoder) for (const name of ['draw', 'drawIndexed']) count(GPURenderPassEncoder.prototype, name, a => a[0] / 3 * (a[1] || 1));
  if (root.CanvasRenderingContext2D) for (const name of ['drawImage', 'fill', 'stroke', 'fillRect', 'strokeRect', 'fillText']) count(CanvasRenderingContext2D.prototype, name);
  const marks = new Map();
  let measured = native.now(), sceneWas = '';
  native.every(() => {
    const now = native.now(), n = costs.length;
    if (n) {
      let there = null;
      try { there = entities().length; } catch (_) { /* a game that is still loading */ }
      say({
        t: 'perf', at: clock.at, fps: Math.round(n / (now - measured) * 10000) / 10, ms: costs.splice(0).map(c => Math.round(c * 100) / 100),
        draws: Math.round(counts.draws / n), triangles: Math.round(counts.triangles / n) || null, entities: there,
        memory_mb: performance.memory ? Math.round(performance.memory.usedJSHeapSize / 104857.6) / 10 : null,
        marks: Object.fromEntries([...marks].map(([k, v]) => [k, Math.round(v / n * 100) / 100])),
      });
    }
    counts.draws = counts.triangles = 0; marks.clear(); measured = now;
    let scene = sceneWas;
    try { scene = sceneNow(); } catch (_) { /* as above */ }
    if (scene !== sceneWas) { sceneWas = scene; say({ t: 'scene', name: scene }); }
  }, 250);

  function failed(error) {
    const text = String((error && error.message) || error);
    say({ t: 'event', at: clock.at, kind: 'error', text, data: { stack: String((error && error.stack) || '').split('\n').slice(0, 8) }, level: 'error' }, true);
    native.later(() => { throw error; }, 0);
  }
  root.addEventListener('error', e => { if (e.error) say({ t: 'event', at: clock.at, kind: 'error', text: e.message, data: { file: e.filename, line: e.lineno, stack: String(e.error.stack || '').split('\n').slice(0, 8) }, level: 'error' }, true); });
  root.addEventListener('unhandledrejection', e => say({ t: 'event', at: clock.at, kind: 'error', text: String((e.reason && e.reason.message) || e.reason), level: 'error' }, true));
  for (const [name, level] of [['warn', 'warn'], ['error', 'error']]) {
    const own = console[name].bind(console);
    console[name] = (...a) => { say({ t: 'event', at: clock.at, kind: 'console', text: a.map(x => (typeof x === 'string' ? x : JSON.stringify(plain(x, 2)))).join(' ').slice(0, 500), level }); own(...a); };
  }

  // ── a bad network ───────────────────────────────────────────────────────
  const net = { latency_ms: 0, jitter_ms: 0, loss: 0, offline: false }, sockets = new Set();
  const held = () => net.latency_ms / 2 + Math.max(0, (native.random() * 2 - 1) * net.jitter_ms / 2) + (native.random() < net.loss ? net.latency_ms + 200 : 0);
  if (root.WebSocket) {
    const Own = root.WebSocket;
    root.WebSocket = class extends Own {
      constructor(...a) {
        super(...a);
        this.zlo = { out: 0, in: 0, heard: new Map(), on: null };
        sockets.add(this);
        super.addEventListener('close', () => sockets.delete(this));
        super.addEventListener('open', () => { if (net.offline) super.close(); });
        super.addEventListener('message', ev => {
          // A stream arrives in order: what is late holds up what follows.
          const due = Math.max(this.zlo.in, native.now() + held()); this.zlo.in = due;
          const give = () => { if (this.zlo.on) guard(() => this.zlo.on.call(this, ev)); for (const f of this.zlo.heard.values()) guard(() => f.call(this, ev)); };
          if (net.latency_ms || net.jitter_ms || net.loss) native.later(give, due - native.now()); else give();
        });
      }
      set onmessage(f) { this.zlo.on = f; }
      get onmessage() { return this.zlo.on; }
      addEventListener(type, f, ...a) { if (type === 'message' && this.zlo) this.zlo.heard.set(f, typeof f === 'function' ? f : e => f.handleEvent(e)); else super.addEventListener(type, f, ...a); }
      removeEventListener(type, f, ...a) { if (type === 'message') this.zlo.heard.delete(f); else super.removeEventListener(type, f, ...a); }
      send(data) {
        if (!(net.latency_ms || net.jitter_ms || net.loss)) return super.send(data);
        const due = Math.max(this.zlo.out, native.now() + held()); this.zlo.out = due;
        native.later(() => { if (this.readyState === 1) super.send(data); }, due - native.now());
      }
    };
  }

  // ── what ZLO tells the game ─────────────────────────────────────────────
  const orders = {
    pause() { pause(true); return stateNow(); },
    resume() { pause(false); return stateNow(); },
    async step(a) { pause(true); clock.steps += a.frames || 1; const to = clock.frame + clock.steps; await until(() => (clock.frame >= to ? true : undefined)); camera.take = true; status(); return stateNow(); },
    speed(a) { clock.speed = a.x; status(); return stateNow(); },
    restart(a) {
      if (!game || !game.restart) { sessionStorage.removeItem('zlo.keep'); location.reload(); return stateNow(); }
      hands.order('restart', { seed: a.seed });
      chance = (a.seed || seed) >>> 0; timers.clear(); hands.rest(); game.restart(a.seed || seed); if (!replay) pause(false); return stateNow();
    },
    reload(a) {
      if (a.keep) {
        const snap = snapshotSafely();
        const turned = Object.fromEntries([...params.values()].filter(p => p.value !== p.default).map(p => [p.name, { value: p.value, was: p.default }]));
        try { sessionStorage.setItem('zlo.keep', JSON.stringify({ snap, schema: schemaNow(), paused: clock.paused, speed: clock.speed, turned })); } catch (_) { /* too large to keep: it starts anew */ }
      } else sessionStorage.removeItem('zlo.keep');
      native.later(() => location.reload(), 30);
      return stateNow();
    },
    scene(a) { if (!game || !game.goto) throw new Error('the game names no way to a scene: give ZLO.game a goto function'); hands.order('scene', { name: a.name }); game.goto(a.name); return stateNow(); },
    entities(a) {
      const q = a.query && String(a.query).toLowerCase();
      const all = entities().filter(e => (!a.type || e.type === a.type) && (!q || `${e.id} ${e.type} ${e.name}`.toLowerCase().includes(q)));
      return { count: all.length, entities: all.slice(0, a.limit || 100) };
    },
    inspect(a) {
      const e = entities().find(e => e.id === String(a.entity) || e.name === a.entity);
      if (!e) throw new Error(`nothing is called ${a.entity}`);
      if (game && game.inspect) e.more = plain(game.inspect(e.id), 6);
      return e;
    },
    pick(a) {
      if (a.region) { const r = a.region, got = entities().filter(e => e.box[0] < r[0] + r[2] && e.box[0] + e.box[2] > r[0] && e.box[1] < r[1] + r[3] && e.box[1] + e.box[3] > r[1] && e.box[2] < 0.95); overlay.show(got); return { kind: 'region', region: r, scene: sceneNow(), at: clock.at, entities: got.slice(0, 40) }; }
      const e = under(a.x, a.y);
      overlay.show(e ? [e] : []);
      return e && { kind: 'entity', point: [a.x, a.y], scene: sceneNow(), at: clock.at, entities: [e] };
    },
    highlight(a) { const ids = new Set((a.entities || []).map(String)); const got = entities().filter(e => ids.has(e.id)); overlay.show(got); return got.length; },
    snapshot() { const s = snapshot(); if (!s) throw new Error('the game tells no state: give ZLO.game a snapshot function'); return s; },
    async restore(a) {
      restore(a.state, a.frame);
      if (a.until > clock.at) await begin({ inputs: a.inputs, until: a.until, speed: 20 });
      else { pause(true); clock.steps = 1; }
      status(); return stateNow();
    },
    async replay(a) {
      if (a.scene && game && game.goto && !(a.state && a.state.game !== undefined)) game.goto(a.scene);
      const done = begin(a);
      if (a.watch) return stateNow();
      const end = await done;
      return { ...end, state: end.state && end.state.game !== undefined ? end.state : null };
    },
    async input(a) {
      const last = hands.plan(a.events);
      // While it is held the game goes on just as long as the hands take.
      if (clock.paused) clock.steps = Math.max(clock.steps, last - clock.frame);
      await until(() => (clock.frame >= last ? true : undefined));
      return stateNow();
    },
    tune(a) {
      if (a.values) for (const [name, value] of Object.entries(a.values)) turn(name, value);
      if ('reset' in a) for (const p of params.values()) if (!a.reset || a.reset.includes(p.name)) turn(p.name, p.default);
      if (a.settled) for (const name of a.settled) { const p = params.get(name); if (p) p.default = p.value; }
      paramsChanged(); overlay.changed();
      return [...params.values()];
    },
    async shot() { await camera.shot(); return true; },
    stream(a) { camera.stream(a); if (clock.paused && !clock.steps) camera.grab(true); return true; },
    network(a) { Object.assign(net, a); if (net.offline) for (const s of sockets) s.close(); return net; },
    say(a) { overlay.ready(a); return true; },
  };
  const early = new Map();
  function turn(name, value) {
    const p = params.get(name);
    if (!p) { early.set(name, value); return; }
    p.value = p.kind === 'number' ? Number(value) : value;
    if (game && game.tuned) guard(() => game.tuned(name, p.value));
  }
  const tune = ZLO.tune;
  ZLO.tune = (name, value, how) => {
    if (params.has(name) || !early.has(name)) return tune(name, value, how);
    tune(name, value, how);
    const given = early.get(name); early.delete(name); turn(name, given);
    return params.get(name).value;
  };
  let told = 0;
  function paramsChanged() { if (!told) told = native.later(() => { told = 0; say({ t: 'params', list: [...params.values()] }, true); overlay.changed(); }, 30); }
  const stateNow = () => ({ paused: clock.paused, at: clock.at, frame: clock.frame, speed: clock.speed, scene: sceneNow() });

  function hello() {
    const c = camera.main();
    const can = ['pause', 'step', 'input', 'pick', 'entities', 'tune', 'network'];
    if (game && game.snapshot) can.push('snapshot');
    if (game && game.restore) can.push('restore');
    if (game && game.goto) can.push('scene');
    if (game && game.actions) can.push(...Object.keys(game.actions).map(a => `action:${a}`));
    say({ t: 'hello', engine: adapters.phaser ? 'phaser' : adapters.pixi || root.__PIXI_APP__ ? 'pixi' : adapters.three ? 'three' : 'web', name: (game && game.name) || document.title, scene: sceneNow(), caps: can, w: c ? c.width : innerWidth, h: c ? c.height : innerHeight, seed, schema: schemaNow() }, true);
    paramsChanged();
  }
  let greeted = 0;
  function registered() {
    native.later(() => {
      let kept = null;
      try { kept = JSON.parse(sessionStorage.getItem('zlo.keep')); } catch (_) { /* nothing was kept */ }
      sessionStorage.removeItem('zlo.keep');
      if (kept) {
        for (const [name, t] of Object.entries(kept.turned || {})) { const p = params.get(name); if (!p) early.set(name, t.value); else if (p.default === t.was) turn(name, t.value); }
        // The new code goes on where the old one was, when it still speaks of state the same way.
        if (kept.snap && kept.schema === schemaNow() && game.restore) guard(() => restore(kept.snap.state, kept.snap.frame));
        clock.speed = kept.speed || 1;
        if (kept.paused) { clock.steps = 1; pause(true); }
      }
      hello();
      status();
    }, greeted++ ? 0 : 1);
  }
  // A game that tells nothing is linked all the same.
  root.addEventListener('load', () => native.later(() => { if (!greeted) hello(); }, 700));

  // ── the link ────────────────────────────────────────────────────────────
  let queue = [], sending = false, sendSoon = 0, over = false;
  function say(message, now) {
    queue.push(message);
    if (queue.length > 4000) queue.splice(0, 1000);
    if (now) send(); else if (!sendSoon) sendSoon = native.later(send, 80);
  }
  async function send() {
    if (sendSoon) { native.forget(sendSoon); sendSoon = 0; }
    if (sending || over || !queue.length) return;
    sending = true;
    const up = queue; queue = [];
    try {
      const r = await native.fetch(link.url, { method: 'POST', body: JSON.stringify({ key: link.key, up }) });
      if (r.status === 410) over = true;
    } catch (_) { queue = up.filter(m => m.t !== 'perf').concat(queue); await new Promise(f => native.later(f, 500)); }
    sending = false;
    if (queue.length) native.later(send, 0);
  }
  (async function listen() {
    let rest = 200;
    while (!over) {
      try {
        const r = await native.fetch(link.url, { method: 'POST', body: JSON.stringify({ key: link.key, wait_ms: 18000 }) });
        if (r.status === 410) { over = true; break; }
        const { down } = await r.json();
        rest = 200;
        for (const d of down || []) obey(d);
      } catch (_) { await new Promise(f => native.later(f, rest)); rest = Math.min(rest * 2, 5000); }
    }
    overlay.gone();
  })();
  async function obey({ id, op, args }) {
    let reply;
    try {
      const f = orders[op];
      if (!f) throw new Error(`this plugin does not know ${op}: action=setup brings it up to date`);
      reply = { ok: true, value: await f(args || {}) };
    } catch (error) { reply = { ok: false, error: String(error.message || error) }; }
    if (id != null) say({ t: 'reply', id, ...reply, value: reply.value === undefined ? null : reply.value }, true);
  }
  root.addEventListener('pagehide', () => { navigator.sendBeacon(link.url, JSON.stringify({ key: link.key, up: queue.concat(sessionStorage.getItem('zlo.keep') ? [] : [{ t: 'bye' }]) })); });

  // ── over the game ───────────────────────────────────────────────────────
  const overlay = makeOverlay();
  native.frame(drive);

  function makeOverlay() {
    const mac = /Mac/.test(navigator.platform), chord = mac ? '⌘' : 'Ctrl+';
    let host = null, $ = null, bar = false, tool = 'point', picked = [], drag = null, recording = null, menu = null, shown = 0, tuning = false;
    const css = `
      :host{all:initial;position:fixed;inset:0;z-index:2147483647;pointer-events:none;font:13px/1.45 Inter,system-ui,sans-serif;color:#efe6d8}
      *{box-sizing:border-box} .on{pointer-events:auto} .glass{background:rgba(24,20,17,.92);border:1px solid rgba(255,235,205,.13);border-radius:12px;box-shadow:0 10px 34px rgba(0,0,0,.4)}
      .bar{position:absolute;left:50%;top:14px;transform:translateX(-50%);display:flex;gap:2px;align-items:center;padding:5px 7px;white-space:nowrap}
      button{all:unset;cursor:pointer;padding:5px 9px;border-radius:8px;color:#bfb3a2} button:hover,button[on]{background:rgba(255,220,166,.13);color:#ffdca6} button:focus-visible{outline:1.5px solid #ffdca6}
      input[type=range]{accent-color:#ffb95e;width:150px} .t{font-variant-numeric:tabular-nums;color:#a99c8a;min-width:48px;text-align:right}
      .box{position:absolute;border:1.5px solid #ffb95e;border-radius:4px;background:rgba(255,185,94,.08)} .box span{position:absolute;left:-1px;bottom:100%;margin-bottom:3px;padding:1px 6px;border-radius:5px;background:#ffb95e;color:#231a10;font-weight:600;font-size:11px;white-space:nowrap}
      .ask{position:absolute;width:min(360px,calc(100vw - 24px));padding:10px} .ask b{font-weight:600;color:#ffdca6} textarea{all:unset;display:block;width:100%;min-height:42px;max-height:140px;overflow:auto;margin-top:6px;white-space:pre-wrap;color:#fff6e8} textarea::placeholder{color:#8d8171}
      .row{display:flex;justify-content:space-between;align-items:center;gap:8px;margin-top:6px;color:#8d8171;font-size:12px}
      .ready{position:absolute;right:16px;top:16px;width:min(320px,calc(100vw - 32px));padding:12px 14px} .ready p{margin:4px 0 8px}
      .tune{position:absolute;right:16px;top:64px;bottom:16px;width:300px;overflow:auto;padding:12px 14px} .tune h4{margin:12px 0 4px;font-size:12px;color:#a99c8a;font-weight:600} .tune label{display:grid;grid-template-columns:1fr auto;gap:0 8px;padding:4px 0} .tune input[type=range]{grid-column:1/3;width:100%} .tune .v{color:#ffdca6;font-variant-numeric:tabular-nums}
      svg{position:absolute;inset:0;width:100%;height:100%}`;
    const el = (tag, how = {}, ...kids) => { const e = document.createElement(tag); for (const [k, v] of Object.entries(how)) if (k.startsWith('on') && typeof v === 'function') e.addEventListener(k.slice(2), v); else if (v !== false && v != null) e.setAttribute(k, v === true ? '' : v); e.append(...kids.filter(x => x != null)); return e; };
    const rect = () => { const c = camera.main(); return c ? c.getBoundingClientRect() : { left: 0, top: 0, width: innerWidth, height: innerHeight }; };
    function mount() {
      if (host || !document.body) return !!host;
      host = document.createElement('zlo-over-game'); $ = host.attachShadow({ mode: 'closed' });
      document.body.append(host); return true;
    }
    function tell(text) { say({ t: 'selected', selection: choice(), text }, true); }
    function choice() {
      if (!picked.length && !drag && !recording) return null;
      return { kind: menu && menu.kind || 'entity', scene: sceneNow(), at: clock.at, frame: clock.frame, ...(menu && { point: menu.point, region: menu.region, arrow: menu.arrow, recording: menu.recording }), entities: picked.slice(0, 40).map(e => { let more; try { more = game && game.inspect && plain(game.inspect(e.id), 6); } catch (_) { more = undefined; } return { ...e, more }; }) };
    }
    function draw() {
      if (!host && !bar && !menu && !shown) return;
      if (!mount()) return;
      const at = clock.at / 1000;
      const kids = [el('style', {}, css)];
      const r = rect();
      for (const e of picked) kids.push(el('div', { class: 'box', style: `left:${r.left + e.box[0] * r.width}px;top:${r.top + e.box[1] * r.height}px;width:${e.box[2] * r.width}px;height:${e.box[3] * r.height}px` }, el('span', {}, e.name)));
      if (drag && drag.to) {
        const p = drag.from, q = drag.to;
        if (tool === 'region') kids.push(el('div', { class: 'box', style: `left:${Math.min(p[0], q[0])}px;top:${Math.min(p[1], q[1])}px;width:${Math.abs(p[0] - q[0])}px;height:${Math.abs(p[1] - q[1])}px` }));
      }
      const line = drag && drag.to && tool === 'arrow' ? [drag.from, drag.to] : menu && menu.arrow ? menu.arrow.map(([x, y]) => [r.left + x * r.width, r.top + y * r.height]) : null;
      if (line) { const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); s.innerHTML = `<defs><marker id="a" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M0 0L10 5L0 10z" fill="#ffb95e"/></marker></defs><line x1="${line[0][0]}" y1="${line[0][1]}" x2="${line[1][0]}" y2="${line[1][1]}" stroke="#ffb95e" stroke-width="2.5" marker-end="url(#a)"/>`; kids.push(s); }
      if (bar) {
        const t = (name, label, does, on) => el('button', { title: does, on, onclick: () => { tool = name; draw(); } }, label);
        kids.push(el('div', { class: 'bar glass on' },
          el('button', { title: 'Hold and go on  (P)', onclick: () => pause(!clock.paused) }, clock.paused ? '▶' : '❚❚'),
          el('button', { title: 'One step on  (.)', onclick: () => orders.step({ frames: 1 }) }, '⇥'),
          t('point', 'Point', 'Choose something', tool === 'point'), t('region', 'Area', 'Draw round something', tool === 'region'), t('arrow', 'Arrow', 'Show a movement', tool === 'arrow'),
          el('button', { title: 'Show how it should be: play it, then press again', on: !!recording, onclick: record }, recording ? '■ Done' : '● Show'),
          root.SpeechRecognition || root.webkitSpeechRecognition ? el('button', { title: 'Say it while you play', on: !!speech, onclick: listenTo }, 'Speak') : null,
          el('button', { title: 'Turn its numbers', on: tuning, onclick: () => { tuning = !tuning; draw(); } }, 'Feel'),
          el('span', { class: 't' }, `${at.toFixed(1)} s`),
          el('button', { title: `Put away  (${chord}.)`, onclick: () => { bar = false; tuning = false; close(); } }, '×')));
      }
      if (tuning) {
        const groups = new Map();
        for (const p of params.values()) { if (!groups.has(p.group)) groups.set(p.group, []); groups.get(p.group).push(p); }
        kids.push(el('div', { class: 'tune glass on' }, el('div', { class: 'row', style: 'margin:0' }, el('b', {}, 'Feel'), el('button', { onclick: () => orders.tune({ reset: null }) }, 'Reset')),
          ...[...groups].flatMap(([name, all]) => [el('h4', {}, name), ...all.map(slider)]),
          params.size ? null : el('p', {}, 'The game names no numbers yet: ZLO.tune("jump", 12).')));
      }
      if (menu) kids.push(asking(r));
      if (note) kids.push(el('div', { class: 'ready glass on' }, el('b', {}, 'Try the change'), el('p', {}, note.note),
        el('div', { class: 'row' }, note.moment ? el('button', { onclick: () => { say({ t: 'try', moment: note.moment }, true); note = null; draw(); } }, '↻ That moment again') : el('button', { onclick: () => { note = null; pause(false); draw(); } }, '▶ Play'), el('button', { onclick: () => { note = null; draw(); } }, 'Later'))));
      const keep = $.querySelector('textarea'), text = keep && keep.value, focused = keep && $.activeElement === keep;
      const scroll = $.querySelector('.tune')?.scrollTop;
      $.replaceChildren(...kids);
      const now = $.querySelector('textarea');
      if (now) { if (text) now.value = text; if (focused || menu.fresh) { now.focus(); menu.fresh = false; } }
      if (scroll) $.querySelector('.tune') && ($.querySelector('.tune').scrollTop = scroll);
    }
    function slider(p) {
      if (p.kind === 'bool') return el('label', {}, p.label, el('input', { type: 'checkbox', checked: p.value, onchange: e => orders.tune({ values: { [p.name]: e.target.checked } }) }));
      if (p.kind === 'color') return el('label', {}, p.label, el('input', { type: 'color', value: p.value, oninput: e => { turn(p.name, e.target.value); paramsChanged(); } }));
      if (p.kind !== 'number') return el('label', {}, p.label, el('span', { class: 'v' }, JSON.stringify(p.value)));
      const v = el('span', { class: 'v' }, `${p.value} ${p.unit}`);
      return el('label', {}, p.label, v, el('input', { type: 'range', min: p.min, max: p.max, step: p.step, value: p.value, oninput: e => { turn(p.name, e.target.value); v.textContent = `${p.value} ${p.unit}`; say({ t: 'params', list: [...params.values()] }); } }));
    }
    function asking(r) {
      const x = Math.min(Math.max(12, menu.px + 14), innerWidth - 374), y = Math.min(Math.max(12, menu.py + 14), innerHeight - 150);
      const field = el('textarea', { rows: 2, placeholder: picked.length ? 'What should be different?' : 'What do you want changed?', onkeydown: e => { e.stopPropagation(); if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); const text = field.value.trim(); if (text) { tell(text); close(); pause(false); } } else if (e.key === 'Escape') { close(); pause(menuWasPaused); } } });
      const what = menu.recording ? 'What you showed' : menu.arrow ? `${picked[0] ? picked[0].name : 'This'} goes there` : picked.length > 1 ? `${picked.length} things` : picked[0] ? picked[0].name : 'The game';
      return el('div', { class: 'ask glass on', style: `left:${x}px;top:${y}px` }, el('b', {}, what), field, el('div', { class: 'row' }, el('span', {}, 'Enter sends it to ZLO'), el('button', { onclick: () => { const text = field.value.trim(); if (text) tell(text); close(); pause(false); } }, 'Send')));
    }
    let menuWasPaused = false, note = null, speech = null;
    function open(kind, px, py, more) { menuWasPaused = clock.paused; pause(true); menu = { kind, px, py, fresh: true, ...more }; say({ t: 'selected', selection: choice() }, true); draw(); }
    function close() { menu = null; drag = null; picked = []; shown = 0; draw(); }
    function record() {
      if (!recording) { recording = { from: clock.at }; pause(false); draw(); return; }
      const got = { from: recording.from, to: clock.at };
      open('recording', innerWidth / 2 - 180, 60, { recording: got }); recording = null; draw();
    }
    function listenTo() {
      if (speech) { speech.stop(); return; }
      speech = new (root.SpeechRecognition || root.webkitSpeechRecognition)();
      speech.lang = navigator.language; speech.interimResults = false;
      speech.onresult = e => { const text = [...e.results].map(x => x[0].transcript).join(' ').trim(); if (text) tell(text); };
      speech.onend = speech.onerror = () => { speech = null; draw(); };
      speech.start(); draw();
    }
    /** Whether an event is for what lies over the game. */
    function takes(ev) {
      const own = host && ev.composedPath && ev.composedPath().includes(host);
      if (own) return false;
      const held = mac ? ev.metaKey : ev.ctrlKey;
      if (ev.type === 'keydown') {
        if (held && ev.key === '.') { bar = !bar; draw(); ev.preventDefault(); return true; }
        if (held && /^[0-9]$/.test(ev.key)) { say({ t: 'variant', number: Number(ev.key) }, true); ev.preventDefault(); return true; }
        if (bar && ev.key === 'Escape') { if (menu) close(); else { bar = false; draw(); } return true; }
        if (bar && !held && ev.key === 'p') { pause(!clock.paused); return true; }
        if (bar && clock.paused && ev.key === '.') { orders.step({ frames: 1 }); return true; }
        return false;
      }
      const pointer = /^(pointer|mouse|click|contextmenu)/.test(ev.type);
      if (!pointer) return false;
      const wants = held || (bar && (clock.paused || tool !== 'point')) || drag;
      if (!wants) return false;
      const r = rect(), x = (ev.clientX - r.left) / r.width, y = (ev.clientY - r.top) / r.height;
      if (ev.type === 'pointerdown') { drag = { from: [ev.clientX, ev.clientY], x, y, on: under(x, y) }; ev.preventDefault(); }
      else if (ev.type === 'pointermove') {
        if (drag) { if (tool !== 'point') { drag.to = [ev.clientX, ev.clientY]; draw(); } }
        else { const e = under(x, y); if ((e && e.id) !== (picked[0] && picked[0].id) && !menu) { picked = e ? [e] : []; draw(); } }
      } else if (ev.type === 'pointerup' && drag) {
        const d = drag; drag = null;
        const far = Math.hypot(ev.clientX - d.from[0], ev.clientY - d.from[1]) > 8;
        if (tool === 'region' && far) { const g = [Math.min(d.x, x), Math.min(d.y, y), Math.abs(d.x - x), Math.abs(d.y - y)]; picked = orders.pick({ region: g }).entities; open('region', ev.clientX, ev.clientY, { region: g }); }
        else if (tool === 'arrow' && far) { picked = d.on ? [d.on] : []; open('arrow', ev.clientX, ev.clientY, { arrow: [[d.x, d.y], [x, y]] }); }
        else if (ev.shiftKey && d.on) { if (!picked.some(e => e.id === d.on.id)) picked.push(d.on); open('several', ev.clientX, ev.clientY, {}); }
        else { picked = d.on ? [d.on] : []; open('entity', ev.clientX, ev.clientY, { point: [x, y] }); }
      }
      return true;
    }
    let drawn = 0;
    return {
      takes,
      show(all) { picked = all.slice(0, 20); shown = native.now() + 1600; if (picked.length) draw(); },
      ready(a) { note = a; if (mount()) draw(); },
      changed() { if (host) draw(); },
      gone() { if (host) { host.remove(); host = null; } },
      follow() {
        const now = native.now();
        if (shown && now > shown && !menu) { shown = 0; picked = []; draw(); return; }
        if (!host || now - drawn < 120 || !(bar || picked.length)) return;
        drawn = now;
        if (picked.length && !clock.paused) { const by = new Map(entities().map(e => [e.id, e])); picked = picked.map(e => by.get(e.id) || e); }
        if (!tuning || !clock.paused) { const field = $.activeElement; if (!(field && field.type === 'range')) draw(); }
      },
    };
  }
})();
