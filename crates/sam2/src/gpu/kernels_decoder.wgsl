
// ---------------------------------------------------------------- the mask decoder's and the tracker's small kernels
// (appended to kernels.wgsl and kernels_ops.wgsl: the same bindings, `u`, `f`, `gid1` and `gelu_`).

// bfloat16 rounding exactly as the `half` crate's `bf16::from_f32` (which candle's `to_dtype(BF16)` calls): NaN keeps
// its high half with the quiet bit set, everything else rounds to nearest, ties to even.
fn bf16_round(x: f32) -> f32 {
    let b = bitcast<u32>(x);
    if ((b & 0x7fffffffu) > 0x7f800000u) { return bitcast<f32>(((b >> 16u) | 0x40u) << 16u); }
    var h = b >> 16u;
    if ((b & 0x8000u) != 0u && (b & 0x17fffu) != 0u) { h = h + 1u; }
    return bitcast<f32>(h << 16u);
}

// exp of a non-positive number only, so a large negative x gives 0 instead of exp overflowing to infinity.
fn sigmoid_(x: f32) -> f32 {
    let e = exp(-abs(x));
    return select(e / (1.0 + e), 1.0 / (1.0 + e), x >= 0.0);
}

// ---------------------------------------------------------------- elementwise
//  words: 0 n, 1 flags (bit 0: add in1; bits 1-2, applied after the add: 0 nothing, 1 sigmoid, 2 bfloat16 rounding),
//  2 in0 offset, 3 in1 offset, 4 in1 period, 5 out0 offset.
//  out0[o + i] = op(in0[a + i] + in1[b + i % period]) for i < n.
@compute @workgroup_size(256)
fn ew(@builtin(workgroup_id) wg: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>, @builtin(local_invocation_id) li: vec3<u32>) {
    let i = gid1(wg, nw, li);
    if (i >= u(0u)) { return; }
    let flags = u(1u);
    var v = in0[u(2u) + i];
    if ((flags & 1u) != 0u) { v = v + in1[u(3u) + i % u(4u)]; }
    let op = (flags >> 1u) & 3u;
    if (op == 1u) { v = sigmoid_(v); } else if (op == 2u) { v = bf16_round(v); }
    out0[u(5u) + i] = v;
}

// ---------------------------------------------------------------- pixel shuffle of a 2 x 2 stride-2 transposed convolution
//  The convolution is one matrix product, y = tokens . W with W [ci, co * 4] (columns ordered channel, row, column of
//  the 2 x 2 block); this puts each product into its pixel and adds the bias and the skip features.
//  words: 0 n (= 4 h w co), 1 h, 2 w, 3 co, 4 GELU (1: applied after the sums).
//  in0 y [h * w, co * 4], in1 bias [co], in2 skip [2h, 2w, co]; out0 [2h, 2w, co].
@compute @workgroup_size(256)
fn shuffle2x2(@builtin(workgroup_id) wg: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>, @builtin(local_invocation_id) li: vec3<u32>) {
    let i = gid1(wg, nw, li);
    if (i >= u(0u)) { return; }
    let w = u(2u); let co = u(3u);
    let c = i % co; let t = i / co;
    let x = t % (2u * w); let y = t / (2u * w);
    let src = ((y / 2u) * w + x / 2u) * co * 4u + c * 4u + (y % 2u) * 2u + (x % 2u);
    var v = in0[src] + in1[c];
    v = v + in2[i];
    if (u(4u) == 1u) { v = gelu_(v); }
    out0[i] = v;
}

// ---------------------------------------------------------------- bilinear resize of one plane (align_corners false)
//  As candle's `upsample_bilinear2d` (PyTorch's scale in / out, source clamped at 0), then a map and an affine step:
//  out0[i] = map(value) * scale + shift.
//  words: 0 n (= oh * ow), 1 h, 2 w, 3 oh, 4 ow, 5 in0 offset, 6 map (0 the value, 1 1 if above 0 else 0, 2 sigmoid),
//  7 scale (f32), 8 shift (f32), 9 constant (1: every source value is word 10), 10 the constant (f32).
fn rs_axis(o: u32, n_in: u32, n_out: u32) -> vec3<f32> {
    let s = f32(n_in) / f32(n_out);
    let src = max(s * (f32(o) + 0.5) - 0.5, 0.0);
    let i0 = min(u32(floor(src)), n_in - 1u);
    let i1 = min(i0 + 1u, n_in - 1u);
    return vec3<f32>(f32(i0), f32(i1), clamp(src - f32(i0), 0.0, 1.0));
}

@compute @workgroup_size(256)
fn resize_bilinear(@builtin(workgroup_id) wg: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>, @builtin(local_invocation_id) li: vec3<u32>) {
    let i = gid1(wg, nw, li);
    if (i >= u(0u)) { return; }
    let h = u(1u); let w = u(2u); let oh = u(3u); let ow = u(4u);
    var v = f(10u);
    if (u(9u) == 0u) {
        let ox = i % ow; let oy = i / ow;
        let ay = rs_axis(oy, h, oh);
        let ax = rs_axis(ox, w, ow);
        let base = u(5u);
        let y0 = u32(ay.x); let y1 = u32(ay.y); let x0 = u32(ax.x); let x1 = u32(ax.y);
        let top = in0[base + y0 * w + x0] * (1.0 - ax.z) + in0[base + y0 * w + x1] * ax.z;
        let bottom = in0[base + y1 * w + x0] * (1.0 - ax.z) + in0[base + y1 * w + x1] * ax.z;
        v = top * (1.0 - ay.z) + bottom * ay.z;
    }
    let mode = u(6u);
    if (mode == 1u) { v = select(0.0, 1.0, v > 0.0); } else if (mode == 2u) { v = sigmoid_(v); }
    out0[i] = v * f(7u) + f(8u);
}
