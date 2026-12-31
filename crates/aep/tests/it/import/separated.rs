//! Transform ▸ Separate Dimensions: X and Y Position arrive as EffectCraft's `positionX` /
//! `positionY` instead of being reported (and the stale combined Position moving the layer).
//! The separated layout is the one of the projects saved by After Effects that showed it
//! (`ADBE Position` flags 2051, `ADBE Position_0` / `_1` stored), written into fixture 040 here.

use crate::common::try_fixture;
use crate::export::helpers::{key, simple, with_layer};
use crate::import::helpers::comp;
use effectcraft_aep::export::{ExportOptions, LossCategory as ExportLoss, export};
use effectcraft_aep::import::{ImportOptions, LossCategory, import};
use effectcraft_aep::{AepFile, Body, Chunk, parse, write};
use effectcraft_keyframe::Value;
use effectcraft_project::Project;

fn set(chunk: &mut Chunk<'_>, at: usize, bytes: &[u8]) {
    if let Body::Data(d) = &mut chunk.body {
        let d = d.to_mut();
        for (i, b) in bytes.iter().enumerate() {
            *d.get_mut(at + i).unwrap() = *b;
        }
    }
}

/// Sets the `tdsb` flags (and with `value` the first `cdat` number) of the Transform property
/// `name` wherever it occurs.
fn edit(chunks: &mut [Chunk<'_>], name: &str, flags: u32, value: Option<f64>) -> usize {
    let mut n = 0;
    for c in chunks.iter_mut() {
        if c.is_list(b"tdgp") {
            let mut pending: Option<String> = None;
            for k in c.children_mut().iter_mut() {
                if k.is(b"tdmn") {
                    pending = k.bytes().map(|b| String::from_utf8_lossy(b).trim_end_matches('\0').to_string());
                } else if k.is_list(b"tdbs") && pending.take().as_deref() == Some(name) {
                    for p in k.children_mut().iter_mut() {
                        if p.is(b"tdsb") {
                            set(p, 0, &flags.to_be_bytes());
                        }
                        if p.is(b"cdat")
                            && let Some(v) = value
                        {
                            set(p, 0, &v.to_be_bytes());
                        }
                    }
                    n += 1;
                }
            }
        }
        n += edit(c.children_mut(), name, flags, value);
    }
    n
}

/// `bytes` with Separate Dimensions switched on, X and Y Position at `x` and `y`.
fn separated(bytes: &[u8], x: f64, y: f64) -> Vec<u8> {
    let mut file: AepFile<'_> = parse(bytes).unwrap();
    assert!(edit(&mut file.chunks, "ADBE Position", 2051, None) > 0);
    assert!(edit(&mut file.chunks, "ADBE Position_0", 1, Some(x)) > 0);
    assert!(edit(&mut file.chunks, "ADBE Position_1", 1, Some(y)) > 0);
    write(&file).unwrap()
}

#[test]
fn separated_position_is_imported_as_x_and_y_position() {
    let bytes = separated(&skip!(try_fixture("040-static-position-100-200.aep")), 300.0, 400.0);
    let none = |_: &str| false;
    let mut project = Project::default();
    let r = import(&mut project, &bytes, &ImportOptions::new(&none)).unwrap();
    assert!(r.report.losses.iter().all(|l| l.category != LossCategory::TransformProperties), "{:?}", r.report.losses);
    let (_, c) = comp(&project, &r, "C");
    let tr = c.layers[0].props.sub("transform").unwrap();
    assert_eq!(tr.prop("positionX").unwrap().value, Value::Scalar(300.0));
    assert_eq!(tr.prop("positionY").unwrap().value, Value::Scalar(400.0));
    // Z Position: not stored, the combined Position's.
    assert_eq!(tr.prop("positionZ").unwrap().value, Value::Scalar(0.0));
    // The parts follow Position, as Separate Dimensions puts them.
    let ids: Vec<&str> = tr.props().map(|p| p.match_id.as_str()).collect();
    let at = ids.iter().position(|m| *m == "position").unwrap();
    assert_eq!(&ids[at + 1..at + 4], &["positionX", "positionY", "positionZ"]);
}

/// The Position the only layer of composition `C` is written with.
fn exported_position(project: &Project, allow_losses: bool) -> (Value, Vec<ExportLoss>) {
    let out = export(project, &ExportOptions { allow_losses }).unwrap();
    let none = |_: &str| false;
    let mut back = Project::default();
    let r = import(&mut back, &out.bytes, &ImportOptions::new(&none)).unwrap();
    let (_, c) = comp(&back, &r, "C");
    let position = c.layers[0].props.sub("transform").unwrap().prop("position").unwrap();
    assert!(position.keys.is_empty());
    (position.value.clone(), out.report.losses.iter().map(|l| l.category).collect())
}

#[test]
fn separated_position_is_exported_where_the_layer_stands() {
    let (mut project, c, _) = simple();
    with_layer(&mut project, c, 0, |l| {
        l.props.sub_mut("transform").unwrap().get_mut("position").unwrap().value = Value::Vec3([100.0, 200.0, 0.0]);
    });
    let bytes = export(&project, &ExportOptions { allow_losses: false }).unwrap().bytes;
    let none = |_: &str| false;
    let mut project = Project::default();
    let r = import(&mut project, &separated(&bytes, 300.0, 400.0), &ImportOptions::new(&none)).unwrap();
    let tr = comp(&project, &r, "C").1.layers[0].props.sub("transform").unwrap();
    assert_eq!(tr.prop("position").unwrap().value, Value::Vec3([100.0, 200.0, 0.0]));
    assert_eq!(tr.prop("positionX").unwrap().value, Value::Scalar(300.0));
    // Not at the combined Position's 100, 200, which nothing reads any more.
    assert_eq!(exported_position(&project, false).0, Value::Vec3([300.0, 400.0, 0.0]));
}

#[test]
fn stale_combined_keys_are_not_exported_and_keys_of_a_part_are_reported() {
    let (mut project, c, _) = simple();
    with_layer(&mut project, c, 0, |l| {
        let tr = l.props.sub_mut("transform").unwrap();
        let mut parts = Vec::new();
        for (n, (id, v)) in [("positionX", 300.0), ("positionY", 400.0), ("positionZ", 0.0)].into_iter().enumerate() {
            let mut p = tr.get("rotation").unwrap().clone();
            p.uid = 1_000_000 + n as effectcraft_project::Uid;
            p.match_id = id.into();
            p.name = id.into();
            p.value = Value::Scalar(v);
            parts.push(effectcraft_project::Node::Prop(p));
        }
        tr.children.extend(parts);
        let combined = tr.get_mut("position").unwrap();
        combined.keys = vec![key(0.0, Value::Vec3([1.0, 2.0, 0.0])), key(1.0, Value::Vec3([3.0, 4.0, 0.0]))];
    });
    // A muted key among them is not written either, so it is no loss.
    with_layer(&mut project, c, 0, |l| {
        l.props.sub_mut("transform").unwrap().get_mut("position").unwrap().keys[0].muted = true;
    });
    let (value, losses) = exported_position(&project, false);
    assert_eq!((value, losses.len()), (Value::Vec3([300.0, 400.0, 0.0]), 0));

    // Nor are bezier keys among them, whose ease a stretched layer could not keep.
    with_layer(&mut project, c, 0, |l| {
        l.stretch = 200.0;
        l.props.sub_mut("transform").unwrap().get_mut("position").unwrap().keys[0].out_interp = effectcraft_keyframe::Interp::Bezier;
    });
    assert_eq!(exported_position(&project, false).1.len(), 0);
    with_layer(&mut project, c, 0, |l| l.stretch = 100.0);

    // The keys of X Position are lost: refused without `allow_losses`, reported with it.
    with_layer(&mut project, c, 0, |l| {
        let x = l.props.sub_mut("transform").unwrap().get_mut("positionX").unwrap();
        x.keys = vec![key(0.0, Value::Scalar(300.0)), key(1.0, Value::Scalar(500.0))];
    });
    assert!(export(&project, &ExportOptions { allow_losses: false }).is_err());
    let (value, losses) = exported_position(&project, true);
    assert_eq!((value, losses), (Value::Vec3([300.0, 400.0, 0.0]), vec![ExportLoss::TransformProperties]));

    // So is an expression, also one that is switched off.
    for enabled in [true, false] {
        with_layer(&mut project, c, 0, |l| {
            let x = l.props.sub_mut("transform").unwrap().get_mut("positionX").unwrap();
            x.keys.clear();
            x.expr = Some(effectcraft_project::Expression { text: "value + 1".into(), enabled });
        });
        assert!(export(&project, &ExportOptions { allow_losses: false }).is_err(), "{enabled}");
        assert_eq!(exported_position(&project, true).1, vec![ExportLoss::TransformProperties], "{enabled}");
    }
}

#[test]
fn a_layer_that_is_not_separated_gets_no_parts() {
    let (project, r) = load!("040-static-position-100-200.aep");
    let (_, c) = comp(&project, &r, "C");
    assert!(c.layers[0].props.sub("transform").unwrap().prop("positionX").is_none());
}
