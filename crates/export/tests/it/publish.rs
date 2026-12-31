//! What an export leaves on disk when it gives its new files their names.

use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
use effectcraft_render::NoFootage;

use effectcraft_export::{Job, JobOptions, export};

use crate::support::{out_dir, project};

/// The job's error when another file takes `movie`'s name while it renders.
fn taken_during_the_render(movie: &std::path::Path) -> String {
    let (p, cid) = project(None);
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
    export(&job, &mut |p| {
        if p.done > 0 && !movie.exists() {
            std::fs::write(&movie, b"another's").unwrap();
        }
        true
    })
    .unwrap_err()
    .to_string()
}

/// A file that another program puts at the output's name while the movie renders keeps that name.
/// The job fails, and the finished movie stays under a free name beside it, which the error says.
#[test]
fn a_name_taken_during_the_render_loses_neither_file() {
    let dir = out_dir("name_taken");
    let movie = dir.join("clip.gif");
    let why = taken_during_the_render(&movie);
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

/// With no free name beside it, the movie stays where it was rendered.
#[test]
fn a_taken_name_with_no_free_number_keeps_the_render() {
    let long = format!("{}.gif", "a".repeat(251));
    for (folder, name, numbered) in [("numbers_taken", "clip.gif", 999), ("name_too_long", long.as_str(), 1)] {
        let dir = out_dir(folder);
        for n in 2..=numbered {
            std::fs::write(dir.join(format!("clip ({n}).gif")), b"another's").unwrap();
        }
        let why = taken_during_the_render(&dir.join(name));
        let (_, kept) = why.split_once("is kept as ").expect("where the movie is");
        assert!(std::fs::read(kept.trim()).unwrap().starts_with(b"GIF8"), "{why}");
    }
}
