//! Layered and vector stills: Photoshop documents (`effectcraft-psd`: the merged image, or one
//! layer for footage imported as a composition) and vector files rasterised at any scale: SVG
//! (`effectcraft-svg`), PDF / Illustrator / EPS and the PDF a VectorCraft document carries
//! (`effectcraft-pdf`; one layer of the file for footage imported as a composition).

use effectcraft_project::{AlphaMode, Footage};
use effectcraft_raster::Image;

use crate::convert::{AlphaOp, straight_to_image};
use crate::{MediaError, Result};

fn is_svg(path: &str, bytes: &[u8]) -> bool {
    path.to_ascii_lowercase().ends_with(".svg") || effectcraft_svg::looks_like_svg(bytes)
}

/// The vector document of an SVG / PDF / AI / EPS file (`None` for other formats): page
/// `page` of a PDF framed as `framing` says, restricted to the footage's layer when it names one.
pub fn vector_doc(
    path: &str,
    bytes: &[u8],
    layer: Option<&effectcraft_project::SourceLayer>,
    page: u32,
    framing: effectcraft_pdf::Framing,
) -> Option<std::result::Result<effectcraft_svg::Doc, String>> {
    if is_svg(path, bytes) {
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

fn is_pdf_like(path: &str, bytes: &[u8]) -> bool {
    let ext = std::path::Path::new(path).extension().and_then(std::ffi::OsStr::to_str).unwrap_or("").to_ascii_lowercase();
    effectcraft_pdf::sniff(bytes).is_some() && (effectcraft_pdf::EXTENSIONS.contains(&ext.as_str()) || bytes.starts_with(b"%PDF"))
}

/// Whether `bytes` (the first 64 KiB suffice) are a Photoshop or vector file [`probe`] handles.
#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
pub(crate) fn sniff(path: &str, bytes: &[u8]) -> bool {
    effectcraft_psd::is_psd(bytes) || crate::pcraft::sniff(path, bytes) || is_svg(path, bytes) || is_pdf_like(path, bytes)
}

/// Footage for a Photoshop or vector file (`None` for other formats).
pub(crate) fn probe(path: &str, bytes: &[u8]) -> Result<Option<Footage>> {
    if crate::pcraft::sniff(path, bytes) {
        return crate::pcraft::probe(path, bytes).map(Some);
    }
    if effectcraft_psd::is_psd(bytes) {
        let psd = effectcraft_psd::Psd::parse(bytes.to_vec()).map_err(|e| MediaError::Decode(format!("{path}: {e}")))?;
        let mut f = crate::probe::still_footage(path, psd.width, psd.height, image::ImageFormat::Png, true);
        f.codec = if psd.psb { "PSB".into() } else { "PSD".into() };
        f.alpha = if psd.merged_alpha || !psd.layers.is_empty() { AlphaMode::Straight } else { AlphaMode::Ignore };
        return Ok(Some(f));
    }
    if is_svg(path, bytes) {
        let doc = effectcraft_svg::parse(bytes).map_err(|e| MediaError::Decode(format!("{path}: {e}")))?;
        let (w, h) = doc.pixel_size();
        let mut f = crate::probe::still_footage(path, w, h, image::ImageFormat::Png, true);
        f.codec = "SVG".into();
        f.alpha = AlphaMode::Straight;
        return Ok(Some(f));
    }
    if is_pdf_like(path, bytes) {
        let doc = effectcraft_pdf::parse(bytes).map_err(|e| MediaError::Decode(format!("{path}: {e}")))?;
        let (w, h) = doc.pixel_size();
        let mut f = crate::probe::still_footage(path, w, h, image::ImageFormat::Png, true);
        f.codec = effectcraft_pdf::codec(path, bytes).unwrap_or("PDF").into();
        f.alpha = AlphaMode::Straight;
        return Ok(Some(f));
    }
    Ok(None)
}

/// The record of `psd` (the file at `path`) that `footage`'s layer `l` is; `note` says when only
/// its place in the file is left to tell.
fn psd_record(path: &str, psd: &effectcraft_psd::Psd, l: &effectcraft_project::SourceLayer, note: &mut Option<String>) -> usize {
    let found = match &l.embedded {
        Some(uuid) => psd.find_placed_layer(l.index as usize, &l.name, uuid),
        None => psd.find_layer(l.index as usize, &l.name),
    };
    if let Some(named) = found.unclear {
        let file = std::path::Path::new(path).file_name().map_or(path.into(), |n| n.to_string_lossy());
        let named = if named == 0 { "no layer".to_string() } else { format!("{named} layers") };
        *note = Some(format!("{file} has {named} named \"{}\", so this footage goes by the layer's old place in the file and may show another layer", l.name));
    }
    found.index
}

/// Decode a PSD or SVG still (`None` for other formats). `note` gets what to know about a
/// picture that may not be the one asked for ([`effectcraft_render::FootageSource::notice`]).
pub(crate) fn decode(path: &str, bytes: &[u8], footage: &Footage, op: AlphaOp, note: &mut Option<String>) -> Result<Option<Image>> {
    if crate::pcraft::sniff(path, bytes) {
        return crate::pcraft::decode(path, bytes, footage, op).map(Some);
    }
    if effectcraft_psd::is_psd(bytes) {
        let psd = effectcraft_psd::Psd::parse(bytes.to_vec()).map_err(|e| MediaError::Decode(format!("{path}: {e}")))?;
        // A smart object's embedded file: an embedded document's merged image, or an image.
        if let Some(l) = footage.layer.as_ref()
            && let Some(uuid) = l.embedded.as_deref()
        {
            let data = psd.linked_data(uuid).ok_or_else(|| MediaError::Decode(format!("{path}: no embedded file {uuid}")))?;
            let px = if effectcraft_psd::is_psd(data) {
                let inner = effectcraft_psd::Psd::parse(data.to_vec()).map_err(|e| MediaError::Decode(format!("{path} (smart object): {e}")))?;
                inner.composite().map_err(|e| MediaError::Decode(format!("{path} (smart object): {e}")))?
            } else {
                let img = crate::probe::load_oriented(data, None).map_err(|e| MediaError::Decode(format!("{path} (smart object): {e}")))?;
                let rgba = img.to_rgba32f();
                effectcraft_psd::Pixels { width: rgba.width(), height: rgba.height(), data: rgba.pixels().map(|p| p.0).collect() }
            };
            // A perspective quad or a warp: baked as placed.
            if l.placed
                && let Some(so) = psd.layers.get(psd_record(path, &psd, l, note)).and_then(|pl| pl.smart_object.as_ref()).filter(|so| so.uuid == uuid)
            {
                let bb = so.placed_bounds(px.width as f64, px.height as f64);
                let k = footage.width as f64 / (bb[2] - bb[0]).max(1e-9);
                if let Some((baked, _)) = effectcraft_psd::placed::render_placed(so, &px, k, Some((footage.width, footage.height))) {
                    return Ok(Some(straight_to_image(baked.width, baked.height, &baked.data, op)));
                }
            }
            return Ok(Some(straight_to_image(px.width, px.height, &px.data, op)));
        }
        let px = match &footage.layer {
            Some(l) => psd.layer_pixels(psd_record(path, &psd, l, note), !l.layer_size),
            None => psd.composite(),
        }
        .map_err(|e| MediaError::Decode(format!("{path}: {e}")))?;
        return Ok(Some(straight_to_image(px.width, px.height, &px.data, op)));
    }
    if is_svg(path, bytes) || is_pdf_like(path, bytes) {
        let doc = footage_doc(path, bytes, footage).unwrap_or(Err(String::new())).map_err(MediaError::Decode)?;
        let ((w, h), to_image) = fit(&doc, footage, 1.0);
        // A declared size up to 30000² would be a 14 GB allocation that aborts the app (#2136):
        // past what Continuously Rasterize can draw, the footage reports an error instead.
        if u64::from(w) * u64::from(h) > u64::from(MAX_VECTOR_SIDE) * u64::from(MAX_VECTOR_SIDE) {
            return Err(MediaError::Decode(format!("{path}: {w}×{h} pixels is larger than vector footage can be drawn ({MAX_VECTOR_SIDE}×{MAX_VECTOR_SIDE})")));
        }
        let img = effectcraft_svg::try_rasterize_with(&doc, w, h, to_image).map_err(|e| MediaError::Decode(format!("{path}: {e}")))?;
        // The rasteriser produces premultiplied pixels already.
        let _ = op;
        return Ok(Some(img));
    }
    Ok(None)
}

/// The largest side vector footage is drawn at, decoded or continuously rasterised.
const MAX_VECTOR_SIDE: u32 = 16384;

/// A failed continuous document parse still permits the renderer to try
/// ordinary decoding. A drawing limit applies to the scale tried.
#[derive(Debug, thiserror::Error)]
pub(crate) enum VectorProblem {
    #[error("{0}")]
    Diagnostic(String),
    #[error("{0}")]
    Refusal(String),
    #[error("{0}")]
    DrawingLimit(String, f64),
}

/// The vector footage `footage` (of the file `path` with these `bytes`) rasterised at `scale` ×
/// its size as [`effectcraft_render::vector_fit`] draws it (Continuously Rasterize).
///
/// `None` for other formats. Report a refused page or render budget to the caller so
/// the affected footage item can explain why it could not be drawn.
pub(crate) fn rasterize_vector(path: &str, bytes: &[u8], footage: &Footage, scale: f64) -> Option<std::result::Result<Image, VectorProblem>> {
    let doc = match footage_doc(path, bytes, footage)? {
        Ok(doc) => doc,
        Err(reason) => return Some(Err(VectorProblem::Diagnostic(MediaError::Decode(reason).to_string()))),
    };
    let ((sw, sh), to_image) = fit(&doc, footage, scale);
    let drawn = effectcraft_svg::try_rasterize_with(&doc, sw.clamp(1, MAX_VECTOR_SIDE), sh.clamp(1, MAX_VECTOR_SIDE), to_image);
    Some(drawn.map_err(|e| VectorProblem::DrawingLimit(MediaError::Decode(format!("{path}: {e}")).to_string(), scale)))
}

/// The page framing of vector footage: as After Effects places it for footage from an After
/// Effects project ([`Footage::placed_page`]), as a PDF viewer shows it otherwise.
fn framing(footage: &Footage) -> effectcraft_pdf::Framing {
    if footage.placed_page { effectcraft_pdf::Framing::Placed } else { effectcraft_pdf::Framing::Viewer }
}

/// [`vector_doc`] of `footage`'s page, layer and framing.
fn footage_doc(path: &str, bytes: &[u8], footage: &Footage) -> Option<std::result::Result<effectcraft_svg::Doc, String>> {
    vector_doc(path, bytes, footage.layer.as_ref(), footage.page, framing(footage))
}

/// The image size and document → image mapping of `doc` drawn for `footage` at `scale`.
fn fit(doc: &effectcraft_svg::Doc, footage: &Footage, scale: f64) -> ((u32, u32), effectcraft_svg::Affine) {
    let (size, [sx, sy]) = effectcraft_render::vector_fit(footage, [doc.width, doc.height], doc.pixel_size(), scale);
    (size, effectcraft_svg::Affine::scale_non_uniform(sx, sy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_render::RenderRead;

    /// #2136: an SVG that declares 30000×30000 asked for a 14 GB image and aborted the app; it
    /// is now an error, and a drawable size still decodes.
    #[test]
    fn vector_footage_past_the_drawable_size_is_an_error_not_an_abort() {
        let huge = br#"<svg xmlns="http://www.w3.org/2000/svg" width="30000" height="30000"/>"#;
        let footage = probe("huge.svg", huge).unwrap().unwrap();
        let e =
            decode("huge.svg", huge, &footage, AlphaOp::new(footage.alpha, footage.premul_color), &mut None).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(e.contains("30000×30000"), "{e}");
        let small = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20"/></svg>"#;
        let footage = probe("small.svg", small).unwrap().unwrap();
        let img = decode("small.svg", small, &footage, AlphaOp::new(footage.alpha, footage.premul_color), &mut None).unwrap().unwrap();
        assert_eq!((img.width, img.height), (40, 20));
    }

    /// Continuously Rasterize reports a layer scaled past the render budget as an error instead of
    /// returning a partial or empty image, and still draws the same layer at an ordinary scale.
    #[test]
    fn rasterizing_vector_footage_past_the_budget_is_reported() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><rect width="100" height="100"/></svg>"#;
        let footage = probe("scaled.svg", svg).unwrap().unwrap();
        let ok = rasterize_vector("scaled.svg", svg, &footage, 1.0).unwrap().unwrap();
        assert_eq!((ok.width, ok.height), (100, 100));
        let e = rasterize_vector("scaled.svg", svg, &footage, 1000.0).unwrap().err().map(|e| e.to_string()).unwrap_or_default();
        assert!(e.contains("scaled.svg"), "{e}");

        use effectcraft_render::FootageSource;
        let pool = crate::MediaPool::new();
        pool.add_bytes("scaled.svg", svg.as_slice().into());
        let id = effectcraft_project::ItemId(1);
        assert!(pool.vector_frame(id, &footage, 1000.0).is_none());
        assert!(pool.frame_at(&footage, effectcraft_time::Tick::ZERO).is_ok());
        assert!(pool.problem(&footage).is_some(), "ordinary fallback does not retry the failed rasterization");
        assert_eq!(pool.render_problem(&footage, RenderRead::Ordinary), None);
        let draw = |scale| pool.render_problem(&footage, RenderRead::Continuous { scale, fallback_failed: false });
        assert_eq!(draw(Some(1000.0)), pool.problem(&footage));
        assert_eq!(draw(Some(1.0)), None);
        assert_eq!(draw(None), None);
        assert!(pool.vector_frame(id, &footage, 1.0).is_some());
        assert_eq!(pool.problem(&footage), None);
    }

    /// Items made of one layer of a PSD file keep showing it when the file is saved with its
    /// layers in another order, also beside an item that has the index theirs had.
    #[test]
    fn a_psd_layer_item_keeps_its_layer_when_the_file_is_reordered() {
        use effectcraft_psd::Rect;
        use effectcraft_psd::write::{WDoc, WLayer, write};
        let layer = |name: &str, rgba| WLayer::solid(name, Rect::new(0, 0, 8, 8), rgba);
        let (red, blue) = (layer("Red", [1.0, 0.0, 0.0, 1.0]), layer("Blue", [0.0, 0.0, 1.0, 1.0]));
        let mut doc = WDoc::new(8, 8);
        doc.layers = vec![red.clone(), blue.clone()];
        let bytes = write(&doc);
        let path = "layers.psd";
        let item = |index, name: &str| {
            let layer = effectcraft_project::SourceLayer { index, name: name.into(), ..Default::default() };
            Footage { layer: Some(layer), ..probe(path, &bytes).unwrap().unwrap() }
        };
        let pool = crate::MediaPool::new();
        let pixel = |f: &Footage| pool.frame_at(f, effectcraft_time::Tick::ZERO).unwrap().get(4, 4);
        pool.add_bytes(path, bytes.clone().into());
        assert!(is_red(pixel(&item(0, "Red"))) && is_blue(pixel(&item(1, "Blue"))));

        doc.layers = vec![blue, red];
        pool.add_bytes(path, write(&doc).into());
        assert!(is_red(pixel(&item(0, "Red"))), "the layer moved");
        assert!(is_blue(pixel(&item(0, "Blue"))), "an item made since, with the index the first one has");
        assert!(is_blue(pixel(&item(1, "Blue"))));
    }

    /// The picture of a placed smart object is found by the file it shows, and so is its shape:
    /// here the layer was renamed, and another one has its old name and place.
    #[test]
    fn a_placed_smart_object_keeps_its_shape_when_another_one_gets_its_name() {
        use effectcraft_psd::Rect;
        use effectcraft_psd::write::{WDoc, WLayer, smart_object_block, write};
        use effectcraft_render::FootageSource;
        let solid = |name: &str, rgba| WLayer::solid(name, Rect::new(0, 0, 20, 10), rgba);
        let file = |rgba| {
            let mut doc = WDoc::new(20, 10);
            doc.layers = vec![solid("Fill", rgba)];
            write(&doc)
        };
        let object = |name: &str, uuid: &str, quad| solid(name, [0.5; 4]).with_block(smart_object_block(uuid, quad, [20.0, 10.0]));
        let narrow_right = [[0.0, 0.0], [20.0, 4.0], [20.0, 6.0], [0.0, 10.0]];
        let narrow_left = [[0.0, 4.0], [20.0, 0.0], [20.0, 10.0], [0.0, 6.0]];
        let mut doc = WDoc::new(20, 10);
        doc.layers = vec![object("Logo", "red", narrow_right)];
        doc.linked = [("red", [1.0, 0.0, 0.0, 1.0]), ("blue", [0.0, 0.0, 1.0, 1.0])].map(|(id, rgba)| (id.into(), "a.psd".into(), *b"8BPS", file(rgba))).into();
        let (path, bytes) = ("layers.psd", write(&doc));
        let item = |uuid: &str| {
            let layer =
                effectcraft_project::SourceLayer { name: "Logo".into(), layer_size: true, embedded: Some(uuid.into()), placed: true, ..Default::default() };
            Footage { layer: Some(layer), ..probe(path, &bytes).unwrap().unwrap() }
        };
        let pool = crate::MediaPool::new();
        // In the corners at the top: left, then right.
        let corners = |uuid| {
            let picture = pool.frame_at(&item(uuid), effectcraft_time::Tick::ZERO).unwrap();
            [picture.get(1, 1), picture.get(18, 1)]
        };
        pool.add_bytes(path, bytes.clone().into());
        let before = corners("red");
        assert!(is_red(before[0]) && before[1][3] == 0.0, "{before:?}");

        doc.layers = vec![object("Logo", "blue", narrow_left), object("Old logo", "red", narrow_right)];
        pool.add_bytes(path, write(&doc).into());
        assert_eq!(corners("red"), before);
        let other = corners("blue");
        assert!(is_blue(other[1]) && other[0][3] == 0.0, "an item made since, with the same name and index: {other:?}");

        // Two layers place the file now, under other names: it isn't given the shape of a third one.
        doc.layers = vec![object("Logo", "blue", narrow_left), object("Left", "red", narrow_right), object("Right", "red", narrow_left)];
        pool.add_bytes(path, write(&doc).into());
        assert!(corners("red").into_iter().all(is_red));
        assert_eq!(corners("blue"), other);
        assert!(pool.notice(&item("red")).is_some() && pool.notice(&item("blue")).is_none());
    }

    /// From the disk cache of another session it would be shown without the notice.
    #[test]
    fn a_picture_that_may_be_of_another_layer_is_not_kept_for_another_session() {
        use effectcraft_psd::write::{WDoc, WLayer, write};
        use effectcraft_render::{FootageSource, reads::ReadLog};
        let mut doc = WDoc::new(8, 8);
        doc.layers = vec![WLayer::solid("Red", effectcraft_psd::Rect::new(0, 0, 8, 8), [1.0, 0.0, 0.0, 1.0])];
        let (path, bytes) = ("layers.psd", write(&doc));
        let pool = crate::MediaPool::new();
        pool.add_bytes(path, bytes.clone().into());
        let can_be_kept = |name: &str| {
            let layer = effectcraft_project::SourceLayer { name: name.into(), ..Default::default() };
            let item = Footage { layer: Some(layer), ..probe(path, &bytes).unwrap().unwrap() };
            let log = ReadLog::new();
            pool.recording(&log, &mut || assert!(pool.frame_at(&item, effectcraft_time::Tick::ZERO).is_ok()));
            log.into_files().is_complete()
        };
        assert!(can_be_kept("Red"));
        assert!(!can_be_kept("Gone"));
        assert!(!can_be_kept("Gone"), "from memory, too");
    }

    /// A 200 × 100 pt page: red left half, blue right half.
    fn halves_pdf() -> Vec<u8> {
        effectcraft_pdf::write::pdf(
            &[
                (1, "<< /Type /Catalog /Pages 2 0 R >>".into(), None),
                (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(), None),
                (3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>".into(), None),
                (4, "<< >>".into(), Some(b"1 0 0 rg 0 0 100 100 re f 0 0 1 rg 100 0 100 100 re f".to_vec())),
            ],
            1,
        )
    }

    #[test]
    fn a_readable_pdf_page_cannot_clear_another_pages_decode_error() {
        use effectcraft_project::ItemId;
        use effectcraft_render::FootageSource;
        use effectcraft_time::Tick;

        let path = "damaged.pdf";
        let bytes = effectcraft_pdf::write::pdf(
            &[
                (1, "<< /Type /Catalog /Pages 2 0 R >>".into(), None),
                (2, "<< /Type /Pages /Kids [3 0 R 5 0 R 3 0 R] /Count 3 >>".into(), None),
                (3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 20 10] >>".into(), None),
                (5, "<< /Type /Pages /Parent 2 0 R /Count 1 >>".into(), None),
            ],
            1,
        );
        let first = probe(path, &bytes).unwrap().unwrap();
        // The third entry used to be selectable because the broken branch
        // before it was incorrectly counted as one blank page.
        let later = Footage { page: 2, ..first.clone() };
        let pool = crate::MediaPool::new();
        pool.add_bytes(path, bytes.into());
        assert!(pool.frame_at(&later, Tick::ZERO).is_err());
        let reason = pool.problem(&later).expect("the saved page cannot be decoded");
        assert!(reason.contains("page 3"), "{reason}");
        assert_eq!(pool.problem(&first), None);
        assert!(pool.vector_frame(ItemId(1), &first, 1.0).is_some());
        assert_eq!(pool.problem(&later), Some(reason));
        assert_eq!(pool.problem(&Footage { placed_page: true, ..later.clone() }), None);
        pool.forget(path);
        assert_eq!(pool.problem(&later), None);
        assert!(pool.vector_frame(ItemId(2), &later, 1.0).is_none());
        assert!(pool.problem(&later).is_some());
        assert_eq!(pool.render_problem(&later, RenderRead::Continuous { scale: None, fallback_failed: true }), pool.problem(&later));
        assert_eq!(
            pool.render_problem(&later, RenderRead::Continuous { scale: None, fallback_failed: false }),
            None,
            "a document error still permits the ordinary fallback"
        );
        assert!(pool.frame_at(&first, Tick::ZERO).is_ok());
        assert_eq!(pool.problem(&first), None);
        assert!(pool.problem(&later).is_some());
        pool.add_bytes(path, halves_pdf().into());
        assert_eq!(pool.problem(&later), None);
    }

    /// An opaque red pixel.
    fn is_red(p: [f32; 4]) -> bool {
        p[3] > 0.99 && p[0] > 0.9 && p[2] < 0.1
    }

    /// An opaque blue pixel.
    fn is_blue(p: [f32; 4]) -> bool {
        p[3] > 0.99 && p[2] > 0.9 && p[0] < 0.1
    }

    /// #3099: an After Effects project keeps the size After Effects measured for a placed .ai or
    /// PDF, which can differ from this reader's page size. A placed page fills that size (the
    /// layer's anchor and masks are measured against it), decoded and continuously rasterised;
    /// other footage is drawn at the page's own size as before, whatever size it says.
    #[test]
    fn placed_vector_footage_fills_the_footage_size() {
        let pdf = halves_pdf();
        let mut footage = probe("art.ai", &pdf).unwrap().unwrap();
        assert_eq!((footage.width, footage.height), (200, 100));
        assert!(!footage.placed_page);
        let op = AlphaOp::new(footage.alpha, footage.premul_color);
        let own = decode("art.ai", &pdf, &footage, op, &mut None).unwrap().unwrap();
        assert_eq!((own.width, own.height), (200, 100));
        assert!(is_red(own.get(50, 50)) && is_blue(own.get(150, 50)));

        (footage.width, footage.height) = (100, 80);
        let unplaced = decode("art.ai", &pdf, &footage, op, &mut None).unwrap().unwrap();
        assert!(unplaced == own, "not placed: drawn as before");
        assert_eq!(rasterize_vector("art.ai", &pdf, &footage, 0.5).and_then(|r| r.ok()).map(|i| (i.width, i.height)), Some((100, 50)));

        footage.placed_page = true;
        let img = decode("art.ai", &pdf, &footage, op, &mut None).unwrap().unwrap();
        assert_eq!((img.width, img.height), (100, 80));
        for (x, y) in [(25, 3), (25, 76)] {
            assert!(is_red(img.get(x, y)), "red at ({x}, {y}): {:?}", img.get(x, y));
        }
        for (x, y) in [(75, 3), (75, 76)] {
            assert!(is_blue(img.get(x, y)), "blue at ({x}, {y}): {:?}", img.get(x, y));
        }

        let sharp = rasterize_vector("art.ai", &pdf, &footage, 2.0).unwrap().unwrap();
        assert_eq!((sharp.width, sharp.height), (200, 160));
        assert!(is_red(sharp.get(50, 155)) && is_blue(sharp.get(150, 155)));
        // Placed at the page's own size: 1:1.
        (footage.width, footage.height) = (200, 100);
        assert!(decode("art.ai", &pdf, &footage, op, &mut None).unwrap().unwrap() == own, "placed at its own size: 1:1");
    }
}
