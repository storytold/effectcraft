// Finite f32 quotients for colour conversion and Levels. No shader bindings.
const F32_MAX: f32 = 0x1.fffffep+127f;

struct LevelsValue {
    value: f32,
    beyond_f32: bool,
}

// ±inf, by its bits: WGSL lets an implementation assume a float operand is finite.
fn levels_is_inf(x: f32) -> bool {
    return (bitcast<u32>(x) & 0x7fffffffu) == 0x7f800000u;
}

// 1 or -1 for ±inf, 0 for anything else. NVIDIA's Vulkan compiler loses the sign of a value it has
// just found to be infinite, so a branch on `levels_is_inf(x)` can't read `x`'s sign again.
fn levels_inf_sign(x: f32) -> f32 {
    let bits = bitcast<u32>(x);
    return select(select(0.0, 1.0, bits == 0x7f800000u), -1.0, bits == 0xff800000u);
}

fn levels_scaled(mantissa: f32, exponent: i32) -> LevelsValue {
    let m = frexp(mantissa);
    let e = m.exp + exponent;
    if (e > 128) {
        return LevelsValue(sign(mantissa) * F32_MAX, true);
    }
    return LevelsValue(ldexp(m.fract, e), false);
}

// Below this magnitude an operand leaves room for any quotient or product with another such
// operand (exponents within ±63), so ordinary pixels skip the frexp split. A NaN takes the direct
// path too, so it stays NaN.
const LEVELS_DIRECT_OPERAND: f32 = 0x1p+63f;

fn levels_quotient(x: f32, d: f32) -> LevelsValue {
    if (!(abs(x) >= LEVELS_DIRECT_OPERAND) && abs(d) >= 1.0 / LEVELS_DIRECT_OPERAND) {
        return LevelsValue(x / d, false);
    }
    // frexp is undefined for an infinity. An infinite quotient saturates, as on the CPU.
    let inf = levels_inf_sign(x);
    if (inf != 0.0) {
        return LevelsValue(inf * sign(d) * F32_MAX, true);
    }
    if (levels_is_inf(d)) {
        return LevelsValue(0.0, false);
    }
    let a = frexp(x);
    let b = frexp(d);
    if (a.exp - b.exp <= 126) {
        return LevelsValue(x / d, false);
    }
    return levels_scaled(a.fract / b.fract, a.exp - b.exp);
}

// Keep premultiplied-to-straight conversion finite at the top of the HDR range.
// The fast path leaves ample room for the error WGSL permits in division. The
// exceptional path divides significands first, then restores or saturates the exponent.
fn unpremul_scale_mask(rgb: vec3<f32>, a: f32) -> vec3<bool> {
    let limit = min(abs(a), 1.0) * (F32_MAX * 0.5);
    return abs(rgb) > vec3<f32>(limit);
}

fn unpremul_needs_scaling(rgb: vec3<f32>, a: f32) -> bool {
    return any(unpremul_scale_mask(rgb, a));
}

// Restore only the exceptional lanes, keeping the caller's ordinary arithmetic in the others.
fn restore_scaled_quotients(rgb: vec3<f32>, a: f32, scale: vec3<bool>, quotient: vec3<f32>) -> vec3<f32> {
    var result = quotient;
    if (scale.x) { result.x = levels_quotient(rgb.x, a).value; }
    if (scale.y) { result.y = levels_quotient(rgb.y, a).value; }
    if (scale.z) { result.z = levels_quotient(rgb.z, a).value; }
    return result;
}

fn unpremul_rgb(rgb: vec3<f32>, a: f32) -> vec3<f32> {
    if (!unpremul_needs_scaling(rgb, a)) {
        return rgb / a;
    }
    return vec3<f32>(levels_quotient(rgb.x, a).value, levels_quotient(rgb.y, a).value, levels_quotient(rgb.z, a).value);
}
