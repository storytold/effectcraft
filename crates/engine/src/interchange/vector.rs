//! Vector conversions behind Layer ▸ Create: Create Shapes from Vector Layer (SVG, PDF,
//! Illustrator and EPS footage → shape layer), Create Shapes from Text and Create Masks from
//! Text (glyph outlines), and vector files imported as compositions (one layer per file layer).

use effectcraft_keyframe::{Gradient, ShapePath, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemId, Layer, LayerSource, MaskMode, Project, PropGroup};
use effectcraft_svg::{Affine, Doc, Geom, GradientKind, Node, Paint};
use kurbo::{BezPath, Point};

/// Convert a kurbo path into shape path property groups.
fn shape_paths(ids: &mut Ids, path: &BezPath) -> Vec<PropGroup> {
    effectcraft_path::from_kurbo(path)
        .into_iter()
        .enumerate()
        .map(|(i, sp)| {
            let mut g = build::shape_path(ids, sp);
            g.name = format!("Path {}", i + 1);
            g
        })
        .collect()
}

/// Uniform scale factor of a transform (square root of its determinant magnitude).
fn det_scale(m: Affine) -> f64 {
    let c = m.as_coeffs();
    (c[0] * c[3] - c[1] * c[2]).abs().sqrt()
}

/// Axis-aligned scale + translation only (basic shapes stay parametric).
fn axis_aligned(m: Affine) -> Option<(f64, f64, f64, f64)> {
    let c = m.as_coeffs();
    (c[1].abs() < 1e-9 && c[2].abs() < 1e-9 && c[0] > 0.0 && c[3] > 0.0).then_some((c[0], c[3], c[4], c[5]))
}

/// Convert an SVG gradient into the engine's gradient value.
fn gradient_value(g: &effectcraft_svg::Gradient) -> Gradient {
    Gradient {
        colors: g.stops.iter().map(|(o, c)| (*o, [c[0] as f32, c[1] as f32, c[2] as f32, 1.0])).collect(),
        opacities: g.stops.iter().map(|(o, c)| (*o, c[3] as f32)).collect(),
    }
}

/// Gradient start/end points in shape-layer space (`m`: shape user space → layer space).
fn gradient_points(g: &effectcraft_svg::Gradient, m: Affine, bbox: kurbo::Rect) -> (bool, [f64; 2], [f64; 2]) {
    let unit = if g.bbox_units { Affine::new([bbox.width(), 0.0, 0.0, bbox.height(), bbox.x0, bbox.y0]) } else { Affine::IDENTITY };
    let full = m * unit * g.transform;
    let p = |x: f64, y: f64| {
        let q = full * Point::new(x, y);
        [q.x, q.y]
    };
    match g.kind {
        GradientKind::Linear { x1, y1, x2, y2 } => (false, p(x1, y1), p(x2, y2)),
        GradientKind::Radial { cx, cy, r, .. } => (true, p(cx, cy), p(cx + r, cy)),
    }
}

/// Convert one SVG shape under transform `m` into shape-layer items.
fn shape_items(ids: &mut Ids, s: &effectcraft_svg::Shape, m: Affine) -> Vec<PropGroup> {
    use kurbo::Shape as _;
    let mut items = vec![];
    // Geometry: parametric when the transform keeps rectangles/ellipses axis-aligned.
    match (&s.geom, axis_aligned(m)) {
        (Geom::Rect { x, y, w, h, rx, ry }, Some((sx, sy, tx, ty))) if (rx - ry).abs() < 1e-9 && (*rx == 0.0 || (sx - sy).abs() < 1e-9) => {
            let (w2, h2) = (w * sx, h * sy);
            let pos = [tx + (x + w / 2.0) * sx, ty + (y + h / 2.0) * sy];
            let mut g = build::shape_rect(ids, [w2, h2], pos, rx * sx);
            g.name = "Rectangle Path 1".into();
            items.push(g);
        }
        (Geom::Ellipse { cx, cy, rx, ry }, Some((sx, sy, tx, ty))) => {
            items.push(build::shape_ellipse(ids, [2.0 * rx * sx, 2.0 * ry * sy], [tx + cx * sx, ty + cy * sy]));
        }
        (g, _) => items.extend(shape_paths(ids, &(m * g.to_path()))),
    }
    let bbox = s.geom.to_path().bounding_box();
    if let Some(st) = &s.stroke {
        let width = st.width * det_scale(m);
        let paint = match &st.paint {
            Paint::Color(c) => Some(build::shape_stroke(ids, [c[0], c[1], c[2], 1.0], width)),
            Paint::Gradient(gr) => {
                let (radial, a, b) = gradient_points(gr, m, bbox);
                Some(build::shape_gradient_stroke(ids, radial, a, b, gradient_value(gr), width))
            }
            // Editable shape layers do not yet have a pattern paint operator. Keep the geometry
            // and any retained fallback as solid paint; SVG footage retains the rasterised pattern.
            Paint::Pattern(pattern) => pattern.fallback.map(|c| build::shape_stroke(ids, [c[0], c[1], c[2], c[3]], width)),
        };
        if let Some(mut g) = paint {
            set(&mut g, "opacity", Value::Scalar(st.opacity * 100.0));
            set(&mut g, "cap", Value::Enum(st.cap as u32));
            set(&mut g, "join", Value::Enum(st.join as u32));
            set(&mut g, "miter", Value::Scalar(st.miter));
            if let Some((d, off)) = &st.dash
                && let Some(dg) = g.sub_mut("dashes")
            {
                let k = det_scale(m);
                set(dg, "dash", Value::Scalar(d.first().copied().unwrap_or(0.0) * k));
                set(dg, "gap", Value::Scalar(d.get(1).or(d.first()).copied().unwrap_or(0.0) * k));
                set(dg, "offset", Value::Scalar(off * k));
            }
            items.push(g);
        }
    }
    if let Some(f) = &s.fill {
        let paint = match f {
            Paint::Color(c) => Some(build::shape_fill(ids, [c[0], c[1], c[2], 1.0])),
            Paint::Gradient(gr) => {
                let (radial, a, b) = gradient_points(gr, m, bbox);
                Some(build::shape_gradient_fill(ids, radial, a, b, gradient_value(gr)))
            }
            // Pattern artwork is preserved in rasterised SVG footage; editable shapes keep only
            // any retained fallback as solid paint.
            Paint::Pattern(pattern) => pattern.fallback.map(|c| build::shape_fill(ids, [c[0], c[1], c[2], c[3]])),
        };
        if let Some(mut g) = paint {
            set(&mut g, "opacity", Value::Scalar(s.fill_opacity * 100.0));
            set(&mut g, "rule", Value::Enum(u32::from(s.fill_rule == effectcraft_svg::FillRule::EvenOdd)));
            items.push(g);
        }
    }
    items
}

/// Set a child property's value if present.
pub(crate) fn set(g: &mut PropGroup, k: &str, v: Value) {
    if let Some(p) = g.get_mut(k) {
        p.value = v;
    }
}

/// Wrap items in a named shape group with the given opacity (0..1).
fn group(ids: &mut Ids, name: &str, items: Vec<PropGroup>, opacity: f64) -> PropGroup {
    let mut g = build::shape_group(ids, name, items);
    if let Some(p) = g.prop_mut("transform/opacity") {
        p.value = Value::Scalar(opacity * 100.0);
    }
    g
}

/// A Merge Paths item in `mode` (0 Merge, 3 Intersect).
fn merge_item(ids: &mut Ids, mode: u32) -> Option<PropGroup> {
    let mut g = build::shape_simple_op(ids, "merge")?;
    set(&mut g, "mode", Value::Enum(mode));
    Some(g)
}

/// The most clip path elements (each clip also costs [`CLIP_GROUP_COST`]) one conversion copies
/// into shapes. Every clipped shape gets its own copy of the clips around it, so a complex clip
/// shared by many shapes multiplies; past the budget the remaining shapes come in unclipped,
/// with one warning.
const MAX_CLIP_ELEMENTS: usize = 500_000;

/// What copying one clip costs besides its path elements: its shape group.
const CLIP_GROUP_COST: usize = 1;

/// What is left of [`MAX_CLIP_ELEMENTS`] for one conversion.
pub(crate) struct ClipBudget {
    left: usize,
    warned: bool,
}

impl Default for ClipBudget {
    fn default() -> Self {
        Self::new(MAX_CLIP_ELEMENTS)
    }
}

impl ClipBudget {
    fn new(left: usize) -> Self {
        Self { left, warned: false }
    }

    /// Every copied clip is a whole shape group (paths plus Merge Paths), however small: charge
    /// [`CLIP_GROUP_COST`] for each clip on top of its path elements, so an empty clip is not
    /// free and the budget also bounds the number of clip groups.
    fn take(&mut self, clips: &[BezPath]) -> bool {
        if self.warned {
            return false;
        }
        let need = clips.iter().fold(0usize, |n, c| n.saturating_add(c.elements().len().saturating_add(CLIP_GROUP_COST)));
        if need <= self.left {
            self.left -= need;
            return true;
        }
        self.warned = true;
        log::warn!("vector import: clipping paths are too large to copy into every clipped shape; the remaining shapes are not clipped");
        false
    }
}

/// A shape inside clipping groups: its geometry merged into one compound path (an inner group
/// with Merge Paths), the clip paths, and Merge Paths ▸ Intersect before its paint, so the fill
/// is exactly the clipped area. Open stroked paths stay unclipped (an intersection would close
/// them).
fn clipped_items(ids: &mut Ids, s: &effectcraft_svg::Shape, m: Affine, clips: &[BezPath], budget: &mut ClipBudget) -> Vec<PropGroup> {
    let items = shape_items(ids, s, m);
    let path = s.geom.to_path();
    let closed = path.elements().iter().any(|e| matches!(e, kurbo::PathEl::ClosePath)) || s.fill.is_some();
    if clips.is_empty() || !closed || !budget.take(clips) {
        return items;
    }
    let (geom, paint): (Vec<PropGroup>, Vec<PropGroup>) =
        items.into_iter().partition(|g| !matches!(g.match_id.as_str(), "fill" | "stroke" | "gfill" | "gstroke"));
    let mut inner = geom;
    inner.extend(merge_item(ids, 0));
    let mut out = vec![build::shape_group(ids, "Clipped Path", inner)];
    for (i, c) in clips.iter().enumerate() {
        let mut parts = shape_paths(ids, c);
        parts.extend(merge_item(ids, 0));
        out.push(build::shape_group(ids, &format!("Clip Path {}", i + 1), parts));
    }
    out.extend(merge_item(ids, 3));
    out.extend(paint);
    out
}

/// Shape layer contents for an SVG document, in document pixels (transforms are baked into the
/// geometry; group and element opacity go to the group transforms, blend modes to the groups'
/// Blend Mode). Top of the paint order first.
///
/// Clipping groups (PDF / Illustrator clipping masks): shapes inside them are intersected with
/// the clip paths through Merge Paths ▸ Intersect (see `clipped_items`). Clips enclosing the
/// whole document are layer masks instead ([`vector_clip_masks`], used by
/// [`shapes_from_vector`]). Images are skipped (Layer ▸ Create makes them footage layers, see
/// [`split_at_images`]); soft masks are not converted.
pub fn svg_contents(ids: &mut Ids, doc: &Doc) -> Vec<PropGroup> {
    svg_contents_with_budget(ids, doc, &mut ClipBudget::default())
}

fn svg_contents_with_budget(ids: &mut Ids, doc: &Doc, budget: &mut ClipBudget) -> Vec<PropGroup> {
    /// Convert nodes to property groups, applying transform `m` and clip paths.
    fn walk(ids: &mut Ids, nodes: &[Node], m: Affine, clips: &mut Vec<BezPath>, budget: &mut ClipBudget) -> Vec<PropGroup> {
        let mut out = vec![];
        for n in nodes.iter().rev() {
            match n {
                Node::Group(g) => {
                    let gm = m * g.transform;
                    let depth = clips.len();
                    if !budget.warned {
                        clips.extend(g.clip.iter().map(|(p, _)| gm * p.clone()));
                    }
                    let items = walk(ids, &g.children, gm, clips, budget);
                    clips.truncate(depth);
                    if !items.is_empty() {
                        let mut grp = group(ids, &g.name, items, g.opacity);
                        if g.blend != effectcraft_svg::BlendMode::Normal {
                            set(&mut grp, "blend", Value::Enum(blend_index(g.blend)));
                        }
                        out.push(grp);
                    }
                }
                Node::Shape(s) => {
                    let sm = m * s.transform;
                    let items = if budget.warned || clips.is_empty() { shape_items(ids, s, sm) } else { clipped_items(ids, s, sm, clips, budget) };
                    if !items.is_empty() {
                        out.push(group(ids, &s.name, items, s.opacity));
                    }
                }
                Node::Image(_) => {}
            }
        }
        out
    }
    let root = &doc.root;
    let mut clips = vec![];
    clips.extend(root.clip.iter().map(|(p, _)| root.transform * p.clone()));
    let items = walk(ids, &root.children, root.transform, &mut clips, budget);
    if (root.opacity - 1.0).abs() > 1e-9 { vec![group(ids, "svg", items, root.opacity)] } else { items }
}

/// The shape-layer Blend Mode index of an SVG / PDF blend mode.
fn blend_index(b: effectcraft_svg::BlendMode) -> u32 {
    use effectcraft_color::BlendMode as P;
    use effectcraft_svg::BlendMode as S;
    let p = match b {
        S::Normal => P::Normal,
        S::Multiply => P::Multiply,
        S::Screen => P::Screen,
        S::Overlay => P::Overlay,
        S::Darken => P::Darken,
        S::Lighten => P::Lighten,
        S::ColorDodge => P::ColorDodge,
        S::ColorBurn => P::ColorBurn,
        S::HardLight => P::HardLight,
        S::SoftLight => P::SoftLight,
        S::Difference => P::Difference,
        S::Exclusion => P::Exclusion,
        S::Hue => P::Hue,
        S::Saturation => P::Saturation,
        S::Color => P::Color,
        S::Luminosity => P::Luminosity,
    };
    P::ALL.iter().position(|x| *x == p).unwrap_or(0) as u32
}

/// Clips that enclose the whole document (on a chain of single-child groups from the root, as
/// an Illustrator artboard clip or a PDF page clip), in document pixels, and the document with
/// those clips removed: Create Shapes from Vector Layer makes them layer masks.
pub fn vector_clip_masks(doc: &Doc) -> (Vec<BezPath>, Doc) {
    let mut out = doc.clone();
    let mut masks = vec![];
    let mut m = Affine::IDENTITY;
    let mut g = &mut out.root;
    loop {
        m *= g.transform;
        for (p, _) in g.clip.drain(..) {
            masks.push(m * p);
        }
        if g.children.len() != 1 {
            break;
        }
        match &mut g.children[0] {
            Node::Group(sub) if sub.mask.is_none() && sub.blend == effectcraft_svg::BlendMode::Normal => g = sub,
            _ => break,
        }
    }
    (masks, out)
}

/// Whether text (the system clipboard's, say) is SVG markup: Edit ▸ Paste makes it a shape
/// layer (`edit.pasteSvg`).
pub fn is_svg_text(text: &str) -> bool {
    effectcraft_svg::looks_like_svg(text.as_bytes())
}

/// Whether footage is a vector file (SVG / PDF / AI / EPS).
pub fn is_vector(f: &effectcraft_project::Footage) -> bool {
    effectcraft_render::is_vector_footage(f) || f.path.to_ascii_lowercase().ends_with(".svg")
}

/// `doc` (the document of footage `f`) in the footage's layer pixels, as the renderer draws it
/// ([`effectcraft_render::vector_fit`]): a placed page of an After Effects project is scaled to
/// fill the size stored for it; other footage is unchanged.
pub fn fitted_to_footage(mut doc: Doc, f: &effectcraft_project::Footage) -> Doc {
    let (_, [sx, sy]) = effectcraft_render::vector_fit(f, [doc.width, doc.height], doc.pixel_size(), 1.0);
    if f.placed_page {
        doc.root.transform = Affine::scale_non_uniform(sx, sy) * doc.root.transform;
        (doc.width, doc.height) = (doc.width * sx, doc.height * sy);
    }
    doc
}

/// Create Shapes from Vector Layer on a placed page of an After Effects project: a hidden shape
/// layer filling the frame the footage is drawn in (its `width` × `height` raster, in the layer
/// pixels of [`fitted_to_footage`]'s document), to be the Alpha track matte of every layer made
/// from the page, so bleed, art past the artboard and the page's background stay hidden as on
/// the footage (#3099). `None` for other footage, whose shapes are converted whole as before.
///
/// A track matte is drawn at the composition's resolution, so its edge is the footage's raster
/// edge on shape and image layers alike; a mask on an image layer would be drawn at the image's
/// own resolution and blur its edge when the image is scaled up.
pub fn frame_matte(proj: &mut Project, comp: &Comp, src: &Layer, f: &effectcraft_project::Footage) -> Option<Layer> {
    if !f.placed_page || f.width == 0 || f.height == 0 {
        return None;
    }
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{0}" height="{1}"><rect width="{0}" height="{1}" fill="#ffffff"/></svg>"##,
        f.width, f.height
    );
    let doc = effectcraft_svg::parse(svg.as_bytes()).ok()?;
    let mut l = build::layer(proj, comp, &format!("{} Frame", src.name), LayerSource::Shape, (0, 0), None);
    add_doc_shapes(proj, &mut l, &doc);
    copy_transform(proj, src, &mut l);
    like_source(&mut l, src);
    // The layers it mattes carry the source's opacity already.
    if let Some(o) = l.props.prop_mut("transform/opacity") {
        o.value = Value::Scalar(100.0);
        o.keys.clear();
        o.expr = None;
    }
    l.name = comp.unique_layer_name(&format!("{} Frame", src.name));
    l.switches.video = false;
    Some(l)
}

/// The vector document of footage `f` (its file read as `bytes`; `None` for other formats): its
/// page, framed as [`effectcraft_project::Footage::placed_page`] says, restricted to its layer.
pub fn footage_doc(f: &effectcraft_project::Footage, bytes: &[u8]) -> Option<Result<Doc, String>> {
    let framing = if f.placed_page { effectcraft_pdf::Framing::Placed } else { effectcraft_pdf::Framing::Viewer };
    vector_doc(&f.path, bytes, f.layer.as_ref(), f.page, framing)
}

/// The vector document of an SVG / PDF / AI / EPS file (`None` for other formats): page
/// `page` of a PDF framed as `framing` says, restricted to one layer when `layer` names it.
pub fn vector_doc(
    path: &str,
    bytes: &[u8],
    layer: Option<&effectcraft_project::SourceLayer>,
    page: u32,
    framing: effectcraft_pdf::Framing,
) -> Option<Result<Doc, String>> {
    if path.to_ascii_lowercase().ends_with(".svg") || effectcraft_svg::looks_like_svg(bytes) {
        return Some(effectcraft_svg::parse(bytes).map_err(|e| format!("{path}: {e}")));
    }
    effectcraft_pdf::sniff(bytes)?;
    Some(
        effectcraft_pdf::parse_page_framed(bytes, page as usize, framing)
            .map(|d| match layer {
                Some(l) => effectcraft_pdf::layer_doc_with_sizes(&d, l.index as usize, l.layer_size).0,
                None => d,
            })
            .map_err(|e| format!("{path}: {e}")),
    )
}

/// Import page `page` of a PDF / Illustrator / EPS document as a composition the size of the
/// page: one footage item per file layer (optionally cropped to its artwork, continuously
/// rasterisable), top layer first. Returns (comp, folder, items).
pub fn import_vector_comp(
    proj: &mut Project,
    path: &str,
    bytes: &[u8],
    name: &str,
    page: u32,
    retain: bool,
    timing: (effectcraft_time::FrameRate, effectcraft_time::Tick),
) -> Result<(ItemId, ItemId, Vec<ItemId>), String> {
    use effectcraft_color::Label;
    use effectcraft_project::{AlphaMode, Footage, FootageKind, ItemKind, SourceLayer};
    let (rate, duration) = timing;
    let doc = effectcraft_pdf::parse_page(bytes, page as usize).map_err(|e| format!("{path}: {e}"))?;
    let codec = effectcraft_pdf::codec(path, bytes).unwrap_or("PDF");
    let (w, h) = doc.pixel_size();
    let file = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let folder = proj.add_item(&format!("{name} Layers"), Label::Yellow, None, ItemKind::Folder);
    let mut comp = Comp::new(w, h, rate, duration);
    let mut items = vec![];
    let names = effectcraft_pdf::layer_names(&doc);
    for (i, lname) in names.iter().enumerate() {
        let (size, offset) = if retain {
            let (layer, offset) = effectcraft_pdf::layer_doc_with_sizes(&doc, i, true);
            (layer.pixel_size(), offset)
        } else {
            ((w, h), [0.0, 0.0])
        };
        let f = Footage {
            path: path.to_string(),
            kind: FootageKind::Still,
            width: size.0,
            height: size.1,
            pixel_aspect: 1.0,
            frame_rate: rate,
            has_video: true,
            alpha: AlphaMode::Straight,
            loop_count: 1,
            codec: codec.into(),
            layer: Some(SourceLayer { index: i as u32, name: lname.clone(), layer_size: retain, ..Default::default() }),
            page,
            ..Default::default()
        };
        let id = proj.add_item(&format!("{lname}/{file}"), Label::Lavender, Some(folder), ItemKind::Footage(f));
        items.push(id);
        let mut l = build::layer(proj, &comp, lname, LayerSource::Footage { item: id }, size, None);
        if retain && let Some(position) = l.props.prop_mut("transform/position") {
            position.value = Value::Vec3([offset[0] + f64::from(size.0) / 2.0, offset[1] + f64::from(size.1) / 2.0, 0.0]);
        }
        l.name = comp.unique_layer_name(lname);
        comp.layers.insert(0, l);
    }
    let cid = proj.add_item(name, Label::Sandstone, None, ItemKind::Comp(std::sync::Arc::new(comp)));
    Ok((cid, folder, items))
}

/// A copy of `src`'s transform group with fresh uids.
fn copy_transform(proj: &mut Project, src: &Layer, dst: &mut Layer) {
    let Some(tr) = src.props.sub("transform") else { return };
    let mut tr = tr.clone();
    let mut n = proj.next_id;
    tr.reassign_uids(&mut n);
    proj.next_id = n + 1;
    if let Some(slot) = dst.props.children.iter_mut().find(|c| c.match_id() == "transform") {
        *slot = tr.into();
    }
}

/// Copy timing and parenting from `src` to `dst`.
fn like_source(dst: &mut Layer, src: &Layer) {
    dst.start_time = src.start_time;
    dst.in_point = src.in_point;
    dst.out_point = src.out_point;
    dst.stretch = src.stretch;
    dst.parent = src.parent;
    dst.switches.three_d = src.switches.three_d;
}

/// A raster image of a vector document (Create Shapes from Vector Layer makes it a footage
/// layer: shape layers have no images).
pub struct VectorImage {
    /// Image name.
    pub name: String,
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// Straight RGBA8.
    pub rgba: std::sync::Arc<Vec<u8>>,
    /// Image pixels → document pixels.
    pub transform: Affine,
    /// Opacity, 0..1.
    pub opacity: f64,
    /// Inside a clipping group or under a soft mask (not carried over).
    pub clipped: bool,
}

/// The document's images, bottom first, and how many soft-masked groups it has.
pub fn vector_images(doc: &Doc) -> (Vec<VectorImage>, usize) {
    /// Collect images from a group tree, counting soft-masked groups.
    fn walk(g: &effectcraft_svg::Group, m: Affine, opacity: f64, clipped: bool, out: &mut Vec<VectorImage>, masks: &mut usize) {
        let m = m * g.transform;
        let opacity = opacity * g.opacity;
        let clipped = clipped || !g.clip.is_empty() || g.mask.is_some();
        if g.mask.is_some() {
            *masks += 1;
        }
        for c in &g.children {
            match c {
                Node::Group(sub) => walk(sub, m, opacity, clipped, out, masks),
                Node::Image(im) => out.push(VectorImage {
                    name: im.name.clone(),
                    width: im.width,
                    height: im.height,
                    rgba: im.rgba.clone(),
                    transform: m * im.transform,
                    opacity: opacity * im.opacity,
                    clipped,
                }),
                Node::Shape(_) => {}
            }
        }
    }
    let (_, doc) = vector_clip_masks(doc);
    let mut out = vec![];
    let mut masks = 0;
    walk(&doc.root, Affine::IDENTITY, 1.0, false, &mut out, &mut masks);
    (out, masks)
}

/// The document split at its images (paint order): segment `k` keeps the shapes drawn between
/// image `k − 1` and image `k` (groups, clips and blend modes kept, images dropped), so shape
/// layers and image footage layers can stack in the document's order. One more segment than
/// images.
pub fn split_at_images(doc: &Doc) -> Vec<Doc> {
    /// Count the images in a group tree.
    fn count(g: &effectcraft_svg::Group) -> usize {
        g.children
            .iter()
            .map(|c| match c {
                Node::Group(s) => count(s),
                Node::Image(_) => 1,
                Node::Shape(_) => 0,
            })
            .sum()
    }
    /// `g` without its children, holding `children` instead (nothing below `g` is copied).
    fn shell(g: &effectcraft_svg::Group, children: Vec<Node>) -> effectcraft_svg::Group {
        effectcraft_svg::Group {
            name: g.name.clone(),
            transform: g.transform,
            opacity: g.opacity,
            children,
            clip: g.clip.clone(),
            blend: g.blend,
            mask: g.mask.clone(),
            isolated: g.isolated,
            knockout: g.knockout,
        }
    }
    /// One traversal for every segment: the pieces of `g` as (segment, group), by ascending
    /// segment; `seen` counts images passed. Each shape is copied once, into its own segment.
    fn split(g: &effectcraft_svg::Group, seen: &mut usize) -> Vec<(usize, effectcraft_svg::Group)> {
        let mut by: Vec<(usize, Vec<Node>)> = vec![];
        let mut put = |seg: usize, node: Node| match by.last_mut() {
            Some(last) if last.0 == seg => last.1.push(node),
            _ => by.push((seg, vec![node])),
        };
        for c in &g.children {
            match c {
                Node::Image(_) => *seen += 1,
                Node::Shape(_) => put(*seen, c.clone()),
                Node::Group(s) => {
                    for (seg, part) in split(s, seen) {
                        put(seg, Node::Group(part));
                    }
                }
            }
        }
        by.into_iter().map(|(seg, children)| (seg, shell(g, children))).collect()
    }
    let n = count(&doc.root);
    let mut roots: Vec<Option<effectcraft_svg::Group>> = vec![None; n + 1];
    for (seg, part) in split(&doc.root, &mut 0) {
        if let Some(slot) = roots.get_mut(seg) {
            *slot = Some(part);
        }
    }
    roots
        .into_iter()
        .map(|root| Doc { width: doc.width, height: doc.height, root: root.unwrap_or_else(|| shell(&doc.root, vec![])), skipped: doc.skipped.clone() })
        .collect()
}

/// A footage layer for an image of a vector document, parented to `parent` (the shape layer,
/// whose layer space is document pixels) and placed by the image's transform (anchor at its
/// top-left corner; position, rotation and scale from the matrix). Returns a note when the
/// placement has a skew, which layer transforms cannot express.
pub fn image_layer(proj: &mut Project, comp: &Comp, item: ItemId, img: &VectorImage, parent: &Layer) -> (Layer, Option<String>) {
    let mut l = build::layer(proj, comp, &img.name, LayerSource::Footage { item }, (img.width, img.height), None);
    let c = img.transform.as_coeffs();
    let theta = c[1].atan2(c[0]);
    let (sn, cs) = theta.sin_cos();
    let sx = (c[0] * c[0] + c[1] * c[1]).sqrt();
    let sy = -c[2] * sn + c[3] * cs;
    let skew = c[2] * cs + c[3] * sn;
    let set = |l: &mut Layer, path: &str, v: Value| {
        if let Some(p) = l.props.prop_mut(path) {
            p.value = v;
        }
    };
    set(&mut l, "transform/anchor", Value::Vec3([0.0, 0.0, 0.0]));
    set(&mut l, "transform/position", Value::Vec3([c[4], c[5], 0.0]));
    set(&mut l, "transform/scale", Value::Vec3([sx * 100.0, sy * 100.0, 100.0]));
    set(&mut l, "transform/rotation", Value::Scalar(theta.to_degrees()));
    set(&mut l, "transform/opacity", Value::Scalar((img.opacity * 100.0).clamp(0.0, 100.0)));
    l.start_time = parent.start_time;
    l.in_point = parent.in_point;
    l.out_point = parent.out_point;
    l.stretch = parent.stretch;
    l.parent = Some(parent.id);
    let note = (skew.abs() > 1e-3 * sy.abs().max(1e-9)).then(|| format!("{}: skewed image placed without its skew", img.name));
    (l, note)
}

/// Layer ▸ Create ▸ Create Shapes from Vector Layer: `doc` is the SVG shown by `src`. A clip
/// enclosing the whole document becomes the layer's masks (Add, then Intersect); nested clips
/// are kept with Merge Paths (see [`svg_contents`]).
pub fn shapes_from_vector(proj: &mut Project, comp: &Comp, src: &Layer, doc: &Doc) -> Layer {
    shapes_with_budget(proj, comp, src, doc, &mut ClipBudget::default())
}

/// Image-separated segments of one conversion share this allowance.
pub(crate) fn shapes_with_budget(proj: &mut Project, comp: &Comp, src: &Layer, doc: &Doc, budget: &mut ClipBudget) -> Layer {
    let mut l = build::layer(proj, comp, &format!("{} Outlines", src.name), LayerSource::Shape, (0, 0), None);
    add_doc_shapes_with_budget(proj, &mut l, doc, budget);
    copy_transform(proj, src, &mut l);
    like_source(&mut l, src);
    l.name = comp.unique_layer_name(&format!("{} Outlines", src.name));
    l
}

/// Edit ▸ Paste of SVG markup (After Effects 26.3 pastes copied vector artwork as shape layers):
/// a shape layer named `name` with the document's shapes, its Anchor Point at the centre of the
/// SVG canvas and its Position at the comp centre, so the canvas lands centred in the comp.
pub fn shapes_from_svg(proj: &mut Project, comp: &Comp, doc: &Doc, name: &str) -> Layer {
    let mut l = build::layer(proj, comp, name, LayerSource::Shape, (0, 0), None);
    add_doc_shapes(proj, &mut l, doc);
    let (w, h) = (doc.width, doc.height);
    if w.is_finite()
        && h.is_finite()
        && let Some(a) = l.props.sub_mut("transform").and_then(|t| t.get_mut("anchor"))
    {
        a.value = Value::Vec3([w / 2.0, h / 2.0, 0.0]);
    }
    l
}

/// The shapes of `doc` into shape layer `l`'s Contents; clips enclosing the whole document
/// become its masks (Add, then Intersect).
fn add_doc_shapes(proj: &mut Project, l: &mut Layer, doc: &Doc) {
    add_doc_shapes_with_budget(proj, l, doc, &mut ClipBudget::default());
}

fn add_doc_shapes_with_budget(proj: &mut Project, l: &mut Layer, doc: &Doc, budget: &mut ClipBudget) {
    let (clips, doc) = vector_clip_masks(doc);
    let mut ids = Ids(&mut proj.next_id);
    let items = svg_contents_with_budget(&mut ids, &doc, budget);
    if let Some(c) = l.props.sub_mut("contents") {
        c.children.extend(items.into_iter().map(Into::into));
    }
    let mut n = 0;
    for (k, clip) in clips.iter().enumerate() {
        for sp in effectcraft_path::from_kurbo(clip) {
            n += 1;
            let mode = if k == 0 { MaskMode::Add } else { MaskMode::Intersect };
            let mk = build::mask(&mut ids, &format!("Mask {n}"), sp, mode, [255, 255, 0]);
            if let Some(masks) = l.props.sub_mut("masks") {
                masks.children.push(mk.into());
            }
        }
    }
}

/// Layer ▸ Create ▸ Create Shapes from Text: one group per character with its outline, fill and
/// stroke (as laid out at the comp time `ctx` was made for).
pub fn shapes_from_text(proj: &mut Project, comp: &Comp, ctx_project: &Project, cid: ItemId, src: &Layer, time: effectcraft_time::Tick) -> Option<Layer> {
    let ctx = effectcraft_render::EvalCtx::new(ctx_project, cid, comp, time);
    let geom = effectcraft_render::text::text_geom(&ctx, src)?;
    let chars: Vec<char> = geom.doc.text.chars().filter(|c| !c.is_whitespace()).collect();
    let mut l = build::layer(proj, comp, &format!("{} Outlines", src.name), LayerSource::Shape, (0, 0), None);
    let mut groups = vec![];
    {
        let mut ids = Ids(&mut proj.next_id);
        for (i, g) in geom.glyphs.iter().enumerate() {
            let path = g.path();
            if path.elements().is_empty() {
                continue;
            }
            let mut items = shape_paths(&mut ids, &path);
            if g.stroke_width > 0.0 && g.stroke[3] > 0.0 {
                let c = g.stroke;
                items.push(build::shape_stroke(&mut ids, [c[0] as f64, c[1] as f64, c[2] as f64, 1.0], g.stroke_width));
            }
            if g.apply_fill {
                let c = g.fill;
                let mut f = build::shape_fill(&mut ids, [c[0] as f64, c[1] as f64, c[2] as f64, 1.0]);
                set(&mut f, "opacity", Value::Scalar(c[3] as f64 * 100.0));
                items.push(f);
            }
            let name = chars.get(i).map(|c| c.to_string()).unwrap_or_else(|| format!("Glyph {}", i + 1));
            groups.push(group(&mut ids, &name, items, 1.0));
        }
    }
    // First character on top, as in After Effects.
    if let Some(c) = l.props.sub_mut("contents") {
        c.children.extend(groups.into_iter().map(Into::into));
    }
    copy_transform(proj, src, &mut l);
    like_source(&mut l, src);
    l.name = comp.unique_layer_name(&format!("{} Outlines", src.name));
    Some(l)
}

/// Glyph outlines of a text layer in comp space (for Create Masks from Text).
pub fn text_outlines_in_comp(project: &Project, cid: ItemId, comp: &Comp, src: &Layer, time: effectcraft_time::Tick) -> Vec<ShapePath> {
    let ctx = effectcraft_render::EvalCtx::new(project, cid, comp, time);
    let Some(geom) = effectcraft_render::text::text_geom(&ctx, src) else { return vec![] };
    let (m, _) = ctx.layer_to_comp(src);
    let mut out = vec![];
    for g in &geom.glyphs {
        let p = g.path();
        let p = effectcraft_path::transform(std::slice::from_ref(&p), &m).remove(0);
        out.extend(effectcraft_path::from_kurbo(&p));
    }
    out
}

/// A comp-sized white solid with one mask per glyph contour (Difference, so counters stay open).
pub fn masks_layer(proj: &mut Project, comp: &Comp, name: &str, outlines: Vec<ShapePath>, solid: ItemId) -> Layer {
    let mut l = build::layer(proj, comp, name, LayerSource::Solid { item: solid }, (comp.width, comp.height), None);
    let mut ids = Ids(&mut proj.next_id);
    if let Some(masks) = l.props.sub_mut("masks") {
        for (i, sp) in outlines.into_iter().enumerate() {
            masks.children.push(build::mask(&mut ids, &format!("Mask {}", i + 1), sp, MaskMode::Difference, [255, 255, 0]).into());
        }
    }
    l
}

#[cfg(test)]
mod tests {
    #[test]
    fn clip_copies_stop_when_the_budget_is_spent() {
        let mut clip = BezPath::new();
        clip.move_to((0.0, 0.0));
        clip.line_to((1.0, 0.0));
        clip.line_to((1.0, 1.0));
        clip.close_path();
        let clips = [clip];
        let mut budget = ClipBudget::new(10);
        let spent = (0..10).take_while(|_| budget.take(&clips)).count();
        assert_eq!(spent, 2, "four elements and one group per copy: two fit in ten");
        assert!(!budget.take(&clips), "and nothing more is copied");
        assert!(budget.warned);
        assert!(!budget.take(&[]), "a smaller request cannot resume clipping");
        let mut exact = ClipBudget::new(5);
        assert!(exact.take(&clips));
        assert!(!exact.warned);
        assert!(!exact.take(&clips));
    }

    use super::*;
    use effectcraft_svg::{Geom, Group, Image, Shape};

    fn shape(name: &str) -> Node {
        let geom = Geom::Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0, rx: 0.0, ry: 0.0 };
        Node::Shape(Shape {
            name: name.into(),
            geom,
            transform: Affine::IDENTITY,
            fill: None,
            fill_opacity: 1.0,
            fill_rule: effectcraft_svg::FillRule::NonZero,
            stroke: None,
            opacity: 1.0,
        })
    }

    #[test]
    fn an_empty_clip_spends_one_unit_per_shape() {
        let mut root = Group::new("root");
        root.clip.push((BezPath::new(), effectcraft_svg::FillRule::NonZero));
        root.children = vec![shape("a"), shape("b")];
        let doc = Doc { width: 10.0, height: 10.0, root, skipped: vec![] };
        let mut next_id = 1;
        let items = svg_contents_with_budget(&mut Ids(&mut next_id), &doc, &mut ClipBudget::new(1));
        let clips: Vec<_> = items.iter().map(|g| g.sub("contents").unwrap().groups().filter(|child| child.name == "Clip Path 1").count()).collect();
        assert_eq!(clips, [1, 0]);
    }

    #[test]
    fn many_shapes_under_empty_clips_stay_within_the_budget() {
        const CLIPS: usize = 3;
        const SHAPES: usize = 20;
        const BUDGET: usize = 10;
        let mut root = Group::new("root");
        root.children = vec![shape("top")];
        let mut inner = Group::new("clips");
        inner.children = (0..SHAPES).map(|i| shape(&format!("s{i}"))).collect();
        for _ in 0..CLIPS {
            let mut g = Group::new("clip");
            g.clip.push((BezPath::new(), effectcraft_svg::FillRule::NonZero));
            g.children = std::mem::take(&mut inner.children);
            inner = g;
        }
        root.children.push(Node::Group(inner));
        let doc = Doc { width: 10.0, height: 10.0, root, skipped: vec![] };
        let mut next_id = 1;
        let items = svg_contents_with_budget(&mut Ids(&mut next_id), &doc, &mut ClipBudget::new(BUDGET));
        fn count(g: &PropGroup) -> usize {
            usize::from(g.name.starts_with("Clip Path")) + g.groups().map(count).sum::<usize>()
        }
        let groups: usize = items.iter().map(count).sum();
        assert!(groups <= BUDGET / CLIP_GROUP_COST, "clip groups are bounded by the budget");
        assert!(groups < SHAPES * CLIPS, "not every shape carries every clip");
        assert!(groups > 0, "shapes within the budget are still clipped");
    }

    fn image() -> Node {
        Node::Image(Image { name: "i".into(), transform: Affine::IDENTITY, width: 1, height: 1, rgba: std::sync::Arc::new(vec![0; 4]), opacity: 1.0 })
    }
    fn group(name: &str, children: Vec<Node>) -> Node {
        let mut g = Group::new(name);
        g.children = children;
        Node::Group(g)
    }
    fn names(g: &Group, out: &mut Vec<String>) {
        for c in &g.children {
            match c {
                Node::Shape(s) => out.push(s.name.clone()),
                Node::Group(s) => {
                    out.push(format!("<{}", s.name));
                    names(s, out);
                    out.push(format!("{}>", s.name));
                }
                Node::Image(_) => out.push("IMG".into()),
            }
        }
    }

    /// Segment `k` keeps the shapes between image `k - 1` and `k`, with the groups that hold them.
    #[test]
    fn split_keeps_each_segments_shapes_and_their_groups() {
        let mut root = Group::new("root");
        root.children = vec![
            shape("a"),
            image(),
            group("g1", vec![shape("b"), image(), shape("c"), group("g2", vec![shape("d"), image(), shape("e")])]),
            image(),
            group("empty", vec![image()]),
            shape("f"),
        ];
        let doc = Doc { width: 10.0, height: 10.0, root, skipped: vec![] };
        let segs = split_at_images(&doc);
        assert_eq!(segs.len(), 6);
        let got: Vec<Vec<String>> = segs
            .iter()
            .map(|d| {
                let mut v = vec![];
                names(&d.root, &mut v);
                v
            })
            .collect();
        let want: Vec<Vec<&str>> =
            vec![vec!["a"], vec!["<g1", "b", "g1>"], vec!["<g1", "c", "<g2", "d", "g2>", "g1>"], vec!["<g1", "<g2", "e", "g2>", "g1>"], vec![], vec!["f"]];
        assert_eq!(got, want);
        assert!(segs.iter().all(|d| d.root.name == "root" && d.width == 10.0));
    }

    #[test]
    fn svg_contents_preserves_viewbox_cascade_units_transforms_and_gradients() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40" viewBox="10 10 40 20">
            <style>
                .box { fill: #ff0000; }
                #hole { fill: #00ff00; fill-rule: evenodd; }
            </style>
            <defs>
                <linearGradient id="g" x1="0%" y1="0%" x2="100%" y2="0%">
                    <stop offset="0" stop-color="#ff0000"/>
                    <stop offset="1" stop-color="#0000ff"/>
                </linearGradient>
            </defs>
            <g id="layer" opacity="0.5" transform="translate(10, 10)" font-size="10">
                <rect id="rect-a" class="box" x="0" y="0" width="1em" height="1em"/>
                <path id="hole" d="M12 0 H20 V8 H12 Z M14 2 V6 H18 V2 Z"/>
                <rect id="grad" x="22" y="0" width="8" height="8" fill="url(#g)"/>
                <rect id="fallback" x="32" y="0" width="4" height="4" fill="url(#missing) #0000ff"/>
            </g>
        </svg>"##;
        let doc = effectcraft_svg::parse(svg).unwrap();
        let mut next_id = 1u64;
        let mut ids = Ids(&mut next_id);
        let items = svg_contents(&mut ids, &doc);
        assert_eq!(items.len(), 1);
        let layer = &items[0];
        assert_eq!(layer.name, "layer");
        assert!((layer.prop("transform/opacity").unwrap().value.as_f64() - 50.0).abs() < 1e-9);

        // Paint order is reversed (top of paint order first).
        let children: Vec<_> = layer.sub("contents").unwrap().groups().collect();
        let names: Vec<_> = children.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, vec!["fallback", "grad", "hole", "rect-a"]);

        // rect-a: viewBox (10, 10, 40, 20) -> (80, 40) scales by 2x; translate(10, 10) lands at (0, 0) in comp space,
        // and 1em = 10 -> 20x20 rect centered at (10, 10).
        let rect_a: Vec<_> = children[3].sub("contents").unwrap().groups().collect();
        assert_eq!(rect_a[0].get("size").unwrap().value.as_vec2(), [20.0, 20.0]);
        assert_eq!(rect_a[0].get("position").unwrap().value.as_vec2(), [10.0, 10.0]);
        assert_eq!(rect_a[1].get("color").unwrap().value, Value::Color([1.0, 0.0, 0.0, 1.0]));

        // hole: EvenOdd fill rule preserved.
        let hole: Vec<_> = children[2].sub("contents").unwrap().groups().collect();
        let hole_fill = hole.iter().find(|g| g.match_id == "fill").unwrap();
        assert_eq!(hole_fill.get("rule").unwrap().value, Value::Enum(1));

        // grad: gradient fill mapped with both stops.
        let grad: Vec<_> = children[1].sub("contents").unwrap().groups().collect();
        assert!(grad.iter().any(|g| g.match_id == "gfill"));

        // fallback: missing paint server keeps fallback solid color.
        let fb: Vec<_> = children[0].sub("contents").unwrap().groups().collect();
        let fb_fill = fb.iter().find(|g| g.match_id == "fill").unwrap();
        assert_eq!(fb_fill.get("color").unwrap().value, Value::Color([0.0, 0.0, 1.0, 1.0]));
    }
}
