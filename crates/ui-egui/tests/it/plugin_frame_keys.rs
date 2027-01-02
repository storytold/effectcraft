//! The viewer's disk-cache keys follow the plug-in effects that are registered.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use effectcraft_engine::Session;
use effectcraft_engine::effects::plugin::{EffectPlugin, PluginFrame, PluginManifest, PluginParams, register_plugin};
use effectcraft_engine::project::{GroupKind, build::Ids};
use effectcraft_engine::render::{RenderOpts, disk_cache};
use effectcraft_ui_egui::frames::{FrameKey, Frames, RemoteDone, RemoteFrames, RemoteJob, RenderSource, opts_hash};
use serde_json::json;

const ID: &str = "org.test.ui.registered-later";

struct Red(PluginManifest);

impl EffectPlugin for Red {
    fn manifest(&self) -> &PluginManifest {
        &self.0
    }

    fn render(&self, frame: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
        frame.pixels.fill([1.0, 0.0, 0.0, 1.0]);
        Ok(())
    }
}

/// A disk cache that holds the frame of one key.
#[derive(Default)]
struct OneKey(Mutex<Option<u128>>);

impl RemoteFrames for OneKey {
    fn slots(&self) -> usize {
        0
    }

    fn start(&self, _: RemoteJob, _: RemoteDone) {}

    fn disk(&self) -> bool {
        true
    }

    fn disk_contains(&self, key: u128) -> bool {
        *self.0.lock().unwrap() == Some(key)
    }
}

fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// An effect that registers changes the key of the comps that draw it, and no edit tells: the key
/// worked out before (or while it registered, after the viewers' frames were purged) isn't used
/// for the same revision any more.
#[test]
fn a_frame_key_worked_out_before_a_plugin_registered_is_not_used_after_it() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 16, "height": 16, "duration": 1})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#0000ff", "width": 16, "height": 16})).unwrap();
    let comp = s.active_comp_id().unwrap();
    let p = Arc::make_mut(&mut s.project);
    let mut next = p.next_id;
    let mut g = Ids(&mut next).group(ID, "Red");
    g.kind = GroupKind::Effect { effect: ID.into() };
    p.next_id = next;
    p.comp_mut(comp).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(g.into());

    let disk = Arc::new(OneKey::default());
    let mut frames = Frames::default();
    frames.set_remote(Some(disk.clone()));
    let src = RenderSource {
        project: s.project.clone(),
        footage: s.footage.clone(),
        expr: None,
        layer_cache: Arc::default(),
        gpu: None,
        gpu_display: false,
        disk: None,
    };
    let opts = RenderOpts::default();
    let base = FrameKey { revision: 1, content: 1, comp: comp.0, frame: 0, scale: 1000, view: 0, opts: opts_hash(&opts) };
    let on_disk = || !frames.disk_frames(&src, &base, 0..1, &opts).is_empty();
    let key = || disk_cache::frame_key(disk_cache::comp_content_key(&s.project, comp), 0, base.scale, base.view ^ opts_hash(&opts));

    let without = key();
    *disk.0.lock().unwrap() = Some(without);
    wait("the key is worked out in the background", on_disk);

    let m = PluginManifest {
        api: 2,
        id: ID.into(),
        name: "Red".into(),
        category: "Test Plug-ins".into(),
        version: "1".into(),
        author: String::new(),
        description: String::new(),
        params: vec![],
    };
    register_plugin(Arc::new(Red(m))).unwrap();

    assert!(!on_disk(), "the frame made without the effect");
    let with = key();
    assert_ne!(with, without);
    *disk.0.lock().unwrap() = Some(with);
    wait("the frame made with the effect", on_disk);
}
