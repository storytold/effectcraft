//! Controls added for #4368 (the smaller effects' missing properties): each is present in the
//! After Effects order, changes the render when moved off its default, and (for the ones that
//! extend an older effect) leaves old projects' output unchanged at its default.

use crate::{Buf, EffectCtx, Params, Value};
use effectcraft_raster::Image;

fn image(w: u32, h: u32) -> Image {
    crate::util::gen_image(w, h, |x, y| {
        let inside = (x as i32 - w as i32 / 2).abs() < w as i32 / 4 && (y as i32 - h as i32 / 2).abs() < h as i32 / 4;
        let a = if inside { 1.0 } else { 0.35 };
        [(x as f32 / w as f32) * a, (y as f32 / h as f32) * a, (((x * 7 + y * 3) % 11) as f32 / 11.0) * a, a]
    })
}

fn render(name: &str, set: &[(&str, Value)], time: f64) -> Image {
    let s = crate::lookup(name).unwrap_or_else(|| panic!("no effect {name}"));
    let im = image(48, 40);
    let ls = [im.width as f64, im.height as f64];
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, ls))).collect() };
    for (k, v) in set {
        if !params.values.contains_key(*k) {
            return image(1, 1);
        }
        params.values.insert(k.to_string(), v.clone());
    }
    let ctx = EffectCtx { params: &params, time, layer_size: ls, seed: 3, adjustment: false, env: Default::default() };
    crate::apply(s, &ctx, Buf { img: im, offset: [0.0, 0.0], scale: 1.0 }).img
}

fn differs(a: &Image, b: &Image) -> bool {
    a.width != b.width || a.height != b.height || a.data.iter().zip(&b.data).any(|(x, y)| x.iter().zip(y).any(|(p, q)| (p - q).abs() > 1e-4))
}

fn n(v: f64) -> Value {
    Value::Scalar(v)
}

/// Settings that make an effect's output sensitive to the control under test.
fn base_for(name: &str) -> Vec<(&'static str, Value)> {
    match name {
        "Two-Point Bend" => vec![("bend", n(60.0))],
        "Slant" => vec![("slant", n(30.0))],
        "Cylinder Wrap" | "Sphere Wrap" => vec![("rotationX", n(30.0)), ("rotationY", n(40.0)), ("rotationZ", n(50.0))],
        "Kaleidoscope" => vec![("center", Value::Vec2([10.0, 12.0]))],
        "Edge Tile Repeat" => vec![("expandRight", n(20.0)), ("expandLeft", n(20.0))],
        "Hexagonal Tiles" => vec![("radius", n(8.0)), ("smearing", n(60.0))],
        "Convolution Kernel" => vec![("k1", n(1.0))],
        "Strobe Light" => vec![("strobeDuration", n(0.3)), ("strobePeriod", n(0.5)), ("randomStrobeProbability", n(50.0))],
        "Block Reveal" => vec![("completion", n(50.0))],
        _ => vec![],
    }
}

#[test]
fn new_controls_change_the_render() {
    let cases: Vec<(&str, &str, Value)> = vec![
        ("Bulge", "antialiasing", Value::Enum(1)),
        ("Wave Warp", "antialiasing", Value::Enum(1)),
        ("Turbulent Displace", "antialiasing", Value::Enum(1)),
        ("Page Curl", "controls", Value::Enum(1)),
        ("Two-Point Bend", "distort", Value::Enum(1)),
        ("Slant", "setColor", Value::Bool(true)),
        ("Directional Smear", "tipType", Value::Enum(1)),
        ("Light Rays", "direction", Value::Enum(1)),
        ("Light Rays", "allowBrightening", Value::Bool(false)),
        ("Paint Beads", "wobbleWidth", n(8.0)),
        ("Paint Beads", "light/lightIntensity", n(10.0)),
        ("Paint Beads", "shading/metal", n(100.0)),
        ("Cylinder Wrap", "positionZ", n(200.0)),
        ("Cylinder Wrap", "rotationOrder", Value::Enum(5)),
        ("Sphere Wrap", "rotationOrder", Value::Enum(5)),
        ("Environment Map", "horizontalPan", n(60.0)),
        ("Cross Blur", "repeatEdge", Value::Bool(true)),
        ("Radial Blur", "randomSeed", n(7.0)),
        ("Kaleidoscope", "floatingCenter", Value::Bool(true)),
        ("Edge Tile Repeat", "blendBorders", n(100.0)),
        ("Plastic Shading", "dust", n(80.0)),
        ("Convolution Kernel", "blendWithOriginal", n(50.0)),
        ("Color Neutralizer", "view", Value::Enum(1)),
        ("Dual Lens Warp", "finerControls", Value::Bool(true)),
        ("Paint Bucket", "invertFill", Value::Bool(true)),
        ("Strobe Light", "randomSeed", n(5.0)),
        ("Block Reveal", "scans", n(3.0)),
        ("Plastic Shading", "ambientLightColor", Value::Color([1.0, 0.0, 0.0, 1.0])),
    ];
    let mut failed = Vec::new();
    for (name, param, v) in cases {
        let base = base_for(name);
        let mut changed = base.clone();
        changed.push((param, v));
        if crate::lookup(name).is_none_or(|s| !s.params.iter().any(|p| p.id == param)) {
            failed.push(format!("{name}/{param} missing"));
            continue;
        }
        let (a, b) = (render(name, &base, 0.37), render(name, &changed, 0.37));
        if !differs(&a, &b) {
            failed.push(format!("{name}/{param}"));
        }
    }
    assert!(failed.is_empty(), "controls with no effect on the render: {failed:?}");
}

#[test]
fn card_wipe_new_jitter_speeds_follow_their_axis() {
    let base = [("completion", n(50.0)), ("positionJitter/yJitterAmount", n(3.0)), ("positionJitter/zJitterAmount", n(3.0))];
    let mut slow = base.to_vec();
    slow.push(("positionJitter/yJitterSpeed", n(0.0)));
    let (a, b) = (render("Card Wipe", &base, 0.4), render("Card Wipe", &slow, 0.4));
    assert!(differs(&a, &b));
}

#[test]
fn defaults_keep_old_output() {
    for (name, param, v) in
        [("Bulge", "antialiasing", Value::Enum(0)), ("Radial Blur", "randomSeed", n(0.0)), ("Hexagonal Tiles", "lockCenterTile", Value::Bool(false))]
    {
        let a = render(name, &[], 0.2);
        let b = render(name, &[(param, v)], 0.2);
        assert!(!differs(&a, &b), "{name}/{param}");
    }
}

#[test]
fn new_parameters_follow_the_after_effects_order() {
    let orders: &[(&str, &[&str])] = &[
        (
            "Card Wipe",
            &[
                "positionJitter/xJitterAmount",
                "positionJitter/jitterSpeed",
                "positionJitter/yJitterAmount",
                "positionJitter/yJitterSpeed",
                "positionJitter/zJitterAmount",
                "positionJitter/zJitterSpeed",
            ],
        ),
        (
            "Card Wipe",
            &[
                "rotationJitter/xRotJitterAmount",
                "rotationJitter/rotJitterSpeed",
                "rotationJitter/yRotJitterAmount",
                "rotationJitter/yRotJitterSpeed",
                "rotationJitter/zRotJitterAmount",
                "rotationJitter/zRotJitterSpeed",
            ],
        ),
        ("Vector Blur", &["angleOffset", "ridgeSmoothness", "vectorMap", "property", "mapSoftness"]),
        ("Paint Beads", &["style", "wobbleWidth", "wobbleHeight", "wobbleSpeed", "light/using", "light/lightIntensity", "shading/ambient"]),
        ("Warp Stabilizer", &["advanced/detailedAnalysis", "advanced/fastAnalysis"]),
        ("Hexagonal Tiles", &["center", "lockCenterTile", "rotate"]),
    ];
    for (name, ids) in orders {
        let s = crate::lookup(name).unwrap_or_else(|| panic!("no effect {name}"));
        let pos: Vec<usize> = ids.iter().map(|id| s.params.iter().position(|p| p.id == *id).unwrap_or_else(|| panic!("{name}: no {id}"))).collect();
        assert!(pos.windows(2).all(|w| w[0] < w[1]), "{name}: {pos:?}");
    }
}
