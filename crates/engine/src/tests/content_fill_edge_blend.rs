//! Native Content-Aware Fill Edge Blend through Generate Fill Layer and its job runner.

use super::{FPS, Image, LayerId, Session, Tick, json, setup};
use crate::cmd::content_fill::{FillPlan, run_plan};
use effectcraft_raster::inpaint::{FillInput, FillMethod, FillOpts, Frames, HoleMask, dilate, fill_sequence};
use effectcraft_render::{FootageSource, LayerCache, passes::block_on};
use std::path::Path;
use std::sync::{Arc, Mutex};

const SIZE: (u32, u32) = (48, 32);
const FRAMES: i64 = 3;

fn frame(index: u32, cut: bool) -> Image {
    let color = match index {
        0 => [1.0, 0.0, 0.0, 1.0],
        1 => [0.0, 1.0, 0.0, 1.0],
        _ => [0.0, 0.0, 1.0, 1.0],
    };
    let mut image = Image::filled(SIZE.0, SIZE.1, color);
    if cut {
        for y in 10..18 {
            for x in 20..28 {
                image.set(x, y, [0.0; 4]);
            }
        }
    }
    image
}

#[test]
fn edge_blend_publishes_a_frame_before_reading_the_next() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("output");
    let first = dir.join("fill_00000.png");
    let (mut session, _, _, _) = setup(SIZE.0, SIZE.1, 0.12, move |index| {
        if index == 1 {
            assert!(first.is_file(), "the first frame should be saved before the renderer asks for the second source frame");
        }
        frame(index, false)
    });
    session.execute("layer.addMask", json!({"rect": [20.0, 10.0, 8.0, 8.0], "mode": "subtract"})).unwrap();
    let result = session.execute("contentFill.generate", json!({"method": "edgeBlend", "outputDir": dir, "wait": true})).unwrap();
    assert_eq!(result["frames"], FRAMES);
}

#[test]
fn the_reference_layer_is_one_of_the_composition_the_command_names() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut session, comp, clip, _) = setup(SIZE.0, SIZE.1, 0.12, |index| frame(index, true));
    session.execute("layer.newSolid", json!({"name": "Reference"})).unwrap();
    session.execute("comp.new", json!({"name": "Other"})).unwrap();
    let params = json!({"comp": comp.0, "layer": clip.0, "method": "edgeBlend", "referenceLayer": "Reference", "outputDir": tmp.path(), "wait": true});
    assert_eq!(session.execute("contentFill.generate", params).unwrap()["frames"], FRAMES);
}

struct CountedClip {
    calls: Mutex<Vec<u32>>,
    first: Option<std::path::PathBuf>,
}

impl FootageSource for CountedClip {
    fn frame(&self, _: super::ItemId, _: &super::Footage, time: Tick) -> Option<Arc<Image>> {
        if let Some(first) = &self.first {
            assert_eq!(std::fs::read(first).unwrap().as_slice(), b"previous sequence", "no output is overwritten while the source is being read");
        }
        let index = (time.seconds() * f64::from(FPS)).round() as u32;
        self.calls.lock().unwrap().push(index);
        Some(Arc::new(frame(index, index == 1)))
    }
}

fn plan(session: &Session, layer: LayerId, dir: &Path) -> FillPlan {
    let comp = session.active_comp_id().unwrap();
    let rate = session.project.comp(comp).unwrap().frame_rate;
    FillPlan {
        comp,
        layer,
        name: "Clip".into(),
        width: SIZE.0,
        height: SIZE.1,
        times: (0..FRAMES).map(|index| rate.tick_of(index)).collect(),
        method: "edgeBlend".into(),
        lighting: 1.0,
        expand: 1,
        reference: Some((layer, Tick::ZERO)),
        dir: dir.to_string_lossy().into_owned(),
    }
}

fn run(session: &Session, plan: &FillPlan, footage: &dyn FootageSource, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<Vec<String>, String> {
    block_on(run_plan(plan, &session.project, footage, None, &LayerCache::new(0), session.services.as_ref(), None, None, progress, &mut |_| {}))
}

#[test]
fn edge_blend_matches_the_sequence_oracle_with_a_clean_prefix_and_reused_output() {
    let (session, _, layer, _) = setup(SIZE.0, SIZE.1, 0.12, |index| frame(index, index == 1));
    let images: Vec<_> = (0..FRAMES as u32).map(|index| frame(index, index == 1)).collect();
    let holes = images
        .iter()
        .map(|img| {
            let mask: Vec<_> = img.data.iter().map(|pixel| pixel[3] < 0.5).collect();
            HoleMask::from_vec(&dilate(&mask, SIZE.0 as usize, SIZE.1 as usize, 1))
        })
        .collect();
    let input = FillInput { frames: Frames::Memory(images), holes, references: vec![(0, frame(2, false))] };
    let opts = FillOpts { method: FillMethod::EdgeBlend, lighting: 1.0, ..Default::default() };
    let expected = fill_sequence(&input, &opts, &mut |_, _| true).unwrap();

    for reuse in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let first = reuse.then(|| tmp.path().join("fill_00000.png"));
        if let Some(first) = &first {
            std::fs::write(first, b"previous sequence").unwrap();
        }
        let footage = CountedClip { calls: Mutex::default(), first };
        let mut last = 0;
        let paths = run(&session, &plan(&session, layer, tmp.path()), &footage, &mut |done, total| {
            assert!(done >= last && done <= total);
            last = done;
            true
        })
        .unwrap();
        assert_eq!(*footage.calls.lock().unwrap(), [0, 1, 2], "no frame is rendered twice, including the clean prefix and unused reference");
        assert_eq!(paths.len(), expected.len());
        for (index, (file, image)) in paths.iter().zip(&expected).enumerate() {
            assert_eq!(Path::new(file).file_name().unwrap().to_str().unwrap(), format!("fill_{index:05}.png"));
            let actual = image::open(file).unwrap().to_rgba8();
            let oracle: Vec<_> = image.data.iter().flatten().map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8).collect();
            assert_eq!(actual.as_raw(), &oracle, "frame {index}");
        }
    }
}

#[test]
fn edge_blend_without_a_hole_leaves_existing_numbered_pngs_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let first = tmp.path().join("fill_00000.png");
    std::fs::write(&first, b"previous sequence").unwrap();
    let (mut session, _, _, _) = setup(SIZE.0, SIZE.1, 0.12, |index| frame(index, false));
    let result = session.execute("contentFill.generate", json!({"method": "edgeBlend", "outputDir": tmp.path(), "wait": true}));
    assert!(result.unwrap_err().to_string().contains("no transparent area"));
    assert_eq!(std::fs::read(first).unwrap().as_slice(), b"previous sequence");
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
}

#[test]
fn edge_blend_with_an_initial_hole_only_needs_the_png_sink() {
    #[derive(Default)]
    struct PngSink {
        writes: Mutex<Vec<(String, usize)>>,
        probes: Mutex<Vec<String>>,
    }
    impl crate::Services for PngSink {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            std::fs::read(path)
        }

        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            self.writes.lock().unwrap().push((path.to_owned(), data.len()));
            Ok(())
        }

        fn exists(&self, path: &str) -> bool {
            self.probes.lock().unwrap().push(path.to_owned());
            Path::new(path).exists()
        }

        fn store_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            self.write_file(path, data)
        }
    }

    let (session, _, layer, _) = setup(SIZE.0, SIZE.1, 0.12, |index| frame(index, true));
    // The host can keep PNGs even when its destination cannot be opened as a native scratch directory.
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let plan = plan(&session, layer, &blocked.path().join("output"));
    let sink = PngSink::default();
    let mut progress = |done, _| {
        if done == 1 {
            assert_eq!(sink.probes.lock().unwrap().as_slice(), std::slice::from_ref(&plan.dir), "only the absent directory should be checked up front");
        }
        true
    };
    let paths = block_on(run_plan(&plan, &session.project, session.footage.as_ref(), None, &LayerCache::new(0), &sink, None, None, &mut progress, &mut |_| {}))
        .unwrap();
    let written = sink.writes.into_inner().unwrap();
    assert_eq!(written.len(), FRAMES as usize);
    assert!(written.iter().zip(paths).all(|((path, bytes), returned)| path == &returned && *bytes > 0));
    assert_eq!(blocked.as_file().metadata().unwrap().len(), 0);
}

#[test]
fn edge_blend_cancel_and_write_failure_remove_partial_output() {
    let (session, _, layer, _) = setup(SIZE.0, SIZE.1, 0.12, |index| frame(index, true));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("cancelled");
    let first = dir.join("fill_00000.png");
    let cancelled = run(&session, &plan(&session, layer, &dir), session.footage.as_ref(), &mut |_, _| !first.exists());
    assert_eq!(cancelled.unwrap_err(), crate::render_queue::CANCELLED);
    assert!(!dir.exists(), "cancellation removes the frame and the directory created for the job");

    let blocked = tmp.path().join("fill_00001.png");
    std::fs::create_dir(&blocked).unwrap();
    let failed = run(&session, &plan(&session, layer, tmp.path()), session.footage.as_ref(), &mut |_, _| true);
    assert!(failed.unwrap_err().contains("fill_00001.png"));
    assert!(blocked.is_dir(), "the pre-existing path survives a failed write");
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
}
