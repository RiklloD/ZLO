// The map's atmosphere: a deep field lit from where the work is, a quiet
// coordinate lattice, and triangular dither so no gradient bands in 8 bits.
// Static: no clock, so a resting map draws nothing.
//
// params: 0..3 ground, 4..7 light, 8..11 lattice ink (all linear RGBA),
//         12 light strength, 13..14 light centre (0..1), 15 light theme.

fn mc_hash(p: vec2<f32>) -> f32 {
    var q = fract(vec3<f32>(p.xyx) * vec3<f32>(0.1031, 0.1030, 0.0973));
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let size = max(u_rune.size, vec2<f32>(1.0));
    let px = in.uv * size;
    let ground = rune_linear_to_srgb(u_rune.params[0].rgb);
    let light = rune_linear_to_srgb(u_rune.params[1].rgb);
    let ink = rune_linear_to_srgb(u_rune.params[2].rgb);
    let strength = u_rune.params[3].x;
    let centre = vec2<f32>(u_rune.params[3].y, u_rune.params[3].z) * size;
    let pale = u_rune.params[3].w;

    // One wide pool of light and a tighter one inside it.
    let reach = vec2<f32>(size.x * 0.62, size.y * 0.80);
    let d = (px - centre) / reach;
    let r2 = dot(d, d);
    let pool = exp(-r2 * 2.4);
    let heart = exp(-r2 * 9.0);
    var col = mix(ground, light, strength * (0.62 * pool + 0.38 * heart));

    // The far edges fall away a little, more in the dark.
    let edge = smoothstep(0.55, 1.9, r2);
    col *= 1.0 - edge * mix(0.34, 0.05, pale);

    // The lattice: a point every 32, a brighter one every fourth, strongest
    // where the light is.
    let cell = px / 32.0;
    let near = (fract(cell) - 0.5) * 32.0;
    let id = floor(cell);
    let major = step(abs(id.x - 4.0 * round(id.x / 4.0)), 0.5)
        * step(abs(id.y - 4.0 * round(id.y / 4.0)), 0.5);
    let dot_r = mix(0.62, 1.05, major);
    let mark = 1.0 - smoothstep(dot_r - 0.45, dot_r + 0.45, length(near));
    let lit = mix(0.11, 0.30, major) * (0.35 + 0.65 * pool);
    col = mix(col, ink, mark * lit);

    // Triangular noise, one code value wide.
    let n = mc_hash(in.pos.xy) + mc_hash(in.pos.xy + vec2<f32>(57.0, 113.0)) - 1.0;
    col += vec3<f32>(n / 255.0);
    return rune_from_srgb(vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0));
}
