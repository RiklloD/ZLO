// Nova's optic: a lens with a living iris. Two rings of light turn against
// each other round a bright pupil; how hard they burn is Nova's state.
// The turn comes from a `Live` value stepped by the map's own paced clock,
// so nothing here keeps a resting window awake.
//
// At night it is a dark lens that light burns in (added). By day it is a
// pearl the same light is set in like a stone (mixed), so it never goes to
// mud on a bright deck.
//
// params: 0..3 iris (linear RGBA), 4..7 second light, 8..11 ground,
//         12 turn (seconds), 13 energy (0 idle .. 1 urgent), 14 light theme.

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let p = (in.uv - vec2<f32>(0.5)) * 2.0;
    let r = length(p);
    let a = atan2(p.y, p.x);
    let iris = rune_linear_to_srgb(u_rune.params[0].rgb);
    let second = rune_linear_to_srgb(u_rune.params[1].rgb);
    let ground = rune_linear_to_srgb(u_rune.params[2].rgb);
    let t = u_rune.params[3].x;
    let energy = clamp(u_rune.params[3].y, 0.0, 1.0);
    let pale = u_rune.params[3].z;

    let aa = 2.5 / max(u_rune.pixel_size.x, 1.0);
    let body = 1.0 - smoothstep(0.97 - aa, 0.97 + aa, r);

    // Outer ring: three lobes of light drifting one way.
    let sway = sin(a * 2.0 - t * 0.55) * 1.3;
    let lobes = 0.5 + 0.5 * sin(a * 3.0 + t * 1.15 + sway);
    let outer_r = 0.63 + 0.03 * sin(a * 2.0 + t * 0.8);
    let outer = exp(-pow((r - outer_r) / 0.085, 2.0));
    // Inner ring: two lobes, the other way.
    let inner_lobes = 0.5 + 0.5 * sin(-a * 2.0 + t * 0.85 + 1.2);
    let inner = exp(-pow((r - 0.36) / 0.06, 2.0));
    let burn = 0.45 + 0.55 * energy;
    let ring_a = outer * (0.18 + 0.82 * lobes) * burn;
    let ring_b = inner * (0.12 + 0.60 * inner_lobes) * burn;

    let pupil_r = 0.13 + 0.07 * energy;
    let pupil = 1.0 - smoothstep(pupil_r - 0.05, pupil_r + 0.05, r);
    let rim = exp(-pow((r - 0.92) / 0.035, 2.0));
    let fall = 0.5 + 0.5 * dot(normalize(p + vec2<f32>(0.0001)), vec2<f32>(-0.6, -0.8));
    let q = p - vec2<f32>(-0.34, -0.42);
    let white = vec3<f32>(1.0);
    var col: vec3<f32>;

    if (pale > 0.5) {
        // The stone: the iris colour at full strength, and a lit version.
        let jewel = mix(iris, white, 0.16);
        let deep = iris * 0.80;
        // Pearl glass that takes the stone's colour towards its edge.
        col = mix(ground, jewel, (0.20 + 0.10 * energy) + 0.42 * r * r);
        col = mix(col, jewel, clamp(ring_a * 1.15, 0.0, 1.0));
        col = mix(col, mix(second, white, 0.10), clamp(ring_b * 1.05, 0.0, 1.0));
        // The pupil is the deepest of it, with a lit halo so it reads as cut.
        let halo = exp(-pow((r - pupil_r - 0.07) / 0.05, 2.0));
        col = mix(col, white, halo * 0.75);
        col = mix(col, deep, pupil);
        // The setting: a fine dark edge away from the lamp, white under it.
        col = mix(col, deep, rim * (0.16 + 0.42 * (1.0 - fall)));
        col = mix(col, white, rim * 0.85 * fall * fall);
        // One crisp highlight on the glass, and its small echo opposite.
        col = mix(col, white, exp(-dot(q, q) * 26.0) * 0.92);
        let e = p - vec2<f32>(0.30, 0.38);
        col = mix(col, white, exp(-dot(e, e) * 60.0) * 0.35);
    } else {
        // The glass: darker at the rim, a breath of the iris colour inside.
        col = mix(ground, iris, 0.10 + 0.08 * energy) * (1.0 - 0.35 * r * r);
        col += iris * ring_a;
        col += second * ring_b;
        // The pupil and its bloom.
        let bloom = exp(-r * r * 7.0) * (0.25 + 0.35 * energy);
        col = mix(col + iris * bloom, mix(white, iris, 0.18), pupil);
        // A lit rim, brighter where the light falls from the top left, and
        // one crisp highlight on the glass.
        col += mix(white, iris, 0.5) * rim * (0.10 + 0.42 * fall);
        col += vec3<f32>(exp(-dot(q, q) * 20.0) * 0.20);
    }

    return rune_from_srgb(vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), body));
}
