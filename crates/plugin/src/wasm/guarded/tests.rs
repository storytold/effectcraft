use std::cell::Cell;
use std::sync::atomic::Ordering;

use super::{Guard, Mode, WasmPlugin, select};
use crate::tests::{gain_module, neighbour_module};
use crate::{EffectPlugin, PluginFrame, PluginImage, PluginParams};
use effectcraft_effects::plugin::PluginHost;
use sha2::{Digest, Sha256};

// Keep the trusted module fixed while fault-injecting a candidate with the same manifest.
// The public loader always gives both hosts identical bytes.
fn effect(mode: Mode, candidate: &str) -> WasmPlugin {
    let wat = gain_module("org.test.guarded", "");
    let mut plugin = WasmPlugin::new(wat.as_bytes(), "gain").unwrap();
    let binary = wat::parse_str(gain_module("org.test.guarded", candidate)).unwrap();
    plugin.guard = Some(Box::new(Guard::new(&binary, mode)));
    plugin
}

fn sample(plugin: &WasmPlugin, time: f64) -> [f32; 4] {
    let mut pixel = [[0.8, 0.6, 0.2, 1.0]];
    let params = PluginParams { manifest: plugin.manifest(), flat: &[0.5, 0., 0., 0., 1., 1.], texts: &[] };
    let mut frame = PluginFrame { width: 1, height: 1, pixels: &mut pixel, origin: [0.; 2], scale: 1., layer_size: [1.; 2] };
    plugin.render(&mut frame, &params, time).unwrap();
    pixel[0]
}

#[test]
fn only_the_tested_binary_can_use_fast_mode() {
    let wat = gain_module("org.test.pinned", "");
    let original = wat::parse_str(&wat).unwrap();
    let updated = wat::parse_str(gain_module("org.test.pinned", "nop")).unwrap();
    let list = format!("invalid, {:X}", Sha256::digest(&original));
    assert!(select(&original, "", &list).is_none());
    assert!(select(&original, "fast", "").is_none());
    assert!(select(&updated, "fast", &list).is_none());
    assert!(select(wat.as_bytes(), "verify", &list).is_none());
    assert!(select(&original, "verify", "") == Some(Mode::Verify));
    assert!(select(&original, "fast", &list) == Some(Mode::Fast));
}

#[test]
fn concurrent_first_use_and_warm_calls_match() {
    let plugin = effect(Mode::Fast, "");
    let guard = plugin.guard.as_ref().unwrap();
    assert!(guard.compiled.get().is_none());
    let reference = sample(&WasmPlugin::new(gain_module("org.test.guarded", "").as_bytes(), "stock").unwrap(), 0.);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| assert_eq!(sample(&plugin, 0.), reference));
        }
    });
    assert!(guard.matched.load(Ordering::Acquire));
    assert_eq!(sample(&plugin, 1.), reference);
    assert!(!guard.disabled.load(Ordering::Acquire));
}

#[test]
fn bad_module_and_wrong_pixels_preserve_the_interpreted_frame() {
    let reference = sample(&WasmPlugin::new(gain_module("org.test.guarded", "").as_bytes(), "stock").unwrap(), 0.);
    let mut broken = effect(Mode::Fast, "");
    broken.guard = Some(Box::new(Guard::new(b"not a module", Mode::Fast)));
    let wrong = effect(Mode::Fast, "local.get $px f32.const 0 f32.store");
    for plugin in [broken, wrong] {
        assert_eq!(sample(&plugin, 0.), reference);
        let guard = plugin.guard.as_ref().unwrap();
        assert!(guard.disabled.load(Ordering::Acquire));
        assert!(!guard.matched.load(Ordering::Acquire));
        assert_eq!(sample(&plugin, 1.), reference);
    }
}

#[test]
fn retry_uses_untouched_input_after_a_warm_failure() {
    for fault in ["unreachable", "i32.const 1 return", "local.get $px f32.const nan f32.store"] {
        let body = format!("local.get $t f64.const 0 f64.gt if local.get $px f32.const 0 f32.store {fault} end");
        let plugin = effect(Mode::Fast, &body);
        let reference = sample(&plugin, 0.);
        let guard = plugin.guard.as_ref().unwrap();
        assert!(guard.matched.load(Ordering::Acquire));
        let before = effectcraft_effects::plugin::cache_epoch();
        assert_eq!(sample(&plugin, 1.), reference);
        assert!(guard.disabled.load(Ordering::Acquire));
        assert_ne!(effectcraft_effects::plugin::cache_epoch(), before);
        assert_eq!(sample(&plugin, 2.), reference);
    }
}

#[test]
fn verification_catches_a_late_signed_zero_change() {
    let plugin = effect(Mode::Verify, "local.get $t f64.const 0 f64.gt if local.get $px f32.const -0 f32.store offset=12 end");
    // The fourth channel is passed through, so signed zero tests bit equality rather than numeric equality.
    let mut pixel = [[0.; 4]];
    let mut frame = PluginFrame { width: 1, height: 1, pixels: &mut pixel, origin: [0.; 2], scale: 1., layer_size: [1.; 2] };
    let params = PluginParams { manifest: plugin.manifest(), flat: &[0.5, 0., 0., 0., 1., 1.], texts: &[] };
    plugin.render(&mut frame, &params, 0.).unwrap();
    let guard = plugin.guard.as_ref().unwrap();
    assert!(guard.matched.load(Ordering::Acquire));
    plugin.render(&mut frame, &params, 1.).unwrap();
    assert_eq!(pixel[0][3].to_bits(), 0.0f32.to_bits());
    assert!(guard.disabled.load(Ordering::Acquire));
}

struct Sequence(Cell<usize>);

impl PluginHost for Sequence {
    fn time(&self) -> f64 {
        0.
    }
    fn frame_rate(&self) -> f64 {
        30.
    }
    fn input_at(&self, time: f64) -> Option<PluginImage> {
        self.0.set(self.0.get() + 1);
        (time > 0.).then(|| PluginImage { width: 1, height: 1, pixels: vec![[0.4, 0., 0., 1.]], origin: [0.; 2], scale: 1. })
    }
    fn layer_input(&self, _: &str, _: f64) -> Option<PluginImage> {
        None
    }
    fn params_at(&self, _: f64) -> Option<(Vec<f64>, Vec<String>)> {
        None
    }
}

#[test]
fn both_engines_share_one_snapshot_of_the_neighbours() {
    let bytes = wat::parse_str(neighbour_module("org.test.guard.neighbours")).unwrap();
    let mut plugin = WasmPlugin::new(&bytes, "temporal").unwrap();
    plugin.guard = Some(Box::new(Guard::new(&bytes, Mode::Verify)));
    let params = PluginParams { manifest: plugin.manifest(), flat: &[], texts: &[] };
    let mut pixel = [[0.; 4]];
    let mut frame = PluginFrame { width: 1, height: 1, pixels: &mut pixel, scale: 1., origin: [0.; 2], layer_size: [1.; 2] };
    let host = Sequence(Cell::new(0));
    plugin.render_v2(&mut frame, &params, 0., &host).unwrap();
    assert_eq!(host.0.get(), 2);
    assert_eq!(frame.pixels[0][0], 0.4);
    assert!(plugin.guard.as_ref().unwrap().matched.load(Ordering::Acquire));
    plugin.render(&mut frame, &params, 0.).unwrap();
    assert_eq!(frame.pixels[0][0], 0.);
    assert!(!plugin.guard.as_ref().unwrap().disabled.load(Ordering::Acquire));
}
