//! Compatibility bridge tests: older valid maxima (CC 2017 Brightness & Contrast 2), bridged
//! first-party `ADBE*` effects (Audio Spectrum, Mosaic), `ParamKind::Path` mask references, and
//! discrete (checkbox/mask) keyframes imported as Hold.

use crate::import::fx_inject::{Default, Fx, losses, near, other, popup, run, slider, v};
use effectcraft_aep::ParamKind as K;
use effectcraft_aep::import::LossCategory;
use effectcraft_keyframe::{Interp, Value};

#[test]
fn brightness_and_contrast_2_accepts_cc_2017_valid_max_100() {
    let fx = Fx {
        match_name: "ADBE Brightness & Contrast 2",
        name: "Brightness & Contrast",
        defs: vec![
            slider(K::FixedSlider, "Brightness", 0.0, (-100.0, 100.0)),
            slider(K::FixedSlider, "Contrast", 0.0, (-100.0, 100.0)),
            other(K::Checkbox, "Use Legacy", Default::Number(0.0)),
        ],
        values: vec![(1, 25.0), (2, -10.0)],
        data: vec![],
        keys: vec![],
    };
    let (group, report) = run(&fx, "ec.color.brightnesscontrast");
    let group = group.expect("native Brightness & Contrast");
    near(&group, "brightness", 25.0);
    near(&group, "contrast", -10.0);
    assert!(losses(&report, LossCategory::Effects, fx.match_name).is_empty(), "{:?}", report.report.losses);
}

#[test]
fn audio_spectrum_bridges_natively_with_path_percent_and_popups() {
    let fx = Fx {
        match_name: "ADBE AudSpect",
        name: "Audio Spectrum",
        defs: vec![
            other(K::Layer, "Audio Layer", Default::None),
            other(K::Point, "Start Point", Default::Point(0.1, 0.5)),
            other(K::Point, "End Point", Default::Point(0.9, 0.5)),
            other(K::Path, "Path", Default::Number(0.0)),
            other(K::Checkbox, "Use Polar Path", Default::Number(0.0)),
            slider(K::FixedSlider, "Start Frequency", 20.0, (1.0, 20000.0)),
            slider(K::FixedSlider, "End Frequency", 2000.0, (1.0, 20000.0)),
            slider(K::IntSlider, "Frequency bands", 64.0, (1.0, 4096.0)),
            slider(K::FixedSlider, "Maximum Height", 480.0, (0.0, 10000.0)),
            slider(K::FixedSlider, "Audio Duration (milliseconds)", 90.0, (1.0, 30000.0)),
            slider(K::FixedSlider, "Audio Offset (milliseconds)", 0.0, (-30000.0, 30000.0)),
            slider(K::FixedSlider, "Thickness", 3.0, (0.0, 1000.0)),
            slider(K::FixedSlider, "Softness", 0.5, (0.0, 1.0)),
            other(K::Color, "Inside Color", Default::Color([255, 255, 0, 255])),
            other(K::Color, "Outside Color", Default::Color([255, 50, 150, 50])),
            other(K::Checkbox, "Blend Overlapping Colors", Default::Number(0.0)),
            other(K::Angle, "Hue Interpolation", Default::Number(0.0)),
            other(K::Checkbox, "Dynamic Hue Phase", Default::Number(1.0)),
            other(K::Checkbox, "Color Symmetry", Default::Number(1.0)),
            popup("Display Options", 1, &["Digital", "Analog lines", "Analog dots"]),
            popup("Side Options", 3, &["Side A", "Side B", "Side A & B"]),
            other(K::Checkbox, "Duration Averaging", Default::Number(0.0)),
            other(K::Checkbox, "Composite On Original", Default::Number(0.0)),
        ],
        values: vec![(4, 2.0), (10, 120.0), (13, 0.25), (20, 2.0), (21, 3.0)],
        data: vec![],
        keys: vec![],
    };
    let (group, report) = run(&fx, "ec.generate.audiospectrum");
    let group = group.expect("native Audio Spectrum");
    near(&group, "path", 2.0);
    near(&group, "audioDuration", 120.0);
    near(&group, "softness", 25.0);
    assert_eq!(v(&group, "displayOptions"), Value::Enum(1));
    assert_eq!(v(&group, "sideOptions"), Value::Enum(2));
    assert!(losses(&report, LossCategory::Effects, fx.match_name).is_empty(), "{:?}", report.report.losses);
}

#[test]
fn bridged_checkbox_and_mask_keyframes_import_as_hold() {
    let fx = Fx {
        match_name: "ADBE Mosaic",
        name: "Mosaic",
        defs: vec![
            slider(K::IntSlider, "Horizontal Blocks", 10.0, (1.0, 4000.0)),
            slider(K::IntSlider, "Vertical Blocks", 10.0, (1.0, 4000.0)),
            other(K::Checkbox, "Sharp Colors", Default::Number(0.0)),
        ],
        values: vec![(1, 20.0)],
        data: vec![],
        keys: vec![(3, vec![(0, 0.0), (25, 1.0)])],
    };
    let (group, report) = run(&fx, "ec.stylize.mosaic");
    let group = group.expect("native Mosaic");
    near(&group, "horizontal", 20.0);
    let sharp = group.prop("sharpColors").expect("sharpColors");
    assert_eq!(sharp.keys.len(), 2);
    assert_eq!(sharp.keys[0].value, Value::Bool(false));
    assert_eq!(sharp.keys[1].value, Value::Bool(true));
    assert!(sharp.keys.iter().all(|k| k.in_interp == Interp::Hold && k.out_interp == Interp::Hold));
    assert!(losses(&report, LossCategory::Effects, fx.match_name).is_empty(), "{:?}", report.report.losses);
}

#[test]
fn audio_spectrum_path_keyframes_import_as_hold() {
    let fx = Fx {
        match_name: "ADBE AudSpect",
        name: "Audio Spectrum",
        defs: vec![
            other(K::Layer, "Audio Layer", Default::None),
            other(K::Point, "Start Point", Default::Point(0.1, 0.5)),
            other(K::Point, "End Point", Default::Point(0.9, 0.5)),
            other(K::Path, "Path", Default::Number(0.0)),
        ],
        values: vec![],
        data: vec![],
        keys: vec![(4, vec![(0, 0.0), (25, 2.0)])],
    };
    let (group, report) = run(&fx, "ec.generate.audiospectrum");
    let group = group.expect("native Audio Spectrum");
    let path = group.prop("path").expect("path");
    assert_eq!(path.keys.len(), 2);
    assert_eq!(path.keys[0].value, Value::Scalar(0.0));
    assert_eq!(path.keys[1].value, Value::Scalar(2.0));
    assert!(path.keys.iter().all(|k| k.in_interp == Interp::Hold && k.out_interp == Interp::Hold));
    assert!(losses(&report, LossCategory::Effects, fx.match_name).is_empty(), "{:?}", report.report.losses);
}

#[test]
fn effects_without_fnam_use_builtin_names_and_keep_user_renames() {
    use crate::import::fx_inject::{bytes_with_effect, import_bytes, sspc, utf8};
    use effectcraft_aep::{Body, Chunk};

    let cases = [
        ("ADBE AudSpect", "ec.generate.audiospectrum", "Audio Spectrum", vec![other(K::Layer, "Audio Layer", Default::None)]),
        (
            "ADBE Brightness & Contrast 2",
            "ec.color.brightnesscontrast",
            "Brightness & Contrast",
            vec![slider(K::FixedSlider, "Brightness", 0.0, (-100.0, 100.0)), slider(K::FixedSlider, "Contrast", 0.0, (-100.0, 100.0))],
        ),
    ];

    for (match_name, ec_id, builtin_name, defs) in cases {
        let fx = Fx { match_name, name: "", defs, values: vec![], data: vec![], keys: vec![] };

        // CS6-style: no `fnam` chunk at all.
        let bytes = bytes_with_effect(match_name, |t| {
            let mut chunk = sspc(&fx, t);
            if let Body::List { children, .. } = &mut chunk.body {
                children.retain(|c| !c.is(b"fnam"));
            }
            chunk
        });
        let (group, _report) = import_bytes(&bytes, ec_id);
        let group = group.expect("effect imported without fnam");
        assert_eq!(group.name, builtin_name, "{match_name} should use built-in name");

        // User-renamed instance: `tdsn` inside `tdgp` differs from `-_0_/-` and must be preserved.
        let bytes = bytes_with_effect(match_name, |t| {
            let mut chunk = sspc(&fx, t);
            if let Body::List { children, .. } = &mut chunk.body {
                children.retain(|c| !c.is(b"fnam"));
                if let Some(tdgp) = children.iter_mut().find(|c| c.is_list(b"tdgp"))
                    && let Body::List { children: gkids, .. } = &mut tdgp.body
                {
                    gkids.insert(0, Chunk { id: *b"tdsn", body: Body::Chunks(vec![utf8("My Custom Effect")]), pad: None });
                }
            }
            chunk
        });
        let (group, _report) = import_bytes(&bytes, ec_id);
        let group = group.expect("user-renamed effect imported");
        assert_eq!(group.name, "My Custom Effect", "{match_name} should preserve user rename");

        // Sanity check: even if `tdsn` literally equals the raw match name, prefer built-in name.
        let bytes = bytes_with_effect(match_name, |t| {
            let mut chunk = sspc(&fx, t);
            if let Body::List { children, .. } = &mut chunk.body {
                children.retain(|c| !c.is(b"fnam"));
                if let Some(tdgp) = children.iter_mut().find(|c| c.is_list(b"tdgp"))
                    && let Body::List { children: gkids, .. } = &mut tdgp.body
                {
                    gkids.insert(0, Chunk { id: *b"tdsn", body: Body::Chunks(vec![utf8(match_name)]), pad: None });
                }
            }
            chunk
        });
        let (group, _report) = import_bytes(&bytes, ec_id);
        let group = group.expect("effect with match_name tdsn imported");
        assert_eq!(group.name, builtin_name, "{match_name} should not display raw match name");
    }
}

#[test]
fn cycore_effect_fnam_preserves_display_name_on_round_trip() {
    use crate::import::fx_inject::bytes_with;
    use effectcraft_aep::export::{ExportOptions, export};
    use effectcraft_aep::import::{ImportOptions, import};
    use effectcraft_aep::{Project as AepProject, parse};
    use effectcraft_project::{GroupKind, Project};

    let fx = Fx {
        match_name: "CC Bend It",
        name: "CC Bend It",
        defs: vec![
            slider(K::FixedSlider, "Bend", 0.0, (-250.0, 250.0)),
            other(K::Point, "Start", Default::Point(0.5, 0.75)),
            other(K::Point, "End", Default::Point(0.5, 0.25)),
            popup("Render Prestart", 3, &["none", "mirror", "bend", "static"]),
        ],
        values: vec![(1, 30.0)],
        data: vec![],
        keys: vec![],
    };
    let bytes = bytes_with(&fx);
    let mut project = Project::default();
    let none = |_: &str| false;
    import(&mut project, &bytes, &ImportOptions { allow_losses: true, ..ImportOptions::new(&none) }).expect("import");
    let group = project
        .comps()
        .flat_map(|(_, c)| c.layers.iter())
        .find_map(|l| {
            l.props.sub("effects").and_then(|e| e.groups().find(|g| matches!(&g.kind, GroupKind::Effect { effect } if effect == "ec.distort.ccbendit")))
        })
        .expect("CC Bend It imported");
    assert_eq!(group.name, "CC Bend It", "AE fnam must not be overwritten by EC spec.name");

    let exported = export(&project, &ExportOptions { allow_losses: true }).expect("export");
    let file = parse(&exported.bytes).expect("parse exported");
    let view = AepProject::new(&file).expect("project view");
    let fx_out = view
        .all_items()
        .into_iter()
        .filter_map(|i| i.comp())
        .flat_map(|c| c.layers().collect::<Vec<_>>())
        .flat_map(|l| l.effects())
        .find(|e| e.match_name() == "CC Bend It")
        .expect("exported CC Bend It");
    assert_eq!(fx_out.display_name().as_deref(), Some("CC Bend It"));
    assert_eq!(fx_out.user_name(), None);
}

#[test]
fn unreadable_mask_ref_record_reports_damaged_data() {
    use crate::import::fx_inject::{bytes_with_effect, import_bytes, sspc};
    use effectcraft_aep::Body;

    let fx = Fx {
        match_name: "ADBE AudSpect",
        name: "Audio Spectrum",
        defs: vec![
            other(K::Layer, "Audio Layer", Default::None),
            other(K::Point, "Start Point", Default::Point(0.1, 0.5)),
            other(K::Point, "End Point", Default::Point(0.9, 0.5)),
            other(K::Path, "Path", Default::Number(0.0)),
        ],
        values: vec![(4, 1.0)],
        data: vec![],
        keys: vec![],
    };
    let bytes = bytes_with_effect("ADBE AudSpect", |t| {
        let mut chunk = sspc(&fx, t);
        if let Body::List { children, .. } = &mut chunk.body
            && let Some(tdgp) = children.iter_mut().find(|c| c.is_list(b"tdgp"))
            && let Body::List { children: gkids, .. } = &mut tdgp.body
            && let Some(pos) = gkids.iter().position(|c| c.is(b"tdmn") && c.bytes().is_some_and(|b| b.starts_with(b"ADBE AudSpect-0004\0")))
            && let Some(tdbs) = gkids.get_mut(pos + 1)
            && let Body::List { children: pkids, .. } = &mut tdbs.body
            && let Some(cdat) = pkids.iter_mut().find(|c| c.is(b"cdat"))
            && let Body::Data(d) = &mut cdat.body
        {
            d.to_mut().clear();
        }
        chunk
    });
    let (_group, report) = import_bytes(&bytes, "ec.generate.audiospectrum");
    let damaged = losses(&report, LossCategory::DamagedData, "ADBE AudSpect");
    assert!(damaged.iter().any(|d| d.contains("holds an unreadable value")), "{damaged:?}");
}

#[test]
fn audio_spectrum_path_is_hold_only() {
    use effectcraft_project::build::Ids;

    let spec = effectcraft_effects::find("ec.generate.audiospectrum").expect("audio spectrum");
    let mut next_id = 1u64;
    let group = effectcraft_effects::instantiate(spec, &mut Ids(&mut next_id), spec.name, [1920.0, 1080.0]);
    let path = group.prop("path").expect("path parameter");
    assert!(path.hold_only, "native ParamUi::Mask property must be hold_only");
}
