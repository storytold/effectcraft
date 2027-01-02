//! Auxiliary 3D channels: the comp's depth / ID / Cryptomatte pass and the 3D Channel effects on
//! a precomp of a 3D comp.

use effectcraft_color::{BlendMode, Label};
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemId, ItemKind, Layer, LayerSource, MatteKind, Project, Solid, TrackMatte};
use effectcraft_raster::channels3d::{BACKGROUND_DEPTH, crypto_hash};
use effectcraft_time::{FrameRate, Tick};

use crate::{NoFootage, RenderOpts, Renderer, render_frame};

const W: u32 = 200;
const H: u32 = 100;

fn zoom() -> f64 {
    W as f64 * 50.0 / 36.0
}

fn solid3(p: &mut Project, comp: &Comp, name: &str, color: [f32; 3], pos: [f64; 3]) -> Layer {
    let sid = p.add_item(name, Label::Red, None, ItemKind::Solid(Solid { color, width: 60, height: 60, pixel_aspect: 1.0 }));
    let mut l = build::layer(p, comp, name, LayerSource::Solid { item: sid }, (60, 60), None);
    l.name = name.to_string();
    l.switches.three_d = true;
    l.props.prop_mut("transform/position").unwrap().value = Value::Vec3(pos);
    l
}

/// Inner 3D comp: "Near" (red, z 0, left) above "Far" (green, z 500, right). Outer comp: the
/// precomp layer, optionally with an effect.
fn scene(effect: Option<(&str, Vec<(&str, Value)>)>) -> (Project, ItemId, ItemId) {
    let mut p = Project::default();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc32;
    let inner = Comp::new(W, H, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let iid = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.clone().into()));
    let near = solid3(&mut p, &inner, "Near", [1.0, 0.0, 0.0], [60.0, 50.0, 0.0]);
    let far = solid3(&mut p, &inner, "Far", [0.0, 1.0, 0.0], [140.0, 50.0, 500.0]);
    p.comp_mut(iid).unwrap().layers.push(near);
    p.comp_mut(iid).unwrap().layers.push(far);
    let outer = Comp::new(W, H, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let oid = p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(outer.clone().into()));
    let mut pre = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: iid }, (W, H), None);
    if let Some((id, vals)) = effect {
        let spec = effectcraft_effects::find(id).unwrap();
        let mut next = p.next_id;
        let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [W as f64, H as f64]);
        p.next_id = next;
        for (k, v) in vals {
            g.prop_mut(k).unwrap().value = v.clone();
        }
        pre.props.sub_mut("effects").unwrap().children.push(g.into());
    }
    p.comp_mut(oid).unwrap().layers.push(pre);
    (p, iid, oid)
}

#[test]
fn comp_aux_pass_has_depth_ids_and_cryptomatte() {
    let (p, iid, _) = scene(None);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let a = r.comp_aux(iid, Tick::ZERO).unwrap();
    assert_eq!((a.width, a.height), (W, H));
    let at = |name: &str, x: usize, y: usize| a.get(name).unwrap()[y * W as usize + x];
    // Near plane at the camera's zoom distance, the far one 500 px behind it.
    assert!((at("Z", 60, 50) as f64 - zoom()).abs() < 1e-2, "{}", at("Z", 60, 50));
    assert!((at("Z", 114, 50) as f64 - (zoom() + 500.0)).abs() < 1e-2, "{}", at("Z", 114, 50));
    assert_eq!(at("Z", 5, 5), BACKGROUND_DEPTH);
    assert_eq!((at("ObjectID", 60, 50), at("ObjectID", 114, 50), at("ObjectID", 5, 5)), (1.0, 2.0, 0.0));
    assert_eq!(at("Coverage", 60, 50), 1.0);
    // Planes face the camera.
    assert!((at("N.Z", 60, 50) + 1.0).abs() < 1e-5);
    // Cryptomatte rank 0 = the layer under the pixel, full coverage; manifest lists names.
    assert_eq!(at("CryptoObject00.R", 60, 50).to_bits(), crypto_hash("Near"));
    assert_eq!(at("CryptoObject00.G", 60, 50), 1.0);
    assert_eq!(a.manifest_name("CryptoObject", crypto_hash("Far")), Some("Far"));
}

#[test]
fn three_d_channel_effects_work_on_a_precomp_of_a_3d_comp() {
    let near = (60, 50);
    let far = (114, 50);
    let alpha = |p: &Project, oid: ItemId, (x, y): (i64, i64)| render_frame(p, oid, Tick::ZERO, 1.0).get(x, y)[3];
    let (p, _, oid) = scene(Some(("ec.3d.idmatte", vec![("idSelection", Value::Scalar(2.0))])));
    assert_eq!(alpha(&p, oid, near), 0.0);
    assert!(alpha(&p, oid, far) > 0.99);
    let (p, _, oid) = scene(Some(("ec.3d.depthmatte", vec![("depth", Value::Scalar(zoom() + 250.0))])));
    assert_eq!(alpha(&p, oid, near), 0.0);
    assert!(alpha(&p, oid, far) > 0.99);
    let (p, _, oid) = scene(Some(("ec.3d.cryptomatte", vec![("selection", Value::Str("Near".into())), ("display", Value::Enum(1))])));
    assert!(alpha(&p, oid, near) > 0.99);
    assert_eq!(alpha(&p, oid, far), 0.0);
    // Half resolution: the pass follows the render scale.
    let (p, iid, _) = scene(None);
    let r = Renderer::new(&p, &NoFootage, RenderOpts { scale: 0.5, ..Default::default() });
    let a = r.comp_aux(iid, Tick::ZERO).unwrap();
    assert_eq!((a.width, a.height, a.scale), (W / 2, H / 2, 0.5));
    assert_eq!(a.get("ObjectID").unwrap()[25 * 100 + 30], 1.0);
}

/// [`scene`] half a frame in, with "Near" sweeping x 100 → 300 while the shutter is open: over
/// "Far", then past the edge of the frame. Only the outer comp has its Motion Blur switch on.
fn sweep(effect: Option<(&str, Vec<(&str, Value)>)>) -> (Project, ItemId, Tick) {
    let (mut p, iid, oid) = scene(effect);
    let inner = p.comp_mut(iid).unwrap();
    inner.enable_motion_blur = false;
    let near = &mut inner.layers[0];
    near.switches.motion_blur = true;
    near.props.prop_mut("transform/position").unwrap().keys =
        [(0, 0.0), (1, 400.0)].map(|(frame, x)| Keyframe::new(FrameRate::FPS_30.tick_of(frame), Value::Vec3([x, 50.0, 0.0]))).to_vec();
    p.comp_mut(oid).unwrap().enable_motion_blur = true;
    (p, oid, Tick::from_seconds_f64(0.5 / 30.0))
}

#[test]
fn the_coverage_of_a_blurred_3d_layer_is_the_alpha_it_is_drawn_with() {
    let (p, oid, t) = sweep(None);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let picture = r.comp_frame(oid, t);
    let ctx = r.eval_ctx(oid, t).unwrap();
    let aux = r.layer_aux(&ctx, &ctx.comp.layers[0]).unwrap();
    let (coverage, z) = (aux.coverage().unwrap(), aux.get("Z").unwrap());
    for (i, px) in picture.data.iter().enumerate() {
        let (x, y) = (i % W as usize, i / W as usize);
        assert!((coverage[i] - px[3]).abs() < 1e-4, "({x}, {y}): coverage {}, alpha {}", coverage[i], px[3]);
    }
    // Four of the sixteen samples show here, the first one doesn't.
    let trail = 50 * W as usize + 170;
    assert!((coverage[trail] - 0.25).abs() < 1e-4, "{}", coverage[trail]);
    assert!((f64::from(z[trail]) - zoom()).abs() < 1e-2, "{}", z[trail]);
}

#[test]
fn an_id_matte_with_coverage_keeps_the_trail_of_a_blurred_3d_layer() {
    let (p, oid, t) = sweep(Some(("ec.3d.idmatte", vec![("idSelection", Value::Scalar(1.0)), ("useCoverage", Value::Bool(true))])));
    // A quarter of the layer shows here, times the coverage.
    let a = Renderer::new(&p, &NoFootage, RenderOpts::default()).comp_frame(oid, t).get(170, 50)[3];
    assert!((a - 0.0625).abs() < 1e-4, "{a}");
}

/// A 60 × 60 solid with full red, green or blue, by which the picture tells layer 1, 2 or 3.
fn numbered(p: &mut Project, comp: &Comp, number: usize, pos: [f64; 3]) -> Layer {
    let mut color = [0.0; 3];
    color[number - 1] = 1.0;
    solid3(p, comp, &format!("Layer {number}"), color, pos)
}

/// The first pixel at which `Coverage` isn't the alpha of the picture, or `ObjectID` isn't the
/// number of the [`numbered`] layer that the picture shows there.
fn mismatch(layers: impl FnOnce(&mut Project, &Comp) -> Vec<Layer>) -> Option<String> {
    let mut p = Project::default();
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc32;
    let comp = Comp::new(W, H, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    for l in layers(&mut p, &comp) {
        p.comp_mut(cid).unwrap().layers.push(l);
    }
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let (picture, aux) = (r.comp_frame(cid, Tick::ZERO), r.comp_aux(cid, Tick::ZERO).unwrap());
    let (coverage, ids) = (aux.coverage().unwrap(), aux.object_id().unwrap());
    picture.data.iter().enumerate().find_map(|(i, px)| {
        let shown = (0..3).find(|k| px[*k] > 0.999 && px[..3].iter().sum::<f32>() < 1.001).map(|k| k as f32 + 1.0);
        let same = (coverage[i] - px[3]).abs() < 1e-3 && shown.is_none_or(|number| number == ids[i]);
        (!same).then(|| format!("({}, {}): the picture has {px:?}, the channels ID {} and coverage {}", i % W as usize, i / W as usize, ids[i], coverage[i]))
    })
}

/// `layers` in a collapsed 3D precomp.
fn collapsed(p: &mut Project, comp: &Comp, layers: Vec<Layer>) -> Layer {
    let mut inner = comp.clone();
    inner.layers = layers.into();
    let item = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));
    let mut precomp = build::layer(p, comp, "Inner", LayerSource::Comp { item }, (W, H), None);
    (precomp.switches.collapse, precomp.switches.three_d) = (true, true);
    precomp
}

#[test]
fn the_object_id_is_that_of_the_layer_the_picture_shows() {
    let matted = |three_d: bool| {
        move |p: &mut Project, c: &Comp| {
            let mut matte = numbered(p, c, 1, [80.0, 50.0, 0.0]);
            matte.switches.video = false;
            let mut layer = numbered(p, c, 2, [100.0, 50.0, 0.0]);
            layer.track_matte = Some(TrackMatte { layer: matte.id, kind: MatteKind::Alpha });
            (matte.switches.three_d, layer.switches.three_d) = (three_d, three_d);
            vec![matte, layer, numbered(p, c, 3, [100.0, 50.0, 50.0])]
        }
    };
    let wrong: Vec<_> = [
        ("two 3D layers at one depth", mismatch(|p, c| vec![numbered(p, c, 1, [90.0, 50.0, 0.0]), numbered(p, c, 2, [110.0, 50.0, 0.0])])),
        (
            "a 3D adjustment layer between a far layer and a near one",
            mismatch(|p, c| {
                let mut adjustment = numbered(p, c, 2, [100.0, 50.0, 0.0]);
                adjustment.switches.adjustment = true;
                vec![numbered(p, c, 1, [90.0, 50.0, 200.0]), adjustment, numbered(p, c, 3, [110.0, 50.0, 0.0])]
            }),
        ),
        ("a 3D layer under its matte", mismatch(matted(true))),
        ("a 2D layer under its matte", mismatch(matted(false))),
        (
            "a 3D layer of which only the shadow shows",
            mismatch(|p, c| {
                let mut caster = numbered(p, c, 1, [90.0, 50.0, -50.0]);
                caster.props.prop_mut("materialOptions/castsShadows").unwrap().value = Value::Enum(2);
                vec![caster, numbered(p, c, 2, [110.0, 50.0, 0.0])]
            }),
        ),
        (
            "a collapsed precomp with a 3D layer on either side of another one",
            mismatch(|p, c| {
                let inner = vec![numbered(p, c, 1, [80.0, 50.0, -50.0]), numbered(p, c, 1, [120.0, 50.0, 50.0])];
                vec![collapsed(p, c, inner), numbered(p, c, 2, [100.0, 50.0, 0.0])]
            }),
        ),
        (
            "an environment background above a 3D layer",
            mismatch(|p, c| {
                let mut sky = numbered(p, c, 1, [100.0, 50.0, 0.0]);
                sky.environment_background = true;
                vec![sky, numbered(p, c, 2, [110.0, 50.0, 0.0])]
            }),
        ),
    ]
    .into_iter()
    .filter_map(|(what, mismatch)| mismatch.map(|m| format!("{what}: {m}")))
    .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Layer 1 in front of layer 2, as a 2D layer or in a collapsed 3D precomp, and what makes it or
/// what is behind it less opaque than its own pixels are.
#[test]
fn the_channels_blend_the_layers_as_the_picture_does() {
    let mode = |mode| move |l: &mut Layer| l.blend_mode = mode;
    let dissolve = |l: &mut Layer| {
        l.blend_mode = BlendMode::Dissolve;
        l.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(50.0);
    };
    let only_shadows = |l: &mut Layer| l.props.prop_mut("materialOptions/acceptsShadows").unwrap().value = Value::Enum(2);
    let changes: [(&str, &dyn Fn(&mut Layer)); 5] = [
        ("Preserve Underlying Transparency", &|l| l.preserve_transparency = true),
        ("Stencil Alpha", &mode(BlendMode::StencilAlpha)),
        ("Silhouette Luma", &mode(BlendMode::SilhouetteLuma)),
        ("Dissolve", &dissolve),
        ("Accepts Shadows: Only", &only_shadows),
    ];
    let mut wrong = vec![];
    for (what, change) in changes {
        for three_d in [false, true] {
            let found = mismatch(|p, c| {
                let mut first = numbered(p, c, 1, [80.0, 50.0, 0.0]);
                first.switches.three_d = three_d;
                change(&mut first);
                let first = if three_d { collapsed(p, c, vec![first]) } else { first };
                vec![first, numbered(p, c, 2, [110.0, 50.0, 0.0])]
            });
            wrong.extend(found.map(|m| format!("{what}, 3D {three_d}: {m}")));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
