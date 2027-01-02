//! The commands that write to a path they are given leave a file the project reads alone (#1743,
//! beyond the Render Queue): footage, a proxy, a frame of an imported image sequence and the
//! project file are refused with nothing changed, and any other path is written. Save and Save As
//! write the project's own file and are not among them.

use std::sync::Arc;

use effectcraft_project::{Footage, FootageKind, ItemId, Proxy};
use serde_json::{Value, json};

use super::render_overwrite::{Fixture, SOURCE};

/// Footage that is a file named `path`.
fn video(path: String) -> Footage {
    Footage { path, kind: FootageKind::Video, has_video: true, ..Default::default() }
}

/// `item` gets the file `file` of the project's folder as its proxy.
fn give_proxy(f: &mut Fixture, item: ItemId, file: &str) {
    f.write(file, SOURCE);
    let footage = video(f.text(file));
    Arc::make_mut(&mut f.s.project).item_mut(item).unwrap().proxy = Some(Box::new(Proxy { footage, enabled: true }));
}

/// A project, saved as `Project.ecproj`, that reads `clip.<ext>` (footage) with `proxy.<ext>` as
/// its proxy and the frames `shot_00000.<ext>` to `shot_00004.<ext>` of an image sequence, all
/// holding `SOURCE`. Its composition `Main` holds a red solid.
fn reading(name: &str, ext: &str) -> Fixture {
    let mut f = Fixture::new(name);
    let clip = f.footage(&format!("clip.{ext}"));
    give_proxy(&mut f, clip, &format!("proxy.{ext}"));
    f.sequence_as("shot", ext, 0..5);
    f.comp("Main");
    f.s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap();
    f
}

/// The names in `dir`, sorted.
fn listing(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// A command that writes to a path.
struct Case {
    command: &'static str,
    /// The extension of a path for it.
    ext: &'static str,
    /// What it needs beyond a composition holding a solid.
    setup: fn(&mut Fixture),
    /// Its parameters for `path`.
    params: fn(&str) -> Value,
}

fn nothing(_: &mut Fixture) {}

/// The first layer of the active composition.
fn first_layer(f: &Fixture) -> u64 {
    f.s.active_comp().unwrap().layers[0].id.0
}

/// The composition shows one control, for `essential.exportTemplate`.
fn expose_opacity(f: &mut Fixture) {
    let layer = first_layer(f);
    f.s.execute("essential.addProperty", json!({"layer": layer, "path": "transform/opacity"})).unwrap();
}

/// A property is selected, for `anim.savePreset`.
fn select_opacity(f: &mut Fixture) {
    let layer = first_layer(f);
    f.s.execute("prop.select", json!({"layer": layer, "path": "transform/opacity"})).unwrap();
}

/// The composition has a guide, for `view.exportGuides`.
fn add_guide(f: &mut Fixture) {
    f.s.execute("view.addGuide", json!({"orientation": "vertical"})).unwrap();
}

/// Run `case` on every file the project reads: each is refused, the project's folder is as it was
/// and nothing was rendered; then on a free path, where it writes.
fn never_replaces_what_the_project_reads(case: &Case) {
    let ext = case.ext;
    let mut f = reading(&format!("{}-{ext}", case.command), ext);
    (case.setup)(&mut f);
    let mut reads = vec![(format!("clip.{ext}"), "footage"), (format!("proxy.{ext}"), "proxy"), (format!("shot_00002.{ext}"), "footage")];
    // (A timeline export adds its extension to `Project.ecproj`: it has a test of its own.)
    if case.command != "file.exportTimeline" {
        reads.push(("Project.ecproj".to_string(), "project"));
    }
    let before: Vec<Vec<u8>> = reads.iter().map(|(file, _)| f.read(file)).collect();
    let listed = listing(&f.dir);
    for ((file, source), bytes) in reads.iter().zip(&before) {
        let path = f.text(file);
        let e = f.s.execute(case.command, (case.params)(&path)).expect_err(&format!("{} wrote over {file}", case.command)).to_string();
        assert!(e.contains(file.as_str()) && e.contains(source), "{}: {file}: {e}", case.command);
        assert_eq!(&f.read(file), bytes, "{}: {file} is as it was", case.command);
    }
    assert_eq!(listing(&f.dir), listed, "{}: refusing changed nothing in the folder", case.command);
    assert!(f.exported().is_empty(), "{}: nothing was rendered for it", case.command);

    let free = format!("out.{ext}");
    f.s.execute(case.command, (case.params)(&f.text(&free))).unwrap_or_else(|e| panic!("{}: {e}", case.command));
    assert_ne!(f.read(&free), SOURCE, "{}: wrote its file", case.command);
    for ((file, _), bytes) in reads.iter().zip(&before) {
        assert_eq!(&f.read(file), bytes, "{}: {file} is still as it was", case.command);
    }
}

macro_rules! never_replaces {
    ($name:ident, $command:literal, $ext:literal, $setup:expr) => {
        #[test]
        fn $name() {
            never_replaces_what_the_project_reads(&Case { command: $command, ext: $ext, setup: $setup, params: |path| json!({"path": path}) });
        }
    };
}

never_replaces!(save_frame_as_png, "comp.saveFrameAs", "png", nothing);
never_replaces!(save_frame_as_photoshop_layers, "comp.saveFrameAsPsd", "psd", nothing);
never_replaces!(save_frame_as_proexr, "comp.saveFrameAsExr", "exr", nothing);
never_replaces!(export_lottie_json, "file.exportLottie", "json", nothing);
never_replaces!(save_a_copy, "file.saveCopy", "ecproj", nothing);
never_replaces!(save_a_copy_as_xml, "file.saveCopyAsXml", "ecprojx", nothing);
never_replaces!(export_timeline, "file.exportTimeline", "xml", nothing);
never_replaces!(export_template, "essential.exportTemplate", "ectemplate", expose_opacity);
never_replaces!(save_animation_preset, "anim.savePreset", "ecpreset", select_opacity);
never_replaces!(export_guides, "view.exportGuides", "json", add_guide);
never_replaces!(export_shortcuts, "shortcuts.export", "json", nothing);

/// An export to a symbolic link replaces the link, as it replaces any file at its path, and the
/// footage the link pointed to is as it was. Only project saves follow a link (#2873).
#[cfg(unix)]
#[test]
fn an_export_to_a_link_to_footage_replaces_the_link_not_the_footage() {
    let mut f = reading("export-through-link", "png");
    let footage = f.read("clip.png");
    std::os::unix::fs::symlink("clip.png", f.path("alias.png")).unwrap();
    f.s.execute("comp.saveFrameAs", json!({"path": f.text("alias.png")})).unwrap();
    assert_eq!(f.read("clip.png"), footage, "the export wrote through the link into the footage");
    assert!(!std::fs::symlink_metadata(f.path("alias.png")).unwrap().file_type().is_symlink(), "the link is still there");
    assert_ne!(f.read("alias.png"), SOURCE, "the export wrote its own file");
}

// ---------------------------------------------------------------- Collect Files

/// A project reading the footage `in/<file>`, with an empty `out/(Footage)` where Collect Files
/// would put its copy.
fn collecting(name: &str, file: &str) -> Fixture {
    let mut f = Fixture::new(name);
    std::fs::create_dir_all(f.path("in")).unwrap();
    std::fs::create_dir_all(f.path("out/(Footage)")).unwrap();
    f.footage(&format!("in/{file}"));
    f
}

/// Collect Files into the project folder's `out`.
fn collect(f: &mut Fixture) -> crate::Result<Value> {
    let folder = f.text("out");
    f.s.execute("file.collectFiles", json!({"folder": folder}))
}

/// `there`, the place the copy of the footage `in/<original>` would go, is something the project
/// reads (`source`): Collect Files is refused before it copies or writes anything.
fn collect_is_refused(mut f: Fixture, original: &str, there: &str, source: &str) {
    f.write(there, b"NOT TO BE REPLACED");
    let listed = listing(&f.path("out/(Footage)"));
    let e = collect(&mut f).unwrap_err().to_string();
    assert!(e.contains(original) && e.contains(source), "{e}");
    assert_eq!(f.read(there), b"NOT TO BE REPLACED", "the file the project reads is as it was");
    assert_eq!(f.read(&format!("in/{original}")), SOURCE, "the original is as it was");
    assert!(!f.path("out/Project.ecproj").exists(), "the collected project was not written");
    assert_eq!(listing(&f.path("out/(Footage)")), listed, "nothing else was copied");
}

#[test]
fn collect_files_does_not_copy_over_other_footage() {
    let mut f = collecting("collect-footage", "a.mov");
    f.footage("out/(Footage)/a.mov");
    collect_is_refused(f, "a.mov", "out/(Footage)/a.mov", "footage");
}

#[test]
fn collect_files_does_not_copy_over_a_proxy() {
    let mut f = collecting("collect-proxy", "a.mov");
    let a = f.s.project.items.keys().next().copied().unwrap();
    give_proxy(&mut f, a, "out/(Footage)/a.mov");
    collect_is_refused(f, "a.mov", "out/(Footage)/a.mov", "proxy");
}

#[test]
fn collect_files_does_not_copy_over_a_sequence_frame() {
    let mut f = collecting("collect-frame", "shot_00002.png");
    f.sequence_as("out/(Footage)/shot", "png", 0..5);
    collect_is_refused(f, "shot_00002.png", "out/(Footage)/shot_00002.png", "footage");
}

/// Collecting into the project's own folder would write the collected copy over the project.
#[test]
fn collect_files_does_not_write_over_the_project_file() {
    let mut f = collecting("collect-project", "a.mov");
    let project = f.read("Project.ecproj");
    let folder = f.dir.to_string_lossy().into_owned();
    let e = f.s.execute("file.collectFiles", json!({"folder": folder})).unwrap_err().to_string();
    assert!(e.contains("Project.ecproj") && e.contains("project"), "{e}");
    assert_eq!(f.read("Project.ecproj"), project, "the project file is as it was");
    assert!(!f.path("(Footage)").exists(), "no folder was made, nothing was copied");
}

/// Opened through a symbolic link, the project is the file the link points to: that is what a save
/// replaces (#2873), so an export may not, and neither may it replace the link or a link on the
/// way there.
#[cfg(unix)]
#[test]
fn a_project_opened_through_a_link_is_not_exported_over() {
    let mut f = collecting("project-link", "a.mov");
    std::fs::create_dir_all(f.path("links")).unwrap();
    std::os::unix::fs::symlink("../Project.ecproj", f.path("links/Project.ecproj")).unwrap();
    f.s.execute("file.save", json!({})).unwrap();
    f.s.execute("file.open", json!({"path": f.text("links/Project.ecproj")})).unwrap();
    let project = f.read("Project.ecproj");
    let folder = f.dir.to_string_lossy().into_owned();
    for (command, params) in [
        ("file.saveCopy", json!({"path": f.text("Project.ecproj")})),
        ("file.saveCopy", json!({"path": f.text("links/Project.ecproj")})),
        ("file.collectFiles", json!({"folder": folder})),
    ] {
        let e = f.s.execute(command, params.clone()).expect_err(&format!("{command} {params} wrote over the project")).to_string();
        assert!(e.contains("Project.ecproj") && e.contains("project"), "{e}");
    }
    assert_eq!(f.read("Project.ecproj"), project, "the project file is as it was");
    assert!(std::fs::symlink_metadata(f.path("links/Project.ecproj")).unwrap().file_type().is_symlink());
    // Through a chain, a link in the middle is part of the way a save takes: an export that
    // replaced it with a plain file would leave the project file out of every later save.
    std::fs::create_dir_all(f.path("hops")).unwrap();
    std::os::unix::fs::symlink("../Project.ecproj", f.path("hops/Hop.ecproj")).unwrap();
    std::os::unix::fs::symlink("../hops/Hop.ecproj", f.path("links/Chain.ecproj")).unwrap();
    f.s.execute("file.open", json!({"path": f.text("links/Chain.ecproj")})).unwrap();
    for (command, params) in [("file.saveCopy", json!({"path": f.text("hops/Hop.ecproj")})), ("file.saveCopyAsXml", json!({"path": f.text("hops/Hop.ecproj")}))]
    {
        let e = f.s.execute(command, params.clone()).expect_err(&format!("{command} {params} replaced a link of the chain")).to_string();
        assert!(e.contains("Hop.ecproj") && e.contains("project"), "{e}");
    }
    assert!(std::fs::symlink_metadata(f.path("hops/Hop.ecproj")).unwrap().file_type().is_symlink(), "the link in the middle is still there");
    assert_eq!(f.read("Project.ecproj"), project, "the project file is as it was");
    // A link pointed elsewhere since the project was opened: the file it led to then still holds
    // the project as it was saved, and an export may not replace it either.
    f.s.execute("file.open", json!({"path": f.text("links/Project.ecproj")})).unwrap();
    std::fs::write(f.path("Elsewhere.ecproj"), b"another project").unwrap();
    std::fs::remove_file(f.path("links/Project.ecproj")).unwrap();
    std::os::unix::fs::symlink("../Elsewhere.ecproj", f.path("links/Project.ecproj")).unwrap();
    for (command, params) in [("file.saveCopy", json!({"path": f.text("Project.ecproj")})), ("file.saveCopyAsXml", json!({"path": f.text("Project.ecproj")}))] {
        let e = f.s.execute(command, params.clone()).expect_err(&format!("{command} {params} wrote over the saved project")).to_string();
        assert!(e.contains("Project.ecproj") && e.contains("project"), "{e}");
    }
    assert_eq!(f.read("Project.ecproj"), project, "the project file is as it was");
}

#[test]
fn collect_files_copies_into_a_free_folder() {
    let mut f = collecting("collect-free", "a.mov");
    let r = collect(&mut f).unwrap();
    assert_eq!((r["copied"].as_u64(), &r["errors"]), (Some(1), &json!([])), "{r}");
    assert_eq!(f.read("out/(Footage)/a.mov"), SOURCE);
    assert_eq!(f.read("in/a.mov"), SOURCE, "the original stays");
    assert!(f.path("out/Project.ecproj").exists());
}

/// Footage that is where its copy would go is already collected: it is not copied onto itself.
#[test]
fn collect_files_leaves_footage_that_is_already_in_the_folder() {
    let mut f = collecting("collect-in-place", "a.mov");
    f.footage("out/(Footage)/c.mov");
    f.write("out/(Footage)/c.mov", b"ALREADY COLLECTED");
    let r = collect(&mut f).unwrap();
    assert_eq!((r["copied"].as_u64(), &r["errors"]), (Some(2), &json!([])), "{r}");
    assert_eq!(f.read("out/(Footage)/c.mov"), b"ALREADY COLLECTED");
    assert_eq!(f.read("out/(Footage)/a.mov"), SOURCE);
}

// ---------------------------------------------------------------- the rest

/// The movies a timeline export renders beside it are written like any other output.
#[test]
fn a_timeline_export_does_not_pre_render_over_footage() {
    for background in [false, true] {
        let mut f = Fixture::new(&format!("timeline-prerender-{background}"));
        f.comp("Main");
        f.s.execute("layer.newSolid", json!({"name": "Red", "color": "#ff0000"})).unwrap();
        // OpenTimelineIO has no solids: the solid is rendered to a movie beside the document.
        let params = json!({"path": f.text("Main.otio"), "prerender": "unsupported", "background": background});
        let run = |s: &mut crate::Session, params: Value| {
            let result = s.execute("file.exportTimeline", params).unwrap();
            if background {
                assert!(result["job"].is_string(), "{result}");
                s.wait_jobs();
                let done = s.job_log.last().unwrap();
                assert_eq!(done.status, "done", "{}", done.message);
                done.result.clone()
            } else {
                result
            }
        };
        let r = run(&mut f.s, params.clone());
        let movies = f.exported();
        assert_eq!(movies.len(), 1, "{r}");
        assert_eq!(r["prerendered"].as_array().map(Vec::len), Some(1), "{r}");
        // That movie is footage now.
        let movie = &movies[0];
        f.footage(movie);
        let r = run(&mut f.s, params);
        assert_eq!(f.read(movie), SOURCE, "the footage is as it was");
        assert_eq!(f.exported().len(), 2);
        assert_ne!(r["prerendered"][0], movie.as_str());
        assert_eq!(r["prerendered"][0], f.exported()[1]);
    }
}

/// `file.checkOutput` answers before anything is written. Its reply describes current state;
/// callers still need a guarded write in the owning session, as CLI/MCP frame saves use.
#[test]
fn check_output_names_the_files_an_export_may_not_use() {
    let mut f = reading("check-output", "png");
    for (file, source) in [("clip.png", "footage"), ("proxy.png", "proxy"), ("shot_00003.png", "footage"), ("Project.ecproj", "project")] {
        let r = f.s.execute("file.checkOutput", json!({"path": f.text(file)})).unwrap();
        assert_eq!((r["blocked"].as_bool(), r["source"].as_str()), (Some(true), Some(source)), "{file}: {r}");
        assert!(r["reason"].as_str().unwrap().contains(file), "{file}: {r}");
        assert_eq!(r["path"], json!(f.text(file)), "{r}");
    }
    let r = f.s.execute("file.checkOutput", json!({"path": f.text("free.png")})).unwrap();
    assert_eq!((r["blocked"].as_bool(), r["source"].is_null()), (Some(false), true), "{r}");
    assert!(f.s.execute("file.checkOutput", json!({})).is_err(), "a path is needed");
    assert!(!f.path("free.png").exists(), "it only looks");
}

/// A project saved under a timeline's name is not overwritten by the timeline.
#[test]
fn a_timeline_export_does_not_write_over_the_project_file() {
    let mut f = Fixture::new("timeline-project");
    f.comp("Main");
    f.s.execute("file.saveAs", json!({"path": f.text("Edit.xml")})).unwrap();
    let saved = f.read("Edit.xml");
    let e = f.s.execute("file.exportTimeline", json!({"path": f.text("Edit.xml")})).unwrap_err().to_string();
    assert!(e.contains("Edit.xml") && e.contains("project"), "{e}");
    assert_eq!(f.read("Edit.xml"), saved);
}

#[test]
fn a_background_timeline_export_rechecks_its_document_before_completion() {
    let mut f = Fixture::new("timeline-current-project");
    f.comp("Main");
    let path = f.text("Pending.xml");
    let job = f.s.execute("file.exportTimeline", json!({"path": path, "background": true, "prerender": "none"})).unwrap();
    assert!(job["job"].is_string());
    // The app may save the project while a background export is waiting to finish.
    f.s.execute("file.saveAs", json!({"path": path})).unwrap();
    let saved = f.read("Pending.xml");
    f.s.wait_jobs();
    let done = f.s.job_log.last().unwrap();
    assert_eq!(done.status, "failed", "the destination became the project: {}", done.message);
    assert!(done.message.contains("project"));
    assert_eq!(f.read("Pending.xml"), saved);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn background_pre_render_movies_are_checked_again_before_publication() {
    for source in ["footage", "project"] {
        let mut f = Fixture::new(&format!("timeline-staged-{source}"));
        f.comp("Main");
        f.s.execute("layer.newSolid", json!({"name": "Red"})).unwrap();
        f.write("Main.otio", b"earlier document");
        let params = json!({"path": f.text("Main.otio"), "prerender": "unsupported", "background": true});
        let written = f.next_written();
        f.s.execute("file.exportTimeline", params).unwrap();
        let movie = written.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        if source == "footage" {
            f.footage(&movie);
        } else {
            f.s.execute("file.saveAs", json!({"path": movie})).unwrap();
        }
        let protected = f.read(&movie);
        f.s.wait_jobs();
        let done = f.s.job_log.last().unwrap();
        assert_eq!(done.status, "failed", "{}", done.message);
        assert!(done.message.contains("used by the project"), "{}", done.message);
        assert!(done.message.contains("Timeline not published") && done.message.contains(&movie), "{}", done.message);
        assert_eq!(f.read(&movie), protected);
        assert_eq!(f.read("Main.otio"), b"earlier document");
    }
}

/// Footage files sharing a name are numbered from that name (`3_a.mov`, not `3_2_a.mov`).
#[test]
fn collect_files_numbers_repeated_names_from_the_name() {
    let mut f = collecting("collect-repeated", "a.mov");
    for d in ["in2", "in3"] {
        std::fs::create_dir_all(f.path(d)).unwrap();
        f.footage(&format!("{d}/a.mov"));
    }
    collect(&mut f).unwrap();
    let mut names = listing(&f.path("out/(Footage)"));
    names.sort();
    assert_eq!(names, ["2_a.mov", "3_a.mov", "a.mov"]);
}

// ---------------------------------------------------------------- an agent's folders

/// Reads everything `inner` does, except the file `denied`: what an agent's folder policy
/// does to a file outside its folders.
struct DenyRead {
    inner: Arc<dyn crate::Services>,
    denied: String,
}

impl crate::Services for DenyRead {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if path == self.denied { Err(std::io::ErrorKind::PermissionDenied.into()) } else { self.inner.read_file(path) }
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.inner.write_file(path, data)
    }
    fn allows(&self, path: &str) -> bool {
        path != self.denied
    }
}

/// The request runs for an agent that may not read the file `denied`.
fn deny_agent_read(f: &mut Fixture, file: &str) {
    let denied = f.text(file);
    f.s.agent_footage =
        Some(crate::FootageWrap { source: Arc::new(|source| source), recovery: Arc::new(move |inner| Arc::new(DenyRead { inner, denied: denied.clone() })) });
}

/// A composition `Main` with a layer of the footage item `item`.
fn layer_of(f: &mut Fixture, item: ItemId) {
    f.comp("Main");
    f.s.execute("layer.addItem", json!({"item": item.0})).unwrap();
}

#[test]
fn an_agent_collects_only_the_footage_its_folders_allow() {
    let mut f = collecting("collect-agent", "a.mov");
    f.footage("in/b.mov");
    deny_agent_read(&mut f, "in/a.mov");
    let r = collect(&mut f).unwrap();
    assert_eq!(r["copied"].as_u64(), Some(1), "{r}");
    assert_eq!(r["errors"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(!f.path("out/(Footage)/a.mov").exists(), "the file outside the folders was not copied");
    assert_eq!(f.read("out/(Footage)/b.mov"), SOURCE);
}

#[test]
fn an_agent_exports_a_template_without_the_footage_its_folders_deny() {
    let export = |denied: bool| {
        let mut f = Fixture::new(&format!("template-agent-{denied}"));
        let item = f.footage("a.mov");
        layer_of(&mut f, item);
        expose_opacity(&mut f);
        if denied {
            deny_agent_read(&mut f, "a.mov");
        }
        let r = f.s.execute("essential.exportTemplate", json!({"path": f.text("t.ectemplate")})).unwrap();
        let entries = effectcraft_lottie::zip::read_stored(&f.read("t.ectemplate"));
        let has_media = entries.iter().any(|(name, bytes)| name.starts_with("media/") && bytes == SOURCE);
        (r, has_media, f.text("a.mov"))
    };
    let (r, has_media, _) = export(false);
    assert!(has_media && r["notIncluded"] == json!([]), "{r}");
    let (r, has_media, file) = export(true);
    assert!(!has_media, "the file outside the folders is not in the package");
    assert_eq!(r["notIncluded"], json!([file]), "{r}");
}

#[test]
fn an_agent_exports_lottie_without_the_images_its_folders_deny() {
    let export = |denied: bool| {
        let mut f = Fixture::new(&format!("lottie-agent-{denied}"));
        f.write("still.png", b"\x89PNG\r\n\x1a\n\0 PRIVATE");
        let still =
            effectcraft_project::Footage { path: f.text("still.png"), kind: FootageKind::Still, width: 4, height: 4, has_video: true, ..Default::default() };
        let item = Arc::make_mut(&mut f.s.project).add_item("still.png", effectcraft_color::Label::None, None, effectcraft_project::ItemKind::Footage(still));
        layer_of(&mut f, item);
        if denied {
            deny_agent_read(&mut f, "still.png");
        }
        let r = f.s.execute("file.exportLottie", json!({"path": f.text("out.json")})).unwrap();
        (r, String::from_utf8(f.read("out.json")).unwrap())
    };
    let (r, document) = export(false);
    assert!(r["warnings"].as_array().unwrap().is_empty() && document.contains("image/png"), "{r}");
    let (r, document) = export(true);
    assert!(!r["warnings"].as_array().unwrap().is_empty(), "{r}");
    assert!(!document.contains("image/png"), "the image outside the folders is not in the document");
}
