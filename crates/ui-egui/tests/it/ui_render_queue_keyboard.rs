//! Render Queue keyboard operation and accessible names (docs/gaps.md gap 25): queue items are
//! tree items (named by number, comp and status; selected; open or closed); the arrow keys, Home /
//! End, Right / Left, Enter and Delete work them; the buttons, the check boxes, the twirls and the
//! drop-downs have names and states; a drop-down opens from the keyboard and closes with the focus
//! back on it; the Templates dialog is named.

use crate::support::click;
use crate::support::key;
use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

fn harness() -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    for name in ["Alpha", "Beta", "Gamma"] {
        let comp = s.execute("comp.new", json!({"name": name, "width": 320, "height": 180, "duration": 4})).unwrap()["comp"].as_u64().unwrap();
        s.execute("renderQueue.add", json!({"comp": comp})).unwrap();
    }
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::RenderQueue);
    h.run_steps(4);
    h
}

fn focused(h: &Harness<'_, EffectcraftApp>) -> Option<(Role, String)> {
    h.root().children_recursive().find(|n| n.is_focused()).map(|n| (n.accesskit_node().role(), n.accesskit_node().label().unwrap_or_default()))
}

fn queue_len(h: &Harness<'_, EffectcraftApp>) -> usize {
    h.state().session.project.render_queue.len()
}

fn row_name(h: &Harness<'_, EffectcraftApp>, n: usize) -> String {
    h.query_all_by_role(Role::TreeItem).map(|r| r.accesskit_node().label().unwrap_or_default()).find(|l| l.starts_with(&format!("{n}. "))).unwrap_or_default()
}

#[test]
fn rows_are_named_tree_items_with_selected_and_open_state() {
    let mut h = harness();
    let first = row_name(&h, 1);
    assert!(first.starts_with("1. Alpha, "), "number, comp and status: {first}");
    let node = h.get_by_role_and_label(Role::TreeItem, &first);
    assert_eq!(node.accesskit_node().is_selected(), Some(false));
    assert_eq!(node.accesskit_node().data().is_expanded(), Some(false));
    assert_eq!(node.accesskit_node().data().level(), Some(1));
    click(&mut h, "renderQueue.item.1.twirl");
    let node = h.get_by_role_and_label(Role::TreeItem, &first);
    assert_eq!(node.accesskit_node().data().is_expanded(), Some(true), "the open item says so");
    let twirl = h.get_by_label("Hide details of Alpha");
    assert_eq!(twirl.accesskit_node().role(), Role::Button);
    assert_eq!(twirl.accesskit_node().data().is_expanded(), Some(true));
    // The settings drop-downs of the open item: what they set and what they are set to.
    let settings = h.get_by_role_and_label(Role::ComboBox, "Render Settings");
    assert!(settings.accesskit_node().value().is_some_and(|v| !v.is_empty()));
    assert!(h.query_by_role_and_label(Role::ComboBox, "Output Module").is_some());
    assert!(h.query_by_role_and_label(Role::ComboBox, "Log").is_some());
    assert!(h.query_by_role_and_label(Role::ComboBox, "Output To").is_some());
    assert!(h.query_by_role_and_label(Role::Button, "Render").is_some());
    let notify = h.get_by_role_and_label(Role::CheckBox, "Notify");
    assert!(notify.accesskit_node().toggled().is_some());
    let render = h.get_by_role_and_label(Role::CheckBox, "Render: Alpha");
    assert_eq!(render.accesskit_node().toggled(), Some(egui::accesskit::Toggled::True));
    assert_eq!(h.get_by_role(Role::ProgressIndicator).accesskit_node().data().numeric_value(), Some(0.0));
}

#[test]
fn arrows_home_end_right_left_enter_and_delete_work_the_rows() {
    let mut h = harness();
    h.get_by_role_and_label(Role::TreeItem, &row_name(&h, 1)).focus();
    h.run_steps(3);
    assert_eq!(focused(&h).map(|f| f.1), Some(row_name(&h, 1)));
    let selected = |h: &Harness<'_, EffectcraftApp>| {
        h.query_all_by_role(Role::TreeItem)
            .filter(|n| n.accesskit_node().is_selected() == Some(true))
            .map(|n| n.accesskit_node().label().unwrap_or_default())
            .filter(|l| l.starts_with(|c: char| c.is_ascii_digit()))
            .collect::<Vec<_>>()
    };
    assert_eq!(selected(&h), vec![row_name(&h, 1)], "a focused row is selected");
    key(&mut h, Key::ArrowDown, Modifiers::NONE);
    assert_eq!(focused(&h).map(|f| f.1), Some(row_name(&h, 2)), "Down Arrow moves to the next item and the focus goes with it");
    assert_eq!(h.get_by_role_and_label(Role::TreeItem, &row_name(&h, 2)).accesskit_node().is_selected(), Some(true));
    key(&mut h, Key::End, Modifiers::NONE);
    assert_eq!(focused(&h).map(|f| f.1), Some(row_name(&h, 3)));
    key(&mut h, Key::ArrowDown, Modifiers::NONE);
    assert_eq!(focused(&h).map(|f| f.1), Some(row_name(&h, 3)), "Down Arrow stays on the last item");
    key(&mut h, Key::Home, Modifiers::NONE);
    assert_eq!(focused(&h).map(|f| f.1), Some(row_name(&h, 1)));
    key(&mut h, Key::ArrowRight, Modifiers::NONE);
    assert_eq!(h.get_by_role_and_label(Role::TreeItem, &row_name(&h, 1)).accesskit_node().data().is_expanded(), Some(true), "Right Arrow opens the item");
    key(&mut h, Key::ArrowLeft, Modifiers::NONE);
    assert_eq!(h.get_by_role_and_label(Role::TreeItem, &row_name(&h, 1)).accesskit_node().data().is_expanded(), Some(false), "Left Arrow closes it");
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert_eq!(h.get_by_role_and_label(Role::TreeItem, &row_name(&h, 1)).accesskit_node().data().is_expanded(), Some(true), "Enter toggles it");
    key(&mut h, Key::Space, Modifiers::NONE);
    assert_eq!(h.get_by_role_and_label(Role::TreeItem, &row_name(&h, 1)).accesskit_node().data().is_expanded(), Some(false), "Space toggles it back");
    assert!(!h.state().playback.playing && !h.state().playback.caching && h.state().playback.plan.is_none(), "Space on a row does not start a preview");
    // Delete removes the selected item, as it does with the mouse's selection.
    key(&mut h, Key::ArrowDown, Modifiers::NONE);
    assert_eq!(queue_len(&h), 3);
    key(&mut h, Key::Delete, Modifiers::NONE);
    assert_eq!(queue_len(&h), 2, "Delete removes the selected item");
}

#[test]
fn tab_reaches_every_control_of_a_row() {
    let mut h = harness();
    h.get_by_role_and_label(Role::TreeItem, &row_name(&h, 1)).focus();
    h.run_steps(3);
    let mut seen = vec![focused(&h).unwrap()];
    for _ in 0..40 {
        key(&mut h, Key::Tab, Modifiers::NONE);
        match focused(&h) {
            Some(f) if !seen.contains(&f) => seen.push(f),
            _ => {}
        }
    }
    let names: Vec<&str> = seen.iter().map(|s| s.1.as_str()).collect();
    for want in ["Show details of Alpha", "Render: Alpha", "Show details of Beta", "Render: Beta"] {
        assert!(names.contains(&want), "Tab reaches `{want}`; reached {names:?}");
    }
}

#[test]
fn a_drop_down_opens_from_the_keyboard_and_gives_the_focus_back() {
    let mut h = harness();
    click(&mut h, "renderQueue.item.1.twirl");
    h.get_by_role_and_label(Role::ComboBox, "Render Settings").focus();
    h.run_steps(3);
    key(&mut h, Key::Enter, Modifiers::NONE);
    let (role, first_entry) = focused(&h).expect("the first entry has the focus");
    assert_ne!(role, Role::ComboBox, "the keyboard is in the menu: {first_entry}");
    key(&mut h, Key::ArrowDown, Modifiers::NONE);
    let second = focused(&h).expect("Down Arrow moves to the next entry").1;
    assert_ne!(second, first_entry);
    key(&mut h, Key::ArrowUp, Modifiers::NONE);
    assert_eq!(focused(&h).map(|f| f.1), Some(first_entry), "Up Arrow moves back");
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert_eq!(focused(&h).map(|f| f.0), Some(Role::ComboBox), "choosing an entry gives the focus back to the drop-down");
}

#[test]
fn the_check_box_and_the_buttons_work_from_the_keyboard() {
    let mut h = harness();
    let before = h.state().session.project.render_queue.first().map(|i| i.render);
    h.get_by_role_and_label(Role::CheckBox, "Render: Alpha").focus();
    h.run_steps(3);
    key(&mut h, Key::Space, Modifiers::NONE);
    assert_ne!(h.state().session.project.render_queue.first().map(|i| i.render), before, "Space toggles the Render check box");
    let notify = h.state().session.project.render_prefs.notify;
    h.get_by_role_and_label(Role::CheckBox, "Notify").focus();
    h.run_steps(3);
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert_ne!(h.state().session.project.render_prefs.notify, notify, "Enter toggles Notify");
}

#[test]
fn the_templates_dialog_is_named() {
    let mut h = harness();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "app.templates", json!({"kind": "renderSettings"})).unwrap();
    h.run_steps(4);
    assert!(h.query_by_role_and_label(Role::ComboBox, "Settings Name").is_some());
    assert!(h.query_by_role_and_label(Role::TextInput, "template name").is_some());
    for name in ["Duplicate", "Delete", "   OK   "] {
        assert_eq!(h.get_by_role_and_label(Role::Button, name).accesskit_node().role(), Role::Button, "{name}");
    }
    let defaults = h.query_all_by_role(Role::ComboBox).count();
    assert!(defaults >= 4, "the default slots are drop-downs: {defaults}");
}

/// A pick with the mouse leaves no widget with the keyboard focus: egui pauses the application's
/// shortcuts (Space, Ctrl+Z) while one has it (#776's rule for the Project panel).
#[test]
fn a_pick_with_the_mouse_leaves_no_keyboard_focus() {
    let mut h = harness();
    click(&mut h, "renderQueue.item.1.twirl");
    click(&mut h, "renderQueue.item.1.renderSettings");
    assert!(h.ctx.memory(|m| m.focused()).is_none(), "opening a drop-down with the mouse takes no keyboard focus");
    let current = h.state().session.project.render_queue[0].settings.name.clone();
    let template =
        h.state().session.project.render_templates.render_settings_list().into_iter().map(|t| t.name).find(|n| *n != current).expect("a second template");
    h.get_by_label_contains(&template).click();
    h.run_steps(4);
    assert!(h.ctx.memory(|m| m.focused()).is_none(), "choosing an entry with the mouse leaves no keyboard focus");
    assert_eq!(h.state().session.project.render_queue[0].settings.name, template, "the pick applied the template");
}

/// Enter after a click in the panel belongs to the panel (it opens or applies the row), not to
/// the layer rename the Timeline binds to it.
#[test]
fn enter_after_a_click_opens_the_item_and_does_not_rename_a_layer() {
    let mut h = harness();
    h.state_mut().session.execute("layer.newSolid", json!({"name": "Red", "color": "#c04040"})).unwrap();
    h.run_steps(3);
    click(&mut h, "renderQueue.item.1.row");
    assert_eq!(h.state().ui.focused, PanelKind::RenderQueue);
    key(&mut h, Key::Enter, Modifiers::NONE);
    assert_eq!(h.get_by_role_and_label(Role::TreeItem, &row_name(&h, 1)).accesskit_node().data().is_expanded(), Some(true), "Enter opens the clicked item");
    assert!(h.state().auto.query("timeline.layer.").iter().all(|e| !e.id.ends_with(".nameEdit")), "no layer rename started");
}

/// Writes nothing: every output fails.
struct Broken;

impl effectcraft_engine::Exporter for Broken {
    fn formats(&self) -> Vec<effectcraft_engine::project::render_queue::OutputFormat> {
        effectcraft_engine::project::render_queue::OutputFormat::ALL.to_vec()
    }
    fn export(&self, _: &effectcraft_engine::ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<effectcraft_engine::ExportResult, String> {
        Err("the encoder gave up".into())
    }
}

/// An open item says how its last render ended, without pointing at the Status cell.
#[test]
fn an_open_item_says_how_its_render_ended() {
    let mut h = harness();
    let item = h.state().session.project.render_queue[0].id;
    let out = std::env::temp_dir().join("effectcraft-rq-outcome.mp4");
    let session = &mut h.state_mut().session;
    session.exporter = Some(std::sync::Arc::new(Broken));
    session.execute("renderQueue.setOutput", json!({"item": item, "path": out.to_string_lossy()})).unwrap();
    session.execute("renderQueue.setRender", json!({"items": [item + 1, item + 2], "render": false})).unwrap();
    session.execute("renderQueue.render", json!({"wait": true})).unwrap();
    h.run_steps(4);
    click(&mut h, "renderQueue.item.1.twirl");
    let said = h.root().children_recursive().any(|n| n.accesskit_node().label().is_some_and(|l| l == "Last Render: Failed: the encoder gave up"));
    assert!(said, "the failure is in the open item, with its reason");
}

/// Holds every output until the test lets one go.
struct Held {
    entered: std::sync::mpsc::Sender<()>,
    advance: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl effectcraft_engine::Exporter for Held {
    fn formats(&self) -> Vec<effectcraft_engine::project::render_queue::OutputFormat> {
        effectcraft_engine::project::render_queue::OutputFormat::ALL.to_vec()
    }
    fn export(&self, job: &effectcraft_engine::ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<effectcraft_engine::ExportResult, String> {
        self.entered.send(()).unwrap();
        self.advance.lock().unwrap().recv().map_err(|e| e.to_string())?;
        Ok(effectcraft_engine::ExportResult { path: job.path.to_string(), frames: 2, ..Default::default() })
    }
}

fn last_render_lines(h: &Harness<'_, EffectcraftApp>) -> Vec<String> {
    h.root().children_recursive().filter_map(|n| n.accesskit_node().label()).filter(|l| l.starts_with("Last Render:")).map(|l| l.to_string()).collect()
}

/// While a render runs, an open item that waits its turn or is being rendered holds this run's
/// plan, not a finished render: it does not say "Not run".
#[test]
fn an_open_item_does_not_say_not_run_while_a_render_is_held() {
    let mut h = harness();
    let (entered, ready) = std::sync::mpsc::channel();
    let (advance, gate) = std::sync::mpsc::channel();
    let ids: Vec<u64> = h.state().session.project.render_queue.iter().map(|i| i.id).collect();
    let session = &mut h.state_mut().session;
    session.exporter = Some(std::sync::Arc::new(Held { entered, advance: std::sync::Mutex::new(gate) }));
    for (k, id) in ids.iter().enumerate() {
        let out = std::env::temp_dir().join(format!("effectcraft-rq-held-{k}.mp4"));
        session.execute("renderQueue.setOutput", json!({"item": id, "path": out.to_string_lossy()})).unwrap();
    }
    session.execute("renderQueue.render", json!({"wait": false})).unwrap();
    ready.recv().unwrap();
    assert!(h.state().session.is_rendering());
    click(&mut h, "renderQueue.item.1.twirl");
    click(&mut h, "renderQueue.item.2.twirl");
    h.run_steps(3);
    assert_eq!(last_render_lines(&h), Vec::<String>::new(), "the rendering item and the waiting one say nothing about a finished render");
    for _ in 0..ids.len() {
        advance.send(()).unwrap();
    }
    while h.state().session.is_rendering() {
        std::thread::yield_now();
    }
    h.run_steps(4);
    assert_eq!(last_render_lines(&h).len(), 2, "after the render each open item says how it ended");
}

/// An item that failed without one of its outputs failing (its worker crashed) still says why.
#[test]
fn an_open_item_that_failed_without_a_failed_output_says_why() {
    use effectcraft_engine::project::render_queue::{OutputOutcome, OutputState, RenderStatus};
    let mut h = harness();
    let item = &mut std::sync::Arc::make_mut(&mut h.state_mut().session.project).render_queue[0];
    item.status = RenderStatus::Failed("the render worker stopped".into());
    item.last_outputs = vec![OutputOutcome {
        module: 1,
        segment: 1,
        path: "a.mp4".into(),
        first_frame: None,
        frames_total: 10,
        frames_done: 0,
        state: OutputState::NotRun,
        seconds: 0.0,
        file: None,
        bytes: None,
    }];
    h.run_steps(2);
    click(&mut h, "renderQueue.item.1.twirl");
    assert_eq!(last_render_lines(&h), vec!["Last Render: Failed: the render worker stopped".to_string(), "Last Render: Not run".to_string()]);
}

/// Every part of a split output is numbered, the first one too; an output in one piece is not.
#[test]
fn an_open_item_numbers_every_part_of_a_split_output() {
    use effectcraft_engine::project::render_queue::{OutputOutcome, OutputState, RenderStatus};
    let mut h = harness();
    let item = &mut std::sync::Arc::make_mut(&mut h.state_mut().session.project).render_queue[0];
    item.status = RenderStatus::UserStopped;
    item.last_outputs = [(1, 1), (1, 2), (2, 1)]
        .into_iter()
        .map(|(module, segment)| OutputOutcome {
            module,
            segment,
            path: "a.mp4".into(),
            first_frame: None,
            frames_total: 10,
            frames_done: 0,
            state: OutputState::NotRun,
            seconds: 0.0,
            file: None,
            bytes: None,
        })
        .collect();
    h.run_steps(2);
    click(&mut h, "renderQueue.item.1.twirl");
    assert_eq!(
        last_render_lines(&h),
        vec![
            "Last Render: Output 1, part 1: Not run".to_string(),
            "Last Render: Output 1, part 2: Not run".to_string(),
            "Last Render: Output 2: Not run".to_string(),
        ]
    );
}
