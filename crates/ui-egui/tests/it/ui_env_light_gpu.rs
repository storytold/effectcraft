//! The Environment light through the app's GPU compositor (egui_kittest with wgpu): adding one
//! visibly changes the viewer's GPU frames (#2436). Skips without a GPU adapter, unless
//! `EFFECTCRAFT_REQUIRE_GPU=1` (CI).

use effectcraft_engine::Session;
use effectcraft_engine::project::Renderer;
use effectcraft_ui_egui::EffectcraftApp;
use egui_kittest::Harness;
use serde_json::json;

use crate::support::same_adapter;
use crate::support::settle;
use crate::ui_gpu::wait_for_compositor;

/// A red Environment light at full intensity lights the scene on the GPU compositor too: the
/// viewer's GPU frames change when the light is added.
#[test]
fn environment_light_lights_the_scene_on_the_gpu() {
    let _device = crate::gpu_test::lock();
    let Some(probe) = crate::gpu_test::require_gpu("environment_light_lights_the_scene_on_the_gpu", effectcraft_gpu::Gpu::try_headless()) else {
        return;
    };
    let adapter = effectcraft_engine::render::Accelerator::name(&probe);
    eprintln!("headless compositor adapter: {adapter}");
    let gl = adapter.ends_with("(Gl)");
    drop(probe);
    let mut h = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_pixels_per_point(1.0)
        .wgpu_setup(same_adapter(adapter))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(Session::default()));
    // The project opens once the compositor (built on a worker thread) is attached, so the
    // frames compared below are GPU frames, not ones the CPU composited meanwhile (see ui_gpu.rs).
    wait_for_compositor(&mut h);
    if gl && h.state().gpu_adapter().is_none() {
        eprintln!("egui-wgpu's GL device has WebGL2 limits: the viewer stays on the CPU, skipping");
        return;
    }
    assert!(h.state().gpu_adapter().is_some(), "GPU compositor on egui-wgpu's device");
    let s = &mut h.state_mut().session;
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("comp.open", json!({"comp": "3D Showcase"})).unwrap();
    s.execute("time.set", json!({"time": 5.0})).unwrap();
    s.execute("comp.settings", json!({"renderer": "classic3D"})).unwrap();
    settle(&mut h);
    let before = h.state_mut().viewer_pixels().expect("GPU frame before adding the light").pixels.clone();

    h.state_mut().session.execute("layer.newLight", json!({"kind": "Environment", "color": [1.0, 0.0, 0.0], "intensity": 100.0})).unwrap();
    assert_eq!(h.state().session.active_comp().unwrap().renderer, Renderer::Advanced3D);
    settle(&mut h);
    let after = h.state_mut().viewer_pixels().expect("GPU frame after adding the light").pixels.clone();

    assert_eq!(before.len(), after.len());
    let diff = before.iter().zip(&after).filter(|(a, b)| a != b).count();
    assert!(diff > 500, "a red Environment light at 100 % changed only {diff} GPU pixels");
    // Stop the frame workers as the app does before it quits (`on_exit`; the harness doesn't run
    // it). On llvmpipe a frame takes over a second, so paused prefetch or idle caching starts a
    // background frame in the last steps, and the process exited with it still on the device:
    // the driver's exit handlers crashed under it (SIGSEGV after "ok").
    assert!(h.state().frames.shutdown(std::time::Duration::from_secs(60)), "frame renders still running after 60 s");
}
