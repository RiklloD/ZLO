// The picture of the arena. It reads the state and what just happened, and
// changes neither: what it makes up (sparks, shake) decides nothing.
import { H, W, name } from './rules.js';

const INK = { floor: '#2a211b', tile: '#312720', edge: '#1c1612', player: '#ffd9a0', blade: '#fff4df', grunt: '#c4694c', archer: '#7f9a62', brute: '#8b5a86', arrow: '#f0e2c4', warn: '#ff7a4d', text: '#efe6d8', faint: '#a99c8a' };

export class Picture {
  constructor(canvas) { this.g = canvas.getContext('2d'); this.sparks = []; this.shake = 0; this.rings = []; this.said = null; }

  happened(events, n) {
    for (const e of events) {
      if (e.kind === 'hit' || e.kind === 'hurt') {
        this.shake = Math.max(this.shake, n['Impact.shake'] * (e.data.heavy ? 1.8 : 1));
        for (let i = 0; i < n['Impact.sparks']; i++) { const a = this.chance() * Math.PI * 2, v = 90 + this.chance() * 320; this.sparks.push({ x: e.data.x, y: e.data.y, vx: Math.cos(a) * v, vy: Math.sin(a) * v, left: 1, ink: e.kind === 'hurt' ? INK.warn : INK.player }); }
      }
      if (e.kind === 'slam') { this.rings.push({ x: e.data.x, y: e.data.y, left: 1 }); this.shake = Math.max(this.shake, n['Impact.shake']); }
      if (e.kind === 'death') this.rings.push({ x: e.data.x, y: e.data.y, left: 1 });
      if (e.kind === 'wave' || e.kind === 'won' || e.kind === 'lost') this.said = { text: e.text, left: 1 };
    }
    this.shown = (this.sparks = this.sparks.slice(-600)).length;
  }
  /** Chance of its own: how a spark flies must not change how the game goes on. */
  chance() { this.seed = (Math.imul(this.seed || 7, 48271) >>> 0) % 0x7fffffff; return this.seed / 0x7fffffff; }

  draw(s, n, dt) {
    const g = this.g, t = dt / 1000;
    this.shake *= Math.exp(-9 * t);
    g.save();
    g.fillStyle = INK.edge; g.fillRect(0, 0, W, H);
    g.translate((this.chance() - 0.5) * this.shake * 2, (this.chance() - 0.5) * this.shake * 2);
    g.fillStyle = INK.floor; g.fillRect(24, 24, W - 48, H - 48);
    g.fillStyle = INK.tile;
    for (let y = 0; y < 8; y++) for (let x = (y % 2); x < 15; x += 2) g.fillRect(24 + x * 82, 24 + y * 84, 82, 84);
    const p = s.player;
    const glow = g.createRadialGradient(p.x, p.y, 20, p.x, p.y, 420);
    glow.addColorStop(0, 'rgba(255,205,140,.20)'); glow.addColorStop(1, 'rgba(255,205,140,0)');
    g.fillStyle = glow; g.fillRect(0, 0, W, H);
    for (const r of this.rings) { g.strokeStyle = `rgba(255,220,166,${r.left * 0.6})`; g.lineWidth = 5 * r.left; g.beginPath(); g.arc(r.x, r.y, 20 + (1 - r.left) * 90, 0, 7); g.stroke(); r.left -= t * 2.6; }
    this.rings = this.rings.filter(r => r.left > 0);
    for (const e of [...s.enemies].sort((a, b) => a.y - b.y)) this.enemy(e, p);
    for (const a of s.arrows) { g.strokeStyle = INK.arrow; g.lineWidth = 3; g.beginPath(); g.moveTo(a.x, a.y); g.lineTo(a.x - a.vx * 0.05, a.y - a.vy * 0.05); g.stroke(); }
    this.player(s, p, n);
    for (const k of this.sparks) { g.globalAlpha = Math.max(0, k.left); g.fillStyle = k.ink; g.fillRect(k.x - 2, k.y - 2, 4, 4); k.x += k.vx * t; k.y += k.vy * t; k.vx *= 0.92; k.vy *= 0.92; k.left -= t * 2.8; }
    g.globalAlpha = 1;
    this.sparks = this.sparks.filter(k => k.left > 0);
    g.restore();
    this.over(s, n, t);
  }

  shadow(x, y, r) { const g = this.g; g.fillStyle = 'rgba(0,0,0,.32)'; g.beginPath(); g.ellipse(x, y + r * 0.8, r, r * 0.42, 0, 0, 7); g.fill(); }

  player(s, p, n) {
    const g = this.g, W_ = s.weapon === 'hammer' ? 'Hammer' : 'Sword';
    this.shadow(p.x, p.y, 18);
    if (p.swing) {
      const wind = n[`${W_}.windup`], a = p.swing.at, reach = n[`${W_}.reach`];
      const turn = a < wind ? -1.3 - 0.4 * a / Math.max(wind, 1) : -1.3 + 2.6 * Math.min(1, (a - wind) / 90), fade = a < wind ? 0.35 : Math.max(0, 1 - (a - wind) / 260);
      if (a >= wind) { g.strokeStyle = `rgba(255,244,223,${fade * 0.55})`; g.lineWidth = s.weapon === 'hammer' ? 30 : 16; g.beginPath(); g.arc(p.x, p.y, reach * 0.8, p.face - 1.2, p.face + Math.min(turn, 1.2)); g.stroke(); }
      g.strokeStyle = INK.blade; g.lineWidth = s.weapon === 'hammer' ? 9 : 5; g.beginPath(); g.moveTo(p.x, p.y); g.lineTo(p.x + Math.cos(p.face + turn) * reach, p.y + Math.sin(p.face + turn) * reach); g.stroke();
    }
    g.globalAlpha = p.dodge > 0 ? 0.5 : p.safe > 0 && Math.floor(s.time / 60) % 2 ? 0.6 : 1;
    g.fillStyle = INK.player; g.beginPath(); g.arc(p.x, p.y - 6, 18, 0, 7); g.fill();
    g.fillStyle = INK.edge; g.beginPath(); g.arc(p.x + Math.cos(p.face) * 8, p.y - 6 + Math.sin(p.face) * 8, 4, 0, 7); g.fill();
    g.globalAlpha = 1;
  }

  enemy(e) {
    const g = this.g;
    this.shadow(e.x, e.y, e.r);
    // What it is about to do is seen before it does it.
    if (e.act && !e.act.done) { const k = e.act.at / e.act.windup; g.strokeStyle = `rgba(255,122,77,${0.25 + k * 0.6})`; g.lineWidth = 3; g.beginPath(); g.arc(e.x, e.y, (e.type === 'archer' ? 26 : e.type === 'brute' ? 96 : 52) * k + e.r * (1 - k), 0, 7); g.stroke(); }
    g.fillStyle = e.hurt > 90 ? '#fff' : INK[e.type]; g.beginPath();
    if (e.type === 'brute') g.roundRect(e.x - e.r, e.y - e.r - 6, e.r * 2, e.r * 2, 10); else if (e.type === 'archer') { g.moveTo(e.x, e.y - e.r - 8); g.lineTo(e.x + e.r, e.y + e.r - 6); g.lineTo(e.x - e.r, e.y + e.r - 6); g.closePath(); } else g.arc(e.x, e.y - 6, e.r, 0, 7);
    g.fill();
  }

  over(s, n, t) {
    const g = this.g, part = Math.max(0, (s.player.hp ?? n['Player.health']) / n['Player.health']);
    g.fillStyle = 'rgba(20,16,13,.7)'; g.beginPath(); g.roundRect(40, 38, 264, 18, 9); g.fill();
    g.fillStyle = part > 0.3 ? INK.player : INK.warn; g.beginPath(); g.roundRect(43, 41, Math.max(12, 258 * part), 12, 6); g.fill();
    g.fillStyle = INK.faint; g.font = '600 17px Inter, system-ui, sans-serif'; g.textBaseline = 'middle';
    g.fillText(`Wave ${Math.max(s.wave, 1)}`, 322, 48);
    if (this.said) { g.globalAlpha = Math.min(1, this.said.left * 2); g.fillStyle = INK.text; g.textAlign = 'center'; g.font = '600 40px Inter, system-ui, sans-serif'; g.fillText(this.said.text, W / 2, 150); g.textAlign = 'left'; g.globalAlpha = 1; this.said.left -= t * 0.7; if (this.said.left <= 0) this.said = null; }
    if (s.over) { g.fillStyle = INK.faint; g.textAlign = 'center'; g.font = '500 20px Inter, system-ui, sans-serif'; g.fillText('Press R to go again', W / 2, H - 70); g.textAlign = 'left'; }
  }
}
export { name };
