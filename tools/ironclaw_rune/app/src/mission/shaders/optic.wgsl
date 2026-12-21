// Nova's three dies. A diagonal cut through the left column and foot
// continues into a sliding enamel key. Page motion drives the split.
fn coverage(d: f32) -> f32 {
    let aa = max(0.0001, fwidth(d) * 0.55);
    return 1.0 - smoothstep(-aa, aa, d);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let body = rune_linear_to_srgb(u_rune.params[0].rgb);
    let signal = rune_linear_to_srgb(u_rune.params[1].rgb);
    let state = u_rune.params[2];
    let turn = state.x;
    let energy = state.y;
    let p = (in.uv - vec2<f32>(0.09)) / 0.82;
    let gap = 0.059 + state.z * 0.008;
    let split = 0.45 - 0.095 * turn;
    let field = max(max(-p.x, -p.y), max(p.x - 1.0, p.y - 1.0));
    // A mast with a mitred head, a plinth and a floating key.
    let mast = max(max(p.x - split + gap, 0.24 - p.x - p.y), p.y + p.x - 0.91);
    let foot = max(max(1.0 - p.x - p.y, 0.61 - p.y), p.x + p.y - 1.79);
    let key = max(max(split - p.x, p.y - (0.61 - gap)),
                  0.11 + 0.11 * (1.0 - energy) + turn * 0.15 - (1.0 - p.x + p.y));
    let paper = coverage(max(field, min(mast, foot)));
    let enamel = coverage(max(field, key));
    return rune_from_srgb(vec4<f32>(mix(body, signal, enamel), max(paper, enamel)));
}
