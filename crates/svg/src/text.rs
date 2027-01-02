//! `<text>` and `<tspan>` (SVG 1.1 §10, SVG 2 §11) as outlines.
//!
//! The characters of a text element are gathered with their style and the positions its `x`,
//! `y`, `dx`, `dy` and `rotate` lists give them. Each chunk (a new absolute position starts one)
//! is shaped as a line of its own by the text engine, moved to its anchor and added to the path
//! of the elements its characters come from, so every reader of the tree gets plain shapes.
//! Text on a path is not laid out; what is ignored is named in [`Doc::skipped`](crate::Doc).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use craft_svg::doc_style::{self, PaintRef};
use craft_svg::simple_css::{MAX_CSS_WORK, declarations};
use effectcraft_text::fonts::{self, DEFAULT_FAMILY};
use effectcraft_text::layout::{Glyph, ParagraphStyle, TextStyle, layout_rich_uncached};
use kurbo::{Affine, BezPath, Point, Rect, Vec2};

use crate::{FillRule, Geom, Group, MAX_RETAINED, Node, Paint, Parser, PatternUnits, Shape, Style};

/// Bounds the text layout of an import, `<use>` copies included: text is untrusted, and laying it
/// out costs far more than reading it.
pub(crate) const MAX_TEXT_WORK: usize = 1 << 28;
/// The work of shaping and placing one character.
const CHAR_WORK: usize = 256;
/// The work of laying out one run of characters of a style.
const RUN_WORK: usize = 1024;
/// The work of looking a family up among the installed fonts.
const FAMILY_WORK: usize = 16 * RUN_WORK;
/// A longer `font-family` list is ignored: every style of a document keeps and compares its list.
const MAX_FAMILY_LIST: usize = 4096;
/// Larger sizes, distances and spacing draw nothing that fits a document, and would overflow the
/// layout's `f32`.
const MAX_LENGTH: f64 = 1.0e9;
/// How many distinct glyphs of an import are emboldened: each takes a path offset.
const MAX_BOLD_GLYPHS: usize = 4096;
/// How far a bold missing from its family grows an outline on every side, as a fraction of the
/// size: the same as the renderer's Faux Bold.
const BOLD_RADIUS: f64 = 0.03;

/// Presentation attributes read here, besides those of [`doc_style`].
const FONT_PROPS: &[&str] =
    &["font-family", "font-size", "font-style", "font-weight", "letter-spacing", "word-spacing", "text-anchor", "direction", "white-space"];
/// Properties that change how text looks and are not applied: a value other than one of
/// [`PLAIN`] is noted as skipped.
const UNSUPPORTED: &[&str] = &[
    "writing-mode",
    "text-decoration",
    "text-decoration-line",
    "text-transform",
    "font-variant",
    "font-stretch",
    "baseline-shift",
    "dominant-baseline",
    "alignment-baseline",
];
/// The values of the [`UNSUPPORTED`] properties that ask for what is drawn anyway.
const PLAIN: &[&str] =
    &["none", "normal", "auto", "baseline", "alphabetic", "horizontal-tb", "lr-tb", "lr", "rl-tb", "rl", "initial", "0", "0px", "0%", "100%"];

/// The inherited font and text properties.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FontStyle {
    /// The `font-family` list as written.
    families: Arc<str>,
    size: f64,
    /// The root element's `size`, for `rem`.
    root_size: f64,
    weight: u16,
    italic: bool,
    letter_spacing: f64,
    word_spacing: f64,
    /// `text-anchor`: the fraction of a chunk's advance before its position.
    anchor: f64,
    rtl: bool,
    /// `xml:space="preserve"` or its CSS equivalents.
    preserve: bool,
    /// The [`UNSUPPORTED`] properties in force, a bit each.
    unsupported: u16,
}

impl Default for FontStyle {
    fn default() -> Self {
        FontStyle {
            families: Arc::from(""),
            size: 16.0,
            root_size: 16.0,
            weight: 400,
            italic: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            anchor: 0.0,
            rtl: false,
            preserve: false,
            unsupported: 0,
        }
    }
}

impl FontStyle {
    /// The style name the font database matches (it takes the nearest weight of the family).
    fn style_name(&self) -> String {
        let weight = match self.weight {
            0..150 => "Thin",
            150..250 => "ExtraLight",
            250..350 => "Light",
            350..450 => "Regular",
            450..550 => "Medium",
            550..650 => "SemiBold",
            650..750 => "Bold",
            750..850 => "ExtraBold",
            _ => "Black",
        };
        match (weight, self.italic) {
            (w, false) => w.to_string(),
            ("Regular", true) => "Italic".to_string(),
            (w, true) => format!("{w} Italic"),
        }
    }
}

/// `font-weight` (CSS Fonts 4 §2.2), relative keywords against the `inherited` weight.
fn weight(v: &str, inherited: u16) -> Option<u16> {
    match v.trim().to_ascii_lowercase().as_str() {
        "normal" => Some(400),
        "bold" => Some(700),
        "bolder" => Some(match inherited {
            0..350 => 400,
            350..550 => 700,
            _ => inherited.max(900),
        }),
        "lighter" => Some(match inherited {
            0..550 => inherited.min(100),
            550..750 => 400,
            _ => 700,
        }),
        v => v.parse::<f64>().ok().filter(|w| (1.0..=1000.0).contains(w)).map(|w| w as u16),
    }
}

/// Expand the `font` shorthand (`italic bold 12px/1.5 Arial, sans-serif`) into `out`. The value
/// without a size and a family (a system font's keyword) is ignored.
fn font_shorthand(value: &str, out: &mut HashMap<String, String>) {
    let (mut style, mut bold) = ("normal", "normal");
    let mut rest = value.trim_start();
    while !rest.is_empty() {
        let (token, tail) = rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len()));
        rest = tail.trim_start();
        let lower = token.to_ascii_lowercase();
        if matches!(lower.as_str(), "italic" | "oblique") {
            style = token;
        } else if weight(token, 400).is_some() && lower != "normal" {
            bold = token;
        } else if token.starts_with(|c: char| c.is_ascii_digit() || c == '.')
            || matches!(lower.as_str(), "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large" | "xx-large" | "larger" | "smaller")
        {
            // The line height follows a slash, with or without spaces around it.
            let (size, height) = token.split_once('/').map_or((token, None), |(size, height)| (size, Some(height)));
            let after_slash = if height.is_none() { rest.strip_prefix('/') } else { (height == Some("")).then_some(rest) };
            if let Some(tail) = after_slash.map(str::trim_start) {
                rest = tail.split_at(tail.find(char::is_whitespace).unwrap_or(tail.len())).1.trim_start();
            }
            if !rest.is_empty() {
                for (k, v) in [("font-style", style), ("font-weight", bold), ("font-size", size), ("font-family", rest)] {
                    out.insert(k.to_string(), v.to_string());
                }
            }
            return;
        }
    }
}

/// The names of a `font-family` list, unquoted.
fn family_names(list: &str) -> impl Iterator<Item = &str> {
    let mut quote = None;
    list.split(move |c: char| {
        match quote {
            Some(q) if c == q => quote = None,
            None if matches!(c, '"' | '\'') => quote = Some(c),
            _ => {}
        }
        c == ',' && quote.is_none()
    })
    .map(|name| name.trim().trim_matches(['"', '\'']).trim())
    .filter(|name| !name.is_empty())
}

/// The bundled family that stands for a generic one.
fn generic_family(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "sans-serif" | "system-ui" | "ui-sans-serif" | "ui-rounded" | "cursive" | "fantasy" => Some(DEFAULT_FAMILY),
        "serif" | "ui-serif" => Some("Noto Serif"),
        "monospace" | "ui-monospace" => Some("JetBrains Mono"),
        _ => None,
    }
}

/// An addressable character with the positions given to it.
struct Char {
    c: char,
    /// Index into [`Gathered::spans`].
    span: usize,
    x: Option<f64>,
    y: Option<f64>,
    dx: Option<f64>,
    dy: Option<f64>,
    rotate: Option<f64>,
}

/// Characters of one text node: they share the style and the name of the element holding it.
struct Span {
    style: Rc<Style>,
    /// That of the `<tspan>`s around it; the `<text>`'s own is its group's. It is applied to each
    /// span on its own, so letters of nested elements that overlap show through each other.
    opacity: f64,
    name: String,
    path: BezPath,
}

impl Span {
    /// Whether one glyph can stand for letters of both.
    fn looks_like(&self, other: &Span) -> bool {
        Rc::ptr_eq(&self.style, &other.style) || self.opacity == other.opacity && self.style.base == other.style.base
    }
}

/// The text of a `<text>` element after white space is collapsed.
struct Gathered {
    chars: Vec<Char>,
    spans: Vec<Span>,
    /// A collapsible space here is dropped: the text starts, or one precedes.
    after_space: bool,
}

/// The glyphs drawn for one character and its marks, or for several joined in a ligature.
struct Placed<'g> {
    glyphs: &'g [Glyph],
    char: usize,
    /// The left and right edge of their cell in the line as it is shaped.
    cell: (f32, f32),
    /// Where the left edge goes on the baseline, relative to the chunk's origin.
    origin: Vec2,
    /// How far they move the pen: back, with enough negative spacing.
    advance: f64,
}

impl Placed<'_> {
    /// The left and right end of the advance, relative to the origin.
    fn ends(&self) -> (f64, f64) {
        (self.advance.min(0.0), self.advance.max(0.0))
    }
}

impl<'a, 'i> Parser<'a, 'i> {
    /// Charge text layout work; false once the budget is spent.
    fn charge_text(&mut self, work: usize) -> bool {
        self.text_work = self.text_work.saturating_add(work);
        self.text_work <= MAX_TEXT_WORK
    }

    /// Charge `bytes` that a piece of text keeps a copy of, before it is made: names, paint
    /// references and dashes are as long as the file makes them.
    fn charge_copy(&self, bytes: usize) -> bool {
        self.charge_retained(bytes / size_of::<f64>())
    }

    /// A copy of a style to change or keep; `None` once the budget is spent.
    fn copy_style(&self, st: &Style) -> Option<Style> {
        let id = |paint: &Option<PaintRef>| if let Some(PaintRef::Url(id, _)) = paint { id.len() } else { 0 };
        self.charge_copy(id(&st.fill) + id(&st.stroke) + dash_bytes(st)).then(|| st.clone())
    }

    /// Note a text property or attribute that is not applied, once per import.
    fn note_skipped(&mut self, what: &'static str) {
        if !self.text_skipped.contains(&what) {
            self.text_skipped.push(what);
            self.skipped.push(what.to_string());
        }
    }

    /// Apply an element's declared font and text properties to `font`.
    pub(crate) fn cascade_font(&self, n: roxmltree::Node, font: &mut FontStyle) {
        const XML: &str = "http://www.w3.org/XML/1998/namespace";
        let mut d = HashMap::new();
        for a in n.attributes().filter(|a| a.namespace().is_none()) {
            if FONT_PROPS.contains(&a.name()) || UNSUPPORTED.contains(&a.name()) {
                d.insert(a.name().to_string(), a.value().to_string());
            }
        }
        // Matching the rules is work `doc_style::cascade` charges for this element already: here
        // it only has to stop with it.
        let mut css = HashMap::new();
        self.css.apply(n.tag_name().name(), n.attribute("id"), n.attribute("class").unwrap_or_default(), &mut css, |_| self.css_work.get() <= MAX_CSS_WORK);
        // The sheets' declarations come without their order: a longhand wins over the shorthand.
        if let Some(v) = css.remove("font") {
            font_shorthand(&v, &mut d);
        }
        d.extend(css);
        for (k, v) in n.attribute("style").into_iter().flat_map(declarations) {
            if k == "font" {
                font_shorthand(&v, &mut d);
            } else {
                d.insert(k, v);
            }
        }

        if let Some(size) = d.get("font-size").and_then(|v| self.font_size(v, font)) {
            font.size = size;
        }
        if n.parent_element().is_none() {
            font.root_size = font.size;
        }
        if let Some(v) = d.get("font-family").map(|v| v.trim()).filter(|v| !v.is_empty() && *v != "inherit" && v.len() <= MAX_FAMILY_LIST)
            && v != &*font.families
        {
            font.families = Arc::from(v);
        }
        if let Some(w) = d.get("font-weight").and_then(|v| weight(v, font.weight)) {
            font.weight = w;
        }
        match d.get("font-style").map(|v| v.trim().to_ascii_lowercase()) {
            Some(v) if v == "italic" || v.starts_with("oblique") => font.italic = true,
            Some(v) if v == "normal" => font.italic = false,
            _ => {}
        }
        let spacing = |k: &str| {
            let v = d.get(k)?.trim();
            if v.eq_ignore_ascii_case("normal") { Some(0.0) } else { self.text_length(v, 'o', font.size) }
        };
        let (letter, word) = (spacing("letter-spacing"), spacing("word-spacing"));
        font.letter_spacing = letter.unwrap_or(font.letter_spacing);
        font.word_spacing = word.unwrap_or(font.word_spacing);
        match d.get("text-anchor").map(|v| v.trim()) {
            Some("start") => font.anchor = 0.0,
            Some("middle") => font.anchor = 0.5,
            Some("end") => font.anchor = 1.0,
            _ => {}
        }
        match d.get("direction").map(|v| v.trim()) {
            Some("ltr") => font.rtl = false,
            Some("rtl") => font.rtl = true,
            _ => {}
        }
        match n.attribute((XML, "space")) {
            Some("preserve") => font.preserve = true,
            Some("default") => font.preserve = false,
            _ => {}
        }
        match d.get("white-space").map(|v| v.trim()) {
            Some("pre" | "pre-wrap" | "break-spaces") => font.preserve = true,
            Some("normal" | "nowrap" | "pre-line") => font.preserve = false,
            _ => {}
        }
        for (i, property) in UNSUPPORTED.iter().enumerate() {
            // The first word says it: `none solid rgb(0, 0, 0)` is a computed text-decoration.
            let Some(v) = d.get(*property).and_then(|v| v.split_whitespace().next()).filter(|v| *v != "inherit") else { continue };
            let bit = 1 << i;
            if PLAIN.iter().any(|plain| plain.eq_ignore_ascii_case(v)) { font.unsupported &= !bit } else { font.unsupported |= bit }
        }
    }

    /// Resolve an element's stroke lengths again if [`doc_style::cascade`] took the wrong size for
    /// their `em`: it reads neither the `font` shorthand nor every way to write a `font-size`.
    pub(crate) fn cascade_stroke(&self, n: roxmltree::Node, st: &mut Style) {
        let size = st.font.size;
        if st.base.font_size == size {
            return;
        }
        st.base.font_size = size;
        let d = doc_style::declared(n, &self.css, |_| self.css_work.get() <= MAX_CSS_WORK);
        let length = |v: &str| self.length(v, 'o', size);
        if let Some(v) = d.get("stroke-width").and_then(|v| length(v)) {
            st.base.stroke_width = v.max(0.0);
        }
        if let Some(v) = d.get("stroke-dashoffset").and_then(|v| length(v)) {
            st.base.dash_offset = v;
        }
        if let (Some(v), Some(dash)) = (d.get("stroke-dasharray"), &mut st.base.dash) {
            *dash = v.split(|c: char| c == ',' || c.is_whitespace()).filter_map(length).collect();
        }
    }

    /// A length in user units, no longer than [`MAX_LENGTH`] either way.
    fn text_length(&self, v: &str, axis: char, font_size: f64) -> Option<f64> {
        self.length(v, axis, font_size).filter(|v| !v.is_nan()).map(|v| v.clamp(-MAX_LENGTH, MAX_LENGTH))
    }

    /// `font-size` in user units, relative values against the size of the `parent`.
    fn font_size(&self, v: &str, parent: &FontStyle) -> Option<f64> {
        let v = v.trim().to_ascii_lowercase();
        let size = if let Some(percent) = v.strip_suffix('%') {
            percent.trim().parse::<f64>().ok()? / 100.0 * parent.size
        } else if let Some(rem) = v.strip_suffix("rem") {
            rem.trim().parse::<f64>().ok()? * parent.root_size
        } else {
            self.length(&v, 'o', parent.size).or_else(|| doc_style::parse_font_size(&v, parent.size, parent.size))?
        };
        (size >= 0.0).then(|| size.min(MAX_LENGTH))
    }

    /// The family to ask the text engine for: the first of the list that is installed or has a
    /// metric-compatible substitute, else the default the app's own text falls back to.
    fn family(&mut self, font: &FontStyle, style: &str) -> String {
        let key = (font.families.clone(), style.to_string());
        if let Some(family) = self.families.get(&key) {
            return family.clone();
        }
        let mut family = None;
        for name in family_names(&font.families) {
            if !self.charge_text(FAMILY_WORK) {
                break;
            }
            if let Some(generic) = generic_family(name) {
                family = Some(generic);
                break;
            }
            let found = fonts::resolve(name, style);
            // Installing the family changes the text, also where another of the list stands in.
            self.fonts.unsettled |= found.missing;
            if !found.missing || fonts::face(found.face).info.family != DEFAULT_FAMILY {
                family = Some(name);
                break;
            }
        }
        if family.is_none() && !font.families.is_empty() {
            self.note_skipped("font-family");
        }
        let family = family.unwrap_or(DEFAULT_FAMILY).to_string();
        self.families.insert(key, family.clone());
        family
    }

    /// Convert a `<text>` element into a group with a shape per piece of text of one style.
    pub(crate) fn text(&mut self, n: roxmltree::Node<'a, 'i>, st: &Style, transform: Affine, opacity: f64, out: &mut Vec<Node>) {
        let Some(st) = self.copy_style(st) else { return };
        let name = Self::element_name(n);
        if !self.charge_copy(name.len()) {
            return;
        }
        let mut text = Gathered { chars: vec![], spans: vec![], after_space: true };
        self.gather(n, &Rc::new(st), 1.0, &mut text);
        if text.after_space {
            text.chars.pop();
        }
        let Gathered { chars, mut spans, .. } = text;
        if chars.is_empty() || self.text_work > MAX_TEXT_WORK {
            return;
        }
        for (i, property) in UNSUPPORTED.iter().enumerate() {
            if spans.iter().any(|s| s.style.font.unsupported & (1 << i) != 0) {
                self.note_skipped(property);
            }
        }
        let styles: Vec<TextStyle> = spans
            .iter()
            .map(|s| {
                let font = &s.style.font;
                let style = font.style_name();
                // Letters set apart don't join into ligatures (CSS Text 3 §8.2).
                TextStyle { family: self.family(font, &style), style, size: font.size as f32, ligatures: font.letter_spacing == 0.0, ..Default::default() }
            })
            .collect();

        // The current text position, and the union of the glyph cells: the text's bounding box.
        let (mut pen, mut cells) = (Point::ZERO, None);
        let mut rest = chars.as_slice();
        while let Some(first) = rest.first() {
            let len = rest.iter().skip(1).position(|c| c.x.is_some() || c.y.is_some()).map_or(rest.len(), |i| i + 1);
            let (chunk, tail) = rest.split_at(len);
            rest = tail;
            let origin = Point::new(first.x.unwrap_or(pen.x) + first.dx.unwrap_or(0.0), first.y.unwrap_or(pen.y) + first.dy.unwrap_or(0.0));
            let Some(advance) = self.chunk(chunk, &styles, &mut spans, origin, &mut cells) else { return };
            pen = origin + advance;
        }

        let bbox = cells.unwrap_or_default();
        let mut children = vec![];
        for Span { style, opacity, name, path } in spans {
            if path.elements().is_empty() {
                continue;
            }
            let (fill, fill_opacity) = self.fill(&style);
            let mut stroke = self.stroke(&style);
            if let Some(stroke) = &mut stroke {
                stroke.paint = in_user_space(stroke.paint.clone(), bbox);
            }
            children.push(Node::Shape(Shape {
                name,
                geom: Geom::Path(path),
                transform: Affine::IDENTITY,
                fill: fill.map(|p| in_user_space(p, bbox)),
                fill_opacity,
                // Glyphs that overlap stay solid, whatever `fill-rule` says about shapes.
                fill_rule: FillRule::NonZero,
                stroke,
                opacity,
            }));
        }
        if !children.is_empty() {
            out.push(Node::Group(Group { transform, opacity, children, ..Group::new(&name) }));
        }
    }

    /// Append the characters of a text content element and of its descendants to `out`, with the
    /// positions the element's lists give them. (Elements nest no deeper than the preflight of
    /// [`parse`](crate::parse) lets them.)
    fn gather(&mut self, n: roxmltree::Node<'a, 'i>, st: &Rc<Style>, opacity: f64, out: &mut Gathered) {
        if n.has_attribute("textLength") {
            self.note_skipped("textLength");
        }
        let start = out.chars.len();
        for c in n.children() {
            // (comments cost too: a `<use>` goes past them again)
            if self.work > self.budget || self.retained.get() > MAX_RETAINED || !self.charge_text(1) {
                return;
            }
            if let Some(text) = c.text().filter(|_| c.is_text()) {
                self.gather_chars(n, text, st, opacity, out);
            } else if c.is_element() {
                self.work += 1;
                match c.tag_name().name() {
                    "tspan" | "a" => {
                        let Some(mut st) = self.copy_style(st) else { return };
                        let (own, display) = self.cascade(c, &mut st);
                        if display {
                            self.gather(c, &Rc::new(st), opacity * own, out);
                        }
                    }
                    tag @ ("textPath" | "tref" | "altGlyph") => self.skipped.push(tag.to_string()),
                    _ => {}
                }
            }
        }
        let chars = out.chars.get_mut(start..).unwrap_or_default();
        self.positions(n, "x", 'x', st, chars, |c| &mut c.x);
        self.positions(n, "y", 'y', st, chars, |c| &mut c.y);
        self.positions(n, "dx", 'x', st, chars, |c| &mut c.dx);
        self.positions(n, "dy", 'y', st, chars, |c| &mut c.dy);
        self.positions(n, "rotate", 'o', st, chars, |c| &mut c.rotate);
    }

    /// Append a text node of `n`. White space is one kind of space, and runs of it collapse across
    /// elements unless it is preserved. A line break is no different: CSS Text 3 §4.1 turns it into
    /// a space, where the older `xml:space="default"` drops it and joins the words.
    fn gather_chars(&mut self, n: roxmltree::Node, text: &str, st: &Rc<Style>, opacity: f64, out: &mut Gathered) {
        if !self.charge_text(text.len()) {
            return;
        }
        let mut span = None;
        for c in text.chars() {
            let space = matches!(c, ' ' | '\t' | '\r' | '\n');
            let collapsible = space && !st.font.preserve;
            if collapsible && out.after_space {
                continue;
            }
            out.after_space = collapsible;
            if !self.charge_text(CHAR_WORK) {
                return;
            }
            let span = match span {
                Some(span) => span,
                None => {
                    let name = Self::element_name(n);
                    // (its shape gets dashes of its own)
                    if !self.charge_text(RUN_WORK) || !self.charge_copy(name.len() + dash_bytes(st)) {
                        return;
                    }
                    out.spans.push(Span { style: st.clone(), opacity, name, path: BezPath::new() });
                    *span.insert(out.spans.len() - 1)
                }
            };
            out.chars.push(Char { c: if space { ' ' } else { c }, span, x: None, y: None, dx: None, dy: None, rotate: None });
        }
    }

    /// Give `chars` the values of a position list, one each. An inner element's own values stay;
    /// the last rotation goes on to the end.
    fn positions(&mut self, n: roxmltree::Node, name: &str, axis: char, st: &Style, chars: &mut [Char], slot: fn(&mut Char) -> &mut Option<f64>) {
        let Some(list) = n.attribute(name) else { return };
        if !self.charge_text(list.len()) {
            return;
        }
        let mut values =
            list.split(|c: char| c == ',' || c.is_whitespace()).filter(|v| !v.is_empty()).map_while(|v| self.text_length(v, axis, st.font.size)).fuse();
        let mut last = None;
        for c in chars {
            let value = values.next().or(last);
            if value.is_none() {
                break;
            }
            if name == "rotate" {
                last = value;
            }
            let slot = slot(c);
            *slot = slot.or(value);
        }
    }

    /// Lay out one chunk with its first character at `origin`, adding its outlines to `spans` and
    /// its glyph cells to `cells`. Returns how far the current text position moves; `None` once a
    /// budget is spent.
    fn chunk(&mut self, chars: &[Char], styles: &[TextStyle], spans: &mut [Span], origin: Point, cells: &mut Option<Rect>) -> Option<Vec2> {
        let first = &spans.get(chars.first()?.span)?.style.font;
        let (rtl, anchor) = (first.rtl, first.anchor);
        // A character turned, or moved away from the one before it, can't be part of a ligature.
        let apart = chars.iter().enumerate().any(|(i, c)| c.rotate.is_some() || i > 0 && (c.dx.is_some() || c.dy.is_some()));
        let mut text = String::new();
        // Where each character starts in `text`, and how far `dx` and `dy` move it.
        let mut starts: Vec<(usize, Vec2)> = Vec::with_capacity(chars.len());
        let mut runs: Vec<(std::ops::Range<usize>, TextStyle)> = vec![];
        let (mut moved, mut run_span) = (Vec2::ZERO, None);
        for (i, c) in chars.iter().enumerate() {
            if i > 0 {
                moved += Vec2::new(c.dx.unwrap_or(0.0), c.dy.unwrap_or(0.0));
            }
            let start = text.len();
            starts.push((start, moved));
            text.push(c.c);
            let style = styles.get(c.span)?;
            // Elements in the same font are shaped as one: letters join and kern across them.
            match runs.last_mut().filter(|(_, last)| run_span == Some(c.span) || last == style) {
                Some((range, _)) => range.end = text.len(),
                None => {
                    if !self.charge_text(RUN_WORK) {
                        return None;
                    }
                    runs.push((start..text.len(), style.clone()));
                }
            }
            run_span = Some(c.span);
        }
        if apart {
            runs.iter_mut().for_each(|(_, style)| style.ligatures = false);
        }
        let lay_out = |runs: &[_]| {
            let layout = layout_rich_uncached(&text, runs, &[ParagraphStyle { rtl: Some(rtl), ..Default::default() }]);
            // A cluster stands for the characters up to the next one.
            let mut clusters: Vec<usize> = layout.glyphs.iter().map(|g| g.cluster).collect();
            clusters.sort_unstable();
            clusters.dedup();
            (layout, clusters)
        };
        let (mut layout, mut clusters) = lay_out(&runs);
        // Letters that look different can't share the one glyph of a ligature.
        let shared = |(pair, (start, _)): (&[Char], &(usize, Vec2))| {
            let [a, b] = pair else { return false };
            let look = spans.get(a.span).zip(spans.get(b.span));
            clusters.binary_search(start).is_err() && look.is_some_and(|(a, b)| !a.looks_like(b))
        };
        if runs.iter().any(|(_, style)| style.ligatures) && chars.windows(2).zip(starts.iter().skip(1)).any(shared) {
            if !self.charge_text(chars.len().saturating_mul(CHAR_WORK)) {
                return None;
            }
            runs.iter_mut().for_each(|(_, style)| style.ligatures = false);
            (layout, clusters) = lay_out(&runs);
        }
        self.fonts.add(runs.iter().map(|(_, style)| (style.family.as_str(), style.style.as_str())), &layout);
        let Some(line) = layout.lines.first() else {
            // The text engine refuses a text this long: refuse the import, don't lose the text.
            self.charge_text(MAX_TEXT_WORK);
            return None;
        };
        let (left, right) = line.cells.iter().fold((0.0f32, 0.0f32), |(l, r), c| (l.min(c.1), r.max(c.2)));
        let cell = |cluster: usize| {
            let next = clusters.get(clusters.partition_point(|c| *c <= cluster)).copied().unwrap_or(text.len());
            let at = |byte: usize| line.cells.partition_point(|c| c.0 < byte);
            line.cells.get(at(cluster)..at(next))?.iter().map(|c| (c.1, c.2)).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
        };

        // Letter and word spacing follow each character, in the order the glyphs are seen.
        let mut placed: Vec<Placed> = vec![];
        let mut spacing = 0.0;
        for glyphs in layout.glyphs.chunk_by(|a, b| a.cluster == b.cluster) {
            let glyph = glyphs.first()?;
            let char = starts.partition_point(|s| s.0 <= glyph.cluster).checked_sub(1)?;
            let c = chars.get(char)?;
            let font = &spans.get(c.span)?.style.font;
            let after = font.letter_spacing + if matches!(c.c, ' ' | '\u{a0}') { font.word_spacing } else { 0.0 };
            let cell = cell(glyph.cluster).unwrap_or((glyph.x, glyph.x));
            let origin = Vec2::new(f64::from(cell.0) + spacing, 0.0) + starts.get(char)?.1;
            placed.push(Placed { glyphs, char, cell, origin, advance: f64::from(cell.1 - cell.0) + after });
            spacing += after;
        }
        // What stands at the origin is an edge of the chunk, or its middle, with `dx` applied
        // (SVG 2 §11.5, "Apply anchoring"). Right-to-left text starts at its right edge.
        let edges = placed.iter().map(|p| (p.origin.x + p.ends().0, p.origin.x + p.ends().1));
        let (l, r) = edges.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))).unwrap_or_default();
        let start = origin - Vec2::new(if rtl { r - anchor * (r - l) } else { l + anchor * (r - l) }, 0.0);

        for p in placed {
            let c = chars.get(p.char)?;
            let at = Affine::translate(start.to_vec2() + p.origin) * Affine::rotate(c.rotate.unwrap_or(0.0).to_radians());
            let (l, r) = p.ends();
            let cell = at.transform_rect_bbox(Rect::new(l, -f64::from(line.ascent), r, f64::from(line.descent)));
            *cells = Some(cells.map_or(cell, |all: Rect| all.union(cell)));
            let span = spans.get_mut(c.span)?;
            if !span.style.visible || span.style.font.size <= 0.0 {
                continue;
            }
            let mut drawn = false;
            for glyph in p.glyphs {
                let outline = at * Affine::translate((f64::from(glyph.x - p.cell.0), f64::from(glyph.y))) * self.outline(glyph);
                if !self.charge_retained(outline.elements().len()) {
                    return None;
                }
                drawn |= !outline.elements().is_empty();
                span.path.extend(outline);
            }
            if !drawn && p.cell.1 > p.cell.0 && !c.c.is_whitespace() {
                self.note_skipped("bitmap glyph");
            }
        }
        let natural = f64::from(right - left) + spacing;
        Some(moved + Vec2::new(if rtl { -natural } else { natural }, 0.0))
    }

    /// The outline of a glyph with its origin at 0, grown when its family has no bold face.
    fn outline(&mut self, glyph: &Glyph) -> BezPath {
        if !glyph.synth_bold {
            return effectcraft_text::glyph_outline(glyph);
        }
        /// Grown outlines are kept at this size, for every size they are drawn at.
        const SIZE: f64 = 100.0;
        let scale = Affine::scale(f64::from(glyph.size) / SIZE);
        let key = (glyph.face, glyph.id, glyph.variations, glyph.synth_italic);
        if let Some(path) = self.bold.get(&key) {
            return scale * path;
        }
        if self.bold.len() >= MAX_BOLD_GLYPHS {
            self.note_skipped("font-weight");
            return effectcraft_text::glyph_outline(glyph);
        }
        let regular = effectcraft_text::glyph_outline(&Glyph { size: SIZE as f32, ..*glyph });
        let path = effectcraft_path::offset::offset_path(&regular, BOLD_RADIUS * SIZE, effectcraft_path::Join::Miter, 4.0);
        let grown = scale * &path;
        self.bold.insert(key, path);
        grown
    }
}

/// The bytes a style's list of dashes takes.
fn dash_bytes(st: &Style) -> usize {
    st.dash.as_ref().map_or(0, |dash| size_of_val(dash.as_slice()))
}

/// `paint` with bounding box units resolved against `bbox`: the box of a whole `<text>`, which
/// the shapes made from its pieces don't have.
pub(crate) fn in_user_space(paint: Paint, bbox: Rect) -> Paint {
    let unit = Affine::new([bbox.width(), 0.0, 0.0, bbox.height(), bbox.x0, bbox.y0]);
    match paint {
        Paint::Gradient(mut g) if g.bbox_units => {
            g.transform = unit * g.transform;
            g.bbox_units = false;
            Paint::Gradient(g)
        }
        Paint::Pattern(mut p) => {
            let units = |u: PatternUnits| if u == PatternUnits::ObjectBoundingBox { unit } else { Affine::IDENTITY };
            let (tile, content) = (units(p.pattern_units), units(p.content_units));
            // The tile is given in the content's coordinates, so the content stays as it is.
            if p.pattern_units != p.content_units {
                let rect = (content.inverse() * tile).transform_rect_bbox(Rect::new(p.x, p.y, p.x + p.width, p.y + p.height));
                (p.x, p.y, p.width, p.height) = (rect.x0, rect.y0, rect.width(), rect.height());
            }
            p.transform = tile * p.transform * tile.inverse() * content;
            (p.pattern_units, p.content_units) = (PatternUnits::UserSpaceOnUse, PatternUnits::UserSpaceOnUse);
            Paint::Pattern(p)
        }
        paint => paint,
    }
}
