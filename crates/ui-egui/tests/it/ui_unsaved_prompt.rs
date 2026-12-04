//! The unsaved-changes question is the suite's shared one: the words Save, Don't Save and Cancel (never Yes or No),
//! in the platform's order (Windows: Save, Don't Save, Cancel; elsewhere Don't Save, Cancel, Save).

use effectcraft_engine::Session;
use effectcraft_ui_egui::{Dialog, EffectcraftApp, menus};
use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

/// Enter chooses Revert in the palette, but does not answer its newly opened question.
#[test]
fn palette_enter_opens_revert_without_discarding_changes() {
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(Session::default()));
    h.run_steps(3);
    h.state_mut().session.execute("comp.new", json!({"name": "Main", "width": 64, "height": 64})).unwrap();
    let dir = std::env::temp_dir().join(format!("effect-palette-revert-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("project.ecproj");
    h.state_mut().session.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    h.state_mut().session.execute("layer.newNull", json!({})).unwrap();
    let ctx = h.ctx.clone();
    menus::invoke(h.state_mut(), &ctx, "app.commandPalette", json!({"query": "file.revert"})).unwrap();
    h.run_steps(3);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert_eq!(h.state().dialog, Some(Dialog::UnsavedChanges), "Revert must still ask");
    assert!(h.state().session.is_dirty());
    assert_eq!(h.state().session.active_comp().unwrap().layers.len(), 1, "the opening key must not discard the layer");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn closing_a_modified_project_asks_with_the_shared_buttons_in_the_platform_order() {
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(Session::default()));
    h.run_steps(3);
    h.state_mut().session.execute("comp.new", json!({"name": "Main", "width": 64, "height": 64})).unwrap();
    let ctx = h.ctx.clone();
    menus::invoke(h.state_mut(), &ctx, "file.closeProject", json!({})).unwrap();
    h.run_steps(6);
    assert_eq!(h.state().dialog, Some(Dialog::UnsavedChanges));
    // The dialog's buttons are the last drawn of each name (a menu item may share the word).
    let button = |h: &Harness<'_, EffectcraftApp>, name: &str| h.query_all_by_role_and_label(Role::Button, name).last().map(|n| n.rect().min.x);
    let x = |h: &Harness<'_, EffectcraftApp>, name: &str| button(h, name).unwrap_or_else(|| panic!("{name:?} is a button"));
    let (save, dont_save, cancel) = (x(&h, "Save"), x(&h, "Don't Save"), x(&h, "Cancel"));
    // The footer orders by the OS the craft shell runs on, which need not be the machine running the test.
    if craft_ui::runtime::windows::os_of(&h.ctx) == craft_host::target::Os::Windows {
        assert!(save < dont_save && dont_save < cancel, "Save, Don't Save, Cancel");
    } else {
        assert!(dont_save < cancel && cancel < save, "Don't Save, Cancel, Save");
    }
    assert!(button(&h, "Yes").is_none() && button(&h, "No").is_none(), "no Yes or No");
}
