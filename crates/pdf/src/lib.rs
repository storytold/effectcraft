//! Vector footage: PDF, PDF-compatible Illustrator files (`.ai`) and Encapsulated PostScript
//! (see README.md for what is read and the specifications used).
//!
//! Files parse into the same render tree as SVG ([`effectcraft_svg::Doc`]): document pixels are
//! PostScript points (1/72 in), y down, so footage rasterises at any scale (Continuously
//! Rasterize) and converts to shape layers (Create Shapes from Vector Layer). The root group's
//! children are the document's **layers**: one group per top-level optional-content group
//! (Illustrator layers), with content outside them gathered into groups of its own.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod build;
mod ccitt;
mod cff;
mod color;
mod encoding;
mod font;
mod image;
mod object;
mod page;
mod read;
mod shading;
mod type1;
pub mod write;

pub use effectcraft_svg::Doc;
use effectcraft_svg::{Affine, Group, Node};

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    NotVector,
    Encrypted,
    NoPages,
    PageOutOfRange(usize),
    NoBoundingBox,
    /// A VectorCraft document saved without Create PDF-Compatible File.
    NoCarriedPdf,
    Read(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotVector => write!(f, "not a PDF, Illustrator or EPS file"),
            Error::Encrypted => write!(f, "encrypted PDF files are not supported"),
            Error::NoPages => write!(f, "the PDF has no pages"),
            Error::PageOutOfRange(n) => write!(f, "the PDF has no page {}", n.saturating_add(1)),
            Error::NoBoundingBox => write!(f, "the EPS file has no %%BoundingBox"),
            Error::NoCarriedPdf => {
                write!(f, "the VectorCraft document holds no PDF; save it in VectorCraft with Create PDF-Compatible File turned on")
            }
            Error::Read(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

/// File extensions read as vector footage by this crate.
pub const EXTENSIONS: &[&str] = &["pdf", "ai", "eps", "epsf", "epsi", "vectorcraft"];

/// The format of a file, by its first bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Pdf,
    Eps,
    /// A VectorCraft document (`.vectorcraft`), read through the PDF it carries when it was
    /// saved with Create PDF-Compatible File: one page per artboard.
    VectorCraft,
}

/// Sniff a VectorCraft document, a PDF (`%PDF-` near the start, as PDF-compatible `.ai` files
/// are) or an EPS file. The first 64 KiB suffice.
pub fn sniff(bytes: &[u8]) -> Option<Format> {
    if craft_doc::sniff(bytes) == Some(craft_doc::Kind::VectorCraft) {
        return Some(Format::VectorCraft);
    }
    let head = &bytes[..bytes.len().min(1024)];
    if head.windows(5).any(|w| w == b"%PDF-") {
        return Some(Format::Pdf);
    }
    if bytes.starts_with(&[0xC5, 0xD0, 0xD3, 0xC6]) || bytes.starts_with(b"%!PS") {
        return Some(Format::Eps);
    }
    None
}

/// A footage codec name for a sniffed file ("PDF", "AI", "EPS", "VectorCraft").
pub fn codec(path: &str, bytes: &[u8]) -> Option<&'static str> {
    let f = sniff(bytes)?;
    let ai = path.to_ascii_lowercase().ends_with(".ai");
    Some(match (f, ai) {
        (Format::VectorCraft, _) => "VectorCraft",
        (_, true) => "AI",
        (Format::Pdf, false) => "PDF",
        (Format::Eps, false) => "EPS",
    })
}

/// Parse the first page of a PDF / `.ai`, or an EPS file.
pub fn parse(bytes: &[u8]) -> Result<Doc, Error> {
    parse_page(bytes, 0)
}

/// Parse page `index` of a PDF (EPS files have one page).
pub fn parse_page(bytes: &[u8], index: usize) -> Result<Doc, Error> {
    parse_page_framed(bytes, index, Framing::Viewer)
}

/// Which region of a PDF page becomes the document, and whether `/Rotate` turns it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Framing {
    /// As a PDF viewer shows the page: its CropBox (else MediaBox), turned by `/Rotate`.
    #[default]
    Viewer,
    /// As After Effects places a PDF or `.ai` as footage: the page's ArtBox clipped to the
    /// CropBox (else MediaBox) when it has one, else the CropBox, else the MediaBox, with
    /// `/Rotate` ignored (measured in After Effects 2026 with own files, #3099).
    Placed,
}

/// [`parse_page`] with the page framed as `framing` says (EPS files are their bounding box).
pub fn parse_page_framed(bytes: &[u8], index: usize, framing: Framing) -> Result<Doc, Error> {
    match sniff(bytes) {
        Some(Format::Pdf) => parse_pdf(bytes, index, framing),
        Some(Format::Eps) => parse_eps(bytes),
        Some(Format::VectorCraft) => parse_pdf(&carried_pdf(bytes)?, index, framing),
        None => Err(Error::NotVector),
    }
}

/// Number of selectable pages (1 for EPS). A damaged or excessive tree returns only
/// the prefix with known page numbers. Selecting beyond it reports [`Error::Read`] with the unverified page number.
pub fn page_count(bytes: &[u8]) -> usize {
    let pdf_pages = |bytes: &[u8]| object::File::parse(bytes).map(|file| page::page_tree(&file).pages.len()).unwrap_or(0);
    match sniff(bytes) {
        Some(Format::Pdf) => pdf_pages(bytes),
        Some(Format::Eps) => 1,
        Some(Format::VectorCraft) => carried_pdf(bytes).map(|pdf| pdf_pages(&pdf)).unwrap_or(0),
        None => 0,
    }
}

/// The PDF a VectorCraft document carries: [`Error::NoCarriedPdf`] when it was saved without
/// Create PDF-Compatible File. The preview is not read, so a damaged preview does not stop the
/// import.
fn carried_pdf(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    // craft-doc can extract a preview from a newer envelope. Import still
    // requires a supported document version, including for page counts.
    let limits = carried_limits();
    let info = craft_doc::info(bytes, &limits).map_err(|e| Error::Read(format!("VectorCraft document: {e}")))?;
    if !info.supported {
        return Err(Error::Read(format!("VectorCraft document version {} is newer than this reader supports", info.version)));
    }
    let pdf = craft_doc::rendition(bytes, craft_doc::RenditionKind::Pdf, &limits)
        .map_err(|e| Error::Read(format!("VectorCraft document: {e}")))?
        .ok_or(Error::NoCarriedPdf)?;
    if sniff(&pdf.bytes) != Some(Format::Pdf) {
        return Err(Error::Read("VectorCraft document: its PDF member is not a PDF".into()));
    }
    Ok(pdf.bytes)
}

/// craft-doc's limits for [`carried_pdf`]: a PDF after the JSON (version 4) may be as large as a
/// PDF file this crate opens (`craft_pdf::MAX_INPUT_BYTES`); one inline in the JSON as base64
/// (version 3) stays within `max_json`, about 192 MiB of PDF. `max_total` allows `max_json` (craft-doc's default) for a
/// compressed document's JSON, and twice `max_entry` for its data up to the PDF's end and the PDF
/// copied out, which caps what a hostile file can make the import allocate.
fn carried_limits() -> craft_doc::Limits {
    let mut limits = craft_doc::Limits::default();
    limits.max_entry = u64::try_from(craft_pdf::MAX_INPUT_BYTES).unwrap_or(u64::MAX);
    limits.max_total = limits.max_json.saturating_add(limits.max_entry.saturating_mul(2));
    limits
}

/// Build the document: `root` children become layer groups (see the crate docs).
fn finish(nodes: Vec<Node>, flags: Vec<bool>, skipped: Vec<String>, width: f64, height: f64, to_doc: Affine) -> Doc {
    let mut layers: Vec<Node> = vec![];
    let mut loose: Vec<Node> = vec![];
    let flush = |loose: &mut Vec<Node>, layers: &mut Vec<Node>| {
        if !loose.is_empty() {
            let mut g = build::group("");
            g.children = std::mem::take(loose);
            layers.push(Node::Group(g));
        }
    };
    for (n, is_layer) in nodes.into_iter().zip(flags.into_iter().chain(std::iter::repeat(false))) {
        if is_layer {
            flush(&mut loose, &mut layers);
            layers.push(n);
        } else {
            loose.push(n);
        }
    }
    flush(&mut loose, &mut layers);
    // Name unnamed layers "Layer N" (bottom first, as Illustrator numbers them).
    for (i, l) in layers.iter_mut().enumerate() {
        if let Node::Group(g) = l
            && g.name.is_empty()
        {
            g.name = format!("Layer {}", i + 1);
        }
    }
    let mut root = Group::new("page");
    root.transform = to_doc;
    root.children = layers;
    Doc { width, height, root, skipped }
}

/// Page `index` of a PDF framed as `framing` says, as a document in points (y down).
fn parse_pdf(bytes: &[u8], index: usize, framing: Framing) -> Result<Doc, Error> {
    let file = object::File::parse(bytes)?;
    let page::PageTree { pages, truncated } = page::page_tree(&file);
    if truncated && index >= pages.len() {
        return Err(Error::Read(format!("cannot verify page {} because the PDF page tree is incomplete", index.saturating_add(1))));
    }
    if pages.is_empty() {
        return Err(Error::NoPages);
    }
    let pg = pages.get(index).ok_or(Error::PageOutOfRange(index))?;
    let (frame, rotate) = match framing {
        Framing::Viewer => (pg.bbox, pg.rotate),
        Framing::Placed => (pg.art.unwrap_or(pg.bbox), 0),
    };
    let [x0, y0, x1, y1] = frame;
    let (w, h) = (x1 - x0, y1 - y0);
    // Default user space (y up) → document pixels (y down), with the page's /Rotate.
    let (to_doc, dw, dh) = match rotate {
        90 => (Affine::new([0.0, 1.0, 1.0, 0.0, -y0, -x0]), h, w),
        180 => (Affine::new([-1.0, 0.0, 0.0, 1.0, x1, -y0]), w, h),
        270 => (Affine::new([0.0, -1.0, -1.0, 0.0, y1, x1]), h, w),
        _ => (Affine::new([1.0, 0.0, 0.0, -1.0, -x0, y1]), w, h),
    };
    let content = page::page_content(&file, pg);
    let mut it = page::Interp::new(&file, pg.bbox);
    it.b.skipped.extend(file.repairs.iter().cloned());
    if truncated {
        it.b.skip("PDF page tree truncated (damaged branch or traversal limit)");
    }
    it.run(&content, &pg.resources, Affine::IDENTITY, 0);
    let (nodes, flags, skipped) = it.b.finish();
    Ok(finish(nodes, flags, skipped, dw.max(1.0), dh.max(1.0), to_doc))
}

fn eps_fallback_font(name: &[u8]) -> Option<&'static [u8]> {
    use effectcraft_text::fonts::{INTER_BOLD, INTER_ITALIC, INTER_REGULAR, INTER_SEMIBOLD, JETBRAINS_MONO_REGULAR, NOTO_SERIF_REGULAR};
    let name = String::from_utf8_lossy(name).to_ascii_lowercase();
    Some(if name.contains("courier") || name.contains("mono") || name.contains("consol") {
        JETBRAINS_MONO_REGULAR
    } else if name.contains("times")
        || name.contains("serif") && !name.contains("sans")
        || name.contains("georgia")
        || name.contains("garamond")
        || name.contains("minion")
        || name.contains("roman")
    {
        NOTO_SERIF_REGULAR
    } else if name.contains("semibold") || name.contains("demi") {
        INTER_SEMIBOLD
    } else if name.contains("bold") || name.contains("black") || name.contains("heavy") {
        INTER_BOLD
    } else if name.contains("italic") || name.contains("oblique") {
        INTER_ITALIC
    } else {
        INTER_REGULAR
    })
}

fn parse_eps(bytes: &[u8]) -> Result<Doc, Error> {
    let steps = (bytes.len() as u64).saturating_mul(4).clamp(8_000_000, 256_000_000);
    let limits = craft_ps::read::Limits {
        steps,
        stack_overflow_noop: true,
        skip_images: false,
        keep_unpainted: true,
        zero_division_zero: true,
        fallback_font: Some(eps_fallback_font),
        ..Default::default()
    };
    let converted = craft_ps::read::eps_to_pdf(bytes, limits).map_err(|message| match message.as_str() {
        "not PostScript" | "the EPS has no bounding box" => Error::NoBoundingBox,
        _ => Error::Read(message),
    })?;
    let mut doc = parse_pdf(&converted.pdf, 0, Framing::Placed)?;
    for skipped in &mut doc.skipped {
        if skipped == "content (path limit)" {
            *skipped = "PostScript (path limit)".to_string();
        }
    }
    doc.skipped.extend(converted.warnings.into_iter().map(|warning| match warning.as_str() {
        "the program runs too long" | "out of memory" => "PostScript (operation limit)".to_string(),
        "executable name resolution limit" => "PostScript (recursion limit)".to_string(),
        "content (path limit)" => "PostScript (path limit)".to_string(),
        _ => warning,
    }));
    Ok(doc)
}

/// The document's layer names (the root's children), bottom first.
pub fn layer_names(doc: &Doc) -> Vec<String> {
    doc.root
        .children
        .iter()
        .map(|n| match n {
            Node::Group(g) => g.name.clone(),
            Node::Shape(s) => s.name.clone(),
            Node::Image(i) => i.name.clone(),
        })
        .collect()
}

/// The document with only layer `index` (for one layer of a file imported as a composition).
pub fn layer_doc(doc: &Doc, index: usize) -> Doc {
    // Only the root's attributes and the one child are copied, not every layer.
    let Group { name, transform, opacity, clip, blend, mask, isolated, knockout, .. } = &doc.root;
    let root = Group {
        name: name.clone(),
        transform: *transform,
        opacity: *opacity,
        children: doc.root.children.get(index).cloned().into_iter().collect(),
        clip: clip.clone(),
        blend: *blend,
        mask: mask.clone(),
        isolated: *isolated,
        knockout: *knockout,
    };
    Doc { width: doc.width, height: doc.height, root, skipped: doc.skipped.clone() }
}

/// One layer, optionally cropped to its artwork, and its original document-space top-left.
pub fn layer_doc_with_sizes(doc: &Doc, index: usize, retain: bool) -> (Doc, [f64; 2]) {
    let mut d = layer_doc(doc, index);
    if !retain {
        return (d, [0.0, 0.0]);
    }
    let page = kurbo::Rect::new(0.0, 0.0, doc.width, doc.height);
    let bounds = d.artwork_bounds().map(|b| b.intersect(page)).filter(|b| b.width() > 0.0 && b.height() > 0.0);
    let (x, y, w, h) = match bounds {
        Some(b) => {
            let (x, y) = (b.x0.floor(), b.y0.floor());
            (x, y, b.x1.ceil() - x, b.y1.ceil() - y)
        }
        None => (0.0, 0.0, 1.0, 1.0),
    };
    d.width = w;
    d.height = h;
    d.root.transform = Affine::translate((-x, -y)) * d.root.transform;
    (d, [x, y])
}

#[cfg(test)]
mod tests;
