// Nova: a soft round body with a small companion moon. Nothing in it
// looks or opens; it is not an eye. The moon sits on the side of what
// Nova is holding up, and for the moment Nova switches from one thing to
// the next the moon slips in close to the body and swings round, then
// settles. The body breathes in light only through its colours: calm and
// pale when all is quiet, cool while agents work, warm when something
// needs the person.
//
// Nothing here moves by itself: the look is a `Live` vec4 that `nova.rs`
// steps for one ~380 ms switch and then leaves.
//
// params: 0 main light (linear RGBA), 1 second light, 2 ground,
//         3 (clock seconds, energy 0..1, light theme, unused),
//         4 look (dir x, dir y, lean 0..1, gathered 0..1).

fn disc(p: vec2<f32>, c: vec2<f32>, r: f32, px: f32) -> f32 {
    return 1.0 - smoothstep(r - px, r + px, length(p - c));
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let p = (in.uv - vec2<f32>(0.5)) * 2.0;
    let main = rune_linear_to_srgb(u_rune.params[0].rgb);
    let second = rune_linear_to_srgb(u_rune.params[1].rgb);
    let energy = clamp(u_rune.params[3].y, 0.0, 1.0);
    let pale = u_rune.params[3].z;
    let look = u_rune.params[4];
    let dir_raw = look.xy;
    let has_dir = step(0.0001, length(dir_raw));
    let dir = mix(vec2<f32>(0.0, 1.0), dir_raw / max(length(dir_raw), 0.0001), has_dir);
    let gathered = clamp(look.w, 0.0, 1.0);
    let white = vec3<f32>(1.0);
    let px = 1.5 * 2.0 / max(u_rune.pixel_size.x, 1.0);

    // The body: round, softly lit from the top left.
    let body_r = 0.54;
    let bc = -dir * 0.04;
    let body = disc(p, bc, body_r, px);
    let q = (p - bc) / body_r;
    // A gentle two-tone wash across the body, top left to bottom right.
    let wash = clamp(0.5 + 0.5 * dot(q, vec2<f32>(0.62, 0.78)), 0.0, 1.0);
    var col = mix(mix(main, white, 0.38), mix(main, second, 0.42), wash);
    // Rounded: lighter toward the top left, a soft shade under the rim.
    let lift = exp(-dot(q - vec2<f32>(-0.38, -0.46), q - vec2<f32>(-0.38, -0.46)) * 2.2);
    col = mix(col, white, lift * 0.32);
    let rim = smoothstep(0.72, 1.0, length(q));
    col = mix(col, col * 0.82, rim * 0.5);

    // The moon: on the side of what Nova holds up; in close while it
    // switches.
    let moon_at = bc + dir * mix(0.78, 0.62, gathered);
    let moon_r = mix(0.13, 0.11, gathered);
    let moon = disc(p, moon_at, moon_r, px);
    let mq = (p - moon_at) / moon_r;
    var moon_col = mix(main, white, 0.55);
    moon_col = mix(moon_col, white, exp(-dot(mq + vec2<f32>(0.4, 0.45), mq + vec2<f32>(0.4, 0.45)) * 2.0) * 0.4);

    // A faint halo of the body's light round both.
    let d = max(length(p - bc) - body_r, 0.0);
    let halo = exp(-d * d * 60.0) * (1.0 - body) * (1.0 - moon);
    let alive = 0.55 + 0.45 * energy;

    var out_col = col;
    var alpha = body;
    out_col = mix(out_col, moon_col, moon);
    alpha = max(alpha, moon);
    if (pale > 0.5) {
        out_col = mix(out_col, out_col * 0.9, 0.2);
        let glow = halo * 0.16 * alive;
        out_col = mix(main, out_col, clamp(alpha / max(alpha + glow, 0.0001), 0.0, 1.0));
        alpha = alpha + glow;
    } else {
        out_col = out_col * (0.82 + 0.18 * alive);
        let glow = halo * 0.28 * alive;
        out_col = mix(main, out_col, clamp(alpha / max(alpha + glow, 0.0001), 0.0, 1.0));
        alpha = alpha + glow;
    }

    return rune_from_srgb(vec4<f32>(clamp(out_col, vec3<f32>(0.0), vec3<f32>(1.0)), clamp(alpha, 0.0, 1.0)));
}
