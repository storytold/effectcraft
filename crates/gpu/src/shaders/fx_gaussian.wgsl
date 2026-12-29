// Sampled Gaussian Blur. The premultiplied RGBA taps include alpha. Outside
// the image line_get supplies zero or repeats the edge, without renormalizing.
@compute @workgroup_size(16, 16)
fn gaussian_sampled(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    let horizontal = P.u[0].x != 0u;
    let repeat = P.u[0].y != 0u;
    let radius = i32(P.u[0].z);
    let line = select(p.x, p.y, horizontal);
    let center = select(p.y, p.x, horizontal);
    let n = select(dims.y, dims.x, horizontal);
    var acc = vec4<f32>(0.0);
    for (var i = 0; i <= 2 * radius; i++) {
        let weight = P.f[i / 4][i % 4];
        acc += line_get(horizontal, line, center + i - radius, n, repeat) * weight;
    }
    textureStore(out, p, acc);
}
