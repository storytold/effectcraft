//! Parametric primitives (Layer ▸ New ▸ Cube/Sphere/Plane/Torus/Cone/Cylinder), built by
//! `craft-mesh-ops` (storytold/craft-libs).
//!
//! Meshes are built in model space (+Y up, counter-clockwise front faces, like glTF), centred
//! on the origin, in pixels, with normals, UVs (0..1 across each face/around each surface) and
//! tangents.

/// The shapes [`mesh`] builds and their sizes; [`mesh`] says which values it takes.
pub use craft_mesh_ops::primitives::{ShapeKind, ShapeParams};
use craft_mesh_ops::primitives::{ShapeOptions, try_shape_with};

use crate::{Material, Mesh, Model, Primitive, Result, perr};

/// Most segments around a primitive, and most rings of a sphere or sides of a torus's tube.
pub const MAX_SEGMENTS: usize = 512;

/// The mesh of a primitive. Negative dimensions count as positive, and `segments` and `rings`
/// are clamped to at least 3 (2 for a sphere's rings) and at most [`MAX_SEGMENTS`].
///
/// Errors: a non-finite dimension, and one so large that the mesh overflows `f32`.
pub fn mesh(kind: ShapeKind, p: &ShapeParams) -> Result<Primitive> {
    let least_rings = if kind == ShapeKind::Sphere { 2 } else { 3 };
    let p = ShapeParams {
        size: p.size.map(f32::abs),
        radius: p.radius.abs(),
        tube: p.tube.abs(),
        height: p.height.abs(),
        segments: p.segments.clamp(3, MAX_SEGMENTS),
        rings: p.rings.clamp(least_rings, MAX_SEGMENTS),
    };
    // The sliders reach 0 and a torus's tube can be wider than its ring. The renderer's tangents
    // are the ones the imported models get, so the crate's own are not computed.
    let options = ShapeOptions::default().allow_degenerate().without_tangents();
    let m = try_shape_with(kind, &p, options).map_err(|e| perr(format!("primitive: {e}")))?;
    let mut out = Primitive {
        positions: m.positions.iter().map(|v| v.to_array()).collect(),
        normals: m.normals.iter().map(|v| v.to_array()).collect(),
        uvs: m.uvs.iter().map(|v| v.to_array()).collect(),
        indices: m.indices,
        material: Some(0),
        ..Primitive::default()
    };
    out.compute_tangents();
    Ok(out)
}

/// A primitive as a model of one mesh, `name`, with one material.
///
/// Errors: those of [`mesh`].
pub fn model(name: &str, kind: ShapeKind, p: &ShapeParams, material: Material) -> Result<Model> {
    let mut material = material;
    if kind == ShapeKind::Plane {
        material.double_sided = true;
    }
    Ok(Model::single(Mesh { name: name.to_string(), primitives: vec![mesh(kind, p)?] }, vec![material]))
}
