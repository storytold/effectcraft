//! A layer with motion blur is drawn in the area its sub-samples cover, not on the whole canvas.

use effectcraft_color::BlendMode;
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::BitDepth;
use effectcraft_raster::hash_noise;
use effectcraft_time::Tick;

use super::{setup, solid};
use crate::color::Region;
use crate::{EvalCtx, Image, NoFootage, RenderOpts, Renderer};

/// The pixels are, bit for bit, those of the sub-samples summed over the whole canvas and blended
/// there, for a layer that leaves the canvas at a corner too.
#[test]
fn a_layer_with_motion_blur_changes_only_the_area_it_covers() {
    let modes = [BlendMode::Normal, BlendMode::Multiply, BlendMode::Dissolve, BlendMode::StencilAlpha];
    for (depth, mode) in [BitDepth::Bpc8, BitDepth::Bpc32].into_iter().flat_map(|d| modes.map(|m| (d, m))) {
        let (mut p, cid, comp) = setup();
        p.settings.bit_depth = depth;
        let mut l = solid(&mut p, &comp, [0.9, 0.5, 0.2], 40, 20);
        l.blend_mode = mode;
        l.switches.motion_blur = true;
        l.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(70.0);
        let end = Tick::from_seconds_f64(0.5);
        l.props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Vec3([150.0, 60.0, 0.0])), Keyframe::new(end, Value::Vec3([240.0, 110.0, 0.0]))];
        l.props.prop_mut("transform/rotation").unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(end, Value::Scalar(200.0))];
        let c = p.comp_mut(cid).unwrap();
        c.enable_motion_blur = true;
        c.layers.push(l);

        let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
        let comp = p.comp(cid).unwrap();
        let ctx = EvalCtx::new(&p, cid, comp, Tick::from_seconds_f64(0.2));
        let layer = &comp.layers[0];
        let mut below = Image::new(200, 100);
        for (i, px) in below.data.iter_mut().enumerate() {
            let noise = |seed| hash_noise(i as u32, 0, seed);
            *px = [noise(1) * noise(4), noise(2) * noise(4), noise(3) * noise(4), noise(4)];
        }
        r.pipe.quantize(&mut below);

        let buf = r.layer_buf(&ctx, layer).unwrap();
        let pl = r.placement(&ctx, layer, &buf);
        let mut sum = Image::new(200, 100);
        for m in &pl.matrices {
            effectcraft_raster::accumulate_warp(&mut sum, &buf.img, m, pl.sampling, 1.0 / pl.matrices.len() as f32);
        }
        let mut whole = below.clone();
        whole.blend_from(&sum, mode, 0.7, pl.seed);
        r.pipe.quantize(&mut whole);

        let mut drawn = below.clone();
        let changed = r.draw_layer(&ctx, layer, &mut drawn, false);
        r.pipe.quantize_region(&mut drawn, changed);
        assert!(drawn == whole && drawn != below, "{mode:?} {depth:?}: other pixels");
        // (A stencil clears what lies beside it. In 8 bpc nothing is left to quantise.)
        let expected = match changed {
            Region::Empty => depth == BitDepth::Bpc8,
            Region::Rect(a) => a.x0 > 100 || mode == BlendMode::StencilAlpha,
            Region::Full => false,
        };
        assert!(pl.matrices.len() > 1 && expected, "{mode:?} {depth:?}: {changed:?}");
    }
}
