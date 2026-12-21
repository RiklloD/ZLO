// Matte soot / alabaster ground with subtle lunar orbital rings and fine
// static powder-coat grain. No clock: idle frames cost zero work.
// params[0] = ground, params[1] = stage lift, params[2] = bronze accent,
// params[3] = (base radius in points, centre.x, centre.y, light_scheme).
fn grain(q: vec2<f32>) -> f32 {
    var p = fract(q.xyx * vec3<f32>(0.1031, 0.1030, 0.0973));
    p += dot(p, p.yzx + vec3<f32>(33.33));
    return fract((p.x + p.y) * p.z);
}

fn ring_hairline(dist: f32, r: f32, px: f32) -> f32 {
    return 1.0 - smoothstep(0.0, 1.15 * px, abs(dist - r));
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let size = max(u_rune.size, vec2<f32>(1.0));
    let cfg = u_rune.params[3];
    let ground = rune_linear_to_srgb(u_rune.params[0].rgb);
    let lift = rune_linear_to_srgb(u_rune.params[1].rgb);
    let bronze = rune_linear_to_srgb(u_rune.params[2].rgb);

    let pt = in.uv * size;
    let centre = cfg.yz * size;
    let d = length(pt - centre);
    let max_dim = max(size.x, size.y);

    // Gentle radial warmth centred behind the active stage.
    let falloff = saturate(1.0 - d / (max_dim * 0.56));
    var col = mix(ground, lift, falloff * falloff * mix(0.65, 0.45, cfg.w));

    // Whisper of lunar bronze atmosphere behind the core region.
    let halo = saturate(1.0 - d / (min(size.x, size.y) * 0.48));
    col = mix(col, bronze, halo * halo * halo * mix(0.045, 0.032, cfg.w));

    // Delicate concentric orbital hairline rings (T4 Lunar & Bronze).
    let base_r = max(cfg.x, 120.0);
    let px = 1.0 / max(u_rune.scale, 1.0);
    let r1 = ring_hairline(d, base_r * 1.10, px);
    let r2 = ring_hairline(d, base_r * 1.95, px);
    let r3 = ring_hairline(d, base_r * 2.85, px);
    let orbit = r1 * 0.14 + r2 * 0.09 + r3 * 0.055;
    col = mix(col, bronze, orbit * mix(1.0, 0.82, cfg.w));

    // Static screen-aligned powder-coat grain.
    let pos = floor(pt * u_rune.scale);
    let tooth = grain(pos) + grain(pos.yx + vec2<f32>(73.0, 11.0)) - 1.0;
    col += vec3<f32>(tooth * mix(0.011, 0.010, cfg.w));
    return rune_from_srgb(vec4<f32>(saturate(col), 1.0));
}
