// The garden: a raked floor, bodies of clay and glaze resting over it, and
// one paper lantern that lights them. Everything is worked out per pixel
// from the numbers in tex0 (`pack.rs`) and the lens in the params; colours
// are linear light until the last line.
//
// params[0]  eye.xyz, focal          params[1]  right.xyz, centre.x
// params[2]  up.xyz, centre.y        params[3]  ahead.xyz, light scheme
// params[4]  lamp.xyz, lamp radius   params[5]  lamp colour.rgb, strength
//            (its blue also says how warm the tone is: `amber`)
// params[6]  squash.xy, lean.xz      params[7]  ripple phase, ripple, light's front, key
// params[8]  ground.rgb, garden radius
// params[9]  beam.xz (unit), beam strength, foot shade
// params[10] four orbit radii        params[11] orbit strength, haze, flow, ring

const TAU: f32 = 6.28318530718;
const WIDTH: i32 = 128;
const STRIDE: i32 = 10;
const BODIES: i32 = 250;
const TILES: vec2<f32> = vec2<f32>(56.0, 36.0);
const LIST: i32 = 12;
const SPOKES: i32 = 10564; // BODIES * STRIDE + 56 * 36 * LIST / 3
const SWEEP: f32 = 0.42;

fn texel(n: i32) -> vec3<f32> {
    let o = vec2<i32>(u_rune.tex[0].atlas_uv.xy);
    let c = textureLoad(t_tex0, o + vec2<i32>(n % WIDTH, n / WIDTH), 0).rgb;
    // The byte that was written, by square roots: a power costs a small GPU
    // several times as much, and this lands on the same one of the 256.
    let a = sqrt(c);
    let b = sqrt(a);
    let near = a * 0.662002687 + b * 0.68412206 - sqrt(b) * 0.323583601 - c * 0.0225411470;
    return floor(select(near, c * 12.92, c <= vec3<f32>(0.0031308)) * 255.0 + 0.5);
}
fn number(n: i32) -> f32 {
    return dot(texel(n), vec3<f32>(65536.0, 256.0, 1.0)) / 16777215.0 * 8192.0 - 4096.0;
}
fn colour(n: i32) -> vec3<f32> { return rune_srgb_to_linear(texel(n) / 255.0); }

// `x` in 0..1 to a high power. Close to nothing the powers of some GPUs
// come out as anything at all, which is a bright speck on the sand.
fn tight(x: f32, n: f32) -> f32 { return select(0.0, pow(max(x, 0.02), n), x > 0.02); }

// ---- noise ----
fn hash3(p: vec3<f32>) -> f32 {
    var q = fract(p * 0.1031);
    q += dot(q, q.zyx + 31.32);
    return fract((q.x + q.y) * q.z);
}
fn hash2(p: vec2<f32>) -> f32 {
    var q = fract(vec3<f32>(p.xyx) * 0.1031);
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}
fn noise3(p: vec3<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let x00 = mix(hash3(i), hash3(i + vec3<f32>(1.0, 0.0, 0.0)), u.x);
    let x10 = mix(hash3(i + vec3<f32>(0.0, 1.0, 0.0)), hash3(i + vec3<f32>(1.0, 1.0, 0.0)), u.x);
    let x01 = mix(hash3(i + vec3<f32>(0.0, 0.0, 1.0)), hash3(i + vec3<f32>(1.0, 0.0, 1.0)), u.x);
    let x11 = mix(hash3(i + vec3<f32>(0.0, 1.0, 1.0)), hash3(i + vec3<f32>(1.0, 1.0, 1.0)), u.x);
    return mix(mix(x00, x10, u.y), mix(x01, x11, u.y), u.z);
}
fn noise2(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash2(i), hash2(i + vec2<f32>(1.0, 0.0)), u.x),
               mix(hash2(i + vec2<f32>(0.0, 1.0)), hash2(i + vec2<f32>(1.0, 1.0)), u.x), u.y);
}
fn cloud(p: vec3<f32>) -> f32 {
    return noise3(p) * 0.55 + noise3(p * 2.1 + 7.0) * 0.3 + noise3(p * 4.3 + 3.0) * 0.15;
}

// ---- the lantern's light at a point ----
fn lamp_at(p: vec3<f32>, n: vec3<f32>) -> f32 {
    let lamp = u_rune.params[4].xyz;
    let v = lamp - p;
    let d2 = dot(v, v);
    let l = v / sqrt(max(d2, 1.0));
    let facing = saturate((dot(n, l) + 0.18) / 1.18);
    let reach = 270.0;
    let plain = facing / (1.0 + d2 / (reach * reach));
    var e = plain;
    // Nova looks at something: a wedge of the garden is lit more.
    let beam = u_rune.params[9];
    if (beam.z > 0.001) {
        let to = normalize(vec2<f32>(p.x - lamp.x, p.z - lamp.z) + vec2<f32>(1e-4));
        // It has no point under the lamp: it opens out of the pool of light.
        let clear = smoothstep(40.0, 210.0, length(p.xz - lamp.xz));
        e *= 1.0 + beam.z * smoothstep(0.80, 0.995, dot(to, beam.xy)) * clear - beam.z * 0.18;
    }
    // Thinking: rings of light walk out over the floor.
    let ripple = u_rune.params[7];
    if (ripple.y > 0.001) {
        let r = length(p.xz - lamp.xz);
        e *= 1.0 + ripple.y * 0.34 * sin(r * 0.045 - ripple.x) * smoothstep(620.0, 40.0, r);
    }
    // The app opens: the light is on its way out, brightest where it is new.
    if (ripple.z > 0.001) {
        let r = length(p.xz - lamp.xz);
        let crest = saturate(1.0 - abs(r - ripple.z * 0.6) / (40.0 + ripple.z * 0.3));
        e *= (1.0 - smoothstep(ripple.z * 0.3, ripple.z, r)) * (1.0 + 0.7 * crest * crest);
    }
    // Never more than all of these together, nor less than none. (Mesa's
    // software renderer gets the beam a thousand times too bright, or too
    // dark, right on its axis.)
    return clamp(e, 0.0, plain * 2.7);
}

// A body, read where it is needed: kept in an array they would not fit a
// small GPU's registers, and every pixel would wait on its memory.
fn placed(n: i32) -> vec4<f32> {
    return vec4<f32>(number(n), number(n + 1), number(n + 2), number(n + 3));
}
// The `i`th body of a tile's list, or BODIES past its end.
fn listed(base: i32, i: i32) -> i32 {
    let three = texel(base + i / 3);
    let k = i % 3;
    return i32(select(select(three.z, three.y, k == 1), three.x, k == 0));
}

// A small light's strength `d` away: bright close to, and nothing at all past
// its reach, so it never crosses into a tile that does not know it.
fn spill(d: f32, r: f32, reach: f32) -> f32 {
    let a = saturate(1.0 - d / (r * max(reach, 0.2)));
    let q = d / r;
    return a * a * 16.0 / (6.0 + q * q);
}

// ---- the inlays: brass in the floor from under Nova to every planet ----
struct Spoke { kind: f32, side: f32, along: f32, end: f32, across: vec2<f32>, show: f32, bright: f32 }

fn spoke(p: vec3<f32>, rad: f32) -> Spoke {
    var s: Spoke;
    s.kind = 0.0;
    if (rad < 40.0 || rad > u_rune.params[8].w * 1.1) { return s; }
    // Equal spirals: unrolled by the logarithm of how far out it is, each
    // is one bearing all the way.
    let own = atan2(p.z, p.x) - SWEEP * log(rad);
    let bin = i32(floor(fract(own / TAU + 2.0) * 256.0));
    let slot = i32(texel(SPOKES + bin).x);
    if (slot >= BODIES) { return s; }
    let n = slot * STRIDE;
    let c = vec2<f32>(number(n), number(n + 2));
    let len = max(length(c), 1.0);
    let laid = texel(n + 9);
    s.bright = floor(laid.x / 8.0) / 31.0;
    s.kind = laid.x - floor(laid.x / 8.0) * 8.0;
    let slant = 1.0 / sqrt(1.0 + SWEEP * SWEEP);
    let out_dir = p.xz / rad;
    s.across = (vec2<f32>(-out_dir.y, out_dir.x) - out_dir * SWEEP) * slant;
    let off = fract((own - atan2(c.y, c.x) + SWEEP * log(len)) / TAU + 2.5) - 0.5;
    s.side = abs(off) * TAU * rad * slant;
    s.along = rad;
    s.end = len - number(n + 3) * 0.5;
    s.show = laid.y / 255.0;
    return s;
}
fn metal(kind: f32, light: f32) -> vec3<f32> {
    if (kind > 4.5) { return mix(vec3<f32>(0.80, 0.075, 0.035), vec3<f32>(0.70, 0.06, 0.03), light); }
    if (kind > 3.5) { return mix(vec3<f32>(0.42, 0.72, 0.09), vec3<f32>(0.20, 0.45, 0.01), light); }
    if (kind > 2.5) { return mix(vec3<f32>(0.50, 0.46, 0.40), vec3<f32>(0.42, 0.33, 0.20), light); }
    return mix(vec3<f32>(0.56, 0.35, 0.15), vec3<f32>(0.42, 0.25, 0.08), light);
}
fn inlay(s: Spoke, p: vec3<f32>, rad: f32, d: vec3<f32>, foot: f32, lamp_e: f32, day: f32, light: f32) -> vec4<f32> {
    let flat_dir = d.xz / max(length(d.xz), 1e-4);
    let long = foot / max(-d.y, 0.12);
    // The ring they all start from.
    let out_dir = p.xz / max(rad, 1.0);
    let ring_w = length(vec2<f32>(foot, long * dot(flat_dir, out_dir)));
    let ring_half = max(0.6, ring_w * 0.6);
    var a = saturate((ring_half - abs(rad - 58.0)) / ring_w + 0.5) * 0.6 / ring_half * u_rune.params[11].w;
    var kind = 1.0;
    var lit = 0.0;
    var bright = 0.0;
    let front = u_rune.params[7].z;
    if (s.kind > 0.5) {
        let w = length(vec2<f32>(foot, long * dot(flat_dir, s.across)));
        let thick = select(0.55, 0.85, s.kind > 1.5) + s.bright * 0.3;
        let half = max(thick, w * 0.6);
        let line = saturate((half - s.side) / w + 0.5) * thick / half
            * smoothstep(57.0, 59.0, s.along) * (1.0 - smoothstep(s.end - 4.0, s.end, s.along))
            * select(1.0, 1.0 - smoothstep(front * 0.7, front * 0.86, s.along), front > 0.001) * s.show;
        if (line > a) { a = line; kind = s.kind; bright = s.bright; }
        // Work: light runs out along it, a comet at a time.
        if (s.kind > 1.5 && s.kind < 2.5) {
            let f = fract(s.along / 150.0 - u_rune.params[11].z);
            lit = tight(f, 7.0) * smoothstep(1.0, 0.985, f);
        }
    }
    let m = metal(kind, light);
    let burn = select(0.0, mix(0.6, 0.35, light), kind > 2.5);
    let shine = mix(0.10 + 2.0 * lamp_e, 0.35 + 0.65 * day, light);
    let col = m * (shine * (1.0 + bright * 1.2) + burn + bright * mix(0.7, 0.2, light)) + mix(vec3<f32>(1.0, 0.86, 0.62), vec3<f32>(0.9, 0.42, 0.05), light) * lit * 1.1;
    let strength = max(select(0.5, 0.95, kind > 1.5), bright);
    return vec4<f32>(col, saturate(a * strength));
}
// What asks and what broke lights the sand along its line.
fn inlay_halo(s: Spoke, light: f32) -> vec3<f32> {
    if (s.kind < 3.5) { return vec3<f32>(0.0); }
    let ends = smoothstep(50.0, 90.0, s.along) * (1.0 - smoothstep(s.end - 10.0, s.end + 6.0, s.along));
    return metal(s.kind, 0.0) * exp(-s.side * 0.2) * 0.055 * ends * s.show * (1.0 - light);
}

// ---- what a body is made of ----
struct Skin { col: vec3<f32>, gloss: f32, slope: vec3<f32> }

fn skin(kind: f32, seed: f32, tint: vec3<f32>, second: vec3<f32>, q: vec3<f32>, fine: f32) -> Skin {
    var s: Skin;
    s.gloss = 0.85;
    s.slope = vec3<f32>(0.0);
    let o = vec3<f32>(seed * 1.7, seed * 0.9, seed * 2.3);
    // Every glaze breaks a little: thin at the edges, pooled in the hollows.
    let tone = 0.9 + 0.2 * cloud(q * 2.6 + o);
    if (kind < 0.5) {            // glaze: one deep colour, a slow drift in it
        let drift = cloud(q * 1.5 + o);
        s.col = mix(tint, second, smoothstep(0.42, 0.78, drift) * 0.55) * tone;
    } else if (kind < 1.5) {     // banded: throwing lines
        let w = q.y * 6.0 + cloud(q * 1.8 + o) * 1.7;
        let b = 0.5 + 0.5 * sin(w * 2.0);
        let thin = 0.5 + 0.5 * sin(w * 7.0 + 1.3);
        s.col = mix(tint, second, smoothstep(0.35, 0.65, b) * 0.8 + thin * 0.12) * tone;
        s.gloss = 0.55;
    } else if (kind < 2.5) {     // dipped: bare clay under a glazed cap
        let edge = q.y - 0.08 + (noise3(vec3<f32>(q.xz * 3.0, seed)) - 0.5) * 0.34;
        let cap = smoothstep(-0.012 - fine, 0.012 + fine, edge);
        let lip = smoothstep(0.09, 0.0, abs(edge - 0.035));
        s.col = mix(second * (0.86 + 0.28 * noise3(q * 22.0)), tint * tone * (1.0 - 0.28 * lip), cap);
        s.gloss = mix(0.08, 1.0, cap);
        // The glaze ran down and stands proud in a lip.
        let at = saturate(1.0 - abs(edge - 0.035) / 0.09);
        s.slope = vec3<f32>(0.0, -sign(edge - 0.035) * 6.0 * at * (1.0 - at) * cap * 0.12, 0.0);
    } else if (kind < 3.5) {     // marble
        let v = abs(sin((q.x * 1.3 + q.y * 0.9 + cloud(q * 1.25 + o) * 2.6) * 2.0));
        let vein = tight(1.0 - v, 3.5) * (0.35 + 0.65 * smoothstep(0.35, 0.7, noise3(q * 1.9 + o)));
        s.col = mix(tint * tone, second, saturate(vein * 0.85 + 0.3 * smoothstep(0.5, 0.8, cloud(q * 1.1 + o))));
        s.gloss = 0.95;
    } else if (kind < 4.5) {     // strata: laid stone
        let w = q.y * 4.4 + (noise3(q * 1.6 + o) - 0.5) * 1.5 + q.x * 0.5;
        let k = floor(w);
        let m = hash2(vec2<f32>(k, seed));
        let seam = smoothstep(0.0, 0.06 + fine, fract(w)) * smoothstep(1.0, 0.94 - fine, fract(w));
        s.col = mix(tint, second, m) * (0.72 + 0.28 * seam) * (0.88 + 0.24 * noise3(q * 16.0));
        s.gloss = 0.12;
    } else if (kind < 5.5) {     // ringed: smooth body, the ring is drawn apart
        let b = 0.5 + 0.5 * sin(q.y * 9.0 + cloud(q * 1.3 + o) * 1.2);
        s.col = mix(tint, second, b * 0.32) * tone;
        s.gloss = 0.6;
    } else if (kind < 6.5) {     // pocked: a volcanic glaze
        var pit = 0.0;
        var rim = vec4<f32>(0.0);
        for (var i = 0; i < 3; i++) {
            let f = 2.6 * pow(1.9, f32(i));
            let c = q * f + o;
            let g = floor(c - 0.5);
            var near = 9.0;
            var off = vec3<f32>(0.0);
            for (var x = 0; x < 2; x++) { for (var y = 0; y < 2; y++) { for (var z = 0; z < 2; z++) {
                let cell = g + vec3<f32>(f32(x), f32(y), f32(z));
                let at = cell + 0.5 + 0.3 * (vec3<f32>(hash3(cell), hash3(cell + 17.0), hash3(cell + 41.0)) - 0.5);
                let n = length(c - at) / (0.12 + 0.22 * hash3(cell + 5.0));
                if (n < near) { near = n; off = c - at; }
            } } }
            let deep = (1.0 - smoothstep(0.55, 1.0, near)) * (1.0 - 0.22 * f32(i));
            if (deep > pit) {
                pit = deep;
                let t = saturate((near - 0.55) / 0.45);
                rim = vec4<f32>(normalize(off + 1e-5), 6.0 * t * (1.0 - t));
            }
        }
        s.col = mix(tint * tone, second * 0.5, pit * 0.85);
        s.gloss = 0.3 * (1.0 - pit);
        s.slope = rim.xyz * rim.w * 0.30 * (1.0 - saturate(fine * 14.0));
    } else if (kind < 7.5) {     // speckled stoneware
        let g = noise3(q * 19.0 + o);
        let h = noise3(q * 41.0 + o);
        let sp = smoothstep(0.74, 0.8, g) + 0.7 * smoothstep(0.78, 0.84, h);
        s.col = mix(tint * tone, second * 0.35, saturate(sp) * (1.0 - saturate(fine * 6.0)));
        s.gloss = 0.4;
    } else if (kind < 8.5) {     // swirl: two clays turned together
        let a = atan2(q.z, q.x) + q.y * 2.4 + (cloud(q * 1.7 + o) - 0.5) * 2.6;
        let b = 0.5 + 0.5 * sin(a * 3.0);
        s.col = mix(tint, second, smoothstep(0.3 - fine, 0.7 + fine, b)) * tone;
        s.gloss = 0.7;
    } else if (kind < 9.5) {     // fluted: cut facets pole to pole
        let a = atan2(q.z, q.x) / TAU * 22.0;
        let f = abs(fract(a) - 0.5) * 2.0;
        s.col = mix(tint * tone, second, smoothstep(0.7, 1.0, f) * 0.35);
        // Each flute is a shallow trough between two ridges.
        let way = vec3<f32>(-q.z, 0.0, q.x) / max(q.x * q.x + q.z * q.z, 0.02);
        s.slope = way * sign(fract(a) - 0.5) * f * 0.24
            * smoothstep(1.0, 0.7, abs(q.y)) * smoothstep(0.12, 0.03, fine);
        s.gloss = 0.5;
    } else if (kind < 10.5) {    // clay
        s.col = tint * (0.86 + 0.28 * noise3(q * 9.0 + o));
        s.gloss = 0.15;
    } else {                     // porcelain
        s.col = tint;
        s.gloss = 1.0;
    }
    return s;
}

// ---- the lantern itself ----
struct Lantern { cov: f32, col: vec3<f32>, air: f32 }

// The tone of the light: 0 plain, 1 warm. The lamp's colour goes from `PLAIN` to
// `WARM` (`cast.blood`), and what else differs between the two follows its blue.
fn amber() -> f32 { return saturate((0.54 - u_rune.params[5].b) / 0.22); }

fn lantern(eye: vec3<f32>, d: vec3<f32>, px: f32) -> Lantern {
    var out: Lantern;
    let lamp = u_rune.params[4];
    let pose = u_rune.params[6];
    let size = vec3<f32>(pose.x, pose.y, pose.x) * lamp.w;
    // Leaning is a shear: the top goes towards what it attends to.
    let o0 = eye - lamp.xyz;
    let o = (o0 - vec3<f32>(pose.z, 0.0, pose.w) * o0.y) / size;
    let r = (d - vec3<f32>(pose.z, 0.0, pose.w) * d.y) / size;
    let rr = dot(r, r);
    let b = dot(o, r);
    let near = o - r * (b / rr);
    let h = length(near);
    let depth = dot(lamp.xyz - eye, u_rune.params[3].xyz);
    let fw = px * depth / lamp.w;
    out.air = exp(-max(h - 1.0, 0.0) * 5.0) + 0.35 * exp(-max(h - 1.0, 0.0) * 1.6);
    out.cov = 1.0 - smoothstep(1.0 - fw, 1.0 + fw, h);
    if (out.cov <= 0.0) { return out; }
    let t = (-b - sqrt(max(b * b - rr * (dot(o, o) - 1.0), 0.0))) / rr;
    let q = normalize(o + r * t);
    let n = normalize(q / size * lamp.w);
    let lat = asin(clamp(q.y, -1.0, 1.0));
    // The paper puffs out between bamboo ribs.
    let count = 13.0;
    let ripple = u_rune.params[7];
    let w = (lat / TAU * 2.0 + 0.5) * count;
    let f = fract(w);
    let rib_w = 0.055 + fw * count * 0.16;
    let rib = 1.0 - smoothstep(0.0, rib_w, min(f, 1.0 - f));
    let puff = sin((f - 0.5) * 3.14159);
    let v = -normalize(d);
    let facing = saturate(dot(n, v));
    let paper = 0.93 + 0.07 * noise3(q * vec3<f32>(24.0, 7.0, 24.0));
    // The bulb sits low inside: its warmth pools under the middle.
    let low = (q.y + 0.12) * 1.25;
    let bulb = exp(-low * low);
    var glow = (0.34 + 0.92 * bulb * (0.42 + 0.58 * facing)) * paper;
    glow *= 1.0 - 0.13 * puff * sign(q.y + 0.15) - 0.34 * rib;
    glow *= 1.0 + ripple.y * 0.3 * sin(w * 1.7 - ripple.x * 1.5);
    // The opening at the top: a dark ring, then the light inside.
    let hole = smoothstep(0.955 - fw, 0.965 + fw, q.y);
    let ring = smoothstep(0.925 - fw, 0.935 + fw, q.y) * (1.0 - hole);
    glow = mix(glow, 1.7, hole);
    glow *= 1.0 - 0.72 * ring;
    let warm = u_rune.params[5].rgb;
    let tint = amber();
    let deep = warm * mix(vec3<f32>(1.0, 0.72, 0.46), vec3<f32>(1.0, 0.66, 0.44), tint);
    // Warm, bright paper stays amber: its strength is rolled off as one number. Each
    // colour rolled off by itself, red stops first and the paper turns yellow.
    let strong = glow * u_rune.params[5].w;
    let paler = warm * mix(vec3<f32>(1.0), vec3<f32>(1.0, 1.12, 1.10), tint);
    out.col = mix(deep, paler, saturate(glow * 0.85)) * mix(strong, 1.06 * (1.0 - exp(-strong * 1.9)), tint);
    let light = u_rune.params[3].w;
    if (light > 0.5) {
        // By day it is white paper in a bright room, and its bulb a blush.
        let up = u_rune.params[2].xyz;
        let right = u_rune.params[1].xyz;
        let key = normalize(right * -0.46 + up * 0.74 + v * 0.5);
        let day = 0.60 + 0.40 * saturate(dot(n, key) * 0.6 + 0.4);
        var c = mix(vec3<f32>(0.98, 0.945, 0.885), vec3<f32>(0.99, 0.90, 0.79), tint) * day * paper;
        c = mix(c, mix(vec3<f32>(1.0, 0.90, 0.70), vec3<f32>(1.0, 0.68, 0.36), tint), mix(0.62, 0.80, tint) * bulb * facing);
        c *= 1.0 - 0.06 * puff * sign(q.y + 0.15) - 0.24 * rib;
        c *= 1.0 + ripple.y * 0.12 * sin(w * 1.7 - ripple.x * 1.5);
        c = mix(c, mix(vec3<f32>(1.0, 0.95, 0.84), vec3<f32>(1.0, 0.91, 0.74), tint), hole);
        out.col = c * (1.0 - 0.4 * ring);
    }
    return out;
}

// Filmic shoulder: lit paper rolls off to white instead of clipping.
fn tone(x: vec3<f32>) -> vec3<f32> {
    let k = 0.72;
    let over = max(x - vec3<f32>(k), vec3<f32>(0.0));
    return min(x, vec3<f32>(k)) + (1.0 - k) * (1.0 - exp(-over / (1.0 - k)));
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let size = max(u_rune.size, vec2<f32>(1.0));
    let pt = in.uv * size;
    let eye = u_rune.params[0].xyz;
    let focal = u_rune.params[0].w;
    let right = u_rune.params[1].xyz;
    let up = u_rune.params[2].xyz;
    let ahead = u_rune.params[3].xyz;
    let light = u_rune.params[3].w;
    let off = vec2<f32>(pt.x - u_rune.params[1].w, u_rune.params[2].w - pt.y);
    let d = normalize(ahead * focal + right * off.x + up * off.y);
    // How wide a pixel is one unit ahead of the eye.
    let px = 1.0 / (focal * max(u_rune.scale, 1.0));
    let warm = u_rune.params[5].rgb;
    let tint = amber();
    let lamp = u_rune.params[4].xyz;
    let power = u_rune.params[5].w;
    let key_dir = normalize(right * -0.46 + up * 0.74 - ahead * 0.5);
    let key = u_rune.params[7].w;
    let ground = u_rune.params[8].rgb;
    let garden = u_rune.params[8].w;

    // The tile's bodies, farthest first.
    let tile = clamp(floor(in.uv * TILES), vec2<f32>(0.0), TILES - 1.0);
    let base = BODIES * STRIDE + i32(tile.y * TILES.x + tile.x) * (LIST / 3);
    // ---- the floor ----
    var col = ground;
    if (d.y < -1e-4) {
        let t = -eye.y / d.y;
        let p = eye + d * t;
        let foot = px * t;
        let rad = length(p.xz);
        // The rake: a few close lines along every orbit, rings round a body.
        var slope = vec2<f32>(0.0);
        let out_dir = p.xz / max(rad, 1.0);
        let pitch = 5.0;
        let sharp = 1.0 - smoothstep(0.18, 0.5, foot / pitch / max(-d.y, 0.2));
        for (var i = 0; i < 4; i++) {
            let orbit = u_rune.params[10][i];
            if (orbit <= 0.0) { continue; }
            let a = rad - orbit;
            let band = 1.0 - smoothstep(10.0, 15.0, abs(a));
            slope += out_dir * sin(a / pitch * TAU) * band * 0.42 * u_rune.params[11].x;
        }
        var lamp_shade = 1.0;
        var key_shade = 1.0;
        var pool = vec3<f32>(0.0);
        let to_lamp = lamp - p;
        let lamp_d = length(to_lamp);
        let l = to_lamp / lamp_d;
        for (var i = 0; i < LIST; i++) {
            let id = listed(base, i);
            if (id >= BODIES) { break; }
            let n = id * STRIDE;
            let b = placed(n);
            let r = b.w;
            let misc = texel(n + 8) / 255.0;
            let presence = misc.x;
            let reach = misc.y * 32.0;
            let rake = misc.z * 8.0;
            let solid = texel(n + 4).x < 11.5;
            let c = b.xyz - p;
            let flat_d = length(c.xz);
            // Rings raked round it, and the orbit's lines give way to them.
            if (rake > 0.0) {
                let a = flat_d / r;
                let inside = 1.0 - smoothstep(rake - 0.12, rake, a);
                let ring_pitch = pitch * clamp(r / 24.0, 0.3, 1.6);
                let crisp = 1.0 - smoothstep(0.18, 0.5, foot / ring_pitch / max(-d.y, 0.2));
                let ring = -(c.xz / max(flat_d, 0.01)) * sin(flat_d / ring_pitch * TAU) * 0.5 * crisp / max(sharp, 0.05);
                slope = mix(slope, ring * smoothstep(0.55, 0.9, a), inside * presence);
            }
            // The lantern's shadow, softer the farther it falls.
            let along = dot(c, l);
            if (solid && along > 0.0 && along < lamp_d) {
                let miss = length(c - l * along);
                // It gives out before it leaves the tiles that know of it.
                let soft = min(u_rune.params[4].w * 0.55 * along / max(lamp_d - along, 1.0), r * 1.7) + foot * 1.5;
                let dark = (1.0 - smoothstep(r - soft, r + soft, miss)) * min(1.0, (r * r) / (soft * soft + 1e-3))
                    * (1.0 - smoothstep(r * 5.0, r * 11.0, flat_d));
                lamp_shade *= 1.0 - dark * presence;
            }
            // The room's soft key, and the dark right under it.
            let k = dot(c, key_dir);
            if (solid && k > 0.0) {
                let miss = length(c - key_dir * k);
                let soft = 0.34 * k + foot;
                key_shade *= 1.0 - (1.0 - smoothstep(r - soft, r + soft, miss)) * min(1.0, r * r / (soft * soft)) * presence * 0.9;
            }
            let c2 = dot(c, c);
            let contact = saturate(c.y / sqrt(c2)) * r * r / c2;
            if (solid) { key_shade *= 1.0 - saturate(contact * 1.1) * (1.0 - smoothstep(1.6, 2.7, sqrt(c2) / r)) * presence; }
            // Its own light, spilling over the floor from under it.
            if (reach > 0.0) {
                pool += colour(n + 7) * texel(n + 9).z / 255.0 * presence * spill(length(c), r, reach) * saturate(c.y / length(c) + 0.25);
            }
        }
        slope *= sharp;
        let n = normalize(vec3<f32>(-slope.x, 1.0, -slope.y));
        // Sand: fine grain close to, a slow unevenness farther out.
        let grain_on = 1.0 - smoothstep(0.35, 1.1, foot);
        let fine_on = 1.0 - smoothstep(0.12, 0.34, foot);
        let sand = 1.0 + (noise2(p.xz * 0.9) - 0.5) * 0.13 * grain_on
                       + (noise2(p.xz * 3.3 + 11.0) - 0.5) * 0.2 * fine_on
                       + (noise2(p.xz * 0.021) - 0.5) * mix(0.18, 0.025, light);
        let lamp_e = lamp_at(p, n) * power * lamp_shade;
        let key_n = saturate(dot(n, key_dir)) / max(key_dir.y, 0.1);
        // The floor is dark clay in the dark room, pale plaster in daylight.
        // Daylight rakes across the furrows; in the dark the lantern does.
        let furrow = mix(key_n, max(1.0 + (key_n - 1.0) * 2.1, 0.0), light);
        var lit = ground * mix(1.0, 0.93, light) * sand * (mix(0.42, 0.5, light) + mix(0.58, 0.5, light) * key_shade * furrow);
        let fall = 1.0 - smoothstep(garden * 0.55, garden * 1.75, rad);
        let clay = mix(mix(vec3<f32>(0.058, 0.0525, 0.0465), vec3<f32>(0.2, 0.17, 0.13), light),
            mix(vec3<f32>(0.084, 0.064, 0.043), vec3<f32>(0.21, 0.165, 0.115), light), tint);
        lit += clay * warm * lamp_e * sand * fall;
        // A low sheen where the raked lines catch the lantern.
        let rd = reflect(d, n);
        let front = u_rune.params[7].z;
        let there = select(1.0, 1.0 - smoothstep(front * 0.3, front, rad), front > 0.001);
        let glint = tight(saturate(dot(rd, l)), 18.0) * lamp_shade * fall * there;
        lit += warm * glint * power * mix(0.035, 0.05, light);
        let line = spoke(p, rad);
        let brass = inlay(line, p, rad, d, foot, lamp_e, key_shade, light);
        lit = mix(lit, brass.rgb, brass.a * fall) + inlay_halo(line, light) * fall;
        lit += pool * mix(vec3<f32>(0.5), vec3<f32>(0.42), light) * sand;
        col = mix(lit, ground, smoothstep(garden * 1.1, garden * 2.6, rad));
    }

    // ---- bodies and the lantern, farthest first ----
    let lamp_depth = dot(lamp - eye, ahead);
    let paper = lantern(eye, d, px);
    // Warm, the glow in the air round it is deeper than its paper.
    let halo = warm * mix(vec3<f32>(0.05), vec3<f32>(0.06, 0.0432, 0.03), tint);
    // The room's soft light on the bodies, and its window in their glaze.
    let room = mix(vec3<f32>(0.95, 0.98, 1.0), mix(vec3<f32>(1.0, 0.95, 0.88), vec3<f32>(1.0, 0.975, 0.94), light), tint);
    let window = mix(vec3<f32>(1.0, 0.99, 0.97), vec3<f32>(1.0, 0.96, 0.90), tint);
    let has_lamp = u_rune.params[4].w > 0.5;
    var hung = !has_lamp;
    for (var i = 0; i < LIST; i++) {
        let id = listed(base, i);
        if (id >= BODIES) { break; }
        let n0 = id * STRIDE;
        let b = placed(n0);
        let radius = b.w;
        let presence = texel(n0 + 8).x / 255.0;
        let oc = b.xyz - eye;
        let depth = dot(oc, ahead);
        if (!hung && depth < lamp_depth) {
            col = mix(col + halo * paper.air * power, paper.col, paper.cov);
            hung = true;
        }
        let along = dot(oc, d);
        let near = d * along - oc;
        let h = length(near);
        let foot = px * along;
        let info = texel(n0 + 4);
        let ringed = abs(info.x - 5.0) < 0.5;
        // What makes way loses its light and draws in to a point: the sand
        // never shows through a planet. Lights just fade.
        let glows = info.x > 10.5;
        let there = select(smoothstep(0.0, 0.1, presence), presence, glows);
        let lit = select(smoothstep(0.0, 0.7, presence), 1.0, glows);
        let unlit = ground * mix(0.3, 0.92, light);
        let cov = (1.0 - smoothstep(radius - foot, radius + foot, h)) * there;

        // A ring, if it wears one: a tilted plate with a gap.
        var ring_a = 0.0;
        var ring_t = 0.0;
        var ring_col = vec3<f32>(0.0);
        if (ringed && h < radius * 2.3) {
            let axis = normalize(vec3<f32>(0.34, 0.9, 0.24));
            let dn = dot(d, axis);
            ring_t = dot(oc, axis) / dn;
            let at = d * ring_t - oc;
            let rr = length(at) / radius;
            let fr = foot / radius / max(abs(dn), 0.12);
            let plate = smoothstep(1.36 - fr, 1.36 + fr, rr) * (1.0 - smoothstep(2.0 - fr, 2.0 + fr, rr));
            let gap = 1.0 - 0.8 * smoothstep(0.045 + fr, 0.02, abs(rr - 1.74));
            ring_a = plate * gap * 0.92 * there;
            let rp = eye + d * ring_t;
            let e = lamp_at(rp, axis * sign(lamp.y - rp.y)) * power;
            let groove = 0.84 + 0.16 * sin(rr * 90.0) * saturate(1.0 - fr * 40.0);
            // The body's own shadow over its ring.
            let lv = normalize(lamp - rp);
            let ca = dot(b.xyz - rp, lv);
            let miss = length(b.xyz - rp - lv * ca);
            let dark = select(0.0, 1.0 - smoothstep(radius * 0.86, radius * 1.1, miss), ca > 0.0);
            ring_col = mix(unlit, colour(n0 + 6) * groove * (warm * e * 1.5 * (1.0 - 0.85 * dark) + key * 0.62), lit);
        }
        let hit_t = along - sqrt(max(radius * radius - h * h, 0.0));
        if (ring_a > 0.0 && (ring_t > hit_t || cov <= 0.0)) { col = mix(col, ring_col, ring_a); }

        if (cov > 0.0) {
            // Off the very edge the surface is taken at the rim.
            let inside = min(h, radius * 0.9995);
            let edge = near * (inside / max(h, 1e-4));
            let n1 = normalize(edge - d * sqrt(radius * radius - inside * inside));
            let p = b.xyz + n1 * radius;
            // Its own turn, about a leaning axis.
            let a = select(0.0, u_rune.spin, info.x < 9.5) * TAU + info.y;
            let ca = cos(a);
            let sa = sin(a);
            var q = vec3<f32>(n1.x * ca + n1.z * sa, n1.y, -n1.x * sa + n1.z * ca);
            let tilt = 0.32 + 0.1 * sin(info.y);
            q = vec3<f32>(q.x * cos(tilt) - q.y * sin(tilt), q.x * sin(tilt) + q.y * cos(tilt), q.z);
            let fine = foot / radius;
            let s = skin(info.x, info.y, colour(n0 + 5), colour(n0 + 6), q, fine);
            // Its relief, turned back from the body's own frame. (Never by
            // screen derivatives: across a tile's edge two pixels of one quad
            // are at different bodies.)
            let g0 = vec3<f32>(
                s.slope.x * cos(tilt) + s.slope.y * sin(tilt),
                s.slope.y * cos(tilt) - s.slope.x * sin(tilt),
                s.slope.z,
            );
            let g = vec3<f32>(g0.x * ca - g0.z * sa, g0.y, g0.x * sa + g0.z * ca);
            let n = normalize(n1 - (g - n1 * dot(g, n1)));
            let v = -d;
            let l = normalize(lamp - p);
            let e_lamp = lamp_at(p, n) * power;
            let kd = saturate((dot(n, key_dir) + 0.28) / 1.28);
            // The floor lifts what it receives back onto the underside.
            let low = saturate(0.5 - 0.5 * n.y);
            let close = saturate(1.0 - (p.y / radius - 0.25) * 0.42);
            let bounce = lamp_at(vec3<f32>(p.x, 0.0, p.z), vec3<f32>(0.0, 1.0, 0.0)) * power * low * mix(0.1, 0.24, light);
            var small = vec3<f32>(0.0);
            for (var j = 0; j < LIST; j++) {
                let other = listed(base, j);
                if (other >= BODIES) { break; }
                let m = other * STRIDE;
                let misc = texel(m + 8) / 255.0;
                if (j == i || misc.y <= 0.0) { continue; }
                let g = placed(m);
                let v2 = g.xyz - p;
                let gd = length(v2);
                small += colour(m + 7) * texel(m + 9).z / 255.0 * misc.x * spill(gd, g.w, misc.y * 32.0) * saturate((dot(n, v2) / gd + 0.1) / 1.1);
            }
            let amb = mix(0.035, 0.42, light) * (0.6 + 0.4 * n.y) + mix(0.0, 0.12, light) * low;
            let shade = 1.0 - 0.45 * low * close;
            var c = s.col * (warm * e_lamp * 1.65 + room * kd * key + amb * shade + warm * bounce) + s.col * small * 1.5;
            // Glaze: a window of the room's softbox, and the lantern's spark.
            let r = reflect(d, n);
            let fres = 0.04 + 0.96 * tight(1.0 - saturate(dot(n, v)), 5.0);
            let kx = normalize(cross(key_dir, up));
            let ky = cross(kx, key_dir);
            let kz = dot(r, key_dir);
            let w = vec2<f32>(dot(r, kx), dot(r, ky)) / max(kz, 0.05);
            let blur = mix(0.5, 0.05, s.gloss) + fine * 3.0;
            let box = smoothstep(0.34 + blur, 0.34 - blur, abs(w.x)) * smoothstep(0.24 + blur, 0.24 - blur, abs(w.y)) * step(0.05, kz);
            c += window * box * (0.05 + fres * 0.8) * s.gloss * (0.4 + key) * mix(2.4, 1.6, light);
            let hot = tight(saturate(dot(r, l)), mix(12.0, 90.0, s.gloss));
            c += warm * hot * power * (0.08 + 0.7 * fres) * s.gloss * mix(1.0, 0.35, light) / (1.0 + dot(lamp - p, lamp - p) / 160000.0);
            c += (warm * bounce * 0.8 + amb * 0.5) * fres * 0.6;
            // Porcelain with an answer in it is lit from inside.
            if (info.x > 10.5) { c += s.col * (0.5 + 0.5 * saturate(dot(n, v))) * 0.7; }
            // A small lantern: ribbed paper, lit from inside, its colour deep
            // at the rim and nearly white over the flame.
            if (info.x > 11.5) {
                let lat = asin(clamp(n1.y, -1.0, 1.0)) / 3.14159 + 0.5;
                let f = fract(lat * 7.0);
                let rib = (1.0 - smoothstep(0.0, 0.1 + fine * 1.2, min(f, 1.0 - f))) * (1.0 - smoothstep(0.1, 0.3, fine));
                let face = saturate(dot(n1, v));
                let own = colour(n0 + 7);
                c = mix(own, vec3<f32>(1.0), mix(0.13, 0.42, saturate(own.g * 1.3)) * face * face) * (0.62 + 0.62 * face) * (1.0 - 0.3 * rib);
            }
            // Far bodies sink into the room's air.
            let haze = saturate((depth - lamp_depth) / 900.0) * u_rune.params[11].y;
            c = mix(c, ground * 1.6, haze);
            col = mix(col, mix(unlit, c, lit), cov);
        }
        if (ring_a > 0.0 && cov > 0.0 && ring_t <= hit_t) { col = mix(col, ring_col, ring_a); }
    }
    if (!hung) { col = mix(col + halo * paper.air * power, paper.col, paper.cov); }

    // The foot of the page darkens (or pales) a little under Nova's words.
    let foot_shade = u_rune.params[9].w;
    col = mix(col, ground * 0.9, foot_shade * smoothstep(size.y - 230.0, size.y - 20.0, pt.y));

    var srgb = rune_linear_to_srgb(tone(col));
    // Half a step of noise, so long falls of light never band.
    srgb += (hash2(floor(pt * u_rune.scale)) - 0.5) / 255.0 * 1.4;
    return rune_from_srgb(vec4<f32>(saturate(srgb), 1.0));
}
