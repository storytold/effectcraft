use super::*;
use crate::{EvalCtx, Image, NoFootage, RenderOpts, Renderer};
use effectcraft_effects::Buf;

// The same synthetic painted source as `fill_cover.rs`: no installed fonts, the same text
// effect-stack bounds.
fn source(scale: f64) -> Buf {
    let mut img = Image::new(20, 12);
    for y in 2..10 {
        for x in 2..18 {
            img.set(x, y, [0.8, 0.2, 0.1, 1.0]);
        }
    }
    Buf { img, offset: [7.0, -3.0], scale }
}

fn curved(alpha: &str) -> Buf {
    let (mut p, cid, comp) = setup();
    let mut layer = build::layer(&mut p, &comp, "Text", LayerSource::Text, (0, 0), None);
    add_effect_200(&mut p, &mut layer, "ec.color.curves", &[("rgb", Value::Str("0,0 0.5,0.8 1,1".into())), ("alpha", Value::Str(alpha.into()))]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::ZERO);
    r.apply_effects(&ctx, &layer, source(4.0), false)
}

#[test]
fn curves_cover_the_layer_rectangle_only_when_they_can_paint_transparent_pixels() {
    // A hardened alpha edge still leaves 0 at 0: the buffer stays the size of what was painted.
    let out = curved("0,0 0.25,0 0.75,1 1,1");
    assert!(out.img.width < 128 && out.img.height < 128, "{} x {}", out.img.width, out.img.height);
    // Alpha 0 lifted to a half paints the whole layer, so the layer rectangle is still covered.
    let out = curved("0,0.5 1,1");
    assert!(out.img.width >= 800 && out.img.height >= 400, "{} x {}", out.img.width, out.img.height);
}
