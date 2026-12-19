//! Drag and drop between panels (egui_kittest, real pointer drags): Project
//! items land in the Timeline where they are dropped, between layers and, over the time graph,
//! starting there (#89); dropped on the Composition viewer they are centred where they land
//! (#85); an effect dropped on the viewer goes on the layer under the pointer (#88). Files
//! dropped on the window import with visible progress (#270).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use effectcraft_engine::Session;
use effectcraft_engine::keyframe::Value as KV;
use effectcraft_engine::time::Tick;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::panels::viewer::{comp_to_screen, last_fit};
use egui::{Event, Modifiers, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

/// Comp "Main" (4 s at 30 fps, current time 1 s) with solids Top, Middle and Bottom, and comp
/// "Clip" in the Project panel to drag in.
fn harness() -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    let clip = s.execute("comp.new", json!({"name": "Clip", "width": 160, "height": 90, "frameRate": 30, "duration": 1})).unwrap()["comp"].as_u64().unwrap();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 4})).unwrap();
    for name in ["Bottom", "Middle", "Top"] {
        s.execute("layer.newSolid", json!({"name": name, "color": "#406080"})).unwrap();
    }
    s.execute("time.set", json!({"time": 1.0})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    (h, clip)
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).clone();
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

/// Press on `from`, move to `to` in steps, release there (with `modifiers` held).
fn drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2, modifiers: Modifiers) {
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.event(Event::ModifiersChanged(modifiers));
    for k in 1..=10 {
        h.event(Event::PointerMoved(from + (to - from) * (k as f32 / 10.0)));
        h.step();
    }
    h.event(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers });
    h.run_steps(3);
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.step();
}

/// Layer names top to bottom, and the In point of `name`.
fn stack(h: &Harness<'_, EffectcraftApp>) -> Vec<String> {
    h.state().session.active_comp().unwrap().layers.iter().map(|l| l.name.clone()).collect()
}

fn in_point(h: &Harness<'_, EffectcraftApp>, index: usize) -> f64 {
    h.state().session.active_comp().unwrap().layers[index].in_point.seconds()
}

fn layer_id(h: &Harness<'_, EffectcraftApp>, name: &str) -> u64 {
    h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == name).unwrap().id.0
}

/// #89: dropped on the layer outline, an item goes in between the layers there; over the time
/// graph it also starts where it was dropped, or at the current time with Shift.
#[test]
fn project_items_land_where_they_are_dropped_in_the_timeline() {
    let (mut h, clip) = harness();
    let item = rect(&h, &format!("project.item.{clip}.name")).center();
    let frame = 1.0 / 30.0;

    // Between Top and Middle in the outline: the lower half of Top's row.
    let top = rect(&h, &format!("timeline.layer.{}.row", layer_id(&h, "Top")));
    drag(&mut h, item, pos2(top.center().x, top.max.y - 2.0), Modifiers::NONE);
    assert_eq!(stack(&h), ["Top", "Clip", "Middle", "Bottom"]);
    // (Settings ▸ General ▸ Create Layers at Composition Start Time, on by default.)
    assert_eq!(in_point(&h, 1), 0.0, "starts where new layers start");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    h.run_steps(2);

    // Over the time graph at 2 s, on the upper half of Bottom's row: above Bottom, starting at 2 s.
    let bottom = layer_id(&h, "Bottom");
    let row = rect(&h, &format!("timeline.layer.{bottom}.row"));
    let bar = rect(&h, &format!("timeline.layer.{bottom}.bar"));
    let at_2s = bar.min.x + bar.width() * 0.5;
    drag(&mut h, item, pos2(at_2s, row.min.y + 2.0), Modifiers::NONE);
    assert_eq!(stack(&h), ["Top", "Middle", "Clip", "Bottom"]);
    assert!((in_point(&h, 2) - 2.0).abs() <= frame + 1e-9, "starts where it was dropped: {}", in_point(&h, 2));
    assert_eq!(
        Tick::from_seconds_f64(in_point(&h, 2)),
        h.state().session.active_comp().unwrap().frame_rate.snap_nearest(Tick::from_seconds_f64(in_point(&h, 2))),
        "on a frame"
    );
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    h.run_steps(2);

    // Shift: at the current time; below the last layer: at the bottom of the stack.
    let row = rect(&h, &format!("timeline.layer.{bottom}.row"));
    drag(&mut h, item, pos2(at_2s, row.max.y + 30.0), Modifiers::SHIFT);
    assert_eq!(stack(&h), ["Top", "Middle", "Bottom", "Clip"]);
    assert!((in_point(&h, 3) - 1.0).abs() < 1e-9, "Shift starts it at the current time");
}

/// Alt/Option-drag from the Project panel replaces the source of the layer under the pointer
/// instead of adding a layer (#991).
#[test]
fn alt_dragging_a_project_item_replaces_the_layer_source() {
    let (mut h, clip) = harness();
    let top = layer_id(&h, "Top");
    let item = rect(&h, &format!("project.item.{clip}.name")).center();
    let row = rect(&h, &format!("timeline.layer.{top}.row"));
    let before = stack(&h);
    drag(&mut h, item, row.center(), Modifiers::ALT);
    assert_eq!(stack(&h), before, "no layer is added");
    let layer = h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(top)).unwrap();
    assert_eq!(layer.source, effectcraft_engine::project::LayerSource::Comp { item: effectcraft_engine::project::ItemId(clip) });
    assert_eq!(layer.name, "Top", "the layer keeps its name");
}

/// Alt/Option-dropping a Project item on the Composition viewer replaces the source of the layer
/// under the pointer, as in the Timeline, instead of adding a layer (#2173).
#[test]
fn alt_dropping_a_project_item_on_the_viewer_replaces_the_layer_source() {
    use effectcraft_engine::project::{ItemId, LayerId, LayerSource};
    let (mut h, clip) = harness();
    let item = rect(&h, &format!("project.item.{clip}.name")).center();
    let to = comp_to_screen(&h.ctx, [160.0, 90.0]).unwrap();
    // The three solids overlap completely, so the topmost one is under the pointer.
    let (top, middle, bottom) = (layer_id(&h, "Top"), layer_id(&h, "Middle"), layer_id(&h, "Bottom"));
    let source = |h: &Harness<'_, EffectcraftApp>, id: u64| h.state().session.active_comp().unwrap().layer(LayerId(id)).unwrap().source.clone();
    let (middle_before, bottom_before) = (source(&h, middle), source(&h, bottom));
    let before = stack(&h);
    drag(&mut h, item, to, Modifiers::ALT);
    assert_eq!(stack(&h), before, "no layer is added");
    assert_eq!(source(&h, top), LayerSource::Comp { item: ItemId(clip) }, "the layer under the pointer takes the new source");
    assert_eq!(source(&h, middle), middle_before, "the layer below it keeps its source");
    assert_eq!(source(&h, bottom), bottom_before, "the bottom layer keeps its source");
}

/// A locked layer under the pointer refuses the Alt-drop; the layer behind it is not replaced
/// instead (#2173).
#[test]
fn alt_dropping_on_a_locked_layer_in_the_viewer_replaces_nothing() {
    use effectcraft_engine::project::LayerId;
    let (mut h, clip) = harness();
    let item = rect(&h, &format!("project.item.{clip}.name")).center();
    let to = comp_to_screen(&h.ctx, [160.0, 90.0]).unwrap();
    let top = layer_id(&h, "Top");
    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [top], "switch": "locked", "value": true})).unwrap();
    h.run_steps(3);
    let sources = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layers.iter().map(|l| l.source.clone()).collect::<Vec<_>>();
    let before = sources(&h);
    drag(&mut h, item, to, Modifiers::ALT);
    assert_eq!(sources(&h), before, "no layer takes the new source");
    assert!(h.state().session.active_comp().unwrap().layer(LayerId(top)).unwrap().switches.locked);
}

/// #85: a Project item dropped on the Composition viewer becomes a layer centred where it was
/// dropped (above the selected layer, like any new layer).
#[test]
fn project_items_dropped_on_the_viewer_land_under_the_pointer() {
    let (mut h, clip) = harness();
    let item = rect(&h, &format!("project.item.{clip}.name")).center();
    let to = comp_to_screen(&h.ctx, [80.0, 45.0]).unwrap();
    drag(&mut h, item, to, Modifiers::NONE);
    assert_eq!(stack(&h), ["Clip", "Top", "Middle", "Bottom"]);
    let comp = h.state().session.active_comp().unwrap();
    let Some(KV::Vec3(p)) = comp.layers[0].props.prop("transform/position").map(|p| p.value.clone()) else { panic!("no position") };
    // One screen point is up to 1/zoom comp pixels.
    let tol = 1.0 / last_fit(&h.ctx) as f64 + 1e-6;
    assert!((p[0] - 80.0).abs() <= tol && (p[1] - 45.0).abs() <= tol, "{p:?}");
}

/// #351: dragging one of several selected Project items inserts all the items,
/// in selection order, instead of only the item the drag started on.
#[test]
fn dragging_selected_project_items_adds_every_item_to_the_timeline() {
    let (mut h, clip) = harness();
    let main = h.state().session.active_comp_id().unwrap().0;
    let other = h.state_mut().session.execute("comp.new", json!({"name": "Other", "width": 80, "height": 60, "frameRate": 30, "duration": 1})).unwrap()["comp"]
        .as_u64()
        .unwrap();
    h.state_mut().session.execute("comp.open", json!({"comp": main})).unwrap();
    h.state_mut().session.state.project_selection = vec![effectcraft_engine::project::ItemId(clip), effectcraft_engine::project::ItemId(other)];
    h.run_steps(3);
    let from = rect(&h, &format!("project.item.{clip}.name")).center();
    let top = rect(&h, &format!("timeline.layer.{}.row", layer_id(&h, "Top")));
    drag(&mut h, from, pos2(top.center().x, top.max.y - 2.0), Modifiers::NONE);
    assert_eq!(stack(&h), ["Top", "Clip", "Other", "Middle", "Bottom"]);
    assert_eq!(in_point(&h, 1), in_point(&h, 2), "both layers use the drop time");
}

#[test]
fn dragging_selected_project_items_adds_every_item_to_the_viewer() {
    let (mut h, clip) = harness();
    let main = h.state().session.active_comp_id().unwrap().0;
    let other = h.state_mut().session.execute("comp.new", json!({"name": "Other", "width": 80, "height": 60, "frameRate": 30, "duration": 1})).unwrap()["comp"]
        .as_u64()
        .unwrap();
    h.state_mut().session.execute("comp.open", json!({"comp": main})).unwrap();
    h.state_mut().session.state.project_selection = vec![effectcraft_engine::project::ItemId(clip), effectcraft_engine::project::ItemId(other)];
    h.run_steps(3);
    let from = rect(&h, &format!("project.item.{clip}.name")).center();
    let to = comp_to_screen(&h.ctx, [80.0, 45.0]).unwrap();
    drag(&mut h, from, to, Modifiers::NONE);
    assert_eq!(stack(&h), ["Clip", "Other", "Top", "Middle", "Bottom"]);
    for layer in h.state().session.active_comp().unwrap().layers.iter().take(2) {
        let Some(KV::Vec3(p)) = layer.props.prop("transform/position").map(|p| p.value.clone()) else { panic!("no position") };
        let tol = 1.0 / last_fit(&h.ctx) as f64 + 1e-6;
        assert!((p[0] - 80.0).abs() <= tol && (p[1] - 45.0).abs() <= tol, "{p:?}");
    }
}

/// #88: an effect dragged from Effects & Presets onto the viewer goes on the layer under the
/// pointer, not the selected one.
#[test]
fn effects_dropped_on_the_viewer_go_on_the_layer_under_the_pointer() {
    let (mut h, _) = harness();
    let (top, middle) = (layer_id(&h, "Top"), layer_id(&h, "Middle"));
    h.state_mut().session.execute("layer.select", json!({"layers": [middle]})).unwrap();
    h.state_mut().show_panel(PanelKind::EffectsPresets);
    h.state_mut().ui.effects_search = "Gaussian Blur".into();
    h.run_steps(3);
    let fx = rect(&h, "effects.item.ec.blur.gaussian").center();
    let to = comp_to_screen(&h.ctx, [160.0, 90.0]).unwrap();
    drag(&mut h, fx, to, Modifiers::NONE);
    let comp = h.state().session.active_comp().unwrap();
    let effects = |id: u64| comp.layer(effectcraft_engine::project::LayerId(id)).unwrap().effects().map_or(0, |fx| fx.groups().count());
    assert_eq!((effects(top), effects(middle)), (1, 0), "on Top, which is under the pointer");
}

/// #227: Project items dropped on Create a new Composition (the Project panel's footer) make a
/// composition from them, as File ▸ New Comp from Selection does; several items ask how in its
/// dialog.
#[test]
fn project_items_dropped_on_new_comp_make_a_composition() {
    let (mut h, clip) = harness();
    let comps = |h: &Harness<'_, EffectcraftApp>| h.state().session.project.comps().count();
    let before = comps(&h);
    let item = rect(&h, &format!("project.item.{clip}.name")).center();
    let button = rect(&h, "project.newComp").center();
    drag(&mut h, item, button, Modifiers::NONE);
    assert_eq!(comps(&h), before + 1);
    let comp = h.state().session.active_comp().unwrap();
    assert_eq!((comp.width, comp.height, comp.duration.seconds()), (160, 90, 1.0), "the item's settings");
    assert_eq!(stack(&h), ["Clip"], "holding the item");
    assert_ne!(h.state().session.active_comp_id().map(|c| c.0), Some(clip), "a new comp, open");
    assert!(h.state().dialog.is_none());

    // Two selected items, one dragged: New Composition from Selection asks how.
    let main = h.state().session.project.items.values().find(|i| i.name == "Main").unwrap().id;
    h.state_mut().session.state.project_selection = vec![effectcraft_engine::project::ItemId(clip), main];
    h.run_steps(2);
    let item = rect(&h, &format!("project.item.{clip}.name")).center();
    drag(&mut h, item, button, Modifiers::NONE);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::Form));
    assert!(h.state().auto.find("form.field.single").is_some(), "the New Composition from Selection dialog");
    assert_eq!(comps(&h), before + 1, "nothing made yet");
}

/// #649: a Project footage item dropped into an empty Timeline makes a composition
/// with that item's dimensions, frame rate, duration, and a source layer.
#[test]
fn project_footage_dropped_on_empty_timeline_creates_first_comp() {
    let mut s = Session::default();
    let footage =
        s.execute("file.importPlaceholder", json!({"name": "Landscape.png", "width": 640, "height": 360, "frameRate": 24, "duration": 5})).unwrap()["item"]
            .as_u64()
            .unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    assert!(h.state().session.active_comp().is_none());
    let from = rect(&h, &format!("project.item.{footage}.name")).center();
    let to = rect(&h, "panel.Timeline").center();
    drag(&mut h, from, to, Modifiers::NONE);
    let comp = h.state().session.active_comp().expect("created a composition");
    assert_eq!((comp.width, comp.height), (640, 360));
    assert_eq!(comp.frame_rate, effectcraft_engine::time::FrameRate::from_f64(24.0));
    assert_eq!(comp.duration.seconds(), 5.0);
    assert_eq!(comp.layers.len(), 1);
    assert_eq!(comp.layers[0].name, "Landscape.png");
    assert!(h.state().dialog.is_none());
}

/// #684: dropping imported footage onto the empty Composition viewer creates
/// a composition that matches the source, with that source as its first layer.
#[test]
fn project_footage_dropped_on_empty_viewer_creates_first_comp() {
    let mut s = Session::default();
    let footage =
        s.execute("file.importPlaceholder", json!({"name": "Landscape.png", "width": 640, "height": 360, "frameRate": 24, "duration": 5})).unwrap()["item"]
            .as_u64()
            .unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    assert!(h.state().session.active_comp().is_none());
    let from = rect(&h, &format!("project.item.{footage}.name")).center();
    let viewer = rect(&h, "panel.Composition");
    drag(&mut h, from, pos2(viewer.min.x + 40.0, viewer.min.y + 70.0), Modifiers::NONE);
    let comp = h.state().session.active_comp().expect("created a composition");
    assert_eq!((comp.width, comp.height), (640, 360));
    assert_eq!(comp.frame_rate, effectcraft_engine::time::FrameRate::from_f64(24.0));
    assert_eq!(comp.duration.seconds(), 5.0);
    assert_eq!(comp.layers.len(), 1);
    assert_eq!(comp.layers[0].name, "Landscape.png");
    assert!(h.state().dialog.is_none());
}

/// Several dragged sources must ask whether to create one or multiple comps,
/// rather than silently discarding the other selected items.
#[test]
fn multiple_selected_footage_dropped_on_empty_viewer_asks_how_to_create_comps() {
    let mut s = Session::default();
    let first = s.execute("file.importPlaceholder", json!({"name": "First.png", "width": 160, "height": 90})).unwrap()["item"].as_u64().unwrap();
    let second = s.execute("file.importPlaceholder", json!({"name": "Second.png", "width": 300, "height": 200})).unwrap()["item"].as_u64().unwrap();
    s.state.project_selection = vec![effectcraft_engine::project::ItemId(first), effectcraft_engine::project::ItemId(second)];
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let from = rect(&h, &format!("project.item.{first}.name")).center();
    let viewer = rect(&h, "panel.Composition");
    drag(&mut h, from, pos2(viewer.min.x + 40.0, viewer.min.y + 70.0), Modifiers::NONE);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::Form));
    assert!(h.state().auto.find("form.field.single").is_some());
    assert!(h.state().session.active_comp().is_none(), "no composition until the user chooses");
}

/// A file dropped on the window (egui hands it over as a dropped file).
#[derive(Debug)]
struct Dropped(std::path::PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        Err("not read".into())
    }
}

/// Footage probes that hold file k until `allow` > k (slow video decoding), 5 s at most (an
/// import that blocks the app then fails the test instead of hanging it).
struct Gated {
    started: AtomicUsize,
    allow: Arc<AtomicUsize>,
}

impl effectcraft_engine::Importer for Gated {
    fn probe(&self, path: &str) -> Result<effectcraft_engine::project::Footage, String> {
        let k = self.started.fetch_add(1, Ordering::SeqCst);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while self.allow.load(Ordering::SeqCst) <= k && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if path.ends_with(".unsupported") {
            return Err("unsupported media format".into());
        }
        Ok(effectcraft_engine::project::Footage { path: path.into(), width: 64, height: 32, has_video: true, ..Default::default() })
    }
}

/// Step the app until `done` holds (the import runs on another thread).
fn step_until(h: &mut Harness<'_, EffectcraftApp>, done: impl Fn(&Harness<'_, EffectcraftApp>) -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !done(h) {
        assert!(std::time::Instant::now() < deadline, "timed out");
        std::thread::sleep(std::time::Duration::from_millis(2));
        h.step();
    }
}

/// #270: files dropped on the window import in the background with an Importing card that names
/// the file being read and how many are left (the app keeps drawing meanwhile); then they are
/// selected and shown in the Project panel, with the count in a toast. The same file dropped
/// again arrives again, selected.
#[test]
fn dropped_files_show_import_progress_then_the_items_they_made() {
    let (mut h, _) = harness();
    let allow = Arc::new(AtomicUsize::new(1));
    h.state_mut().session.importer = Some(Arc::new(Gated { started: AtomicUsize::new(0), allow: allow.clone() }));
    let file = |n: &str| std::env::temp_dir().join(n);
    // External files import even when dropped over the Timeline rather than the Project panel.
    h.event(Event::PointerMoved(rect(&h, "panel.Timeline").center()));
    h.step();
    for n in ["a.png", "b.png", "c.png"] {
        h.input_mut().dropped_files.push(Arc::new(Dropped(file(n))));
    }
    h.run_steps(2);
    let card = |h: &Harness<'_, EffectcraftApp>| h.state().auto.query("import.job.").first().map(|e| e.label.clone());
    step_until(&mut h, |h| card(h).as_deref() == Some("b.png (2 of 3)"));
    let r = rect(&h, &card_id(&h));
    assert!(r.min.x < 40.0 && r.max.y > 960.0, "bottom left, over the panels (where toasts show): {r:?}");
    assert!(h.state().auto.find(&card_id(&h).replace("import.job.", "import.cancel.")).is_some(), "with Cancel");
    let items = |h: &Harness<'_, EffectcraftApp>| h.state().session.project.items.values().filter(|i| i.name.ends_with(".png")).count();
    assert_eq!(items(&h), 0, "nothing added until the import finishes");
    allow.store(usize::MAX, Ordering::SeqCst);
    step_until(&mut h, |h| card(h).is_none() && items(h) == 3);
    h.run_steps(2);
    let st = &h.state().session.state;
    let names: Vec<String> = st.project_selection.iter().map(|i| h.state().session.project.item(*i).unwrap().name.clone()).collect();
    assert_eq!(names, ["a.png", "b.png", "c.png"], "what arrived is selected");
    let last = st.project_selection[2].0;
    assert!(h.state().auto.find(&format!("project.item.{last}")).is_some(), "and in view in the Project panel");
    assert_eq!(h.state().auto.find("toast").map(|e| e.label.as_str()), Some("Imported 3 items"));

    // The same file again over the Project panel: imported again and selected.
    h.event(Event::PointerMoved(rect(&h, "panel.Project").center()));
    h.step();
    h.input_mut().dropped_files.push(Arc::new(Dropped(file("a.png"))));
    h.run_steps(2);
    step_until(&mut h, |h| items(h) == 4);
    h.run_steps(2);
    let sel = &h.state().session.state.project_selection;
    assert_eq!(sel.len(), 1);
    assert_eq!(h.state().session.project.item(sel[0]).unwrap().name, "a.png");
    assert_eq!(h.state().auto.find("toast").map(|e| e.label.as_str()), Some("Imported 1 item"));
}

#[test]
fn native_file_hover_shows_drop_target_hint() {
    let (mut h, _) = harness();
    for name in ["one.mp4", "two.mov"] {
        h.input_mut().hovered_files.push(egui::HoveredFile { path: Some(std::env::temp_dir().join(name)), mime: String::new() });
    }
    h.step();
    assert_eq!(h.state().auto.find("file.dropTarget").map(|e| e.label.as_str()), Some("Drop 2 files to import"));
}

#[test]
fn dropped_file_without_local_path_explains_the_fallback() {
    let (mut h, _) = harness();
    h.input_mut().dropped_files.push(Arc::new(Dropped("relative.mp4".into())));
    h.run_steps(2);
    assert!(h.state().ui.status.contains("without a local path"), "{}", h.state().ui.status);
    assert!(h.state().ui.status.contains("File ▸ Import"));
}

#[test]
fn dropped_file_on_viewer_imports_and_adds_layer_at_pointer() {
    let (mut h, _) = harness();
    h.state_mut().session.importer = Some(Arc::new(Gated { started: AtomicUsize::new(0), allow: Arc::new(AtomicUsize::new(usize::MAX)) }));
    let to = comp_to_screen(&h.ctx, [80.0, 45.0]).unwrap();
    h.event(Event::PointerMoved(to));
    h.step();
    h.input_mut().dropped_files.push(Arc::new(Dropped(std::env::temp_dir().join("viewer-drop.mp4"))));
    h.run_steps(2);
    step_until(&mut h, |h| h.state().session.active_comp().is_some_and(|c| c.layers.iter().any(|l| l.name == "viewer-drop.mp4")));
    let comp = h.state().session.active_comp().unwrap();
    let layer = comp.layers.iter().find(|l| l.name == "viewer-drop.mp4").unwrap();
    let Some(KV::Vec3(p)) = layer.props.prop("transform/position").map(|p| p.value.clone()) else { panic!("no position") };
    let tol = 1.0 / last_fit(&h.ctx) as f64 + 1e-6;
    assert!((p[0] - 80.0).abs() <= tol && (p[1] - 45.0).abs() <= tol, "{p:?}");
}

/// #2588: a file dropped on the Timeline joins the composition the panel shows, as it does on the
/// viewer; the import places the layer.
#[test]
fn dropped_file_on_the_timeline_becomes_a_layer() {
    let (mut h, _) = harness();
    h.state_mut().session.importer = Some(Arc::new(Gated { started: AtomicUsize::new(0), allow: Arc::new(AtomicUsize::new(usize::MAX)) }));
    h.event(Event::PointerMoved(rect(&h, "panel.Timeline").center()));
    h.step();
    h.input_mut().dropped_files.push(Arc::new(Dropped(std::env::temp_dir().join("timeline-drop.mp4"))));
    h.run_steps(2);
    step_until(&mut h, |h| h.state().session.active_comp().is_some_and(|c| c.layers.iter().any(|l| l.name == "timeline-drop.mp4")));
}

/// #678: a dropped Photoshop file asks how to import it, as File ▸ Import ▸ File… does; the
/// Import Kind starts at Settings ▸ Import ▸ Default Drag Import As, and OK imports the drop.
#[test]
fn dropped_photoshop_file_shows_the_import_photoshop_file_dialog() {
    let (mut h, _) = harness();
    h.state_mut().session.importer = Some(Arc::new(Gated { started: AtomicUsize::new(0), allow: Arc::new(AtomicUsize::new(usize::MAX)) }));
    h.state_mut().session.prefs.import.drag_import_as = "compLayerSizes".into();
    h.event(Event::PointerMoved(rect(&h, "panel.Project").center()));
    h.step();
    h.input_mut().dropped_files.push(Arc::new(Dropped(std::env::temp_dir().join("Layers.PSD"))));
    h.run_steps(2);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::Form), "the drop asks first");
    h.run_steps(2);
    assert!(h.query_by_label("Import Photoshop File").is_some());
    assert!(h.query_by_value("Composition - Retain Layer Sizes").is_some(), "Import Kind starts at Default Drag Import As");
    assert!(!h.state().session.project.items.values().any(|i| i.name == "Layers.PSD"), "nothing imported before OK");
    click_id(&mut h, "form.cancel");
    assert_eq!(h.state().dialog, None);

    // With Default Drag Import As at Footage, OK imports the file as one item.
    h.state_mut().session.prefs.import.drag_import_as = "footage".into();
    h.input_mut().dropped_files.push(Arc::new(Dropped(std::env::temp_dir().join("Layers.PSD"))));
    h.run_steps(4);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::Form));
    assert!(h.query_by_value("Footage").is_some());
    click_id(&mut h, "form.ok");
    step_until(&mut h, |h| h.state().session.project.items.values().any(|i| i.name == "Layers.PSD"));
}

#[test]
fn an_unsupported_drop_reports_the_error_and_keeps_valid_files() {
    let (mut h, _) = harness();
    h.state_mut().session.importer = Some(Arc::new(Gated { started: AtomicUsize::new(0), allow: Arc::new(AtomicUsize::new(usize::MAX)) }));
    for name in ["valid.mp4", "bad.unsupported"] {
        h.input_mut().dropped_files.push(Arc::new(Dropped(std::env::temp_dir().join(name))));
    }
    h.run_steps(2);
    step_until(&mut h, |h| h.state().session.job_log.iter().any(|j| j.kind == "import" && j.message.contains("unsupported media format")));
    let job = h.state().session.job_log.iter().find(|j| j.kind == "import").unwrap();
    assert!(job.message.contains("bad.unsupported: unsupported media format"), "{}", job.message);
    assert_eq!(job.result["errors"].as_array().map(Vec::len), Some(1));
    assert!(h.state().session.project.items.values().any(|i| i.name == "valid.mp4"));
}

/// The automation id of the Importing card on screen.
fn card_id(h: &Harness<'_, EffectcraftApp>) -> String {
    h.state().auto.query("import.job.").first().map(|e| e.id.clone()).unwrap_or_default()
}

/// Probes any existing file as a 64×32 PNG still.
struct Stills;

impl effectcraft_engine::Importer for Stills {
    fn probe(&self, path: &str) -> Result<effectcraft_engine::project::Footage, String> {
        if !std::path::Path::new(path).is_file() {
            return Err(format!("{path}: no such file"));
        }
        Ok(effectcraft_engine::project::Footage { path: path.into(), width: 64, height: 32, has_video: true, codec: "PNG".into(), ..Default::default() })
    }
}

/// A fresh folder holding empty `frame_0001.png` … `frame_000<n>.png`.
fn frames(tag: &str, n: u32) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ec-ui-seq-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for k in 1..=n {
        std::fs::write(d.join(format!("frame_{k:04}.png")), b"").unwrap();
    }
    d
}

fn click_id(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    // A dialog that just opened settles its size and place in a frame or two.
    h.run_steps(3);
    let p = rect(h, id).center();
    h.event(Event::PointerMoved(p));
    h.step();
    h.event(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.event(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
}

/// (name, sequence files) of every footage item.
fn footage_items(h: &Harness<'_, EffectcraftApp>) -> Vec<(String, usize)> {
    h.state()
        .session
        .project
        .items
        .values()
        .filter_map(|i| match &i.kind {
            effectcraft_engine::project::ItemKind::Footage(f) => Some((i.name.clone(), f.sequence.len())),
            _ => None,
        })
        .collect()
}

/// #297: File ▸ Import ▸ File… on one numbered still asks, as After Effects' "PNG Sequence"
/// checkbox does, whether to import its whole run as one image sequence (and at what frame
/// rate); unticked (the default, as in After Effects), the file imports as a still.
#[test]
fn import_dialog_offers_the_image_sequence_option() {
    let (mut h, _) = harness();
    let dir = frames("dialog", 3);
    let pick = dir.join("frame_0002.png").to_string_lossy().to_string();
    h.state_mut().session.importer = Some(Arc::new(Stills));
    h.state_mut().hooks.pick_files = Some(Box::new(move |_: &[&str]| vec![pick.clone()]));
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "file.import", json!({})).unwrap();
    h.run_steps(2);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::Form));
    let label = |h: &Harness<'_, EffectcraftApp>, id: &str| h.state().auto.find(id).map(|e| e.label.clone());
    assert_eq!(label(&h, "form.field.sequence").as_deref(), Some("PNG Sequence"));
    assert!(label(&h, "form.field.alphabetical").is_some() && label(&h, "form.field.frameRate").is_some());
    assert!(footage_items(&h).is_empty(), "nothing imported before OK");
    click_id(&mut h, "form.ok");
    step_until(&mut h, |h| !footage_items(h).is_empty());
    assert_eq!(footage_items(&h), [("frame_0002.png".to_string(), 0)]);

    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "file.import", json!({})).unwrap();
    h.run_steps(2);
    click_id(&mut h, "form.field.sequence");
    click_id(&mut h, "form.ok");
    step_until(&mut h, |h| footage_items(h).len() == 2);
    assert_eq!(footage_items(&h)[1], ("frame_[0001-0003].png".to_string(), 3));
    let _ = std::fs::remove_dir_all(&dir);
}

/// #2573: the empty Composition viewer's New Composition From Footage imports the picked file
/// (through the Import Image Sequence question a numbered still asks) and makes a composition
/// of it, as in After Effects.
#[test]
fn new_composition_from_footage_makes_a_comp_of_the_picked_file() {
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(Session::default()));
    h.run_steps(3);
    let dir = frames("fromfootage", 2);
    let pick = dir.join("frame_0002.png").to_string_lossy().to_string();
    h.state_mut().session.importer = Some(Arc::new(Stills));
    h.state_mut().hooks.pick_files = Some(Box::new(move |_: &[&str]| vec![pick.clone()]));
    click_id(&mut h, "viewer.empty.import");
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::Form));
    click_id(&mut h, "form.ok");
    step_until(&mut h, |h| h.state().session.active_comp().is_some());
    let comp = h.state().session.active_comp().unwrap();
    assert_eq!((comp.width, comp.height), (64, 32));
    assert_eq!(comp.layers.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["frame_0002.png"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #297: a folder of frames dropped on the window arrives as one image sequence, and Interpret
/// Footage shows its frames and Start Timecode (a missing frame always holds the previous one:
/// there is no Missing Frames choice). #431: dropped files import as stills, one
/// item each, as in After Effects.
#[test]
fn a_dropped_folder_imports_as_one_sequence_with_sequence_interpretation() {
    let (mut h, _) = harness();
    let dir = frames("drop", 4);
    h.state_mut().session.importer = Some(Arc::new(Stills));
    for k in 1..=2 {
        h.input_mut().dropped_files.push(Arc::new(Dropped(dir.join(format!("frame_{k:04}.png")))));
    }
    h.run_steps(2);
    step_until(&mut h, |h| footage_items(h).len() == 2);
    assert_eq!(footage_items(&h), [("frame_0001.png".to_string(), 0), ("frame_0002.png".to_string(), 0)]);
    h.input_mut().dropped_files.push(Arc::new(Dropped(dir.clone())));
    h.run_steps(2);
    step_until(&mut h, |h| footage_items(h).len() == 3);
    h.run_steps(2);
    assert_eq!(footage_items(&h)[2], ("frame_[0001-0004].png".to_string(), 4));
    assert!(h.state().dialog.is_none(), "drops don't ask");
    // Interpret Footage on it (the import selected it).
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "file.interpretFootage", json!({})).unwrap();
    h.run_steps(2);
    for id in ["form.field.sequenceInfo", "form.field.overrideStart", "form.field.startTimecode", "form.field.frameRate", "form.field.alpha"] {
        assert!(h.state().auto.find(id).is_some(), "{id}");
    }
    assert!(h.state().auto.find("form.field.missingFrames").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Drop `paths` on the window in one go, with Alt held when `alt`.
fn drop_paths(h: &mut Harness<'_, EffectcraftApp>, paths: &[&std::path::Path], alt: bool) {
    h.event(Event::ModifiersChanged(if alt { Modifiers::ALT } else { Modifiers::NONE }));
    h.step();
    for path in paths {
        h.input_mut().dropped_files.push(Arc::new(Dropped(path.to_path_buf())));
    }
    h.step();
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.step();
}

/// Wait for the background imports and let the app take in what they made.
fn finish_imports(h: &mut Harness<'_, EffectcraftApp>) {
    h.state_mut().session.execute("jobs.wait", json!({})).unwrap();
    h.run_steps(2);
}

/// [`footage_items`] by name, whatever order the imports ended in.
fn sorted_footage(h: &Harness<'_, EffectcraftApp>) -> Vec<(String, usize)> {
    let mut items = footage_items(h);
    items.sort();
    items
}

/// A fresh folder for one drop test.
fn drop_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ec-ui-drop-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A small layered Photoshop file at `path`, written by Composition ▸ Save Frame As ▸ Photoshop
/// Layers.
fn write_psd(path: &std::path::Path) {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "Art", "width": 16, "height": 8, "frameRate": 30, "duration": 1})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Backdrop", "color": "#204060"})).unwrap();
    s.execute("comp.saveFrameAsPsd", json!({"path": path.to_string_lossy()})).unwrap();
}

/// [`harness`] reading files as the app does, with files dragged in as Footage.
fn footage_harness() -> Harness<'static, EffectcraftApp> {
    let (mut h, _) = harness();
    h.state_mut().session.importer = effectcraft_host::session().importer;
    h.state_mut().session.prefs.import.drag_import_as = "footage".into();
    h
}

/// A folder holding `inside.psd`, and `loose.psd` beside it.
fn photoshop_files(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = drop_dir(tag);
    let (folder, loose) = (dir.join("art"), dir.join("loose.psd"));
    std::fs::create_dir_all(&folder).unwrap();
    write_psd(&folder.join("inside.psd"));
    write_psd(&loose);
    (folder, loose)
}

/// The file names the open Import Photoshop File dialog imports.
fn asked_about(h: &mut Harness<'_, EffectcraftApp>) -> Vec<String> {
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::Form), "the import asks");
    let form = &h.state_mut().dialog_state_mut().form;
    assert_eq!(form.title, "Import Photoshop File");
    let paths = form.base["paths"].as_array().unwrap();
    paths.iter().map(|p| effectcraft_engine::sequence::file_name(p.as_str().unwrap())).collect()
}

/// A folder and a loose file, each with a Photoshop file, dropped together: the folder's files and
/// the loose ones import separately, so each asks, one after the other, and both arrive once. With
/// Alt they are one import, asked about once.
#[test]
fn a_folder_and_a_loose_photoshop_file_each_import_once_in_either_order() {
    let (folder, loose) = photoshop_files("psd-order");
    for paths in [[folder.as_path(), loose.as_path()], [loose.as_path(), folder.as_path()]] {
        for alt in [false, true] {
            let mut h = footage_harness();
            drop_paths(&mut h, &paths, alt);
            let mut asked = vec![];
            while h.state().dialog.is_some() {
                asked.push(asked_about(&mut h));
                assert!(asked.len() <= 2, "{asked:?}");
                click_id(&mut h, "form.ok");
            }
            finish_imports(&mut h);
            let what = format!("{paths:?}, alt: {alt}, asked: {asked:?}");
            assert_eq!(asked.len(), if alt { 1 } else { 2 }, "{what}");
            assert_eq!(sorted_footage(&h), [("inside.psd".to_string(), 0), ("loose.psd".to_string(), 0)], "{what}");
            assert!(h.state().session.job_log.iter().all(|j| j.result["errors"].as_array().is_none_or(Vec::is_empty)), "valid files: {what}");
        }
    }
    let _ = std::fs::remove_dir_all(loose.parent().unwrap());
}

/// Cancelling the first import's dialog, with its button or Escape, skips only that import.
#[test]
fn cancelling_one_import_of_a_mixed_drop_goes_on_to_the_next() {
    let (folder, loose) = photoshop_files("psd-cancel");
    for escape in [false, true] {
        let mut h = footage_harness();
        drop_paths(&mut h, &[&folder, &loose], false);
        assert_eq!(asked_about(&mut h), ["inside.psd"]);
        if escape {
            // The window framework can take the first Escape after a drop, to end the drag.
            for _ in 0..2 {
                if asked_about(&mut h) == ["inside.psd"] {
                    h.key_press(egui::Key::Escape);
                    h.run_steps(2);
                }
            }
        } else {
            click_id(&mut h, "form.cancel");
        }
        assert_eq!(asked_about(&mut h), ["loose.psd"], "escape: {escape}");
        click_id(&mut h, "form.ok");
        finish_imports(&mut h);
        assert_eq!(h.state().dialog, None);
        assert_eq!(sorted_footage(&h), [("loose.psd".to_string(), 0)], "escape: {escape}");
    }
    let _ = std::fs::remove_dir_all(loose.parent().unwrap());
}

/// Files dropped while a mixed drop still asks wait behind it, so no dialog replaces another.
#[test]
fn a_drop_made_while_another_waits_comes_after_it() {
    let mut h = footage_harness();
    let (folder, loose) = photoshop_files("psd-queue");
    let late = loose.with_file_name("late.psd");
    write_psd(&late);
    drop_paths(&mut h, &[&folder, &loose], false);
    drop_paths(&mut h, &[&late], false);
    for name in ["inside.psd", "loose.psd", "late.psd"] {
        assert_eq!(asked_about(&mut h), [name]);
        click_id(&mut h, "form.ok");
    }
    finish_imports(&mut h);
    assert_eq!(sorted_footage(&h).len(), 3);
    let _ = std::fs::remove_dir_all(loose.parent().unwrap());
}

/// Only the import with the Photoshop file asks: a loose PDF dropped beside the folder imports with
/// Default Drag Import As, as it does dropped alone.
#[test]
fn a_loose_pdf_beside_a_folder_with_a_photoshop_file_does_not_ask() {
    let mut h = footage_harness();
    let (folder, loose) = photoshop_files("psd-pdf");
    h.state_mut().session.importer = Some(Arc::new(Stills));
    let pdf = loose.with_file_name("sheet.pdf");
    std::fs::write(&pdf, b"").unwrap();
    drop_paths(&mut h, &[&folder, &pdf], false);
    assert_eq!(asked_about(&mut h), ["inside.psd"]);
    click_id(&mut h, "form.ok");
    assert_eq!(h.state().dialog, None, "the PDF does not ask");
    finish_imports(&mut h);
    assert_eq!(sorted_footage(&h), [("inside.psd".to_string(), 0), ("sheet.pdf".to_string(), 0)]);
    let _ = std::fs::remove_dir_all(loose.parent().unwrap());
}

/// A frame dropped beside the folder that holds it stays a still, in either order, and the rest of
/// its run imports without it: as a sequence, or as a still when one frame is left (a lone frame
/// would bring its whole run from the disk, the dropped frame included). Alt keeps every file
/// apart.
#[test]
fn a_frame_dropped_beside_its_folder_stays_a_still_in_either_order() {
    let file = |name: &str| (name.to_string(), 0);
    for (count, rest) in [(2, file("frame_0002.png")), (4, ("frame_[0002-0004].png".to_string(), 3))] {
        let dir = frames(&format!("beside-{count}"), count);
        // Another run of the folder is a sequence whatever happens to the first.
        for k in 1..=2 {
            std::fs::write(dir.join(format!("other_{k:04}.png")), b"").unwrap();
        }
        let frame = dir.join("frame_0001.png");
        for paths in [[dir.as_path(), frame.as_path()], [frame.as_path(), dir.as_path()]] {
            for alt in [false, true] {
                let (mut h, _) = harness();
                h.state_mut().session.importer = Some(Arc::new(Stills));
                drop_paths(&mut h, &paths, alt);
                finish_imports(&mut h);
                let mut want = if alt {
                    let frames = (1..=count).map(|k| file(&format!("frame_{k:04}.png")));
                    frames.chain([file("other_0001.png"), file("other_0002.png")]).collect()
                } else {
                    vec![file("frame_0001.png"), rest.clone(), ("other_[0001-0002].png".to_string(), 2)]
                };
                want.sort();
                assert_eq!(sorted_footage(&h), want, "{paths:?}, alt: {alt}");
                assert_eq!(h.state().dialog, None, "drops of stills don't ask");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A folder too deep to walk to the end says so, beside what it did import, instead of reading as
/// complete or as empty.
#[test]
fn a_dropped_folder_that_is_not_walked_to_the_end_says_so() {
    let dir = drop_dir("deep");
    let deep = (0..40).fold(dir.clone(), |d, _| d.join("d"));
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("bottom.png"), b"").unwrap();
    for top in [false, true] {
        if top {
            std::fs::write(dir.join("top.png"), b"").unwrap();
        }
        let (mut h, _) = harness();
        h.state_mut().session.importer = Some(Arc::new(Stills));
        drop_paths(&mut h, &[&dir], false);
        let status = h.state().ui.status.clone();
        assert!(status.contains("was not fully scanned") && !status.contains("No importable files"), "{status}");
        finish_imports(&mut h);
        assert_eq!(sorted_footage(&h), if top { vec![("top.png".to_string(), 0)] } else { vec![] });
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn illustrator_import_offers_and_applies_retain_layer_sizes() {
    let path = std::env::temp_dir().join(format!("effectcraft-retain-ui-{}.ai", std::process::id()));
    std::fs::write(&path, b"%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 120 80] /Contents 4 0 R >> endobj\n4 0 obj << >> stream\n1 0 0 rg 20 15 30 20 re f\nendstream endobj\n%%EOF").unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(effectcraft_host::session()));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "file.import", json!({"paths": [path]})).unwrap();
    h.run_steps(3);
    assert!(h.query_by_label("Import PDF / Illustrator File").is_some());
    click_id(&mut h, "form.field.importAs");
    h.get_by_label("Composition - Retain Layer Sizes").click();
    h.run_steps(2);
    click_id(&mut h, "form.ok");
    step_until(&mut h, |h| h.state().session.active_comp().is_some());
    let s = &h.state().session;
    let comp = s.active_comp().unwrap();
    assert_eq!((comp.width, comp.height), (120, 80));
    assert_eq!(comp.layers.len(), 1);
    let effectcraft_engine::project::LayerSource::Footage { item } = comp.layers[0].source else { panic!("footage") };
    let effectcraft_engine::project::ItemKind::Footage(f) = &s.project.item(item).unwrap().kind else { panic!("footage") };
    assert_eq!((f.width, f.height), (30, 20));
    assert!(f.layer.as_ref().unwrap().layer_size);
}

/// An After Effects project, written by File ▸ Export ▸ Adobe After Effects Project… to a folder of its
/// own: composition "Intro" with a solid.
fn aep_file(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ec-ui-aep-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("Intro.aep");
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Intro", "width": 320, "height": 180, "frameRate": 30, "duration": 2})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Backdrop", "color": "#204060"})).unwrap();
    s.execute("file.exportAep", json!({"path": path.to_string_lossy(), "allowLosses": true})).unwrap();
    path
}

/// The open composition is "Intro", in the folder named after the imported file.
fn intro_is_open_in_its_folder(h: &Harness<'_, EffectcraftApp>) {
    let s = &h.state().session;
    let comp = s.project.item(s.active_comp_id().expect("a composition is open")).unwrap();
    assert_eq!(comp.name, "Intro");
    let folder = s.project.item(comp.parent.expect("in a folder")).unwrap();
    assert_eq!(folder.name, "Intro.aep");
    assert!(matches!(folder.kind, effectcraft_engine::project::ItemKind::Folder));
}

/// Dropped After Effects projects import as File ▸ Import ▸ Adobe After Effects Project… does
/// (they were refused as unsupported footage): each in a folder named after its file, the last
/// one's composition open. With nothing lost, nothing is asked.
#[test]
fn dropped_after_effects_projects_import_and_open_their_composition() {
    let (mut h, _) = harness();
    let aep = aep_file("drop");
    h.event(Event::PointerMoved(rect(&h, "viewer.area").center()));
    h.step();
    let outro = aep.with_file_name("Outro.aep");
    std::fs::copy(&aep, &outro).unwrap();
    h.input_mut().dropped_files.push(Arc::new(Dropped(outro)));
    h.input_mut().dropped_files.push(Arc::new(Dropped(aep)));
    h.run_steps(3);
    assert_eq!(h.state().dialog, None, "nothing is lost, so nothing to ask");
    assert!(h.state().session.project.items.values().any(|i| i.name == "Outro.aep"), "the first project too");
    intro_is_open_in_its_folder(&h);
    assert_eq!(h.state().ui.status, "", "no errors");
}

/// File ▸ Import ▸ File… offers After Effects projects; a picked one imports as a project, and
/// the other files picked with it as footage.
#[test]
fn import_file_dialog_imports_a_picked_after_effects_project_with_the_other_files() {
    let (mut h, _) = harness();
    let aep = aep_file("pick");
    let still = aep.with_file_name("still.png");
    std::fs::write(&still, b"").unwrap();
    let offered = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = offered.clone();
    let picked = vec![aep.to_string_lossy().to_string(), still.to_string_lossy().to_string()];
    h.state_mut().session.importer = Some(Arc::new(Stills));
    h.state_mut().hooks.pick_files = Some(Box::new(move |exts: &[&str]| {
        *seen.lock().unwrap() = exts.iter().map(|e| e.to_string()).collect();
        picked.clone()
    }));
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "file.import", json!({})).unwrap();
    assert!(["aep", "aepx"].iter().all(|e| offered.lock().unwrap().iter().any(|o| o == e)), "{:?}", offered.lock().unwrap());
    step_until(&mut h, |h| footage_items(h).iter().any(|(n, _)| n == "still.png"));
    intro_is_open_in_its_folder(&h);
}

/// Footage dropped with an After Effects project goes to the Project panel only, also over the
/// Timeline: the project opens its own composition, which the footage does not join.
#[test]
fn footage_dropped_with_an_after_effects_project_stays_in_the_project_panel() {
    let (mut h, _) = harness();
    let aep = aep_file("with-footage");
    let still = aep.with_file_name("still.png");
    std::fs::write(&still, b"").unwrap();
    h.state_mut().session.importer = Some(Arc::new(Stills));
    h.event(Event::PointerMoved(rect(&h, "panel.Timeline").center()));
    h.step();
    h.input_mut().dropped_files.push(Arc::new(Dropped(still)));
    h.input_mut().dropped_files.push(Arc::new(Dropped(aep)));
    h.run_steps(3);
    step_until(&mut h, |h| footage_items(h).iter().any(|(n, _)| n == "still.png"));
    h.run_steps(2);
    intro_is_open_in_its_folder(&h);
    let s = &h.state().session;
    assert!(s.project.comps().all(|(_, c)| c.layers.iter().all(|l| l.name != "still.png")), "no composition got a still.png layer");
}

/// A dropped After Effects project with parts that cannot come over asks first (the losses
/// prompt). The projects dropped with it wait for the answer; the other files import meanwhile,
/// a Photoshop file with Default Drag Import As (one dialog at a time). Cancel skips only the
/// project it asks about; Import Anyway imports it.
#[test]
fn a_dropped_after_effects_project_with_losses_asks_first() {
    let (mut h, _) = harness();
    let intro = aep_file("losses");
    let lossy = intro.with_file_name("Synthetic.aep");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../aep/tests/fixtures/synthetic.aep"), &lossy).unwrap();
    h.state_mut().session.importer = Some(Arc::new(Gated { started: AtomicUsize::new(0), allow: Arc::new(AtomicUsize::new(usize::MAX)) }));
    h.state_mut().session.prefs.import.drag_import_as = "footage".into();
    for path in [lossy.clone(), intro.clone(), intro.with_file_name("Layers.PSD"), intro.with_file_name("still.png")] {
        h.input_mut().dropped_files.push(Arc::new(Dropped(path)));
    }
    h.run_steps(3);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::AepLosses), "the drop asks first");
    assert_eq!(h.state_mut().dialog_state_mut().aep_losses.queue, [intro.to_string_lossy().to_string()], "the other project waits");
    let named = |h: &Harness<'_, EffectcraftApp>, name: &str| h.state().session.project.items.values().any(|i| i.name == name);
    assert!(!named(&h, "Synthetic.aep") && !named(&h, "Intro.aep"), "no project imported before the answer");
    step_until(&mut h, |h| ["Layers.PSD", "still.png"].iter().all(|n| footage_items(h).iter().any(|(f, _)| f == n)));
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::AepLosses), "the footage did not replace the prompt");

    click_id(&mut h, "dialog.aepLosses.cancel");
    h.run_steps(2);
    assert_eq!(h.state().dialog, None);
    assert!(!named(&h, "Synthetic.aep"), "Cancel skips the project it asked about");
    intro_is_open_in_its_folder(&h);

    h.input_mut().dropped_files.push(Arc::new(Dropped(lossy)));
    h.run_steps(3);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::AepLosses));
    click_id(&mut h, "dialog.aepLosses.continue");
    h.run_steps(2);
    assert_eq!(h.state().dialog, None);
    assert!(named(&h, "Synthetic.aep"), "Import Anyway imports it");
}

/// An After Effects project with nothing lost imports at once, so a Photoshop file dropped with
/// it still asks how to import it (Import Photoshop File).
#[test]
fn a_photoshop_file_dropped_with_an_after_effects_project_still_asks() {
    let (mut h, _) = harness();
    h.state_mut().session.importer = Some(Arc::new(Gated { started: AtomicUsize::new(0), allow: Arc::new(AtomicUsize::new(usize::MAX)) }));
    let aep = aep_file("with-psd");
    h.input_mut().dropped_files.push(Arc::new(Dropped(aep.with_file_name("Layers.PSD"))));
    h.input_mut().dropped_files.push(Arc::new(Dropped(aep)));
    h.run_steps(2);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::Form), "Import Photoshop File asks");
}

/// A dropped file that is not an After Effects project reports why, changes nothing, and the
/// other files of the drop still import.
#[test]
fn a_corrupt_dropped_after_effects_project_reports_and_keeps_the_other_files() {
    let (mut h, _) = harness();
    let dir = aep_file("corrupt").parent().unwrap().to_path_buf();
    let broken = dir.join("Broken.aep");
    std::fs::write(&broken, b"not an After Effects project").unwrap();
    let still = dir.join("still.png");
    std::fs::write(&still, b"").unwrap();
    h.state_mut().session.importer = Some(Arc::new(Stills));
    let comp = h.state().session.active_comp_id();
    h.input_mut().dropped_files.push(Arc::new(Dropped(broken)));
    h.input_mut().dropped_files.push(Arc::new(Dropped(still)));
    h.run_steps(3);
    step_until(&mut h, |h| footage_items(h).iter().any(|(n, _)| n == "still.png"));
    let status = h.state().ui.status.clone();
    assert!(status.contains("Broken.aep"), "the error names the file: {status}");
    assert!(!h.state().session.project.items.values().any(|i| i.name == "Broken.aep"));
    assert_eq!(h.state().session.active_comp_id(), comp, "the open composition stays");
}
