//! cargo run --release -p effectcraft-ui-egui --example dense_timeline
//! Headless scrolling: actual egui layout, paint and tessellation, excluding GPU presentation.
use effectcraft_engine::Session;
use effectcraft_time::Tick;
use effectcraft_ui_egui::{EffectcraftApp, bench::Driver, dock::PanelKind};
use serde_json::json;
use std::sync::Arc;

const LAYERS: usize = 400;
const KEYS: usize = 600;
const FRAMES: usize = 60;

fn main() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name":"Dense", "width":320,"height":180,"frameRate":30,"duration":60})).unwrap();
    for i in 0..LAYERS {
        s.execute("layer.newSolid", json!({"name":format!("Solid {i}"), "width":80,"height":80,"color":"#e04020"})).unwrap();
    }
    let id = s.active_comp().unwrap().layers.iter().next().unwrap().id.0;
    s.execute("prop.addKey", json!({"layer":id,"path":"transform/opacity","time":0,"value":65})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let comp = Arc::make_mut(&mut s.project).comp_mut(cid).unwrap();
    let template = comp.layers.iter().next().unwrap().props.prop("transform/opacity").unwrap().keys[0].clone();
    let mut ids = Vec::new();
    for layer in comp.layers.iter_mut() {
        ids.push(layer.id.0);
        let prop = layer.props.prop_mut("transform/opacity").unwrap();
        prop.keys = (0..KEYS)
            .map(|i| {
                let mut k = template.clone();
                k.time = Tick::from_seconds_f64(i as f64 / 10.0);
                k
            })
            .collect();
    }
    let mut d = Driver::new(EffectcraftApp::new(s), egui::vec2(1680.0, 1020.0));
    d.app.ui.cache_when_idle = false;
    d.app.show_panel(PanelKind::Timeline);
    d.app.ui.maximized = Some(PanelKind::Timeline);
    for id in ids {
        d.app.ui.timeline.open_layers.insert(id);
        d.app.ui.timeline.layer_reveal.insert(id, vec!["opacity".into()]);
    }
    // Let the first active composition restore its timeline before changing its zoom.
    d.frames(6, |_, _| {});
    for (name, pps) in [("pan", Some(500.0)), ("fit", None)] {
        d.app.ui.timeline.pps = pps;
        d.app.ui.timeline.start = 0.0;
        d.app.ui.timeline.scroll_y = 0.0;
        d.frames(6, |_, _| {});
        let mut ms = Vec::new();
        let mut visible = 0;
        for i in 0..FRAMES {
            d.app.ui.timeline.scroll_y = (i * LAYERS * 32 / FRAMES) as f32;
            if pps.is_some() {
                d.app.ui.timeline.start = i as f64 * 0.5;
            }
            d.app.ui.timeline.pps = pps;
            ms.push(d.step());
            assert_eq!(d.app.ui.timeline.pps, pps, "timeline zoom changed during the sample");
            if pps.is_some() && i > 0 {
                assert!(d.app.ui.timeline.start > 0.0, "horizontal pan did not advance");
            }
            visible += d.app.auto.elements.iter().filter(|e| e.id.starts_with("timeline.keyAt.")).count();
        }
        assert!(visible > FRAMES, "no visible keyframes");
        ms.sort_by(f64::total_cmp);
        println!(
            "{name}: {LAYERS} layers x {KEYS} keys, {FRAMES} frames, {} markers/frame, p50 {:.3} ms p95 {:.3} ms max {:.3} ms",
            visible / FRAMES,
            ms[FRAMES / 2],
            ms[FRAMES * 95 / 100 - 1],
            ms[FRAMES - 1]
        );
    }
}
