// A static wash of pigment and a compass engraved about the stage lamp.
// 0 paper, 1 lamp, 2 engraving (linear), 3 (waiting, centre.xy, daylight),
// 4 window paper, 5.x status bar visible.
fn tooth(q: vec2<f32>) -> f32 {
    var p = fract(q.xyx * vec3<f32>(0.1031, 0.1030, 0.0973));
    p += dot(p, p.yzx + vec3<f32>(33.33));
    return fract((p.x + p.y) * p.z);
}

fn pigment(q: vec2<f32>) -> f32 {
    let p = floor(q);
    let f = smoothstep(vec2<f32>(0.0), vec2<f32>(1.0), fract(q));
    let a = mix(tooth(p), tooth(p + vec2<f32>(1.0, 0.0)), f.x);
    let b = mix(tooth(p + vec2<f32>(0.0, 1.0)), tooth(p + vec2<f32>(1.0)), f.x);
    return mix(a, b, f.y);
}

// Rotate between glazes so the tooth doesn't follow a square lattice.
fn wash(q: vec2<f32>) -> f32 {
    let brush = mat2x2<f32>(1.72, 1.29, -1.29, 1.72);
    var p = q;
    var value = 0.0;
    var weight = 0.47;
    for (var i = 0; i < 5; i++) {
        value += weight * (pigment(p) - 0.5);
        p = brush * p + vec2<f32>(13.1, 3.4);
        weight *= 0.55;
    }
    return value;
}

fn hair(distance: f32) -> f32 {
    return 1.0 - smoothstep(0.0, 1.05, abs(distance));
}

fn compass(q: vec2<f32>, unit: f32) -> f32 {
    let r = length(q);
    let t = r / unit;
    let rim = r - 3.0 * unit;
    let ring = hair((t - round(t)) * unit);
    let axes = hair(min(abs(q.x), abs(q.y)));
    // Minute divisions and longer marks every ten degrees on the limb.
    let a = atan2(q.y, q.x + 0.0001) * 57.29578;
    let tick = hair((a - 2.0 * round(a / 2.0)) * r * 0.0174533);
    let major = hair((a - 10.0 * round(a / 10.0)) * r * 0.0174533);
    let scale = tick * (1.0 - smoothstep(2.0, 3.0, abs(rim + 4.0)))
              + major * (1.0 - smoothstep(5.0, 6.0, abs(rim + 7.0)));
    let cross = abs(abs(q) - vec2<f32>(3.0 * unit));
    let jewel = hair(min(cross.x + abs(q.y), cross.y + abs(q.x)) - 4.0);
    let face = 0.076 * ring + 0.043 * axes + 0.088 * hair(rim - 5.0)
             + 0.092 * scale + 0.28 * jewel;
    return face * smoothstep(0.55, 1.7, t) * (1.0 - smoothstep(4.1, 6.5, t));
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let size = max(u_rune.size, vec2<f32>(1.0));
    let state = u_rune.params[3];
    let day = state.w;
    let paper = rune_linear_to_srgb(u_rune.params[0].rgb);
    let lamp = rune_linear_to_srgb(u_rune.params[1].rgb);
    let ink = rune_linear_to_srgb(u_rune.params[2].rgb);
    let q = (in.uv - state.yz) * size;
    let p = q / size.y;
    let r = length(p);
    let grain = tooth(floor(in.pos.xy)) + tooth(floor(in.pos.yx) + vec2<f32>(73.0, 11.0)) - 1.0;
    let cloud = wash(p * vec2<f32>(4.3, 6.8) + vec2<f32>(5.3, 8.1));
    let strokes = wash(vec2<f32>(p.x * 8.0, (p.y + p.x * 0.45 + cloud * 0.18) * 18.0));
    let scatter = cloud + strokes * 0.5;
    let field = p + vec2<f32>(cloud, strokes) * 0.19;
    let pool = exp(-dot(field, field) * 5.3);
    let blue = field + vec2<f32>(0.405, 0.284);
    let plum = field - vec2<f32>(0.52, -0.26);
    let band = abs(p.y + 0.44 * p.x - 0.28 + scatter * 0.27);
    let sunset = exp(-band * band * 34.0) * smoothstep(-0.38, 0.57, p.x + cloud);
    let ochre = mix(vec3<f32>(0.50, 0.265, 0.203), vec3<f32>(0.95, 0.72, 0.39), day);
    let azure = mix(vec3<f32>(0.13, 0.295, 0.505), vec3<f32>(0.44, 0.68, 0.78), day);
    let mauve = mix(vec3<f32>(0.34, 0.192, 0.36), vec3<f32>(0.82, 0.63, 0.56), day);

    var col = mix(paper, lamp, pool * (0.84 + cloud * 0.3));
    col = mix(col, azure, exp(-dot(blue, blue) * 6.5) * (0.36 + scatter * 0.66) * (1.0 - 0.44 * day));
    col = mix(col, mauve, exp(-dot(plum, plum) * 6.4) * (0.38 + scatter * 0.6));
    col = mix(col, ochre, sunset * (0.29 + 0.46 * strokes + 0.13 * state.x) + state.x * pool * 0.06);
    col += vec3<f32>(scatter * 0.056 + strokes * 0.023);
    col *= 1.0 - smoothstep(0.37, 1.0, r) * mix(0.32, 0.043, day);

    // Scattered pinpricks in the outer wash, clear of the working centre.
    let cell = q / 29.0;
    let id = floor(cell);
    let star = vec2<f32>(tooth(id), tooth(id + vec2<f32>(91.7))) * 0.88 + 0.06;
    let dust = (1.0 - smoothstep(0.1, 1.22, length(fract(cell) - star) * 29.0))
        * smoothstep(0.69, 1.0, tooth(id + vec2<f32>(4.9, 31.7))) * smoothstep(0.14, 0.51, r);
    col = mix(col, ink, compass(q, max(78.0, size.y * 0.149)) + dust * 0.47);
    // Bleed the pigment into the window paper at the title and status
    // bars. A single brass hairline finishes each glazed edge.
    let bottom = mix(size.y, (1.0 - in.uv.y) * size.y, u_rune.params[5].x);
    let margin = min(in.uv.y * size.y, bottom);
    let window = rune_linear_to_srgb(u_rune.params[4].rgb);
    col = mix(window, col, 0.18 + 0.82 * smoothstep(0.0, 76.0, margin));
    col = mix(col, ink, 0.095 * (1.0 - smoothstep(0.5, 1.2, margin)));
    // Triangular dither in screen pixels, over every layer including the etching.
    col += vec3<f32>(grain * mix(0.023, 0.022, day));
    return rune_from_srgb(vec4<f32>(saturate(col), 1.0));
}
