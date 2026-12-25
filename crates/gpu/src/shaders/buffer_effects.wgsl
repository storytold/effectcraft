@group(0) @binding(5) var<storage, read> buffer_src: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read_write> buffer_dst: array<vec4<f32>>;

// One invocation owns one pixel for the entire stack. Only the addressed
// rectangle is bound, so trailing bytes of an external allocation stay intact.
@compute @workgroup_size(16, 16)
fn buffer_effects(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= P.u[0].x || gid.y >= P.u[0].y) {
        return;
    }
    let index = gid.y * P.u[0].x + gid.x;
    var px = buffer_src[index];
    for (var i = 0u; i < P.u[0].z; i++) {
        let mode = P.u[1u + i / 4u][i % 4u];
        if (mode == 6u) {
            px = point_invert(px, 0u, P.f[i].x);
        } else {
            px = point_brightness_contrast(px, mode, P.f[i]);
        }
    }
    buffer_dst[index] = px;
}
