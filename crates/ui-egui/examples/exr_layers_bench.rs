//! Opt-in CPU benchmark for a 40-layer 32 bpc comp sharing a disk-backed EXR.
//! Run `cargo run --release -p effectcraft-ui-egui --example exr_layers_bench -- --run`.
//! Put TEMP on a volume with at least 250 MB free. The fixture is temporary.
//! Cold means cleared application caches. The OS may still cache the file.

use std::sync::Arc;
use std::time::Instant;

use effectcraft_engine::Session;
use effectcraft_engine::project::{BitDepth, ItemId, ItemKind};
use effectcraft_engine::raster::channels3d::{AuxLookup, AuxNeed};
use effectcraft_media::MediaPool;
use effectcraft_render::{Backend, FootageSource, RenderOpts, memory::Accountant};
use effectcraft_time::Tick;
use serde_json::{Value, json};

const WIDTH: usize = 1920;
const HEIGHT: usize = 1068;
const MEDIA: usize = 192 << 20;
const LAYERS: usize = 512 << 20;

fn plate(path: &std::path::Path) {
    use exr::prelude::*;
    // 24 uncompressed float channels, about 197 MB. A cropped plate in a 1080p shot.
    let names = ["R", "G", "B", "A"].map(str::to_owned).into_iter().chain((0..20).map(|i| format!("light{i:02}.R")));
    let channels = names
        .enumerate()
        .map(|(i, name)| {
            let samples = (0..WIDTH * HEIGHT).map(|k| if i == 3 { 0.75 } else { ((k % WIDTH + 3 * (k / WIDTH) + 71 * i) % 2048) as f32 / 1024.0 }).collect();
            AnyChannel::new(name.as_str(), FlatSamples::F32(samples))
        })
        .collect::<Vec<_>>();
    let layer = Layer::new((WIDTH, HEIGHT), LayerAttributes::default(), Encoding::UNCOMPRESSED, AnyChannels::sort(channels.into()));
    Image::from_layer(layer).write().to_file(path).expect("write fixture");
}

fn execute(s: &mut Session, cmd: &str, params: Value) -> Value {
    s.execute(cmd, params).unwrap_or_else(|e| panic!("{cmd}: {e}"))
}

fn probe(s: &Session, pool: &MediaPool, item: ItemId) {
    let ItemKind::Footage(f) = &s.project.item(item).expect("imported item").kind else { panic!("expected footage") };
    pool.forget(&f.path);
    for names in [&["light00.R"][..], &["light00.R", "light01.R"][..]] {
        let need = AuxNeed::Lookups(names.iter().map(|name| AuxLookup::Name(name.to_string())).collect());
        let start = Instant::now();
        let a = pool.aux_for(item, f, Tick::ZERO, &need).expect("selected planes");
        let first = start.elapsed();
        let start = Instant::now();
        let b = pool.aux_for(item, f, Tick::ZERO, &need).expect("warm planes");
        let warm = start.elapsed();
        assert!(Arc::ptr_eq(&a, &b), "an identical request must share the cached planes");
        assert_eq!(a.channels.len(), names.len(), "unrequested planes should stay on disk");
        for (i, name) in names.iter().enumerate() {
            assert_eq!(a.get(name).expect("named channel")[0], (71 * (i + 4)) as f32 / 1024.0);
        }
        println!(
            "{}",
            json!({"requested": names, "returned_planes": a.channels.len(), "shared": true,
            "first_ms": first.as_secs_f64()*1000.0, "repeat_ms": warm.as_secs_f64()*1000.0, "holdings": Accountant::global().holdings()})
        );
    }
    pool.forget(&f.path);
}

fn measure(s: &Session, pool: &MediaPool, stage: &str) -> u64 {
    let cid = s.active_comp_id().expect("active composition");
    let before = pool.stats();
    let layers = s.layer_cache.stats();
    let start = Instant::now();
    let image = s.render(cid, Tick::ZERO, RenderOpts { backend: Backend::Cpu, ..Default::default() });
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!((image.width, image.height), (1920, 1080));
    let hash = image.data.iter().flatten().fold(0xcbf2_9ce4_8422_2325_u64, |h, v| {
        assert!(v.is_finite());
        (h ^ u64::from(v.to_bits())).wrapping_mul(0x100_0000_01b3)
    });
    let m = pool.stats();
    let l = s.layer_cache.stats();
    assert!(m.bytes <= MEDIA && l.bytes <= LAYERS);
    println!(
        "{}",
        json!({"stage": stage, "ms": ms, "rgba_f32_hash": format!("{hash:016x}"),
        "picture_decodes": m.decodes-before.decodes, "media_hits": m.hits-before.hits,
        "media_bytes": m.bytes, "recent_bytes": m.recent_bytes, "layer_hits": l.hits-layers.hits,
        "layer_misses": l.misses-layers.misses, "layer_bytes": l.bytes, "holdings": Accountant::global().holdings()})
    );
    hash
}

fn main() {
    if !std::env::args().any(|a| a == "--run") {
        eprintln!("Pass --run to create the temporary 197 MB EXR and render the composition.");
        return;
    }
    rayon::ThreadPoolBuilder::new().num_threads(4).build_global().expect("bounded worker pool");
    let temp = tempfile::tempdir().expect("temporary folder");
    let path = temp.path().join("plate.exr");
    plate(&path);
    let mut s = effectcraft_host::session();
    let pool = Arc::new(MediaPool::with_budget(MEDIA));
    pool.set_cache_budget(MEDIA);
    s.footage = pool.clone();
    s.layer_cache.set_budget(LAYERS);
    Accountant::global().set_budget(768 << 20);
    s.prefs.disk.disk_cache_enabled = false;
    s.configure_disk_cache();
    let item = ItemId(execute(&mut s, "file.import", json!({"paths": [path.to_string_lossy()]}))["items"][0].as_u64().expect("plate"));
    execute(&mut s, "comp.new", json!({"name":"EXR shot", "width":1920, "height":1080, "frameRate":30, "duration":1}));
    Arc::make_mut(&mut s.project).settings.bit_depth = BitDepth::Bpc32;
    let mut top = Value::Null;
    for i in 0..40 {
        let layer = execute(&mut s, "layer.addItem", json!({"item": item.0}))["layer"].clone();
        execute(&mut s, "prop.set", json!({"layer":layer, "path":"transform/opacity", "value":10.0 + f64::from(i % 5)}));
        if i % 5 == 4 {
            execute(&mut s, "effect.apply", json!({"layers":[layer], "effect":"EXtractoR"}));
            execute(&mut s, "prop.set", json!({"layer":layer, "path":"effects/#1/red", "value":format!("light{:02}.R",i % 4)}));
        }
        top = layer;
    }
    assert_eq!(s.active_comp().expect("comp").layers.len(), 40);
    println!(
        "{}",
        json!({"file_bytes":path.metadata().expect("size").len(), "layers":40, "channels":24,
        "media_budget":pool.budget(), "layer_budget":s.layer_cache.budget(), "common_budget":Accountant::global().budget()})
    );
    probe(&s, &pool, item);
    s.layer_cache.clear();
    let cold = measure(&s, &pool, "cold");
    assert_eq!(cold, measure(&s, &pool, "repeat"));
    execute(&mut s, "prop.set", json!({"layer":top, "path":"effects/#1/red", "value":"light19.R"}));
    let edited = measure(&s, &pool, "edit");
    assert_ne!(cold, edited, "switching the top layer's source channel should change the render");
    s.layer_cache.clear();
    pool.clear_frames();
    if let ItemKind::Footage(f) = &s.project.item(item).expect("plate").kind {
        pool.forget(&f.path);
    }
    assert_eq!(edited, measure(&s, &pool, "edit_after_clear"), "cached and fresh edited pixels must agree");
}
