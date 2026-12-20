// Nova's compass. 0 ivory, 1 state enamel, 2 well (linear RGBA),
// 3 (page turn, energy, compact, daylight). The page owns all motion.
fn coverage(d: f32) -> f32 {
    let aa = max(0.0001, fwidth(d) * 0.54);
    return 1.0 - smoothstep(-aa, aa, d);
}

fn rotate(p: vec2<f32>, a: f32) -> vec2<f32> {
    return mat2x2<f32>(cos(a), sin(a), -sin(a), cos(a)) * p;
}

// Fold four identical compass points onto the positive x axis. The
// signed transverse coordinate changes side at each raised ridge.
fn needle(p: vec2<f32>) -> vec2<f32> {
    let q = abs(p);
    let side = select(-p.x * sign(p.y), p.y * sign(p.x), q.x > q.y);
    return vec2<f32>(max(q.x, q.y), side);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let ivory = rune_linear_to_srgb(u_rune.params[0].rgb);
    let edge = rune_linear_to_srgb(u_rune.params[1].rgb);
    let ground = rune_linear_to_srgb(u_rune.params[2].rgb);
    let state = u_rune.params[3];
    let turn = state.x;
    let compact = state.z;
    let day = state.w;
    let flare = 0.05 * state.y + 0.12 * abs(turn);
    let p = rotate((in.uv - 0.5) * 2.0, turn * 0.24);
    let r = length(p);
    let px = 2.0 / max(1.0, u_rune.size.x);
    let metal = mix(vec3<f32>(0.99, 0.81, 0.54), vec3<f32>(0.57, 0.29, 0.08), day);
    let alloy = mix(metal, edge, 0.78);
    let glow = exp(-r * r * (6.8 - 8.0 * flare)) * (1.0 - smoothstep(0.64, 0.89, r));
    var alpha = glow * (0.43 + flare);
    var col = mix(ground, edge, 0.79);

    // One revolving ellipse and a circular limb. At keycap scale leave
    // only the compass itself and four short arcs between the points.
    let orbit = rotate(p, -0.42 + turn * 0.95);
    let ellipse = length(orbit * vec2<f32>(1.0, 2.12)) - 0.757;
    let track = coverage(abs(ellipse) - px * 0.57);
    let bead = coverage(length(orbit - vec2<f32>(0.757, 0.0)) - 0.039);
    let clearance = smoothstep(0.065, 0.16, min(abs(p.x), abs(p.y)));
    let rim = coverage(abs(r - 0.622) - px * 0.45) * mix(1.0, clearance, compact);
    let etch = max(rim * 0.86, (1.0 - compact) * max(track * 0.76, bead));
    col = mix(col, mix(alloy, ivory, 0.18 * (1.0 - day)), etch);
    alpha = max(alpha, etch);

    let small = needle(rotate(p, 0.785398 + turn * 0.16));
    let ray = coverage(small.x + 3.3 * abs(small.y) - 0.49);
    let accent = mix(mix(alloy, ground, 0.20), mix(edge, ivory, 0.49), coverage(small.y));
    let diagonal = ray * (1.0 - compact);
    col = mix(col, accent, diagonal);
    alpha = max(alpha, diagonal);

    // Two facets meet along the entire length of each ray. Keep both
    // tips and their keyline inside the same inset during page turns.
    let major = needle(p);
    let slope = mix(3.45, 2.55, compact);
    let cut = major.x + slope * abs(major.y) - 0.806;
    let silhouette = coverage(cut);
    let face = coverage(cut + px * (2.25 + 0.6 * day) * (1.0 - 0.65 * compact));
    let shade = mix(alloy, ground, 0.27 - 0.23 * day);
    let light = mix(ivory, edge, 0.05 + 0.10 * major.x + day * 0.08);
    let facet = mix(shade, light, coverage(major.y));
    let rose = mix(mix(edge, metal, 0.56), facet, face);
    col = mix(col, rose, silhouette);
    alpha = max(alpha, silhouette);
    let pivot = coverage(r - 0.062 - 0.035 * compact);
    col = mix(col, ivory, pivot);
    return rune_from_srgb(vec4<f32>(col, alpha));
}
