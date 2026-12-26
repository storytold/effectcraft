//! What the host reads from the app's window scene. winit creates the window in it.

use cidre::{arc, ns, objc::Obj, ui};

use crate::display::CutoutSide;

fn window_scene() -> Option<arc::R<ui::WindowScene>> {
    let class = ns::class_from_ns_string::<ui::WindowScene>(&ns::String::with_str("UIWindowScene"))?;
    let scenes = ui::App::shared().connected_scenes();
    scenes.iter().find_map(|scene| scene.try_cast(class).map(|scene| scene.retained()))
}

/// The front view controller: the editor's, or the one of a dialog over it.
pub fn front_controller() -> Option<arc::R<ui::ViewController>> {
    let window = window_scene()?.key_window()?;
    let mut front = window.root_vc()?.retained();
    // Dialogs can be nested; bounded all the same.
    for _ in 0..16 {
        let Some(next) = front.presented_vc() else { break };
        front = next;
    }
    Some(front)
}

/// Whether a system dialog covers the editor.
pub fn covered() -> bool {
    window_scene().and_then(|s| s.key_window()).and_then(|w| w.root_vc().and_then(|root| root.presented_vc())).is_some()
}

/// The cutout is at the top of the device; an interface turned to landscape right has it on the left.
pub fn cutout() -> CutoutSide {
    match window_scene().map(|s| s.interface_orientation()) {
        Some(ui::Orientation::LandscapeRight) => CutoutSide::Left,
        Some(ui::Orientation::LandscapeLeft) => CutoutSide::Right,
        _ => CutoutSide::Unknown,
    }
}
