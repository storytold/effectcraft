//! M13.12: CCITT images in PDF pages, EPS text and parser robustness over truncated and
//! corrupt inputs (generated fixtures).

use crate::tests::{coverage, page_pdf, render, shape_names};
use crate::write::pdf;
use crate::*;

fn eps(body: &[u8]) -> Doc {
    let mut b = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 200 100\n".to_vec();
    b.extend_from_slice(body);
    let doc = parse(&b).unwrap();
    assert!(doc.skipped.is_empty(), "{:?}", doc.skipped);
    doc
}

/// The ink columns `(x0, x1)` of a render (alpha > 0.5).
fn ink_x(img: &effectcraft_raster::Image) -> (i64, i64) {
    let (mut x0, mut x1) = (i64::MAX, i64::MIN);
    for y in 0..img.height as i64 {
        for x in 0..img.width as i64 {
            if img.get(x, y)[3] > 0.5 {
                (x0, x1) = (x0.min(x), x1.max(x));
            }
        }
    }
    (x0, x1)
}

/// #955: EPS files that name their operators (`/mo /moveto load def`, as Illustrator's do),
/// query the device and embed metadata read through a SubFileDecode filter draw their artwork.
/// They imported as an empty layer.
#[test]
fn eps_with_aliased_operators_device_queries_and_embedded_data_draws() {
    let square = "1 0 0 setrgbcolor 50 25 mo 150 25 li 150 75 li 50 75 li cp f\n";
    let aliases = "/mo /moveto load def /li /lineto load def /cp /closepath load def /f /fill load def\n";
    let doc = eps(format!("{aliases}{square}").as_bytes());
    assert!(coverage(&render(&doc), 50, 25, 150, 75) > 4900.0, "aliased operators draw the square");
    // Every operator that returns a value pushes it, so the stack stays aligned.
    let queries = "mark currentflat currentscreen currentpagedevice currenthalftone currentblackgeneration \
                   currentundercolorremoval currentcolortransfer currentsystemparams counttomark 13 eq /ok exch def cleartomark\n";
    let doc = eps(format!("{aliases}{queries}ok {{ {square} }} if\n").as_bytes());
    assert!(coverage(&render(&doc), 50, 25, 150, 75) > 4900.0, "device queries leave 13 values");
    // Data up to the end-of-data string isn't run: its unbalanced brace would swallow the rest.
    let data = "currentfile 0 (%END-OF-DATA) /SubFileDecode filter pop\n<x> { ( not PostScript\n%END-OF-DATA\n";
    let doc = eps(format!("{aliases}{data}{square}").as_bytes());
    assert!(coverage(&render(&doc), 50, 25, 150, 75) > 4900.0, "drawing after the embedded data");
}

#[test]
fn eps_filter_on_a_string_source_does_not_skip_the_program() {
    let square = "1 0 0 setrgbcolor 50 25 moveto 150 25 lineto 150 75 lineto 50 75 lineto closepath fill\n";
    let img = "gsave 1 1 8 [1 0 0 1 0 0] (FF) /ASCIIHexDecode filter image grestore\n";
    let doc = eps(format!("{img}{square}").as_bytes());
    assert!(coverage(&render(&doc), 50, 25, 150, 75) > 4900.0, "drawing after an image read from a string");
}

/// A loaded operator runs that operator even after its name is redefined (the prolog idiom
/// `/_m /moveto load def /moveto {… _m} def`), and an executable name bound with `cvx` runs what
/// its name is bound to.
#[test]
fn eps_loaded_operators_and_executable_name_aliases() {
    let saved = "/_m /moveto load def /moveto {_m} def 1 0 0 setrgbcolor 50 25 moveto 150 25 lineto 150 75 lineto 50 75 lineto closepath fill\n";
    assert!(coverage(&render(&eps(saved.as_bytes())), 50, 25, 150, 75) > 4900.0, "a redefined moveto that calls the saved one");
    let alias = "/sq {50 25 moveto 150 25 lineto 150 75 lineto 50 75 lineto closepath fill} def /y /sq cvx def 1 0 0 setrgbcolor y\n";
    assert!(coverage(&render(&eps(alias.as_bytes())), 50, 25, 150, 75) > 4900.0, "an executable name bound to a procedure's name");
}

/// Each `exec` of the executable name `exec` runs the next one: the chain is cut off at the call
/// depth instead of overflowing the stack.
#[test]
fn eps_exec_of_executable_names_stops_at_the_call_depth() {
    let doc = parse(b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 200 100\n/exec cvx 99999 {dup} repeat exec\n").unwrap();
    assert!(doc.skipped.iter().any(|s| s.contains("recursion limit")), "{:?}", doc.skipped);
}

#[test]
fn eps_text_with_bundled_fonts_and_show_variants() {
    // Not embedded: drawn with the bundled stand-in, like the same text in a PDF.
    let doc = eps(b"/Helvetica findfont 40 scalefont setfont 10 30 moveto (Hi) show\n");
    assert_eq!(shape_names(&doc), vec!["Text: Hi"]);
    let pdf = parse(&page_pdf("BT /F1 40 Tf 10 30 Td (Hi) Tj ET", "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>", vec![])).unwrap();
    let (a, b) = (render(&doc), render(&pdf));
    let (ia, ib) = (coverage(&a, 0, 0, 200, 100), coverage(&b, 0, 0, 200, 100));
    assert!(ia > 100.0 && (ia - ib).abs() < 1.0, "eps {ia} vs pdf {ib}");
    assert_eq!(ink_x(&a), ink_x(&b));
    // ashow spreads the letters; widthshow widens spaces only; selectfont; stringwidth centres.
    let plain = ink_x(&render(&eps(b"/Helvetica 30 selectfont 10 30 moveto (HHH) show\n")));
    let spread = ink_x(&render(&eps(b"/Helvetica 30 selectfont 10 30 moveto 10 0 (HHH) ashow\n")));
    assert_eq!(spread.0, plain.0);
    assert!(((spread.1 - plain.1) - 20).abs() <= 1, "{plain:?} {spread:?}");
    let ws = ink_x(&render(&eps(b"/Helvetica 30 selectfont 10 30 moveto 15 0 72 (HHH) widthshow\n")));
    assert!(((ws.1 - plain.1) - 30).abs() <= 1, "{plain:?} {ws:?}");
    let centred = ink_x(&render(&eps(b"/Helvetica 30 selectfont 100 (HHH) stringwidth pop 2 div sub 30 moveto (HHH) show\n")));
    let mid = (centred.0 + centred.1) as f64 / 2.0;
    assert!((mid - 100.0).abs() < 3.0, "{centred:?}");
    // xshow: explicit advances.
    let xs = ink_x(&render(&eps(b"/Helvetica 30 selectfont 10 30 moveto (HH) [50 0] xshow\n")));
    let one = ink_x(&render(&eps(b"/Helvetica 30 selectfont 10 30 moveto (H) show\n")));
    assert!(((xs.1 - one.1) - 50).abs() <= 1, "{one:?} {xs:?}");
    // makefont mirrors; charpath clips; colour applies.
    let doc = eps(b"1 0 0 setrgbcolor /Helvetica findfont [40 0 0 40 0 0] makefont setfont 10 30 moveto (I) false charpath clip 0 0 200 100 rectfill\n");
    let img = render(&doc);
    assert!(coverage(&img, 0, 0, 200, 100) > 50.0);
    assert!(coverage(&img, 60, 0, 200, 100) < 1.0, "only the glyph is painted");
}

#[test]
fn eps_text_with_an_embedded_type1_font_and_reencoding() {
    // hsbw 50 600; 0 0 rmoveto; 500 hlineto 500 vlineto -500 hlineto closepath endchar
    let cs = vec![50 + 139, 248, 236, 13, 139, 139, 21, 248, 136, 6, 248, 136, 7, 252, 136, 6, 9, 14];
    let raw = crate::type1::write_test_type1(&[(".notdef", vec![139, 139, 13, 14]), ("box", cs)], &[(66, "box")]);
    // Give the program a name.
    let mut font = vec![];
    let nl = raw.iter().position(|c| *c == b'\n').unwrap() + 1;
    font.extend_from_slice(&raw[..nl]);
    font.extend_from_slice(b"12 dict begin /FontName /BoxFont def /FontType 1 def\n");
    font.extend_from_slice(&raw[nl..]);
    let mut body = font.clone();
    body.extend_from_slice(b"\n/BoxFont findfont 100 scalefont setfont 0 0 moveto (BB) show\n");
    let doc = eps(&body);
    let img = render(&doc);
    // Boxes 50..550 / 650..1150 font units at size 100: x 5..55 and 65..115, y 0..50.
    for (x, on) in [(30, true), (60, false), (90, true), (120, false)] {
        assert_eq!(img.get(x, 75)[3] > 0.99, on, "x = {x}");
    }
    // Re-encoded copy (`forall` / `definefont`): code 65 → box.
    let mut body = font;
    body.extend_from_slice(
        b"\n/BoxFont findfont dup length dict begin { 1 index /FID ne { def } { pop pop } ifelse } forall \
/Encoding 256 array def 0 1 255 { Encoding exch /.notdef put } for Encoding 65 /box put currentdict end \
/BoxA exch definefont pop /BoxA findfont 100 scalefont setfont 0 0 moveto (AB) show\n",
    );
    let img = render(&eps(&body));
    assert!(img.get(30, 75)[3] > 0.99, "A is the box now");
    assert!(img.get(90, 75)[3] < 0.01, "B is unencoded");
}

/// An image XObject of `img` (black = true) CCITT-encoded with `k`, drawn over the page.
fn ccitt_page(img: &[Vec<bool>], k: i64, mask: bool) -> Doc {
    let (w, h) = (img[0].len(), img.len());
    let data = crate::ccitt::tests::encode(img, k);
    let kind = if mask { "/ImageMask true" } else { "/ColorSpace /DeviceGray /BitsPerComponent 1" };
    let bytes = page_pdf(
        "0 0 1 rg q 200 0 0 100 0 0 cm /Im Do Q",
        "/XObject << /Im 10 0 R >>",
        vec![(
            10,
            format!(
                "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} {kind} /Filter /CCITTFaxDecode /DecodeParms << /K {k} /Columns {w} /Rows {h} /EndOfLine {} >> >>",
                k >= 0
            ),
            Some(data),
        )],
    );
    let doc = parse(&bytes).unwrap();
    assert!(doc.skipped.is_empty(), "{:?}", doc.skipped);
    doc
}

#[test]
fn ccitt_images_and_stencil_masks() {
    // Left half black, a white bar on rows 4..6 (20×10 pixels → 10 PDF units per pixel).
    let img: Vec<Vec<bool>> = (0..10).map(|y| (0..20).map(|x| x < 10 && !(4..6).contains(&y)).collect()).collect();
    for k in [-1, 2] {
        let doc = ccitt_page(&img, k, false);
        let r = render(&doc);
        let px = |x: usize, y: usize| r.get(x as i64 * 10 + 5, y as i64 * 10 + 5);
        assert!(px(2, 2)[0] < 0.01 && px(2, 2)[3] > 0.99, "K {k}: black {:?}", px(2, 2));
        assert!(px(15, 2)[0] > 0.99, "K {k}: white {:?}", px(15, 2));
        assert!(px(2, 4)[0] > 0.99, "K {k}: the white bar {:?}", px(2, 4));
        // Stencil mask: black (sample 0) pixels paint the fill colour, the rest is clear.
        let doc = ccitt_page(&img, k, true);
        let r = render(&doc);
        let px = |x: usize, y: usize| r.get(x as i64 * 10 + 5, y as i64 * 10 + 5);
        assert!(px(2, 2)[2] > 0.99 && px(2, 2)[3] > 0.99, "K {k}: mask {:?}", px(2, 2));
        assert_eq!(px(15, 2)[3], 0.0, "K {k}");
    }
}

/// Byte-level mutations of `bytes`: truncations, flipped bytes, deleted and duplicated
/// spans (deterministic).
fn mutations(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut out = vec![];
    let n = bytes.len();
    for k in 1..24 {
        out.push(bytes[..n * k / 24].to_vec());
    }
    let mut s = 0x9E37_79B9u32;
    let mut rnd = move || {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        s
    };
    for _ in 0..60 {
        let mut b = bytes.to_vec();
        for _ in 0..1 + rnd() % 6 {
            let i = rnd() as usize % n;
            b[i] = match rnd() % 4 {
                0 => b[i] ^ 0xFF,
                1 => b'0' + (rnd() % 10) as u8,
                2 => b"[]<>()/{}% \n"[(rnd() % 12) as usize],
                _ => rnd() as u8,
            };
        }
        out.push(b);
    }
    for _ in 0..30 {
        let mut b = bytes.to_vec();
        let i = rnd() as usize % n;
        let len = (rnd() as usize % 64).min(n - i);
        if rnd() % 2 == 0 {
            b.drain(i..i + len);
        } else {
            let span = b[i..i + len].to_vec();
            b.splice(i..i, span);
        }
        out.push(b);
    }
    out
}

/// Parse and render every page of every mutation: errors are fine, panics are not.
fn survive(name: &str, bytes: &[u8]) {
    for (i, m) in mutations(bytes).into_iter().enumerate() {
        let r = std::panic::catch_unwind(|| {
            let pages = page_count(&m);
            for p in 0..pages.clamp(1, 3) {
                if let Ok(doc) = parse_page(&m, p) {
                    let (w, h) = doc.pixel_size();
                    let s = 64.0 / (w.max(h).max(1) as f64);
                    let _ = effectcraft_svg::rasterize(&doc, 64, 64, s);
                    let _ = layer_names(&doc);
                }
            }
        });
        assert!(r.is_ok(), "{name}: mutation {i} panicked");
    }
}

#[test]
fn truncated_and_corrupt_pdfs_never_panic() {
    survive("sample", &crate::tests::sample_pdf(false));
    survive("object streams", &crate::tests::sample_pdf(true));
    let mut fonts = crate::tests::square_font_objs();
    fonts.push((13, "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 >>".into(), Some(vec![255; 12])));
    survive(
        "text and images",
        &page_pdf("BT /F1 40 Tf 10 10 Td (AAA) Tj ET q 50 0 0 50 0 0 cm /Im Do Q", "/Font << /F1 10 0 R >> /XObject << /Im 13 0 R >>", fonts),
    );
    let img: Vec<Vec<bool>> = (0..8).map(|y| (0..16).map(|x| (x + y) % 3 == 0).collect()).collect();
    let data = crate::ccitt::tests::encode(&img, -1);
    survive(
        "ccitt",
        &page_pdf(
            "q 100 0 0 50 0 0 cm /Im Do Q",
            "/XObject << /Im 10 0 R >>",
            vec![(
                10,
                "<< /Type /XObject /Subtype /Image /Width 16 /Height 8 /ImageMask true /Filter /CCITTFaxDecode /DecodeParms << /K -1 /Columns 16 >> >>".into(),
                Some(data),
            )],
        ),
    );
}

#[test]
fn hostile_structures_return_errors_or_draw_nothing() {
    // Not a PDF / EPS at all, empty, and headers alone.
    for b in [&b""[..], b"%PDF-", b"%PDF-1.7\n%%EOF", b"%!PS-Adobe-3.0 EPSF-3.0\n", b"\xC5\xD0\xD3\xC6", b"hello"] {
        let _ = parse(b);
        let _ = page_count(b);
    }
    assert_eq!(parse(b"hello"), Err(Error::NotVector));
    assert_eq!(parse(b"%PDF-1.7\n%%EOF"), Err(Error::NoPages));
    // A page tree that refers to itself, a content stream that is a reference loop, deep
    // form recursion and absurd numbers.
    let objs: crate::tests::Objs = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".into(), None),
        (2, "<< /Type /Pages /Kids [2 0 R 3 0 R] /Count 1 >>".into(), None),
        (3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1e300 -1e300] /Contents 5 0 R /Resources << /XObject << /F 4 0 R >> >> >>".into(), None),
        (
            4,
            "<< /Type /XObject /Subtype /Form /BBox [0 0 1 1] /Resources << /XObject << /F 4 0 R >> >> >>".into(),
            Some(b"/F Do 1e308 1e308 m 1e308 0 l f".to_vec()),
        ),
        (5, "<< >>".into(), Some(b"/F Do q q q q Q Q Q Q Q Q 99999999999 w [1 0 0 1 0 0] cm".to_vec())),
    ];
    let bytes = crate::write::pdf(&objs, 1);
    if let Ok(doc) = parse(&bytes) {
        let _ = effectcraft_svg::rasterize(&doc, 32, 32, 1e-300);
    }
    // Images with absurd sizes and filters.
    let bytes = page_pdf(
        "/A Do /B Do /C Do /D Do",
        "/XObject << /A 10 0 R /B 11 0 R /C 12 0 R /D 13 0 R >>",
        vec![
            (10, "<< /Subtype /Image /Width 100000 /Height 100000 /BitsPerComponent 8 /ColorSpace /DeviceRGB >>".into(), Some(vec![0; 4])),
            (11, "<< /Subtype /Image /Width 4 /Height 4 /BitsPerComponent 7 /ColorSpace /DeviceRGB >>".into(), Some(vec![0; 4])),
            (
                12,
                "<< /Subtype /Image /Width 4 /Height 4 /BitsPerComponent 1 /ImageMask true /Filter /CCITTFaxDecode /DecodeParms << /K -1 /Columns 0 >> >>"
                    .into(),
                Some(vec![0xFF; 4]),
            ),
            (13, "<< /Subtype /Image /Width 4 /Height 4 /BitsPerComponent 8 /ColorSpace [/Indexed /DeviceRGB 300 <00>] >>".into(), Some(vec![9; 16])),
        ],
    );
    let doc = parse(&bytes).unwrap();
    let _ = render(&doc);
    assert!(!doc.skipped.is_empty());
}

#[test]
fn inline_image_with_absurd_dimensions_falls_back_to_ei_scan() {
    // `/W 5000000000000000000` overflows the row math (`* bpc` alone exceeds usize::MAX):
    // `inline_len` must return `None` (scan for `EI`) instead of overflowing; the oversized
    // image itself is then refused by size.
    let bytes = page_pdf("q 10 0 0 10 0 0 cm BI /W 5000000000000000000 /H 100 /CS /G /BPC 8 ID \0 EI Q", "", vec![]);
    let doc = parse(&bytes).unwrap();
    let _ = render(&doc);
    assert!(!doc.skipped.is_empty());
    // A length just under `usize::MAX` passes the row math; past byte 4096 of the content the
    // caller's `start + len` would then overflow.
    let content = format!("{}q 10 0 0 10 0 0 cm BI /W 2305843009213693440 /H 8 /CS /G /BPC 8 ID \0 EI Q", " ".repeat(5000));
    let doc = parse(&page_pdf(&content, "", vec![])).unwrap();
    let _ = render(&doc);
}

#[test]
fn smask_with_absurd_bpc_is_ignored_not_fatal() {
    // `/BitsPerComponent 32` in a soft mask: `1u32 << bpc` must neither panic (debug)
    // nor mistranslate samples into alpha (release); the mask is treated as absent.
    let bytes = page_pdf(
        "q 2 0 0 2 0 0 cm /Im Do Q",
        "/XObject << /Im 10 0 R >>",
        vec![
            (
                10,
                "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /SMask 11 0 R >>".into(),
                Some(vec![0x80; 4]),
            ),
            (11, "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 32 >>".into(), Some(vec![0xFF; 16])),
        ],
    );
    let doc = parse(&bytes).unwrap();
    let img = render(&doc);
    assert!(coverage(&img, 0, 0, 200, 100) > 0.0, "image still draws, opaque");
}

#[test]
fn truncated_and_corrupt_eps_never_panic() {
    let eps = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 100 100\n\
/sq { newpath 0 0 moveto 10 0 lineto 10 10 lineto closepath } bind def\n\
1 0 0 setrgbcolor 0 1 9 { gsave dup 10 mul 0 translate sq fill grestore } for\n\
/Helvetica findfont 12 scalefont setfont 10 50 moveto (Hello) show\n\
[1 2] 0 setdash 0 0 moveto 100 100 lineto stroke\n\
1 1 1 { pop } repeat { exit } loop 0 0 50 0 360 arc closepath eofill\n%%EOF\n";
    survive("eps", eps);
    // Stack underflow, unbalanced procedures, runaway loops and huge repeats.
    for prog in [
        &b"pop pop pop add mul def"[..],
        b"{ { { { {",
        b"} } ] >> )",
        b"{ } loop",
        b"0 1 1e9 { pop } for",
        b"1e9 { 1 } repeat",
        b"/a { a } def a",
        b"(unterminated",
        b"<abc",
        b"100 100 scale 0 0 moveto 1e308 1e308 lineto stroke",
    ] {
        let mut b = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 10 10\n".to_vec();
        b.extend_from_slice(prog);
        let r = std::panic::catch_unwind(|| {
            if let Ok(doc) = parse(&b) {
                let _ = effectcraft_svg::rasterize(&doc, 10, 10, 1.0);
            }
        });
        assert!(r.is_ok(), "{}", String::from_utf8_lossy(prog));
    }
}

/// Parses `body` after the header [`eps`] adds, on a thread of its own, and fails the test when
/// parsing takes more than 20 s.
fn eps_soon(body: &str) -> Doc {
    let mut b = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 200 100\n".to_vec();
    b.extend_from_slice(body.as_bytes());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(parse(&b)).ok());
    rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap_or_else(|_| panic!("parsing {body} did not finish")).unwrap()
}

#[test]
fn arcs_with_huge_angles_end_at_their_second_angle() {
    use kurbo::{Point, Rect, Shape as _};
    // `arc` raises its second angle by multiples of 360 until it is at least the first, and
    // `arcn` lowers it until it is at most the first (PostScript Language Reference §8.2),
    // however large the angles: the arc starts at the first angle's remainder after whole turns
    // and ends at the second angle, the new current point. 10^18 and 10^308 are written in
    // digits: the tokenizer reads no exponents.
    let (e18, e308) = (format!("1{}", "0".repeat(18)), format!("1{}", "0".repeat(308)));
    // `at(deg)` is the point at `deg` degrees on the circle of radius 10 around (50, 50), in
    // document pixels.
    let at = |deg: f64| Point::new(50.0 + 10.0 * deg.to_radians().cos(), 50.0 - 10.0 * deg.to_radians().sin());
    let near = |a: Rect, b: Rect| [(a.x0, b.x0), (a.y0, b.y0), (a.x1, b.x1), (a.y1, b.y1)].iter().all(|(x, y)| (x - y).abs() < 0.05);
    // Each program is listed with the remainders of its first and second angles after whole
    // turns, and whether its sweep is more than 1,024 turns (a skip note is recorded, and the arc
    // still goes around the whole circle).
    for (body, first, second, whole) in [
        (format!("50 50 10 {e18} 0 arc"), 280.0, 0.0, false),
        (format!("50 50 10 {e308} 0 arc"), 296.0, 0.0, false),
        (format!("50 50 10 0 {e18} arcn"), 0.0, 280.0, false),
        (format!("50 50 10 0 {e308} arcn"), 0.0, 296.0, false),
        (format!("50 50 10 0 {e18} arc"), 0.0, 280.0, true),
        (format!("50 50 10 0 {e308} arc"), 0.0, 296.0, true),
        (format!("50 50 10 {e18} 0 arcn"), 280.0, 0.0, true),
        (format!("50 50 10 {e308} 0 arcn"), 296.0, 0.0, true),
    ] {
        let doc = eps_soon(&format!("newpath {body} currentpoint stroke 1 1 rectfill"));
        let skipped: &[&str] = if whole { &["arc (too many turns)"] } else { &[] };
        assert_eq!(doc.skipped, skipped, "{body}");
        let shapes = doc.flatten();
        assert_eq!(shapes.len(), 2, "{body}");
        let bounds = |i: usize| (shapes[i].0 * shapes[i].2.geom.to_path()).bounding_box();
        // An arc within one quarter of the circle is spanned by its endpoints.
        let (a, b) = (at(first), at(second));
        let arc = if whole { Rect::new(40.0, 40.0, 60.0, 60.0) } else { Rect::from_points(a, b) };
        assert!(near(bounds(0), arc), "{body}: {:?}", bounds(0));
        // The second shape is the square drawn at the current point.
        assert!(near(bounds(1), Rect::new(b.x, b.y - 1.0, b.x + 1.0, b.y)), "{body}: {:?}", bounds(1));
    }
    // Sweeps of up to 1,024 turns are drawn whole: five turns counterclockwise and three
    // clockwise wind around the disk twice, and a nonzero fill covers it.
    let doc = eps_soon("50 50 10 0 1800 arc 50 50 10 0 -1080 arcn fill");
    assert!(doc.skipped.is_empty(), "{:?}", doc.skipped);
    let img = render(&doc);
    assert!(img.get(50, 50)[3] > 0.99, "{:?}", img.get(50, 50));
    // A longer sweep keeps the parity of its turns: 5 × 10^18 degrees is an even number of whole
    // turns and 320 degrees, so an even-odd fill covers the center of the disk.
    let doc = eps_soon("50 50 10 0 5000000000000000000 arc eofill");
    assert_eq!(doc.skipped, ["arc (too many turns)"]);
    let img = render(&doc);
    assert!(img.get(50, 50)[3] > 0.99, "{:?}", img.get(50, 50));
}

/// Parses `body` after a square through [`eps_soon`]: the square stays, and the program stops at
/// the operation limit.
fn runs_out_of_budget(body: &str) {
    let doc = eps_soon(&format!("0 0 10 10 rectfill {body}"));
    assert_eq!(doc.flatten().len(), 1, "{body}: {:?}", doc.skipped);
    assert_eq!(doc.skipped, ["PostScript (operation limit)"], "{body}");
}

#[test]
fn paths_made_in_a_loop_run_out_of_the_budget() {
    // Each curve, rectangle element and glyph outline element an operator makes counts against the
    // operation budget: `arc` at a radius of 2.2 × 10^18 makes about 6,800 curves a call,
    // `rectclip` with an array of 2,000 rectangles makes 10,000 elements, and `charpath` makes the
    // outlines of 1,000 H's.
    for body in [
        "{ newpath 0 0 2200000000000000000 0 1440 arc } loop",
        "/a 8000 array def 0 1 7999 { a exch 0 put } for { gsave a rectclip grestore } loop",
        "/Helvetica findfont 10 scalefont setfont /s 1000 string def 0 1 999 { s exch 72 put } for \
         { newpath 0 0 moveto s false charpath } loop",
    ] {
        runs_out_of_budget(body);
    }
}

#[test]
fn paths_read_or_copied_in_a_loop_run_out_of_the_budget() {
    // `pathbbox` reads each element of the current path, and `gsave`, `save` and `clip` copy it:
    // each element counts against the operation budget. The path has 100,001 elements.
    let path = "newpath 0 0 moveto 0 1 99999 { pop 1 0 rlineto } for";
    for body in ["{ pathbbox pop pop pop pop } loop", "{ gsave grestore } loop", "{ save restore } loop", "{ gsave clip grestore } loop"] {
        runs_out_of_budget(&format!("{path} {body}"));
    }
}

#[test]
fn nested_loops_run_out_of_the_budget() {
    // Each pass of `loop`, `repeat`, `for` and `forall` counts against the operation budget, and
    // so does each item of a procedure that is not a name. `clear` empties the operand stack that
    // the passes fill.
    let literals = format!("{{ {} clear }} loop", "0 ".repeat(100_000));
    for body in [
        "{ {} loop } loop",
        "{ 1000000 {} repeat } loop",
        "{ 0 1 999999 {} for clear } loop",
        "/s 1000000 string def { s {} forall clear } loop",
        "/a 1000000 array def { a {} forall clear } loop",
        "/d 1 dict def 0 1 99999 { d exch 0 put } for { d {} forall clear } loop",
        literals.as_str(),
    ] {
        runs_out_of_budget(body);
    }
}

#[test]
fn paths_stop_at_the_path_limit() {
    // A path holds at most 1,048,576 elements. An operator that would add more stops the program:
    // the square drawn before it stays, and the square after it is left out.
    for body in [
        "newpath 0 0 moveto 1100 { 1000 { 1 0 rlineto } repeat } repeat",
        "newpath 0 0 moveto 0 0 0 0 0 0 1100 { 1000 { 6 copy rcurveto } repeat } repeat",
        "newpath 0 0 moveto 1100 { 1000 { closepath } repeat } repeat",
        // 1,024 turns at a radius of 2 × 10^17: about 1,171,000 curves.
        "newpath 0 0 200000000000000000 0 368640 arc",
        // At a radius of 10^300, kurbo divides the arc into more curves than a usize can count.
        "newpath 0 0 10 300 exp 0 90 arc",
        // The outlines of 100,000 H's, 13 elements each.
        "/Helvetica findfont 10 scalefont setfont /s 100000 string def 0 1 99999 { s exch 72 put } for \
         0 0 moveto s false charpath",
        // The same outlines shown: the text path is bounded like the current path.
        "/Helvetica findfont 10 scalefont setfont /s 100000 string def 0 1 99999 { s exch 72 put } for \
         0 0 moveto s show",
        // 210,000 rectangles of five elements each.
        "/a 840000 array def 0 1 839999 { a exch 0 put } for a rectfill",
    ] {
        let doc = eps_soon(&format!("0 0 10 10 rectfill {body} 20 20 10 10 rectfill"));
        assert_eq!(doc.flatten().len(), 1, "{body}: {:?}", doc.skipped);
        assert_eq!(doc.skipped, ["PostScript (path limit)"], "{body}");
    }
    // A `moveto` replaces a `moveto` just before it (PostScript Language Reference §8.2, `moveto`),
    // and so does the current point that `show` sets, so 550,000 pieces of text placed with
    // `moveto` and `show` leave a path of one element.
    let doc = eps_soon("/Helvetica findfont 10 scalefont setfont 550 { 1000 { 0 0 moveto ( ) show } repeat } repeat 0 0 10 10 rectfill");
    assert!(doc.skipped.is_empty(), "{:?}", doc.skipped);
    assert_eq!(doc.flatten().len(), 1);
}

#[test]
fn copies_past_the_operand_limit_copy_nothing() {
    // `count copy` doubles the operand stack: 40 doublings would be 2^40 values. A copy that would
    // pass the operand limit (100,000) copies nothing, so the program runs on to its end.
    let doc = eps_soon("0 0 10 10 rectfill 1 40 { count copy } repeat clear 20 20 10 10 rectfill");
    assert!(doc.skipped.is_empty(), "{:?}", doc.skipped);
    assert_eq!(doc.flatten().len(), 2);
}

#[test]
fn storage_made_in_a_loop_runs_out_of_the_budget() {
    // Each value of an array and each eight bytes of a string count as an operation when they
    // are made, so a loop keeping large arrays or strings spends the budget, not the memory.
    for body in ["/a 1000 array def 0 1 999 { a exch 1000000 array put } for", "/a 1000 array def 0 1 999 { a exch 10000000 string put } for"] {
        runs_out_of_budget(body);
    }
}

#[test]
fn groups_stop_nesting_at_the_depth_limit() {
    // Every `rectclip` opens a clipping group inside the last: past 256 open groups the group is
    // dropped (and noted), and what is drawn inside goes to the open one.
    let doc = eps_soon("300 { 0 0 100 100 rectclip } repeat 0 0 10 10 rectfill");
    assert_eq!(doc.skipped, ["group nesting limit"]);
    assert_eq!(doc.flatten().len(), 1);
}

#[test]
fn bounding_box_comments_are_scanned_once() {
    // A rejected `%%BoundingBox:` comment is not scanned again from each later marker on its
    // line: 20,000 markers on one line would otherwise take quadratic work.
    let mut src = b"%!PS-Adobe-3.0 EPSF-3.0\n".to_vec();
    // Keep the valid comment inside craft-eps's bounded header window.
    src.extend_from_slice("%%BoundingBox: x ".repeat(3_000).as_bytes());
    src.extend_from_slice(b"\n%%BoundingBox: 0 0 50 50\n0 0 10 10 rectfill\n");
    let doc = parse(&src).unwrap();
    assert_eq!((doc.width, doc.height), (50.0, 50.0));
    assert_eq!(doc.flatten().len(), 1);
}

#[test]
fn pdf_paths_stop_at_the_path_limit() {
    // A content stream's current path holds at most 1,048,576 elements: `re` (five elements each)
    // and `h` stop the stream at the limit, and the square painted before it stays.
    for (op, n) in [("0 0 1 1 re ", 210_000), ("h ", 1_100_000)] {
        let doc = parse(&page_pdf(&format!("0 0 10 10 re f 0 0 m {} f 20 20 10 10 re f", op.repeat(n)), "", vec![])).unwrap();
        assert_eq!(doc.flatten().len(), 1, "{op}: {:?}", doc.skipped);
        assert_eq!(doc.skipped, ["content (path limit)"], "{op}");
    }
}

#[test]
fn closing_an_empty_path_is_a_no_op() {
    // "s", "b" and "b*" closed the path without a current point (kurbo asserts on that).
    for ops in ["s", "b", "b*", "0 0 m 50 0 l 50 50 l b s b*", "f s 10 10 m 20 20 l s"] {
        let doc = parse(&page_pdf(ops, "", vec![])).unwrap();
        let _ = render(&doc);
    }
}

#[test]
fn postscript_radix_numbers_outside_2_to_36_are_not_numbers() {
    // `0#7` asked `i64::from_str_radix` for radix 0, which panics (found by fuzzing).
    for n in ["0#7", "1#1", "37#1", "99999999999#1", "16#FF"] {
        let src = format!("%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 100 100\n{n} pop 0 0 moveto 10 10 lineto stroke\n");
        let _ = parse(src.as_bytes());
    }
}

#[test]
fn extreme_page_indices_have_a_printable_error() {
    let text = Error::PageOutOfRange(usize::MAX).to_string();
    assert!(text.starts_with("the PDF has no page "));
}

#[test]
fn postscript_idiv_and_mod_of_i64_min_by_minus_one_give_zero() {
    // `i64::MIN / -1` and `i64::MIN % -1` overflow, and `/` and `%` panic on them in debug and
    // release builds. `as i64` turns any dividend at or below -2^63 into `i64::MIN` and turns
    // a divisor of -1.5 into -1.
    for (prog, want) in [
        ("-9223372036854775808 -1 idiv", 0),
        ("-9223372036854775808 -1 mod", 0),
        ("-99999999999999999999 -1.5 idiv", 0),
        ("2 63 exp neg -1 mod", 0),
        // The result is 0 for a divisor that truncates to 0. Other quotients are truncated
        // toward zero, and a remainder has the sign of the dividend.
        ("7 0 idiv", 0),
        ("7 0.5 mod", 0),
        ("-7 2 idiv", -3),
        ("-7 2 mod", -1),
    ] {
        let doc = eps(format!("{prog} {want} eq {{ 0 0 10 10 rectfill }} if\n").as_bytes());
        assert_eq!(shape_names(&doc).len(), 1, "{prog}");
    }
}

#[test]
fn eps_unembedded_reencoded_accent_uses_bundled_glyph() {
    let doc = eps(b"/Helvetica findfont dup length dict begin {1 index /FID ne {def} {pop pop} ifelse} forall /Encoding 256 array def 0 1 255 {Encoding exch /.notdef put} for Encoding 65 /eacute put currentdict end /Accent exch definefont 40 scalefont setfont 10 30 moveto (A) show\n");
    assert_eq!(shape_names(&doc), vec!["Text: é"]);
    let reference = parse(&page_pdf(
        "BT /F1 40 Tf 10 30 Td <E9> Tj ET",
        "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> >>",
        vec![],
    ))
    .unwrap();
    let (a, b) = (render(&doc), render(&reference));
    let (ia, ib) = (coverage(&a, 0, 0, 200, 100), coverage(&b, 0, 0, 200, 100));
    assert!(ia > 50.0 && (ia - ib).abs() < 1.0, "EPS accent {ia} vs PDF accent {ib}");
    assert_eq!(ink_x(&a), ink_x(&b));
}

#[test]
fn eps_images_are_drawn() {
    // Hexadecimal data read by a procedure; the program goes on after it.
    let doc = eps(b"gsave 100 50 scale 2 1 8 [2 0 0 -1 0 1] { currentfile 6 string readhexstring pop } false 3 colorimage\nFF0000 00FF00\ngrestore 0 0 1 setrgbcolor 150 0 10 10 rectfill\n");
    let img = render(&doc);
    let (red, green) = (img.get(25, 75), img.get(75, 75));
    assert!(red[0] > 0.9 && red[1] < 0.1 && red[3] > 0.99, "{red:?}");
    assert!(green[1] > 0.9 && green[0] < 0.1 && green[3] > 0.99, "{green:?}");
    assert!(img.get(155, 95)[2] > 0.99, "drawing continues after the image data");

    // A stencil paints the current colour where its sample is 0.
    let doc = eps(b"1 0 0 setrgbcolor 100 50 scale 2 1 false [2 0 0 -1 0 1] {<40>} imagemask\n");
    let img = render(&doc);
    assert!(img.get(25, 75)[0] > 0.9 && img.get(25, 75)[3] > 0.9, "{:?}", img.get(25, 75));
    assert_eq!(img.get(75, 75)[3], 0.0);
}

#[test]
fn cmyk_converts_as_the_measured_chart_does() {
    // Measured from After Effects' rendering of a CMYK chart, within 3 of 255.
    for (cmyk, want) in [
        ([0.0, 0.0, 0.0, 0.0], [255.0, 255.0, 255.0]),
        ([0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0]),
        ([0.0, 0.25, 0.0, 0.0], [255.0, 205.0, 229.0]),
        ([0.0, 0.1, 0.0, 0.0], [255.0, 235.0, 244.0]),
    ] {
        let got = crate::color::cmyk_to_rgb(cmyk[0], cmyk[1], cmyk[2], cmyk[3]).map(|v| v * 255.0);
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() < 3.0, "{cmyk:?}: {got:?} vs {want:?}");
        }
    }
}

#[test]
fn a_prolog_keeps_the_built_in_cmyk_conversion() {
    // The idiom of Illustrator's EPS prolog: define the operator only when it does not exist.
    let doc = eps(b"/setcmykcolor where { pop } { /setcmykcolor { pop pop pop pop 0 1 0 setrgbcolor } def } ifelse 0 1 1 0 setcmykcolor 0 0 10 10 rectfill\n");
    let c = render(&doc).get(5, 95);
    assert!(c[0] > 0.9 && c[1] < 0.3, "{c:?}");
    let doc = eps(b"0.1 0.2 0.3 0.4 setcmykcolor currentcmykcolor 0.4 eq exch 0.3 eq and exch 0.2 eq and exch 0.1 eq and { 0 0 10 10 rectfill } if\n");
    assert_eq!(shape_names(&doc).len(), 1);
}

#[test]
fn eps_restore_undoes_dictionary_changes() {
    // Illustrator's prolog counts graphics states in a dictionary and relies on `restore` to
    // take the count back down.
    let doc = eps(b"/w 10 def /d 1 dict def d /v 1 put save /w 40 def d /v 2 put restore 0 0 w 10 rectfill d /v get 1 eq { 100 0 10 10 rectfill } if\n");
    let img = render(&doc);
    assert_eq!(img.get(20, 95)[3], 0.0, "w is 10 again");
    assert!(img.get(5, 95)[3] > 0.99);
    assert!(img.get(105, 95)[3] > 0.99, "d's entry is 1 again");
}

/// Parses `bytes` on a thread of its own, and fails the test when parsing takes more than 20 s.
fn pdf_soon(bytes: Vec<u8>) -> Result<Doc, Error> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(parse(&bytes)).ok());
    rx.recv_timeout(std::time::Duration::from_secs(20)).expect("parsing did not finish")
}

#[test]
fn a_fanning_out_page_tree_is_walked_within_the_visit_budget() {
    // Three levels of Pages nodes each listing the next one 1,000 times: 10^9 visits (each
    // copying the inherited resources) within the depth limit. The walk stops at 100,000.
    let kids = |n: u32| format!("<< /Type /Pages /Kids [{}] /Count 1 >>", format!("{n} 0 R ").repeat(1000));
    let objs = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".into(), None),
        (2, format!("<< /Type /Pages /Kids [{}] /Count 1 /Resources << /Font << >> >> >>", "3 0 R ".repeat(1000)), None),
        (3, kids(4), None),
        (4, kids(5), None),
        (5, "<< /Type /Page /Parent 4 0 R /MediaBox [0 0 200 100] /Contents 6 0 R >>".into(), None),
        (6, "<< >>".into(), Some(b"0 0 10 10 re f".to_vec())),
    ];
    let doc = pdf_soon(pdf(&objs, 1)).unwrap();
    assert_eq!(doc.flatten().len(), 1);
}

#[test]
fn saved_states_past_the_limit_are_not_kept() {
    // `q` keeps at most 4,096 states (each copy keeps the dash array): past it the state is not
    // saved (noted), the stream goes on, and the `Q`s of the states that were kept restore them.
    let content = format!("[1 2] 0 d {}1 0 0 rg 20 20 10 10 re f {}40 40 10 10 re f", "q ".repeat(5000), "Q ".repeat(5000));
    let doc = parse(&page_pdf(&content, "", vec![])).unwrap();
    assert_eq!(doc.skipped, ["content (nesting limit)"]);
    let img = render(&doc);
    assert!(img.get(25, 75)[0] > 0.99, "the square inside the states draws: {:?}", img.get(25, 75));
    assert!(img.get(45, 55)[0] < 0.01 && img.get(45, 55)[3] > 0.99, "the outermost Q restores black: {:?}", img.get(45, 55));
}

#[test]
fn a_page_tree_node_reached_twice_shares_its_resources() {
    let objs = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".into(), None),
        (2, "<< /Type /Pages /Kids [3 0 R 3 0 R] /Count 2 >>".into(), None),
        (3, "<< /Type /Pages /Kids [4 0 R] /Count 1 /Resources << /Font << >> >> >>".into(), None),
        (4, "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 10 10] >>".into(), None),
    ];
    let file = crate::object::File::parse(&pdf(&objs, 1)).unwrap();
    let pages = crate::page::page_tree(&file).pages;
    let [a, b] = pages.as_slice() else { panic!("two pages, got {}", pages.len()) };
    assert!(std::rc::Rc::ptr_eq(&a.resources, &b.resources), "the resources are copied once");
}

#[test]
fn page_tree_entries_that_are_not_nodes_spend_the_visit_budget() {
    // After its one page the tree has sixteen levels each listing the next twice, down to a node
    // of 60,000 number entries: billions of entries are inspected unless each one is charged.
    let mut objs: Vec<(u32, String, Option<Vec<u8>>)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".into(), None),
        (2, "<< /Type /Pages /Kids [20 0 R 3 0 R] /Count 2 >>".into(), None),
        (20, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] >>".into(), None),
    ];
    for n in 3..19 {
        objs.push((n, format!("<< /Type /Pages /Kids [{0} 0 R {0} 0 R] /Count 1 >>", n + 1), None));
    }
    objs.push((19, format!("<< /Type /Pages /Kids [{}] /Count 1 >>", "0 ".repeat(60_000)), None));
    assert!(pdf_soon(pdf(&objs, 1)).is_ok());
}

#[test]
fn image_masks_count_against_the_page_pixel_budget() {
    // Five 1x1 images share an 8192x8192 soft mask: 320 Mi mask pixels pass the page's 256 Mi.
    let mut objs =
        vec![(20, "<< /Type /XObject /Subtype /Image /Width 8192 /Height 8192 /ColorSpace /DeviceGray /BitsPerComponent 8 >>".into(), Some(vec![255]))];
    let mut names = String::new();
    let mut content = String::new();
    for i in 0..5u32 {
        objs.push((
            10 + i,
            "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /SMask 20 0 R >>".into(),
            Some(vec![0]),
        ));
        names.push_str(&format!("/Im{i} {} 0 R ", 10 + i));
        content.push_str(&format!("/Im{i} Do "));
    }
    let doc = pdf_soon(page_pdf(&content, &format!("/XObject << {names}>>"), objs)).unwrap();
    assert!(doc.skipped.iter().any(|s| s == "image (page pixel limit)"), "{:?}", doc.skipped);
}

#[test]
fn a_type3_procedure_the_budget_cannot_pay_for_is_not_read() {
    // A 64 KiB procedure shown 100,000 times would be 6.5 GB of scanning: the text stops once
    // the operation budget cannot pay for the next glyph.
    let mut proc_ = vec![b' '; 64 << 10];
    proc_.extend_from_slice(b"100 0 d0 0 0 100 100 re f");
    let font = "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 100 100] /FontMatrix [0.01 0 0 0.01 0 0] /CharProcs << /sq 11 0 R >> /Encoding << /Type /Encoding /Differences [65 /sq] >> /FirstChar 65 /LastChar 65 /Widths [100] >>";
    let content = format!("BT /F1 1 Tf ({}) Tj ET", "A".repeat(100_000));
    let doc = pdf_soon(page_pdf(&content, "/Font << /F1 10 0 R >>", vec![(10, font.into(), None), (11, "<< >>".into(), Some(proc_))])).unwrap();
    assert!(doc.skipped.iter().any(|s| s == "content (operation limit)"), "{:?}", doc.skipped);
}

#[test]
fn text_stops_at_the_path_limit() {
    // The outlines of 100,000 H's (13 elements each) pass the path limit: the text is left out
    // (noted), and the square after it is still painted.
    let content = format!("BT /F1 10 Tf ({}) Tj ET 20 20 10 10 re f", "H".repeat(100_000));
    let doc = pdf_soon(page_pdf(&content, "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>", vec![])).unwrap();
    assert_eq!(doc.skipped, ["text (path limit)"]);
    assert_eq!(doc.flatten().len(), 1);
}

#[test]
fn an_image_placed_twice_is_decoded_once() {
    let objs = vec![(10, "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 >>".into(), Some(vec![255; 12]))];
    let doc = parse(&page_pdf("q 50 0 0 50 0 0 cm /Im1 Do Q q 50 0 0 50 100 0 cm /Im1 Do Q", "/XObject << /Im1 10 0 R >>", objs)).unwrap();
    assert!(doc.skipped.is_empty(), "{:?}", doc.skipped);
    let images: Vec<_> = doc.root.children.iter().flat_map(|n| if let Node::Group(g) = n { g.children.iter().collect() } else { vec![] }).collect();
    let [Node::Image(a), Node::Image(b)] = images.as_slice() else { panic!("two images: {images:?}") };
    assert!(std::sync::Arc::ptr_eq(&a.rgba, &b.rgba), "the second placement shares the first's pixels");
}

#[test]
fn a_tiling_pattern_is_charged_for_every_tile_it_copies() {
    // A cell of 8,000 squares copied into 2,704 tiles would be 21.6 million nodes: more than the
    // operation budget, so the fill is left out (noted) rather than expanded.
    let cell = "0 0 1 1 re f ".repeat(8_000).into_bytes();
    let doc = pdf_soon(page_pdf(
        "/Pattern cs /P1 scn 0 0 50 50 re f",
        "/Pattern << /P1 10 0 R >>",
        vec![(10, "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1 /Resources << >> >>".into(), Some(cell))],
    ))
    .unwrap();
    assert_eq!(doc.skipped, ["tiling pattern (operation limit)"]);
}

#[test]
fn a_tiling_pattern_is_charged_for_images_it_copies() {
    // The cell holds 8,000 image placements, which are not shapes: each tile still copies them.
    let cell = "/Im1 Do ".repeat(8_000).into_bytes();
    let doc = pdf_soon(page_pdf(
        "/Pattern cs /P1 scn 0 0 50 50 re f",
        "/Pattern << /P1 10 0 R >>",
        vec![
            (
                10,
                "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1 /Resources << /XObject << /Im1 11 0 R >> >> >>"
                    .into(),
                Some(cell),
            ),
            (11, "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 >>".into(), Some(vec![255])),
        ],
    ))
    .unwrap();
    assert_eq!(doc.skipped, ["tiling pattern (operation limit)"]);
}

#[test]
fn an_image_with_a_named_colour_space_is_not_shared_between_resource_dictionaries() {
    fn images<'a>(g: &'a effectcraft_svg::Group, out: &mut Vec<&'a effectcraft_svg::Image>) {
        for n in &g.children {
            match n {
                Node::Group(g) => images(g, out),
                Node::Image(i) => out.push(i),
                Node::Shape(_) => {}
            }
        }
    }
    let form = |space: &str| {
        format!("<< /Type /XObject /Subtype /Form /BBox [0 0 200 100] /Resources << /XObject << /Im 10 0 R >> /ColorSpace << /CS1 /{space} >> >> >>")
    };
    let objs = vec![
        (10, "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /CS1 /BitsPerComponent 8 >>".into(), Some(vec![10, 20, 30])),
        (11, form("DeviceGray"), Some(b"/Im Do".to_vec())),
        (12, form("DeviceRGB"), Some(b"/Im Do".to_vec())),
    ];
    let doc = parse(&page_pdf("/FA Do /FB Do", "/XObject << /FA 11 0 R /FB 12 0 R >>", objs)).unwrap();
    let mut found = vec![];
    images(&doc.root, &mut found);
    assert_eq!(found.len(), 2, "{:?}", doc.skipped);
    assert_ne!(found[0].rgba, found[1].rgba, "each placement is decoded with its own colour space");
}

#[test]
fn an_image_with_a_named_base_inside_an_array_is_not_shared_between_resource_dictionaries() {
    fn images<'a>(g: &'a effectcraft_svg::Group, out: &mut Vec<&'a effectcraft_svg::Image>) {
        for n in &g.children {
            match n {
                Node::Group(g) => images(g, out),
                Node::Image(i) => out.push(i),
                Node::Shape(_) => {}
            }
        }
    }
    let form = |space: &str| {
        format!("<< /Type /XObject /Subtype /Form /BBox [0 0 200 100] /Resources << /XObject << /Im 10 0 R >> /ColorSpace << /CS1 /{space} >> >> >>")
    };
    let objs = vec![
        (10, "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace [/Indexed /CS1 0 <0A141E>] /BitsPerComponent 8 >>".into(), Some(vec![0])),
        (11, form("DeviceGray"), Some(b"/Im Do".to_vec())),
        (12, form("DeviceRGB"), Some(b"/Im Do".to_vec())),
    ];
    let doc = parse(&page_pdf("/FA Do /FB Do", "/XObject << /FA 11 0 R /FB 12 0 R >>", objs)).unwrap();
    let mut found = vec![];
    images(&doc.root, &mut found);
    assert_eq!(found.len(), 2, "{:?}", doc.skipped);
    assert_ne!(found[0].rgba, found[1].rgba, "each placement is decoded with its own colour space");
}

#[test]
fn a_tiling_pattern_is_charged_for_the_clip_geometry_its_tiles_copy() {
    // The cell is one group whose clip path has 8,000 segments; each of the 2,704 tiles copies
    // that path, which is more than the operation budget although the cell holds three nodes.
    let clip: String = (0..8_000).map(|i| format!("{} {} l ", i % 7, i % 5)).collect();
    let cell = format!("q 0 0 m {clip} h W n 0 0 1 1 re f Q").into_bytes();
    let doc = pdf_soon(page_pdf(
        "/Pattern cs /P1 scn 0 0 50 50 re f",
        "/Pattern << /P1 10 0 R >>",
        vec![(10, "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1 /Resources << >> >>".into(), Some(cell))],
    ))
    .unwrap();
    assert_eq!(doc.skipped, ["tiling pattern (operation limit)"]);
}

#[test]
fn a_form_stopped_at_the_q_limit_restores_the_state_it_was_entered_with() {
    // The form saves 4,100 states (past the limit of 4,096) after setting a blue fill; the page's
    // red fill must be back once the form is left, not the form's last saved state.
    let form = format!("0 0 1 rg {}", "q ".repeat(4_100)).into_bytes();
    let doc = pdf_soon(page_pdf(
        "1 0 0 rg /Fm Do 0 0 10 10 re f",
        "/XObject << /Fm 10 0 R >>",
        vec![(10, "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << >> >>".into(), Some(form))],
    ))
    .unwrap();
    fn last_fill(g: &effectcraft_svg::Group, out: &mut Option<[f64; 3]>) {
        for n in &g.children {
            match n {
                effectcraft_svg::Node::Group(g) => last_fill(g, out),
                effectcraft_svg::Node::Shape(s) => {
                    if let Some(effectcraft_svg::Paint::Color(c)) = &s.fill {
                        *out = Some(*c);
                    }
                }
                effectcraft_svg::Node::Image(_) => {}
            }
        }
    }
    let mut fill = None;
    last_fill(&doc.root, &mut fill);
    assert_eq!(fill, Some([1.0, 0.0, 0.0]));
    assert!(doc.skipped.iter().any(|s| s.contains("nesting limit")), "{:?}", doc.skipped);
}
