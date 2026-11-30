use super::*;
use crate::{EvalCtx, Image, NoFootage, RenderOpts, Renderer};
use effectcraft_effects::Buf;

// #1913: a lyric word's buffer only surrounds its glyphs. Effects that pad themselves (Bevel
// Alpha, Roughen Edges) or do nothing at their values (VR Chromatic Aberrations at zero) must not
// grow it to the comp-sized layer rectangle; one that moves pixels past the glyphs still does.
fn source() -> Buf {
    let mut img = Image::new(20, 12);
    for y in 2..10 {
        for x in 2..18 {
            img.set(x, y, [0.8, 0.2, 0.1, 1.0]);
        }
    }
    Buf { img, offset: [7.0, -3.0], scale: 4.0 }
}

fn text_with(effects: &[(&str, &[(&str, Value)])]) -> (u32, u32) {
    let (mut p, cid, comp) = setup();
    let mut layer = build::layer(&mut p, &comp, "Text", LayerSource::Text, (0, 0), None);
    for (id, vals) in effects {
        add_effect_200(&mut p, &mut layer, id, vals);
    }
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::ZERO);
    let out = r.apply_effects(&ctx, &layer, source(), false);
    (out.img.width, out.img.height)
}

const GLOW: (&str, &[(&str, Value)]) = ("ec.stylize.glow", &[("radius", Value::Scalar(1.0))]);
const IDLE_VR: &[(&str, Value)] = &[("aberrationRed", Value::Scalar(0.0)), ("aberrationGreen", Value::Scalar(0.0)), ("aberrationBlue", Value::Scalar(0.0))];

#[test]
fn idle_vr_chromatic_aberrations_keeps_the_tight_buffer() {
    // The cover of the layer rectangle makes these at least 800 x 400.
    let (w, h) = text_with(&[GLOW, ("ec.vr.chromaticaberrations", IDLE_VR)]);
    assert!(w < 192 && h < 192, "idle: {w} x {h}");
    let (w, h) = text_with(&[GLOW, ("ec.vr.chromaticaberrations", &[])]);
    assert!(w >= 800 && h >= 400, "the default aberrations keep the cover: {w} x {h}");
}

#[test]
fn bevel_alpha_and_roughen_edges_keep_the_tight_buffer() {
    let (w, h) = text_with(&[("ec.stylize.roughenedges", &[]), ("ec.perspective.bevelalpha", &[]), GLOW]);
    assert!(w < 800 && h < 400, "{w} x {h}");
}
