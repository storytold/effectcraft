use crate::Session;
use effectcraft_project::{ItemId, LayerId, Project};
use serde_json::json;

mod add_item_options;
mod aep_export;
mod aep_import;
mod analysis_inputs;
mod analysis_signature;
mod analysis_undo;
mod anim_presets;
mod anim_tools;
mod aux_footage;
mod blender;
mod camera_track;
mod clear;
mod codec_options;
mod color_view;
mod crypto_pick;
mod delete_keys;
mod disk_cache;
mod display_pass;
mod effect_ranges;
mod effects;
mod essential;
mod essential_more;
mod export_overwrite;
mod face;
mod fidelity;
mod frame_export;
mod fuzz_open;
mod history;
mod id_refs;
mod import_photocraft;
mod import_project;
mod instance3d;
mod integer_params;
mod key_edit_comp;
mod key_metadata_order;
mod key_time;
mod keyframe_text;
mod keylight;
mod legacy_analysis_keys;
mod limits;
mod lottie;
mod lut_files;
mod m137;
mod m145;
mod markers;
mod mask_reveal;
mod mask_warp;
mod menu_cmds;
mod model3d;
mod models;
mod motion_blur_depth;
mod offload;
mod paint;
mod panels;
mod project_items;
mod project_release;
mod proxy;
mod quick_offset;
mod render_awake;
mod render_footage;
mod render_overwrite;
mod render_queue_bulk;
mod render_thread_stack;
mod replace_source;
mod rig3d;
pub(crate) mod roto;
mod scale_comp;
mod selection_order;
mod sequence;
mod session;
mod set_selected_keys;
mod settings;
mod shared_layers;
mod shortcut_cmds;
pub(crate) mod stubs;
mod styles;
mod swatches;
mod tail;
mod text;
mod text_edit;
mod text_presets;
mod three_d;
mod thumbnails;
mod timeline;
mod timeline_interchange;
pub(crate) mod track;
mod vector_import;
mod viewer;

pub(super) const COMP: ItemId = ItemId(2);

pub(super) fn out_dir(name: &str) -> std::path::PathBuf {
    let d = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-out").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The largest difference between matching values of `a` and `b`, which hold as many. A value
/// that isn't finite fails the test: `f32::max` would drop a NaN difference and let it pass.
pub(super) fn worst_gap(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len(), "different numbers of values");
    a.iter()
        .zip(b)
        .enumerate()
        .map(|(i, (x, y))| {
            assert!(x.is_finite() && y.is_finite(), "value {i} isn't finite: {x} against {y}");
            (x - y).abs()
        })
        .fold(0.0, f32::max)
}

/// A path `name` in a folder of its own that is removed with the returned guard.
pub(super) fn tmp(name: &str) -> (tempfile::TempDir, String) {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join(name).to_string_lossy().to_string();
    (d, path)
}

pub(super) fn open(json: &str) -> Session {
    let mut s = Session::default();
    s.replace_project(Project::from_json(json).unwrap(), None);
    s.open_comp(COMP);
    s
}

pub(super) fn comp_640x360() -> Session {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 640, "height": 360, "frameRate": 30, "duration": 10})).unwrap();
    s
}

pub(super) fn setup() -> (Session, u64, u64) {
    let mut s = Session::default();
    s.execute_checked("comp.new", json!({"width": 64, "height": 64, "frameRate": 30, "duration": 4})).unwrap();
    let layer = s.execute_checked("layer.newSolid", json!({"name": "Box", "color": "#fff"})).unwrap()["layer"].as_u64().unwrap();
    for t in 0..3 {
        s.execute_checked("prop.addKey", json!({"layer": layer, "path": "transform/opacity", "time": t, "value": t * 25})).unwrap();
    }
    let prop = s.active_comp().unwrap().layer(LayerId(layer)).unwrap().props.prop("transform/opacity").unwrap().uid;
    (s, layer, prop)
}
