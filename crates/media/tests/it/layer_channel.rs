//! A footage layer's OpenEXR channel group read through another layer
//! ([`Renderer::layer_channel`], a plug-in effect's channel parameter), on sequences of
//! synthetic multi-layer OpenEXR files written here.

use std::sync::Arc;

use effectcraft_media::MediaPool;
use effectcraft_project::{Comp, FootageKind, ItemKind, Keyframe, Layer, LayerSource, Project, Value, build};
use effectcraft_render::{RenderOpts, Renderer};
use effectcraft_time::{FrameRate, Tick};
use exr::prelude::{
    AnyChannel, AnyChannels, Blocks, Compression, Encoding, FlatSamples, ImageAttributes, IntegerBounds, LayerAttributes, LineOrder, WritableImage,
};

const SIZE: (usize, usize) = (8, 6);

/// Frame `k` of the sequence: a grey picture of `k / 10` and two passes that carry `k` too, an
/// `albedo` group of three channels (`k`, `k + 0.5`, `k + 0.25` in R, G, B; the file stores
/// them sorted, B G R) and a one-channel `depth` group (`k + 0.75`).
fn frame(k: usize) -> Vec<u8> {
    let n = SIZE.0 * SIZE.1;
    let k = k as f32;
    let flat = |v: f32| FlatSamples::F32(vec![v; n]);
    let channels = vec![
        AnyChannel::new("R", flat(k / 10.0)),
        AnyChannel::new("G", flat(k / 10.0)),
        AnyChannel::new("B", flat(k / 10.0)),
        AnyChannel::new("A", flat(1.0)),
        AnyChannel::new("albedo.R", flat(k)),
        AnyChannel::new("albedo.G", flat(k + 0.5)),
        AnyChannel::new("albedo.B", flat(k + 0.25)),
        AnyChannel::new("depth.Z", flat(k + 0.75)),
    ];
    let encoding = Encoding { compression: Compression::Uncompressed, blocks: Blocks::ScanLines, line_order: LineOrder::Increasing };
    let layer = exr::prelude::Layer::new(SIZE, LayerAttributes::default(), encoding, AnyChannels::sort(channels.into()));
    let image = exr::prelude::Image::from_layers(ImageAttributes::new(IntegerBounds::from_dimensions(SIZE)), vec![layer]);
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write().non_parallel().to_buffered(&mut bytes).expect("write exr");
    bytes.into_inner()
}

/// A project of one 10 fps comp and a 10 fps sequence of frames 0 to 5 without frame 3, read
/// as stored (Preserve RGB), and the pool serving its files.
fn project() -> (Project, effectcraft_project::ItemId, effectcraft_project::ItemId, MediaPool) {
    let pool = MediaPool::new();
    let mut files = vec![];
    for k in [0usize, 1, 2, 4, 5] {
        let path = format!("/layer-channel/shot_{k:04}.exr");
        pool.add_bytes(&path, frame(k).into());
        files.push(path);
    }
    let first: Arc<[u8]> = frame(0).into();
    let mut f = effectcraft_media::probe_bytes(&files[0], first).expect("probe");
    f.kind = FootageKind::Sequence;
    f.sequence = files;
    f.frame_rate = FrameRate::new(10, 1);
    f.preserve_rgb = true;
    f.sync_sequence_duration();
    let mut p = Project::default();
    let comp = Comp::new(8, 6, FrameRate::new(10, 1), Tick::from_seconds_f64(4.0));
    let cid = p.add_item("Comp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let fid = p.add_item("shot", effectcraft_color::Label::Aqua, None, ItemKind::Footage(f));
    (p, cid, fid, pool)
}

fn footage_layer(p: &mut Project, cid: effectcraft_project::ItemId, fid: effectcraft_project::ItemId) -> Layer {
    let comp = p.comp(cid).expect("comp").clone();
    let mut l = build::layer(p, &comp, "shot", LayerSource::Footage { item: fid }, (SIZE.0 as u32, SIZE.1 as u32), None);
    l.in_point = Tick::ZERO;
    l.out_point = Tick::from_seconds_f64(4.0);
    l
}

/// The source frame number the layer's own picture shows at comp frame `n` (its grey level).
fn own_frame(r: &Renderer, cid: effectcraft_project::ItemId, layer: &Layer, n: i64) -> Option<i64> {
    let ctx = r.eval_ctx(cid, FrameRate::new(10, 1).tick_of(n))?;
    let buf = r.layer_input(&ctx, layer, 0)?;
    let (x, y) = buf.to_px([SIZE.0 as f64 / 2.0, SIZE.1 as f64 / 2.0]);
    Some((buf.img.get(x as i64, y as i64)[0] * 10.0).round() as i64)
}

/// The `group` pixels the layer offers through a channel parameter at comp frame `n`.
fn channel(r: &Renderer, cid: effectcraft_project::ItemId, layer: &Layer, n: i64, group: &str) -> Option<[f32; 4]> {
    let ctx = r.eval_ctx(cid, FrameRate::new(10, 1).tick_of(n))?;
    let buf = r.layer_channel(&ctx, layer, group)?;
    assert_eq!((buf.img.width, buf.img.height), (SIZE.0 as u32, SIZE.1 as u32), "the channels' own resolution");
    Some(buf.img.get(2, 3))
}

/// A layer that starts later, is trimmed or is time-stretched reads the channels of the very
/// source frame its own picture shows, a missing sequence frame included (the previous one is
/// held); one- and three-channel groups map into RGBA by their channel names, values as stored.
#[test]
fn a_channel_group_is_read_from_the_frame_the_layer_shows() {
    let (mut p, cid, fid, pool) = project();
    let base = footage_layer(&mut p, cid, fid);
    let mut later = base.clone();
    later.start_time = Tick::from_seconds_f64(0.7);
    let mut trimmed = base.clone();
    trimmed.start_time = Tick::from_seconds_f64(-0.2);
    trimmed.in_point = Tick::from_seconds_f64(0.3);
    let mut stretched = base.clone();
    stretched.stretch = 200.0;
    // Time Remap running the source backwards from 0.55 s to 0 s over the first 0.6 s.
    let mut remapped = base.clone();
    let mut tr = effectcraft_project::Property::new(9_000, "timeRemap", "Time Remap", Value::Scalar(0.0));
    tr.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.55)), Keyframe::new(Tick::from_seconds_f64(0.6), Value::Scalar(0.0))];
    remapped.props.children.insert(0, tr.into());
    for (name, layer) in [("plain", base), ("starts later", later), ("trimmed", trimmed), ("stretched", stretched), ("time remapped", remapped)] {
        p.comp_mut(cid).expect("comp").layers = vec![layer.clone()].into();
        let r = Renderer::new(&p, &pool, RenderOpts::default());
        let mut seen = vec![];
        for n in 0..16 {
            let Some(k) = own_frame(&r, cid, &layer, n) else { continue };
            let k = k as f32;
            assert_eq!(channel(&r, cid, &layer, n, "albedo"), Some([k, k + 0.5, k + 0.25, 1.0]), "{name}, comp frame {n}");
            assert_eq!(channel(&r, cid, &layer, n, "depth"), Some([k + 0.75, k + 0.75, k + 0.75, 1.0]), "{name}, comp frame {n}");
            assert_eq!(channel(&r, cid, &layer, n, "specular"), None, "{name}: no such group");
            seen.push(k as i64);
        }
        seen.sort_unstable();
        seen.dedup();
        assert!(seen.len() >= 3, "{name}: the frames change over time: {seen:?}");
        assert!(!seen.contains(&3), "{name}: the missing frame is never shown: {seen:?}");
    }
    // The gap itself: comp frame 3 of the plain layer shows (and reads) the held frame 2.
    let layer = footage_layer(&mut p, cid, fid);
    p.comp_mut(cid).expect("comp").layers = vec![layer.clone()].into();
    let r = Renderer::new(&p, &pool, RenderOpts::default());
    assert_eq!(own_frame(&r, cid, &layer, 3), Some(2));
    assert_eq!(channel(&r, cid, &layer, 3, "albedo"), Some([2.0, 2.5, 2.25, 1.0]));
}

/// A layer that isn't footage offers no channels.
#[test]
fn a_layer_that_is_not_footage_has_no_channel_group() {
    let (mut p, cid, _, pool) = project();
    let comp = p.comp(cid).expect("comp").clone();
    let null = build::layer(&mut p, &comp, "null", LayerSource::Null, (8, 6), None);
    p.comp_mut(cid).expect("comp").layers = vec![null.clone()].into();
    let r = Renderer::new(&p, &pool, RenderOpts::default());
    let ctx = r.eval_ctx(cid, Tick::ZERO).expect("ctx");
    assert!(r.layer_channel(&ctx, &null, "albedo").is_none());
}

/// A plug-in effect whose channel parameter reads `albedo` of the footage in its layer
/// parameter: it fills its frame with the middle pixel of what it got (-1 for nothing).
struct ReadsChannel(effectcraft_effects::plugin::PluginManifest);

impl effectcraft_effects::plugin::EffectPlugin for ReadsChannel {
    fn manifest(&self) -> &effectcraft_effects::plugin::PluginManifest {
        &self.0
    }
    fn render(&self, _: &mut effectcraft_effects::plugin::PluginFrame, _: &effectcraft_effects::plugin::PluginParams, _: f64) -> Result<(), String> {
        Err("needs render_v2".into())
    }
    fn render_v2(
        &self,
        frame: &mut effectcraft_effects::plugin::PluginFrame,
        _: &effectcraft_effects::plugin::PluginParams,
        _: f64,
        host: &dyn effectcraft_effects::plugin::PluginHost,
    ) -> Result<(), String> {
        let px = host.layer_channel("ch", host.time()).and_then(|i| i.pixels.get(i.pixels.len() / 2).copied()).unwrap_or([-1.0; 4]);
        frame.pixels.iter_mut().for_each(|p| *p = px);
        Ok(())
    }
}

/// A plug-in effect on another layer reads, through its channel parameter, the group of the
/// source frame the chosen footage layer shows (here a layer that starts later).
#[test]
fn a_plugin_channel_parameter_reads_the_frame_the_chosen_layer_shows() {
    use effectcraft_effects::plugin::{PluginManifest, PluginParam, PluginParamKind};
    use effectcraft_project::build::Ids;
    let param = |id: &str, kind| PluginParam { id: id.into(), name: id.into(), group: String::new(), kind };
    let m = PluginManifest {
        api: 2,
        id: "org.test.layerchannel.read".into(),
        name: "Read Channel".into(),
        category: "Test".into(),
        version: String::new(),
        author: String::new(),
        description: String::new(),
        params: vec![param("src", PluginParamKind::Layer), param("ch", PluginParamKind::Channel { layer: "src".into(), default: "albedo".into() })],
    };
    let spec = effectcraft_effects::plugin::register_plugin(Arc::new(ReadsChannel(m))).expect("register");
    let (mut p, cid, fid, pool) = project();
    // (32 bpc: the effect's output keeps the raw values)
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc32;
    let mut shot = footage_layer(&mut p, cid, fid);
    shot.start_time = Tick::from_seconds_f64(0.7);
    let comp = p.comp(cid).expect("comp").clone();
    let sid = p.add_item(
        "S",
        effectcraft_color::Label::Red,
        None,
        ItemKind::Solid(effectcraft_project::Solid { color: [0.0; 3], width: SIZE.0 as u32, height: SIZE.1 as u32, pixel_aspect: 1.0 }),
    );
    let mut solid = build::layer(&mut p, &comp, "s", LayerSource::Solid { item: sid }, (SIZE.0 as u32, SIZE.1 as u32), None);
    let mut next = p.next_id;
    let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [SIZE.0 as f64, SIZE.1 as f64]);
    p.next_id = next;
    g.prop_mut("src").expect("src").value = Value::Layer(Some(shot.id.0));
    assert!(g.prop("ch").expect("ch").static_only, "a channel parameter can't be animated");
    solid.props.sub_mut("effects").expect("effects").children.push(g.into());
    p.comp_mut(cid).expect("comp").layers = vec![solid.clone(), shot.clone()].into();
    let r = Renderer::new(&p, &pool, RenderOpts::default());
    let mut seen = vec![];
    for n in 0..16 {
        let Some(k) = own_frame(&r, cid, &shot, n) else { continue };
        let ctx = r.eval_ctx(cid, FrameRate::new(10, 1).tick_of(n)).expect("ctx");
        let out = r.content_buf(&ctx, &solid).expect("solid");
        let k = k as f32;
        assert_eq!(out.img.get(2, 3), [k, k + 0.5, k + 0.25, 1.0], "comp frame {n}");
        seen.push(k as i64);
    }
    seen.dedup();
    assert!(seen.len() >= 3, "the frames change over time: {seen:?}");
}
