// Nova's optic: a machined lens with a seven-bladed aperture that turns
// toward what Nova looks at. Fibres of light in the iris burn with how
// things stand; the aperture is decentred toward the node in view, and an
// emitter on the housing marks where the sightline leaves the lens.
//
// Nothing here moves by itself: the slow turn of the iris lobes reads a
// `Live` clock stepped only while agents work or something waits, and the
// look (direction, how far it turns, how closed the aperture is) is a
// `Live` vec4 that `nova.rs` steps for one ~380 ms switch and then leaves.
//
// At night it is a dark lens light burns in (added). By day it is a pearl
// in a graphite setting, the same light set in it like a stone (mixed).
//
// params: 0 iris (linear RGBA), 1 second light, 2 ground,
//         3 (turn seconds, energy 0..1, light theme, unused),
//         4 look (dir x, dir y, turned 0..1, closed 0..1).

// The radius of a regular `n`-gon of circumradius 1 at `q`'s angle.
fn polygon(q: vec2<f32>, n: f32, turn: f32) -> f32 {
    let a = atan2(q.y, q.x) - turn;
    let s = 6.2831853 / n;
    let m = a - s * floor(a / s) - 0.5 * s;
    return cos(0.5 * s) / cos(m);
}

fn band(x: f32, at: f32, width: f32) -> f32 {
    let d = (x - at) / width;
    return exp(-d * d);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let p = (in.uv - vec2<f32>(0.5)) * 2.0;
    let r = length(p);
    let a = atan2(p.y, p.x);
    let n = p / max(r, 0.0001);
    let iris = rune_linear_to_srgb(u_rune.params[0].rgb);
    let second = rune_linear_to_srgb(u_rune.params[1].rgb);
    let ground = rune_linear_to_srgb(u_rune.params[2].rgb);
    let t = u_rune.params[3].x;
    let energy = clamp(u_rune.params[3].y, 0.0, 1.0);
    let pale = u_rune.params[3].z;
    let look = u_rune.params[4];
    let dir_raw = look.xy;
    let dir = dir_raw / max(length(dir_raw), 0.0001);
    let turned = clamp(look.z, 0.0, 1.0) * step(0.0001, length(dir_raw));
    let closed = clamp(look.w, 0.0, 1.0);

    // One device pixel in lens units, for crisp edges at any size.
    let px = 2.0 / max(u_rune.pixel_size.x, 1.0);
    let body = 1.0 - smoothstep(1.0 - 1.5 * px, 1.0, r);
    let white = vec3<f32>(1.0);
    let burn = 0.45 + 0.55 * energy;

    // The aperture: seven blades, decentred toward the node in view, that
    // close a little and turn as Nova looks away and open on the new one.
    let centre = dir * turned * 0.13;
    let q = p - centre;
    let rq = length(q);
    let ap = mix(0.34, 0.16, closed) * (1.0 - 0.05 * energy);
    // Blades are arcs, not chords: the opening is a rounded heptagon.
    let edge = ap * mix(polygon(q, 7.0, 0.28 + 1.05 * closed), 1.0, 0.38);
    let d_ap = rq - edge;
    let open = 1.0 - smoothstep(-px, px, d_ap);
    // How square the light falls on the side Nova looks toward.
    let facing = max(dot(n, dir), 0.0) * turned;

    // The iris: fine fibres, two slow lobes of light, brightest at the
    // aperture's edge and falling off toward the housing.
    let fibre = 0.5 + 0.5 * sin(a * 58.0 + 2.4 * sin(a * 7.0 + 1.3));
    let fibre2 = 0.5 + 0.5 * sin(a * 21.0 - 1.8 * sin(a * 4.0 + 0.4));
    let fibres = mix(0.55, 1.0, 0.7 * fibre + 0.3 * fibre2);
    let sway = sin(a * 2.0 - t * 0.55) * 1.3;
    let lobes = 0.5 + 0.5 * sin(a * 3.0 + t * 1.15 + sway);
    let inner = exp(-max(d_ap, 0.0) * 5.0);
    let zone = 1.0 - smoothstep(0.80 - px, 0.80 + px, r);
    let ring_b = band(r, 0.66, 0.05) * (0.3 + 0.7 * (0.5 + 0.5 * sin(-a * 2.0 + t * 0.85 + 1.2)));
    // The blade edge, lit like ground metal, brighter on the looking side.
    let lip = band(d_ap, 0.0, 0.012 + px) * (1.0 - open * 0.6);
    // The housing: a turned ring with a fine index of sixty ticks.
    let housing = smoothstep(0.84 - px, 0.84 + px, r);
    let groove = 0.5 + 0.5 * sin(r * 240.0);
    let ticks_at = fract(a / 6.2831853 * 60.0 + 0.5);
    let tick = (1.0 - smoothstep(0.05, 0.16, abs(ticks_at - 0.5)))
        * smoothstep(0.875, 0.875 + px, r) * (1.0 - smoothstep(0.915 - px, 0.915, r));
    let fall = 0.5 + 0.5 * dot(n, vec2<f32>(-0.6, -0.8));
    // The emitter on the housing where the sightline leaves the lens.
    let emit = pow(facing, 36.0) * band(r, 0.905, 0.045);
    let beam = pow(facing, 10.0) * band(r, 0.62, 0.17) * (1.0 - open);
    // Glints inside the opening: the lens deep inside, catching the room.
    let g1 = q - dir * ap * 0.42 * turned;
    let g2 = q - vec2<f32>(-0.32, -0.38) * ap;
    var col: vec3<f32>;

    if (pale > 0.5) {
        let graphite = vec3<f32>(0.17, 0.18, 0.20);
        let jewel = mix(iris, white, 0.12);
        // Pearl glass, the stone's colour in its fibres.
        col = ground * (1.0 - 0.06 * r * r);
        let stone = (0.16 + 0.50 * inner * fibres * burn + 0.22 * lobes * band(r, 0.56, 0.16) * burn) * zone;
        col = mix(col, jewel, clamp(stone, 0.0, 0.85));
        col = mix(col, mix(second, white, 0.35), clamp(ring_b * 0.22 * burn * zone, 0.0, 1.0));
        col = mix(col, jewel, clamp(beam * 0.6, 0.0, 1.0));
        // The opening: deep, a graphite well with the iris colour in it.
        var deep = mix(graphite * 0.55, iris * 0.35, 0.35) * (0.75 + 0.25 * rq / max(ap, 0.01));
        deep += white * 0.55 * exp(-dot(g1, g1) * 220.0);
        deep += white * 0.25 * exp(-dot(g2, g2) * 400.0);
        deep += iris * 0.18 * band(rq, ap * 0.55, 0.02);
        col = mix(col, deep, open);
        col = mix(col, white, clamp(lip * (0.55 + 0.35 * facing), 0.0, 1.0));
        col = mix(col, graphite, band(d_ap, 0.02, 0.008) * 0.35);
        // The setting: graphite linework on pale metal.
        let metal = mix(ground, graphite, 0.10 + 0.06 * groove) * (0.97 + 0.05 * fall);
        col = mix(col, metal, housing);
        col = mix(col, graphite, band(r, 0.84, 0.006 + px * 0.5) * 0.75);
        col = mix(col, graphite, tick * 0.55);
        col = mix(col, graphite, band(r, 0.975, 0.008 + px * 0.5) * 0.8);
        col = mix(col, white, band(r, 0.955, 0.012) * fall * 0.7);
        col = mix(col, jewel, clamp(emit * 1.4, 0.0, 1.0));
        // One crisp highlight on the glass.
        let h = p - vec2<f32>(-0.34, -0.44);
        col = mix(col, white, exp(-(h.x * h.x * 18.0 + h.y * h.y * 40.0)) * 0.75);
    } else {
        // The glass: dark, a breath of the iris colour inside.
        col = mix(ground, iris, 0.05 + 0.05 * energy) * (1.0 - 0.30 * r * r);
        let light = (0.05 + 0.55 * inner * fibres * burn + 0.20 * lobes * band(r, 0.56, 0.16) * burn) * zone;
        col += iris * light;
        col += second * ring_b * 0.45 * burn * zone;
        col += mix(iris, white, 0.4) * beam * 0.55;
        // The opening: near black, with the lens deep inside.
        var deep = ground * 0.35 + iris * 0.035;
        deep += mix(iris, white, 0.6) * 0.65 * exp(-dot(g1, g1) * 260.0) * (0.4 + 0.6 * turned);
        deep += white * 0.18 * exp(-dot(g2, g2) * 420.0);
        deep += iris * 0.20 * band(rq, ap * 0.55, 0.018);
        col = mix(col, deep, open);
        col += mix(iris, white, 0.55) * lip * (0.45 + 0.35 * energy + 0.35 * facing);
        // The housing: turned dark metal, lit from the top left.
        let metal = mix(ground, white, 0.05 + 0.025 * groove + 0.08 * fall * fall);
        col = mix(col, metal, housing);
        col = mix(col, vec3<f32>(0.0), band(r, 0.84, 0.008 + px * 0.5) * 0.8);
        col += white * tick * 0.14;
        col += mix(white, iris, 0.4) * band(r, 0.965, 0.014 + px * 0.5) * (0.10 + 0.40 * fall);
        col += mix(iris, white, 0.35) * emit * (1.3 + 0.5 * energy);
        // A soft reflection on the glass, and one crisp highlight.
        col += white * 0.05 * band(r, 0.72, 0.05) * pow(max(dot(n, vec2<f32>(-0.6, -0.8)), 0.0), 5.0);
        let h = p - vec2<f32>(-0.34, -0.44);
        col += white * exp(-(h.x * h.x * 18.0 + h.y * h.y * 40.0)) * 0.16;
    }

    return rune_from_srgb(vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), body));
}
