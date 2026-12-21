// Nova's aperture. 0 body, 1 signal, 2 recess (linear RGB).
// 3 = page turn, energy, compact, daylight. No independent animation.
fn coverage(d: f32) -> f32 {
    let aa = max(0.0001, fwidth(d) * 0.58);
    return 1.0 - smoothstep(-aa, aa, d);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let body = rune_linear_to_srgb(u_rune.params[0].rgb);
    let signal = rune_linear_to_srgb(u_rune.params[1].rgb);
    let well = rune_linear_to_srgb(u_rune.params[2].rgb);
    let state = u_rune.params[3];
    let turn = state.x;
    let energy = state.y;
    let compact = state.z;
    let day = state.w;
    let p = 2.0 * (in.uv - 0.5);
    let r = length(p);
    // A 112-degree opening. The fixed, wider sweep and the two machined
    // signal bands share one outside diameter. Keep both bands at 34 pt.
    let angle = -0.59 + 0.72 * turn;
    let axis = vec2<f32>(cos(angle), sin(angle));
    let sector = (0.55557 * r - dot(p, axis)) / 0.83147;
    let gap = 0.04 + 0.017 * compact + 0.03 * turn;
    let outside = r - 0.806;
    let back = max(outside, 0.513 - 0.038 * compact - r);
    let front = max(outside, 0.42 - 0.049 * compact + 0.038 * turn - r);
    let cut = 0.039 + compact * 0.009 - abs(r - 0.61) - select(0.0, 1.0, u_rune.size.x < 26.0);
    let fixed = coverage(max(back, gap - sector));
    let jaw = coverage(max(max(front, cut), gap + sector));
    let iris = coverage(r - (0.206 + 0.046 * energy + 0.014 * compact - 0.06 * turn));

    // Satin finish, with a fixed light source and crisp unlit cut edges.
    let slope = dot(p, vec2<f32>(0.36, 0.78));
    let satin = (0.10 + slope * 0.098) * (1.0 - day * 0.42);
    let metal = mix(body, well, satin);
    let enamel = mix(signal, well, satin * 0.68);
    let col = select(metal, enamel, sector < 0.0);
    return rune_from_srgb(vec4<f32>(mix(col, signal, iris), max(max(fixed, jaw), iris)));
}
