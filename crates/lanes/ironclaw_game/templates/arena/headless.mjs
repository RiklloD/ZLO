// The arena without a picture: for ZLO's laboratory and for tests made of moments.
import { Hands, begin, bot, plainNumbers, step } from '../src/rules.js';

const STEP = 1000 / 60;

/** One whole run by a bot. A match of two sides: the player and the horde. */
export function play({ seed, params }) {
  const n = { ...plainNumbers(), ...params };
  const weapon = params.weapon || (seed % 2 ? 'sword' : 'hammer');
  const s = begin({ weapon });
  let last = 'nothing', dodges = 0;
  while (!s.over && s.time < 180_000) {
    for (const e of step(s, bot(s, params.skill ?? 0.6), STEP, n)) {
      if (e.kind === 'hurt') last = e.data.by;
      if (e.kind === 'dodge') dodges++;
    }
  }
  return {
    winner: s.over === 'won' ? 0 : s.over === 'lost' ? 1 : null,
    wave: s.wave, seconds: Math.round(s.time / 100) / 10, dodges, killed_by: s.over === 'lost' ? last : 'nothing',
    sides: [{ name: 'player', picks: [weapon], damage: s.dealt, health_left: Math.max(0, s.player.hp) }, { name: 'horde', picks: [], damage: s.taken }],
  };
}

/** A game to steer step by step, from any state. */
export function create({ params }) {
  const n = { ...plainNumbers(), ...params };
  let s = begin(), hands = new Hands(), said = [];
  const again = (wave = 1) => { s = begin({ weapon: s.weapon, wave }); hands = new Hands(); };
  return {
    input(e) {
      if (e.type === 'keydown' && e.code === 'KeyR') again();
      if (e.type === 'keydown' && (e.code === 'Digit1' || e.code === 'Digit2')) s.weapon = e.code === 'Digit1' ? 'sword' : 'hammer';
      hands.input(e);
    },
    /** What was asked of the game besides its hands: another scene, a new start. */
    order(op, args) { again(op === 'scene' ? Number(/\d+/.exec(args.name)?.[0] ?? 1) : 1); },
    step(ms) { said.push(...step(s, hands.take(s.player), ms, n)); },
    snapshot: () => JSON.parse(JSON.stringify(s)),
    restore(state) { s = JSON.parse(JSON.stringify(state)); hands = new Hands(); },
    events: () => said.splice(0),
  };
}
