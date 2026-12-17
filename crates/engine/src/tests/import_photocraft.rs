//! PhotoCraft bundles written from synthetic manifest data.

use effectcraft_color::BlendMode;
use effectcraft_project::{ItemId, ItemKind, LayerSource};
use serde_json::{Value, json};

use crate::Session;

struct Import;

impl crate::Importer for Import {
    fn probe(&self, path: &str) -> Result<effectcraft_project::Footage, String> {
        effectcraft_media::probe(path).map_err(|e| e.to_string())
    }
}

fn surface(color: &str) -> Value {
    json!({"format":{"mode":"Rgb","sample":"U8","alpha":true},"default":color,"tiles":[]})
}

fn layer(name: &str, visible: bool, opacity: f32, blend: &str, content: Value) -> Value {
    json!({"name":name,"visible":visible,"opacity":opacity,"blend":blend,"content":content})
}

fn bundle(layers: Value) -> Vec<u8> {
    bundle_sized(layers, (8, 6))
}

fn bundle_sized(layers: Value, size: (u32, u32)) -> Vec<u8> {
    let manifest = json!({"format_version":1,"generator":"synthetic PhotoCraft fixture",
        "document":{"size":{"width":size.0,"height":size.1},"resolution_dpi":72.0,"mode":"Rgb","depth":"U8","layers":layers},
        "thumbnail":null,"composite":"composite/preview.png"});
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(4, 3, image::Rgba([20, 30, 40, 255]))).write_to(&mut png, image::ImageFormat::Png).unwrap();
    effectcraft_lottie::zip::store(&[("manifest.json".into(), serde_json::to_vec(&manifest).unwrap()), ("composite/preview.png".into(), png.into_inner())])
}

fn fixture(name: &str, layers: Value) -> String {
    fixture_bytes(name, bundle(layers))
}

fn fixture_bytes(name: &str, bytes: Vec<u8>) -> String {
    let dir = std::env::temp_dir().join(format!("effectcraft-pcraft-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn photocraft_composite_imports_as_footage() {
    let path = fixture("composite.pcraft", json!([]));
    let mut s = Session { importer: Some(std::sync::Arc::new(Import)), ..Default::default() };
    let r = s.execute("file.import", json!({"paths":[path]})).unwrap();
    assert!(r["errors"].as_array().unwrap().is_empty(), "{r}");
    let id = ItemId(r["items"][0].as_u64().unwrap());
    let ItemKind::Footage(f) = &s.project.item(id).unwrap().kind else { panic!("not footage") };
    assert_eq!((f.path.as_str(), f.width, f.height, f.codec.as_str()), (path.as_str(), 4, 3, "PhotoCraft"));
    assert!(r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().is_some_and(|w| w.contains("4 × 3") && w.contains("8 × 6"))), "{r}");
    let image = effectcraft_media::MediaPool::new().frame_at(f, effectcraft_time::Tick::ZERO).unwrap();
    assert_eq!((image.width, image.height), (4, 3));
    assert!((image.data[0][0] - 20.0 / 255.0).abs() < 1e-6);
    std::fs::remove_file(path).unwrap();
}

/// #4839: reloading the composite repeats its canvas note; reloading one layer of a document
/// doesn't, as a layer doesn't show the composite.
#[test]
fn photocraft_reload_notes_the_canvas_for_the_composite_only() {
    let path = fixture("reload.pcraft", json!([layer("Art", true, 1.0, "Normal", json!({"kind":"raster","surface":surface("ff0000ff")}))]));
    let mut s = Session { importer: Some(std::sync::Arc::new(Import)), ..Default::default() };
    let whole = s.execute("file.import", json!({"paths": [path]})).unwrap();
    assert_eq!(whole["warnings"].as_array().unwrap().len(), 1, "{whole}");
    assert_eq!(s.execute("file.reloadFootage", json!({"item": whole["items"][0]})).unwrap()["warnings"], whole["warnings"]);
    s.execute("file.import", json!({"paths": [path], "importAs": "composition"})).unwrap();
    let layer = s.project.items.values().find(|i| matches!(&i.kind, ItemKind::Footage(f) if f.layer.is_some())).unwrap().id;
    let r = s.execute("file.reloadFootage", json!({"item": layer.0})).unwrap();
    assert_eq!((&r["reloaded"], &r["warnings"]), (&json!(1), &json!([])));
    std::fs::remove_file(path).unwrap();
}

/// #4839: a composite saved without a codec (an older project) still gets its canvas note when it
/// is relinked.
#[test]
fn relinking_a_photocraft_composite_without_a_codec_notes_the_canvas() {
    let path = fixture("no-codec.pcraft", json!([]));
    let mut s = Session { importer: Some(std::sync::Arc::new(Import)), ..Default::default() };
    let whole = s.execute("file.import", json!({"paths": [path]})).unwrap();
    assert_eq!(whole["warnings"].as_array().unwrap().len(), 1, "{whole}");
    let ItemKind::Footage(f) = &mut std::sync::Arc::make_mut(&mut s.project).item_mut(ItemId(whole["items"][0].as_u64().unwrap())).unwrap().kind else {
        panic!("not footage")
    };
    f.codec.clear();
    let found = std::path::Path::new(&path).with_file_name("no-codec-found");
    std::fs::create_dir_all(&found).unwrap();
    std::fs::rename(&path, found.join("no-codec.pcraft")).unwrap();
    let r = s.execute("file.relinkFootage", json!({"folder": found, "wait": true})).unwrap();
    assert_eq!((&r["relinked"], &r["warnings"]), (&json!(1), &whole["warnings"]), "{r}");
    std::fs::remove_dir_all(found).unwrap();
}

#[test]
fn photocraft_composition_keeps_layer_names_visibility_opacity_and_blend() {
    let layers = json!([
        layer("Bottom", true, 1.0, "Normal", json!({"kind":"raster","surface":surface("ff0000ff")})),
        layer("Hidden", false, 0.25, "Multiply", json!({"kind":"text","cache":surface("00ff0080")})),
        layer(
            "Group",
            true,
            1.0,
            "Normal",
            json!({"kind":"group","children":[
                layer("Nested", true, 0.5, "Screen", json!({"kind":"shape","cache":surface("0000ffff")}))
            ]})
        )
    ]);
    let path = fixture("layered.pcraft", layers);
    let mut s = Session::default();
    let before = s.project.items.len();
    let r = s.execute("file.import", json!({"paths":[path],"importAs":"composition"})).unwrap();
    assert_eq!(r["comps"].as_array().unwrap().len(), 1, "{r}");
    assert!(r["errors"].as_array().unwrap().is_empty(), "{r}");
    assert!(
        r["warnings"].as_array().unwrap().iter().any(|e| e.as_str().is_some_and(|e| e.contains("Some masks, effects and profiles are unsupported"))),
        "{r}"
    );
    let cid = ItemId(r["comps"][0].as_u64().unwrap());
    let c = s.project.comp(cid).unwrap();
    assert_eq!((c.width, c.height), (8, 6));
    let bottom = c.layers.iter().find(|l| l.name == "Bottom").unwrap();
    assert!(matches!(bottom.source, LayerSource::Footage { .. }));
    let hidden = c.layers.iter().find(|l| l.name == "Hidden").unwrap();
    assert!(!hidden.switches.video);
    assert_eq!(hidden.blend_mode, BlendMode::Multiply);
    assert_eq!(hidden.props.prop("transform/opacity").unwrap().value.as_f64(), 25.0);
    let group = c.layers.iter().find(|l| l.name == "Group").unwrap();
    let LayerSource::Comp { item } = group.source else { panic!("group is not a precomposition") };
    let nested = &s.project.comp(item).unwrap().layers[0];
    assert_eq!(nested.name, "Nested");
    assert_eq!(nested.blend_mode, BlendMode::Screen);
    assert_eq!(nested.props.prop("transform/opacity").unwrap().value.as_f64(), 50.0);
    let LayerSource::Footage { item } = nested.source else { panic!("nested layer is not footage") };
    let ItemKind::Footage(f) = &s.project.item(item).unwrap().kind else { panic!("not footage") };
    assert_eq!(f.layer.as_ref().unwrap().index, 3);
    let image = effectcraft_media::MediaPool::new().frame_at(f, effectcraft_time::Tick::ZERO).unwrap();
    assert_eq!((image.width, image.height), (8, 6));
    assert_eq!(image.data[0], [0.0, 0.0, 1.0, 1.0]);
    let saved = s.project.to_json();
    let limits = craft_doc::Limits::default();
    assert_eq!(craft_doc::info(saved.as_bytes(), &limits).unwrap().kind, craft_doc::Kind::EffectCraft);
    let written = craft_doc::outline(saved.as_bytes(), &limits).unwrap();
    assert!(written.pages.iter().any(|p| p.layers.iter().any(|l| l.name == "Hidden")));
    assert!(craft_doc::renditions(saved.as_bytes(), &limits).unwrap().is_empty());
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.items.len(), before);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn photocraft_composition_notes_arrive_before_a_background_footage_job() {
    let layered = fixture("background-layered.pcraft", json!([layer("Bottom", true, 1.0, "Normal", json!({"kind":"raster","surface":surface("ff0000ff")}))]));
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255]))).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let still = fixture_bytes("background-still.png", png.into_inner());
    let mut s = Session { importer: Some(std::sync::Arc::new(Import)), ..Default::default() };
    let r = s.execute("file.import", json!({"paths":[layered, still],"importAs":"composition","background":true})).unwrap();
    assert!(r["errors"].as_array().unwrap().is_empty(), "{r}");
    let notes = |r: &Value| r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().is_some_and(|w| w.contains("Some masks, effects and profiles")));
    assert!(notes(&r), "the composition already exists, so a canceled job must not hide its notes: {r}");
    let toast = s.drain_events().into_iter().find_map(|e| match e {
        crate::Event::Toast { message, error } if message.contains("Some masks, effects and profiles") => Some(error),
        _ => None,
    });
    assert_eq!(toast, Some(false), "the composition was imported, so its notes are shown as a notice, not an error");
    s.execute("jobs.wait", json!({})).unwrap();
    let done = s.drain_events().into_iter().find_map(|e| match e {
        crate::Event::Toast { message, error } if message.starts_with("Imported") => Some((message, error)),
        _ => None,
    });
    let (done, error) = done.expect("the finished job shows its own toast");
    assert!(!error, "{done}");
    let shown = done.lines().next().unwrap_or_default();
    assert!(
        shown.contains("Some masks, effects and profiles"),
        "the job's toast replaces the notice in the window, so its first line repeats the notes: {done}"
    );
    std::fs::remove_file(layered).unwrap();
    std::fs::remove_file(still).unwrap();
}

#[test]
fn photocraft_composition_notes_from_several_files_share_one_notice() {
    let first = fixture("background-first.pcraft", json!([layer("Bottom", true, 1.0, "Normal", json!({"kind":"raster","surface":surface("ff0000ff")}))]));
    let second = fixture("background-second.pcraft", json!([layer("Bottom", true, 1.0, "Normal", json!({"kind":"raster","surface":surface("00ff00ff")}))]));
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255]))).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let still = fixture_bytes("background-third.png", png.into_inner());
    let mut s = Session { importer: Some(std::sync::Arc::new(Import)), ..Default::default() };
    let r = s.execute("file.import", json!({"paths":[first, second, still],"importAs":"composition","background":true})).unwrap();
    assert_eq!(r["warnings"].as_array().unwrap().len(), 2, "{r}");
    let notices: Vec<String> = s
        .drain_events()
        .into_iter()
        .filter_map(|e| match e {
            crate::Event::Toast { message, error: false } => Some(message),
            _ => None,
        })
        .collect();
    let [notice] = notices.as_slice() else { panic!("one notice for both compositions: {notices:?}") };
    assert!(notice.lines().next().unwrap_or_default().ends_with("(and 1 more)"), "the shown line says another note is on hover: {notice}");
    assert_eq!(notice.lines().count(), 3, "{notice}");
    s.execute("jobs.wait", json!({})).unwrap();
    for path in [first, second, still] {
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn photocraft_optional_canvas_metadata_does_not_block_probed_footage() {
    struct Metadata(bool);
    impl crate::Services for Metadata {
        fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
            if self.0 {
                Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "metadata unavailable"))
            } else {
                Ok(b"invalid optional metadata".to_vec())
            }
        }
        fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "read only"))
        }
    }
    for unreadable in [true, false] {
        let path = fixture(&format!("optional-metadata-{unreadable}.pcraft"), json!([]));
        let mut s = Session { services: std::sync::Arc::new(Metadata(unreadable)), importer: Some(std::sync::Arc::new(Import)), ..Default::default() };
        let result = s.execute("file.import", json!({"paths":[path]})).unwrap();
        assert!(result["errors"].as_array().unwrap().is_empty(), "{result}");
        assert_eq!(result["items"].as_array().unwrap().len(), 1, "a successful media probe must survive an optional warning failure");
        let id = ItemId(result["items"][0].as_u64().unwrap());
        let ItemKind::Footage(f) = &s.project.item(id).unwrap().kind else { panic!("not footage") };
        assert_eq!((f.width, f.height), (4, 3));
        assert_eq!(
            effectcraft_media::MediaPool::new().frame_at(f, effectcraft_time::Tick::ZERO).unwrap().data[0],
            [20.0 / 255.0, 30.0 / 255.0, 40.0 / 255.0, 1.0]
        );
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn photocraft_masks_and_sample_depths_decode_through_the_media_pool() {
    use effectcraft_project::{AlphaMode, Footage, SourceLayer};
    for (sample, color, expected) in [
        ("U8", "ff0000ff", 1.0),
        ("U16", "ffff00000000ffff", 1.0),
        ("F32", "0000803e00000000000000000000803f", 0.5370987),
        ("F32", "0000c07f00000000000000000000803f", 0.0),
    ] {
        let content = json!({"kind":"raster","surface":{"format":{"mode":"Rgb","sample":sample,"alpha":true},"default":color,"tiles":[]}});
        let mut raster = layer("Masked", true, 1.0, "Normal", content);
        raster["mask"] = json!({"enabled":true,"density":0.5,"feather":if sample == "U16" { 0.75 } else { 0.0 },
            "surface":{"format":{"mode":"Grayscale","sample":"U8","alpha":false},"default":"80","tiles":[]}});
        let path = fixture(&format!("masked-{sample}.pcraft"), json!([raster]));
        let mut f = Footage {
            path: path.clone(),
            width: 8,
            height: 6,
            has_video: true,
            alpha: AlphaMode::Straight,
            layer: Some(SourceLayer { index: 0, name: "Masked".into(), layer_size: false, embedded: None, placed: false }),
            ..Default::default()
        };
        let pool = effectcraft_media::MediaPool::new();
        let image = pool.frame_at(&f, effectcraft_time::Tick::ZERO).unwrap();
        let coverage = 1.0 - 0.5 * (1.0 - 128.0 / 255.0);
        assert!((image.data[0][0] - expected * coverage).abs() < 1e-5, "{sample}: {:?}", image.data[0]);
        assert!((image.data[0][3] - coverage).abs() < 1e-6);
        f.alpha = AlphaMode::Premultiplied;
        let image = pool.frame_at(&f, effectcraft_time::Tick::ZERO).unwrap();
        assert!((image.data[0][0] - expected * coverage).abs() < 1e-5, "masked premultiplied {sample}: {:?}", image.data[0]);
        assert!((image.data[0][3] - coverage).abs() < 1e-6);
        f.alpha = AlphaMode::Ignore;
        let image = pool.frame_at(&f, effectcraft_time::Tick::ZERO).unwrap();
        assert!((image.data[0][0] - expected).abs() < 1e-5);
        assert_eq!(image.data[0][3], 1.0, "Ignore Alpha includes the source mask");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn photocraft_overlapping_layers_render_in_source_stack_order() {
    let path = fixture(
        "stack-order.pcraft",
        json!([
            layer("Bottom", true, 1.0, "Normal", json!({"kind":"raster","surface":surface("ff0000ff")})),
            layer(
                "Group",
                true,
                1.0,
                "Normal",
                json!({"kind":"group","children":[
                    layer("Group bottom", true, 1.0, "Normal", json!({"kind":"raster","surface":surface("00ff00ff")})),
                    layer("Group top", true, 1.0, "Normal", json!({"kind":"raster","surface":surface("0000ffff")}))
                ]})
            )
        ]),
    );
    let mut s = Session { footage: std::sync::Arc::new(effectcraft_media::MediaPool::new()), ..Default::default() };
    let result = s.execute("file.import", json!({"paths":[path],"importAs":"composition"})).unwrap();
    let comp = ItemId(result["comps"][0].as_u64().unwrap());
    let image = s.render(comp, effectcraft_time::Tick::ZERO, Default::default());
    assert_eq!(image.data[0], [0.0, 0.0, 1.0, 1.0], "the source's top layer must cover both lower layers");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn photocraft_bad_metadata_and_missing_layer_pixels_report_errors() {
    use effectcraft_project::{AlphaMode, Footage, SourceLayer};
    for (name, bytes) in [
        ("empty-side.pcraft", bundle_sized(json!([]), (0, 6))),
        ("large-canvas.pcraft", bundle_sized(json!([]), (30_000, 30_000))),
        ("unsupported-fill.pcraft", bundle(json!([layer("Fill", true, 1.0, "Normal", json!({"kind":"fill"}))]))),
        ("truncated.pcraft", b"PK\x03\x04broken".to_vec()),
    ] {
        let path = fixture_bytes(name, bytes);
        let mut s = Session::default();
        let before = s.project.items.len();
        let result = s.execute("file.import", json!({"paths":[path],"importAs":"composition"})).unwrap();
        assert!(result["comps"].as_array().unwrap().is_empty(), "{name}: {result}");
        assert!(!result["errors"].as_array().unwrap().is_empty(), "{name}: {result}");
        assert_eq!(s.project.items.len(), before);
        std::fs::remove_file(path).unwrap();
    }
    let path = fixture("missing-cache.pcraft", json!([layer("Text", true, 1.0, "Normal", json!({"kind":"text"}))]));
    let mut f = Footage {
        path: path.clone(),
        width: 8,
        height: 6,
        has_video: true,
        alpha: AlphaMode::Straight,
        layer: Some(SourceLayer { index: 0, name: "Text".into(), layer_size: false, embedded: None, placed: false }),
        ..Default::default()
    };
    let pool = effectcraft_media::MediaPool::new();
    assert!(pool.frame_at(&f, effectcraft_time::Tick::ZERO).unwrap_err().to_string().contains("no saved pixels"));
    f.layer.as_mut().unwrap().index = 99;
    assert!(pool.frame_at(&f, effectcraft_time::Tick::ZERO).unwrap_err().to_string().contains("no PhotoCraft layer"));
    std::fs::remove_file(path).unwrap();
}

#[test]
#[cfg(unix)] // Sparse length checks exercise the guard without writing half a GiB.
fn photocraft_large_files_are_rejected_before_reading() {
    let path = fixture_bytes("large-sparse.pcraft", b"PK\x03\x04".to_vec());
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len((512 << 20) + 1).unwrap();
    assert!(effectcraft_media::probe(&path).unwrap_err().to_string().contains("512 MiB input limit"));
    let mut s = Session::default();
    let before = s.project.items.len();
    let r = s.execute("file.import", json!({"paths":[path],"importAs":"composition"})).unwrap();
    assert_eq!(s.project.items.len(), before);
    assert!(r["errors"].as_array().unwrap().iter().any(|e| e.as_str().is_some_and(|e| e.contains("512 MiB input limit"))), "{r}");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn photocraft_layer_buffers_are_bounded_before_decoding_pixels() {
    use effectcraft_project::{AlphaMode, Footage, SourceLayer};
    // An invalid source sample proves the budget is checked before the pixel reader.
    let mut raster = layer("Large masked layer", true, 1.0, "Normal", json!({"kind":"raster","surface":surface("invalid-pixel-sample")}));
    raster["mask"] = json!({"enabled":true,"density":1.0,"feather":4.0,
        "surface":{"format":{"mode":"Grayscale","sample":"U8","alpha":false},"default":"ff","tiles":[]}});
    let path = fixture_bytes("mask-budget.pcraft", bundle_sized(json!([raster]), (4097, 3072)));
    let f = Footage {
        path: path.clone(),
        width: 4097,
        height: 3072,
        has_video: true,
        alpha: AlphaMode::Straight,
        layer: Some(SourceLayer { index: 0, name: "Large masked layer".into(), layer_size: false, embedded: None, placed: false }),
        ..Default::default()
    };
    let error = effectcraft_media::MediaPool::new().frame_at(&f, effectcraft_time::Tick::ZERO).unwrap_err().to_string();
    assert!(error.contains("1 GiB working-buffer budget") && error.contains("Footage"), "{error}");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn photocraft_group_nesting_stays_within_the_composition_renderer_limit() {
    // Pass-through groups collapse into their parents only 13 levels deep in the renderer, so a
    // deeper one is refused instead of blending as a flattened group.
    let cases = [
        (16, "Normal", None),
        (13, "PassThrough", None),
        (14, "PassThrough", Some("13 levels")),
        (17, "Normal", Some("16 levels")),
        (17, "PassThrough", Some("13 levels")),
    ];
    for (depth, blend, refused) in cases {
        let mut layers = json!([layer("Deep pixels", true, 1.0, "Normal", json!({"kind":"raster","surface":surface("0000ffff")}))]);
        for index in 0..depth {
            layers = json!([layer(&format!("Group {index}"), true, 1.0, blend, json!({"kind":"group","children":layers}))]);
        }
        let path = fixture(&format!("nesting-{depth}-{blend}.pcraft"), layers);
        let mut s = Session { footage: std::sync::Arc::new(effectcraft_media::MediaPool::new()), ..Default::default() };
        let before = s.project.items.len();
        let result = s.execute("file.import", json!({"paths":[path],"importAs":"composition"})).unwrap();
        if let Some(levels) = refused {
            assert_eq!(s.project.items.len(), before, "unsupported nesting must not create a composition with disappearing artwork");
            assert!(
                result["errors"].as_array().unwrap().iter().any(|e| e.as_str().is_some_and(|e| e.contains(levels) && e.contains("Footage"))),
                "{depth} {blend}: {result}"
            );
        } else {
            let comp = ItemId(result["comps"][0].as_u64().unwrap());
            assert_eq!(s.render(comp, effectcraft_time::Tick::ZERO, Default::default()).data[0], [0.0, 0.0, 1.0, 1.0], "{depth} {blend}");
        }
        std::fs::remove_file(path).unwrap();
    }
}
