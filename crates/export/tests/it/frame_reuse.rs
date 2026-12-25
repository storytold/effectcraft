//! Compare native output to the same export without room for retained frames.
use std::fs;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, PoisonError};

use effectcraft_color::Label;
use effectcraft_export::render_queue::{AudioOutput, Channels, OutputFormat, OutputModule, ProResProfile, RenderSettings, TimeSpan, sequence_path};
use effectcraft_export::{Job, JobOptions, REUSE_HITS, export};
use effectcraft_project::{Comp, ItemKind, LayerSource, Solid, build};
use effectcraft_render::NoFootage;

use super::support::project;

/// [`REUSE_HITS`] counts the whole process: each test here holds this so it counts only its own.
static HITS: Mutex<()> = Mutex::new(());

fn render(output: &OutputModule, budget: Option<usize>) -> (Vec<Vec<u8>>, Vec<u64>, u64) {
    // The solid starts mid-batch after a hold. Another hold follows the cut.
    let (project, comp) = project(None);
    let dir = tempfile::tempdir().unwrap();
    let png = output.format == OutputFormat::PngSequence;
    let path = dir.path().join(if png { "test_[#####].png" } else { "test.mov" });
    let path = path.to_str().unwrap();
    if png {
        // A whole skipped batch and a missing batch end.
        for k in [2, 3, 7] {
            fs::write(sequence_path(path, k), b"existing").unwrap();
        }
    }
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, skip_existing: png, ..Default::default() };
    let job = Job {
        project: &project,
        comp,
        settings: &settings,
        output,
        footage: &NoFootage,
        expr: None,
        accel: None,
        nested_switches: true,
        sink: None,
        path,
        options: JobOptions { strict_footage: true, cache_budget: budget, ..Default::default() },
    };
    let mut progress = Vec::new();
    let report = export(&job, &mut |p| {
        progress.push(p.done);
        true
    })
    .unwrap();
    let files = if png {
        (0..report.frames).map(|k| fs::read(sequence_path(path, k as i64)).unwrap()).collect()
    } else {
        assert!(report.audio);
        vec![fs::read(path).unwrap()]
    };
    (files, progress, report.bytes)
}

#[test]
fn repeated_pngs_match_fresh_files_across_skips_and_a_cut() {
    let _hits = HITS.lock().unwrap_or_else(PoisonError::into_inner);
    let output = OutputModule { channels: Channels::Rgba, ..OutputModule::for_format(OutputFormat::PngSequence) };
    rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap().install(|| {
        let hits = REUSE_HITS.load(Ordering::Relaxed);
        let actual = render(&output, None);
        assert!(REUSE_HITS.load(Ordering::Relaxed) > hits, "PNG reuse never engaged");
        assert_ne!(actual.0[4], actual.0[5]);
        assert_eq!(actual.0[7], b"existing");
        assert_eq!(actual, render(&output, Some(0)));
    });
}

#[test]
fn png_reuse_survives_misses_separated_by_hits() {
    let _hits = HITS.lock().unwrap_or_else(PoisonError::into_inner);
    let (mut project, comp) = project(None);
    // Beneath the red solid (from frame 5), add one from frame 3 and one from frame 1. In
    // batches of two that is A B | B C | C D, one miss after a hit each time, then a hold.
    let mut layered: Comp = project.comp(comp).unwrap().clone();
    let (width, height) = (32, layered.height);
    for (start, color) in [(3, [0.0, 0.0, 1.0]), (1, [0.0, 1.0, 0.0])] {
        let solid = project.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color, width, height, pixel_aspect: 1.0 }));
        let mut layer = build::layer(&mut project, &layered, "Solid", LayerSource::Solid { item: solid }, (width, height), None);
        layer.in_point = layered.frame_rate.tick_of(start);
        layered.layers.push(layer);
    }
    *project.comp_mut(comp).unwrap() = layered;
    let output = OutputModule { channels: Channels::Rgba, ..OutputModule::for_format(OutputFormat::PngSequence) };
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test_[#####].png");
    let path = path.to_str().unwrap();
    let job = Job {
        project: &project,
        comp,
        settings: &settings,
        output: &output,
        footage: &NoFootage,
        expr: None,
        accel: None,
        nested_switches: true,
        sink: None,
        path,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    // The hits counted when the hold starts, at frame 6.
    let mut before_hold = None;
    let report = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap().install(|| {
        export(&job, &mut |p| {
            if p.done == 6 {
                before_hold = Some(REUSE_HITS.load(Ordering::Relaxed));
            }
            true
        })
        .unwrap()
    });
    let files: Vec<Vec<u8>> = (0..report.frames).map(|k| fs::read(sequence_path(path, k as i64)).unwrap()).collect();
    let changes: Vec<usize> = (1..files.len()).filter(|&k| files[k - 1] != files[k]).collect();
    assert_eq!(changes, [1, 3, 5]);
    assert!(REUSE_HITS.load(Ordering::Relaxed) > before_hold.unwrap(), "PNG reuse was off in the hold");
}

#[test]
fn repeated_prores_samples_match_fresh_movies_with_pcm_across_profiles() {
    use ProResProfile::*;
    let _hits = HITS.lock().unwrap_or_else(PoisonError::into_inner);
    rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap().install(|| {
        for profile in [Proxy, Lt, Standard, Hq, P4444, P4444Xq] {
            let output = OutputModule {
                channels: if profile.is_4444() { Channels::Rgba } else { Channels::Rgb },
                prores_profile: profile,
                audio: AudioOutput::On,
                ..OutputModule::for_format(OutputFormat::ProRes)
            };
            let hits = REUSE_HITS.load(Ordering::Relaxed);
            let actual = render(&output, None);
            assert!(REUSE_HITS.load(Ordering::Relaxed) > hits, "{profile:?} reuse never engaged");
            assert!(actual == render(&output, Some(0)), "{profile:?} MOV, progress or byte count changed");
        }
    });
}
