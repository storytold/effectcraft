use effectcraft_keyframe::{Keyframe, ShapePath, Value};
use effectcraft_time::{FrameRate, Tick};

use crate::build::{self, Ids};
use crate::{Comp, ItemKind, LayerSource, MaskMode, Project, Solid};

fn project_with_layer() -> (Project, crate::ItemId) {
    let mut p = Project::default();
    let comp = Comp::new(1920, 1080, FrameRate::FPS_29_97, Tick::from_seconds_f64(10.0));
    let cid = p.add_item("Main", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let sid = p.add_item(
        "Red Solid",
        effectcraft_color::Label::Red,
        None,
        ItemKind::Solid(Solid { color: [1.0, 0.0, 0.0], width: 1920, height: 1080, pixel_aspect: 1.0 }),
    );
    let layer = build::layer(&mut p, &comp, "Red Solid 1", LayerSource::Solid { item: sid }, (1920, 1080), None);
    p.comp_mut(cid).unwrap().layers.push(layer);
    (p, cid)
}

#[test]
fn paths_resolve() {
    let (p, cid) = project_with_layer();
    let l = &p.comp(cid).unwrap().layers[0];
    assert_eq!(l.props.prop("transform/position").unwrap().value, Value::Vec3([960.0, 540.0, 0.0]));
    assert_eq!(l.props.prop("Transform/Opacity").unwrap().value, Value::Scalar(100.0));
    assert_eq!(l.props.prop("transform/#7").unwrap().match_id, "rotation");
    let uid = l.props.prop("transform/scale").unwrap().uid;
    let path = l.props.path_of(uid).unwrap();
    assert_eq!(l.props.prop(&path).unwrap().match_id, "scale");
    assert_eq!(l.props.name_path_of(uid).unwrap(), "Transform/Scale");
}

#[test]
fn masks_and_occurrence_paths() {
    let (mut p, cid) = project_with_layer();
    let mut next = p.next_id;
    let m1 = build::mask(&mut Ids(&mut next), "Mask 1", ShapePath::rect([0.0, 0.0], 10.0, 10.0), MaskMode::Add, [255, 0, 0]);
    let m2 = build::mask(&mut Ids(&mut next), "Mask 2", ShapePath::ellipse([0.0, 0.0], 10.0, 10.0), MaskMode::Subtract, [0, 255, 0]);
    p.next_id = next;
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    let masks = l.props.sub_mut("masks").unwrap();
    masks.children.push(m1.into());
    masks.children.push(m2.into());
    assert_eq!(l.props.group("masks/mask#2").unwrap().name, "Mask 2");
    assert_eq!(l.props.group("masks/Mask 2").unwrap().name, "Mask 2");
    assert!(l.props.prop("masks/mask#2/feather").is_some());
}

#[test]
fn animate_and_roundtrip_json() {
    let (mut p, cid) = project_with_layer();
    {
        let l = &mut p.comp_mut(cid).unwrap().layers[0];
        let op = l.props.prop_mut("transform/opacity").unwrap();
        op.set_animated(true, Tick::ZERO);
        op.set_value_at(Tick::from_seconds_f64(1.0), Value::Scalar(0.0));
        assert_eq!(op.keys.len(), 2);
        assert_eq!(op.value_at(Tick::from_seconds_f64(0.5)), Value::Scalar(50.0));
    }
    let json = p.to_json();
    let q = Project::from_json(&json).unwrap();
    assert_eq!(p, q);
    let _ = Keyframe::new(Tick::ZERO, Value::Scalar(0.0));
}

#[test]
fn comp_resolution_is_saved_and_old_projects_load_with_auto() {
    use crate::Resolution;
    let (mut p, cid) = project_with_layer();
    // Auto (the default) isn't written, so older versions read the file as before.
    assert!(!p.to_file_json().unwrap().contains("\"resolution\""));
    p.comp_mut(cid).unwrap().resolution = Resolution::Custom(5);
    let q = Project::from_json(&p.to_file_json().unwrap()).unwrap();
    assert_eq!(q.comp(cid).unwrap().resolution, Resolution::Custom(5));
    p.comp_mut(cid).unwrap().resolution = Resolution::Half;
    let text = p.to_file_json().unwrap();
    assert_eq!(Project::from_json(&text).unwrap().comp(cid).unwrap().resolution, Resolution::Half);
    // A project saved before comps had a resolution opens with Auto.
    fn strip(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                m.remove("resolution");
                m.values_mut().for_each(strip);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut old: serde_json::Value = serde_json::from_str(&text).unwrap();
    strip(&mut old);
    assert_eq!(Project::from_json(&old.to_string()).unwrap().comp(cid).unwrap().resolution, Resolution::Auto);
    // It's not part of the comp's pixels.
    let (a, b) = (p.comp(cid).unwrap(), q.comp(cid).unwrap());
    assert!(a != b && a.same_pixels(b));
    assert_eq!(format!("{:?}", a.pixel_form()), format!("{:?}", b.pixel_form()));
}

/// Footage without a Dolby Vision configuration is saved without the field, so a project saved
/// before footage recorded one opens and saves again as the same text, and earlier builds read
/// what this one writes; footage that has one keeps it through the file.
#[test]
fn projects_without_dolby_vision_save_as_before_and_footage_with_it_keeps_it() {
    use crate::dolby_vision::DolbyVisionSummary;
    use crate::{Footage, FootageKind};
    let (mut p, _) = project_with_layer();
    let movie =
        Footage { path: "/m/clip.mov".into(), kind: FootageKind::Video, width: 64, height: 36, has_video: true, codec: "HEVC".into(), ..Footage::default() };
    let plain = p.add_item("clip.mov", effectcraft_color::Label::Aqua, None, ItemKind::Footage(movie.clone()));
    let text = p.to_file_json().unwrap();
    assert!(!text.contains("dolby_vision"), "{text}");
    assert_eq!(Project::from_json(&text).unwrap().to_file_json().unwrap(), text);

    let iphone = DolbyVisionSummary::from_record(&[1, 0, 0x10, 0x25, 0x40]);
    assert!(iphone.is_some());
    let with = p.add_item("iphone.mov", effectcraft_color::Label::Aqua, None, ItemKind::Footage(Footage { dolby_vision: iphone, ..movie }));
    let back = Project::from_json(&p.to_file_json().unwrap()).unwrap();
    let recorded = |id| match &back.item(id).unwrap().kind {
        ItemKind::Footage(f) => f.dolby_vision,
        k => panic!("not footage: {k:?}"),
    };
    assert_eq!((recorded(plain), recorded(with)), (None, iphone));
}

#[test]
fn resolution_factors_and_scales() {
    use crate::Resolution;
    assert_eq!(Resolution::from_factor(0), Resolution::Full);
    assert_eq!(Resolution::from_factor(7), Resolution::Custom(7));
    assert_eq!(Resolution::from_factor(1000), Resolution::Custom(40));
    assert_eq!(Resolution::Auto.factor(), None);
    // A hostile factor from a file renders within the Custom range.
    assert_eq!(Resolution::Custom(0).scale(1.0, 1.0), 1.0);
    assert_eq!(Resolution::Custom(255).scale(1.0, 1.0), 1.0 / 40.0);
    assert_eq!(Resolution::Third.scale(0.1, 1.0), 1.0 / 3.0);
}

/// Another layer of the same source, and a duplicated item, get a numbered name. Only a number set
/// off by a space is a counter; digits that end a word stay (`v-b1.mp4` gave `v-b1.mp 2`).
#[test]
fn numbered_names_keep_digits_that_end_a_word() {
    // (the name in use, the next layer's and the item copy's name)
    let rows = [("v-b1.mp4", "v-b1.mp4 2"), ("clip2.mov", "clip2.mov 2"), ("shot 2", "shot 3"), ("a.b.c", "a.b.c 2"), ("Background", "Background 2")];
    for (name, next) in rows {
        let mut p = Project::default();
        let mut comp = Comp::new(64, 36, FrameRate::FPS_29_97, Tick::from_seconds_f64(1.0));
        let solid = Solid { color: [0.5; 3], width: 64, height: 36, pixel_aspect: 1.0 };
        let item = p.add_item(name, effectcraft_color::Label::Red, None, ItemKind::Solid(solid));
        let first = build::layer(&mut p, &comp, name, LayerSource::Solid { item }, (64, 36), None);
        assert_eq!(first.name, name, "the first layer of {name}");
        comp.layers.push(first);
        let second = build::layer(&mut p, &comp, name, LayerSource::Solid { item }, (64, 36), None);
        assert_eq!(second.name, next, "the second layer of {name}");
        assert_eq!(p.numbered_item_name(name, |_| false), next, "a copy of the item {name}");
    }
}

#[test]
fn numbered_items_respect_gaps_and_ignored_duplicates() {
    let mut p = Project::default();
    let [two, ignored, three, four, _, _] = ["clip2.mov 2", "clip2.mov 3", "clip2.mov 3", "clip2.mov 4", "clip2.mov 05", "clip2.mov 6"]
        .map(|name| p.add_item(name, effectcraft_color::Label::Red, None, ItemKind::Folder));
    let seen = std::cell::RefCell::new(Vec::new());
    assert_eq!(
        p.numbered_item_name("clip2.mov 01", |item| {
            seen.borrow_mut().push(item.id);
            item.id == ignored
        }),
        "clip2.mov 5"
    );
    assert_eq!(seen.into_inner(), [two, ignored, three, four]);
    assert_eq!(p.numbered_item_name("clip2.mov", |item| item.id == four), "clip2.mov 4");
}

#[test]
fn unique_names_and_cycles() {
    let (p, cid) = project_with_layer();
    let c = p.comp(cid).unwrap();
    assert_eq!(c.unique_layer_name("Red Solid 1"), "Red Solid 2");
    assert_eq!(c.unique_layer_name("Shape Layer 1"), "Shape Layer 1");
    // A suffix written another way (`02`) is not the number taken.
    let mut d = c.clone();
    for n in ["Red Solid 02", "Red Solid 3"] {
        let mut l = d.layers[0].clone();
        l.name = n.into();
        d.layers.push(l);
    }
    assert_eq!(d.unique_layer_name("Red Solid 1"), "Red Solid 2");
    // Digits that end a word stay in the stem.
    let mut e = c.clone();
    e.layers[0].name = "v-b1.mp4".into();
    assert_eq!(e.unique_layer_name("v-b1.mp4"), "v-b1.mp4 2");
    assert!(p.comp_contains(cid, cid));
}

#[test]
fn same_content_sees_allocated_ids_and_comp_edits() {
    let (p, cid) = project_with_layer();
    let mut q = p.clone();
    assert!(q.same_content(&p));
    q.alloc();
    assert!(!q.same_content(&p), "an allocated id stays taken");
    let mut q = p.clone();
    // A comp copied on write but left equal is the same; a changed one is not.
    let _ = q.comp_mut(cid).unwrap();
    assert!(q.same_content(&p));
    q.comp_mut(cid).unwrap().layers[0].name = "Renamed".into();
    assert!(!q.same_content(&p));
    let mut r = p.clone();
    r.item_mut(cid).unwrap().name = "Other".into();
    assert!(!r.same_content(&p));
    let mut r = p.clone();
    r.settings.bit_depth = crate::BitDepth::Bpc16;
    assert!(!r.same_content(&p));
}

#[test]
fn project_files_name_their_version_and_always_read_back() {
    let (mut p, cid) = project_with_layer();
    let text = p.to_file_json().unwrap();
    assert_eq!(crate::saved_by(&text).as_deref(), Some(crate::APP_VERSION));
    assert!(text.trim_start().starts_with("{\n  \"savedBy\""), "the version comes first");
    assert_eq!(Project::from_json(&text).unwrap(), p);
    assert_eq!(crate::saved_by(&p.to_json()), None, "plain JSON (worker hand-offs) has none");
    assert_eq!(crate::saved_by(r#"{"savedBy": "999.0.0", "schema": 3}"#).as_deref(), Some("999.0.0"), "a newer schema still names its version");
    assert_eq!(crate::saved_by(r#"[2, {}, {}, 1]"#), None, "the array form has none");
    // JSON can't hold NaN: saving refuses instead of writing a file that can't be opened.
    p.comp_mut(cid).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(f64::NAN);
    let e = p.to_file_json().unwrap_err().to_string();
    assert!(e.contains("can't be saved"), "{e}");
    // Infinity too, in either profile: the check doesn't rely on reading the file back.
    p.comp_mut(cid).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(f64::INFINITY);
    let e = p.to_file_json().unwrap_err().to_string();
    assert!(e.contains("can't be saved"), "{e}");
    assert!(crate::is_newer_version("0.2.0", "0.1.9") && crate::is_newer_version("1.0.0-rc.1", "0.9.9"));
    assert!(!crate::is_newer_version("0.1.1", "0.1.1") && !crate::is_newer_version("0.1.0", "0.1.1"));
}

#[test]
fn project_files_refuse_newer_schemas() {
    let p = Project { schema: crate::SCHEMA_VERSION + 1, ..Project::default() };
    let expected = format!(
        "the project can't be saved: it holds a value a project file can't store (project schema {} is newer than this version supports ({}))",
        p.schema,
        crate::SCHEMA_VERSION
    );
    assert_eq!(p.to_file_json().unwrap_err().to_string(), expected);
    assert_eq!(p.to_file_json_with_view(&crate::SavedView::default(), false).unwrap_err().to_string(), expected);
}

#[test]
fn saved_files_reopen_in_pretty_and_compact_form() {
    let (p, _cid) = project_with_layer();
    assert_eq!(Project::from_json(&p.to_file_json().unwrap()).unwrap(), p, "the pretty project file");
    assert_eq!(Project::from_json(&p.to_json_compact()).unwrap(), p, "compact JSON");
}

/// A project file read back and saved again is the same text, indented and compact (Save Compact
/// Project Files), with its saved view.
#[test]
fn project_files_save_again_byte_for_byte() {
    let (p, cid) = project_with_layer();
    let view = crate::SavedView {
        active_comp: Some(cid),
        open_comps: vec![cid],
        comp_times: [(cid, effectcraft_time::Tick(4_237_833_600))].into(),
        views3d: [(cid, serde_json::json!({"current": "Custom1", "panes": ["Left"]}))].into(),
        view_layout: Some(4),
    };
    for compact in [false, true] {
        let text = p.to_file_json_with_view(&view, compact).unwrap();
        let prefix = if compact { "{\"savedBy\":\"" } else { "{\n  \"savedBy\": \"" };
        assert!(text.starts_with(&format!("{prefix}{}\"", crate::APP_VERSION)), "compact {compact}: {text}");
        assert_eq!(text.contains('\n'), !compact);
        let again = Project::from_json(&text).unwrap().to_file_json_with_view(&crate::saved_view(&text), compact).unwrap();
        assert_eq!(again, text, "compact {compact}");
    }
}

#[test]
fn project_files_remember_the_open_comps() {
    let (p, cid) = project_with_layer();
    let view = crate::SavedView {
        active_comp: Some(cid),
        open_comps: vec![cid],
        comp_times: [(cid, effectcraft_time::Tick(4_237_833_600))].into(),
        views3d: [(cid, serde_json::json!({"current": "Custom1", "panes": ["Left"]}))].into(),
        view_layout: Some(4),
    };
    let text = p.to_file_json_with_view(&view, false).unwrap();
    assert_eq!(crate::saved_view(&text), view);
    // Older versions read the project the same way, so they open the file and ignore the view.
    assert_eq!(Project::from_json(&text).unwrap(), p, "the view is not part of the project");
    // Files from before #748 have no view; a garbled one is ignored, not an error.
    assert_eq!(crate::saved_view(&p.to_file_json().unwrap()), crate::SavedView::default());
    let odd = text.replacen(&format!("\"activeComp\": {}", cid.0), "\"activeComp\": \"Main\"", 1);
    assert_eq!(crate::saved_view(&odd), crate::SavedView { active_comp: None, ..view.clone() });
    // Entries that aren't an id and a whole tick count are skipped; the rest are kept.
    let times = text.replacen("\"compTimes\": {", "\"compTimes\": {\"x\": 1, \"7\": \"a\", \"8\": 1.5, \"9\": -4,", 1);
    let expect = [(cid, effectcraft_time::Tick(4_237_833_600)), (crate::ItemId(9), effectcraft_time::Tick(-4))].into();
    assert_eq!(crate::saved_view(&times).comp_times, expect);
    let not_a_map = text.replacen("\"compTimes\": {", "\"compTimes\": [], \"unused\": {", 1);
    assert_eq!(crate::saved_view(&not_a_map), crate::SavedView { comp_times: Default::default(), ..view });
}

/// The Project panel's "used N times": layers in every comp that use the item directly, a precomp
/// counted by the comps it is nested in, and an unused item used by nothing.
#[test]
fn item_users_count_layers_in_every_comp() {
    let (mut p, main) = project_with_layer();
    let sid = p.find_by_name("Red Solid").unwrap().id;
    let comp = p.comp(main).unwrap().clone();
    let pre = p.add_item("A Precomp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let unused = p.add_item("Unused", effectcraft_color::Label::Red, None, ItemKind::Solid(Solid { color: [0.0; 3], width: 8, height: 8, pixel_aspect: 1.0 }));
    // Two more layers of the solid in the precomp (it starts with one, cloned from Main), and the
    // precomp nested in Main.
    for _ in 0..2 {
        let l = build::layer(&mut p, &comp, "Red Solid", LayerSource::Solid { item: sid }, (1920, 1080), None);
        p.comp_mut(pre).unwrap().layers.push(l);
    }
    let nest = build::layer(&mut p, &comp, "A Precomp", LayerSource::Comp { item: pre }, (1920, 1080), None);
    p.comp_mut(main).unwrap().layers.push(nest);
    // Ordered by comp name: "A Precomp" before "Main".
    assert_eq!(p.item_users(sid), vec![(pre, 3), (main, 1)]);
    assert_eq!(p.item_users(pre), vec![(main, 1)]);
    assert!(p.item_users(unused).is_empty());
    assert!(p.item_users(main).is_empty());
}

/// A project of `n` empty comps; `links` adds a precomp layer of comp `b` inside comp `a`
/// (indexes into the returned ids).
fn comp_graph(n: usize, links: &[(usize, usize)]) -> (Project, Vec<crate::ItemId>) {
    let mut p = Project::default();
    let ids: Vec<crate::ItemId> = (0..n)
        .map(|i| {
            p.add_item(
                &format!("C{i}"),
                effectcraft_color::Label::None,
                None,
                ItemKind::Comp(Comp::new(8, 8, FrameRate::FPS_25, Tick::from_seconds_f64(1.0)).into()),
            )
        })
        .collect();
    for &(a, b) in links {
        let outer = p.comp(ids[a]).unwrap().clone();
        let l = build::layer(&mut p, &outer, "pre", LayerSource::Comp { item: ids[b] }, (8, 8), None);
        let ItemKind::Comp(c) = &mut p.item_mut(ids[a]).unwrap().kind else { panic!("comp") };
        std::sync::Arc::make_mut(c).layers.push(l);
    }
    (p, ids)
}

#[test]
fn comp_contains_ends_on_cycles_long_chains_and_shared_precomps() {
    // A ⇄ B cycle, C unrelated: the walk used to recurse until the stack ran out (#1237).
    let (p, c) = comp_graph(3, &[(0, 1), (1, 0)]);
    assert!(!p.comp_contains(c[0], c[2]));
    assert!(p.comp_contains(c[0], c[1]) && p.comp_contains(c[1], c[0]));
    // A comp nesting itself.
    let (p, c) = comp_graph(2, &[(0, 0)]);
    assert!(!p.comp_contains(c[0], c[1]));
    assert!(p.comp_contains(c[0], c[0]));
    // A target reached through a cycle.
    let (p, c) = comp_graph(3, &[(0, 1), (1, 0), (1, 2)]);
    assert!(p.comp_contains(c[0], c[2]));
    assert!(!p.comp_contains(c[2], c[0]));
    // 40 levels of diamonds: 2^40 paths, each comp visited once.
    let mut links = vec![];
    for i in 0..40 {
        let (top, l, r, bottom) = (i * 3, i * 3 + 1, i * 3 + 2, i * 3 + 3);
        links.extend([(top, l), (top, r), (l, bottom), (r, bottom)]);
    }
    let (p, c) = comp_graph(121, &links);
    let t0 = std::time::Instant::now();
    assert!(p.comp_contains(c[0], c[120]));
    assert!(!p.comp_contains(c[120], c[0]));
    assert!(t0.elapsed() < std::time::Duration::from_secs(1), "{:?}", t0.elapsed());
    // A chain 20 000 comps deep (a deep recursion's stack frames).
    let n = 20_000;
    let (p, c) = comp_graph(n, &(0..n - 1).map(|i| (i, i + 1)).collect::<Vec<_>>());
    assert!(p.comp_contains(c[0], c[n - 1]));
    assert!(!p.comp_contains(c[n - 1], c[0]));
}

/// Interpret Footage ▸ Cineon Settings: the 10 Bit Black and White Points become the converted
/// points, Current Gamma 1 gives linear light, Highlight Rolloff 0 keeps over-range values and
/// a higher one ramps them off; the settings apply only to DPX and Cineon files, and projects
/// saved without them read the defaults.
#[test]
fn cineon_settings_convert_log_code_values() {
    use crate::{CineonSettings, CineonUnits, Footage};
    let code = |v: f32| v / 1023.0;
    let c = CineonSettings { log_conversion: true, rolloff: 0.0, ..Default::default() };
    assert!(c.convert(code(95.0)).abs() < 1e-6, "black point");
    assert!((c.convert(code(685.0)) - 1.0).abs() < 1e-5, "white point");
    // Code 400: (10^(-0.95) - 10^(-1.9667)) / (1 - 10^(-1.9667)) = 0.10251 linear, ^(1/1.7).
    assert!((c.convert(code(400.0)) - 0.26190).abs() < 1e-4, "{}", c.convert(code(400.0)));
    let linear = CineonSettings { gamma: 1.0, ..c };
    assert!((linear.convert(code(400.0)) - 0.10251).abs() < 1e-4, "{}", linear.convert(code(400.0)));
    assert!(c.convert(code(1023.0)) > 1.5, "over range kept: {}", c.convert(code(1023.0)));
    // The default rolloff (20) ramps the white point and above off, up to 1.
    let rolled = CineonSettings { rolloff: 20.0, ..c };
    let (w, mid, top) = (rolled.convert(code(685.0)), rolled.convert(code(720.0)), rolled.convert(code(1023.0)));
    assert!(w > 0.8 && w < mid && mid < top && top <= 1.0, "{w} {mid} {top}");
    let points = CineonSettings { converted_black: 64.0, converted_white: 940.0, ..c };
    assert!((points.convert(code(95.0)) - 64.0 / 1023.0).abs() < 1e-5);
    assert!((points.convert(code(685.0)) - 940.0 / 1023.0).abs() < 1e-5);
    // Units.
    assert_eq!(CineonUnits::parse("8-bit"), Some(CineonUnits::EightBit));
    assert!(CineonUnits::ALL.iter().all(|u| CineonUnits::parse(u.id()) == Some(*u)));
    // DPX and Cineon files only, and only with Logarithmic Conversion on.
    let on = CineonSettings { log_conversion: true, ..Default::default() };
    let dpx = Footage { path: "/m/plate.0001.DPX".into(), cineon: on, ..Default::default() };
    assert!(dpx.cineon_applies());
    assert!(Footage { path: "/m/scan.cin".into(), cineon: on, ..Default::default() }.cineon_applies());
    assert!(!Footage { path: "/m/still.png".into(), cineon: on, ..Default::default() }.cineon_applies());
    assert!(!Footage { path: "/m/plate.dpx".into(), ..Default::default() }.cineon_applies());
    // Saved only when changed; read back, and absent in older projects.
    let plain = serde_json::to_value(Footage { path: "/m/a.dpx".into(), ..Default::default() }).unwrap();
    assert!(plain.get("cineon").is_none(), "{plain}");
    let saved = serde_json::to_string(&dpx).unwrap();
    assert_eq!(serde_json::from_str::<Footage>(&saved).unwrap().cineon, on);
    assert_eq!(serde_json::from_value::<Footage>(plain).unwrap().cineon, CineonSettings::default());
}

/// Tone Map HDR to SDR applies to Rec. 2100 HLG footage only, and not under Preserve RGB. It is
/// saved only when on, and footage saved without it (every project from before it existed)
/// reads as off.
#[test]
fn tone_map_hdr_is_hlg_only_and_off_in_older_projects() {
    use crate::{ColorSpace, Footage};
    let hlg = Footage { path: "/m/clip.mov".into(), color_profile: Some(ColorSpace::Rec2100Hlg), tone_map_hdr: true, ..Default::default() };
    assert!(hlg.tone_map_hdr_applies());
    assert!(!Footage { tone_map_hdr: false, ..hlg.clone() }.tone_map_hdr_applies());
    assert!(!Footage { preserve_rgb: true, ..hlg.clone() }.tone_map_hdr_applies());
    for other in [None, Some(ColorSpace::Rec2100Pq), Some(ColorSpace::Rec2020), Some(ColorSpace::Srgb)] {
        assert!(!Footage { color_profile: other, ..hlg.clone() }.tone_map_hdr_applies(), "{other:?}");
    }
    let saved = serde_json::to_value(&hlg).unwrap();
    assert_eq!(saved["tone_map_hdr"], true, "{saved}");
    assert!(serde_json::from_value::<Footage>(saved.clone()).unwrap().tone_map_hdr_applies());
    let mut old = saved;
    old.as_object_mut().unwrap().remove("tone_map_hdr");
    let old: Footage = serde_json::from_value(old).unwrap();
    assert!(!old.tone_map_hdr && old.color_profile == Some(ColorSpace::Rec2100Hlg));
    assert!(serde_json::to_value(&old).unwrap().get("tone_map_hdr").is_none());
}

/// A Wiggle Paths 100 000 groups deep gets Spatial Phase on a 2 MiB stack.
#[test]
fn upgrading_deeply_nested_shape_groups_fits_a_small_stack() {
    let n = 100_000;
    let mut next = 1;
    let mut contents = build::shape_simple_op(&mut Ids(&mut next), "wiggle").unwrap();
    contents.children.retain(|c| c.match_id() != "spatialPhase");
    for _ in 0..n {
        let uid = Ids(&mut next).alloc();
        contents = crate::PropGroup::new(uid, "group", "Group 1").with(contents);
    }
    let h = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            let added = build::upgrade_shape_contents(&mut Ids(&mut next), &mut contents);
            (added, contents)
        })
        .unwrap();
    let (added, mut g) = h.join().unwrap();
    assert!(added);
    // One level at a time: dropping the whole tree would recurse as deep as it is nested.
    let mut depth = 0;
    while g.match_id == "group" {
        let Some(crate::Node::Group(child)) = g.children.pop() else { panic!("a nested group") };
        g = child;
        depth += 1;
    }
    assert_eq!(depth, n);
    let ids: Vec<&str> = g.children.iter().map(|c| c.match_id()).collect();
    assert_eq!(ids, ["size", "detail", "points", "speed", "correlation", "phase", "spatialPhase", "seed"]);
}

/// Music in a precomp is heard, and so not silent, when a layer of a comp nesting it picks the
/// precomp layer (an Audio Waveform drawing the precomp's mix).
#[test]
fn music_in_a_precomp_a_waveform_picks_is_not_silent() {
    use crate::{Footage, FootageKind, GroupKind};
    let (mut p, inner) = project_with_layer();
    let song = p.add_item(
        "song.wav",
        effectcraft_color::Label::None,
        None,
        ItemKind::Footage(Footage { kind: FootageKind::Audio, has_video: false, has_audio: true, ..Default::default() }),
    );
    let comp = p.comp(inner).unwrap().clone();
    let music = build::layer(&mut p, &comp, "Music", LayerSource::Footage { item: song }, (1920, 1080), None);
    let music_id = music.id;
    p.comp_mut(inner).unwrap().layers.push(music);
    let outer = p.add_item("Outer", effectcraft_color::Label::None, None, ItemKind::Comp(comp.clone().into()));
    let pre = build::layer(&mut p, &comp, "Pre", LayerSource::Comp { item: inner }, (1920, 1080), None);
    let pre_id = pre.id;
    p.comp_mut(outer).unwrap().layers.push(pre);
    let silent = |p: &Project| p.silent_layers(inner, p.comp(inner).unwrap(), &p.heard_layers()).contains(&music_id);
    assert!(silent(&p), "nothing draws the precomp's audio");
    let mut n = 1_000_000;
    let mut ids = build::Ids(&mut n);
    let mut g = ids.group("waveform", "Audio Waveform");
    g.kind = GroupKind::Effect { effect: "ec.generate.audiowaveform".into() };
    g.children.push(ids.prop("audioLayer", "Audio Layer", Value::Layer(Some(pre_id.0))).into());
    let solid = p.comp(outer).unwrap().layers[0].id;
    p.comp_mut(outer).unwrap().layer_mut(solid).unwrap().props.group_mut("effects").unwrap().children.push(g.into());
    assert!(!silent(&p), "the outer comp's waveform draws the music");
}

/// Layers that can't change the picture: music, hidden layers nothing reads. A hidden matte is
/// read by the layer it mattes; nulls and cameras are never silent.
#[test]
fn silent_layers_are_music_and_unread_hidden_layers() {
    use crate::{Footage, FootageKind, LayerId, MatteKind, TrackMatte};
    let (mut p, cid) = project_with_layer();
    let comp = p.comp(cid).unwrap().clone();
    let song = p.add_item(
        "song.wav",
        effectcraft_color::Label::None,
        None,
        ItemKind::Footage(Footage { kind: FootageKind::Audio, has_video: false, has_audio: true, ..Default::default() }),
    );
    let add = |p: &mut Project, name: &str, source: LayerSource| {
        let l = build::layer(p, &comp, name, source, (1920, 1080), None);
        let id = l.id;
        p.comp_mut(cid).unwrap().layers.push(l);
        id
    };
    let music = add(&mut p, "Music", LayerSource::Footage { item: song });
    let solid = p.comp(cid).unwrap().layers[0].source.clone();
    let hidden = add(&mut p, "Hidden", solid.clone());
    let matte = add(&mut p, "Matte", solid);
    let null = add(&mut p, "Null", LayerSource::Null);
    let first = p.comp(cid).unwrap().layers[0].id;
    let c = p.comp_mut(cid).unwrap();
    for id in [hidden, matte, null] {
        c.layer_mut(id).unwrap().switches.video = false;
    }
    c.layer_mut(first).unwrap().track_matte = Some(TrackMatte { layer: matte, kind: MatteKind::Alpha });
    let c = p.comp(cid).unwrap();
    assert_eq!(p.silent_layers(cid, c, &p.heard_layers()).into_iter().collect::<Vec<LayerId>>(), vec![music, hidden]);
    // Solo hides every other layer, so a soloed music or hidden layer changes the picture.
    for (soloed, rest) in [(music, hidden), (hidden, music)] {
        let mut q = p.clone();
        q.comp_mut(cid).unwrap().layer_mut(soloed).unwrap().switches.solo = true;
        assert_eq!(q.silent_layers(cid, q.comp(cid).unwrap(), &q.heard_layers()).into_iter().collect::<Vec<LayerId>>(), vec![rest]);
    }
}

/// Plug-in effects read their input at other times (plug-in API 2), so a precomp under one is
/// re-rendered over its whole span; built-in effects only when they are on the list.
#[test]
fn plug_in_effects_read_other_frames() {
    assert!(crate::reads_other_frames("org.example.glow"));
    assert!(crate::reads_other_frames("ec.time.echo"));
    assert!(!crate::reads_other_frames("ec.blur.gaussian"));
}

/// An item whose parent is a composition (or an item that is not there) lists under no folder, and
/// the AEP export lost it without a word (review finding): opening such a file moves it to the top
/// level and says so; a parent that is a folder stays.
#[test]
fn an_item_inside_a_non_folder_moves_to_the_top_level_when_a_project_is_opened() {
    let mut p = Project::default();
    let folder = p.add_item("Folder", Default::default(), None, ItemKind::Folder);
    let comp = p.add_item(
        "Comp",
        Default::default(),
        None,
        ItemKind::Comp(std::sync::Arc::new(Comp::new(64, 36, FrameRate::new(25, 1), Tick::from_seconds_f64(1.0)))),
    );
    let inside_folder = p.add_item("Fine", Default::default(), Some(folder), ItemKind::Folder);
    let inside_comp = p.add_item("Inside comp", Default::default(), None, ItemKind::Folder);
    let orphan = p.add_item("Orphan", Default::default(), None, ItemKind::Folder);
    if let Some(i) = p.item_mut(inside_comp) {
        i.parent = Some(comp);
    }
    if let Some(i) = p.item_mut(orphan) {
        i.parent = Some(crate::ItemId(9_999));
    }
    let (q, notes) = Project::from_json_repaired(&p.to_json()).expect("opens");
    assert_eq!(q.item(inside_folder).and_then(|i| i.parent), Some(folder));
    assert_eq!(q.item(inside_comp).and_then(|i| i.parent), None);
    assert_eq!(q.item(orphan).and_then(|i| i.parent), None);
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes.iter().all(|n| n.contains("not a folder")), "{notes:?}");
    // Nothing to repair in a sound project.
    assert!(Project::from_json_repaired(&q.to_json()).expect("opens").1.is_empty());
}

/// #3324: a layer of [`project_with_layer`] with `add` applied and three keys (at 1, 2 and 3 s)
/// with `values` on the property at `path`, and that layer with the middle key's value `mid`.
fn middle_key_edit(add: impl FnOnce(&mut Ids, &mut crate::Layer), path: &str, values: [Value; 3], mid: Value) -> (crate::Layer, crate::Layer) {
    let (mut p, cid) = project_with_layer();
    let mut l = p.comp(cid).unwrap().layers[0].clone();
    add(&mut Ids(&mut p.next_id), &mut l);
    l.props.prop_mut(path).unwrap_or_else(|| panic!("{path}")).keys =
        values.into_iter().zip([1.0, 2.0, 3.0]).map(|(v, s)| Keyframe::new(Tick::from_seconds_f64(s), v)).collect();
    let mut edited = l.clone();
    edited.props.prop_mut(path).unwrap().keys[1].value = mid;
    (l, edited)
}

/// The span of a middle-key edit: from the first key to the last (1 to 3 s).
fn first_to_last_key() -> Option<Vec<(Tick, Tick)>> {
    Some(vec![(Tick::from_seconds_f64(1.0), Tick::from_seconds_f64(3.0))])
}

/// An effect instance as `effects::instantiate` builds it: `params` under its group, or under a
/// `master` group (Exposure's `master/exposure`).
fn effect(ids: &mut Ids, id: &str, params: Vec<crate::Property>) -> crate::PropGroup {
    let mut fx = ids.group(id, id);
    fx.kind = crate::GroupKind::Effect { effect: id.into() };
    for p in params {
        fx.children.push(p.into());
    }
    fx
}

fn exposure(ids: &mut Ids) -> crate::PropGroup {
    let master = ids.group("master", "Master").with(ids.prop("exposure", "Exposure", Value::Scalar(0.0)));
    let mut fx = effect(ids, "ec.color.exposure", vec![]);
    fx.children.push(master.into());
    fx
}

fn add_effect(l: &mut crate::Layer, fx: crate::PropGroup) {
    l.props.sub_mut("effects").unwrap().children.push(fx.into());
}

fn scalars(v: [f64; 3]) -> [Value; 3] {
    v.map(Value::Scalar)
}

/// A key edit on an effect parameter (inside the effect's Master group) keeps the frames
/// outside its keys, as a Transform key edit does (#3324).
#[test]
fn an_effect_key_edit_reaches_only_its_keys() {
    let (a, b) = middle_key_edit(|ids, l| add_effect(l, exposure(ids)), "effects/#1/master/exposure", scalars([0.0, 1.0, 0.0]), Value::Scalar(2.0));
    assert_eq!(b.keyframe_spans(&a, true, false), first_to_last_key());
    assert_eq!(a.keyframe_spans(&b, true, false), first_to_last_key());
}

/// A key edit on a shape's path inside a shape group keeps the frames outside its keys (#3324).
#[test]
fn a_shape_path_key_edit_reaches_only_its_keys() {
    let path = |w: f64| Value::Path(ShapePath::ellipse([0.0, 0.0], w, 10.0));
    let (a, b) = middle_key_edit(
        |ids, l| {
            let shape = build::shape_path(ids, ShapePath::ellipse([0.0, 0.0], 10.0, 10.0));
            let fill = build::shape_fill(ids, [1.0, 0.0, 0.0, 1.0]);
            let group = build::shape_group(ids, "Group 1", vec![shape, fill]);
            l.props.children.push(build::contents(ids).with(group).into());
        },
        "contents/group#1/contents/path#1/path",
        [path(10.0), path(20.0), path(10.0)],
        path(40.0),
    );
    assert_eq!(b.keyframe_spans(&a, true, false), first_to_last_key());
}

/// A key edit on a text animator's property keeps the frames outside its keys, and so does one
/// on Source Text (hold keys) (#3324).
#[test]
fn text_key_edits_reach_only_their_keys() {
    let text = |ids: &mut Ids, l: &mut crate::Layer| {
        let mut t = build::text(ids, effectcraft_keyframe::TextDoc::plain("Hello"));
        let opacity = build::text_anim_prop(ids, "opacity").unwrap();
        let animator = build::text_animator(ids, "Animator 1", vec![opacity]);
        t.sub_mut("animators").unwrap().children.push(animator.into());
        l.props.children.push(t.into());
    };
    let doc = |s: &str| Value::Text(Box::new(effectcraft_keyframe::TextDoc::plain(s)));
    let (a, b) = middle_key_edit(text, "text/sourceText", [doc("a"), doc("b"), doc("c")], doc("B"));
    assert_eq!(b.keyframe_spans(&a, true, false), first_to_last_key());
}

/// An expression anywhere on the layer can read the keyed property at other times: an effect key
/// edit then reaches the layer's whole span (#3324).
#[test]
fn an_expression_elsewhere_on_the_layer_keeps_the_whole_span() {
    let (a, b) = middle_key_edit(
        |ids, l| {
            add_effect(l, exposure(ids));
            l.props.prop_mut("transform/rotation").unwrap().expr = Some(crate::Expression { text: "time * 10".into(), enabled: true });
        },
        "effects/#1/master/exposure",
        scalars([0.0, 1.0, 0.0]),
        Value::Scalar(2.0),
    );
    assert_eq!(b.keyframe_spans(&a, true, false), None);
}

/// A change of the tree's structure reaches the layer's whole span: an effect added (even beside
/// a key edit), and a group header (an effect switched off) (#3324).
#[test]
fn an_effect_added_or_switched_off_keeps_the_whole_span() {
    let (a, b) = middle_key_edit(|ids, l| add_effect(l, exposure(ids)), "effects/#1/master/exposure", scalars([0.0, 1.0, 0.0]), Value::Scalar(2.0));
    let mut added = a.clone();
    add_effect(&mut added, effect(&mut Ids(&mut 10_000), "ec.channel.invert", vec![]));
    assert_eq!(added.keyframe_spans(&a, true, false), None);
    let mut both = b.clone();
    add_effect(&mut both, effect(&mut Ids(&mut 10_000), "ec.channel.invert", vec![]));
    assert_eq!(both.keyframe_spans(&a, true, false), None);
    let mut off = b.clone();
    off.props.group_mut("effects/#1").unwrap().enabled = false;
    assert_eq!(off.keyframe_spans(&a, true, false), None);
}

/// Effects that read their own parameters at other times (Write-on's dabs since the layer's
/// start, Radio Waves' birth values, Transform's own shutter) reach the layer's whole span with a
/// key edit of theirs, not with one of another effect on the layer (#3324).
#[test]
fn effects_reading_their_parameters_elsewhen_keep_the_whole_span() {
    let v2 = |x: f64| Value::Vec2([x, 0.0]);
    let write_on = |ids: &mut Ids| {
        let p = ids.prop("brushPosition", "Brush Position", v2(0.0));
        effect(ids, "ec.generate.writeon", vec![p])
    };
    let (a, b) = middle_key_edit(|ids, l| add_effect(l, write_on(ids)), "effects/#1/brushPosition", [v2(0.0), v2(5.0), v2(0.0)], v2(9.0));
    assert_eq!(b.keyframe_spans(&a, true, false), None);
    let radio = |ids: &mut Ids| {
        let p = ids.prop("producePoint", "Producer Point", v2(0.0));
        effect(ids, "ec.generate.radiowaves", vec![p])
    };
    let (a, b) = middle_key_edit(|ids, l| add_effect(l, radio(ids)), "effects/#1/producePoint", [v2(0.0), v2(5.0), v2(0.0)], v2(9.0));
    assert_eq!(b.keyframe_spans(&a, true, false), None);
    // Transform: its own Shutter Angle reaches past the comp's shutter, the comp's doesn't unless
    // the layer is stretched (Transform samples its shutter in layer time).
    for (comp_shutter, stretch, want) in [(false, 100.0, None), (true, 100.0, first_to_last_key()), (true, 200.0, None)] {
        let transform = |ids: &mut Ids, l: &mut crate::Layer| {
            let shutter = ids.prop("useCompositionShutterAngle", "Use Composition's Shutter Angle", Value::Bool(comp_shutter));
            let rotation = ids.prop("rotation", "Rotation", Value::Scalar(0.0));
            add_effect(l, effect(ids, "ec.distort.transform", vec![shutter, rotation]));
            l.stretch = stretch;
        };
        let (a, b) = middle_key_edit(transform, "effects/#1/rotation", scalars([0.0, 10.0, 0.0]), Value::Scalar(20.0));
        let want = want.map(|_| vec![(a.comp_time(Tick::from_seconds_f64(1.0)), a.comp_time(Tick::from_seconds_f64(3.0)))]);
        assert_eq!(b.keyframe_spans(&a, true, false), want, "comp shutter {comp_shutter}, stretch {stretch}");
    }
    // Another effect's key edit beside a Write-on.
    let (a, b) = middle_key_edit(
        |ids, l| {
            add_effect(l, write_on(ids));
            add_effect(l, exposure(ids));
        },
        "effects/#2/master/exposure",
        scalars([0.0, 1.0, 0.0]),
        Value::Scalar(2.0),
    );
    assert_eq!(b.keyframe_spans(&a, true, false), first_to_last_key());
}

/// The Essential Properties feed a nested comp, and audio something draws (a waveform reads a
/// stretch of it): a key edit there reaches the layer's whole span. Audio nothing draws doesn't
/// count at all (#3324).
#[test]
fn essential_properties_and_heard_audio_keep_the_whole_span() {
    let (a, b) = middle_key_edit(
        |ids, l| {
            let mut g = ids.group("essentialProperties", "Essential Properties").with(ids.prop("control1", "Size", Value::Scalar(0.0)));
            g.kind = crate::GroupKind::Essential { overridden: vec![] };
            l.props.children.push(g.into());
        },
        "essentialProperties/control1",
        scalars([0.0, 1.0, 0.0]),
        Value::Scalar(2.0),
    );
    assert_eq!(b.keyframe_spans(&a, true, false), None);
    let (a, b) = middle_key_edit(
        |ids, l| l.props.children.push(build::audio(ids).into()),
        "audio/levels",
        [Value::Vec2([0.0; 2]), Value::Vec2([-6.0; 2]), Value::Vec2([0.0; 2])],
        Value::Vec2([-12.0; 2]),
    );
    assert_eq!(b.keyframe_spans(&a, true, true), None, "heard");
    assert_eq!(b.keyframe_spans(&a, true, false), Some(vec![]), "not heard: the picture is the same");
}

/// A property tree nested deeper than the walk goes counts as changed everywhere (#3324).
#[test]
fn a_deeply_nested_key_edit_keeps_the_whole_span() {
    // 100 groups around a property keyed at 1, 2 and 3 s with `mid` in the middle (the same uids
    // each time).
    let deep = |mid: f64| {
        let mut n = 50_000;
        let ids = &mut Ids(&mut n);
        let mut x = ids.prop("x", "X", Value::Scalar(0.0));
        x.keys = [0.0, mid, 0.0].into_iter().zip([1.0, 2.0, 3.0]).map(|(v, s)| Keyframe::new(Tick::from_seconds_f64(s), Value::Scalar(v))).collect();
        let mut g = ids.group("g", "G").with(x);
        for _ in 0..100 {
            g = ids.group("g", "G").with(g);
        }
        g
    };
    let (p, cid) = project_with_layer();
    let (mut a, mut b) = (p.comp(cid).unwrap().layers[0].clone(), p.comp(cid).unwrap().layers[0].clone());
    a.props.children.push(deep(1.0).into());
    b.props.children.push(deep(2.0).into());
    assert_eq!(b.keyframe_spans(&a, true, false), None);
    // (a Transform key edit beside the same deep tree keeps its span)
    let (a, b) = middle_key_edit(|_, l| l.props.children.push(deep(1.0).into()), "transform/opacity", scalars([100.0, 0.0, 100.0]), Value::Scalar(50.0));
    assert_eq!(b.keyframe_spans(&a, true, false), first_to_last_key());
}

/// On a reversed layer (negative stretch) the first keys play last: an edit of the first key
/// reaches from the next keys' time to the out point, not from the in point (#3324).
#[test]
fn a_first_key_edit_on_a_reversed_layer_reaches_the_out_point() {
    // (a layer from 0 to 10 s reversed: start 10 s, so layer time t shows at 10 - t)
    let reversed = |_: &mut Ids, l: &mut crate::Layer| (l.stretch, l.start_time) = (-100.0, Tick::from_seconds_f64(10.0));
    let (a, _) = middle_key_edit(reversed, "transform/opacity", scalars([100.0, 0.0, 100.0]), Value::Scalar(0.0));
    let mut b = a.clone();
    b.props.prop_mut("transform/opacity").unwrap().keys[0].value = Value::Scalar(50.0);
    let spans = b.keyframe_spans(&a, true, false).unwrap();
    let (s, e) = spans[0];
    assert_eq!(spans.len(), 1);
    // Keys at layer 1, 2, 3 s show at 9, 8, 7 s; the first key's edit reaches 7 s (its second key
    // after) through the out point.
    assert_eq!((s, e), (Tick::from_seconds_f64(7.0), a.out_point), "{spans:?}");
}

/// The renderer reads some properties at other times: Position under Auto-Orient Along Path (a
/// still layer keeps its last direction of travel) and a model's animation clip (it plays from the
/// key that chose it). Their key edits reach the layer's whole span (#3324).
#[test]
fn properties_the_renderer_reads_elsewhen_keep_the_whole_span() {
    let v3 = |x: f64| Value::Vec3([x, 0.0, 0.0]);
    let (a, b) = middle_key_edit(|_, l| l.auto_orient = crate::AutoOrient::AlongPath, "transform/position", [v3(0.0), v3(5.0), v3(9.0)], v3(2.0));
    assert_eq!(b.keyframe_spans(&a, true, false), None);
    let (a, b) = middle_key_edit(|_, _| {}, "transform/position", [v3(0.0), v3(5.0), v3(9.0)], v3(2.0));
    assert_eq!(b.keyframe_spans(&a, true, false), first_to_last_key(), "without Auto-Orient");
    let (a, b) = middle_key_edit(
        |ids, l| {
            let g = ids.group("geometryOptions", "Geometry Options").with(ids.prop("animation", "Animation", Value::Enum(0)));
            l.props.children.push(g.into());
        },
        "geometryOptions/animation",
        [Value::Enum(0), Value::Enum(1), Value::Enum(1)],
        Value::Enum(0),
    );
    assert_eq!(b.keyframe_spans(&a, true, false), None);
}

#[test]
fn creation_metadata_stays_out_of_debug_cache_keys() {
    use crate::PropGroup;
    let plain = PropGroup::new(1, "contents/star", "Polystar");
    let mut tagged = plain.clone();
    tagged.polystar_created_as_star = Some(true);
    tagged.merge_created_as_add = Some(true);
    assert_eq!(format!("{plain:?}"), format!("{tagged:?}"));
}

#[test]
fn dirty_spans_match_layers_across_stack_edits() {
    let (mut p, id) = project_with_layer();
    let mut second = p.comp(id).unwrap().layers[0].clone();
    second.id = crate::LayerId(p.alloc());
    let split = Tick::from_seconds_f64(4.0);
    second.in_point = split;
    let end = second.out_point;
    let c = p.comp_mut(id).unwrap();
    c.shutter_angle = 0.0;
    c.shutter_phase = 0.0;
    c.layers.push(second);
    let dirty = |q: &Project| q.dirty_spans(&p, id, &p.heard_layers().union(&q.heard_layers()), false);

    // A reorder reaches only where the swapped layers both draw: the second layer's span.
    let mut q = p.clone();
    q.comp_mut(id).unwrap().layers.swap(0, 1);
    assert_eq!(dirty(&q).map(covered), Some(vec![(split, end)]));

    let mut q = p.clone();
    q.comp_mut(id).unwrap().layers.remove(1);
    assert_eq!(dirty(&q), Some(vec![(split, end)]));

    let unsplit = q.clone();
    let mut tail = q.comp(id).unwrap().layers[0].clone();
    tail.id = crate::LayerId(q.alloc());
    tail.in_point = split;
    let layers = &mut q.comp_mut(id).unwrap().layers;
    layers[0].out_point = split;
    layers.insert(0, tail);
    assert_eq!(q.dirty_spans(&unsplit, id, &q.heard_layers(), false), Some(vec![(split, end)]));

    // A malformed stack repeats the first id. Matching the last occurrence instead would
    // incorrectly dirty the first half too.
    let mut repeated = unsplit;
    let mut duplicate = repeated.comp(id).unwrap().layers[0].clone();
    duplicate.in_point = split;
    duplicate.start_time = split;
    repeated.comp_mut(id).unwrap().layers.push(duplicate);
    let c = repeated.comp(id).unwrap();
    assert_eq!(c.changed_spans(c, false, &|_| false, false, &[]), Some(vec![(split, end)]));
}

/// The time `spans` cover, overlapping and touching spans merged: what is dirty, not how it is cut.
fn covered(mut spans: Vec<(Tick, Tick)>) -> Vec<(Tick, Tick)> {
    spans.sort_unstable();
    let mut out: Vec<(Tick, Tick)> = Vec::new();
    for (s, e) in spans {
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

fn secs(s: f64) -> Tick {
    Tick::from_seconds_f64(s)
}

/// A comp of solids spanning `spans` (seconds, top first) without a shutter.
fn stack(spans: &[(f64, f64)]) -> (Project, crate::ItemId) {
    let (mut p, id) = project_with_layer();
    let base = p.comp(id).unwrap().layers[0].clone();
    let layers: Vec<_> = spans
        .iter()
        .map(|&(s, e)| {
            let mut l = base.clone();
            l.id = crate::LayerId(p.alloc());
            (l.in_point, l.out_point) = (secs(s), secs(e));
            l
        })
        .collect();
    let c = p.comp_mut(id).unwrap();
    c.shutter_angle = 0.0;
    c.shutter_phase = 0.0;
    c.layers = layers.into();
    (p, id)
}

fn stack_dirty(q: &Project, p: &Project, id: crate::ItemId) -> Option<Vec<(Tick, Tick)>> {
    q.dirty_spans(p, id, &p.heard_layers().union(&q.heard_layers()), false).map(covered)
}

/// A reorder reaches only where the moved layer passes over or under another: not where the
/// layers don't overlap, and not the time of a layer it did not cross.
#[test]
fn a_reorder_dirties_only_where_crossed_layers_overlap() {
    let (p, id) = stack(&[(0.0, 3.0), (5.0, 10.0)]);
    let mut q = p.clone();
    q.comp_mut(id).unwrap().layers.swap(0, 1);
    assert_eq!(stack_dirty(&q, &p, id), Some(vec![]), "apart in time");

    // `moved` goes below `crossed` only; `under` and `late` keep their place below it.
    let (moved, crossed) = ((2.0, 6.0), (1.0, 3.0));
    let (p, id) = stack(&[moved, crossed, (0.0, 10.0), (8.0, 10.0)]);
    let mut q = p.clone();
    q.comp_mut(id).unwrap().layers.swap(0, 1);
    let overlap = (secs(moved.0.max(crossed.0)), secs(moved.1.min(crossed.1)));
    assert_eq!(stack_dirty(&q, &p, id), Some(vec![overlap]));
}

/// `wiggle`, `random` and `seedRandom` seed from the layer's index: a layer with an expression
/// whose index changes (reordered, or a layer added above) may draw differently over its whole
/// span, even where nothing else draws. Without an expression its index doesn't matter.
#[test]
fn an_expression_layer_whose_index_shifts_is_dirty_over_its_span() {
    let wiggler = (5.0, 10.0);
    let span = (secs(wiggler.0), secs(wiggler.1));
    let covers = |spans: &[(Tick, Tick)]| spans.iter().any(|&(s, e)| s <= span.0 && e >= span.1);
    let touches = |spans: &[(Tick, Tick)]| spans.iter().any(|&(s, e)| s < span.1 && e > span.0);
    for expression in [true, false] {
        let (mut p, id) = stack(&[(0.0, 3.0), (0.0, 3.0), wiggler]);
        if expression {
            let position = p.comp_mut(id).unwrap().layers[2].props.prop_mut("transform/position").unwrap();
            position.expr = Some(crate::Expression { text: "wiggle(2, 50)".into(), enabled: true });
        }
        // Moved to the top: it passes over no layer that draws at its time.
        let mut moved = p.clone();
        moved.comp_mut(id).unwrap().layers.rotate_right(1);
        let moved = stack_dirty(&moved, &p, id);
        // A layer added above it.
        let mut added = p.clone();
        let mut top = p.comp(id).unwrap().layers[0].clone();
        top.id = crate::LayerId(added.alloc());
        added.comp_mut(id).unwrap().layers.insert(0, top);
        let added = stack_dirty(&added, &p, id).expect("an added layer reaches its own span");
        if expression {
            assert!(covers(&added), "added: {added:?}");
            assert!(moved.as_deref().is_some_and(covers), "moved: {moved:?}");
        } else {
            assert!(!touches(&added), "added without an expression: {added:?}");
            assert_eq!(moved, Some(vec![]), "moved without an expression");
        }
    }
}

/// An effect that reads its layer at other times (Echo) shows what a reorder changed there, such
/// as which of two swapped lights shines on it: a reorder reaches all of that layer.
#[test]
fn a_reorder_reaches_all_of_a_layer_reading_other_times() {
    for echo in [true, false] {
        let (mut p, id) = stack(&[(0.0, 1.0), (0.0, 1.0), (0.0, 5.0)]);
        if echo {
            add_effect(&mut p.comp_mut(id).unwrap().layers[2], effect(&mut Ids(&mut 10_000), "ec.time.echo", vec![]));
        }
        let mut q = p.clone();
        q.comp_mut(id).unwrap().layers.swap(0, 1);
        let dirty = stack_dirty(&q, &p, id).expect("a reorder keeps some frames");
        if echo {
            assert!(dirty.iter().any(|&(s, e)| s <= secs(0.0) && e >= secs(5.0)), "echo: {dirty:?}");
        } else {
            assert!(dirty.iter().all(|&(_, e)| e <= secs(1.0)), "without echo: {dirty:?}");
        }
    }
}

/// An expression can look a layer up in ways its text doesn't show (a name it computes): a reorder
/// reaches all of an expression layer, even one that keeps its index and crosses nothing.
#[test]
fn a_reorder_reaches_all_of_an_expression_layer_that_stays_put() {
    let still = (5.0, 10.0);
    let span = (secs(still.0), secs(still.1));
    for expression in [false, true] {
        let (mut p, id) = stack(&[(0.0, 1.0), (2.0, 3.0), still]);
        if expression {
            let position = p.comp_mut(id).unwrap().layers[2].props.prop_mut("transform/position").unwrap();
            position.expr = Some(crate::Expression { text: "value".into(), enabled: true });
        }
        let mut q = p.clone();
        q.comp_mut(id).unwrap().layers.swap(0, 1);
        let dirty = stack_dirty(&q, &p, id).expect("a reorder keeps some frames");
        if expression {
            assert!(dirty.iter().any(|&(s, e)| s <= span.0 && e >= span.1), "expression: {dirty:?}");
        } else {
            assert!(dirty.iter().all(|&(s, e)| e <= span.0 || s >= span.1), "without an expression: {dirty:?}");
        }
    }
}

#[test]
fn dirty_spans_reach_shared_children_and_matte_users() {
    use crate::{LayerId, MatteKind, TrackMatte};
    let (mut p, id) = project_with_layer();
    let mut child = p.comp(id).unwrap().layers[0].clone();
    child.parent = Some(child.id);
    child.id = LayerId(p.alloc());
    let mut user = child.clone();
    user.id = LayerId(p.alloc());
    user.parent = None;
    user.track_matte = Some(TrackMatte { layer: child.id, kind: MatteKind::Alpha });
    let (a, b, end) = (Tick::from_seconds_f64(2.0), Tick::from_seconds_f64(6.0), user.out_point);
    child.in_point = a;
    child.out_point = b;
    user.in_point = b;
    let c = p.comp_mut(id).unwrap();
    c.shutter_angle = 0.0;
    c.shutter_phase = 0.0;
    c.layers[0].out_point = a;
    c.layers.push(child);
    c.layers.push(user);
    let mut q = p.clone();
    q.comp_mut(id).unwrap().layers[0].start_time = a;
    let expected = Some(vec![(Tick::ZERO, a), (a, b), (b, end)]);
    assert_eq!(q.dirty_spans(&p, id, &p.heard_layers(), false), expected);
    let old = p.comp(id).unwrap();
    let spans = q.comp(id).unwrap().changed_spans(
        old,
        false,
        &|layer| {
            assert_eq!(layer, old.layers[0].id, "shared layers need no audio comparison");
            false
        },
        false,
        &[],
    );
    assert_eq!(spans, expected);
}

#[test]
fn dirty_spans_follow_nested_edits_through_shared_layers() {
    let (mut p, inner) = project_with_layer();
    let mut outer = p.comp(inner).unwrap().clone();
    outer.shutter_angle = 0.0;
    outer.shutter_phase = 0.0;
    outer.layers[0].id = crate::LayerId(p.alloc());
    outer.layers[0].source = LayerSource::Comp { item: inner };
    let offset = Tick::from_seconds_f64(1.0);
    outer.layers[0].start_time = offset;
    let end = outer.layers[0].out_point;
    let id = p.add_item("Outer", effectcraft_color::Label::None, None, ItemKind::Comp(outer.into()));
    let c = p.comp_mut(inner).unwrap();
    c.shutter_angle = 0.0;
    c.shutter_phase = 0.0;
    let fd = c.frame_duration();
    let mut q = p.clone();
    let cut = Tick::from_seconds_f64(3.0);
    q.comp_mut(inner).unwrap().layers[0].out_point = cut;
    assert_eq!(q.dirty_spans(&p, id, &p.heard_layers(), false), Some(vec![(cut + offset - fd, end)]));
}

#[test]
fn match_paths_count_only_matching_siblings_at_each_level() {
    use crate::{PropGroup, Property};

    let effects = PropGroup::new(1, "effects", "").with(PropGroup::new(2, "ec.blur", "")).with(PropGroup::new(3, "other", "")).with(
        PropGroup::new(4, "ec.blur", "").with(Property::new(5, "amount", "", Value::Scalar(0.0))).with(Property::new(6, "amount", "", Value::Scalar(1.0))),
    );
    assert_eq!(effects.match_path_of(2).as_deref(), Some("ec.blur"));
    assert_eq!(effects.match_path_of(4).as_deref(), Some("ec.blur#2"));
    assert_eq!(effects.match_path_of(6).as_deref(), Some("ec.blur#2/amount#2"));
    assert_eq!(effects.match_path_of(7), None);
}

#[test]
fn property_visitors_follow_walk_order_and_stop_inside_a_group() {
    let (project, cid) = project_with_layer();
    let root = &project.comp(cid).unwrap().layers[0].props;
    let mut expected = vec![];
    root.walk("", &mut |_, p| expected.push(p.uid));
    let mut visited = vec![];
    root.visit_props(&mut |p| visited.push(p.uid));
    assert_eq!(visited, expected);
    visited.clear();
    assert!(root.any_prop(&mut |p| {
        visited.push(p.uid);
        p.uid == expected[1]
    }));
    assert_eq!(visited, expected[..2]);
}

/// A palette `id` named `name` with themes `themes` (ids `id + 1…`), and its swatch `sid` named
/// `swatch` in `color`, with a colour per theme from `theme_colors` (theme index → colour).
fn palette(
    id: u64,
    key: &str,
    name: &str,
    themes: &[&str],
    (sid, swatch, color): (u64, &str, [f64; 4]),
    theme_colors: &[(usize, [f64; 4])],
) -> crate::swatches::Swatches {
    use crate::swatches::{Palette, Swatch, Swatches, Theme};
    let themes: Vec<Theme> = themes.iter().enumerate().map(|(i, n)| Theme { id: id + 1 + i as u64, name: (*n).into() }).collect();
    let tc = theme_colors.iter().map(|(i, c)| (themes[*i].id, *c)).collect();
    Swatches {
        palettes: vec![Palette { id, key: key.into(), name: name.into(), themes }],
        list: vec![Swatch { id: sid, key: format!("{key}-{swatch}"), palette: id, name: swatch.into(), space: crate::ColorSpace::Srgb, color, themes: tc }],
        ..Default::default()
    }
}

#[test]
fn same_content_sees_swatch_edits() {
    let a = Project { swatches: palette(1, "k", "Brand", &["Light", "Dark"], (9, "Navy", [0.0, 0.0, 1.0, 1.0]), &[]), ..Project::default() };
    let mut b = a.clone();
    b.swatches.active.insert(1, 3);
    assert!(!a.same_content(&b), "a theme switch is an edit");
    let mut c = a.clone();
    c.swatches.list[0].color = [1.0, 0.0, 0.0, 1.0];
    assert!(!a.same_content(&c), "a swatch is content");
}

#[test]
fn a_swatch_shows_its_palettes_theme_and_falls_back_to_its_own_colour() {
    let mut sw = palette(1, "k", "Brand", &["Light", "Dark", "Event"], (9, "Navy", [0.1, 0.2, 0.4, 1.0]), &[(1, [0.9, 0.9, 0.9, 1.0])]);
    assert_eq!(sw.resolve(9), Some([0.1, 0.2, 0.4, 1.0]), "the base");
    sw.active.insert(1, 3);
    assert_eq!(sw.resolve(9), Some([0.9, 0.9, 0.9, 1.0]), "Dark");
    sw.active.insert(1, 4);
    assert_eq!(sw.resolve(9), Some([0.1, 0.2, 0.4, 1.0]), "Event has none: its own colour");
    sw.active.insert(1, 77);
    assert_eq!(sw.resolve(9), Some([0.1, 0.2, 0.4, 1.0]), "a theme that isn't the palette's: the base");
    assert_eq!(sw.resolve(10), None);
    assert_eq!(sw.named("Brand/Navy", None).len(), 1);
    assert_eq!(sw.named("navy", None).len(), 1, "ignoring case when nothing matches exactly");
}

#[test]
fn absorbing_swatches_matches_by_key_then_by_name_and_colour_and_renames_clashes() {
    use crate::swatches::absorb;
    let navy = [0.1, 0.2, 0.4, 1.0];
    let target = palette(1, "brand", "Brand", &["Light", "Dark"], (9, "Navy", navy), &[(1, [0.9, 0.9, 0.9, 1.0])]);
    // Same key: the same swatch, whatever its colours now.
    let mut t = target.clone();
    let mut inc = palette(100, "brand", "Renamed", &["Light", "Dark"], (109, "Navy", [1.0, 0.0, 0.0, 1.0]), &[]);
    inc.list[0].key = "brand-Navy".into();
    let a = absorb(&mut t, inc);
    assert_eq!((a.map.get(&109), a.merged.len(), t.list.len(), t.palettes.len()), (Some(&9), 1, 1, 1));
    // No key, same palette name, name and colours in every theme: the same swatch.
    let mut t = target.clone();
    let mut inc = palette(100, "", "Brand", &["Light", "Dark"], (109, "Navy", navy), &[(1, [0.9, 0.9, 0.9, 1.0])]);
    inc.list[0].key.clear();
    let a = absorb(&mut t, inc);
    assert_eq!(a.map.get(&109), Some(&9));
    // Same name in other colours: added under a new name.
    let mut t = target.clone();
    let mut inc = palette(100, "", "Brand", &["Light", "Dark"], (109, "Navy", [0.0, 0.0, 0.0, 1.0]), &[]);
    inc.list[0].key.clear();
    let a = absorb(&mut t, inc);
    assert_eq!(a.renamed, vec![("Navy".to_string(), "Navy 2".to_string())]);
    assert_eq!(t.list.len(), 2);
    // Themes match by name, so a palette whose base is another theme lands in the right ones.
    let mut t = target.clone();
    let mut inc = palette(100, "", "Brand", &["Dark", "Light"], (109, "Navy", [0.9, 0.9, 0.9, 1.0]), &[(1, navy)]);
    inc.list[0].key.clear();
    let a = absorb(&mut t, inc);
    assert_eq!(a.map.get(&109), Some(&9), "Light = navy, Dark = 0.9: the project's own Navy");
    // A new palette comes over with its themes and active theme.
    let mut t = target.clone();
    let mut inc = palette(100, "sponsor", "Sponsor", &["A", "B"], (109, "Accent", navy), &[]);
    inc.active.insert(100, 102);
    let a = absorb(&mut t, inc);
    assert_eq!(a.added, vec!["Accent".to_string()]);
    assert_eq!((t.palettes.len(), t.active.get(&100)), (2, Some(&102)));
}

#[test]
fn offsetting_ids_moves_every_swatch_reference() {
    let mut sw = palette(1, "k", "Brand", &["Light", "Dark"], (9, "Navy", [0.0, 0.0, 1.0, 1.0]), &[(1, [1.0, 1.0, 1.0, 1.0])]);
    sw.active.insert(1, 3);
    crate::swatches::offset(&mut sw, 1000);
    assert_eq!(sw.palettes[0].id, 1001);
    assert_eq!(sw.palettes[0].themes.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1002, 1003]);
    assert_eq!((sw.list[0].id, sw.list[0].palette), (1009, 1001));
    assert!(sw.list[0].themes.contains_key(&1003));
    assert_eq!(sw.active.get(&1001), Some(&1003));
}

#[test]
fn a_solids_link_follows_its_swatch_through_an_id_offset_and_a_merge() {
    let (mut p, _, _) = project_with_linked_colour([0.1, 0.2, 0.4, 1.0]);
    let solid = p.items.iter().find(|(_, i)| matches!(i.kind, ItemKind::Solid(_))).map(|(id, _)| *id).unwrap();
    p.items.get_mut(&solid).unwrap().swatch = Some(9);
    crate::essential::offset_ids(&mut p, 1000);
    let moved = p.items.get(&crate::ItemId(solid.0 + 1000)).map(|i| i.swatch);
    assert_eq!(moved, Some(Some(1009)));
    // A swatch that didn't come along drops the link.
    let map = std::collections::HashMap::from([(1009, 9)]);
    crate::swatches::relink(p.items.values_mut(), &map);
    assert_eq!(p.items.get(&crate::ItemId(solid.0 + 1000)).and_then(|i| i.swatch), Some(9));
    crate::swatches::relink(p.items.values_mut(), &Default::default());
    assert_eq!(p.items.get(&crate::ItemId(solid.0 + 1000)).and_then(|i| i.swatch), None);
}

#[test]
fn an_unlinked_property_prints_as_before_swatches() {
    // Keys saved before swatches existed hash this text (analysis keys of 0.22–0.24).
    let mut p = crate::Property::new(7, "color", "Color", effectcraft_keyframe::Value::Color([1.0, 0.0, 0.0, 1.0]));
    let text = format!("{p:?}");
    assert!(!text.contains("swatch"), "{text}");
    assert!(text.ends_with("shown_dims: 0, static_only: false }"), "{text}");
    p.swatch = Some(3);
    assert!(format!("{p:?}").ends_with("static_only: false, swatch: 3 }"));
}

/// [`project_with_layer`] whose layer holds a colour property (returned by uid) linked to swatch
/// 9 ("Navy" in palette 1), with `stored` as its value. Ids are set past the swatches' (`next_id`).
fn project_with_linked_colour(stored: [f64; 4]) -> (Project, crate::ItemId, crate::Uid) {
    let (mut p, cid) = project_with_layer();
    p.next_id = 100;
    let uid = p.alloc();
    let mut pr = crate::Property::new(uid, "color", "Color", Value::Color(stored));
    pr.swatch = Some(9);
    if let Some(l) = p.comp_mut(cid).and_then(|c| c.layers.first_mut()) {
        l.props.children.push(crate::Node::Prop(pr));
    }
    p.swatches = palette(1, "k", "Brand", &["Light"], (9, "Navy", [0.1, 0.2, 0.4, 1.0]), &[]);
    (p, cid, uid)
}

fn colour_of(p: &Project, cid: crate::ItemId, uid: crate::Uid) -> Option<(Value, Option<crate::swatches::SwatchId>)> {
    let pr = p.comp(cid)?.layers.first()?.props.find(uid)?;
    Some((pr.value.clone(), pr.swatch))
}

/// Give swatch 9 the colour `c`.
fn recolour(p: &mut Project, c: [f64; 4]) {
    p.swatches.list[0].color = c;
}

fn set_colour(p: &mut Project, cid: crate::ItemId, uid: crate::Uid, c: [f64; 4]) {
    if let Some(pr) = p.comp_mut(cid).and_then(|c| c.layers.first_mut()).and_then(|l| l.props.find_mut(uid)) {
        pr.value = Value::Color(c);
    }
}

#[test]
fn a_value_written_equal_to_the_swatchs_new_colour_still_unlinks() {
    let navy = [0.1, 0.2, 0.4, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];
    let (before, cid, uid) = project_with_linked_colour(navy);
    // The swatch turns blue and the linked value is written blue in the same edit.
    let mut after = before.clone();
    recolour(&mut after, blue);
    set_colour(&mut after, cid, uid, blue);
    crate::swatches::sync(&before, &mut after);
    assert_eq!(colour_of(&after, cid, uid), Some((Value::Color(blue), None)), "the write unlinks");
    // A value that didn't change follows the swatch and stays linked.
    let mut after = before.clone();
    recolour(&mut after, blue);
    crate::swatches::sync(&before, &mut after);
    assert_eq!(colour_of(&after, cid, uid), Some((Value::Color(blue), Some(9))));
    // Nothing changed: a linked no-op.
    let mut after = before.clone();
    assert_eq!(crate::swatches::sync(&before, &mut after), 0);
    assert_eq!(colour_of(&after, cid, uid), Some((Value::Color(navy), Some(9))));
}

#[test]
fn a_linked_colour_that_gains_an_expression_unlinks_and_keeps_its_value() {
    let navy = [0.1, 0.2, 0.4, 1.0];
    let (before, cid, uid) = project_with_linked_colour(navy);
    let mut after = before.clone();
    if let Some(pr) = after.comp_mut(cid).and_then(|c| c.layers.first_mut()).and_then(|l| l.props.find_mut(uid)) {
        pr.expr = Some(crate::Expression { text: "[0, 1, 0, 1]".into(), enabled: true });
    }
    crate::swatches::sync(&before, &mut after);
    assert_eq!(colour_of(&after, cid, uid), Some((Value::Color(navy), None)));
}

#[test]
fn a_solid_written_equal_to_the_swatchs_new_colour_still_unlinks() {
    let (before, _, _) = project_with_linked_colour([0.1, 0.2, 0.4, 1.0]);
    let mut before = before;
    let solid = before.items.iter().find(|(_, i)| matches!(i.kind, ItemKind::Solid(_))).map(|(id, _)| *id).unwrap();
    let item = before.items.get_mut(&solid).unwrap();
    item.swatch = Some(9);
    if let ItemKind::Solid(s) = &mut item.kind {
        s.color = [0.1, 0.2, 0.4];
    }
    let state = |p: &Project| p.items.get(&solid).map(|i| (i.swatch, solid_rgb(i)));
    // The swatch turns blue and the solid is written blue in the same edit.
    let mut after = before.clone();
    recolour(&mut after, [0.0, 0.0, 1.0, 1.0]);
    if let Some(ItemKind::Solid(s)) = after.items.get_mut(&solid).map(|i| &mut i.kind) {
        s.color = [0.0, 0.0, 1.0];
    }
    crate::swatches::sync(&before, &mut after);
    assert_eq!(state(&after), Some((None, Some([0.0, 0.0, 1.0]))), "the write unlinks");
    // An untouched solid follows the swatch and stays linked.
    let mut after = before.clone();
    recolour(&mut after, [0.0, 0.0, 1.0, 1.0]);
    crate::swatches::sync(&before, &mut after);
    assert_eq!(state(&after), Some((Some(9), Some([0.0, 0.0, 1.0]))));
}

fn solid_rgb(i: &crate::Item) -> Option<[f32; 3]> {
    match &i.kind {
        ItemKind::Solid(s) => Some(s.color),
        _ => None,
    }
}

#[test]
fn opening_a_project_gives_linked_colours_their_swatchs_colour() {
    let (p, cid, uid) = project_with_linked_colour([1.0, 0.0, 0.0, 1.0]);
    let (q, notes) = Project::from_json_repaired(&p.to_json()).expect("opens");
    assert_eq!(colour_of(&q, cid, uid), Some((Value::Color([0.1, 0.2, 0.4, 1.0]), Some(9))));
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("swatch"), "{notes:?}");
    // A sound project has nothing to say.
    let (q, notes) = Project::from_json_repaired(&q.to_json()).expect("opens");
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(colour_of(&q, cid, uid), Some((Value::Color([0.1, 0.2, 0.4, 1.0]), Some(9))));
}

#[test]
fn opening_a_project_drops_links_to_swatches_that_are_not_there() {
    let (mut p, cid, uid) = project_with_linked_colour([1.0, 0.0, 0.0, 1.0]);
    p.swatches.list.clear();
    // A solid linked to a swatch that is not there.
    let solid = p.items.iter().find(|(_, i)| matches!(i.kind, ItemKind::Solid(_))).map(|(id, _)| id.0).unwrap();
    p.items.get_mut(&crate::ItemId(solid)).unwrap().swatch = Some(9);
    let (q, notes) = Project::from_json_repaired(&p.to_json()).expect("opens");
    assert_eq!(colour_of(&q, cid, uid), Some((Value::Color([1.0, 0.0, 0.0, 1.0]), None)), "unlinked, keeps its colour");
    assert!(q.items.values().all(|i| i.swatch.is_none()), "unlinked");
    assert_eq!(notes.len(), 1, "{notes:?}");
}

#[test]
fn opening_a_project_moves_next_id_past_its_palette_theme_and_swatch_ids() {
    let (mut p, _, _) = project_with_linked_colour([0.1, 0.2, 0.4, 1.0]);
    p.swatches = palette(500, "k", "Brand", &["Light", "Dark"], (900, "Navy", [0.1, 0.2, 0.4, 1.0]), &[]);
    p.swatches.list[0].themes.insert(700, [0.0; 4]);
    p.next_id = 10;
    let (q, _) = Project::from_json_repaired(&p.to_json()).expect("opens");
    assert!(q.next_id > 900, "{}", q.next_id);
}

#[test]
fn opening_a_project_cuts_palettes_themes_and_swatches_to_the_most_a_project_holds() {
    use crate::swatches::{MAX_SWATCHES, MAX_THEMES, Swatch, Theme};
    let (mut p, _, _) = project_with_linked_colour([0.1, 0.2, 0.4, 1.0]);
    p.swatches.palettes[0].themes = (0..=MAX_THEMES as u64).map(|i| Theme { id: 1000 + i, name: format!("T{i}") }).collect();
    let template = p.swatches.list[0].clone();
    p.swatches.list = (0..=MAX_SWATCHES as u64).map(|i| Swatch { id: 20_000 + i, name: format!("S{i}"), ..template.clone() }).collect();
    let (q, notes) = Project::from_json_repaired(&p.to_json()).expect("opens");
    assert_eq!((q.swatches.list.len(), q.swatches.palettes[0].themes.len()), (MAX_SWATCHES, MAX_THEMES));
    assert!(!notes.is_empty());
    assert!(q.next_id > 20_000 + MAX_SWATCHES as u64, "ids of what was cut still count, so none is reused");
}

#[test]
fn absorbing_swatches_reports_what_a_full_project_cannot_take() {
    use crate::swatches::{MAX_SWATCHES, Palette, Swatch, absorb};
    let navy = [0.1, 0.2, 0.4, 1.0];
    let mut target = palette(1, "brand", "Brand", &["Light"], (9, "Navy", navy), &[]);
    let template = target.list[0].clone();
    target.list = (0..MAX_SWATCHES as u64).map(|i| Swatch { id: 20_000 + i, key: format!("x{i}"), name: format!("S{i}"), ..template.clone() }).collect();
    // A new swatch in a known palette, and a new palette with a swatch of its own.
    let mut inc = palette(100, "brand", "Brand", &["Light"], (109, "Extra", navy), &[]);
    let other = palette(200, "other", "Other", &["Light"], (209, "Lost", navy), &[]);
    inc.palettes.extend(other.palettes);
    inc.list.extend(other.list);
    let a = absorb(&mut target, inc);
    assert_eq!(target.list.len(), MAX_SWATCHES);
    assert!(a.skipped.contains(&"Extra".to_string()), "{:?}", a.skipped);
    assert!(a.skipped.contains(&"Lost".to_string()), "{:?}", a.skipped);
    // Palettes are capped like swatches are.
    let mut full = palette(1, "brand", "Brand", &["Light"], (9, "Navy", navy), &[]);
    full.palettes = (0..MAX_SWATCHES as u64).map(|i| Palette { id: 20_000 + i, key: format!("p{i}"), name: format!("P{i}"), themes: vec![] }).collect();
    let a = absorb(&mut full, palette(100, "new", "New", &["Light"], (109, "Navy", navy), &[]));
    assert_eq!(full.palettes.len(), MAX_SWATCHES);
    assert!(!a.skipped.is_empty());
}

#[test]
fn absorbing_themes_matches_by_name_before_it_maps_a_base_to_a_base() {
    use crate::swatches::absorb;
    let (red, blue) = ([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]);
    // The project's base is Light. The incoming base, Default, has no match by name, but its
    // Light does: Default joins as a theme, and Light's colour is the swatch's own.
    let mut t = palette(1, "brand", "Brand", &["Light"], (9, "Navy", blue), &[]);
    let inc = palette(100, "", "Brand", &["Default", "Light"], (109, "Accent", red), &[(1, blue)]);
    let a = absorb(&mut t, inc);
    let names: Vec<&str> = t.palettes[0].themes.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["Light", "Default"]);
    let accent = t.list.iter().find(|x| x.name == "Accent").expect("added");
    assert_eq!(accent.color, blue, "Light is Light");
    assert_eq!(accent.themes.get(&101), Some(&red), "Default keeps its colour");
    assert_eq!(a.map.get(&109), Some(&109));
    // Without a Light among the incoming themes, the incoming base is the project's base.
    let mut t = palette(1, "brand", "Brand", &["Light"], (9, "Navy", blue), &[]);
    absorb(&mut t, palette(100, "", "Brand", &["Default"], (109, "Accent", red), &[]));
    assert_eq!(t.palettes[0].themes.len(), 1);
    assert_eq!(t.list.iter().find(|x| x.name == "Accent").map(|x| x.color), Some(red));
}

#[test]
fn absorbing_themes_reports_those_a_full_palette_cannot_take() {
    use crate::swatches::{MAX_THEMES, Theme, absorb};
    let navy = [0.1, 0.2, 0.4, 1.0];
    let mut t = palette(1, "brand", "Brand", &["Light"], (9, "Navy", navy), &[]);
    t.palettes[0].themes.extend((0..MAX_THEMES as u64 - 1).map(|i| Theme { id: 1000 + i, name: format!("T{i}") }));
    assert_eq!(t.palettes[0].themes.len(), MAX_THEMES);
    let a = absorb(&mut t, palette(100, "", "Brand", &["Light", "Dark"], (109, "Navy", navy), &[(1, [0.0, 0.0, 0.0, 1.0])]));
    assert_eq!(t.palettes[0].themes.len(), MAX_THEMES);
    assert_eq!(a.skipped, vec!["Dark (theme of Brand)".to_string()]);
}

#[test]
fn opening_a_project_drops_theme_colours_for_themes_the_palette_does_not_have() {
    let (p, _, _) = project_with_linked_colour([0.1, 0.2, 0.4, 1.0]);
    let (mut q, _) = Project::from_json_repaired(&p.to_json()).expect("opens");
    // A colour for the id the next theme will get, and one for the base (which has none of its own).
    let stray = q.next_id;
    let base = q.swatches.palettes[0].base().unwrap();
    q.swatches.list[0].themes.insert(stray, [1.0, 0.0, 0.0, 1.0]);
    q.swatches.list[0].themes.insert(base, [0.0, 1.0, 0.0, 1.0]);
    let (mut q, notes) = Project::from_json_repaired(&q.to_json()).expect("opens");
    assert!(q.swatches.list[0].themes.is_empty(), "{:?}", q.swatches.list[0].themes);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("swatch"), "{notes:?}");
    // So the next theme starts as a copy of the swatch's own colour, not of the stray one.
    let id = q.swatches.new_theme(&mut q.next_id, 1, "Dark".into(), None).expect("room");
    assert_eq!(id, stray);
    assert!(q.swatches.list[0].themes.is_empty());
}

#[test]
fn deleting_a_base_theme_makes_the_next_one_the_base_and_keeps_the_others_as_they_looked() {
    let (a, b, c) = ([0.1, 0.1, 0.1, 1.0], [0.5, 0.5, 0.5, 1.0], [0.9, 0.9, 0.9, 1.0]);
    // Light (base) = a, Dark = b, Event shows Light's colour.
    let mut sw = palette(1, "k", "Brand", &["Light", "Dark", "Event"], (9, "Navy", a), &[(1, b)]);
    sw.active.insert(1, 4);
    sw.delete_theme(1, 2).unwrap();
    assert_eq!(sw.palettes[0].themes.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), vec!["Dark", "Event"]);
    assert_eq!(sw.list[0].color, b, "Dark's colour is the swatch's own now");
    assert_eq!(sw.color_in(&sw.list[0], Some(4)), a, "Event still shows what Light showed");
    assert_eq!(sw.active.get(&1), Some(&4));
    // Deleting a theme that is not the base leaves the base alone.
    let mut sw = palette(1, "k", "Brand", &["Light", "Dark"], (9, "Navy", a), &[(1, c)]);
    sw.active.insert(1, 3);
    sw.delete_theme(1, 3).unwrap();
    assert_eq!((sw.list[0].color, sw.list[0].themes.len(), sw.active.get(&1)), (a, 0, None));
    // The last theme stays.
    assert!(sw.delete_theme(1, 2).is_err());
}
