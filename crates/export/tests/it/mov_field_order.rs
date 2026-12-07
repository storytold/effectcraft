//! A QuickTime movie rendered with Field Render on says so in its `fiel` atom (#4215): two fields
//! per frame, upper field first or lower field first. A progressive render writes no `fiel`.

use craft_media::isobmff::{FieldInfo, TrackKind};
use effectcraft_color::Label;
use effectcraft_export::render_queue::{FieldRender, OutputFormat, OutputModule, RenderSettings, TimeSpan};
use effectcraft_export::{Job, export};
use effectcraft_project::{Comp, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_render::NoFootage;
use effectcraft_time::{FrameRate, Tick};

use crate::support::out_dir;

#[test]
fn field_render_is_flagged_as_interlaced_in_mov_movies() {
    let dir = out_dir("mov_field_order");
    let rows = [
        (OutputFormat::ProRes, FieldRender::Off, None),
        (OutputFormat::ProRes, FieldRender::UpperFirst, Some(FieldInfo { fields: 2, detail: 1 })),
        (OutputFormat::ProRes, FieldRender::LowerFirst, Some(FieldInfo { fields: 2, detail: 6 })),
        (OutputFormat::Uncompressed, FieldRender::UpperFirst, Some(FieldInfo { fields: 2, detail: 1 })),
    ];
    for (i, (format, field_render, want)) in rows.into_iter().enumerate() {
        let mut p = Project::default();
        let mut comp = Comp::new(64, 48, FrameRate::new(10, 1), Tick::from_seconds_f64(0.2));
        let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color: [0.75, 0.25, 0.5], width: 64, height: 48, pixel_aspect: 1.0 }));
        comp.layers.push(build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item: sid }, (64, 48), None));
        let comp = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));

        let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, field_render, ..Default::default() };
        let output = OutputModule::for_format(format);
        let path = dir.join(format!("{i}.mov")).to_string_lossy().to_string();
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp,
            settings: &settings,
            output: &output,
            path: &path,
            sink: None,
            options: Default::default(),
            nested_switches: true,
        };
        export(&job, &mut |_| true).expect("export");

        let bytes = std::fs::read(&path).expect("read movie");
        let mov = craft_media::isobmff::open(bytes.as_slice()).expect("demux");
        let track = mov.tracks.iter().find(|t| t.kind == TrackKind::Video).expect("video track");
        let got = track.entries[0].video.as_ref().and_then(|v| v.field_info);
        assert_eq!(got, want, "{format:?} with {field_render:?}: fiel");
    }
}
