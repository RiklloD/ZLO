// A continuous strip folded twice. Read horizontally through the three
// plies, with the diagonal face in front. No texture, clock or backdrop.
// 0 paper, 1 cut edge, 2 ground (linear RGBA), 3 (turn, energy, small, day).
fn coverage(distance: f32) -> f32 {
    let aa = max(0.0001, fwidth(distance) * 0.54);
    return 1.0 - smoothstep(-aa, aa, distance);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let paper = rune_linear_to_srgb(u_rune.params[0].rgb);
    let edge = rune_linear_to_srgb(u_rune.params[1].rgb);
    let ground = rune_linear_to_srgb(u_rune.params[2].rgb);
    let state = u_rune.params[3];
    let turn = state.x;
    let small = state.z;
    let day = state.w;
    let p = in.uv;
    let x = p.x;
    // A bias cut across both free ends. The upper crease lifts on a page
    // turn. Pin the lower crease so the thread never leaves the paper.
    let bias = 0.13 * (x - 0.5) + 0.022 * sin(6.28318 * x);
    let rise = 0.09 * turn;
    let y = (p.y + bias - 0.205 + rise) / (0.59 + rise);
    let t = clamp(y, 0.0, 1.0);
    let bow = t * (1.0 - t);
    let curl = bow * (0.12 + turn * 0.20);
    let left = mix(0.318, 0.163, t) - curl;
    let middle = mix(0.318, 0.682, t) + bow * ((t - 0.5) * 0.78 + turn * 0.42);
    let right = mix(0.837, 0.682, t) + curl;
    let radius = 0.108 + 0.012 * small;
    // On the free ends round the corners ever so slightly. Tighten
    // both bends as they wrap round the top and bottom creases.
    let cap = max(-y, y - 1.0);
    let back_x = select(x - left, x - right, x > 0.5);
    let q = vec2<f32>(abs(back_x) - radius, cap * 0.59) + vec2<f32>(0.028);
    let back = coverage(length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - 0.028);
    let u = (x - middle) / radius;
    let front_q = vec2<f32>(abs(u) - 1.0, cap * 5.4) + vec2<f32>(0.26);
    let face = coverage(length(max(front_q, vec2<f32>(0.0))) + min(max(front_q.x, front_q.y), 0.0) - 0.26);

    // The inside of each fold is shaded by the face above it. Fine
    // parallel cuts on the reverse merge to a solid at printer's size.
    let free = select(t, 1.0 - t, x > 0.5);
    let light = 0.28 + 0.67 * smoothstep(0.10, 1.18, free) + 0.07 * back_x / radius;
    let pleat = 0.5 + 0.5 * cos(6.28318 * (back_x / radius * 3.5 + 0.5));
    let ribs = mix(0.78 + 0.22 * pleat, 1.0, small);
    let underside = mix(ground, paper, (light + 0.08 * small) * ribs);
    let roll = 0.99 - 0.20 * smoothstep(0.22, 1.0, t) + 0.045 * u;
    let front = mix(ground, paper, clamp(roll + day * 0.015, 0.0, 1.0));
    // A single stripe folds over the bottom and becomes the connector.
    let selvedge = 0.76 - 0.20 * small - 0.08 * state.y;
    let stripe = coverage(selvedge - u);
    let tip = coverage(0.96 - t - small * 0.04);
    let colour = mix(underside, mix(front, edge, max(stripe, tip)), face);
    return rune_from_srgb(vec4<f32>(colour, max(face, back)));
}
