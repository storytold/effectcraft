//! What an export leaves on disk when it gives its new files their names.

use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
use effectcraft_render::NoFootage;

use effectcraft_export::{Job, JobOptions, export};

use crate::support::{out_dir, project};

/// A file that another program puts at the output's name while the movie renders keeps that name.
/// The job fails, and the finished movie stays under a free name beside it, which the error says.
#[test]
fn a_name_taken_during_the_render_loses_neither_file() {
    let (p, cid) = project(None);
    let dir = out_dir("name_taken");
    let movie = dir.join("clip.gif");
    let job = Job {
        project: &p,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp: cid,
        settings: &RenderSettings::default(),
        output: &OutputModule::for_format(OutputFormat::Gif),
        path: movie.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions::default(),
    };
    // Written once a frame is in, when the render has its own file open.
    let why = export(&job, &mut |p| {
        if p.done > 0 && !movie.exists() {
            std::fs::write(&movie, b"another's").unwrap();
        }
        true
    })
    .unwrap_err()
    .to_string();
    assert_eq!(std::fs::read(&movie).unwrap(), b"another's");
    // The render log is in the folder too.
    let kept = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p != &movie && p.extension().is_some_and(|e| e == "gif"))
        .expect("the finished movie");
    assert!(std::fs::read(&kept).unwrap().starts_with(b"GIF8"), "{}", kept.display());
    assert!(why.contains(kept.to_str().unwrap()), "{why}");
}
