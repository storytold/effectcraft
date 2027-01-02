//! A small committed text project (`tests/fixtures/text-synthetic.aep`), so the text animator
//! Stroke Opacity and the Source Text expression are checked without the external corpus, on
//! import and through an export and a second import (#3170).
//!
//! The project was made in After Effects 2026 with the working space set to None: one composition
//! `C` (64x48, 25 fps, 2 s) with two text layers. `T` holds `Hi` (Arial, 20 px, a blue 2 px
//! stroke), the Source Text expression `text.sourceText + "!"` (enabled), an animator `Stroke`
//! with Stroke Opacity 40 % and an animator `Keyed` with Stroke Opacity keyed 0 % at 0 s and
//! 100 % at 1 s. `Off` holds `Off` and the Source Text expression `"X"`, disabled. Nothing After
//! Effects wrote was changed.

use effectcraft_aep::import::{ImportOptions, ImportResult, LossCategory, import};
use effectcraft_aep::{AepFile, Body, Chunk, parse, write};
use effectcraft_keyframe::Value;
use effectcraft_project::{Expression, Layer, Project, PropGroup};
use effectcraft_time::{TICKS_PER_SECOND, Tick};

use crate::import::fx_inject::{tdmn, utf8};
use crate::import::helpers::{comp, visit};

const TEXT_SYNTHETIC: &[u8] = include_bytes!("../../fixtures/text-synthetic.aep");

/// Imports `bytes` with losses allowed.
fn run(bytes: &[u8]) -> (Project, ImportResult) {
    let mut project = Project::default();
    let none = |_: &str| false;
    let r = import(&mut project, bytes, &ImportOptions { allow_losses: true, ..ImportOptions::new(&none) }).expect("the project imports");
    (project, r)
}

/// The loss details of `category`.
fn losses(r: &ImportResult, category: LossCategory) -> Vec<String> {
    r.report.losses.iter().filter(|l| l.category == category).flat_map(|l| l.details.clone()).collect()
}

/// The layer `name` of composition `C`.
fn layer<'p>(p: &'p Project, r: &ImportResult, name: &str) -> &'p Layer {
    let (_, c) = comp(p, r, "C");
    c.layers.iter().find(|l| l.name == name).unwrap_or_else(|| panic!("text layer {name}"))
}

/// The text animator `name` of `l`.
fn animator<'l>(l: &'l Layer, name: &str) -> &'l PropGroup {
    l.props.group("text/animators").expect("animators").groups().find(|a| a.name == name).unwrap_or_else(|| panic!("animator {name}"))
}

/// The Source Text of `l`: its stored text and its expression.
fn source_text(l: &Layer) -> (String, Option<Expression>) {
    let p = l.props.prop("text/sourceText").expect("Source Text");
    let Value::Text(doc) = &p.value else { panic!("{:?}", p.value) };
    (doc.text.clone(), p.expr.clone())
}

/// Stroke Opacity 40 % and its keys 0 % / 100 % arrive in percent, without a loss.
#[test]
fn text_animator_stroke_opacity_is_imported_static_and_keyed() {
    let (p, r) = run(TEXT_SYNTHETIC);
    let text = losses(&r, LossCategory::TextLayers);
    assert!(!text.iter().any(|d| d.contains("Stroke Opacity")), "{text:?}");
    let t = layer(&p, &r, "T");
    // Stored as After Effects shows it: percent.
    let st = animator(t, "Stroke").prop("properties/strokeOpacity").expect("strokeOpacity");
    assert_eq!((st.value.clone(), st.keys.len()), (Value::Scalar(40.0), 0));
    let keyed = animator(t, "Keyed").prop("properties/strokeOpacity").expect("strokeOpacity");
    let keys: Vec<_> = keyed.keys.iter().map(|k| (k.time, k.value.clone())).collect();
    assert_eq!(keys, vec![(Tick::ZERO, Value::Scalar(0.0)), (Tick(TICKS_PER_SECOND), Value::Scalar(100.0))]);
}

/// Both Source Text expressions arrive with their enable switch, next to the stored text.
#[test]
fn the_source_text_expression_is_imported_enabled_and_disabled() {
    let (p, r) = run(TEXT_SYNTHETIC);
    let text = losses(&r, LossCategory::TextLayers);
    assert!(!text.iter().any(|d| d.contains("Source Text expression")), "{text:?}");
    // The stored text stays the Source Text value; the expression comes next to it.
    assert_eq!(source_text(layer(&p, &r, "T")), ("Hi".to_string(), Some(Expression { text: "text.sourceText + \"!\"".into(), enabled: true })));
    assert_eq!(source_text(layer(&p, &r, "Off")), ("Off".to_string(), Some(Expression { text: "\"X\"".into(), enabled: false })));
    assert_eq!(r.report.imported.expressions, 2);
}

/// Export and a second import keep the Source Text expressions and Stroke Opacity, unreported.
#[test]
fn stroke_opacity_and_source_text_expressions_survive_export() {
    let (p, r0) = run(TEXT_SYNTHETIC);
    let out = effectcraft_aep::export::export(&p, &effectcraft_aep::export::ExportOptions { allow_losses: true }).expect("export");
    let text: Vec<String> =
        out.report.losses.iter().filter(|l| l.category == effectcraft_aep::export::LossCategory::TextLayers).flat_map(|l| l.details.clone()).collect();
    assert!(!text.iter().any(|d| d.contains("Stroke Opacity") || d.contains("Source Text expression")), "{text:?}");
    assert_eq!(out.report.exported.expressions, 2);
    let (q, r) = run(&out.bytes);
    for name in ["T", "Off"] {
        assert_eq!(source_text(layer(&q, &r, name)), source_text(layer(&p, &r0, name)), "{name}");
    }
    let t = layer(&q, &r, "T");
    assert_eq!(animator(t, "Stroke").prop("properties/strokeOpacity").map(|p| p.value.clone()), Some(Value::Scalar(40.0)));
    let keys: Vec<_> = animator(t, "Keyed").prop("properties/strokeOpacity").expect("strokeOpacity").keys.iter().map(|k| (k.time, k.value.clone())).collect();
    assert_eq!(keys, vec![(Tick::ZERO, Value::Scalar(0.0)), (Tick(TICKS_PER_SECOND), Value::Scalar(100.0))]);
}

/// Guard: an expression whose `tdb4` flags give no state stays reported instead of imported.
#[test]
fn a_source_text_expression_with_unreadable_flags_stays_reported() {
    // `tdb4` byte 120 is 1 on a property with an expression; with 0 the expression's state is
    // unknown, so it is reported instead of imported.
    let mut file: AepFile<'_> = parse(TEXT_SYNTHETIC).expect("parse");
    visit(&mut file.chunks, &mut |c| {
        if !c.is_list(b"btds") {
            return;
        }
        for tdbs in c.children_mut().iter_mut().filter(|c| c.is_list(b"tdbs")) {
            for tdb4 in tdbs.children_mut().iter_mut().filter(|c| c.is(b"tdb4")) {
                if let Body::Data(d) = &mut tdb4.body
                    && let Some(b) = d.to_mut().get_mut(120)
                {
                    *b = 0;
                }
            }
        }
    });
    let (p, r) = run(&write(&file).expect("write"));
    let text = losses(&r, LossCategory::TextLayers);
    assert_eq!(text.iter().filter(|d| d.contains("the Source Text expression is not imported")).count(), 2, "{text:?}");
    assert_eq!(source_text(layer(&p, &r, "T")), ("Hi".to_string(), None));
}

/// Add our own stored records to the committed text project, without keeping the user's sample.
#[test]
fn text_grouping_and_expression_selector_are_imported() {
    let mut file = parse(TEXT_SYNTHETIC).expect("parse");
    visit(&mut file.chunks, &mut |c| {
        if !c.is_list(b"tdgp") {
            return;
        }
        let Body::List { children, .. } = &mut c.body else { return };
        for (name, records) in [
            (
                "ADBE Text More Options",
                vec![tdmn("ADBE Text Anchor Point Align"), text_property(&[12.0, -4.0], None), tdmn("ADBE Unmapped Text Option"), text_property(&[1.0], None)],
            ),
            (
                "ADBE Text Animator Properties",
                vec![
                    tdmn("ADBE Text Line Anchor"),
                    text_property(&[50.0], None),
                    tdmn("ADBE Text Character Replace"),
                    text_property(&[65.0], None),
                    tdmn("ADBE Text Character Range"),
                    text_property(&[1.0], None),
                ],
            ),
            (
                "ADBE Text Selectors",
                vec![
                    tdmn("ADBE Text Expressible Selector"),
                    Chunk::list(
                        *b"tdgp",
                        vec![
                            tdmn("ADBE Text Range Type2"),
                            text_property(&[2.0], None),
                            tdmn("ADBE Text Expressible Amount"),
                            text_property(&[10.0, 20.0, 30.0], Some("selectorValue * 0.5")),
                            tdmn("ADBE Group End"),
                        ],
                    ),
                ],
            ),
        ] {
            if let Some(at) = children.windows(2).position(|pair| pair[0].is(b"tdmn") && pair[0].bytes() == tdmn(name).bytes() && pair[1].is_list(b"tdgp"))
                && let Body::List { children: group, .. } = &mut children[at + 1].body
            {
                let closing = group.len().saturating_sub(1);
                group.splice(closing..closing, records);
            }
        }
    });
    let (p, r) = run(&write(&file).expect("write"));
    let t = layer(&p, &r, "T");
    let options = t.props.group("text/moreOptions").expect("More Options");
    assert_eq!(options.get("groupingAlignment").map(|p| p.value.clone()), Some(Value::Vec2([12.0, -4.0])));
    let stroke = animator(t, "Stroke");
    assert_eq!(stroke.prop("properties/lineAnchor").map(|p| p.value.clone()), Some(Value::Scalar(50.0)));
    assert_eq!(stroke.prop("properties/characterValue").map(|p| p.value.clone()), Some(Value::Scalar(65.0)));
    assert!(stroke.prop("properties/characterOffset").is_none());
    let selector = stroke.sub("selectors").expect("selectors").sub("expressionSelector").expect("Expression Selector");
    assert_eq!(selector.get("basedOn").map(|p| p.value.clone()), Some(Value::Enum(1)));
    let amount = selector.get("amount").expect("Amount");
    assert_eq!(amount.value, Value::Vec3([10.0, 20.0, 30.0]));
    assert_eq!(amount.expr.as_ref().map(|e| (e.text.as_str(), e.enabled)), Some(("selectorValue * 0.5", false)));
    let text = losses(&r, LossCategory::TextLayers);
    assert!(text.iter().any(|d| d.contains("ADBE Unmapped Text Option")), "{text:?}");
    for mapped in ["ADBE Text Anchor Point Align", "ADBE Text Line Anchor", "ADBE Text Character Replace", "ADBE Text Expressible Selector"] {
        assert!(!text.iter().any(|d| d.contains(mapped)), "{text:?}");
    }
}

/// A synthetic static `tdbs` property, with an optional disabled expression.
fn text_property(values: &[f64], expression: Option<&str>) -> Chunk<'static> {
    let mut header = vec![0; 124];
    header[..4].copy_from_slice(&[0xdb, 0x99, 0, values.len() as u8]);
    header[5] = 1;
    if expression.is_some() {
        header[76] = 1;
        header[77] = 1;
        header[119] = 1;
        header[120] = 1;
    }
    let mut data = vec![0; 40 * values.len()];
    for (field, value) in data.as_chunks_mut::<8>().0.iter_mut().zip(values) {
        field.copy_from_slice(&value.to_be_bytes());
    }
    let mut children = vec![Chunk::data(*b"tdsb", 1u32.to_be_bytes().to_vec()), Chunk::data(*b"tdb4", header), Chunk::data(*b"cdat", data)];
    children.extend(expression.map(utf8));
    Chunk::list(*b"tdbs", children)
}

/// Reads the composition timescale (`cdta` bytes 8..12) from `file`.
fn comp_timescale(file: &AepFile<'_>) -> u32 {
    let mut ts = 0u32;
    for c in &file.chunks {
        let mut stack = vec![c];
        while let Some(node) = stack.pop() {
            if node.is(b"cdta")
                && let Some(b) = node.bytes()
                && b.len() >= 12
            {
                ts = u32::from_be_bytes(b[8..12].try_into().unwrap());
                return ts;
            }
            stack.extend(node.children());
        }
    }
    ts
}

/// Builds a `LIST list` holding keyframe records at `times` (48-byte plain records).
fn source_text_key_list(times: &[i32]) -> Chunk<'static> {
    let mut lhd3 = vec![0u8; 52];
    lhd3[0..4].copy_from_slice(&0x00d0_0beeu32.to_be_bytes());
    lhd3[8..12].copy_from_slice(&(times.len() as u32).to_be_bytes());
    lhd3[16..20].copy_from_slice(&48u32.to_be_bytes());
    let mut ldat = Vec::new();
    for &t in times {
        let mut rec = vec![0u8; 48];
        rec[0..4].copy_from_slice(&t.to_be_bytes());
        rec[4] = 3;
        rec[5] = 3;
        ldat.extend(rec);
    }
    Chunk::list(*b"list", vec![Chunk::data(*b"lhd3", lhd3), Chunk::data(*b"ldat", ldat)])
}

/// Replaces the first matching UTF-16BE substring in `body` (same length).
fn replace_utf16(body: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut out = body.to_vec();
    let pos = out.windows(from.len()).position(|w| w == from).expect("UTF-16BE text present in btdk");
    out[pos..pos + to.len()].copy_from_slice(to);
    out
}

/// Replaces `tdbs`'s static value with a keyframe list at `times`.
fn animate_btds_tdbs(btds: &mut Chunk<'_>, times: &[i32]) {
    if let Some(tdbs) = btds.children_mut().iter_mut().find(|c| c.is_list(b"tdbs"))
        && let Body::List { children, .. } = &mut tdbs.body
    {
        children.retain(|c| !c.is(b"cdat") && !c.is_list(b"list"));
        children.push(source_text_key_list(times));
    }
}

/// Two `LIST btdk` chunks inside layer `T`'s `btds` import as two Hold keyframes.
#[test]
fn source_text_multiple_btdk_chunks_import_as_hold_keyframes() {
    let mut file: AepFile<'_> = parse(TEXT_SYNTHETIC).expect("parse");
    let ts = comp_timescale(&file);
    let mut patched = false;
    visit(&mut file.chunks, &mut |c| {
        if patched || !c.is_list(b"btds") {
            return;
        }
        let Some(btdk) = c.children().iter().find(|k| k.is_list(b"btdk")) else { return };
        let Some(raw) = btdk.bytes() else { return };
        if !raw.windows(4).any(|w| w == [0, b'H', 0, b'i']) {
            return;
        }
        let second = Chunk {
            id: *b"LIST",
            body: Body::OpaqueList { list_type: *b"btdk", data: replace_utf16(raw, &[0, b'H', 0, b'i'], &[0, b'B', 0, b'y']).into() },
            pad: None,
        };
        if let Body::List { children, .. } = &mut c.body {
            children.push(second);
        }
        animate_btds_tdbs(c, &[0, ts as i32]);
        patched = true;
    });
    assert!(patched, "layer T btds found");
    let (p, r) = run(&write(&file).expect("write"));
    let text_losses = losses(&r, LossCategory::TextLayers);
    assert!(!text_losses.iter().any(|d| d.contains("Source Text keyframes")), "{text_losses:?}");
    let prop = layer(&p, &r, "T").props.prop("text/sourceText").expect("Source Text");
    assert_eq!(prop.keys.len(), 2);
    let got: Vec<_> = prop
        .keys
        .iter()
        .map(|k| {
            let Value::Text(doc) = &k.value else { panic!("{:?}", k.value) };
            (k.time, doc.text.clone(), k.in_interp, k.out_interp)
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (Tick::ZERO, "Hi".into(), effectcraft_keyframe::Interp::Hold, effectcraft_keyframe::Interp::Hold),
            (Tick(TICKS_PER_SECOND), "By".into(), effectcraft_keyframe::Interp::Hold, effectcraft_keyframe::Interp::Hold),
        ]
    );
}

/// Multiple entries inside one `LIST btdk`'s `/1/1 [ ... ]` array import as Hold keyframes.
#[test]
fn source_text_multi_entry_btdk_array_imports_as_hold_keyframes() {
    let mut file: AepFile<'_> = parse(TEXT_SYNTHETIC).expect("parse");
    let ts = comp_timescale(&file);
    let mut patched = false;
    visit(&mut file.chunks, &mut |c| {
        if patched || !c.is_list(b"btds") {
            return;
        }
        let Some(btdk_idx) = c.children().iter().position(|k| k.is_list(b"btdk")) else { return };
        let Some(raw) = c.children()[btdk_idx].bytes() else { return };
        if !raw.windows(4).any(|w| w == [0, b'H', 0, b'i']) {
            return;
        }
        // Real `btdk` bodies store top-level `/key value` pairs without outer `<< >>`.
        let mut cursor = 0usize;
        let find_key_value = |buf: &[u8], mut i: usize, key: &[u8]| -> usize {
            loop {
                while buf[i].is_ascii_whitespace() {
                    i += 1;
                }
                if buf[i..].starts_with(key) && (buf[i + key.len()].is_ascii_whitespace() || buf[i + key.len()] == b'<' || buf[i + key.len()] == b'[') {
                    i += key.len();
                    while buf[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    return i;
                }
                // Skip token or nested container.
                match buf[i] {
                    b'(' => {
                        i += 1;
                        let mut d = 1usize;
                        while d > 0 {
                            if buf[i] == b'\\' {
                                i += 2;
                            } else {
                                if buf[i] == b'(' {
                                    d += 1;
                                } else if buf[i] == b')' {
                                    d -= 1;
                                }
                                i += 1;
                            }
                        }
                    }
                    b'<' if buf[i + 1] == b'<' => {
                        i += 2;
                        let mut d = 1usize;
                        while d > 0 {
                            if buf[i] == b'(' {
                                i += 1;
                                let mut sd = 1usize;
                                while sd > 0 {
                                    if buf[i] == b'\\' {
                                        i += 2;
                                    } else {
                                        if buf[i] == b'(' {
                                            sd += 1;
                                        } else if buf[i] == b')' {
                                            sd -= 1;
                                        }
                                        i += 1;
                                    }
                                }
                            } else if buf[i] == b'<' && buf[i + 1] == b'<' {
                                d += 1;
                                i += 2;
                            } else if buf[i] == b'>' && buf[i + 1] == b'>' {
                                d -= 1;
                                i += 2;
                            } else {
                                i += 1;
                            }
                        }
                    }
                    b'[' => {
                        i += 1;
                        let mut d = 1usize;
                        while d > 0 {
                            if buf[i] == b'(' {
                                i += 1;
                                let mut sd = 1usize;
                                while sd > 0 {
                                    if buf[i] == b'\\' {
                                        i += 2;
                                    } else {
                                        if buf[i] == b'(' {
                                            sd += 1;
                                        } else if buf[i] == b')' {
                                            sd -= 1;
                                        }
                                        i += 1;
                                    }
                                }
                            } else {
                                if buf[i] == b'[' {
                                    d += 1;
                                } else if buf[i] == b']' {
                                    d -= 1;
                                }
                                i += 1;
                            }
                        }
                    }
                    _ => i += 1,
                }
            }
        };
        cursor = find_key_value(raw, cursor, b"/1");
        assert!(raw[cursor..].starts_with(b"<<"));
        let arr_start = find_key_value(raw, cursor + 2, b"/1");
        assert_eq!(raw[arr_start], b'[');
        // Scan to the matching `]` of the `/1/1` array.
        let mut arr_end = arr_start + 1;
        let mut depth = 1usize;
        while depth > 0 {
            if raw[arr_end] == b'(' {
                arr_end += 1;
                let mut sd = 1usize;
                while sd > 0 {
                    if raw[arr_end] == b'\\' {
                        arr_end += 2;
                    } else {
                        if raw[arr_end] == b'(' {
                            sd += 1;
                        } else if raw[arr_end] == b')' {
                            sd -= 1;
                        }
                        arr_end += 1;
                    }
                }
            } else {
                if raw[arr_end] == b'[' {
                    depth += 1;
                } else if raw[arr_end] == b']' {
                    depth -= 1;
                }
                arr_end += 1;
            }
        }
        let elem = &raw[arr_start + 1..arr_end - 1];
        let elem2 = replace_utf16(elem, &[0, b'H', 0, b'i'], &[0, b'Y', 0, b'o']);
        let mut combined = Vec::new();
        combined.extend_from_slice(&raw[..arr_end - 1]);
        combined.push(b' ');
        combined.extend_from_slice(&elem2);
        combined.extend_from_slice(&raw[arr_end - 1..]);
        c.children_mut()[btdk_idx] = Chunk { id: *b"LIST", body: Body::OpaqueList { list_type: *b"btdk", data: combined.into() }, pad: None };
        animate_btds_tdbs(c, &[0, ts as i32]);
        patched = true;
    });
    assert!(patched, "layer T btdk array patched");
    let (p, r) = run(&write(&file).expect("write"));
    let text_losses = losses(&r, LossCategory::TextLayers);
    assert!(!text_losses.iter().any(|d| d.contains("Source Text keyframes")), "{text_losses:?}");
    let prop = layer(&p, &r, "T").props.prop("text/sourceText").expect("Source Text");
    assert_eq!(prop.keys.len(), 2);
    let got: Vec<_> = prop
        .keys
        .iter()
        .map(|k| {
            let Value::Text(doc) = &k.value else { panic!("{:?}", k.value) };
            (k.time, doc.text.clone(), k.in_interp, k.out_interp)
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (Tick::ZERO, "Hi".into(), effectcraft_keyframe::Interp::Hold, effectcraft_keyframe::Interp::Hold),
            (Tick(TICKS_PER_SECOND), "Yo".into(), effectcraft_keyframe::Interp::Hold, effectcraft_keyframe::Interp::Hold),
        ]
    );
}

/// A single `LIST btdk` holding two `/1/1` entries while `tdbs` has only one keyframe time must
/// NOT take the single-key shortcut; it must report the mismatch under `TextLayers`.
#[test]
fn source_text_single_key_with_multiple_btdk_entries_reports_mismatch() {
    let mut file: AepFile<'_> = parse(TEXT_SYNTHETIC).expect("parse");
    let mut patched = false;
    visit(&mut file.chunks, &mut |c| {
        if patched || !c.is_list(b"btds") {
            return;
        }
        let Some(btdk_idx) = c.children().iter().position(|k| k.is_list(b"btdk")) else { return };
        let Some(raw) = c.children()[btdk_idx].bytes() else { return };
        let Some(elem_pos) = raw.windows(4).position(|w| w == [0, b'H', 0, b'i']) else { return };
        let _ = elem_pos;
        // Locate `/1 << /1 [ <elem> ] >>` right before `Hi\r`.
        let hi_arr = raw.windows(20).position(|w| w.starts_with(b"/1 [ << /0 << /0 (\xfe\xff")).expect("text array");
        let arr_start = hi_arr + 3;
        let mut arr_end = arr_start + 1;
        let mut depth = 1usize;
        while depth > 0 {
            if raw[arr_end] == b'(' {
                arr_end += 1;
                let mut sd = 1usize;
                while sd > 0 {
                    if raw[arr_end] == b'\\' {
                        arr_end += 2;
                    } else {
                        if raw[arr_end] == b'(' {
                            sd += 1;
                        } else if raw[arr_end] == b')' {
                            sd -= 1;
                        }
                        arr_end += 1;
                    }
                }
            } else {
                if raw[arr_end] == b'[' {
                    depth += 1;
                } else if raw[arr_end] == b']' {
                    depth -= 1;
                }
                arr_end += 1;
            }
        }
        let elem = &raw[arr_start + 1..arr_end - 1];
        let elem2 = replace_utf16(elem, &[0, b'H', 0, b'i'], &[0, b'Y', 0, b'o']);
        let mut combined = Vec::new();
        combined.extend_from_slice(&raw[..arr_end - 1]);
        combined.push(b' ');
        combined.extend_from_slice(&elem2);
        combined.extend_from_slice(&raw[arr_end - 1..]);
        c.children_mut()[btdk_idx] = Chunk { id: *b"LIST", body: Body::OpaqueList { list_type: *b"btdk", data: combined.into() }, pad: None };
        animate_btds_tdbs(c, &[0]);
        patched = true;
    });
    assert!(patched, "layer T btdk array patched");
    let (_p, r) = run(&write(&file).expect("write"));
    let text_losses = losses(&r, LossCategory::TextLayers);
    assert!(text_losses.iter().any(|d| d.contains("Source Text keyframes are not imported")), "{text_losses:?}");
}
