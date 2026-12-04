//! #4301: work counters (S0), layer keys (S1) and the precomp cache (S2).

use effectcraft_color::Label;
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::build;
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid};
use effectcraft_time::{FrameRate, Tick};

use super::{add_effect_200, assert_same, setup, solid};
use crate::memory::work::{Work, WorkCounts};
use crate::{Image, LayerCache, NoFootage, RenderOpts, Renderer};

fn s(x: f64) -> Tick {
    Tick::from_seconds_f64(x)
}

/// One frame rendered with its own work counters (and `cache`, if any).
fn counted(p: &Project, cid: ItemId, t: Tick, cache: Option<&LayerCache>) -> (Image, WorkCounts) {
    let w = Work::new();
    let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
    r.cache = cache;
    r.work = Some(&w);
    let img = r.comp_frame(cid, t);
    (img, w.counts())
}

/// S0: an empty comp does one frame's work (its canvas) and looks nothing up; a fixed
/// two-layer comp misses both layers on its first frame and hits them on the next, which makes
/// no layer buffer, only its canvas.
#[test]
fn work_counters_count_one_render() {
    let (p, cid, _) = setup();
    let (_, w) = counted(&p, cid, Tick::ZERO, None);
    assert_eq!((w.frames, w.buffers, w.hits, w.misses, w.nested), (1, 1, 0, 0, 0), "empty comp: {w:?}");

    let (mut p, cid, comp) = setup();
    let a = solid(&mut p, &comp, [1.0, 0.0, 0.0], 50, 50);
    let b = solid(&mut p, &comp, [0.0, 1.0, 0.0], 60, 40);
    p.comp_mut(cid).unwrap().layers = vec![a, b].into();
    let cache = LayerCache::default();
    let (_, first) = counted(&p, cid, Tick::ZERO, Some(&cache));
    assert_eq!(first.hits, 0, "{first:?}");
    assert!(first.misses >= 2 && first.buffers > 1, "both layers are made: {first:?}");
    let (_, second) = counted(&p, cid, Tick::ZERO, Some(&cache));
    assert_eq!(second.misses, 0, "{second:?}");
    assert!(second.hits >= 2, "{second:?}");
    assert_eq!(second.buffers, 1, "only the canvas is allocated: {second:?}");
}

/// The key of layer 0 of `cid` at `t`.
fn key(p: &Project, cid: ItemId, t: Tick) -> Option<u64> {
    let c = p.comp(cid).unwrap();
    crate::cache::layer_key(&crate::EvalCtx::new(p, cid, c, t), &c.layers[0], 1.0, false, false)
}

fn tinted() -> (Project, ItemId) {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, [0.2, 0.3, 0.4], 200, 100);
    add_effect_200(&mut p, &mut l, "ec.color.tint", &[("white", Value::Color([1.0, 0.5, 0.0, 1.0]))]);
    p.comp_mut(cid).unwrap().layers.push(l);
    (p, cid)
}

fn set_white(p: &mut Project, cid: ItemId, v: [f64; 4]) {
    p.comp_mut(cid).unwrap().layers[0].props.prop_mut("effects/#1/white").unwrap().value = Value::Color(v);
}

/// S1: equal content gives equal keys; a changed property gives another key, and changing it
/// back gives the first key again (the memo of the layer's static structure is never stale: an
/// edit makes a new layer, which is hashed anew).
#[test]
fn layer_keys_follow_content_through_edits() {
    let (mut p, cid) = tinted();
    let (q, qid) = tinted();
    let k = key(&p, cid, Tick::ZERO).unwrap();
    assert_eq!(Some(k), key(&q, qid, Tick::ZERO), "the same content");
    assert_eq!(Some(k), key(&p, cid, s(1.0)), "a static layer keeps its key");
    set_white(&mut p, cid, [0.0, 0.5, 1.0, 1.0]);
    let edited = key(&p, cid, Tick::ZERO).unwrap();
    assert_ne!(edited, k, "an edited effect parameter");
    assert_eq!(Some(edited), key(&p, cid, Tick::ZERO), "asked again");
    set_white(&mut p, cid, [1.0, 0.5, 0.0, 1.0]);
    assert_eq!(Some(k), key(&p, cid, Tick::ZERO), "edited back");
    // The layer's transform is applied later: not in the key.
    p.comp_mut(cid).unwrap().layers[0].props.prop_mut("transform/position").unwrap().value = Value::Vec3([10.0, 20.0, 0.0]);
    assert_eq!(Some(k), key(&p, cid, Tick::ZERO), "transform is not in the key");
}

/// S1: a property animated elsewhere but constant over a span keeps one key across the span,
/// and changes it where its value does.
#[test]
fn a_held_value_keeps_one_key_across_its_span() {
    let (mut p, cid) = tinted();
    let white = [1.0, 0.5, 0.0, 1.0];
    p.comp_mut(cid).unwrap().layers[0].props.prop_mut("effects/#1/white").unwrap().keys = vec![
        Keyframe::new(Tick::ZERO, Value::Color(white)),
        Keyframe::new(s(1.0), Value::Color(white)),
        Keyframe::new(s(2.0), Value::Color([0.0, 0.0, 1.0, 1.0])),
    ];
    let held = key(&p, cid, s(0.2));
    assert!(held.is_some());
    assert_eq!(held, key(&p, cid, s(0.8)), "held span");
    assert_ne!(held, key(&p, cid, s(1.5)), "moving");
}

/// An outer comp drawing an inner comp (one solid, moving if `animated`) through one precomp
/// layer per entry of `starts` (its start time); the outer and inner comps' ids.
fn with_precomp(starts: &[f64], color: [f32; 3], animated: bool) -> (Project, ItemId, ItemId) {
    let mut p = Project::default();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc32;
    let outer = Comp::new(100, 100, FrameRate::FPS_30, s(4.0));
    let mut inner = Comp::new(100, 100, FrameRate::FPS_30, s(4.0));
    let sid = p.add_item("S", Label::Red, None, ItemKind::Solid(Solid { color, width: 20, height: 20, pixel_aspect: 1.0 }));
    let mut l = build::layer(&mut p, &inner, "S", LayerSource::Solid { item: sid }, (20, 20), None);
    if animated {
        l.props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Vec3([10.0, 50.0, 0.0])), Keyframe::new(s(2.0), Value::Vec3([90.0, 50.0, 0.0]))];
    }
    inner.layers.push(l);
    let iid = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));
    let cid = p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(outer.clone().into()));
    for (i, &start) in starts.iter().enumerate() {
        let mut pre = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: iid }, (100, 100), None);
        pre.start_time = s(start);
        pre.in_point = pre.in_point.min(s(start));
        pre.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0 + 10.0 * i as f64, 50.0, 0.0]);
        p.comp_mut(cid).unwrap().layers.push(pre);
    }
    (p, cid, iid)
}

/// The same outer comp with every precomp layer drawing a copy of its own of the inner comp:
/// nothing can be shared; the reference for the pixels.
fn unshared(p: &Project, cid: ItemId, iid: ItemId) -> Project {
    let mut q = p.clone();
    let inner = q.comp(iid).unwrap().clone();
    let n = q.comp(cid).unwrap().layers.len();
    for i in 0..n {
        let copy = q.add_item("Copy", Label::Sandstone, None, ItemKind::Comp(inner.clone().into()));
        q.comp_mut(cid).unwrap().layers[i].source = LayerSource::Comp { item: copy };
    }
    q
}

/// S2: an animated precomp drawn by two layers at the same time renders once per frame, and
/// its pixels are those of two separate copies; at two different times it renders twice.
#[test]
fn a_precomp_used_twice_renders_once_per_frame() {
    let (p, cid, iid) = with_precomp(&[0.0, 0.0], [1.0, 1.0, 1.0], true);
    let reference = unshared(&p, cid, iid);
    for t in [s(0.0), s(0.5)] {
        let (img, w) = counted(&p, cid, t, None);
        assert_eq!((w.nested, w.nested_hits), (1, 1), "{w:?}");
        let (want, uw) = counted(&reference, cid, t, None);
        assert_eq!(uw.nested, 2, "copies are not shared");
        assert_same(&img, &want, "shared precomp");
    }
    let (p, cid, iid) = with_precomp(&[0.0, -0.5], [1.0, 1.0, 1.0], true);
    let (img, w) = counted(&p, cid, s(0.5), None);
    assert_eq!(w.nested, 2, "two local times: {w:?}");
    assert_same(&img, &counted(&unshared(&p, cid, iid), cid, s(0.5), None).0, "offset instances");
}

/// S2: a static precomp renders once for the whole span with a layer cache, its pixels those of
/// a render without one; an edit inside it renders it again, with the new pixels; an animated
/// layer inside makes it render every frame.
#[test]
fn a_static_precomp_renders_once_across_frames() {
    let (mut p, cid, iid) = with_precomp(&[0.0], [0.2, 0.9, 0.4], false);
    // The precomp layer itself moves: only the nested frame is static.
    p.comp_mut(cid).unwrap().layers[0].props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([30.0, 50.0, 0.0])), Keyframe::new(s(2.0), Value::Vec3([70.0, 50.0, 0.0]))];
    let cache = LayerCache::default();
    let mut nested = 0;
    for t in [s(0.0), s(0.5), s(1.0)] {
        let (img, w) = counted(&p, cid, t, Some(&cache));
        nested += w.nested;
        assert_same(&img, &counted(&p, cid, t, None).0, "cached against uncached");
    }
    assert_eq!(nested, 1, "one render for the span");
    let LayerSource::Solid { item } = p.comp(iid).unwrap().layers[0].source else { panic!() };
    let ItemKind::Solid(sol) = &mut p.item_mut(item).unwrap().kind else { panic!() };
    sol.color = [0.9, 0.1, 0.1];
    let (img, w) = counted(&p, cid, s(0.5), Some(&cache));
    assert_eq!(w.nested, 1, "an edited solid inside renders again");
    assert_same(&img, &counted(&p, cid, s(0.5), None).0, "after the edit");
    p.comp_mut(iid).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(100.0)), Keyframe::new(s(2.0), Value::Scalar(20.0))];
    let (a, w0) = counted(&p, cid, s(0.5), Some(&cache));
    let (_, w1) = counted(&p, cid, s(0.5), Some(&cache));
    assert_eq!((w0.nested, w1.nested), (1, 1), "an animated precomp renders every frame");
    assert_same(&a, &counted(&p, cid, s(0.5), None).0, "animated inside");
}

/// S2: two requests for one key at once cause one render; the second waits for the first.
#[test]
fn concurrent_requests_for_one_key_render_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let cache = Arc::new(LayerCache::default());
    let renders = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(std::sync::Barrier::new(2));
    let run = |cache: Arc<LayerCache>, renders: Arc<AtomicUsize>, gate: Arc<std::sync::Barrier>| {
        std::thread::spawn(move || {
            gate.wait();
            if cache.get(7).is_some() {
                return;
            }
            let make = || {
                renders.fetch_add(1, Ordering::SeqCst);
                // (long enough for the other request to arrive while this one renders)
                std::thread::sleep(std::time::Duration::from_millis(100));
                Arc::new(effectcraft_effects::Buf { img: Image::new(4, 4), offset: [0.0; 2], scale: 1.0 })
            };
            match cache.claim(7) {
                crate::cache::Claim::Owner(guard) => {
                    cache.insert(7, make(), Default::default());
                    drop(guard);
                }
                crate::cache::Claim::Waited => assert!(cache.get(7).is_some(), "the first render's buffer"),
                crate::cache::Claim::Alone => {
                    cache.insert(7, make(), Default::default());
                }
            }
        })
    };
    let a = run(cache.clone(), renders.clone(), gate.clone());
    let b = run(cache.clone(), renders.clone(), gate.clone());
    a.join().unwrap();
    b.join().unwrap();
    assert_eq!(renders.load(Ordering::SeqCst), 1);
}

/// S2: a thread that owns one key's render never waits for another key: the render it owns may
/// be what that key's owner is waiting for.
#[test]
fn an_owner_never_waits() {
    let cache = std::sync::Arc::new(LayerCache::default());
    let (release_tx, release) = std::sync::mpsc::channel::<()>();
    let (ready_tx, ready) = std::sync::mpsc::channel::<()>();
    let c = cache.clone();
    let other = std::thread::spawn(move || {
        let guard = c.claim(2);
        assert!(matches!(guard, crate::cache::Claim::Owner(_)));
        ready_tx.send(()).unwrap();
        release.recv().unwrap();
        drop(guard);
    });
    ready.recv().unwrap();
    let mine = cache.claim(1);
    assert!(matches!(mine, crate::cache::Claim::Owner(_)));
    assert!(matches!(cache.claim(2), crate::cache::Claim::Alone), "owning key 1, no wait for key 2");
    drop(mine);
    release_tx.send(()).unwrap();
    other.join().unwrap();
}

/// A 200×100 comp of `layers` solids, top first: (colour, width, height, opacity %).
fn solids(layers: &[([f32; 3], u32, u32, f64)]) -> (Project, ItemId) {
    let (mut p, cid, comp) = setup();
    let mut built = Vec::new();
    for &(c, w, h, opacity) in layers {
        let mut l = solid(&mut p, &comp, c, w, h);
        l.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(opacity);
        built.push(l);
    }
    p.comp_mut(cid).unwrap().layers = built.into();
    (p, cid)
}

/// #4301 hidden layers: under a layer that covers the frame at full opacity the layers below
/// are not drawn, and the frame is the one the layers above and the cover make alone.
#[test]
fn layers_under_a_full_frame_opaque_layer_are_not_drawn() {
    let (p, cid) =
        solids(&[([0.0, 0.0, 1.0], 50, 50, 50.0), ([0.0, 1.0, 0.0], 200, 100, 100.0), ([1.0, 0.0, 0.0], 200, 100, 100.0), ([1.0, 1.0, 0.0], 80, 80, 100.0)]);
    let (img, w) = counted(&p, cid, Tick::ZERO, None);
    assert_eq!(w.hidden, 2, "the two layers under the green cover: {w:?}");
    let (q, qid) = solids(&[([0.0, 0.0, 1.0], 50, 50, 50.0), ([0.0, 1.0, 0.0], 200, 100, 100.0)]);
    assert_same(&img, &counted(&q, qid, Tick::ZERO, None).0, "the same frame without the hidden layers");
}

/// #4301 hidden layers: a cover that lets anything through (less than full opacity, or not
/// the whole frame) hides nothing, and the frame is unchanged.
#[test]
fn a_layer_that_does_not_cover_hides_nothing() {
    for (opacity, w, h) in [(99.0, 200, 100), (100.0, 199, 100)] {
        let (p, cid) = solids(&[([0.0, 1.0, 0.0], w, h, opacity), ([1.0, 0.0, 0.0], 200, 100, 100.0)]);
        let (img, work) = counted(&p, cid, Tick::ZERO, None);
        assert_eq!(work.hidden, 0, "opacity {opacity}, {w}×{h}");
        let corner = img.get(199, 99);
        assert!(corner[0] > 0.0, "the red layer shows through: {corner:?}");
    }
}

/// #4301 hidden layers: a precomp tried as a cover that turns out not to cover is not rendered
/// twice (the try keeps its nested frame for the frame).
#[test]
fn a_precomp_tried_as_a_cover_renders_once() {
    let (mut p, cid, _) = with_precomp(&[0.0], [1.0, 1.0, 1.0], true);
    let comp = p.comp(cid).unwrap().clone();
    let under = solid(&mut p, &comp, [1.0, 0.0, 0.0], 100, 100);
    p.comp_mut(cid).unwrap().layers.push(under);
    let (img, w) = counted(&p, cid, s(0.5), None);
    assert_eq!((w.hidden, w.nested), (0, 1), "a 20 px solid inside covers nothing: {w:?}");
    assert!(img.get(2, 2)[0] > 0.99, "the red layer shows");
}

/// A solid with two Tint effects; the second one's White keyframed when `animated`.
fn two_tints(animated: bool) -> (Project, ItemId) {
    let (mut p, cid) = tinted();
    let mut l = p.comp(cid).unwrap().layers[0].clone();
    add_effect_200(&mut p, &mut l, "ec.color.tint", &[("white", Value::Color([0.2, 0.9, 0.4, 1.0]))]);
    if animated {
        l.props.prop_mut("effects/#2/white").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Color([0.2, 0.9, 0.4, 1.0])), Keyframe::new(s(1.0), Value::Color([0.9, 0.1, 0.4, 1.0]))];
    }
    p.comp_mut(cid).unwrap().layers[0] = l;
    (p, cid)
}

fn input_key_of(p: &Project, cid: ItemId, t: Tick, effects: usize) -> Option<u64> {
    let c = p.comp(cid).unwrap();
    crate::cache::input_key(&crate::EvalCtx::new(p, cid, c, t), &c.layers[0], 1.0, false, false, effects)
}

/// #4301 S3: when only the last effect is animated, its input is kept once and the frames made
/// from it are the frames the whole stack makes.
#[test]
fn a_static_prefix_is_kept_and_only_the_last_effect_runs() {
    let (p, cid) = two_tints(true);
    let cache = LayerCache::default();
    for t in [s(0.0), s(0.5), s(1.0)] {
        let (img, _) = counted(&p, cid, t, Some(&cache));
        assert_same(&img, &counted(&p, cid, t, None).0, "made from the kept input");
    }
    let k = input_key_of(&p, cid, s(0.5), 1).unwrap();
    assert_eq!(Some(k), input_key_of(&p, cid, s(0.0), 1), "the input is the same at every time");
    assert!(cache.holds(k), "the input to the last effect is kept");
}

/// #4301 S3: a layer with nothing animated keeps no prefix (one buffer per layer, as before).
#[test]
fn a_static_stack_keeps_no_prefix() {
    let (p, cid) = two_tints(false);
    let cache = LayerCache::default();
    counted(&p, cid, s(0.5), Some(&cache));
    assert!(!cache.holds(input_key_of(&p, cid, s(0.5), 1).unwrap()));
}

/// #4301 S5: a buffer nothing else holds is changed in place (Blend Colors Using 1.0 Gamma
/// converts every layer); one the layer cache holds too is copied first, so the cache keeps
/// the unconverted pixels. Either way the frame is the same.
#[test]
fn only_shared_buffers_are_copied() {
    let (mut p, cid) = tinted();
    p.settings.blend_linear = true;
    let (alone, w) = counted(&p, cid, Tick::ZERO, None);
    assert_eq!(w.copied, 0, "no cache: nothing shared, nothing copied");
    let cache = LayerCache::default();
    let (kept, w) = counted(&p, cid, Tick::ZERO, Some(&cache));
    assert!(w.copied > 0, "the cache holds the layer: it is copied");
    assert_same(&alone, &kept, "the same frame");
}
