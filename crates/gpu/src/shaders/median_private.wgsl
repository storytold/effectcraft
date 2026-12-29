// The same median for large radii, as the CPU computes it: a sliding 512-bin histogram per
// channel (Huang). One invocation per row segment of u[0].y pixels: it fills the histogram for
// the segment's first window, then slides right one column at a time (remove the column
// leaving, add the one entering) and moves each channel's median by the counts below it.
// u[0] = (r, segment length); dispatched over (rows, segments) with 64 × 1 workgroups.
// data = the 512 CPU-rounded level / 511 values.
@compute @workgroup_size(64, 1)
fn fxn_median_huang(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let y = i32(gid.x);
    let seg = i32(P.u[0].y);
    let x0 = i32(gid.y) * seg;
    if (y >= dims.y || x0 >= dims.x) {
        return;
    }
    let x1 = min(x0 + seg, dims.x);
    let r = i32(P.u[0].x);
    let half = u32((2 * r + 1) * (2 * r + 1) / 2);
    var hist: array<u32, 2048>;
    for (var dy = -r; dy <= r; dy++) {
        for (var dx = -r; dx <= r; dx++) {
            let v = vec4<u32>(tex_get_clamped(src, x0 + dx, y + dy));
            hist[v.x] += 1u;
            hist[512u + v.y] += 1u;
            hist[1024u + v.z] += 1u;
            hist[1536u + v.w] += 1u;
        }
    }
    // Per channel: the median level and the count of values below it. Scalars, not a vec4:
    // FXC cannot index a vector by a loop counter without unrolling the enclosing loop, and
    // fails to unroll it (X3511, #613).
    var m0 = 0u;
    var m1 = 0u;
    var m2 = 0u;
    var m3 = 0u;
    var t0 = 0u;
    var t1 = 0u;
    var t2 = 0u;
    var t3 = 0u;
    for (var x = x0; x < x1; x++) {
        if (x > x0) {
            for (var dy = -r; dy <= r; dy++) {
                let o = vec4<u32>(tex_get_clamped(src, x - 1 - r, y + dy));
                let n = vec4<u32>(tex_get_clamped(src, x + r, y + dy));
                hist[o.x] -= 1u;
                if (o.x < m0) {
                    t0 -= 1u;
                }
                hist[512u + o.y] -= 1u;
                if (o.y < m1) {
                    t1 -= 1u;
                }
                hist[1024u + o.z] -= 1u;
                if (o.z < m2) {
                    t2 -= 1u;
                }
                hist[1536u + o.w] -= 1u;
                if (o.w < m3) {
                    t3 -= 1u;
                }
                hist[n.x] += 1u;
                if (n.x < m0) {
                    t0 += 1u;
                }
                hist[512u + n.y] += 1u;
                if (n.y < m1) {
                    t1 += 1u;
                }
                hist[1024u + n.z] += 1u;
                if (n.z < m2) {
                    t2 += 1u;
                }
                hist[1536u + n.w] += 1u;
                if (n.w < m3) {
                    t3 += 1u;
                }
            }
        }
        while (t0 > half) {
            m0 -= 1u;
            t0 -= hist[m0];
        }
        while (t0 + hist[m0] <= half) {
            t0 += hist[m0];
            m0 += 1u;
        }
        while (t1 > half) {
            m1 -= 1u;
            t1 -= hist[512u + m1];
        }
        while (t1 + hist[512u + m1] <= half) {
            t1 += hist[512u + m1];
            m1 += 1u;
        }
        while (t2 > half) {
            m2 -= 1u;
            t2 -= hist[1024u + m2];
        }
        while (t2 + hist[1024u + m2] <= half) {
            t2 += hist[1024u + m2];
            m2 += 1u;
        }
        while (t3 > half) {
            m3 -= 1u;
            t3 -= hist[1536u + m3];
        }
        while (t3 + hist[1536u + m3] <= half) {
            t3 += hist[1536u + m3];
            m3 += 1u;
        }
        textureStore(out, vec2<i32>(x, y), vec4<f32>(data[m0], data[m1], data[m2], data[m3]));
    }
}

