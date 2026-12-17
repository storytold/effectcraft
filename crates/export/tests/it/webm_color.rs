//! WebM renders (VP9 and AV1) describe the frames each writer made in the Video track's Matroska
//! `Colour` element (#2925), read back with craft-media's demuxer and, when installed, ffprobe as
//! an external oracle. The two writers convert to Y'CbCr separately, so the matrix is expected per
//! codec, checked against AV1's own sequence header and against the pixels of a red frame.

use std::path::Path;
use std::process::Command;

use craft_media::matroska::{self, TrackKind};
use effectcraft_color::Label;
use effectcraft_export::render_queue::{OutputFormat, OutputModule, RenderSettings, TimeSpan, WebmVideoCodec};
use effectcraft_export::{Job, export};
use effectcraft_project::{ColorSpace, Comp, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_render::NoFootage;
use effectcraft_time::{FrameRate, Tick};

const CODECS: [(WebmVideoCodec, &str); 2] = [(WebmVideoCodec::Vp9, "vp9"), (WebmVideoCodec::Av1, "av1")];

/// (name, Output color space, H.273 primaries and transfer, matrix for VP9 and for AV1, the
/// primaries and transfer as ffprobe names them)
const ROWS: &[(&str, Option<ColorSpace>, [u64; 2], [u64; 2], [&str; 2])] = &[
    ("default", None, [1, 1], [1, 1], ["bt709", "bt709"]),
    ("rec2020", Some(ColorSpace::Rec2020), [9, 1], [1, 1], ["bt2020", "bt709"]),
    ("p3", Some(ColorSpace::DisplayP3), [12, 13], [1, 1], ["smpte432", "iec61966-2-1"]),
    ("pq", Some(ColorSpace::Rec2100Pq), [9, 16], [1, 1], ["bt2020", "smpte2084"]),
    ("hlg", Some(ColorSpace::Rec2100Hlg), [9, 18], [1, 1], ["bt2020", "arib-std-b67"]),
];

fn render(working: ColorSpace, output: Option<ColorSpace>, color: [f32; 3], codec: WebmVideoCodec, path: &Path) {
    let mut p = Project::default();
    p.settings.working_space = Some(working);
    p.settings.output_space = output;
    let mut comp = Comp::new(64, 48, FrameRate::new(10, 1), Tick::from_seconds_f64(0.2));
    let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color, width: 64, height: 48, pixel_aspect: 1.0 }));
    comp.layers.push(build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item: sid }, (64, 48), None));
    let comp = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let om = OutputModule { webm_codec: codec, ..OutputModule::for_format(OutputFormat::WebM) };
    let out = path.to_string_lossy().to_string();
    let job = Job {
        project: &p,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp,
        settings: &settings,
        output: &om,
        path: &out,
        sink: None,
        options: Default::default(),
        nested_switches: true,
    };
    export(&job, &mut |_| true).expect("export");
}

/// The video track's `Colour` (matrix, range, transfer, primaries) and its first frame.
fn demux(path: &Path) -> ([Option<u64>; 4], Vec<u8>) {
    let bytes = std::fs::read(path).expect("read movie");
    let mkv = matroska::open(bytes.as_slice()).expect("demux");
    let track = mkv.track_of_kind(TrackKind::Video).expect("video track");
    let c = mkv.tracks[track].video.as_ref().and_then(|v| v.color.clone()).unwrap_or_default();
    let frame = mkv.read_sample(&bytes, track, 0).expect("first frame");
    ([c.matrix_coefficients, c.range, c.transfer_characteristics, c.primaries], frame)
}

/// The decoded centre pixel as limited-range Y'CbCr in 0..1 and ±0.5, plus the matrix the
/// bitstream itself carries (AV1's sequence header `matrix_coefficients`; VP9's `color_space`
/// only has a BT.709 code, 2, which is H.273 matrix 1).
fn decode_centre(codec: WebmVideoCodec, frame: &[u8]) -> ([f32; 3], u64) {
    let norm = |v: f32, bits: u32, chroma: bool| {
        let v = v / (1u32 << (bits - 8)) as f32;
        if chroma { (v - 128.0) / 224.0 } else { (v - 16.0) / 219.0 }
    };
    match codec {
        WebmVideoCodec::Vp9 => {
            use craft_video::vp9::decode::{Decoder, Plane};
            let pic = Decoder::with_threads(1).decode(frame, 0).expect("vp9 decode").remove(0);
            let at = |p: &Plane, i: usize| match p {
                Plane::U8(v) => v[i] as f32,
                Plane::U16(v) => v[i] as f32,
            };
            let (x, y) = (pic.width as usize / 2, pic.height as usize / 2);
            let ci = (y / 2) * pic.uv_stride + x / 2;
            let bits = pic.bit_depth;
            let ycc = [norm(at(&pic.y, y * pic.y_stride + x), bits, false), norm(at(&pic.u, ci), bits, true), norm(at(&pic.v, ci), bits, true)];
            assert_eq!(pic.color.color_space, 2, "vp9 bitstream color_space");
            (ycc, 1)
        }
        _ => {
            let pic = craft_video::av1::decode::Decoder::with_threads(1).decode(frame).expect("av1 decode").remove(0);
            let (x, y) = (pic.width as usize / 2, pic.height as usize / 2);
            let (yw, cw) = (pic.plane_width(0) as usize, pic.plane_width(1) as usize);
            let ci = (y >> pic.subsampling_y) * cw + (x >> pic.subsampling_x);
            let bits = pic.bit_depth as u32;
            let p = &pic.planes;
            ([norm(p[0][y * yw + x] as f32, bits, false), norm(p[1][ci] as f32, bits, true), norm(p[2][ci] as f32, bits, true)], pic.matrix_coefficients.into())
        }
    }
}

/// R'G'B' (0..255, clamped) from Y'CbCr with H.273 matrix 1 (BT.709) or 9 (BT.2020 NCL).
fn to_rgb([y, cb, cr]: [f32; 3], matrix: u64) -> [f32; 3] {
    let (kr, kb) = match matrix {
        1 => (0.2126, 0.0722),
        9 => (0.2627, 0.0593),
        m => panic!("no coefficients for matrix {m}"),
    };
    let r = y + 2.0 * (1.0 - kr) * cr;
    let b = y + 2.0 * (1.0 - kb) * cb;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    [r, g, b].map(|c| c.clamp(0.0, 1.0) * 255.0)
}

fn off_red(rgb: [f32; 3]) -> f32 {
    rgb.iter().zip([255.0, 0.0, 0.0]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
}

/// ffprobe's primaries, transfer, matrix and range for the video stream, or `None` when ffprobe is
/// not installed. Any other failure to run it fails the test.
fn ffprobe_tags(path: &Path) -> Option<Vec<String>> {
    let out = match Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=color_primaries,color_transfer,color_space,color_range",
            "-of",
            "default=nw=1",
        ])
        .arg(path)
        .output()
    {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => panic!("could not run ffprobe: {e}"),
    };
    assert!(out.status.success(), "ffprobe rejected {}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let tag = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).unwrap_or("").to_string();
    Some(vec![tag("color_primaries"), tag("color_transfer"), tag("color_space"), tag("color_range")])
}

#[test]
fn webm_colour_describes_the_frames() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (ci, (codec, label)) in CODECS.into_iter().enumerate() {
        for &(name, output, [primaries, transfer], matrices, names) in ROWS {
            let path = dir.path().join(format!("{label}_{name}.webm"));
            render(ColorSpace::Srgb, output, [0.75, 0.25, 0.5], codec, &path);
            let matrix = matrices[ci];

            let (colour, frame) = demux(&path);
            assert_eq!(colour, [Some(matrix), Some(1), Some(transfer), Some(primaries)], "{label} {name}: Colour (matrix, range, transfer, primaries)");
            let (_, bitstream_matrix) = decode_centre(codec, &frame);
            assert_eq!(bitstream_matrix, matrix, "{label} {name}: the bitstream's matrix");

            if let Some(tags) = ffprobe_tags(&path) {
                let matrix_name = if matrix == 9 { "bt2020nc" } else { "bt709" };
                assert_eq!(tags, [names[0], names[1], matrix_name, "tv"], "{label} {name}: ffprobe stream tags");
            } else {
                crate::ffmpeg_skip("ffprobe not found: skipping the WebM stream tag oracle");
            }
        }
    }
}

/// A saturated red frame, rendered with the output space as working space so its R'G'B' stays
/// 1, 0, 0, decodes back to red through the matrix the `Colour` element names, and not through
/// the other one: a label that disagrees with the writer's conversion shows up here even when
/// the container and the expected tag agree.
#[test]
fn webm_red_decodes_red_through_the_labelled_matrix() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (codec, label) in CODECS {
        for (name, space) in [("default", ColorSpace::Srgb), ("pq", ColorSpace::Rec2100Pq), ("hlg", ColorSpace::Rec2100Hlg)] {
            let path = dir.path().join(format!("{label}_{name}_red.webm"));
            render(space, (space != ColorSpace::Srgb).then_some(space), [1.0, 0.0, 0.0], codec, &path);
            let ([matrix, ..], frame) = demux(&path);
            let matrix = matrix.expect("Colour matrix");
            let (ycc, _) = decode_centre(codec, &frame);
            let other = if matrix == 1 { 9 } else { 1 };
            let (labelled, unlabelled) = (to_rgb(ycc, matrix), to_rgb(ycc, other));
            assert!(off_red(labelled) <= 4.0, "{label} {name}: matrix {matrix} gives {labelled:?}, not red");
            assert!(
                off_red(unlabelled) > off_red(labelled) + 4.0,
                "{label} {name}: matrix {other} ({unlabelled:?}) is as close to red as matrix {matrix} ({labelled:?})"
            );
        }
    }
}
