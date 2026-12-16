// Pack without a texture copy's row alignment or an output transfer curve.
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec4<f32>>;

@compute @workgroup_size(16, 16)
fn pack_linear(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(src);
    if (id.x < size.x && id.y < size.y) {
        dst[id.y * size.x + id.x] = textureLoad(src, vec2<i32>(id.xy), 0);
    }
}
