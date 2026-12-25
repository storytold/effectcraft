//! Compare native output to the same export without room for retained frames.
use std::fs;

use effectcraft_export::render_queue::{sequence_path, AudioOutput, Channels, OutputFormat, OutputModule, ProResProfile, RenderSettings, TimeSpan};
use effectcraft_export::{export, Job, JobOptions};
use effectcraft_render::NoFootage;

use super::support::project;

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
    let output = OutputModule { channels: Channels::Rgba, ..OutputModule::for_format(OutputFormat::PngSequence) };
    rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap().install(|| {
        let actual = render(&output, None);
        assert_ne!(actual.0[4], actual.0[5]);
        assert_eq!(actual.0[7], b"existing");
        assert_eq!(actual, render(&output, Some(0)));
    });
}

#[test]
fn repeated_prores_samples_match_fresh_movies_with_pcm_across_profiles() {
    use ProResProfile::*;
    rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap().install(|| {
        for profile in [Proxy, Lt, Standard, Hq, P4444, P4444Xq] {
            let output = OutputModule {
                channels: if profile.is_4444() { Channels::Rgba } else { Channels::Rgb },
                prores_profile: profile,
                audio: AudioOutput::On,
                ..OutputModule::for_format(OutputFormat::ProRes)
            };
            let hits = effectcraft_export::REUSE_HITS.load(std::sync::atomic::Ordering::Relaxed);
            let actual = render(&output, None);
            assert!(effectcraft_export::REUSE_HITS.load(std::sync::atomic::Ordering::Relaxed) > hits, "{profile:?} reuse never engaged");
            assert!(actual == render(&output, Some(0)), "{profile:?} MOV, progress or byte count changed");
        }
    });
}
