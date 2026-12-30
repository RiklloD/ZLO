// The garden in Metal, by dev/metal-shader. Do not edit: change orrery.wgsl and run that.
// made from 4044185317-35944
// language: metal3.0
#include <metal_stdlib>
#include <simd/simd.h>

using metal::uint;

struct RuneShaderTex {
    metal::float4 atlas_uv;
};
struct type_2 {
    metal::float4 inner[12];
};
struct type_4 {
    RuneShaderTex inner[1];
};
struct RuneShaderUniforms {
    type_2 params;
    metal::float2 size;
    float scale;
    float spin;
    type_4 tex;
};
struct RuneShaderIn {
    metal::float4 pos;
    metal::float2 uv;
    char _pad2[8];
};
struct Spoke {
    float kind;
    float side;
    float along;
    float end;
    metal::float2 across;
    float show;
    float bright;
};
struct Skin {
    metal::packed_float3 col;
    float gloss;
    metal::float3 slope;
};
struct Lantern {
    float cov;
    char _pad1[12];
    metal::packed_float3 col;
    float air;
};
constant float TAU = 6.2831855;
constant int WIDTH = 128;
constant int STRIDE = 10;
constant int BODIES = 250;
constant metal::float2 TILES = metal::float2(56.0, 36.0);
constant int LIST = 12;
constant int SPOKES = 10564;
constant float SWEEP = 0.42;

metal::float3 rune_linear_to_srgb(
    metal::float3 x
) {
    metal::float3 v = metal::clamp(x, metal::float3(0.0), metal::float3(1.0));
    return metal::select((1.055 * metal::pow(v, metal::float3(0.41666666))) - metal::float3(0.055), v * 12.92, v <= metal::float3(0.0031308));
}

metal::float3 rune_srgb_to_linear(
    metal::float3 x_1
) {
    metal::float3 v_1 = metal::clamp(x_1, metal::float3(0.0), metal::float3(1.0));
    return metal::select(metal::pow((v_1 + metal::float3(0.055)) / metal::float3(1.055), metal::float3(2.4)), v_1 / metal::float3(12.92), v_1 <= metal::float3(0.04045));
}

metal::float4 rune_from_srgb(
    metal::float4 c_1
) {
    float a_1 = metal::clamp(c_1.w, 0.0, 1.0);
    metal::float3 _e6 = rune_srgb_to_linear(c_1.xyz);
    return metal::float4(_e6 * a_1, a_1);
}

metal::int2 naga_f2i32(metal::float2 value) {
    return static_cast<metal::int2>(metal::clamp(value, -2147483600.0, 2147483500.0));
}

int naga_mod(int lhs, int rhs) {
    int divisor = metal::select(rhs, 1, (lhs == (-2147483647 - 1) & rhs == -1) | (rhs == 0));
    return lhs - (lhs / divisor) * divisor;
}

int naga_div(int lhs, int rhs) {
    return lhs / metal::select(rhs, 1, (lhs == (-2147483647 - 1) & rhs == -1) | (rhs == 0));
}

metal::float3 texel(
    int n,
    constant RuneShaderUniforms& u_rune,
    metal::texture2d<float, metal::access::sample> t_tex0_
) {
    metal::float4 _e5 = u_rune.tex.inner[0].atlas_uv;
    metal::int2 o = naga_f2i32(_e5.xy);
    metal::float4 _e16 = t_tex0_.read(metal::uint2(as_type<metal::int2>(as_type<metal::uint2>(o) + as_type<metal::uint2>(metal::int2(naga_mod(n, WIDTH), naga_div(n, WIDTH))))), 0);
    metal::float3 c_3 = _e16.xyz;
    metal::float3 a_2 = metal::sqrt(c_3);
    metal::float3 b = metal::sqrt(a_2);
    metal::float3 near_1 = (((a_2 * 0.6620027) + (b * 0.6841221)) - (metal::sqrt(b) * 0.3235836)) - (c_3 * 0.022541147);
    return metal::floor((metal::select(near_1, c_3 * 12.92, c_3 <= metal::float3(0.0031308)) * 255.0) + metal::float3(0.5));
}

float number(
    int n_1,
    constant RuneShaderUniforms& u_rune,
    metal::texture2d<float, metal::access::sample> t_tex0_
) {
    metal::float3 _e1 = texel(n_1, u_rune, t_tex0_);
    return ((metal::dot(_e1, metal::float3(65536.0, 256.0, 1.0)) / 16777215.0) * 8192.0) - 4096.0;
}

metal::float3 colour(
    int n_2,
    constant RuneShaderUniforms& u_rune,
    metal::texture2d<float, metal::access::sample> t_tex0_
) {
    metal::float3 _e1 = texel(n_2, u_rune, t_tex0_);
    metal::float3 _e5 = rune_srgb_to_linear(_e1 / metal::float3(255.0));
    return _e5;
}

float tight(
    float x_2,
    float n_3
) {
    return (x_2 > 0.02) ? metal::pow(metal::max(x_2, 0.02), n_3) : 0.0;
}

float hash3_(
    metal::float3 p
) {
    metal::float3 q_1 = {};
    q_1 = metal::fract(p * 0.1031);
    metal::float3 _e5 = q_1;
    metal::float3 _e6 = q_1;
    metal::float3 _e7 = q_1;
    q_1 = _e5 + metal::float3(metal::dot(_e6, _e7.zyx + metal::float3(31.32)));
    float _e16 = q_1.x;
    float _e18 = q_1.y;
    float _e21 = q_1.z;
    return metal::fract((_e16 + _e18) * _e21);
}

float hash2_(
    metal::float2 p_1
) {
    metal::float3 q_2 = {};
    q_2 = metal::fract(static_cast<metal::float3>(p_1.xyx) * 0.1031);
    metal::float3 _e7 = q_2;
    metal::float3 _e8 = q_2;
    metal::float3 _e9 = q_2;
    q_2 = _e7 + metal::float3(metal::dot(_e8, _e9.yzx + metal::float3(33.33)));
    float _e18 = q_2.x;
    float _e20 = q_2.y;
    float _e23 = q_2.z;
    return metal::fract((_e18 + _e20) * _e23);
}

float noise3_(
    metal::float3 p_2
) {
    metal::float3 i_5 = metal::floor(p_2);
    metal::float3 f = metal::fract(p_2);
    metal::float3 u = (f * f) * (metal::float3(3.0) - (2.0 * f));
    float _e10 = hash3_(i_5);
    float _e16 = hash3_(i_5 + metal::float3(1.0, 0.0, 0.0));
    float x00_ = metal::mix(_e10, _e16, u.x);
    float _e24 = hash3_(i_5 + metal::float3(0.0, 1.0, 0.0));
    float _e30 = hash3_(i_5 + metal::float3(1.0, 1.0, 0.0));
    float x10_ = metal::mix(_e24, _e30, u.x);
    float _e38 = hash3_(i_5 + metal::float3(0.0, 0.0, 1.0));
    float _e44 = hash3_(i_5 + metal::float3(1.0, 0.0, 1.0));
    float x01_ = metal::mix(_e38, _e44, u.x);
    float _e52 = hash3_(i_5 + metal::float3(0.0, 1.0, 1.0));
    float _e58 = hash3_(i_5 + metal::float3(1.0, 1.0, 1.0));
    float x11_ = metal::mix(_e52, _e58, u.x);
    return metal::mix(metal::mix(x00_, x10_, u.y), metal::mix(x01_, x11_, u.y), u.z);
}

float noise2_(
    metal::float2 p_3
) {
    metal::float2 i_6 = metal::floor(p_3);
    metal::float2 f_1 = metal::fract(p_3);
    metal::float2 u_1 = (f_1 * f_1) * (metal::float2(3.0) - (2.0 * f_1));
    float _e10 = hash2_(i_6);
    float _e15 = hash2_(i_6 + metal::float2(1.0, 0.0));
    float _e22 = hash2_(i_6 + metal::float2(0.0, 1.0));
    float _e27 = hash2_(i_6 + metal::float2(1.0, 1.0));
    return metal::mix(metal::mix(_e10, _e15, u_1.x), metal::mix(_e22, _e27, u_1.x), u_1.y);
}

float cloud(
    metal::float3 p_4
) {
    float _e1 = noise3_(p_4);
    float _e9 = noise3_((p_4 * 2.1) + metal::float3(7.0));
    float _e18 = noise3_((p_4 * 4.3) + metal::float3(3.0));
    return ((_e1 * 0.55) + (_e9 * 0.3)) + (_e18 * 0.15);
}

float lamp_at(
    metal::float3 p_5,
    metal::float3 n_4,
    constant RuneShaderUniforms& u_rune
) {
    float e = {};
    metal::float4 _e5 = u_rune.params.inner[4];
    metal::float3 lamp = _e5.xyz;
    metal::float3 v_2 = lamp - p_5;
    float d2_ = metal::dot(v_2, v_2);
    metal::float3 l = v_2 / metal::float3(metal::sqrt(metal::max(d2_, 1.0)));
    float facing = metal::saturate((metal::dot(n_4, l) + 0.18) / 1.18);
    float plain = facing / (1.0 + (d2_ / (270.0 * 270.0)));
    e = plain;
    metal::float4 beam = u_rune.params.inner[9];
    if (beam.z > 0.001) {
        metal::float2 to = metal::normalize(metal::float2(p_5.x - lamp.x, p_5.z - lamp.z) + metal::float2(0.0001));
        float clear = metal::smoothstep(40.0, 210.0, metal::length(p_5.xz - lamp.xz));
        float _e52 = e;
        e = _e52 * ((1.0 + ((beam.z * metal::smoothstep(0.8, 0.995, metal::dot(to, beam.xy))) * clear)) - (beam.z * 0.18));
    }
    metal::float4 ripple = u_rune.params.inner[7];
    if (ripple.y > 0.001) {
        float r_1 = metal::length(p_5.xz - lamp.xz);
        float _e79 = e;
        e = _e79 * (1.0 + (((ripple.y * 0.34) * metal::sin((r_1 * 0.045) - ripple.x)) * metal::smoothstep(620.0, 40.0, r_1)));
    }
    if (ripple.z > 0.001) {
        float r_2 = metal::length(p_5.xz - lamp.xz);
        float crest = metal::saturate(1.0 - (metal::abs(r_2 - (ripple.z * 0.6)) / (40.0 + (ripple.z * 0.3))));
        float _e117 = e;
        e = _e117 * ((1.0 - metal::smoothstep(ripple.z * 0.3, ripple.z, r_2)) * (1.0 + ((0.7 * crest) * crest)));
    }
    float _e132 = e;
    return metal::clamp(_e132, 0.0, plain * 2.7);
}

metal::float4 placed(
    int n_5,
    constant RuneShaderUniforms& u_rune,
    metal::texture2d<float, metal::access::sample> t_tex0_
) {
    float _e1 = number(n_5, u_rune, t_tex0_);
    float _e4 = number(as_type<int>(as_type<uint>(n_5) + as_type<uint>(1)), u_rune, t_tex0_);
    float _e7 = number(as_type<int>(as_type<uint>(n_5) + as_type<uint>(2)), u_rune, t_tex0_);
    float _e10 = number(as_type<int>(as_type<uint>(n_5) + as_type<uint>(3)), u_rune, t_tex0_);
    return metal::float4(_e1, _e4, _e7, _e10);
}

int naga_f2i32(float value) {
    return static_cast<int>(metal::clamp(value, -2147483600.0, 2147483500.0));
}

int listed(
    int base,
    int i_3,
    constant RuneShaderUniforms& u_rune,
    metal::texture2d<float, metal::access::sample> t_tex0_
) {
    metal::float3 _e5 = texel(as_type<int>(as_type<uint>(base) + as_type<uint>(naga_div(i_3, 3))), u_rune, t_tex0_);
    int k = naga_mod(i_3, 3);
    return naga_f2i32((k == 0) ? _e5.x : ((k == 1) ? _e5.y : _e5.z));
}

float spill(
    float d,
    float r,
    float reach
) {
    float a_3 = metal::saturate(1.0 - (d / (r * metal::max(reach, 0.2))));
    float q_4 = d / r;
    return ((a_3 * a_3) * 16.0) / (6.0 + (q_4 * q_4));
}

Spoke spoke(
    metal::float3 p_6,
    float rad,
    constant RuneShaderUniforms& u_rune,
    metal::texture2d<float, metal::access::sample> t_tex0_
) {
    Spoke s = {};
    bool local_10 = {};
    s.kind = 0.0;
    if (!((rad < 40.0))) {
        float _e14 = u_rune.params.inner[8].w;
        local_10 = rad > (_e14 * 1.1);
    } else {
        local_10 = true;
    }
    bool _e19 = local_10;
    if (_e19) {
        Spoke _e20 = s;
        return _e20;
    }
    float own = metal::atan2(p_6.z, p_6.x) - (SWEEP * metal::log(rad));
    int bin = naga_f2i32(metal::floor(metal::fract((own / TAU) + 2.0) * 256.0));
    metal::float3 _e39 = texel(as_type<int>(as_type<uint>(SPOKES) + as_type<uint>(bin)), u_rune, t_tex0_);
    int slot = naga_f2i32(_e39.x);
    if (slot >= BODIES) {
        Spoke _e44 = s;
        return _e44;
    }
    int n_6 = as_type<int>(as_type<uint>(slot) * as_type<uint>(STRIDE));
    float _e47 = number(n_6, u_rune, t_tex0_);
    float _e50 = number(as_type<int>(as_type<uint>(n_6) + as_type<uint>(2)), u_rune, t_tex0_);
    metal::float2 c_4 = metal::float2(_e47, _e50);
    float len = metal::max(metal::length(c_4), 1.0);
    metal::float3 _e57 = texel(as_type<int>(as_type<uint>(n_6) + as_type<uint>(9)), u_rune, t_tex0_);
    s.bright = metal::floor(_e57.x / 8.0) / 31.0;
    s.kind = _e57.x - (metal::floor(_e57.x / 8.0) * 8.0);
    metal::float2 out_dir = p_6.xz / metal::float2(rad);
    s.across = (metal::float2(-(out_dir.y), out_dir.x) - (out_dir * SWEEP)) * 0.9219821;
    float off_1 = metal::fract((((own - metal::atan2(c_4.y, c_4.x)) + (SWEEP * metal::log(len))) / TAU) + 2.5) - 0.5;
    s.side = ((metal::abs(off_1) * TAU) * rad) * 0.9219821;
    s.along = rad;
    float _e112 = number(as_type<int>(as_type<uint>(n_6) + as_type<uint>(3)), u_rune, t_tex0_);
    s.end = len - (_e112 * 0.5);
    s.show = _e57.y / 255.0;
    Spoke _e120 = s;
    return _e120;
}

metal::float3 metal_(
    float kind,
    float light
) {
    if (kind > 4.5) {
        return metal::mix(metal::float3(0.8, 0.075, 0.035), metal::float3(0.7, 0.06, 0.03), light);
    }
    if (kind > 3.5) {
        return metal::mix(metal::float3(0.42, 0.72, 0.09), metal::float3(0.2, 0.45, 0.01), light);
    }
    if (kind > 2.5) {
        return metal::mix(metal::float3(0.5, 0.46, 0.4), metal::float3(0.42, 0.33, 0.2), light);
    }
    return metal::mix(metal::float3(0.56, 0.35, 0.15), metal::float3(0.42, 0.25, 0.08), light);
}

metal::float4 inlay(
    Spoke s_1,
    metal::float3 p_7,
    float rad_1,
    metal::float3 d_1,
    float foot,
    float lamp_e,
    float day,
    float light_1,
    constant RuneShaderUniforms& u_rune
) {
    float a = {};
    float kind_1 = 1.0;
    float lit_1 = 0.0;
    float bright = 0.0;
    bool local_11 = {};
    metal::float2 flat_dir = d_1.xz / metal::float2(metal::max(metal::length(d_1.xz), 0.0001));
    float long_ = foot / metal::max(-(d_1.y), 0.12);
    metal::float2 out_dir_1 = p_7.xz / metal::float2(metal::max(rad_1, 1.0));
    float ring_w = metal::length(metal::float2(foot, long_ * metal::dot(flat_dir, out_dir_1)));
    float ring_half = metal::max(0.6, ring_w * 0.6);
    float _e48 = u_rune.params.inner[11].w;
    a = ((metal::saturate(((ring_half - metal::abs(rad_1 - 58.0)) / ring_w) + 0.5) * 0.6) / ring_half) * _e48;
    float front = u_rune.params.inner[7].z;
    if (s_1.kind > 0.5) {
        float w = metal::length(metal::float2(foot, long_ * metal::dot(flat_dir, s_1.across)));
        float thick = ((s_1.kind > 1.5) ? 0.85 : 0.55) + (s_1.bright * 0.3);
        float half_ = metal::max(thick, w * 0.6);
        float line = (((((metal::saturate(((half_ - s_1.side) / w) + 0.5) * thick) / half_) * metal::smoothstep(57.0, 59.0, s_1.along)) * (1.0 - metal::smoothstep(s_1.end - 4.0, s_1.end, s_1.along))) * ((front > 0.001) ? (1.0 - metal::smoothstep(front * 0.7, front * 0.86, s_1.along)) : 1.0)) * s_1.show;
        float _e120 = a;
        if (line > _e120) {
            a = line;
            kind_1 = s_1.kind;
            bright = s_1.bright;
        }
        if (s_1.kind > 1.5) {
            local_11 = s_1.kind < 2.5;
        } else {
            local_11 = false;
        }
        bool _e133 = local_11;
        if (_e133) {
            float _e141 = u_rune.params.inner[11].z;
            float f_2 = metal::fract((s_1.along / 150.0) - _e141);
            float _e145 = tight(f_2, 7.0);
            lit_1 = _e145 * metal::smoothstep(1.0, 0.985, f_2);
        }
    }
    float _e150 = kind_1;
    metal::float3 _e151 = metal_(_e150, light_1);
    float _e155 = kind_1;
    float burn = (_e155 > 2.5) ? metal::mix(0.6, 0.35, light_1) : 0.0;
    float shine = metal::mix(0.1 + (2.0 * lamp_e), 0.35 + (0.65 * day), light_1);
    float _e169 = bright;
    float _e176 = bright;
    float _e192 = lit_1;
    metal::float3 col_1 = (_e151 * (((shine * (1.0 + (_e169 * 1.2))) + burn) + (_e176 * metal::mix(0.7, 0.2, light_1)))) + ((metal::mix(metal::float3(1.0, 0.86, 0.62), metal::float3(0.9, 0.42, 0.05), light_1) * _e192) * 1.1);
    float _e197 = kind_1;
    float _e203 = bright;
    float strength = metal::max((_e197 > 1.5) ? 0.95 : 0.5, _e203);
    float _e205 = a;
    return metal::float4(col_1, metal::saturate(_e205 * strength));
}

metal::float3 inlay_halo(
    Spoke s_2,
    float light_2
) {
    if (s_2.kind < 3.5) {
        return metal::float3(0.0);
    }
    float ends = metal::smoothstep(50.0, 90.0, s_2.along) * (1.0 - metal::smoothstep(s_2.end - 10.0, s_2.end + 6.0, s_2.along));
    metal::float3 _e24 = metal_(s_2.kind, 0.0);
    return ((((_e24 * metal::exp(-(s_2.side) * 0.2)) * 0.055) * ends) * s_2.show) * (1.0 - light_2);
}

Skin skin(
    float kind_2,
    float seed,
    metal::float3 tint,
    metal::float3 second,
    metal::float3 q_3,
    float fine
) {
    Skin s_3 = {};
    float pit = 0.0;
    metal::float4 rim = metal::float4(0.0);
    int i_4 = 0;
    float near = {};
    metal::float3 off = {};
    int x_3 = {};
    int y = {};
    int z = {};
    s_3.gloss = 0.85;
    s_3.slope = metal::float3(0.0);
    metal::float3 o_1 = metal::float3(seed * 1.7, seed * 0.9, seed * 2.3);
    float _e22 = cloud((q_3 * 2.6) + o_1);
    float tone_1 = 0.9 + (0.2 * _e22);
    if (kind_2 < 0.5) {
        float _e32 = cloud((q_3 * 1.5) + o_1);
        s_3.col = metal::mix(tint, second, metal::smoothstep(0.42, 0.78, _e32) * 0.55) * tone_1;
    } else {
        if (kind_2 < 1.5) {
            float _e49 = cloud((q_3 * 1.8) + o_1);
            float w_1 = (q_3.y * 6.0) + (_e49 * 1.7);
            float b_1 = 0.5 + (0.5 * metal::sin(w_1 * 2.0));
            float thin = 0.5 + (0.5 * metal::sin((w_1 * 7.0) + 1.3));
            s_3.col = metal::mix(tint, second, (metal::smoothstep(0.35, 0.65, b_1) * 0.8) + (thin * 0.12)) * tone_1;
            s_3.gloss = 0.55;
        } else {
            if (kind_2 < 2.5) {
                float _e91 = noise3_(metal::float3(q_3.xz * 3.0, seed));
                float edge = (q_3.y - 0.08) + ((_e91 - 0.5) * 0.34);
                float cap = metal::smoothstep(-0.012 - fine, 0.012 + fine, edge);
                float lip = metal::smoothstep(0.09, 0.0, metal::abs(edge - 0.035));
                float _e111 = noise3_(q_3 * 22.0);
                s_3.col = metal::mix(second * (0.86 + (0.28 * _e111)), (tint * tone_1) * (1.0 - (0.28 * lip)), cap);
                s_3.gloss = metal::mix(0.08, 1.0, cap);
                float at = metal::saturate(1.0 - (metal::abs(edge - 0.035) / 0.09));
                s_3.slope = metal::float3(0.0, ((((-(metal::sign(edge - 0.035)) * 6.0) * at) * (1.0 - at)) * cap) * 0.12, 0.0);
            } else {
                if (kind_2 < 3.5) {
                    float _e165 = cloud((q_3 * 1.25) + o_1);
                    float v_3 = metal::abs(metal::sin((((q_3.x * 1.3) + (q_3.y * 0.9)) + (_e165 * 2.6)) * 2.0));
                    float _e176 = tight(1.0 - v_3, 3.5);
                    float _e180 = noise3_((q_3 * 1.9) + o_1);
                    float vein = _e176 * (0.35 + (0.65 * metal::smoothstep(0.35, 0.7, _e180)));
                    float _e196 = cloud((q_3 * 1.1) + o_1);
                    s_3.col = metal::mix(tint * tone_1, second, metal::saturate((vein * 0.85) + (0.3 * metal::smoothstep(0.5, 0.8, _e196))));
                    s_3.gloss = 0.95;
                } else {
                    if (kind_2 < 4.5) {
                        float _e215 = noise3_((q_3 * 1.6) + o_1);
                        float w_2 = ((q_3.y * 4.4) + ((_e215 - 0.5) * 1.5)) + (q_3.x * 0.5);
                        float k_1 = metal::floor(w_2);
                        float _e227 = hash2_(metal::float2(k_1, seed));
                        float seam = metal::smoothstep(0.0, 0.06 + fine, metal::fract(w_2)) * metal::smoothstep(1.0, 0.94 - fine, metal::fract(w_2));
                        float _e248 = noise3_(q_3 * 16.0);
                        s_3.col = (metal::mix(tint, second, _e227) * (0.72 + (0.28 * seam))) * (0.88 + (0.24 * _e248));
                        s_3.gloss = 0.12;
                    } else {
                        if (kind_2 < 5.5) {
                            float _e264 = cloud((q_3 * 1.3) + o_1);
                            float b_2 = 0.5 + (0.5 * metal::sin((q_3.y * 9.0) + (_e264 * 1.2)));
                            s_3.col = metal::mix(tint, second, b_2 * 0.32) * tone_1;
                            s_3.gloss = 0.6;
                        } else {
                            if (kind_2 < 6.5) {
                                uint2 loop_bound = uint2(4294967295u);
                                bool loop_init = true;
                                while(true) {
                                    if (metal::all(loop_bound == uint2(0u))) { break; }
                                    loop_bound -= uint2(loop_bound.y == 0u, 1u);
                                    if (!loop_init) {
                                        int _e407 = i_4;
                                        i_4 = as_type<int>(as_type<uint>(_e407) + as_type<uint>(1));
                                    }
                                    loop_init = false;
                                    int _e289 = i_4;
                                    if (_e289 < 3) {
                                    } else {
                                        break;
                                    }
                                    {
                                        int _e292 = i_4;
                                        float f_3 = 2.6 * metal::pow(1.9, static_cast<float>(_e292));
                                        metal::float3 c_5 = (q_3 * f_3) + o_1;
                                        metal::float3 g = metal::floor(c_5 - metal::float3(0.5));
                                        near = 9.0;
                                        off = metal::float3(0.0);
                                        x_3 = 0;
                                        uint2 loop_bound_1 = uint2(4294967295u);
                                        bool loop_init_1 = true;
                                        while(true) {
                                            if (metal::all(loop_bound_1 == uint2(0u))) { break; }
                                            loop_bound_1 -= uint2(loop_bound_1.y == 0u, 1u);
                                            if (!loop_init_1) {
                                                int _e372 = x_3;
                                                x_3 = as_type<int>(as_type<uint>(_e372) + as_type<uint>(1));
                                            }
                                            loop_init_1 = false;
                                            int _e311 = x_3;
                                            if (_e311 < 2) {
                                            } else {
                                                break;
                                            }
                                            {
                                                y = 0;
                                                uint2 loop_bound_2 = uint2(4294967295u);
                                                bool loop_init_2 = true;
                                                while(true) {
                                                    if (metal::all(loop_bound_2 == uint2(0u))) { break; }
                                                    loop_bound_2 -= uint2(loop_bound_2.y == 0u, 1u);
                                                    if (!loop_init_2) {
                                                        int _e369 = y;
                                                        y = as_type<int>(as_type<uint>(_e369) + as_type<uint>(1));
                                                    }
                                                    loop_init_2 = false;
                                                    int _e316 = y;
                                                    if (_e316 < 2) {
                                                    } else {
                                                        break;
                                                    }
                                                    {
                                                        z = 0;
                                                        uint2 loop_bound_3 = uint2(4294967295u);
                                                        bool loop_init_3 = true;
                                                        while(true) {
                                                            if (metal::all(loop_bound_3 == uint2(0u))) { break; }
                                                            loop_bound_3 -= uint2(loop_bound_3.y == 0u, 1u);
                                                            if (!loop_init_3) {
                                                                int _e366 = z;
                                                                z = as_type<int>(as_type<uint>(_e366) + as_type<uint>(1));
                                                            }
                                                            loop_init_3 = false;
                                                            int _e321 = z;
                                                            if (_e321 < 2) {
                                                            } else {
                                                                break;
                                                            }
                                                            {
                                                                int _e324 = x_3;
                                                                int _e326 = y;
                                                                int _e328 = z;
                                                                metal::float3 cell = g + metal::float3(static_cast<float>(_e324), static_cast<float>(_e326), static_cast<float>(_e328));
                                                                float _e335 = hash3_(cell);
                                                                float _e339 = hash3_(cell + metal::float3(17.0));
                                                                float _e343 = hash3_(cell + metal::float3(41.0));
                                                                metal::float3 at_1 = (cell + metal::float3(0.5)) + (0.3 * (metal::float3(_e335, _e339, _e343) - metal::float3(0.5)));
                                                                float _e356 = hash3_(cell + metal::float3(5.0));
                                                                float n_7 = metal::length(c_5 - at_1) / (0.12 + (0.22 * _e356));
                                                                float _e362 = near;
                                                                if (n_7 < _e362) {
                                                                    near = n_7;
                                                                    off = c_5 - at_1;
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        float _e374 = near;
                                        int _e380 = i_4;
                                        float deep = (1.0 - metal::smoothstep(0.55, 1.0, _e374)) * (1.0 - (0.22 * static_cast<float>(_e380)));
                                        float _e387 = pit;
                                        if (deep > _e387) {
                                            pit = deep;
                                            float _e389 = near;
                                            float t = metal::saturate((_e389 - 0.55) / 0.45);
                                            metal::float3 _e395 = off;
                                            rim = metal::float4(metal::normalize(_e395 + metal::float3(0.00001)), (6.0 * t) * (1.0 - t));
                                        }
                                    }
                                }
                                float _e413 = pit;
                                s_3.col = metal::mix(tint * tone_1, second * 0.5, _e413 * 0.85);
                                float _e418 = pit;
                                s_3.gloss = 0.3 * (1.0 - _e418);
                                metal::float4 _e424 = rim;
                                float _e427 = rim.w;
                                s_3.slope = ((_e424.xyz * _e427) * 0.3) * (1.0 - metal::saturate(fine * 14.0));
                            } else {
                                if (kind_2 < 7.5) {
                                    float _e442 = noise3_((q_3 * 19.0) + o_1);
                                    float _e446 = noise3_((q_3 * 41.0) + o_1);
                                    float sp = metal::smoothstep(0.74, 0.8, _e442) + (0.7 * metal::smoothstep(0.78, 0.84, _e446));
                                    s_3.col = metal::mix(tint * tone_1, second * 0.35, metal::saturate(sp) * (1.0 - metal::saturate(fine * 6.0)));
                                    s_3.gloss = 0.4;
                                } else {
                                    if (kind_2 < 8.5) {
                                        float _e482 = cloud((q_3 * 1.7) + o_1);
                                        float a_4 = (metal::atan2(q_3.z, q_3.x) + (q_3.y * 2.4)) + ((_e482 - 0.5) * 2.6);
                                        float b_3 = 0.5 + (0.5 * metal::sin(a_4 * 3.0));
                                        s_3.col = metal::mix(tint, second, metal::smoothstep(0.3 - fine, 0.7 + fine, b_3)) * tone_1;
                                        s_3.gloss = 0.7;
                                    } else {
                                        if (kind_2 < 9.5) {
                                            float a_5 = (metal::atan2(q_3.z, q_3.x) / TAU) * 22.0;
                                            float f_4 = metal::abs(metal::fract(a_5) - 0.5) * 2.0;
                                            s_3.col = metal::mix(tint * tone_1, second, metal::smoothstep(0.7, 1.0, f_4) * 0.35);
                                            metal::float3 way = metal::float3(-(q_3.z), 0.0, q_3.x) / metal::float3(metal::max((q_3.x * q_3.x) + (q_3.z * q_3.z), 0.02));
                                            s_3.slope = ((((way * metal::sign(metal::fract(a_5) - 0.5)) * f_4) * 0.24) * metal::smoothstep(1.0, 0.7, metal::abs(q_3.y))) * metal::smoothstep(0.12, 0.03, fine);
                                            s_3.gloss = 0.5;
                                        } else {
                                            if (kind_2 < 10.5) {
                                                float _e571 = noise3_((q_3 * 9.0) + o_1);
                                                s_3.col = tint * (0.86 + (0.28 * _e571));
                                                s_3.gloss = 0.15;
                                            } else {
                                                s_3.col = tint;
                                                s_3.gloss = 1.0;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Skin _e582 = s_3;
    return _e582;
}

float amber(
    constant RuneShaderUniforms& u_rune
) {
    float _e4 = u_rune.params.inner[5].z;
    return metal::saturate((0.54 - _e4) / 0.22);
}

Lantern lantern(
    metal::float3 eye,
    metal::float3 d_2,
    float px,
    constant RuneShaderUniforms& u_rune
) {
    Lantern out = {};
    float glow = {};
    metal::float3 c_2 = {};
    metal::float4 lamp_1 = u_rune.params.inner[4];
    metal::float4 pose = u_rune.params.inner[6];
    metal::float3 size = metal::float3(pose.x, pose.y, pose.x) * lamp_1.w;
    metal::float3 o0_ = eye - lamp_1.xyz;
    metal::float3 o_2 = (o0_ - (metal::float3(pose.z, 0.0, pose.w) * o0_.y)) / size;
    metal::float3 r_3 = (d_2 - (metal::float3(pose.z, 0.0, pose.w) * d_2.y)) / size;
    float rr = metal::dot(r_3, r_3);
    float b_4 = metal::dot(o_2, r_3);
    metal::float3 near_2 = o_2 - (r_3 * (b_4 / rr));
    float h = metal::length(near_2);
    metal::float4 _e47 = u_rune.params.inner[3];
    float depth = metal::dot(lamp_1.xyz - eye, _e47.xyz);
    float fw = (px * depth) / lamp_1.w;
    out.air = metal::exp(-(metal::max(h - 1.0, 0.0)) * 5.0) + (0.35 * metal::exp(-(metal::max(h - 1.0, 0.0)) * 1.6));
    out.cov = 1.0 - metal::smoothstep(1.0 - fw, 1.0 + fw, h);
    float _e82 = out.cov;
    if (_e82 <= 0.0) {
        Lantern _e85 = out;
        return _e85;
    }
    float t_1 = (-(b_4) - metal::sqrt(metal::max((b_4 * b_4) - (rr * (metal::dot(o_2, o_2) - 1.0)), 0.0))) / rr;
    metal::float3 q_5 = metal::normalize(o_2 + (r_3 * t_1));
    metal::float3 n_8 = metal::normalize((q_5 / size) * lamp_1.w);
    float lat = metal::asin(metal::clamp(q_5.y, -1.0, 1.0));
    metal::float4 ripple_1 = u_rune.params.inner[7];
    float w_3 = (((lat / TAU) * 2.0) + 0.5) * 13.0;
    float f_5 = metal::fract(w_3);
    float rib_w = 0.055 + ((fw * 13.0) * 0.16);
    float rib = 1.0 - metal::smoothstep(0.0, rib_w, metal::min(f_5, 1.0 - f_5));
    float puff = metal::sin((f_5 - 0.5) * 3.14159);
    metal::float3 v_4 = -(metal::normalize(d_2));
    float facing_1 = metal::saturate(metal::dot(n_8, v_4));
    float _e149 = noise3_(q_5 * metal::float3(24.0, 7.0, 24.0));
    float paper = 0.93 + (0.07 * _e149);
    float low = (q_5.y + 0.12) * 1.25;
    float bulb = metal::exp(-(low) * low);
    glow = (0.34 + ((0.92 * bulb) * (0.42 + (0.58 * facing_1)))) * paper;
    float _e173 = glow;
    glow = _e173 * ((1.0 - ((0.13 * puff) * metal::sign(q_5.y + 0.15))) - (0.34 * rib));
    float _e187 = glow;
    glow = _e187 * (1.0 + ((ripple_1.y * 0.3) * metal::sin((w_3 * 1.7) - (ripple_1.x * 1.5))));
    float hole = metal::smoothstep(0.955 - fw, 0.965 + fw, q_5.y);
    float ring = metal::smoothstep(0.925 - fw, 0.935 + fw, q_5.y) * (1.0 - hole);
    float _e217 = glow;
    glow = metal::mix(_e217, 1.7, hole);
    float _e220 = glow;
    glow = _e220 * (1.0 - (0.72 * ring));
    metal::float4 _e229 = u_rune.params.inner[5];
    metal::float3 warm = _e229.xyz;
    float _e231 = amber(u_rune);
    metal::float3 deep_1 = warm * metal::mix(metal::float3(1.0, 0.72, 0.46), metal::float3(1.0, 0.66, 0.44), _e231);
    float _e242 = glow;
    float _e247 = u_rune.params.inner[5].w;
    float strong = _e242 * _e247;
    metal::float3 paler = warm * metal::mix(metal::float3(1.0), metal::float3(1.0, 1.12, 1.1), _e231);
    float _e258 = glow;
    out.col = metal::mix(deep_1, paler, metal::saturate(_e258 * 0.85)) * metal::mix(strong, 1.06 * (1.0 - metal::exp(-(strong) * 1.9)), _e231);
    float light_3 = u_rune.params.inner[3].w;
    if (light_3 > 0.5) {
        metal::float4 _e283 = u_rune.params.inner[2];
        metal::float3 up = _e283.xyz;
        metal::float4 _e288 = u_rune.params.inner[1];
        metal::float3 right = _e288.xyz;
        metal::float3 key = metal::normalize(((right * -0.46) + (up * 0.74)) + (v_4 * 0.5));
        float day_1 = 0.6 + (0.4 * metal::saturate((metal::dot(n_8, key) * 0.6) + 0.4));
        c_2 = (metal::mix(metal::float3(0.98, 0.945, 0.885), metal::float3(0.99, 0.9, 0.79), _e231) * day_1) * paper;
        metal::float3 _e321 = c_2;
        c_2 = metal::mix(_e321, metal::mix(metal::float3(1.0, 0.9, 0.7), metal::float3(1.0, 0.68, 0.36), _e231), (metal::mix(0.62, 0.8, _e231) * bulb) * facing_1);
        metal::float3 _e337 = c_2;
        c_2 = _e337 * ((1.0 - ((0.06 * puff) * metal::sign(q_5.y + 0.15))) - (0.24 * rib));
        metal::float3 _e351 = c_2;
        c_2 = _e351 * (1.0 + ((ripple_1.y * 0.12) * metal::sin((w_3 * 1.7) - (ripple_1.x * 1.5))));
        metal::float3 _e366 = c_2;
        c_2 = metal::mix(_e366, metal::mix(metal::float3(1.0, 0.95, 0.84), metal::float3(1.0, 0.91, 0.74), _e231), hole);
        metal::float3 _e378 = c_2;
        out.col = _e378 * (1.0 - (0.4 * ring));
    }
    Lantern _e384 = out;
    return _e384;
}

metal::float3 tone(
    metal::float3 x_4
) {
    metal::float3 over = metal::max(x_4 - metal::float3(0.72), metal::float3(0.0));
    return metal::min(x_4, metal::float3(0.72)) + ((1.0 - 0.72) * (metal::float3(1.0) - metal::exp(-(over) / metal::float3(1.0 - 0.72))));
}

struct fs_mainInput {
    metal::float2 uv [[user(loc0), center_perspective]];
};
struct fs_mainOutput {
    metal::float4 member [[color(0)]];
};
fragment fs_mainOutput fs_main(
  fs_mainInput varyings [[stage_in]]
, metal::float4 pos [[position]]
, constant RuneShaderUniforms& u_rune [[buffer(0)]]
, metal::texture2d<float, metal::access::sample> t_tex0_ [[texture(0)]]
) {
    const RuneShaderIn in = { pos, varyings.uv };
    metal::float3 col = {};
    metal::float2 slope = metal::float2(0.0);
    int i = 0;
    float lamp_shade = 1.0;
    float key_shade = 1.0;
    metal::float3 pool = metal::float3(0.0);
    int i_1 = 0;
    bool local = {};
    bool local_1 = {};
    bool local_2 = {};
    metal::float3 lit = {};
    bool hung = {};
    int i_2 = 0;
    bool local_3 = {};
    float ring_a = {};
    float ring_t = {};
    metal::float3 ring_col = {};
    bool local_4 = {};
    bool local_5 = {};
    bool local_6 = {};
    metal::float3 q = {};
    metal::float3 small = {};
    int j = {};
    bool local_7 = {};
    metal::float3 c = {};
    bool local_8 = {};
    bool local_9 = {};
    metal::float3 srgb = {};
    metal::float2 _e3 = u_rune.size;
    metal::float2 size_1 = metal::max(_e3, metal::float2(1.0));
    metal::float2 pt = in.uv * size_1;
    metal::float4 _e12 = u_rune.params.inner[0];
    metal::float3 eye_1 = _e12.xyz;
    float focal = u_rune.params.inner[0].w;
    metal::float4 _e22 = u_rune.params.inner[1];
    metal::float3 right_1 = _e22.xyz;
    metal::float4 _e27 = u_rune.params.inner[2];
    metal::float3 up_1 = _e27.xyz;
    metal::float4 _e32 = u_rune.params.inner[3];
    metal::float3 ahead = _e32.xyz;
    float light_4 = u_rune.params.inner[3].w;
    float _e44 = u_rune.params.inner[1].w;
    float _e50 = u_rune.params.inner[2].w;
    metal::float2 off_2 = metal::float2(pt.x - _e44, _e50 - pt.y);
    metal::float3 d_3 = metal::normalize(((ahead * focal) + (right_1 * off_2.x)) + (up_1 * off_2.y));
    float _e64 = u_rune.scale;
    float px_1 = 1.0 / (focal * metal::max(_e64, 1.0));
    metal::float4 _e73 = u_rune.params.inner[5];
    metal::float3 warm_1 = _e73.xyz;
    float _e75 = amber(u_rune);
    metal::float4 _e79 = u_rune.params.inner[4];
    metal::float3 lamp_2 = _e79.xyz;
    float power = u_rune.params.inner[5].w;
    metal::float3 key_dir = metal::normalize(((right_1 * -0.46) + (up_1 * 0.74)) - (ahead * 0.5));
    float key_1 = u_rune.params.inner[7].w;
    metal::float4 _e103 = u_rune.params.inner[8];
    metal::float3 ground = _e103.xyz;
    float garden = u_rune.params.inner[8].w;
    metal::float2 tile = metal::clamp(metal::floor(in.uv * TILES), metal::float2(0.0), metal::float2(55.0, 35.0));
    int base_1 = as_type<int>(as_type<uint>(2500) + as_type<uint>(as_type<int>(as_type<uint>(naga_f2i32((tile.y * 56.0) + tile.x)) * as_type<uint>(4))));
    col = ground;
    if (d_3.y < -0.0001) {
        float t_2 = -(eye_1.y) / d_3.y;
        metal::float3 p_8 = eye_1 + (d_3 * t_2);
        float foot_1 = px_1 * t_2;
        float rad_2 = metal::length(p_8.xz);
        metal::float2 out_dir_2 = p_8.xz / metal::float2(metal::max(rad_2, 1.0));
        float sharp = 1.0 - metal::smoothstep(0.18, 0.5, (foot_1 / 5.0) / metal::max(-(d_3.y), 0.2));
        uint2 loop_bound_4 = uint2(4294967295u);
        bool loop_init_4 = true;
        while(true) {
            if (metal::all(loop_bound_4 == uint2(0u))) { break; }
            loop_bound_4 -= uint2(loop_bound_4.y == 0u, 1u);
            if (!loop_init_4) {
                int _e200 = i;
                i = as_type<int>(as_type<uint>(_e200) + as_type<uint>(1));
            }
            loop_init_4 = false;
            int _e165 = i;
            if (_e165 < 4) {
            } else {
                break;
            }
            {
                int _e171 = i;
                float orbit = u_rune.params.inner[10][_e171];
                if (orbit <= 0.0) {
                    continue;
                }
                float a_6 = rad_2 - orbit;
                float band = 1.0 - metal::smoothstep(10.0, 15.0, metal::abs(a_6));
                metal::float2 _e183 = slope;
                float _e196 = u_rune.params.inner[11].x;
                slope = _e183 + ((((out_dir_2 * metal::sin((a_6 / 5.0) * TAU)) * band) * 0.42) * _e196);
            }
        }
        metal::float3 to_lamp = lamp_2 - p_8;
        float lamp_d = metal::length(to_lamp);
        metal::float3 l_1 = to_lamp / metal::float3(lamp_d);
        uint2 loop_bound_5 = uint2(4294967295u);
        bool loop_init_5 = true;
        while(true) {
            if (metal::all(loop_bound_5 == uint2(0u))) { break; }
            loop_bound_5 -= uint2(loop_bound_5.y == 0u, 1u);
            if (!loop_init_5) {
                int _e440 = i_1;
                i_1 = as_type<int>(as_type<uint>(_e440) + as_type<uint>(1));
            }
            loop_init_5 = false;
            int _e215 = i_1;
            if (_e215 < LIST) {
            } else {
                break;
            }
            {
                int _e218 = i_1;
                int _e219 = listed(base_1, _e218, u_rune, t_tex0_);
                if (_e219 >= BODIES) {
                    break;
                }
                int n_9 = as_type<int>(as_type<uint>(_e219) * as_type<uint>(STRIDE));
                metal::float4 _e224 = placed(n_9, u_rune, t_tex0_);
                float r_4 = _e224.w;
                metal::float3 _e228 = texel(as_type<int>(as_type<uint>(n_9) + as_type<uint>(8)), u_rune, t_tex0_);
                metal::float3 misc = _e228 / metal::float3(255.0);
                float presence = misc.x;
                float reach_1 = misc.y * 32.0;
                float rake = misc.z * 8.0;
                metal::float3 _e241 = texel(as_type<int>(as_type<uint>(n_9) + as_type<uint>(4)), u_rune, t_tex0_);
                bool solid = _e241.x < 11.5;
                metal::float3 c_6 = _e224.xyz - p_8;
                float flat_d = metal::length(c_6.xz);
                if (rake > 0.0) {
                    float a_7 = flat_d / r_4;
                    float inside = 1.0 - metal::smoothstep(rake - 0.12, rake, a_7);
                    float ring_pitch = 5.0 * metal::clamp(r_4 / 24.0, 0.3, 1.6);
                    float crisp = 1.0 - metal::smoothstep(0.18, 0.5, (foot_1 / ring_pitch) / metal::max(-(d_3.y), 0.2));
                    metal::float2 ring_1 = (((-((c_6.xz / metal::float2(metal::max(flat_d, 0.01)))) * metal::sin((flat_d / ring_pitch) * TAU)) * 0.5) * crisp) / metal::float2(metal::max(sharp, 0.05));
                    metal::float2 _e292 = slope;
                    slope = metal::mix(_e292, ring_1 * metal::smoothstep(0.55, 0.9, a_7), inside * presence);
                }
                float along = metal::dot(c_6, l_1);
                if (solid) {
                    local = along > 0.0;
                } else {
                    local = false;
                }
                bool _e305 = local;
                if (_e305) {
                    local_1 = along < lamp_d;
                } else {
                    local_1 = false;
                }
                bool _e310 = local_1;
                if (_e310) {
                    float miss = metal::length(c_6 - (l_1 * along));
                    float _e318 = u_rune.params.inner[4].w;
                    float soft = metal::min(((_e318 * 0.55) * along) / metal::max(lamp_d - along, 1.0), r_4 * 1.7) + (foot_1 * 1.5);
                    float dark = ((1.0 - metal::smoothstep(r_4 - soft, r_4 + soft, miss)) * metal::min(1.0, (r_4 * r_4) / ((soft * soft) + 0.001))) * (1.0 - metal::smoothstep(r_4 * 5.0, r_4 * 11.0, flat_d));
                    float _e353 = lamp_shade;
                    lamp_shade = _e353 * (1.0 - (dark * presence));
                }
                float k_2 = metal::dot(c_6, key_dir);
                if (solid) {
                    local_2 = k_2 > 0.0;
                } else {
                    local_2 = false;
                }
                bool _e364 = local_2;
                if (_e364) {
                    float miss_1 = metal::length(c_6 - (key_dir * k_2));
                    float soft_1 = (0.34 * k_2) + foot_1;
                    float _e371 = key_shade;
                    key_shade = _e371 * (1.0 - ((((1.0 - metal::smoothstep(r_4 - soft_1, r_4 + soft_1, miss_1)) * metal::min(1.0, (r_4 * r_4) / (soft_1 * soft_1))) * presence) * 0.9));
                }
                float c2_ = metal::dot(c_6, c_6);
                float contact = ((metal::saturate(c_6.y / metal::sqrt(c2_)) * r_4) * r_4) / c2_;
                if (solid) {
                    float _e397 = key_shade;
                    key_shade = _e397 * (1.0 - ((metal::saturate(contact * 1.1) * (1.0 - metal::smoothstep(1.6, 2.7, metal::sqrt(c2_) / r_4))) * presence));
                }
                if (reach_1 > 0.0) {
                    metal::float3 _e415 = pool;
                    metal::float3 _e418 = colour(as_type<int>(as_type<uint>(n_9) + as_type<uint>(7)), u_rune, t_tex0_);
                    metal::float3 _e421 = texel(as_type<int>(as_type<uint>(n_9) + as_type<uint>(9)), u_rune, t_tex0_);
                    float _e429 = spill(metal::length(c_6), r_4, reach_1);
                    pool = _e415 + (((((_e418 * _e421.z) / metal::float3(255.0)) * presence) * _e429) * metal::saturate((c_6.y / metal::length(c_6)) + 0.25));
                }
            }
        }
        metal::float2 _e442 = slope;
        slope = _e442 * sharp;
        float _e445 = slope.x;
        float _e448 = slope.y;
        metal::float3 n_10 = metal::normalize(metal::float3(-(_e445), 1.0, -(_e448)));
        float grain_on = 1.0 - metal::smoothstep(0.35, 1.1, foot_1);
        float fine_on = 1.0 - metal::smoothstep(0.12, 0.34, foot_1);
        float _e466 = noise2_(p_8.xz * 0.9);
        float _e480 = noise2_((p_8.xz * 3.3) + metal::float2(11.0));
        float _e490 = noise2_(p_8.xz * 0.021);
        float sand = ((1.0 + (((_e466 - 0.5) * 0.13) * grain_on)) + (((_e480 - 0.5) * 0.2) * fine_on)) + ((_e490 - 0.5) * metal::mix(0.18, 0.025, light_4));
        float _e498 = lamp_at(p_8, n_10, u_rune);
        float _e500 = lamp_shade;
        float lamp_e_1 = (_e498 * power) * _e500;
        float key_n = metal::saturate(metal::dot(n_10, key_dir)) / metal::max(key_dir.y, 0.1);
        float furrow = metal::mix(key_n, metal::max(1.0 + ((key_n - 1.0) * 2.1), 0.0), light_4);
        float _e528 = key_shade;
        lit = ((ground * metal::mix(1.0, 0.93, light_4)) * sand) * (metal::mix(0.42, 0.5, light_4) + ((metal::mix(0.58, 0.5, light_4) * _e528) * furrow));
        float fall = 1.0 - metal::smoothstep(garden * 0.55, garden * 1.75, rad_2);
        metal::float3 clay = metal::mix(metal::mix(metal::float3(0.058, 0.0525, 0.0465), metal::float3(0.2, 0.17, 0.13), light_4), metal::mix(metal::float3(0.084, 0.064, 0.043), metal::float3(0.21, 0.165, 0.115), light_4), _e75);
        metal::float3 _e560 = lit;
        lit = _e560 + ((((clay * warm_1) * lamp_e_1) * sand) * fall);
        metal::float3 rd = metal::reflect(d_3, n_10);
        float front_1 = u_rune.params.inner[7].z;
        float there = (front_1 > 0.001) ? (1.0 - metal::smoothstep(front_1 * 0.3, front_1, rad_2)) : 1.0;
        float _e584 = tight(metal::saturate(metal::dot(rd, l_1)), 18.0);
        float _e585 = lamp_shade;
        float glint = ((_e584 * _e585) * fall) * there;
        metal::float3 _e589 = lit;
        lit = _e589 + (((warm_1 * glint) * power) * metal::mix(0.035, 0.05, light_4));
        Spoke _e597 = spoke(p_8, rad_2, u_rune, t_tex0_);
        float _e598 = key_shade;
        metal::float4 _e599 = inlay(_e597, p_8, rad_2, d_3, foot_1, lamp_e_1, _e598, light_4, u_rune);
        metal::float3 _e600 = lit;
        metal::float3 _e605 = inlay_halo(_e597, light_4);
        lit = metal::mix(_e600, _e599.xyz, _e599.w * fall) + (_e605 * fall);
        metal::float3 _e608 = lit;
        metal::float3 _e609 = pool;
        lit = _e608 + ((_e609 * metal::mix(metal::float3(0.5), metal::float3(0.42), light_4)) * sand);
        metal::float3 _e618 = lit;
        col = metal::mix(_e618, ground, metal::smoothstep(garden * 1.1, garden * 2.6, rad_2));
    }
    float lamp_depth = metal::dot(lamp_2 - eye_1, ahead);
    Lantern _e627 = lantern(eye_1, d_3, px_1, u_rune);
    metal::float3 halo = warm_1 * metal::mix(metal::float3(0.05), metal::float3(0.06, 0.0432, 0.03), _e75);
    metal::float3 room = metal::mix(metal::float3(0.95, 0.98, 1.0), metal::mix(metal::float3(1.0, 0.95, 0.88), metal::float3(1.0, 0.975, 0.94), light_4), _e75);
    metal::float3 window = metal::mix(metal::float3(1.0, 0.99, 0.97), metal::float3(1.0, 0.96, 0.9), _e75);
    float _e663 = u_rune.params.inner[4].w;
    bool has_lamp = _e663 > 0.5;
    hung = !(has_lamp);
    uint2 loop_bound_6 = uint2(4294967295u);
    bool loop_init_6 = true;
    while(true) {
        if (metal::all(loop_bound_6 == uint2(0u))) { break; }
        loop_bound_6 -= uint2(loop_bound_6.y == 0u, 1u);
        if (!loop_init_6) {
            int _e1379 = i_2;
            i_2 = as_type<int>(as_type<uint>(_e1379) + as_type<uint>(1));
        }
        loop_init_6 = false;
        int _e670 = i_2;
        if (_e670 < LIST) {
        } else {
            break;
        }
        {
            int _e673 = i_2;
            int _e674 = listed(base_1, _e673, u_rune, t_tex0_);
            if (_e674 >= BODIES) {
                break;
            }
            int n0_ = as_type<int>(as_type<uint>(_e674) * as_type<uint>(STRIDE));
            metal::float4 _e679 = placed(n0_, u_rune, t_tex0_);
            float radius = _e679.w;
            metal::float3 _e683 = texel(as_type<int>(as_type<uint>(n0_) + as_type<uint>(8)), u_rune, t_tex0_);
            float presence_1 = _e683.x / 255.0;
            metal::float3 oc = _e679.xyz - eye_1;
            float depth_1 = metal::dot(oc, ahead);
            bool _e690 = hung;
            if (!(_e690)) {
                local_3 = depth_1 < lamp_depth;
            } else {
                local_3 = false;
            }
            bool _e696 = local_3;
            if (_e696) {
                metal::float3 _e697 = col;
                col = metal::mix(_e697 + ((halo * _e627.air) * power), _e627.col, _e627.cov);
                hung = true;
            }
            float along_1 = metal::dot(oc, d_3);
            metal::float3 near_3 = (d_3 * along_1) - oc;
            float h_1 = metal::length(near_3);
            float foot_2 = px_1 * along_1;
            metal::float3 _e713 = texel(as_type<int>(as_type<uint>(n0_) + as_type<uint>(4)), u_rune, t_tex0_);
            bool ringed = metal::abs(_e713.x - 5.0) < 0.5;
            bool glows = _e713.x > 10.5;
            float there_1 = glows ? presence_1 : metal::smoothstep(0.0, 0.1, presence_1);
            float lit_2 = glows ? 1.0 : metal::smoothstep(0.0, 0.7, presence_1);
            metal::float3 unlit = ground * metal::mix(0.3, 0.92, light_4);
            float cov = (1.0 - metal::smoothstep(radius - foot_2, radius + foot_2, h_1)) * there_1;
            ring_a = 0.0;
            ring_t = 0.0;
            ring_col = metal::float3(0.0);
            if (ringed) {
                local_4 = h_1 < (radius * 2.3);
            } else {
                local_4 = false;
            }
            bool _e755 = local_4;
            if (_e755) {
                metal::float3 axis = metal::float3(0.3428925, 0.9076566, 0.24204177);
                float dn = metal::dot(d_3, axis);
                ring_t = metal::dot(oc, axis) / dn;
                float _e763 = ring_t;
                metal::float3 at_2 = (d_3 * _e763) - oc;
                float rr_1 = metal::length(at_2) / radius;
                float fr = (foot_2 / radius) / metal::max(metal::abs(dn), 0.12);
                float plate = metal::smoothstep(1.36 - fr, 1.36 + fr, rr_1) * (1.0 - metal::smoothstep(2.0 - fr, 2.0 + fr, rr_1));
                float gap = 1.0 - (0.8 * metal::smoothstep(0.045 + fr, 0.02, metal::abs(rr_1 - 1.74)));
                ring_a = ((plate * gap) * 0.92) * there_1;
                float _e801 = ring_t;
                metal::float3 rp = eye_1 + (d_3 * _e801);
                float _e809 = lamp_at(rp, axis * metal::sign(lamp_2.y - rp.y), u_rune);
                float e_1 = _e809 * power;
                float groove = 0.84 + ((0.16 * metal::sin(rr_1 * 90.0)) * metal::saturate(1.0 - (fr * 40.0)));
                metal::float3 lv = metal::normalize(lamp_2 - rp);
                float ca = metal::dot(_e679.xyz - rp, lv);
                float miss_2 = metal::length((_e679.xyz - rp) - (lv * ca));
                float dark_1 = (ca > 0.0) ? (1.0 - metal::smoothstep(radius * 0.86, radius * 1.1, miss_2)) : 0.0;
                metal::float3 _e847 = colour(as_type<int>(as_type<uint>(n0_) + as_type<uint>(6)), u_rune, t_tex0_);
                ring_col = metal::mix(unlit, (_e847 * groove) * ((((warm_1 * e_1) * 1.5) * (1.0 - (0.85 * dark_1))) + metal::float3(key_1 * 0.62)), lit_2);
            }
            float hit_t = along_1 - metal::sqrt(metal::max((radius * radius) - (h_1 * h_1), 0.0));
            float _e870 = ring_a;
            if (_e870 > 0.0) {
                float _e875 = ring_t;
                if (!((_e875 > hit_t))) {
                    local_6 = cov <= 0.0;
                } else {
                    local_6 = true;
                }
                bool _e883 = local_6;
                local_5 = _e883;
            } else {
                local_5 = false;
            }
            bool _e885 = local_5;
            if (_e885) {
                metal::float3 _e886 = col;
                metal::float3 _e887 = ring_col;
                float _e888 = ring_a;
                col = metal::mix(_e886, _e887, _e888);
            }
            if (cov > 0.0) {
                float inside_1 = metal::min(h_1, radius * 0.9995);
                metal::float3 edge_1 = near_3 * (inside_1 / metal::max(h_1, 0.0001));
                metal::float3 n1_ = metal::normalize(edge_1 - (d_3 * metal::sqrt((radius * radius) - (inside_1 * inside_1))));
                metal::float3 p_9 = _e679.xyz + (n1_ * radius);
                float _e911 = u_rune.spin;
                float a_8 = (((_e713.x < 9.5) ? _e911 : 0.0) * TAU) + _e713.y;
                float ca_1 = metal::cos(a_8);
                float sa = metal::sin(a_8);
                q = metal::float3((n1_.x * ca_1) + (n1_.z * sa), n1_.y, (-(n1_.x) * sa) + (n1_.z * ca_1));
                float tilt = 0.32 + (0.1 * metal::sin(_e713.y));
                float _e944 = q.x;
                float _e948 = q.y;
                float _e953 = q.x;
                float _e957 = q.y;
                float _e962 = q.z;
                q = metal::float3((_e944 * metal::cos(tilt)) - (_e948 * metal::sin(tilt)), (_e953 * metal::sin(tilt)) + (_e957 * metal::cos(tilt)), _e962);
                float fine_1 = foot_2 / radius;
                metal::float3 _e969 = colour(as_type<int>(as_type<uint>(n0_) + as_type<uint>(5)), u_rune, t_tex0_);
                metal::float3 _e972 = colour(as_type<int>(as_type<uint>(n0_) + as_type<uint>(6)), u_rune, t_tex0_);
                metal::float3 _e973 = q;
                Skin _e974 = skin(_e713.x, _e713.y, _e969, _e972, _e973, fine_1);
                metal::float3 g0_ = metal::float3((_e974.slope.x * metal::cos(tilt)) + (_e974.slope.y * metal::sin(tilt)), (_e974.slope.y * metal::cos(tilt)) - (_e974.slope.x * metal::sin(tilt)), _e974.slope.z);
                metal::float3 g_1 = metal::float3((g0_.x * ca_1) - (g0_.z * sa), g0_.y, (g0_.x * sa) + (g0_.z * ca_1));
                metal::float3 n_11 = metal::normalize(n1_ - (g_1 - (n1_ * metal::dot(g_1, n1_))));
                metal::float3 v_5 = -(d_3);
                metal::float3 l_2 = metal::normalize(lamp_2 - p_9);
                float _e1016 = lamp_at(p_9, n_11, u_rune);
                float e_lamp = _e1016 * power;
                float kd = metal::saturate((metal::dot(n_11, key_dir) + 0.28) / 1.28);
                float low_1 = metal::saturate(0.5 - (0.5 * n_11.y));
                float close = metal::saturate(1.0 - (((p_9.y / radius) - 0.25) * 0.42));
                float _e1047 = lamp_at(metal::float3(p_9.x, 0.0, p_9.z), metal::float3(0.0, 1.0, 0.0), u_rune);
                float bounce = ((_e1047 * power) * low_1) * metal::mix(0.1, 0.24, light_4);
                small = metal::float3(0.0);
                j = 0;
                uint2 loop_bound_7 = uint2(4294967295u);
                bool loop_init_7 = true;
                while(true) {
                    if (metal::all(loop_bound_7 == uint2(0u))) { break; }
                    loop_bound_7 -= uint2(loop_bound_7.y == 0u, 1u);
                    if (!loop_init_7) {
                        int _e1119 = j;
                        j = as_type<int>(as_type<uint>(_e1119) + as_type<uint>(1));
                    }
                    loop_init_7 = false;
                    int _e1059 = j;
                    if (_e1059 < LIST) {
                    } else {
                        break;
                    }
                    {
                        int _e1062 = j;
                        int _e1063 = listed(base_1, _e1062, u_rune, t_tex0_);
                        if (_e1063 >= BODIES) {
                            break;
                        }
                        int m = as_type<int>(as_type<uint>(_e1063) * as_type<uint>(STRIDE));
                        metal::float3 _e1070 = texel(as_type<int>(as_type<uint>(m) + as_type<uint>(8)), u_rune, t_tex0_);
                        metal::float3 misc_1 = _e1070 / metal::float3(255.0);
                        int _e1074 = j;
                        int _e1075 = i_2;
                        if (!((_e1074 == _e1075))) {
                            local_7 = misc_1.y <= 0.0;
                        } else {
                            local_7 = true;
                        }
                        bool _e1084 = local_7;
                        if (_e1084) {
                            continue;
                        }
                        metal::float4 _e1085 = placed(m, u_rune, t_tex0_);
                        metal::float3 v2_ = _e1085.xyz - p_9;
                        float gd = metal::length(v2_);
                        metal::float3 _e1089 = small;
                        metal::float3 _e1092 = colour(as_type<int>(as_type<uint>(m) + as_type<uint>(7)), u_rune, t_tex0_);
                        metal::float3 _e1095 = texel(as_type<int>(as_type<uint>(m) + as_type<uint>(9)), u_rune, t_tex0_);
                        float _e1107 = spill(gd, _e1085.w, misc_1.y * 32.0);
                        small = _e1089 + (((((_e1092 * _e1095.z) / metal::float3(255.0)) * misc_1.x) * _e1107) * metal::saturate(((metal::dot(n_11, v2_) / gd) + 0.1) / 1.1));
                    }
                }
                float amb = (metal::mix(0.035, 0.42, light_4) * (0.6 + (0.4 * n_11.y))) + (metal::mix(0.0, 0.12, light_4) * low_1);
                float shade = 1.0 - ((0.45 * low_1) * close);
                metal::float3 _e1154 = small;
                c = (_e974.col * (((((warm_1 * e_lamp) * 1.65) + ((room * kd) * key_1)) + metal::float3(amb * shade)) + (warm_1 * bounce))) + ((_e974.col * _e1154) * 1.5);
                metal::float3 r_5 = metal::reflect(d_3, n_11);
                float _e1166 = tight(1.0 - metal::saturate(metal::dot(n_11, v_5)), 5.0);
                float fres = 0.04 + (0.96 * _e1166);
                metal::float3 kx = metal::normalize(metal::cross(key_dir, up_1));
                metal::float3 ky = metal::cross(kx, key_dir);
                float kz = metal::dot(r_5, key_dir);
                metal::float2 w_4 = metal::float2(metal::dot(r_5, kx), metal::dot(r_5, ky)) / metal::float2(metal::max(kz, 0.05));
                float blur = metal::mix(0.5, 0.05, _e974.gloss) + (fine_1 * 3.0);
                float box = (metal::smoothstep(0.34 + blur, 0.34 - blur, metal::abs(w_4.x)) * metal::smoothstep(0.24 + blur, 0.24 - blur, metal::abs(w_4.y))) * metal::step(0.05, kz);
                metal::float3 _e1207 = c;
                c = _e1207 + (((((window * box) * (0.05 + (fres * 0.8))) * _e974.gloss) * (0.4 + key_1)) * metal::mix(2.4, 1.6, light_4));
                float _e1230 = tight(metal::saturate(metal::dot(r_5, l_2)), metal::mix(12.0, 90.0, _e974.gloss));
                metal::float3 _e1231 = c;
                c = _e1231 + ((((((warm_1 * _e1230) * power) * (0.08 + (0.7 * fres))) * _e974.gloss) * metal::mix(1.0, 0.35, light_4)) / metal::float3(1.0 + (metal::dot(lamp_2 - p_9, lamp_2 - p_9) / 160000.0)));
                metal::float3 _e1255 = c;
                c = _e1255 + (((((warm_1 * bounce) * 0.8) + metal::float3(amb * 0.5)) * fres) * 0.6);
                if (_e713.x > 10.5) {
                    metal::float3 _e1270 = c;
                    c = _e1270 + ((_e974.col * (0.5 + (0.5 * metal::saturate(metal::dot(n_11, v_5))))) * 0.7);
                }
                if (_e713.x > 11.5) {
                    float lat_1 = (metal::asin(metal::clamp(n1_.y, -1.0, 1.0)) / 3.14159) + 0.5;
                    float f_6 = metal::fract(lat_1 * 7.0);
                    float rib_1 = (1.0 - metal::smoothstep(0.0, 0.1 + (fine_1 * 1.2), metal::min(f_6, 1.0 - f_6))) * (1.0 - metal::smoothstep(0.1, 0.3, fine_1));
                    float face = metal::saturate(metal::dot(n1_, v_5));
                    metal::float3 _e1318 = colour(as_type<int>(as_type<uint>(n0_) + as_type<uint>(7)), u_rune, t_tex0_);
                    c = (metal::mix(_e1318, metal::float3(1.0), (metal::mix(0.13, 0.42, metal::saturate(_e1318.y * 1.3)) * face) * face) * (0.62 + (0.62 * face))) * (1.0 - (0.3 * rib_1));
                }
                float _e1349 = u_rune.params.inner[11].y;
                float haze = metal::saturate((depth_1 - lamp_depth) / 900.0) * _e1349;
                metal::float3 _e1351 = c;
                c = metal::mix(_e1351, ground * 1.6, haze);
                metal::float3 _e1355 = col;
                metal::float3 _e1356 = c;
                col = metal::mix(_e1355, metal::mix(unlit, _e1356, lit_2), cov);
            }
            float _e1359 = ring_a;
            if (_e1359 > 0.0) {
                local_8 = cov > 0.0;
            } else {
                local_8 = false;
            }
            bool _e1367 = local_8;
            if (_e1367) {
                float _e1370 = ring_t;
                local_9 = _e1370 <= hit_t;
            } else {
                local_9 = false;
            }
            bool _e1373 = local_9;
            if (_e1373) {
                metal::float3 _e1374 = col;
                metal::float3 _e1375 = ring_col;
                float _e1376 = ring_a;
                col = metal::mix(_e1374, _e1375, _e1376);
            }
        }
    }
    bool _e1381 = hung;
    if (!(_e1381)) {
        metal::float3 _e1383 = col;
        col = metal::mix(_e1383 + ((halo * _e627.air) * power), _e627.col, _e627.cov);
    }
    float foot_shade = u_rune.params.inner[9].w;
    metal::float3 _e1396 = col;
    col = metal::mix(_e1396, ground * 0.9, foot_shade * metal::smoothstep(size_1.y - 230.0, size_1.y - 20.0, pt.y));
    metal::float3 _e1409 = col;
    metal::float3 _e1410 = tone(_e1409);
    metal::float3 _e1411 = rune_linear_to_srgb(_e1410);
    srgb = _e1411;
    metal::float3 _e1413 = srgb;
    float _e1416 = u_rune.scale;
    float _e1419 = hash2_(metal::floor(pt * _e1416));
    srgb = _e1413 + metal::float3(((_e1419 - 0.5) / 255.0) * 1.4);
    metal::float3 _e1428 = srgb;
    metal::float4 _e1432 = rune_from_srgb(metal::float4(metal::saturate(_e1428), 1.0));
    return fs_mainOutput { _e1432 };
}
