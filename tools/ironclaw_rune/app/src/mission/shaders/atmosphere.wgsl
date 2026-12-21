// Stationary drafting paper. Params 0..2 are ground, overhead light and
// line ink in linear RGB. 3 holds pitch, centre.xy and daylight, 4 is
// the window surface and 5.x indicates a visible status bar.
fn tooth(q: vec2<f32>) -> f32 {
    var p = fract(q.xyx * vec3<f32>(0.1031, 0.1030, 0.0973));
    p += dot(p, p.yzx + vec3<f32>(33.33));
    return fract((p.x + p.y) * p.z);
}

// Snap the drafting origin to a pixel centre. The grid itself is measured
// in points so that the registration marks stay legible on a Retina panel.
fn ruling(q: vec2<f32>, pitch: f32) -> f32 {
    let minor = abs(q - pitch * round(q / pitch));
    let major = abs(q - 4.0 * pitch * round(q / (4.0 * pitch)));
    let fine = 1.0 - smoothstep(0.0, 0.89, min(minor.x, minor.y));
    let rule = 1.0 - smoothstep(0.0, 0.96, min(major.x, major.y));
    let mark = rule * (1.0 - smoothstep(4.0, 5.0, max(major.x, major.y)));
    return 0.018 * fine + 0.028 * rule + 0.17 * mark;
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let size = max(u_rune.size, vec2<f32>(1.0));
    let sheet = u_rune.params[3];
    let day = sheet.w;
    let paper = rune_linear_to_srgb(u_rune.params[0].rgb);
    let light = rune_linear_to_srgb(u_rune.params[1].rgb);
    let ink = rune_linear_to_srgb(u_rune.params[2].rgb);
    let local = in.uv * size;
    let pixel = 1.0 / u_rune.scale;
    let q = local - (floor(sheet.yz * size / pixel) + 0.5) * pixel;
    let p = q / size;
    // A broad softbox, higher and to the left of the work.
    let field = (p + vec2<f32>(0.08, 0.15)) * vec2<f32>(1.56, 1.20);
    var col = mix(paper, light, exp(-2.5 * dot(field, field)));
    let edge = max(abs(in.uv.x - 0.5), abs(in.uv.y - 0.5));
    let fade = 1.0 - smoothstep(0.32, 0.54, edge);
    col = mix(col, ink, ruling(q, sheet.x) * fade);

    let bottom = mix(size.y, size.y - local.y, u_rune.params[5].x);
    let margin = min(local.y, bottom);
    let window = rune_linear_to_srgb(u_rune.params[4].rgb);
    col = mix(window, col, smoothstep(0.0, 46.0, margin));
    col = mix(col, ink, 0.12 * (1.0 - smoothstep(0.65, 1.25, margin)));
    // Triangular dither in device pixels, with a slightly coarser tooth
    // on cotton. No time input, so the texture stays still while panning.
    let xy = floor(in.pos.xy);
    let grain = tooth(xy) + tooth(xy.yx + vec2<f32>(73.0, 11.0)) - 1.0;
    col += vec3<f32>(grain * mix(0.012, 0.016, day));
    return rune_from_srgb(vec4<f32>(saturate(col), 1.0));
}
