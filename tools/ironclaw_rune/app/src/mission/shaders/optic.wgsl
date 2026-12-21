// Nova's rotating dotted sphere (ascii-shade inspired, T1 Soot & Lime)
// inside a recessed soot/alabaster bay with a delicate lunar bronze rim.
// params[0] = recessed bay fill, params[1] = active signal tint (lime/bronze),
// params[2] = (turn, energy, compact, light_scheme).
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let body = rune_linear_to_srgb(u_rune.params[0].rgb);
    let signal = rune_linear_to_srgb(u_rune.params[1].rgb);
    let state = u_rune.params[2];
    let turn = state.x;
    let energy = state.y;
    let compact = state.z;
    let light_mode = state.w;

    // Normalized square space [-1, 1], with slight breathing margin.
    let uv = in.uv * 2.0 - vec2<f32>(1.0);
    let radius = mix(0.84, 0.88, compact);
    let p = uv / radius;
    let r2 = dot(p, p);

    // Subtle matte backdrop inside the optic tile.
    let px = max(0.002, fwidth(length(p)) * 0.6);
    var col = body;
    var alpha = 0.0;

    // Subtle hairline orbital ring hugging the sphere silhouette.
    let ring = 1.0 - smoothstep(0.0, px * 1.6, abs(sqrt(max(r2, 0.0)) - 0.99));
    col = mix(col, signal, ring * mix(0.24, 0.16, compact));
    alpha = max(alpha, ring * mix(0.26, 0.18, compact));

    if (r2 <= 1.02) {
        // Dotted sphere lattice density: finer when large, crisp when compact.
        let count = mix(11.0, 6.0, compact);
        let grid = p * count;
        let cell = floor(grid) + vec2<f32>(0.5);
        let local = grid - cell;
        let sc = cell / count;
        let sr2 = dot(sc, sc);

        if (sr2 < 0.96) {
            let sz = sqrt(max(0.0, 1.0 - sr2));
            let n_raw = vec3<f32>(sc.x, -sc.y, sz);

            // Slight yaw driven by `aim.turn` when Nova steps between decisions.
            let yaw = turn * 0.85 - 0.25;
            let cy = cos(yaw);
            let sy = sin(yaw);
            let n = vec3<f32>(n_raw.x * cy + n_raw.z * sy, n_raw.y, -n_raw.x * sy + n_raw.z * cy);

            // Key light from upper-left; shifts slightly brighter with energy.
            let ldir = normalize(vec3<f32>(-0.55, 0.58, 0.62));
            let diff = clamp(dot(n, ldir), 0.0, 1.0);
            let spec = pow(max(dot(reflect(-ldir, n), vec3<f32>(0.0, 0.0, 1.0)), 0.0), 8.0);
            let shade = clamp(0.14 + diff * 0.72 + spec * (0.28 + 0.16 * energy), 0.08, 1.0);

            // Dot radius tracks shading like a precision halftone sphere.
            let dot_r = mix(0.13, 0.44, shade) * mix(1.0, 1.08, compact);
            let dist = length(local);
            let aa = max(0.03, fwidth(dist) * 0.65);
            let dot_cov = 1.0 - smoothstep(dot_r - aa, dot_r + aa, dist);

            // Neutral lunar ivory base -> signal accent on the lit hemisphere.
            let quiet_ink = mix(vec3<f32>(0.68, 0.64, 0.59), vec3<f32>(0.42, 0.39, 0.35), light_mode);
            let peak_ink = mix(vec3<f32>(0.96, 0.96, 0.94), vec3<f32>(0.10, 0.10, 0.09), light_mode);
            let tint_mix = smoothstep(0.32, 0.86, shade) * (0.58 + 0.42 * energy);
            let dot_col = mix(mix(quiet_ink, peak_ink, diff * 0.35), signal, tint_mix);

            let edge_fade = 1.0 - smoothstep(0.84, 0.98, sr2);
            let cov = dot_cov * edge_fade * (mix(0.38, 0.46, light_mode) + 0.58 * shade);
            col = mix(col, dot_col, cov);
            alpha = max(alpha, cov);
        }
    }

    return rune_from_srgb(vec4<f32>(saturate(col), saturate(alpha)));
}
