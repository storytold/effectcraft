//! Compare native output to the same export without room for retained frames.
use std::fs;

use effectcraft_export::render_queue::{Channels, OutputFormat, OutputModule, RenderSettings, TimeSpan, sequence_path};
use effectcraft_export::{Job, JobOptions, export};
use effectcraft_render::NoFootage;

use super::support::project;

fn render(output: &OutputModule, budget: Option<usize>) -> (Vec<Vec<u8>>, Vec<u64>, u64) {
    // The solid starts mid-batch after a hold. Another hold follows the cut.
    let (project, comp) = project(None);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test_[#####].png");
    let path = path.to_str().unwrap();
    // A whole skipped batch and a missing batch end.
    for k in [2, 3, 7] {
        fs::write(sequence_path(path, k), b"existing").unwrap();
    }
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, skip_existing: true, ..Default::default() };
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
    let files = (0..report.frames).map(|k| fs::read(sequence_path(path, k as i64)).unwrap()).collect();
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
