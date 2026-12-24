// What `orrery.wgsl` finds around it. That file is the Rune app's, byte for byte, and speaks to the names
// Rune gives an element's shader; here they are made from what the window's host binds
// (`patches/0003-ui-shader-element.patch`, `pkg/ui/ui_shader.h`): one block of vectors, one picture of
// numbers. `orrery/scene.blood` fills the block, `orrery/pack.blood` the picture.
struct RuneShaderTex { atlas_uv: vec4<f32> };
struct RuneShaderUniforms {
    params: array<vec4<f32>, 12>,
    // The page in points, and its pixels per point.
    size: vec2<f32>,
    scale: f32,
    // How far the planets have turned about themselves, 0 to 1. One number for all of them: a byte in a body's own
    // would turn them by jerks one can see.
    spin: f32,
    tex: array<RuneShaderTex, 1>,
};
struct RuneShaderIn {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};
@group(0) @binding(0) var<uniform> u_rune: RuneShaderUniforms;
@group(0) @binding(1) var t_tex0: texture_2d<f32>;

fn rune_linear_to_srgb(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(1.055 * pow(v, vec3<f32>(1.0 / 2.4)) - 0.055, v * 12.92, v <= vec3<f32>(0.0031308));
}
fn rune_srgb_to_linear(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(pow((v + 0.055) / 1.055, vec3<f32>(2.4)), v / 12.92, v <= vec3<f32>(0.04045));
}
// The target stores sRGB and blends in linear light, so a colour is handed over linear.
fn rune_from_srgb(c: vec4<f32>) -> vec4<f32> {
    let a = clamp(c.a, 0.0, 1.0);
    return vec4<f32>(rune_srgb_to_linear(c.rgb) * a, a);
}
