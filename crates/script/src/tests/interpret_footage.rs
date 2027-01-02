//! The Alpha and Fields settings of footage, on `mainSource`.

use std::sync::Arc;

use effectcraft_engine::Session;
use effectcraft_engine::project::{Footage, ItemId};
use effectcraft_render::{FootageSource, Image};
use effectcraft_time::Tick;
use serde_json::json;

use super::{Stills, ok, session};

/// Frames that are half transparent, over a white matte.
struct OverWhite;
impl FootageSource for OverWhite {
    fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
        Some(Arc::new(Image::filled(4, 4, [0.5, 0.5, 0.5, 0.5])))
    }
}

/// A session, and code that imports a still as `still` and a sequence as `clip`.
fn footage(name: &str) -> (Session, String) {
    let dir = std::env::temp_dir().join(format!("ec-script-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for n in ["still.png", "shot_0001.png", "shot_0002.png"] {
        std::fs::write(dir.join(n), b"").unwrap();
    }
    let path = dir.to_string_lossy().replace('\\', "/");
    let mut s = session();
    s.importer = Some(Arc::new(Stills));
    s.footage = Arc::new(OverWhite);
    let code = format!(
        "var still = app.project.importFile(new ImportOptions(new File('{path}/still.png'))).mainSource;
         var io = new ImportOptions(new File('{path}/shot_0001.png')); io.sequence = true;
         var clip = app.project.importFile(io).mainSource;"
    );
    (s, code)
}

#[test]
fn a_script_reads_and_sets_how_alpha_and_fields_are_interpreted() {
    let (mut s, import) = footage("interpret");
    let o = ok(
        &mut s,
        &format!(
            r#"{import}
            function show(f) {{
              return [getName(AlphaMode, f.alphaMode), f.invertAlpha, f.premulColor.join(), getName(FieldSeparationType, f.fieldSeparationType)].join(" ");
            }}
            function getName(e, v) {{ return Object.keys(e).filter(function (k) {{ return e[k] === v; }})[0]; }}
            var all = [show(clip)];
            clip.alphaMode = AlphaMode.PREMULTIPLIED;
            clip.premulColor = [0, 0.5, 1];
            clip.invertAlpha = true;
            clip.fieldSeparationType = FieldSeparationType.LOWER_FIELD_FIRST;
            all.push(show(clip), show(still));
            clip.alphaMode = AlphaMode.IGNORE;
            clip.invertAlpha = false;
            clip.fieldSeparationType = FieldSeparationType.UPPER_FIELD_FIRST;
            all.push(show(clip));
            still.guessAlphaMode();
            all.push(show(still));
            all"#
        ),
    );
    assert_eq!(
        o.result,
        json!([
            "STRAIGHT false 0,0,0 OFF",
            "PREMULTIPLIED true 0,0.5,1 LOWER_FIELD_FIRST",
            "STRAIGHT false 0,0,0 OFF",
            "IGNORE false 0,0.5,1 UPPER_FIELD_FIRST",
            "PREMULTIPLIED false 1,1,1 OFF",
        ])
    );
}

#[test]
fn a_wrong_interpretation_is_an_error() {
    let (mut s, import) = footage("interpret-errors");
    for change in [
        "clip.alphaMode = 1",
        "clip.alphaMode = 'IGNORE'",
        "clip.alphaMode = 'toString'",
        "clip.alphaMode = NaN",
        "clip.fieldSeparationType = 'toString'",
        "clip.fieldSeparationType = '5612'",
        "clip.premulColor = [0, 0]",
        "clip.premulColor = [0, 0, NaN]",
        "clip.premulColor = [0, 0, 2]",
        "clip.premulColor = '#ffffff'",
        "clip.fieldSeparationType = 1",
        "still.fieldSeparationType = FieldSeparationType.UPPER_FIELD_FIRST",
    ] {
        let o = ok(&mut s, &format!("{import} var failed = false; try {{ {change}; }} catch (e) {{ failed = true; }} failed"));
        assert_eq!(o.result, json!(true), "{change}");
    }
}
