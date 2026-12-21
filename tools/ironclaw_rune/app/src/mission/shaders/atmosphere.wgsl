// Fixed, screen-aligned powder coat. The three colours are linear RGB.
// params[3] carries pitch pitch in points, stage centre and scheme.
fn grain(q: vec2<f32>) -> f32 {
    var p = fract(q.xyx * vec3<f32>(0.1031, 0.1030, 0.0973));
    p += dot(p, p.yzx + vec3<f32>(33.33));
    return fract((p.x + p.y) * p.z);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let size = max(u_rune.size, vec2<f32>(1.0));
    let grid = u_rune.params[3];
    let ground = rune_linear_to_srgb(u_rune.params[0].rgb);
    let lift = rune_linear_to_srgb(u_rune.params[1].rgb);
    let ink = rune_linear_to_srgb(u_rune.params[2].rgb);
    let distance = abs(in.uv - grid.yz);
    var col = mix(ground, lift, saturate(1.0 - distance.x - 0.5 * distance.y));

    // A single physical pixel per rule with a square at each junction.
    let pitch = round(grid.x * u_rune.scale);
    let pos = floor(in.uv * size * u_rune.scale);
    let q = pos - round(grid.yz * size * u_rune.scale);
    let d = abs(q - pitch * round(q / pitch));
    let hairline = 1.0 - step(0.5, min(d.x, d.y));
    let tick = 1.0 - step(1.5 * u_rune.scale, max(d.x, d.y));
    col = mix(col, ink, 0.064 * hairline + 0.17 * tick);

    let tooth = grain(pos) + grain(pos.yx + vec2<f32>(73.0, 11.0)) - 1.0;
    col += vec3<f32>(tooth * mix(0.013, 0.016, grid.w));
    return rune_from_srgb(vec4<f32>(saturate(col), 1.0));
}
