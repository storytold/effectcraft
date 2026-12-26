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
                vec![
                    tdmn("ADBE Text Anchor Point Align"),
                    text_property(&[12.0, -4.0], None),
                    tdmn("ADBE Text Render Order"),
                    text_property(&[2.0], None),
                    tdmn("ADBE Unmapped Text Option"),
                    text_property(&[1.0], None),
                ],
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
    assert_eq!(options.get("fillStroke").map(|p| p.value.clone()), Some(Value::Enum(1)), "all fills over all strokes");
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

/// Character Alignment comes with Character Offset.
#[test]
fn character_alignment_is_imported() {
    let mut file = parse(TEXT_SYNTHETIC).expect("parse");
    visit(&mut file.chunks, &mut |c| {
        let Body::List { children, .. } = &mut c.body else { return };
        if let Some(at) = children.windows(2).position(|pair| pair[0].bytes() == tdmn("ADBE Text Animator Properties").bytes() && pair[1].is_list(b"tdgp"))
            && let Body::List { children: group, .. } = &mut children[at + 1].body
        {
            let closing = group.len().saturating_sub(1);
            let records = [("ADBE Text Character Offset", 5.0), ("ADBE Text Character Change Type", 3.0)];
            group.splice(closing..closing, records.into_iter().flat_map(|(name, v)| [tdmn(name), text_property(&[v], None)]));
        }
    });
    let (p, r) = run(&write(&file).expect("write"));
    let stroke = animator(layer(&p, &r, "T"), "Stroke");
    assert_eq!(stroke.prop("properties/characterOffset").map(|p| p.value.clone()), Some(Value::Scalar(5.0)));
    assert_eq!(stroke.prop("properties/characterAlignment").map(|p| p.value.clone()), Some(Value::Enum(2)), "Right or Bottom");
}

/// The switches and margins of Path Options arrive, their expressions counted; only the path is a loss.
#[test]
fn path_options_are_imported_but_the_path() {
    for (with_path, lost) in [(false, 0), (true, 1)] {
        let mut file = parse(TEXT_SYNTHETIC).expect("parse");
        visit(&mut file.chunks, &mut |c| {
            let Body::List { children, .. } = &mut c.body else { return };
            if let Some(at) = children.windows(2).position(|pair| pair[0].bytes() == tdmn("ADBE Text Path Options").bytes() && pair[1].is_list(b"tdgp"))
                && let Body::List { children: group, .. } = &mut children[at + 1].body
            {
                let closing = group.len().saturating_sub(1);
                group.splice(closing..closing, [tdmn("ADBE Text First Margin"), text_property(&[20.0], Some("value + 1"))]);
                if with_path {
                    group.splice(closing..closing, [tdmn("ADBE Text Path"), text_property(&[1.0], None)]);
                }
            }
        });
        let (p, r) = run(&write(&file).expect("write"));
        let mut margins = 0;
        for l in p.comps().flat_map(|(_, c)| c.layers.iter()) {
            margins += usize::from(l.props.prop("text/pathOptions/firstMargin").is_some_and(|p| p.value == Value::Scalar(20.0) && p.expr.is_some()));
        }
        assert!(margins > 0);
        assert_eq!(r.report.imported.expressions, 2 + margins, "the two Source Text ones and these");
        let text = losses(&r, LossCategory::TextLayers);
        assert_eq!(text.iter().filter(|d| d.contains("Path Options")).count(), lost * margins, "{text:?}");
    }
}

/// Tracking Type Before moves the start of the line here, so it is reported; After is not.
#[test]
fn tracking_type_before_is_reported() {
    for (stored, lost) in [(2.0, true), (3.0, false)] {
        let mut file = parse(TEXT_SYNTHETIC).expect("parse");
        visit(&mut file.chunks, &mut |c| {
            let Body::List { children, .. } = &mut c.body else { return };
            if let Some(at) = children.windows(2).position(|pair| pair[0].bytes() == tdmn("ADBE Text Animator Properties").bytes() && pair[1].is_list(b"tdgp"))
                && let Body::List { children: group, .. } = &mut children[at + 1].body
            {
                let closing = group.len().saturating_sub(1);
                let records = [("ADBE Text Track Type", stored), ("ADBE Text Tracking Amount", 50.0)];
                group.splice(closing..closing, records.into_iter().flat_map(|(name, v)| [tdmn(name), text_property(&[v], None)]));
            }
        });
        let (p, r) = run(&write(&file).expect("write"));
        let kind = animator(layer(&p, &r, "T"), "Stroke").prop("properties/trackingType").map(|p| p.value.clone());
        assert_eq!(kind, Some(Value::Enum(stored as u32 - 1)));
        let text = losses(&r, LossCategory::TextLayers);
        assert_eq!(text.iter().any(|d| d.contains("Tracking Type")), lost, "{text:?}");
    }
}

/// A wiggly selector whose Mode is not in the file is on Add; a stored Mode is kept.
#[test]
fn a_wiggly_selector_is_imported() {
    for (stored, mode) in [(None, 0), (Some(3.0), 2)] {
        let mut file = parse(TEXT_SYNTHETIC).expect("parse");
        visit(&mut file.chunks, &mut |c| {
            let Body::List { children, .. } = &mut c.body else { return };
            if let Some(at) = children.windows(2).position(|pair| pair[0].bytes() == tdmn("ADBE Text Selectors").bytes() && pair[1].is_list(b"tdgp"))
                && let Body::List { children: group, .. } = &mut children[at + 1].body
            {
                let records = [("ADBE Text Selector Mode", stored), ("ADBE Text Temporal Freq", Some(4.0))];
                let mut wiggly: Vec<_> = records.into_iter().filter_map(|(name, v)| Some([tdmn(name), text_property(&[v?], None)])).flatten().collect();
                wiggly.push(tdmn("ADBE Group End"));
                let closing = group.len().saturating_sub(1);
                group.splice(closing..closing, [tdmn("ADBE Text Wiggly Selector"), Chunk::list(*b"tdgp", wiggly)]);
            }
        });
        let (p, r) = run(&write(&file).expect("write"));
        let selectors = animator(layer(&p, &r, "T"), "Stroke").sub("selectors").expect("selectors");
        let wiggly = selectors.sub("wigglySelector").expect("Wiggly Selector");
        assert_eq!(wiggly.get("mode").map(|p| p.value.clone()), Some(Value::Enum(mode)));
        assert_eq!(wiggly.get("wigglesPerSecond").map(|p| p.value.clone()), Some(Value::Scalar(4.0)));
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
