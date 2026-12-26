//! Scrubbing the Footage panel's ruler doesn't stall the interface: the panel reads frames off
//! the UI thread at the size it shows them, calls off reads a later scrub step replaces, and keeps
//! the previous frame up while the next one is read (egui_kittest, texture uploads captured, a
//! source that tags every frame with its index and can hold reads at a gate).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

use effectcraft_engine::Session;
use effectcraft_engine::project::{Footage, FootageKind, ItemId, ItemKind};
use effectcraft_engine::render::{FloatCurve, FootageSource};
use effectcraft_engine::time::FrameRate;
use effectcraft_render::Image;
use effectcraft_time::Tick;
use effectcraft_ui_egui::EffectcraftApp;
use egui::{Pos2, Rect, pos2};
use egui_kittest::{Harness, TestRenderer};
use serde_json::json;

const FPS: f64 = 30.0;
const SECONDS: f64 = 2.0;
/// Green and blue of every frame's picture; red is its frame index.
const MARK: [u8; 2] = [200, 77];

pub(crate) fn index_of(t: Tick) -> i64 {
    (t.seconds() * FPS).round() as i64
}

#[derive(Clone)]
pub(crate) struct Read {
    pub(crate) thread: ThreadId,
    pub(crate) t: Tick,
    size: Option<(u32, u32)>,
    cancel: Option<Arc<AtomicBool>>,
    pub(crate) done: bool,
}

#[derive(Default)]
pub(crate) struct State {
    reads: Vec<Read>,
    open: bool,
    /// Gated reads still let through while the gate is shut, one each.
    permits: usize,
    /// Reads ignore their cancel flag, as still, EXR and image-sequence decodes do.
    deaf: bool,
    /// Gated reads in progress now, and the most there ever were at once.
    in_flight: usize,
    pub(crate) max_in_flight: usize,
    /// A frame whose read panics off the UI thread, as a decoder can on a damaged file.
    panics_at: Option<i64>,
    /// The gate holds reads of time zero too.
    gate_zero: bool,
}

/// A source whose frames are a flat colour naming their index. Reads past time zero made off
/// `ui` (the thread running the egui frames) wait at a gate until it opens or they are called
/// off; reads on `ui` never wait, as that would hang the test.
pub(crate) struct Probe {
    pub(crate) ui: ThreadId,
    pub(crate) state: Mutex<State>,
    changed: Condvar,
}

thread_local! {
    static CANCEL: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

impl Probe {
    fn read(&self, t: Tick, size: Option<(u32, u32)>) -> Option<Arc<Image>> {
        let thread = std::thread::current().id();
        let cancel = CANCEL.with(|c| c.borrow().clone());
        let mut s = self.state.lock().unwrap();
        let n = s.reads.len();
        s.reads.push(Read { thread, t, size, cancel: cancel.clone(), done: false });
        self.changed.notify_all();
        let deaf = s.deaf;
        let called_off = || !deaf && cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst));
        let gated = thread != self.ui && (t > Tick::ZERO || s.gate_zero);
        if gated {
            s.in_flight += 1;
            s.max_in_flight = s.max_in_flight.max(s.in_flight);
            // Polls the cancel flag at the gate, as a decode does between packets.
            while !s.open && s.permits == 0 && !called_off() {
                s = self.changed.wait_timeout(s, Duration::from_millis(5)).unwrap().0;
            }
            if !s.open && !called_off() {
                s.permits -= 1;
            }
            s.in_flight -= 1;
        }
        s.reads[n].done = true;
        self.changed.notify_all();
        let panics = thread != self.ui && s.panics_at == Some(index_of(t));
        drop(s);
        assert!(!panics, "the decoder panics on frame {}", index_of(t));
        if called_off() {
            return None;
        }
        let px = [index_of(t) as f32 / 255.0, MARK[0] as f32 / 255.0, MARK[1] as f32 / 255.0, 1.0];
        Some(Arc::new(Image::filled(16, 9, px)))
    }

    pub(crate) fn reads(&self) -> Vec<Read> {
        self.state.lock().unwrap().reads.clone()
    }

    pub(crate) fn open(&self) {
        self.state.lock().unwrap().open = true;
        self.changed.notify_all();
    }

    /// Let `n` more gated reads through the shut gate.
    pub(crate) fn release(&self, n: usize) {
        self.state.lock().unwrap().permits += n;
        self.changed.notify_all();
    }

    /// Wait (bounded, so a failure can't hang) until some read changes.
    pub(crate) fn wait_change(&self) {
        let s = self.state.lock().unwrap();
        drop(self.changed.wait_timeout(s, Duration::from_millis(20)).unwrap());
    }

    /// Wait (bounded) until the reads so far satisfy `done`, without stepping the interface.
    pub(crate) fn wait_for(&self, done: impl Fn(&[Read]) -> bool) -> bool {
        let mut s = self.state.lock().unwrap();
        for _ in 0..100 {
            if done(&s.reads) {
                return true;
            }
            s = self.changed.wait_timeout(s, Duration::from_millis(20)).unwrap().0;
        }
        done(&s.reads)
    }
}

impl FootageSource for Probe {
    fn frame(&self, _: ItemId, _: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.read(t, None)
    }
    fn frame_at_size(&self, _: ItemId, _: &Footage, t: Tick, w: u32, h: u32) -> Option<Arc<Image>> {
        self.read(t, Some((w, h)))
    }
    fn frame_with(&self, _: ItemId, _: &Footage, t: Tick, size: Option<(u32, u32)>, _: FloatCurve) -> Option<Arc<Image>> {
        self.read(t, size)
    }
    fn cancellable(&self, cancel: &Arc<AtomicBool>, f: &mut dyn FnMut()) {
        let outer = CANCEL.with(|c| c.replace(Some(cancel.clone())));
        f();
        CANCEL.with(|c| *c.borrow_mut() = outer);
    }
}

type Images = Rc<RefCell<HashMap<egui::TextureId, egui::ColorImage>>>;

struct Capture(Images);

impl TestRenderer for Capture {
    fn handle_delta(&mut self, delta: &mut egui::TexturesDelta) {
        for (id, ops) in std::mem::take(&mut delta.set) {
            for op in ops {
                let egui::ImageData::Color(image) = op.image;
                if op.pos.is_none() && image.size[0] <= 256 && image.size[1] <= 256 {
                    self.0.borrow_mut().insert(id, (*image).clone());
                }
            }
        }
        for id in std::mem::take(&mut delta.free) {
            self.0.borrow_mut().remove(&id);
        }
    }

    fn render(&mut self, _: &egui::Context, _: &egui::FullOutput) -> Result<image::RgbaImage, String> {
        Err("Texture inspection only".into())
    }
}

pub(crate) struct Panel {
    pub(crate) h: Harness<'static, EffectcraftApp>,
    pub(crate) probe: Arc<Probe>,
    images: Images,
}

/// A 4K movie opened into the Footage panel of a 1600 × 1000 window.
fn panel() -> Panel {
    panel_at(None)
}

/// [`panel`], its harness stepping the clock by `step_dt` seconds a frame (kittest's own if `None`).
pub(crate) fn panel_at(step_dt: Option<f32>) -> Panel {
    let probe = Arc::new(Probe { ui: std::thread::current().id(), state: Mutex::default(), changed: Condvar::new() });
    let mut s = Session { footage: probe.clone(), ..Default::default() };
    let footage = Footage {
        kind: FootageKind::Video,
        path: "clip.mp4".into(),
        width: 3840,
        height: 2160,
        has_video: true,
        duration: Tick::from_seconds_f64(SECONDS),
        frame_rate: FrameRate::FPS_30,
        ..Default::default()
    };
    let clip = Arc::make_mut(&mut s.project).add_item("Clip", Default::default(), None, ItemKind::Footage(footage));
    s.execute("footage.open", json!({"item": clip.0})).unwrap();
    let images = Images::default();
    let mut b = Harness::builder().with_size(egui::vec2(1600.0, 1000.0));
    if let Some(dt) = step_dt {
        b = b.with_step_dt(dt);
    }
    let h = b.with_context_setup(effectcraft_ui_egui::framework::install_headless).renderer(Capture(images.clone())).build_eframe(|_| EffectcraftApp::new(s));
    let mut p = Panel { h, probe, images };
    p.until(|p| p.shown() == Some(0));
    p
}

fn textures(shape: &egui::Shape, out: &mut Vec<(egui::TextureId, Rect)>) {
    match shape {
        egui::Shape::Vec(v) => v.iter().for_each(|s| textures(s, out)),
        egui::Shape::PaintChunk(c) => c.iter().for_each(|c| textures(&c.shape, out)),
        s if s.texture_id() != egui::TextureId::default() => out.push((s.texture_id(), s.visual_bounding_rect())),
        _ => {}
    }
}

impl Panel {
    fn rect(&self, id: &str) -> Rect {
        let e = self.h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
        Rect::from_min_size(pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3]))
    }

    /// The panel's picture area: between its title strip and its ruler.
    fn area(&self) -> Rect {
        let (title, ruler) = (self.rect("footage.title"), self.rect("footage.ruler"));
        Rect::from_min_max(pos2(title.min.x, title.max.y), pos2(title.max.x, ruler.min.y))
    }

    /// The frame index of the picture the panel paints, from its texture's colour.
    pub(crate) fn shown(&self) -> Option<i64> {
        let area = self.area();
        let mut found = Vec::new();
        for c in &self.h.output().shapes {
            textures(&c.shape, &mut found);
        }
        let images = self.images.borrow();
        found.into_iter().filter(|(_, r)| area.intersects(*r)).find_map(|(id, _)| {
            let img = images.get(&id)?;
            let [r, g, b, _] = img.pixels[(img.size[1] / 2) * img.size[0] + img.size[0] / 2].to_array();
            ([g, b] == MARK).then_some(r as i64)
        })
    }

    pub(crate) fn time(&self) -> Tick {
        self.h.state().session.state.footage_panel.as_ref().map(|v| v.time).unwrap()
    }

    /// The point on the ruler for frame `i` (a quarter frame in, so it snaps to `i`).
    pub(crate) fn at(&self, i: i64) -> Pos2 {
        let r = self.rect("footage.ruler");
        pos2(r.min.x + ((i as f64 + 0.25) / (FPS * SECONDS)) as f32 * r.width(), r.center().y)
    }

    /// Step the interface until `done` holds, letting background reads land between steps.
    pub(crate) fn until(&mut self, done: impl Fn(&Panel) -> bool) {
        for _ in 0..500 {
            self.h.step();
            if done(self) {
                return;
            }
            self.probe.wait_change();
        }
        panic!("the panel never got there: shows {:?} at frame {}", self.shown(), index_of(self.time()));
    }
}

#[test]
fn scrubbing_never_reads_frames_on_the_ui_thread() {
    let mut p = panel();
    p.probe.open();
    let (from, to) = (p.at(10), p.at(40));
    crate::support::drag_handle(&mut p.h, from, to);
    let last = index_of(p.time());
    p.until(|p| p.shown() == Some(last));
    let reads = p.probe.reads();
    let on_ui: Vec<i64> = reads.iter().filter(|r| r.thread == p.probe.ui).map(|r| index_of(r.t)).collect();
    assert!(on_ui.is_empty(), "frames read on the UI thread, which stalls it: {on_ui:?} of {} reads", reads.len());
}

#[test]
fn scrubbing_reads_frames_no_larger_than_the_panel_shows_them() {
    let mut p = panel();
    p.probe.open();
    let (from, to) = (p.at(10), p.at(40));
    crate::support::drag_handle(&mut p.h, from, to);
    let last = index_of(p.time());
    p.until(|p| p.shown() == Some(last));
    let px = p.area().size() * p.h.ctx.pixels_per_point();
    // (frames past zero: the Project panel's thumbnail reads the first frame at its own size)
    let reads: Vec<_> = p.probe.reads().into_iter().filter(|r| r.t > Tick::ZERO).collect();
    assert!(!reads.is_empty(), "the scrub read no frames");
    for r in &reads {
        let fits = r.size.is_some_and(|(w, h)| w as f32 <= px.x && h as f32 <= px.y);
        assert!(fits, "frame {} read at {:?} (None: the whole 3840 × 2160 frame) for a {px:?} picture", index_of(r.t), r.size);
    }
}

#[test]
fn scrubbing_on_calls_off_the_read_in_progress_and_shows_the_last_frame() {
    let mut p = panel();
    let (from, mid, to) = (p.at(10), p.at(25), p.at(40));
    crate::support::pointer(&mut p.h, from, Some(true));
    crate::support::pointer(&mut p.h, mid, None);
    let first = index_of(p.time());
    assert!(first > 0, "the drag didn't move the time");
    p.until(|p| p.probe.reads().iter().any(|r| index_of(r.t) == first));
    crate::support::pointer(&mut p.h, to, None);
    crate::support::pointer(&mut p.h, to, Some(false));
    let last = index_of(p.time());
    assert_ne!(first, last, "the drag didn't move the time");
    let superseded: Vec<Read> = p.probe.reads().into_iter().filter(|r| r.t > Tick::ZERO && index_of(r.t) != last).collect();
    assert!(!superseded.is_empty(), "no read started for the frames scrubbed past");
    for r in &superseded {
        let off = r.cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst));
        assert!(off, "the read of frame {} wasn't called off when the scrub moved on to frame {last} (cancel flag: {:?})", index_of(r.t), r.cancel);
    }
    p.probe.open();
    p.until(|p| p.probe.reads().iter().all(|r| r.done));
    p.until(|p| p.shown() == Some(last));
}

#[test]
fn scrubbing_keeps_the_previous_frame_up_while_the_next_is_read() {
    let mut p = panel();
    let at = p.at(30);
    crate::support::click_at(&mut p.h, at);
    let next = index_of(p.time());
    p.until(|p| p.probe.reads().iter().any(|r| index_of(r.t) == next));
    let pending = p.probe.reads().iter().any(|r| index_of(r.t) == next && !r.done);
    assert!(pending, "no read of frame {next} is in progress: the panel read it before drawing (shows {:?})", p.shown());
    p.h.run_steps(4);
    assert_eq!(p.shown(), Some(0), "while frame {next} is read the panel must keep showing frame 0");
    p.probe.open();
    p.until(|p| p.shown() == Some(next));
}

#[test]
fn scrubbing_footage_that_reads_to_the_end_keeps_one_read_in_flight() {
    let mut p = panel();
    // Stills, EXR and image sequences decode to the end whatever the cancel flag says.
    p.probe.state.lock().unwrap().deaf = true;
    let from = p.at(10);
    crate::support::pointer(&mut p.h, from, Some(true));
    for i in [15, 20, 25, 30, 35, 40] {
        let at = p.at(i);
        crate::support::pointer(&mut p.h, at, None);
        let now = index_of(p.time());
        // Give a read of this frame, if the panel starts one, the chance to begin (bounded).
        for _ in 0..10 {
            if p.probe.reads().iter().any(|r| index_of(r.t) == now) {
                break;
            }
            p.h.step();
            p.probe.wait_change();
        }
    }
    let at = p.at(40);
    crate::support::pointer(&mut p.h, at, Some(false));
    let last = index_of(p.time());
    p.probe.open();
    p.until(|p| p.shown() == Some(last));
    let max = p.probe.state.lock().unwrap().max_in_flight;
    assert!(max <= 1, "{max} frame reads ran at once while scrubbing to frame {last}: reads that can't be called off piled up");
}

#[test]
fn a_read_that_panics_does_not_stop_later_reads() {
    let mut p = panel();
    p.probe.open();
    p.probe.state.lock().unwrap().panics_at = Some(20);
    let at = p.at(20);
    crate::support::click_at(&mut p.h, at);
    assert_eq!(index_of(p.time()), 20, "the click didn't land on frame 20");
    p.until(|p| p.probe.reads().iter().any(|r| index_of(r.t) == 20 && r.done));
    let at = p.at(35);
    crate::support::click_at(&mut p.h, at);
    let next = index_of(p.time());
    p.until(|p| p.shown() == Some(next));
}

/// Replace the panel's project with a copy (the same item ids), as opening another project does,
/// and show the item at time zero.
fn replace_with_same_items(p: &mut Panel) {
    let s = &mut p.h.state_mut().session;
    let item = s.state.footage_panel.as_ref().map(|v| v.item).unwrap();
    let project = (*s.project).clone();
    s.replace_project(project, None);
    s.execute("footage.open", json!({"item": item.0})).unwrap();
    s.execute("footage.setTime", json!({"frame": 0})).unwrap();
}

/// A frame of a closed project never shows in the next one: an item there with the same id shows
/// nothing of the old project while its own frame is read.
#[test]
fn a_replaced_project_shows_none_of_its_frames_in_the_next() {
    let mut p = panel();
    p.probe.open();
    let at = p.at(10);
    crate::support::click_at(&mut p.h, at);
    p.until(|p| p.shown() == Some(10));
    {
        let mut s = p.probe.state.lock().unwrap();
        s.open = false;
        s.gate_zero = true;
    }
    replace_with_same_items(&mut p);
    p.h.run_steps(4);
    assert_ne!(p.shown(), Some(10), "the closed project's frame shows under the next project's item");
    p.probe.open();
    p.until(|p| p.shown() == Some(0));
}

/// A read left from a closed project, whose decode doesn't stop when called off, doesn't hold up
/// the next project's first frame.
#[test]
fn a_read_left_from_a_replaced_project_does_not_hold_up_the_next() {
    let mut p = panel();
    p.probe.open();
    let at = p.at(10);
    crate::support::click_at(&mut p.h, at);
    p.until(|p| p.shown() == Some(10));
    {
        let mut s = p.probe.state.lock().unwrap();
        s.open = false;
        s.deaf = true;
    }
    let at = p.at(20);
    crate::support::click_at(&mut p.h, at);
    p.until(|p| p.probe.reads().iter().any(|r| index_of(r.t) == 20));
    replace_with_same_items(&mut p);
    p.until(|p| p.shown() == Some(0));
    p.probe.open();
}
