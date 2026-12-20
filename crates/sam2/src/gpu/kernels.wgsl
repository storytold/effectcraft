// SAM 2 compute kernels (f32). Original work for EffectCraft; the maths follows the Hugging Face
// `transformers` SAM 2 implementation (Apache-2.0, see NOTICE).
//
// Every kernel reads its parameters from one uniform: 24 u32 words (floats are bit-cast).

struct P { v: array<vec4<u32>, 6> }
@group(0) @binding(0) var<storage, read> in0: array<f32>;
@group(0) @binding(1) var<storage, read> in1: array<f32>;
@group(0) @binding(2) var<storage, read> in2: array<f32>;
@group(0) @binding(3) var<storage, read_write> out0: array<f32>;
@group(0) @binding(4) var<storage, read> in3: array<f32>;
@group(0) @binding(5) var<uniform> p: P;

fn u(i: u32) -> u32 { return p.v[i / 4u][i % 4u]; }
fn f(i: u32) -> f32 { return bitcast<f32>(u(i)); }

// erf, Abramowitz and Stegun 7.1.26 (abs error 1.5e-7).
fn erf_(x: f32) -> f32 {
    let s = select(1.0, -1.0, x < 0.0);
    let a = abs(x);
    let t = 1.0 / (1.0 + 0.3275911 * a);
    let y = 1.0 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t * exp(-a * a);
    return s * y;
}
fn gelu_(x: f32) -> f32 { return (erf_(x * 0.70710678) + 1.0) * 0.5 * x; }

// ---------------------------------------------------------------- strided batched matmul
// C[b] = act(alpha * A[b] (m x k) . B[b] (k x n) + bias) (+ residual), with free strides for A and B.
//  words: 0 m, 1 n, 2 k, 3 batch, 4 a_off, 5 a_bs, 6 a_rs, 7 a_cs, 8 b_off, 9 b_bs, 10 b_rs, 11 b_cs,
//         12 c_off, 13 c_bs, 14 c_rs, 15 flags (bit0 bias, bits 1-2 act: 1 gelu 2 relu, bit3 residual),
//         16 alpha (f32), 17 splits of k (0 or 1: none), 18 k per split (a multiple of 16)
//  in0 = A, in1 = B, in2 = bias (n), out0 = C, in3 = residual (same layout as C)
// A 64 x 64 tile of C per workgroup, 4 x 4 per thread, k in steps of 16. The accumulators are four vec4 and
// the tiles are read as vec4, without loops that index private arrays: the earlier kernel, written that way,
// ran its products 4 to 7 times slower on NVIDIA under Vulkan. With splits of k, workgroup z = batch * splits +
// split writes its raw partial sum to out0 as [batch * splits, m, n] and `matmul_reduce` finishes C.
// The tiles: [16 k][17 vec4], A transposed (16 vec4 of 4 rows per k), B as is (16 vec4 of 4 columns per k); each
// thread stores one whole vec4 of each. The 17th vec4 is padding, so threads storing along k do not hit one memory bank.
const MM_LD: u32 = 17u;
var<workgroup> ta: array<vec4<f32>, 272>;
var<workgroup> tb: array<vec4<f32>, 272>;

// The split of k workgroup z covers: (first k, end k, batch index). One return: the loop around the barriers runs over
// this range, and FXC (DirectX 12) rejects the kernel when the range comes from a function with an early return (X3663).
fn mm_range(z: u32) -> vec3<u32> {
    let k = u(2u);
    let splits = max(u(17u), 1u);
    let k0 = (z % splits) * u(18u);
    return vec3<u32>(k0, select(min(k, k0 + u(18u)), k, splits == 1u), z / splits);
}

// Thread tid's share of the tiles: (k, group of 4 rows or columns), ordered so that threads next to each other
// read memory next to each other (along k when that is the contiguous dimension, `contiguous_k`).
fn mm_slot(tid: u32, contiguous_k: bool) -> vec2<u32> {
    if (contiguous_k) { return vec2<u32>(tid % 16u, tid / 16u); }
    return vec2<u32>(tid / 16u, tid % 16u);
}

// A[b][r][c], zero outside m rows and from k_end on.
fn mm_a(a_base: u32, r: u32, c: u32, k_end: u32) -> f32 {
    if (r >= u(0u) || c >= k_end) { return 0.0; }
    return in0[a_base + r * u(6u) + c * u(7u)];
}

// Store rows row0..row0+64 of A[b], k kt..kt+16, into `ta`.
fn mm_load_a(a_base: u32, row0: u32, kt: u32, k_end: u32, tid: u32) {
    let s = mm_slot(tid, u(7u) == 1u);
    let r = row0 + s.y * 4u; let c = kt + s.x;
    ta[s.x * MM_LD + s.y] = vec4<f32>(mm_a(a_base, r, c, k_end), mm_a(a_base, r + 1u, c, k_end), mm_a(a_base, r + 2u, c, k_end), mm_a(a_base, r + 3u, c, k_end));
}

// One 16-deep step of the 4 x 4 block of thread (tx, ty) from the tiles.
fn mm_step(tx: u32, ty: u32, acc: ptr<function, array<vec4<f32>, 4>>) {
    var c0 = (*acc)[0]; var c1 = (*acc)[1]; var c2 = (*acc)[2]; var c3 = (*acc)[3];
    for (var kk = 0u; kk < 16u; kk++) {
        let a = ta[kk * MM_LD + ty];
        let b = tb[kk * MM_LD + tx];
        c0 += a.x * b; c1 += a.y * b; c2 += a.z * b; c3 += a.w * b;
    }
    (*acc)[0] = c0; (*acc)[1] = c1; (*acc)[2] = c2; (*acc)[3] = c3;
}

// alpha, bias, activation and residual for the value `v` of C column gc at element idx of C.
fn mm_finish(v0: f32, gc: u32, idx: u32) -> f32 {
    let flags = u(15u);
    var v = v0 * f(16u);
    if ((flags & 1u) != 0u) { v += in2[gc]; }
    let act = (flags >> 1u) & 3u;
    if (act == 1u) { v = gelu_(v); } else if (act == 2u) { v = max(v, 0.0); }
    if ((flags & 8u) != 0u) { v += in3[idx]; }
    return v;
}

// Write row gr, columns gc0..gc0+4 of workgroup z's product (C, or the raw partial sum of a split).
fn mm_store(z: u32, gr: u32, gc0: u32, v: vec4<f32>) {
    let m = u(0u); let n = u(1u);
    if (gr >= m) { return; }
    let split = u(17u) > 1u;
    let c_row = u(12u) + z * u(13u) + gr * u(14u);
    for (var j = 0u; j < 4u; j++) {
        let gc = gc0 + j;
        if (gc < n) {
            if (split) { out0[(z * m + gr) * n + gc] = v[j]; } else { out0[c_row + gc] = mm_finish(v[j], gc, c_row + gc); }
        }
    }
}

fn mm_store_all(z: u32, row0: u32, col0: u32, tx: u32, ty: u32, acc: array<vec4<f32>, 4>) {
    let r = row0 + ty * 4u; let c = col0 + tx * 4u;
    mm_store(z, r, c, acc[0]);
    mm_store(z, r + 1u, c, acc[1]);
    mm_store(z, r + 2u, c, acc[2]);
    mm_store(z, r + 3u, c, acc[3]);
}

// B[b][r][c], zero from k_end on and outside n columns.
fn mm_b(b_base: u32, r: u32, c: u32, k_end: u32) -> f32 {
    if (r >= k_end || c >= u(1u)) { return 0.0; }
    return in1[b_base + r * u(10u) + c * u(11u)];
}

@compute @workgroup_size(16, 16)
fn matmul(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) li: vec3<u32>) {
    let range = mm_range(wg.z);
    let a_base = u(4u) + range.z * u(5u);
    let b_base = u(8u) + range.z * u(9u);
    let b_cs = u(11u);
    let row0 = wg.y * 64u;
    let col0 = wg.x * 64u;
    let tid = li.y * 16u + li.x;
    var acc = array<vec4<f32>, 4>(vec4<f32>(), vec4<f32>(), vec4<f32>(), vec4<f32>());
    for (var kt = range.x; kt < range.y; kt += 16u) {
        mm_load_a(a_base, row0, kt, range.y, tid);
        let s = mm_slot(tid, b_cs != 1u);
        let r = kt + s.x; let c = col0 + s.y * 4u;
        tb[s.x * MM_LD + s.y] = vec4<f32>(mm_b(b_base, r, c, range.y), mm_b(b_base, r, c + 1u, range.y), mm_b(b_base, r, c + 2u, range.y), mm_b(b_base, r, c + 3u, range.y));
        workgroupBarrier();
        mm_step(li.x, li.y, &acc);
        workgroupBarrier();
    }
    mm_store_all(wg.z, row0, col0, li.x, li.y, acc);
}

// The same, with B (a weight matrix) stored as half precision, two values per word.
@group(0) @binding(1) var<storage, read> w16: array<u32>;

fn mm_b16(b_base: u32, r: u32, c: u32, k_end: u32) -> f32 {
    if (r >= k_end || c >= u(1u)) { return 0.0; }
    let i = b_base + r * u(10u) + c * u(11u);
    return unpack2x16float(w16[i >> 1u])[i & 1u];
}

@compute @workgroup_size(16, 16)
fn matmul_w16(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) li: vec3<u32>) {
    let range = mm_range(wg.z);
    let a_base = u(4u) + range.z * u(5u);
    let b_base = u(8u) + range.z * u(9u);
    let b_cs = u(11u);
    let row0 = wg.y * 64u;
    let col0 = wg.x * 64u;
    let tid = li.y * 16u + li.x;
    var acc = array<vec4<f32>, 4>(vec4<f32>(), vec4<f32>(), vec4<f32>(), vec4<f32>());
    for (var kt = range.x; kt < range.y; kt += 16u) {
        mm_load_a(a_base, row0, kt, range.y, tid);
        let s = mm_slot(tid, b_cs != 1u);
        let r = kt + s.x; let c = col0 + s.y * 4u;
        tb[s.x * MM_LD + s.y] = vec4<f32>(mm_b16(b_base, r, c, range.y), mm_b16(b_base, r, c + 1u, range.y), mm_b16(b_base, r, c + 2u, range.y), mm_b16(b_base, r, c + 3u, range.y));
        workgroupBarrier();
        mm_step(li.x, li.y, &acc);
        workgroupBarrier();
    }
    mm_store_all(wg.z, row0, col0, li.x, li.y, acc);
}

// The second pass of a matmul with splits of k: C = finish(sum of the splits' partial sums).
//  words as for matmul (17 splits > 1); in0 = the partial sums [batch * splits, m, n], in2 = bias, out0 = C,
//  in3 = residual. One thread per element of C, over a 2-D grid of 256-thread groups.
@compute @workgroup_size(256)
fn matmul_reduce(@builtin(workgroup_id) wg: vec3<u32>, @builtin(num_workgroups) nw: vec3<u32>, @builtin(local_invocation_id) li: vec3<u32>) {
    let m = u(0u); let n = u(1u); let splits = u(17u);
    let i = (wg.y * nw.x + wg.x) * 256u + li.x;
    if (i >= m * n * u(3u)) { return; }
    let gc = i % n; let t = i / n;
    let gr = t % m; let b = t / m;
    var s = 0.0;
    for (var j = 0u; j < splits; j++) { s += in0[((b * splits + j) * m + gr) * n + gc]; }
    let idx = u(12u) + b * u(13u) + gr * u(14u) + gc;
    out0[idx] = mm_finish(s, gc, idx);
}
