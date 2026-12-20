// The map's atmosphere: a studio table lit from where the work is, a quiet
// coordinate lattice that is there under the lamp and gone by the corners,
// and triangular dither so no gradient bands in 8 bits.
// Static: no clock, so a resting map draws nothing.
//
// params: 0..3 ground, 4..7 light, 8..11 lattice ink (all linear RGBA),
//         12 light strength, 13..14 light centre (0..1), 15 light theme.

// Interleaved gradient noise: one multiply-add and two fracts a sample,
// and no visible grain of its own.
fn mc_ign(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let size = max(u_rune.size, vec2<f32>(1.0));
    let px = in.uv * size;
    // The ground: a deep, cool night, or a warm, pale paper by day.
    let base = rune_linear_to_srgb(u_rune.params[0].rgb);
    let light = rune_linear_to_srgb(u_rune.params[1].rgb);
    let ink = rune_linear_to_srgb(u_rune.params[2].rgb);
    let strength = u_rune.params[3].x;
    let centre = vec2<f32>(u_rune.params[3].y, u_rune.params[3].z) * size;
    let pale = u_rune.params[3].w;
    let ground = mix(
        mix(base, vec3<f32>(0.030, 0.032, 0.036), 0.6),
        mix(base, vec3<f32>(0.965, 0.949, 0.918), 0.7),
        pale,
    );

    // One wide pool of light and a tighter one inside it.
    let reach = vec2<f32>(size.x * 0.62, size.y * 0.80);
    let d = (px - centre) / reach;
    let r2 = dot(d, d);
    let pool = exp(-r2 * 2.4);
    let heart = pool * pool * pool * pool;
    // By day the lamp only warms the middle of the paper: the linework, not
    // the light, carries the map.
    let lamp_k = strength * mix(1.0, 0.42, pale);
    var col = mix(ground, light, lamp_k * (0.7 * pool + 0.3 * heart));

    // Two far lights give the dark its depth: a cool one high on the left,
    // a green one low on the right. Night only, and barely there.
    let far_a = (px - size * vec2<f32>(0.16, 0.06)) / (size * 0.58);
    let far_b = (px - size * vec2<f32>(0.90, 1.00)) / (size * 0.62);
    let tint = exp(-dot(far_a, far_a) * 2.2) * vec3<f32>(0.010, 0.026, 0.060)
        + exp(-dot(far_b, far_b) * 2.2) * vec3<f32>(0.004, 0.038, 0.030);
    col += (1.0 - pale) * tint;

    // The far edges fall away: into the dark at night, and by day a breath
    // of warm shade, as paper does away from the lamp.
    let edge = smoothstep(0.5, 2.0, r2);
    col *= vec3<f32>(1.0) - edge * mix(vec3<f32>(0.36), vec3<f32>(0.020, 0.026, 0.038), pale);

    // The lattice: a point every 32, a brighter one every fourth. It is lit
    // by the same lamp, so it is gone before the window's corners.
    let cell = px / 32.0;
    let near = (fract(cell) - 0.5) * 32.0;
    let id = floor(cell);
    let major = step(abs(id.x - 4.0 * round(id.x / 4.0)), 0.5)
        * step(abs(id.y - 4.0 * round(id.y / 4.0)), 0.5);
    let dot_r = mix(0.58, 0.98, major);
    let mark = 1.0 - smoothstep(dot_r - 0.5, dot_r + 0.5, length(near));
    let lamp = exp(-r2 * 1.7);
    let lit = mix(0.07, 0.2, major) * (0.06 + 0.94 * lamp);
    col = mix(col, ink, mark * lit);

    // Triangular noise, one code value wide.
    let n = mc_ign(in.pos.xy) + mc_ign(in.pos.yx + vec2<f32>(47.0, 17.0)) - 1.0;
    col += vec3<f32>(n / 255.0);
    return rune_from_srgb(vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0));
}
