//! The stage's prims as nodes, meshes, cameras and lights of a [`Model`].

use std::collections::{HashMap, HashSet};
use std::f64::consts::{FRAC_PI_2, PI};
use std::rc::Rc;

use craft_mesh as cm;
use craft_usd::scene::Layer;

use super::material::{Materials, Surface};
use super::stage::{Prim, Stage};
use super::{Assets, warn};
use crate::prim::{ShapeKind, ShapeParams};
use crate::scene::{MissingNormals, limits, to_model};
use crate::{Mat4, Model, ModelError, Node, Result, perr, quat_matrix, vec3};

/// The layer's stage as a model.
pub(super) fn model(layer: &Layer, assets: &mut Assets) -> Result<Model> {
    let stage = Stage::new(layer);
    let root = Node { name: "USD axes".into(), matrix: Some(stage.to_y_up()), ..Node::default() };
    let mut b = Builder {
        stage,
        limits: limits(),
        scene: cm::Scene::default(),
        nodes: vec![root],
        meshes: HashMap::new(),
        materials: Materials::default(),
        triangles: 0,
        drawn: 0,
    };
    let top = b.stage.root();
    b.visit_children(&top, 0, &Above::default())?;
    let Builder { mut stage, mut scene, nodes, materials, .. } = b;
    if scene.meshes.is_empty() {
        let why = if stage.warnings.is_empty() { String::new() } else { format!(" ({})", stage.warnings.join("; ")) };
        return Err(perr(format!("a USD file without meshes{why}")));
    }
    scene.materials = materials.plain();
    let mut model = to_model(scene, MissingNormals::BySmoothing, &|_| None)?;
    model.nodes = nodes;
    model.roots = vec![0];
    materials.finish(&mut model, assets, &mut stage.warnings);
    model.warnings.append(&mut stage.warnings);
    Ok(model)
}

/// What is known of a mesh already read: its index and triangle count.
type Placed = Option<(usize, usize)>;

/// What a prim takes from those above it.
#[derive(Clone, Default)]
struct Above {
    /// The path of the bound material.
    material: Option<Rc<str>>,
    /// A guide or a stand-in, which is not drawn.
    helper: bool,
    depth: usize,
}

/// What a mesh is made of: its prim, and its and its subsets' materials.
type MeshKey = (Vec<usize>, Vec<Option<Vec<usize>>>);

struct Builder<'a> {
    stage: Stage<'a>,
    limits: cm::Limits,
    scene: cm::Scene,
    nodes: Vec<Node>,
    /// Meshes by what they are made of, so instances share one.
    meshes: HashMap<MeshKey, Placed>,
    materials: Materials,
    /// Triangles of all meshes, and of all their instances.
    triangles: usize,
    drawn: usize,
}

impl<'a> Builder<'a> {
    fn visit_children(&mut self, prim: &Prim, node: usize, above: &Above) -> Result<()> {
        for child in self.stage.children(prim) {
            if self.stage.is_shown(&child) {
                self.visit(&child, node, above)?;
            }
        }
        Ok(())
    }

    /// A new node below `parent`.
    fn node(&mut self, parent: usize, node: Node) -> Result<usize> {
        if self.nodes.len() >= self.limits.max_nodes {
            return Err(ModelError::Parse(format!("the USD scene has more than {} objects, counting instances", self.limits.max_nodes)));
        }
        let index = self.nodes.len();
        self.nodes.push(node);
        if let Some(p) = self.nodes.get_mut(parent) {
            p.children.push(index);
        }
        Ok(index)
    }

    /// `prim` and what is below it, as nodes below `parent`.
    fn visit(&mut self, prim: &Prim, parent: usize, above: &Above) -> Result<()> {
        let kind = self.stage.type_name(prim);
        if matches!(kind, "Material" | "Shader" | "NodeGraph" | "GeomSubset" | "Skeleton" | "SkelAnimation" | "BlendShape") {
            return Ok(());
        }
        let depth = above.depth + 1;
        if depth > self.limits.max_depth {
            return Err(ModelError::Parse(format!("the USD scene is nested deeper than {} levels", self.limits.max_depth)));
        }
        let (local, reset) = self.stage.placement(prim);
        let name = self.stage.name(prim);
        let node = self.node(if reset { 0 } else { parent }, Node { name, matrix: Some(local), ..Node::default() })?;
        let material = self.stage.binding(prim).map(Rc::from).or_else(|| above.material.clone());
        let own = Above { material, helper: self.stage.is_helper(prim).unwrap_or(above.helper), depth };
        match kind {
            "PointInstancer" => return self.instancer(prim, node, &own),
            _ if own.helper => {}
            "Mesh" | "Cube" | "Sphere" | "Cylinder" | "Cone" | "Plane" => self.place_mesh(prim, kind, node, own.material.as_deref())?,
            "Camera" => self.camera(prim, node),
            "DistantLight" | "SphereLight" | "RectLight" | "DiskLight" | "CylinderLight" => self.light(prim, kind, node),
            "" | "Xform" | "Scope" | "SkelRoot" => {}
            other => warn(&mut self.stage.warnings, format!("`{other}` objects are not supported and were left out")),
        }
        self.visit_children(prim, node, &own)
    }

    /// Hang the mesh of `prim` on `node`, reading it the first time.
    fn place_mesh(&mut self, prim: &Prim, kind: &str, node: usize, material: Option<&str>) -> Result<()> {
        let subsets = if kind == "Mesh" { self.subsets(prim) } else { vec![] };
        let bound = [material].into_iter().chain(subsets.iter().map(|(_, path)| Some(path.as_str())));
        let bound = bound.map(|path| self.stage.prim_at(path?).map(|m| m.key())).collect();
        let key = (prim.key(), bound);
        let placed = match self.meshes.get(&key) {
            Some(placed) => *placed,
            None => {
                let mesh = if kind == "Mesh" { self.mesh(prim, material, &subsets)? } else { self.shape(prim, kind, material)? };
                let placed = mesh.map(|mesh| {
                    let triangles = mesh.parts.iter().map(cm::Part::triangle_count).sum();
                    self.scene.meshes.push(mesh);
                    (self.scene.meshes.len() - 1, triangles)
                });
                self.triangles = self.triangles.saturating_add(placed.map_or(0, |p| p.1));
                self.meshes.insert(key, placed);
                placed
            }
        };
        let Some((mesh, triangles)) = placed else { return Ok(()) };
        self.drawn = self.drawn.saturating_add(triangles);
        if self.drawn > self.limits.max_triangles || self.scene.meshes.len() > self.limits.max_meshes {
            return Err(ModelError::Parse(format!("the USD scene has more than {} triangles, counting instances", self.limits.max_triangles)));
        }
        if let Some(n) = self.nodes.get_mut(node) {
            n.mesh = Some(mesh);
        }
        Ok(())
    }

    /// The colour a prim without a material shows (`primvars:displayColor`, `displayOpacity`).
    fn display_color(&mut self, prim: &Prim) -> [f32; 4] {
        let colors = self.stage.numbers(prim, "primvars:displayColor").unwrap_or_default().as_chunks::<3>().0;
        let opacity = self.stage.numbers(prim, "primvars:displayOpacity").unwrap_or_default();
        if colors.len() > 1 && colors.iter().any(|c| Some(c) != colors.first()) {
            let name = self.stage.name(prim);
            warn(&mut self.stage.warnings, format!("`{name}` has a colour per point or face; it shows their average"));
        }
        let mean = |values: &mut dyn Iterator<Item = f64>, n: usize| (n > 0).then(|| (values.sum::<f64>() / n as f64) as f32).filter(|v| v.is_finite());
        let channel = |c: usize| mean(&mut colors.iter().map(|v| v[c]), colors.len()).unwrap_or(0.18);
        [channel(0), channel(1), channel(2), mean(&mut opacity.iter().copied(), opacity.len()).unwrap_or(1.0)]
    }

    /// The material `path` as this prim uses it.
    fn surface(&mut self, prim: &Prim, path: Option<&str>) -> Surface {
        // A plane shows both sides unless it says otherwise, every other shape one.
        let double_sided = self.stage.number(prim, "doubleSided").map_or(self.stage.type_name(prim) == "Plane", |v| v != 0.0);
        let plain = self.display_color(prim);
        self.materials.surface(&mut self.stage, path, plain, double_sided)
    }

    /// A parametric shape. Its axis is +Z unless the prim names another.
    fn shape(&mut self, prim: &Prim, kind: &str, material: Option<&str>) -> Result<Option<cm::Mesh>> {
        let size = |b: &Self, name: &str, otherwise: f64| b.stage.number(prim, name).unwrap_or(otherwise) as f32;
        let (radius, height) = (size(self, "radius", 1.0), size(self, "height", 2.0));
        let around = ShapeParams { radius, height, ..ShapeParams::default() };
        let (shape, params) = match kind {
            "Cube" => (ShapeKind::Cuboid, ShapeParams { size: [size(self, "size", 2.0); 3], ..around }),
            "Plane" => (ShapeKind::Plane, ShapeParams { size: [size(self, "width", 2.0), size(self, "length", 2.0), 0.0], ..around }),
            "Sphere" => (ShapeKind::Sphere, around),
            "Cone" => (ShapeKind::Cone, around),
            _ => (ShapeKind::Cylinder, around),
        };
        let built = crate::prim::mesh(shape, &params)?;
        // The builders stand cones and cylinders along Y and face planes to +Z.
        let turn = match (kind, self.stage.text(prim, "axis").unwrap_or("Z")) {
            ("Cube" | "Sphere", _) | ("Plane", "Z") | ("Cone" | "Cylinder", "Y") => Mat4::IDENTITY,
            ("Plane", "Y") => Mat4::rotate_x(-90.0),
            ("Plane", _) => Mat4::rotate_y(90.0),
            (_, "X") => Mat4::rotate_z(-90.0),
            _ => Mat4::rotate_x(90.0),
        };
        let turned = |v: &[f32; 3]| {
            let v = turn.apply(vec3(v[0] as f64, v[1] as f64, v[2] as f64));
            [v.x, v.y, v.z]
        };
        let surface = self.surface(prim, material);
        Ok(Some(cm::Mesh {
            name: self.stage.name(prim),
            positions: built.positions.iter().map(turned).collect(),
            normals: built.normals.iter().map(turned).collect(),
            uv_sets: vec![built.uvs],
            parts: vec![cm::Part {
                material: Some(surface.material),
                smoothing: 1,
                face_sizes: vec![3; built.indices.len() / 3],
                corners: built.indices.iter().map(|&i| cm::Corner::all(i)).collect(),
                ..cm::Part::default()
            }],
            ..cm::Mesh::default()
        }))
    }

    /// A polygon mesh; `None` when it has nothing to show.
    fn mesh(&mut self, prim: &Prim, material: Option<&str>, subsets: &[(Prim, String)]) -> Result<Option<cm::Mesh>> {
        let name = self.stage.name(prim);
        let (Some(points), Some(sizes), Some(indices)) =
            (self.stage.numbers(prim, "points"), self.stage.numbers(prim, "faceVertexCounts"), self.stage.numbers(prim, "faceVertexIndices"))
        else {
            warn(&mut self.stage.warnings, format!("mesh `{name}` has no points or faces and was left out"));
            return Ok(None);
        };
        let positions = points.as_chunks::<3>().0;
        if positions.len() > self.limits.max_vertices || indices.len() > self.limits.max_triangles.saturating_mul(3) {
            return Err(ModelError::Parse(format!("mesh `{name}` has more than {} points", self.limits.max_vertices)));
        }
        if self.stage.prop(prim, "primvars:skel:jointIndices").is_some() {
            warn(&mut self.stage.warnings, "skeletons are not read: characters stand as they were modelled");
        }
        let scheme = self.stage.text(prim, "subdivisionScheme");
        if scheme.is_some_and(|s| s != "none") && self.stage.numbers(prim, "normals").or(self.stage.numbers(prim, "primvars:normals")).is_none() {
            warn(&mut self.stage.warnings, "subdivision surfaces show the mesh they are made from, with smooth shading");
        }
        let faces = Faces { sizes, indices, points: positions.len() };
        let surfaces = self.face_surfaces(prim, sizes.len(), material, subsets);
        let normals = ["primvars:normals", "normals"].iter().find_map(|n| self.values(prim, n, 3, &faces));
        let mut mesh = MeshWriter::new(name, positions, faces, normals, scheme == Some("none"));
        for surface in &surfaces.list {
            let named = surface.uv.as_deref().and_then(|uv| self.values(prim, &format!("primvars:{uv}"), 2, &mesh.faces));
            let uvs = named.or_else(|| self.any_uvs(prim, &mesh.faces));
            mesh.parts.push(PartWriter { surface: surface.clone(), uvs, part: cm::Part::default() });
        }
        let holes: HashSet<usize> = self.stage.numbers(prim, "holeIndices").unwrap_or_default().iter().filter_map(|&v| index(v)).collect();
        let left_handed = self.stage.text(prim, "orientation") == Some("leftHanded");
        let left_out = mesh.write(&surfaces.of_face, &holes, left_handed, self.limits.max_face_corners);
        if left_out > 0 {
            warn(&mut self.stage.warnings, format!("mesh `{}`: {left_out} damaged faces were left out", mesh.out.name));
        }
        Ok(mesh.finish())
    }

    /// The face subsets of a mesh that have a material, with its path.
    fn subsets(&mut self, prim: &Prim) -> Vec<(Prim, String)> {
        let of_faces = |s: &Stage, p: &Prim| s.type_name(p) == "GeomSubset" && s.is_active(p) && s.text(p, "elementType").is_none_or(|t| t == "face");
        let children = self.stage.children(prim).into_iter();
        children.filter(|p| of_faces(&self.stage, p)).filter_map(|p| self.stage.binding(&p).map(|path| (p, path))).collect()
    }

    /// The surface of every face: the bound material, or the one of the subset it is in.
    fn face_surfaces(&mut self, prim: &Prim, faces: usize, material: Option<&str>, subsets: &[(Prim, String)]) -> Surfaces {
        let mut out = Surfaces { list: vec![self.surface(prim, material)], of_face: vec![0; faces] };
        for (subset, path) in subsets {
            let surface = self.surface(prim, Some(path));
            let slot = out.list.iter().position(|s| s.material == surface.material).unwrap_or(out.list.len());
            if slot == out.list.len() {
                out.list.push(surface);
            }
            for face in self.stage.numbers(subset, "indices").unwrap_or_default() {
                if let Some(of_face) = index(*face).and_then(|f| out.of_face.get_mut(f)) {
                    *of_face = slot;
                }
            }
        }
        out
    }

    /// The first texture coordinates of the prim: by their usual names, else by their type.
    fn any_uvs(&self, prim: &Prim, faces: &Faces) -> Option<Values<'a>> {
        let usual = ["primvars:st", "primvars:st0", "primvars:UVMap", "primvars:uv", "primvars:map1"];
        let typed = self.stage.properties(prim).into_iter().filter(|(n, t)| n.starts_with("primvars:") && t.starts_with("texCoord2")).map(|(n, _)| n);
        usual.into_iter().chain(typed).find_map(|n| self.values(prim, n, 2, faces))
    }

    /// The values of `name`, `width` numbers each, and how they spread over the mesh.
    fn values(&self, prim: &Prim, name: &str, width: usize, faces: &Faces) -> Option<Values<'a>> {
        let numbers = self.stage.numbers(prim, name).filter(|v| v.len() >= width)?;
        let indices = self.stage.numbers(prim, &format!("{name}:indices")).filter(|v| !v.is_empty());
        let count = indices.map_or(numbers.len() / width, <[f64]>::len);
        let spread = match self.stage.prop(prim, name).and_then(|p| p.interpolation.as_deref()) {
            Some("constant") => Spread::Whole,
            Some("uniform") => Spread::Face,
            Some("vertex" | "varying") => Spread::Point,
            Some("faceVarying") => Spread::Corner,
            // Not said: normals are then one per point, by the schema, if their number allows;
            // otherwise the one the number of values fits.
            _ if name == "normals" && count == faces.points => Spread::Point,
            _ if count == faces.indices.len() => Spread::Corner,
            _ if count == faces.points => Spread::Point,
            _ if count == faces.sizes.len() => Spread::Face,
            _ => Spread::Whole,
        };
        Some(Values { numbers, indices, spread })
    }

    /// Copies of the prototypes at every place of a point instancer.
    fn instancer(&mut self, prim: &Prim, node: usize, above: &Above) -> Result<()> {
        let prototypes: Vec<Option<Prim>> = self.stage.targets(prim, "prototypes").iter().map(|path| self.stage.prim_at(path)).collect();
        // Ids are any whole numbers, also negative ones.
        let hidden: HashSet<i64> = self.stage.numbers(prim, "invisibleIds").unwrap_or_default().iter().map(|&v| v as i64).collect();
        let ids = self.stage.numbers(prim, "ids").unwrap_or_default();
        let places = self.stage.numbers(prim, "positions").unwrap_or_default().as_chunks::<3>().0;
        let turns = self.stage.numbers(prim, "orientations").unwrap_or_default().as_chunks::<4>().0;
        let sizes = self.stage.numbers(prim, "scales").unwrap_or_default().as_chunks::<3>().0;
        for (i, which) in self.stage.numbers(prim, "protoIndices").unwrap_or_default().iter().enumerate() {
            let id = ids.get(i).map_or(i as i64, |&v| v as i64);
            let (Some(place), Some(Some(prototype))) = (places.get(i), index(*which).and_then(|w| prototypes.get(w))) else { continue };
            if hidden.contains(&id) {
                continue;
            }
            let turn = turns.get(i).map_or(Mat4::IDENTITY, |&[w, x, y, z]| quat_matrix([x, y, z, w]));
            let size = sizes.get(i).map_or(Mat4::IDENTITY, |&[x, y, z]| Mat4::scale(vec3(x, y, z)));
            let matrix = Mat4::translate(vec3(place[0], place[1], place[2])) * turn * size;
            let instance = self.node(node, Node { name: format!("Instance {}", i + 1), matrix: Some(matrix), ..Node::default() })?;
            self.visit(prototype, instance, above)?;
        }
        Ok(())
    }

    fn camera(&mut self, prim: &Prim, node: usize) {
        if self.scene.cameras.len() >= self.limits.max_extras {
            return;
        }
        // The fallbacks are the schema's: a 50 mm lens over a 20.955 × 15.2908 mm frame.
        let size = |name: &str, otherwise: f64| self.stage.number(prim, name).filter(|v| *v > 0.0).unwrap_or(otherwise);
        let (width, height, lens) = (size("horizontalAperture", 20.955), size("verticalAperture", 15.2908), size("focalLength", 50.0));
        let (znear, zfar) = match self.stage.numbers(prim, "clippingRange") {
            Some([near, far, ..]) => (*near, *far),
            _ => (1.0, 1_000_000.0),
        };
        let projection = if self.stage.text(prim, "projection") == Some("orthographic") {
            // Apertures are in tenths of a scene unit.
            cm::Projection::Orthographic { xmag: width / 20.0, ymag: height / 20.0, znear, zfar }
        } else {
            cm::Projection::Perspective { yfov: 2.0 * (height / (2.0 * lens)).atan(), aspect: Some(width / height), znear, zfar: Some(zfar) }
        };
        self.scene.cameras.push(cm::Camera { name: self.stage.name(prim), projection });
        if let Some(n) = self.nodes.get_mut(node) {
            n.camera = Some(self.scene.cameras.len() - 1);
        }
    }

    /// A light, as the point, spot or parallel light that comes closest. USD gives how bright its
    /// surface is, so what arrives from it grows with the surface's area. A matte surface sends back
    /// 1/π of that in each direction, while the model's light of 1 shows a surface in its own colour.
    fn light(&mut self, prim: &Prim, kind: &str, node: usize) {
        if self.scene.lights.len() >= self.limits.max_extras {
            return;
        }
        // Older files write the inputs without their prefix.
        let value =
            |name: &str, otherwise: f64| self.stage.number(prim, &format!("inputs:{name}")).or_else(|| self.stage.number(prim, name)).unwrap_or(otherwise);
        let color = ["inputs:color", "color"].iter().find_map(|n| self.stage.numbers(prim, n));
        let brightness = value("intensity", if kind == "DistantLight" { 50_000.0 } else { 1.0 }) * value("exposure", 0.0).exp2();
        let radius = value("radius", 0.5);
        let angle = value("angle", 0.53).to_radians();
        let (light, area) = match kind {
            // Without a size there is nothing to multiply by.
            "DistantLight" if angle == 0.0 => (cm::LightKind::Directional, 1.0),
            "DistantLight" => (cm::LightKind::Directional, 2.0 * PI * (1.0 - (angle / 2.0).cos())),
            "RectLight" => (cm::LightKind::Spot { inner: 0.0, outer: FRAC_PI_2 }, value("width", 1.0) * value("height", 1.0)),
            "DiskLight" => (cm::LightKind::Spot { inner: 0.0, outer: FRAC_PI_2 }, PI * radius * radius),
            "CylinderLight" => (cm::LightKind::Point, 2.0 * radius * value("length", 1.0)),
            _ => (cm::LightKind::Point, PI * radius * radius),
        };
        let cone = value("shaping:cone:angle", 90.0).to_radians();
        let light = if kind != "DistantLight" && cone < FRAC_PI_2 {
            cm::LightKind::Spot { inner: cone * (1.0 - value("shaping:cone:softness", 0.0).clamp(0.0, 1.0)), outer: cone }
        } else {
            light
        };
        let intensity = if value("normalize", 0.0) != 0.0 { brightness } else { brightness * area };
        let warm = value("enableColorTemperature", 0.0) != 0.0;
        let color = match color {
            Some([r, g, b, ..]) => [*r, *g, *b],
            _ => [1.0; 3],
        };
        if warm {
            warn(&mut self.stage.warnings, "the colour temperature of lights was left out");
        }
        let intensity = if intensity.is_finite() { intensity / PI } else { 0.0 };
        self.scene.lights.push(cm::Light { name: self.stage.name(prim), kind: light, color, intensity, range: None });
        if let Some(n) = self.nodes.get_mut(node) {
            n.light = Some(self.scene.lights.len() - 1);
        }
    }
}

/// A non-negative whole number as an index.
fn index(v: f64) -> Option<usize> {
    (v >= 0.0 && v.fract() == 0.0 && v <= u32::MAX as f64).then_some(v as usize)
}

struct Surfaces {
    list: Vec<Surface>,
    /// Index into `list` per face.
    of_face: Vec<usize>,
}

#[derive(Clone, Copy)]
struct Faces<'a> {
    sizes: &'a [f64],
    indices: &'a [f64],
    points: usize,
}

/// What one value of a primvar covers.
#[derive(Clone, Copy)]
enum Spread {
    Whole,
    Face,
    Point,
    Corner,
}

/// A corner of a face: the face, its place among all corners, and its point.
#[derive(Clone, Copy)]
struct At {
    face: usize,
    corner: usize,
    point: usize,
}

struct Values<'a> {
    numbers: &'a [f64],
    indices: Option<&'a [f64]>,
    spread: Spread,
}

impl Values<'_> {
    fn get<const N: usize>(&self, at: At) -> Option<[f64; N]> {
        let i = match self.spread {
            Spread::Whole => 0,
            Spread::Face => at.face,
            Spread::Point => at.point,
            Spread::Corner => at.corner,
        };
        let i = match self.indices {
            Some(indices) => index(*indices.get(i)?)?,
            None => i,
        };
        self.numbers.as_chunks::<N>().0.get(i).copied().filter(|v| v.iter().all(|x| x.is_finite()))
    }
}

/// Values of a pool, each kept once, so corners that agree share a vertex.
#[derive(Default)]
struct Pool<const N: usize>(HashMap<[u32; N], u32>);

impl<const N: usize> Pool<N> {
    fn index<T>(&mut self, v: [f32; N], pool: &mut Vec<T>, as_item: impl Fn([f32; N]) -> T) -> u32 {
        // Adding zero makes the two zeros one.
        *self.0.entry(v.map(|x| (x + 0.0).to_bits())).or_insert_with(|| {
            pool.push(as_item(v));
            pool.len() as u32 - 1
        })
    }
}

struct PartWriter<'a> {
    surface: Surface,
    uvs: Option<Values<'a>>,
    part: cm::Part,
}

struct MeshWriter<'a> {
    out: cm::Mesh,
    points: &'a [[f64; 3]],
    /// Where each point its faces use is in `out`, which holds only those: many meshes can name
    /// one long list of points.
    kept: HashMap<usize, u32>,
    faces: Faces<'a>,
    normals: Option<Values<'a>>,
    flat: bool,
    parts: Vec<PartWriter<'a>>,
    uvs: Vec<[f32; 2]>,
    uv_pool: Pool<2>,
    normal_pool: Pool<3>,
}

impl<'a> MeshWriter<'a> {
    /// `flat`: faces without normals are flat (the mesh is not a subdivision surface).
    fn new(name: String, points: &'a [[f64; 3]], faces: Faces<'a>, normals: Option<Values<'a>>, flat: bool) -> Self {
        let out = cm::Mesh { name, ..cm::Mesh::default() };
        MeshWriter {
            out,
            points,
            kept: HashMap::new(),
            faces,
            normals,
            flat,
            parts: vec![],
            uvs: vec![],
            uv_pool: Pool::default(),
            normal_pool: Pool::default(),
        }
    }

    /// Add every face to the part of its surface; how many were damaged and left out.
    fn write(&mut self, part_of: &[usize], holes: &HashSet<usize>, left_handed: bool, max_corners: usize) -> usize {
        let (mut next, mut left_out) = (0usize, 0);
        let mut corners: Vec<cm::Corner> = vec![];
        for (face, size) in self.faces.sizes.iter().enumerate() {
            let size = index(*size).unwrap_or(0);
            let first = next;
            next = next.saturating_add(size);
            if holes.contains(&face) || size < 3 {
                continue;
            }
            let part = part_of.get(face).copied().unwrap_or(0);
            corners.clear();
            if size <= max_corners {
                corners.extend((first..next).map_while(|corner| self.corner(face, corner, part)));
            }
            if corners.len() != size {
                left_out += 1;
                continue;
            }
            if left_handed {
                corners.reverse();
            }
            if let Some(p) = self.parts.get_mut(part) {
                p.part.face_sizes.push(size as u32);
                p.part.corners.extend_from_slice(&corners);
            }
        }
        left_out
    }

    fn corner(&mut self, face: usize, corner: usize, part: usize) -> Option<cm::Corner> {
        let point = index(*self.faces.indices.get(corner)?)?;
        let position = self.position(point)?;
        let at = At { face, corner, point };
        let normal = self.normals.as_ref().and_then(|n| n.get::<3>(at)).filter(|n| n.iter().any(|v| *v != 0.0));
        let normal = normal.map(|n| self.normal_pool.index(n.map(|v| v as f32), &mut self.out.normals, |v| v.map(f64::from)));
        let part = self.parts.get(part)?;
        let uv = part.uvs.as_ref().and_then(|uvs| uvs.get::<2>(at)).map(|uv| part.surface.place_uv(uv));
        let uv = uv.map(|uv| self.uv_pool.index(uv, &mut self.uvs, |v| v));
        Some(cm::Corner { position, normal: normal.unwrap_or(cm::NONE), uv: uv.unwrap_or(cm::NONE) })
    }

    /// Where `point` is in the mesh written; `None` when it is not in the file or not a place.
    fn position(&mut self, point: usize) -> Option<u32> {
        if let Some(&kept) = self.kept.get(&point) {
            return Some(kept);
        }
        let at = self.points.get(point).filter(|p| p.iter().all(|v| v.is_finite()))?;
        let kept = self.out.positions.len() as u32;
        self.out.positions.push(*at);
        self.kept.insert(point, kept);
        Some(kept)
    }

    fn finish(self) -> Option<cm::Mesh> {
        let smoothing = u32::from(!self.flat);
        let parts = self.parts.into_iter().filter(|p| !p.part.corners.is_empty());
        let parts: Vec<_> = parts.map(|p| cm::Part { material: Some(p.surface.material), smoothing, ..p.part }).collect();
        (!parts.is_empty()).then(|| cm::Mesh { parts, uv_sets: vec![self.uvs], ..self.out })
    }
}
