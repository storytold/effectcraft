//! #4301 S7: the GPU walk's hidden-layer skip and the CPU step on a blank canvas. Each frame is
//! the one the walk draws without them, to the bit.

use std::sync::atomic::Ordering::Relaxed;

use effectcraft_project::BitDepth;
use effectcraft_raster::Image;
use effectcraft_render::{Backend, RenderOpts, Renderer};
use effectcraft_time::Tick;

use crate::tests::{Pattern, Scene, gpu, n, opts};
use crate::walk::COVERING;

/// A footage layer, an adjustment layer whose stack has an effect the GPU runs on the CPU (a
/// readback and an upload), and on top a solid `top` pixels square (the comp is 97×61).
fn scene(depth: BitDepth, top: (u32, u32)) -> Scene {
    let mut s = Scene::new(depth);
    let bg = s.footage(97, 61);
    s.push(bg);
    let mut adj = s.solid([1.0, 1.0, 1.0], 97, 61);
    adj.switches.adjustment = true;
    s.effect(&mut adj, "ec.distort.rollingshutterrepair", &[]);
    s.effect(&mut adj, "ec.blur.gaussian", &[("blurriness", n(4.0))]);
    s.push(adj);
    let cover = s.solid([0.2, 0.6, 0.9], top.0, top.1);
    s.push(cover);
    s
}

/// The GPU frame with the skip on and off, and the readbacks of each.
fn both(s: &Scene) -> (Image, Image, u64, u64) {
    let g = gpu().expect("a GPU");
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
    r.accel = Some(g);
    let before = g.ctx.transfer_stats().readbacks;
    let on = g.render(&r, s.cid, Tick::ZERO).expect("the GPU renders the frame");
    let on_reads = g.ctx.transfer_stats().readbacks - before;
    COVERING.store(false, Relaxed);
    let before = g.ctx.transfer_stats().readbacks;
    let off = g.render(&r, s.cid, Tick::ZERO);
    let off_reads = g.ctx.transfer_stats().readbacks - before;
    COVERING.store(true, Relaxed);
    (on, off.expect("the GPU renders the frame without the skip"), on_reads, off_reads)
}

fn bits(img: &Image) -> Vec<u32> {
    img.data.iter().flatten().map(|v| v.to_bits()).collect()
}

#[test]
fn a_layer_covering_the_frame_hides_the_cpu_steps_below_it_on_the_gpu() {
    if gpu().is_none() {
        return;
    }
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        // Covers the frame: the adjustment layer's CPU step below it is skipped.
        let (on, off, on_reads, off_reads) = both(&scene(depth, (97, 61)));
        assert_eq!(bits(&on), bits(&off), "{depth:?}: the frame without the skip");
        assert!(on_reads < off_reads, "{depth:?}: fewer readbacks ({on_reads} vs {off_reads})");
        // Smaller than the frame: nothing is skipped, and the frame is the same.
        let (on, off, _, _) = both(&scene(depth, (40, 30)));
        assert_eq!(bits(&on), bits(&off), "{depth:?}: a layer that covers part of the frame");
    }
}
