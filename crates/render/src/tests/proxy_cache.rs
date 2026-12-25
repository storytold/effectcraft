use super::setup;
use crate::eval::EvalCtx;
use crate::{FootageSource, Image, LayerCache, RenderOpts, Renderer};
use effectcraft_color::Label;
use effectcraft_project::{Footage, FootageKind, ItemId, ItemKind, LayerSource, Proxy, build, render_queue::ProxyUse};
use effectcraft_time::Tick;
use std::sync::Arc;

/// A source and its proxy deliberately have different pixels.
struct Pictures;
impl FootageSource for Pictures {
    fn frame(&self, _: ItemId, footage: &Footage, _: Tick) -> Option<Arc<Image>> {
        let color = if footage.path == "proxy" { [0.0, 1.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0, 1.0] };
        Some(Arc::new(Image::filled(16, 16, color)))
    }
}

/// A queue run reuses its layer cache across jobs with different Proxy Use settings.
/// Time effects read layer_input, which must never serve another job's source pixels.
#[test]
fn shared_layer_cache_separates_proxy_use() {
    let (mut p, cid, comp) = setup();
    let footage = Footage { path: "original".into(), kind: FootageKind::Still, width: 16, height: 16, has_video: true, ..Default::default() };
    let item = p.add_item("Footage", Label::Red, None, ItemKind::Footage(footage.clone()));
    p.item_mut(item).unwrap().proxy = Some(Box::new(Proxy { footage: Footage { path: "proxy".into(), ..footage }, enabled: false }));
    let layer = build::layer(&mut p, &comp, "Footage", LayerSource::Footage { item }, (16, 16), None);
    p.comp_mut(cid).unwrap().layers.push(layer);
    for enabled in [false, true] {
        p.item_mut(item).unwrap().proxy.as_mut().unwrap().enabled = enabled;
        let cache = LayerCache::default();
        let ctx = EvalCtx::new(&p, cid, p.comp(cid).unwrap(), Tick::ZERO);
        let layer = &ctx.comp.layers[0];
        for proxy in [ProxyUse::UseAll, ProxyUse::UseNone, ProxyUse::CurrentSettings, ProxyUse::UseCompOnly, ProxyUse::UseAll] {
            let mut r = Renderer::new(&p, &Pictures, RenderOpts { proxy, ..Default::default() });
            let input = r.layer_input(&ctx, layer, 0).unwrap();
            let content = r.content_buf(&ctx, layer).unwrap();
            r.cache = Some(&cache);
            assert_eq!(r.layer_input(&ctx, layer, 0).unwrap().img.data, input.img.data, "{proxy:?}, enabled={enabled}");
            assert_eq!(r.content_buf(&ctx, layer).unwrap().img.data, content.img.data, "{proxy:?}, enabled={enabled}");
            let hits = cache.stats().hits;
            r.layer_input(&ctx, layer, 0).unwrap();
            assert!(cache.stats().hits > hits, "unchanged proxy settings still reuse inputs");
        }
    }
}

/// A per-layer Auto Proxy (`LayerProxy`) replaces the layer's pixels inside `[in_point, out_point)`,
/// draws nothing at/past `out_point`, falls back to the live layer under `ProxyUse::UseNone`,
/// and bypasses the live `layer_key` cache. Also checks that a proxied 3D layer renders via its
/// baked 2D proxy instead of the live 3D path.
#[test]
fn layer_proxy_draws_within_span_and_respects_proxy_use() {
    use effectcraft_project::{LayerProxy, Solid};
    let (mut p, cid, comp) = setup();
    let solid = p.add_item("Red", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 0.0, 0.0], width: 200, height: 100, pixel_aspect: 1.0 }));
    let mut layer = build::layer(&mut p, &comp, "Red 1", LayerSource::Solid { item: solid }, (200, 100), None);
    let end = Tick::from_seconds_f64(1.0);
    layer.in_point = Tick::ZERO;
    layer.out_point = end;
    layer.proxy = Some(Box::new(LayerProxy {
        footage: Footage { path: "proxy".into(), kind: FootageKind::Video, width: 200, height: 100, has_video: true, duration: end, ..Default::default() },
        in_point: Tick::ZERO,
        out_point: end,
        enabled: true,
    }));
    // Mark 3D to confirm draw_comp routes a proxied 3D layer through draw_layer.
    layer.switches.three_d = true;
    p.comp_mut(cid).unwrap().layers.push(layer);

    let comp_now = p.comp(cid).unwrap();
    let ctx_in = EvalCtx::new(&p, cid, comp_now, Tick::from_seconds_f64(0.5));
    assert!(crate::cache::layer_key(&ctx_in, &comp_now.layers[0], 1.0, false, false).is_none());

    let r_on = Renderer::new(&p, &Pictures, RenderOpts::default());
    let inside = r_on.comp_frame(cid, Tick::from_seconds_f64(0.5));
    assert!(inside.get(100, 50)[1] > 0.9 && inside.get(100, 50)[0] < 0.1, "expected green proxy: {:?}", inside.get(100, 50));

    let at_end = r_on.comp_frame(cid, end);
    assert!(at_end.get(100, 50)[3] < 0.01, "expected transparent at exclusive out_point: {:?}", at_end.get(100, 50));

    let r_none = Renderer::new(&p, &Pictures, RenderOpts { proxy: ProxyUse::UseNone, ..Default::default() });
    let live = r_none.comp_frame(cid, Tick::from_seconds_f64(0.5));
    assert!(live.get(100, 50)[0] > 0.9 && live.get(100, 50)[1] < 0.1, "expected live red under UseNone: {:?}", live.get(100, 50));
}
