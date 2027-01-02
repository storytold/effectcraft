//! Exercise the real viewer, layer cache and disk store in isolated registry processes.
use std::path::Path;
use std::process::Command;

use super::{DiskCache, FrameImage, disk_cache, frame_disk_key, opts_hash, wait_for_renders};
use effectcraft_engine::effects::plugin;
use effectcraft_plugin::{PluginFrame, PluginParams};
use serde_json::json;
use sha2::{Digest, Sha256};

const ID: &str = "org.test.viewer-guard";
const CACHE: &str = "EC_TEST_GUARD_CACHE";

// Original test module. The first call paints red and subsequent calls green. Only
// the compiled instance sees the warm call, so only it traps on the third call.
// State is intentional here: it makes reuse of stale red pixels observable.
fn module() -> Vec<u8> {
    let manifest = json!({"api":1,"id":ID,"name":"Cache probe","category":"Test","version":"1.0","params":[]}).to_string();
    wat::parse_str(format!(
        r#"(module
            (memory (export "memory") 1)
            (data (i32.const 0) {manifest:?})
            (global $calls (mut i32) (i32.const 0))
            (func (export "ec_api_version") (result i32) i32.const 1)
            (func (export "ec_manifest_ptr") (result i32) i32.const 0)
            (func (export "ec_manifest_len") (result i32) i32.const {len})
            (func (export "ec_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "ec_render") (param $px i32) (param i32 i32 i32 i32) (param $t f64) (param f64) (result i32)
                global.get $calls i32.const 2 i32.eq local.get $t f64.const 0 f64.gt i32.and
                if unreachable end
                local.get $px f32.const 0 f32.const 1 global.get $calls select f32.store
                local.get $px f32.const 1 f32.const 0 global.get $calls select f32.store offset=4
                global.get $calls i32.const 1 i32.add global.set $calls
                i32.const 0))"#,
        len = manifest.len()
    ))
    .unwrap()
}

#[test]
fn viewer_rechecks_after_restart_and_repaints_after_fallback() {
    if let Some(dir) = std::env::var_os(CACHE) {
        check_viewer(Path::new(&dir));
        return;
    }
    // Neither the registry nor the environment of the test runner is modified.
    let dir = tempfile::tempdir().unwrap();
    let name = module_path!().split_once("::").unwrap().1;
    let test = format!("{name}::viewer_rechecks_after_restart_and_repaints_after_fallback");
    for _ in 0..2 {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env(CACHE, dir.path())
            .env("EFFECTCRAFT_WASM_MODE", "fast")
            .env("EFFECTCRAFT_WASM_APPROVED", format!("{:x}", Sha256::digest(module())))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(dir.path().join("frame-key").exists(), "child did not render a frame");
    }
}

fn check_viewer(dir: &Path) {
    let disk = DiskCache::open(dir.join("cache"), 1 << 30).unwrap();
    disk.set_read_us_per_mb(0);
    let mut session = effectcraft_engine::Session::default();
    effectcraft_plugin::load_wasm(&module(), "viewer.wasm").unwrap();
    session.execute("comp.new", json!({"name":"Probe","width":8,"height":8,"duration":1})).unwrap();
    let comp = session.active_comp_id().unwrap();
    let layer = session.execute("layer.newSolid", json!({"color":"#000000"})).unwrap()["layer"].clone();
    session.execute("effect.apply", json!({"layers":[layer],"effect":ID})).unwrap();
    session.disk_cache = Some(disk.clone());
    let app = crate::EffectcraftApp::new(session);
    let key = app.frame_key(comp, 0, 1.);
    assert!(key.epoch.is_some());
    let opts = app.frame_opts(comp, 1.);
    let dk = frame_disk_key(&app.frames.content_keys, &app.session.project, &key, opts_hash(&opts));
    let path = dir.join("frame-key");
    if path.exists() {
        let previous = std::fs::read_to_string(&path).unwrap().parse::<u128>().unwrap();
        assert!(disk.contains(disk_cache::Kind::Frame, previous), "restart must see the previous disk entry");
        assert!(!disk.contains(disk_cache::Kind::Frame, dk), "it must not serve that entry before verification");
    }
    let show = || {
        let wanted = app.frame_key(comp, 0, 1.);
        app.request_frame_urgent(comp, 0, 1.);
        wait_for_renders(&app.frames);
        match app.frames.get(&wanted) {
            Some(FrameImage::Cpu(image)) => image.pixels[0],
            _ => panic!("missing CPU viewer frame"),
        }
    };
    let first = show();
    assert!(first.r() > first.g());
    assert!(app.session.layer_cache.stats().entries > 0, "the red layer must be cached");
    assert_eq!(plugin::cache_epoch(), key.epoch, "the first render must verify successfully");
    for _ in 0..400 {
        disk.flush();
        if disk.contains(disk_cache::Kind::Frame, dk) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(disk.contains(disk_cache::Kind::Frame, dk));
    if !path.exists() {
        std::fs::write(path, dk.to_string()).unwrap();
    }

    // A second caller uses the registered effect without changing the viewer project.
    let fx = plugin::plugin(ID).unwrap();
    let params = PluginParams { manifest: fx.manifest(), flat: &[], texts: &[] };
    for time in [1., 2.] {
        assert_eq!(plugin::cache_epoch(), key.epoch, "fallback before the deliberate trap");
        let mut pixels = [[0., 0., 0., 1.]];
        let mut frame = PluginFrame { width: 1, height: 1, pixels: &mut pixels, origin: [0.; 2], scale: 1., layer_size: [1.; 2] };
        fx.render(&mut frame, &params, time).unwrap();
        assert!(pixels[0][1] > pixels[0][0], "warm call and interpreter retry both succeeded");
    }
    let fresh = app.frame_key(comp, 0, 1.);
    assert_ne!(fresh.epoch, key.epoch);
    assert!(app.frames.get_for_viewer(&fresh, Some(&key)).is_none());
    let after = show();
    assert!(after.g() > after.r(), "the renderer must not reuse the red layer or viewer frame");
    assert_eq!(show(), after);
}
