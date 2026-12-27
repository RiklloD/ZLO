#!/usr/bin/env node
/*
 * Plays a game's rules without a picture, for ZLO's laboratory and for tests
 * made of moments. The game gives `zlo/headless.mjs`:
 *
 *   export function play({ seed, params }) -> { winner, sides: [...], ... }
 *   export function create({ seed, params }) -> { input(e), step(ms), snapshot(), restore(s), events(), order(op, args) }
 *
 *   node zlo/zlo-sim.mjs --runs 1000 --seed 1 [--params FILE.json]    one JSON line a match
 *   node zlo/zlo-sim.mjs --test zlo/tests[/x.test.json]               one JSON line with the results
 */
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { availableParallelism } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Worker, isMainThread, parentPort, workerData } from 'node:worker_threads';

const STEP = 1000 / 60;
const here = fileURLToPath(new URL('.', import.meta.url));

/** The chance the bridge gives a game in the browser: the same seed, the same game. */
let chance = 1;
Math.random = () => {
  chance = (chance + 0x6d2b79f5) >>> 0;
  let t = chance;
  t = Math.imul(t ^ (t >>> 15), t | 1);
  t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};

const rules = () => import(new URL('headless.mjs', import.meta.url));
const read = file => JSON.parse(readFileSync(file, 'utf8'));

async function matches({ from, to, seed, params }, say) {
  const { play } = await rules();
  let lines = [];
  for (let i = from; i < to; i++) {
    chance = (seed + i) >>> 0;
    lines.push(JSON.stringify({ seed: seed + i, ...(await play({ seed: seed + i, params })) }));
    if (lines.length >= 200) { say(lines.join('\n')); lines = []; }
  }
  if (lines.length) say(lines.join('\n'));
}

if (!isMainThread) {
  await matches(workerData, text => parentPort.postMessage(text));
} else {
  const given = {};
  for (let i = 2; i < process.argv.length; i += 2) given[process.argv[i].replace(/^--/, '')] = process.argv[i + 1];
  if (given.test) await tests(given.test);
  else {
    const runs = Number(given.runs || 100), seed = Number(given.seed || 1), params = given.params ? read(given.params) : {};
    const hands = Math.min(availableParallelism(), Math.ceil(runs / 250), 12), each = Math.ceil(runs / hands);
    if (hands <= 1) await matches({ from: 0, to: runs, seed, params }, text => process.stdout.write(text + '\n'));
    else await Promise.all(Array.from({ length: hands }, (_, i) => new Promise((done, broke) => {
      const w = new Worker(new URL(import.meta.url), { workerData: { from: i * each, to: Math.min((i + 1) * each, runs), seed, params } });
      w.on('message', text => process.stdout.write(text + '\n')); w.on('error', broke); w.on('exit', code => (code ? broke(new Error(`a worker ended with ${code}`)) : done()));
    })));
  }
}

function at(value, path) { return path.split('.').reduce((v, k) => (v == null ? undefined : Array.isArray(v) && !/^\d+$/.test(k) ? v.find(x => x && String(x.id) === k) : v[k]), value); }
function compare(op, is, value) { const by = { '==': (a, b) => a === b, '!=': (a, b) => a !== b, '>': (a, b) => a > b, '<': (a, b) => a < b, '>=': (a, b) => a >= b, '<=': (a, b) => a <= b, near: (a, b) => Math.abs(a - b) <= Math.max(1e-6, Math.abs(b) * 0.01) }; return by[op || '=='] ? by[op || '=='](is, value) : false; }

async function tests(where) {
  const files = statSync(where).isDirectory() ? readdirSync(where).filter(f => f.endsWith('.test.json')).map(f => join(where, f)) : [where];
  const { create } = await rules();
  const results = [];
  for (const file of files) {
    const test = read(file), why = [];
    try {
      const m = read(join(here, 'moments', `${test.moment}.json`));
      if (!m.state || m.state.game === undefined) throw new Error('the moment holds no state to begin from');
      const game = create({ seed: m.seed, params: m.params || {} });
      game.restore(m.state.game);
      chance = m.state.chance >>> 0;
      const held = m.state.held || {};
      if (held.point) game.input({ k: 'pointer', type: 'move', ...held.point, buttons: 0 });
      for (const e of held.keys || []) game.input({ k: 'key', type: 'keydown', ...e });
      const last = Math.round(m.to / STEP), inputs = new Map();
      for (const e of m.inputs) inputs.set(e.f, [...(inputs.get(e.f) || []), e]);
      const events = [];
      for (let f = m.frame + 1; f <= last; f++) {
        for (const e of inputs.get(f) || []) {
          if (e.k !== 'order') game.input(e);
          else if (!game.order) throw new Error(`the moment holds a ${e.op}: give create() an order(op, args), or keep a moment without one`);
          else { if (e.op === 'restart') chance = ((e.args && e.args.seed) || m.seed) >>> 0; game.order(e.op, e.args || {}); }
        }
        game.step(STEP);
        events.push(...game.events());
      }
      const state = game.snapshot();
      for (const x of test.expect) {
        if (x.event) {
          const n = events.filter(e => e.kind === x.event && (!x.text || String(e.text).includes(x.text))).length;
          if (x.never && n) why.push(`${x.event} happened ${n} times and should not`);
          if (x.times != null && n !== x.times) why.push(`${x.event} happened ${n} times, not ${x.times}`);
          if (x.at_least != null && n < x.at_least) why.push(`${x.event} happened ${n} times, not ${x.at_least} or more`);
        } else {
          const is = at(state, x.path), holds = compare(x.op, is, x.value);
          if (!holds) why.push(`${x.path} is ${JSON.stringify(is)}, not ${x.op || '=='} ${JSON.stringify(x.value)}`);
        }
      }
    } catch (error) { why.push(String(error.message || error)); }
    results.push({ test: file.split('\\').join('/'), title: test.title, ok: !why.length, why });
  }
  const failed = results.filter(r => !r.ok).length;
  console.log(JSON.stringify({ passed: results.length - failed, failed, results }));
}
