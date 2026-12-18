//! Image sequences on import (File ▸ Import ▸ File…, dropped files and folders, Replace
//! Footage, Reload, proxies): numbered stills of one run (`shot_0001.png`, `shot_0002.png`, …)
//! become one footage item, as with After Effects' "PNG Sequence" import option.
//!
//! - One picked numbered file brings its whole run from its folder ([`crate::Services::list_dir`]).
//! - Several picked files of one run import as one sequence of just those files (a range).
//! - A picked or dropped folder imports its files; each run in it becomes a sequence.
//! - Force Alphabetical Order: every image of the same type in the folder, in name order,
//!   whatever the numbering (gaps don't count).
//!
//! The browser has no folders: its file table lists the files picked or dropped so far, so
//! picking every frame of a sequence imports it there too.

use std::collections::HashMap;

use effectcraft_project::sequence::{frame_number, missing_frame_ranges, sequence_name, split_frame_number};
use effectcraft_project::{Footage, FootageKind};
use effectcraft_time::FrameRate;

use crate::{Importer, Services};

/// How an import treats numbered stills.
#[derive(Clone, Copy, Debug)]
pub struct SequenceOptions {
    /// The `"<format> Sequence"` checkbox: picked numbered stills of one run import as a sequence.
    pub sequence: bool,
    /// The numbered stills inside a picked or dropped folder import as sequences.
    pub folders: bool,
    /// Force Alphabetical Order.
    pub alphabetical: bool,
    /// Keep numbered runs separate even when their frames play in alphabetical order.
    pub preserve_runs: bool,
}

impl Default for SequenceOptions {
    fn default() -> Self {
        SequenceOptions { sequence: true, folders: true, alphabetical: false, preserve_runs: false }
    }
}

impl SequenceOptions {
    /// From command parameters `sequence?` (default on) and `alphabetical?`.
    pub fn from_params(p: &serde_json::Value) -> SequenceOptions {
        let flag = |k: &str| p.get(k).and_then(serde_json::Value::as_bool);
        let sequence = flag("sequence").unwrap_or(true);
        SequenceOptions { sequence, folders: sequence, alphabetical: flag("alphabetical").unwrap_or(false), preserve_runs: false }
    }

    /// `file.import`'s options. Dropped files (`drag: true`) import as stills, as in After
    /// Effects, while a folder's numbered stills import as sequences unless `sequence: false`
    /// (Alt-drag of a folder). The Import dialog passes its `"<format> Sequence"` checkbox (off
    /// unless ticked) as `sequence`. Without `sequence` (scripts, agents) a numbered still imports
    /// as itself, as `ImportOptions.sequence` defaults to false in After Effects (#2018).
    pub fn for_import(p: &serde_json::Value) -> SequenceOptions {
        let flag = |k: &str| p.get(k).and_then(serde_json::Value::as_bool);
        let (sequence, alphabetical) = (flag("sequence"), flag("alphabetical").unwrap_or(false));
        // Force Alphabetical Order is part of the Sequence option.
        SequenceOptions {
            sequence: sequence.unwrap_or(alphabetical),
            folders: sequence.unwrap_or(true),
            alphabetical,
            preserve_runs: flag("preserveSequenceRuns").unwrap_or(false),
        }
    }
}

/// What one import unit makes: a file's footage, or an image sequence of files (in order).
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    File(String),
    Sequence { files: Vec<String>, alphabetical: bool },
}

impl Source {
    /// The path naming it (a sequence's first file).
    pub fn path(&self) -> &str {
        match self {
            Source::File(p) => p,
            Source::Sequence { files, .. } => files.first().map_or("", String::as_str),
        }
    }

    /// The Project panel name: the file name, or a sequence's `shot_[0001-0250].png`.
    pub fn name(&self) -> String {
        match self {
            Source::Sequence { files, alphabetical: false } => sequence_name(files).unwrap_or_else(|| file_name(self.path())),
            _ => file_name(self.path()),
        }
    }
}

/// The file name of a path (either separator).
pub fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\']).find(|n| !n.is_empty()).unwrap_or(path).to_string()
}

/// The folder of a path (`""` for a bare name).
fn folder(path: &str) -> &str {
    path.rfind(['/', '\\']).map_or("", |i| path.get(..i.max(1)).unwrap_or(""))
}

fn extension(path: &str) -> String {
    let name = file_name(path);
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// Stills that can form a sequence (not layered or vector documents, which import as comps).
pub fn sequenceable(path: &str) -> bool {
    crate::media_browser::kind_of(path) == Some("image")
        && !matches!(extension(path).as_str(), "svg" | "psd" | "psb" | "pcraft" | "pdf" | "ai" | "eps" | "epsf" | "epsi" | "vectorcraft")
}

/// The run a still belongs to: (folder, name prefix, extension). Grouping by type ignores the
/// name. `None` for files that can't be part of one.
fn run_key(path: &str, by_type: bool) -> Option<(String, String, String)> {
    if !sequenceable(path) {
        return None;
    }
    let ext = extension(path);
    if by_type {
        return Some((folder(path).to_string(), String::new(), ext));
    }
    let name = file_name(path);
    let stem = name.get(..name.len().saturating_sub(ext.len() + usize::from(!ext.is_empty()))).unwrap_or("");
    let (prefix, _) = split_frame_number(stem)?;
    Some((folder(path).to_string(), prefix.to_string(), ext))
}

/// Put a run's files in order: by frame number, or by name (Force Alphabetical Order).
fn sort_run(files: &mut Vec<String>, alphabetical: bool) {
    if alphabetical {
        files.sort_by_key(|p| file_name(p).to_lowercase());
    } else {
        files.sort_by_key(|p| (frame_number(p), p.clone()));
    }
    files.dedup();
}

type RunKey = (String, String, String);

/// The files of the run identified by `key`. `folders` lists each folder once and keeps its files
/// by run.
fn run_files(services: &dyn Services, key: &RunKey, by_type: bool, folders: &mut HashMap<String, HashMap<RunKey, Vec<String>>>) -> Vec<String> {
    let runs = folders.entry(key.0.clone()).or_insert_with(|| {
        let mut runs: HashMap<RunKey, Vec<String>> = HashMap::new();
        for p in services.list_dir(&key.0) {
            if let Some(k) = run_key(&p, by_type) {
                runs.entry(k).or_default().push(p);
            }
        }
        runs
    });
    runs.get(key).cloned().unwrap_or_default()
}

/// What importing `paths` makes, in the order picked: folders become their importable files,
/// and (with the Sequence option, or [`SequenceOptions::folders`] for a folder's files) numbered
/// stills of one run one [`Source::Sequence`].
pub fn group(services: &dyn Services, paths: &[String], opts: SequenceOptions) -> Vec<Source> {
    let by_type = opts.alphabetical && !opts.preserve_runs;
    // Each folder's runs, listed once for everything that needs them (a picked folder's listing
    // is kept for the run lookup of its lone files).
    let mut folders: HashMap<String, HashMap<RunKey, Vec<String>>> = HashMap::new();
    // Each file, and whether it may join a sequence.
    let mut files: Vec<(String, bool)> = vec![];
    for p in paths {
        if services.is_dir(p) {
            let listing = services.list_dir(p);
            let mut runs: HashMap<RunKey, Vec<String>> = HashMap::new();
            for f in &listing {
                if let Some(k) = run_key(f, by_type) {
                    runs.entry(k).or_default().push(f.clone());
                }
            }
            if let Some(dir) = runs.keys().next().map(|k| k.0.clone()) {
                folders.entry(dir).or_insert(runs);
            }
            let mut inside: Vec<String> = listing.into_iter().filter(|f| matches!(crate::media_browser::kind_of(f), Some(k) if k != "project")).collect();
            inside.sort_by_key(|f| file_name(f).to_lowercase());
            files.extend(inside.into_iter().map(|f| (f, opts.folders)));
        } else {
            files.push((p.clone(), opts.sequence));
        }
    }
    // Runs in the order their first file was picked (found by key, not by a scan of the runs).
    let mut runs: Vec<(RunKey, Vec<String>)> = vec![];
    let mut run_of: HashMap<RunKey, usize> = HashMap::new();
    let mut out: Vec<Option<Source>> = vec![];
    let mut slot: Vec<usize> = vec![];
    for (f, joins) in files {
        match run_key(&f, by_type).filter(|_| joins) {
            Some(key) => match run_of.get(&key) {
                Some(&i) => runs[i].1.push(f),
                None => {
                    run_of.insert(key.clone(), runs.len());
                    runs.push((key, vec![f]));
                    slot.push(out.len());
                    out.push(None);
                }
            },
            None => out.push(Some(Source::File(f))),
        }
    }
    for ((key, mut picked), at) in runs.into_iter().zip(slot) {
        sort_run(&mut picked, opts.alphabetical);
        // One picked file: its whole run from the folder.
        if picked.len() == 1 && opts.sequence {
            let mut all = run_files(services, &key, by_type, &mut folders);
            sort_run(&mut all, opts.alphabetical);
            if all.len() >= 2 {
                picked = all;
            }
        }
        let src = match picked.len() {
            0 => None,
            1 => picked.pop().map(Source::File),
            _ => Some(Source::Sequence { files: picked, alphabetical: opts.alphabetical }),
        };
        if let Some(o) = out.get_mut(at) {
            *o = src;
        }
    }
    out.into_iter().flatten().collect()
}

/// The image sequences importing `paths` would make (the Import dialog asks about them).
pub fn sequences(services: &dyn Services, paths: &[String], alphabetical: bool) -> Vec<Vec<String>> {
    group(services, paths, SequenceOptions { alphabetical, ..Default::default() })
        .into_iter()
        .filter_map(|s| match s {
            Source::Sequence { files, .. } => Some(files),
            Source::File(_) => None,
        })
        .collect()
}

/// A folder listing with each run of numbered stills (two files or more) as one entry, at the
/// place of its first listed file, and every other path as an entry of its own. A run's files are
/// in frame order. The import file browser's Collapse Sequences view and
/// `mediaBrowser.list {collapseSequences}`.
pub fn collapse_runs(paths: &[String]) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![];
    let mut run_of: HashMap<RunKey, usize> = HashMap::new();
    for p in paths {
        let Some(key) = run_key(p, false) else {
            out.push(vec![p.clone()]);
            continue;
        };
        if let Some(&i) = run_of.get(&key)
            && let Some(run) = out.get_mut(i)
        {
            run.push(p.clone());
        } else {
            run_of.insert(key, out.len());
            out.push(vec![p.clone()]);
        }
    }
    for files in out.iter_mut().filter(|f| f.len() > 1) {
        sort_run(files, false);
    }
    out
}

/// Probe what a [`Source`] makes. A sequence is its first file's footage with every file, at
/// `rate`, showing gaps in its numbering as placeholders, as in After Effects (in Force
/// Alphabetical Order the files play one after another).
pub fn probe(importer: &dyn Importer, src: &Source, rate: FrameRate) -> Result<Footage, String> {
    Ok(probe_noting(importer, src, rate)?.0)
}

/// [`probe`], and what the media layer left out of the file ([`Importer::probe_noting`]).
pub(crate) fn probe_noting(importer: &dyn Importer, src: &Source, rate: FrameRate) -> Result<(Footage, Option<String>), String> {
    let (mut f, note) = importer.probe_noting(src.path())?;
    let Source::Sequence { files, alphabetical } = src else { return Ok((f, note)) };
    if f.kind != FootageKind::Still {
        return Ok((f, note));
    }
    f.kind = FootageKind::Sequence;
    f.sequence = files.clone();
    f.alphabetical = *alphabetical;
    f.frame_rate = rate;
    f.native_rate = None;
    f.sync_sequence_duration();
    importer.add_frames(files.get(1..).unwrap_or_default());
    Ok((f, note))
}

/// What bringing in footage `f`, named `name`, tells the user: what the media layer left out of
/// the file (`note`, from [`probe_noting`]), a PhotoCraft canvas larger or smaller than its saved
/// composite, and, with `report_missing_frames`, the gaps in a numbered sequence.
pub(crate) fn import_note(services: &dyn Services, report_missing_frames: bool, name: &str, f: &Footage, mut note: Option<String>) -> Option<String> {
    // The composite has already probed successfully. Optional canvas metadata must
    // not prevent Footage import when its read or outline exceeds another limit.
    // (One layer of the document doesn't show the composite.)
    if f.codec == "PhotoCraft"
        && f.layer.is_none()
        && let Ok(bytes) = services.read_pcraft(&f.path)
        && let Ok(outline) = craft_doc::outline(&bytes, &craft_doc::Limits::default())
        && let Some(canvas) = outline.canvas
        && (canvas.width, canvas.height) != (f.width, f.height)
    {
        note = Some(format!("{name}: imported the saved {} × {} composite of a {} × {} PhotoCraft canvas", f.width, f.height, canvas.width, canvas.height));
    }
    // Settings ▸ Import ▸ Report Missing Frames (numbered sequences).
    if f.kind == FootageKind::Sequence
        && !f.alphabetical
        && report_missing_frames
        && let Some(gaps) = missing_report(&f.sequence)
    {
        let gaps = format!("{name}: {gaps} (the previous frame is held)");
        note = Some(note.map_or(gaps.clone(), |w| format!("{w}; {gaps}")));
    }
    note
}

/// Probe one path the way it imports by default: a numbered still with numbered siblings
/// brings its run as a sequence (Replace Footage, Reload, proxies, render outputs).
pub fn probe_path(importer: &dyn Importer, services: &dyn Services, path: &str, rate: FrameRate) -> Result<Footage, String> {
    probe(importer, &source_of(services, path, SequenceOptions::default()), rate)
}

/// What importing the one file `path` makes.
pub fn source_of(services: &dyn Services, path: &str, opts: SequenceOptions) -> Source {
    group(services, &[path.to_string()], opts).into_iter().next().unwrap_or_else(|| Source::File(path.to_string()))
}

impl crate::Session {
    /// Image sequences' frame rate on import: Settings ▸ Import ▸ Sequence Footage.
    pub fn sequence_rate(&self) -> FrameRate {
        FrameRate::from_f64(self.prefs.import.sequence_fps)
    }

    /// Probe `path` as footage the way it imports by default ([`probe_path`]).
    pub(crate) fn probe_footage(&self, path: &str) -> Result<Footage, String> {
        let importer = self.importer.as_ref().ok_or("media import is not available in this build")?;
        probe_path(importer.as_ref(), self.services.as_ref(), path, self.sequence_rate())
    }

    /// Probe `src` as footage, with the note File ▸ Import gives for it ([`import_note`]).
    pub(crate) fn probe_with_note(&self, src: &Source) -> Result<(Footage, Option<String>), String> {
        let importer = self.importer.as_ref().ok_or("media import is not available in this build")?;
        let (f, note) = probe_noting(importer.as_ref(), src, self.sequence_rate())?;
        let note = import_note(self.services.as_ref(), self.prefs.import.report_missing_frames, &src.name(), &f, note);
        Ok((f, note))
    }

    /// Show the notes of footage that came in ([`import_note`]), one toast each.
    pub(crate) fn toast_notes(&mut self, notes: &[String]) {
        self.events.extend(notes.iter().map(|n| crate::Event::Toast { message: n.clone(), error: true }));
    }
}

/// Settings ▸ Import ▸ Report Missing Frames: "3 missing frames (3–4, 6)". `None` when the
/// numbering is continuous.
pub fn missing_report(files: &[String]) -> Option<String> {
    let gaps = missing_frame_ranges(files);
    let total: i64 = gaps.iter().map(|(a, b)| b.saturating_sub(*a).saturating_add(1)).fold(0, i64::saturating_add);
    let list: Vec<String> = gaps.iter().map(|(a, b)| if a == b { a.to_string() } else { format!("{a}–{b}") }).collect();
    (!gaps.is_empty()).then(|| format!("{total} missing frame{} ({})", if total == 1 { "" } else { "s" }, list.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file table: listed folders and their files.
    struct Table(Vec<&'static str>);
    impl Services for Table {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::Error::other(path.to_string()))
        }
        fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn list_dir(&self, dir: &str) -> Vec<String> {
            self.0.iter().filter(|p| folder(p) == dir).map(|p| p.to_string()).collect()
        }
        fn is_dir(&self, path: &str) -> bool {
            self.0.iter().any(|p| folder(p) == path)
        }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn groups_runs_ranges_folders_and_alphabetical() {
        let t = Table(vec!["/s/a_0002.png", "/s/a_0001.png", "/s/a_0010.png", "/s/b_1.png", "/s/notes.txt", "/s/c.png", "/s/a_0003.jpg", "/x/one_1.png"]);
        let on = SequenceOptions::default();
        // One picked file: its run from the folder, in frame order.
        assert_eq!(
            group(&t, &strs(&["/s/a_0010.png"]), on),
            [Source::Sequence { files: strs(&["/s/a_0001.png", "/s/a_0002.png", "/s/a_0010.png"]), alphabetical: false }]
        );
        // A picked range stays that range; other files import as they are.
        assert_eq!(
            group(&t, &strs(&["/s/c.png", "/s/a_0010.png", "/s/a_0002.png", "/s/b_1.png", "/x/one_1.png"]), on),
            [
                Source::File("/s/c.png".into()),
                Source::Sequence { files: strs(&["/s/a_0002.png", "/s/a_0010.png"]), alphabetical: false },
                Source::File("/s/b_1.png".into()),
                Source::File("/x/one_1.png".into()),
            ]
        );
        // Sequence off: every file on its own.
        assert_eq!(
            group(&t, &strs(&["/s/a_0001.png"]), SequenceOptions { sequence: false, folders: false, ..Default::default() }),
            [Source::File("/s/a_0001.png".into())]
        );
        // A folder: its media files, runs as sequences.
        let g = group(&t, &strs(&["/s"]), on);
        assert_eq!(g.len(), 4, "{g:?}");
        assert_eq!(g[0], Source::Sequence { files: strs(&["/s/a_0001.png", "/s/a_0002.png", "/s/a_0010.png"]), alphabetical: false });
        assert_eq!(g[0].name(), "a_[0001-0010].png");
        assert!(!g.iter().any(|s| s.path().ends_with(".txt")));
        // Force Alphabetical Order: every PNG in the folder, by name.
        let a = group(&t, &strs(&["/s/c.png"]), SequenceOptions { alphabetical: true, ..Default::default() });
        assert_eq!(a, [Source::Sequence { files: strs(&["/s/a_0001.png", "/s/a_0002.png", "/s/a_0010.png", "/s/b_1.png", "/s/c.png"]), alphabetical: true }]);
        assert_eq!(a[0].name(), "a_0001.png");
        assert_eq!(sequences(&t, &strs(&["/s/a_0001.png", "/s/c.png"]), false).len(), 1);
    }

    /// A folder's PDF, Illustrator and EPS files import one by one, numbered or not, beside the
    /// sequences of its numbered stills; picked ones never form a sequence either.
    #[test]
    fn vector_documents_import_from_folders_as_single_files() {
        let t = Table(vec![
            "/v/art_0001.ai",
            "/v/art_0002.ai",
            "/v/Logo.PDF",
            "/v/mark_1.eps",
            "/v/mark_2.eps",
            "/v/plate_1.epsf",
            "/v/plate_2.epsf",
            "/v/prev_1.EPSI",
            "/v/prev_2.EPSI",
            "/v/notes.txt",
            "/v/p_0001.png",
            "/v/p_0002.png",
        ]);
        let file = |p: &str| Source::File(p.into());
        for alphabetical in [false, true] {
            let opts = SequenceOptions { alphabetical, ..Default::default() };
            let want = [
                file("/v/art_0001.ai"),
                file("/v/art_0002.ai"),
                file("/v/Logo.PDF"),
                file("/v/mark_1.eps"),
                file("/v/mark_2.eps"),
                Source::Sequence { files: strs(&["/v/p_0001.png", "/v/p_0002.png"]), alphabetical },
                file("/v/plate_1.epsf"),
                file("/v/plate_2.epsf"),
                file("/v/prev_1.EPSI"),
                file("/v/prev_2.EPSI"),
            ];
            assert_eq!(group(&t, &strs(&["/v"]), opts), want, "alphabetical: {alphabetical}");
            let picked = ["/v/art_0001.ai", "/v/art_0002.ai", "/v/mark_1.eps", "/v/plate_2.epsf", "/v/prev_1.EPSI"];
            assert_eq!(group(&t, &strs(&picked), opts), picked.iter().map(|p| file(p)).collect::<Vec<_>>(), "alphabetical: {alphabetical}");
        }
    }

    /// VectorCraft documents list as media in the Media Browser and import from a folder, each on
    /// its own, as SVG files do: numbered ones don't form a sequence.
    #[test]
    fn vectorcraft_documents_are_media_but_not_sequences() {
        assert_eq!(crate::media_browser::kind_of("/art/Poster.VECTORCRAFT"), Some("image"));
        let t = Table(vec!["/art/frame_0001.vectorcraft", "/art/frame_0002.vectorcraft"]);
        let on = SequenceOptions::default();
        assert_eq!(group(&t, &strs(&["/art/frame_0001.vectorcraft"]), on), [Source::File("/art/frame_0001.vectorcraft".into())]);
        assert_eq!(group(&t, &strs(&["/art"]), on), [Source::File("/art/frame_0001.vectorcraft".into()), Source::File("/art/frame_0002.vectorcraft".into())]);
    }

    /// Hundreds of files picked one by one from one folder: the folder is listed once, not
    /// once per file, and each finds its run by key.
    #[test]
    fn picked_files_of_one_folder_list_it_once() {
        struct Counting(Table, std::sync::atomic::AtomicUsize);
        impl Services for Counting {
            fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
                self.0.read_file(path)
            }
            fn write_file(&self, p: &str, b: &[u8]) -> std::io::Result<()> {
                self.0.write_file(p, b)
            }
            fn list_dir(&self, dir: &str) -> Vec<String> {
                self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.0.list_dir(dir)
            }
            fn is_dir(&self, path: &str) -> bool {
                self.0.is_dir(path)
            }
        }
        let names: Vec<&'static str> = (0..200).map(|i| &*Box::leak(format!("/s/x{i}_1.png").into_boxed_str())).collect();
        let t = Counting(Table(names.clone()), Default::default());
        let picked: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        let g = group(&t, &picked, SequenceOptions::default());
        assert_eq!(g.len(), 200);
        assert_eq!(t.1.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    /// Collapse Sequences: a run is one entry where its first file is listed, in frame order;
    /// lone numbered stills, other kinds and unnumbered files stay on their own.
    #[test]
    fn collapse_runs_lists_each_run_once() {
        let listed = strs(&["/s/a_0010.png", "/s/a_0002.png", "/s/b_1.png", "/s/c.png", "/s/notes.txt", "/s/a_0001.png", "/s/a_0003.jpg"]);
        let entries = collapse_runs(&listed);
        assert_eq!(
            entries,
            [
                strs(&["/s/a_0001.png", "/s/a_0002.png", "/s/a_0010.png"]),
                strs(&["/s/b_1.png"]),
                strs(&["/s/c.png"]),
                strs(&["/s/notes.txt"]),
                strs(&["/s/a_0003.jpg"]),
            ]
        );
    }

    /// A picked folder's listing serves the run lookup of its lone files: one listing in all.
    #[test]
    fn a_picked_folder_is_listed_once() {
        struct Counting(Table, std::sync::atomic::AtomicUsize);
        impl Services for Counting {
            fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
                self.0.read_file(path)
            }
            fn write_file(&self, p: &str, b: &[u8]) -> std::io::Result<()> {
                self.0.write_file(p, b)
            }
            fn list_dir(&self, dir: &str) -> Vec<String> {
                self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.0.list_dir(dir)
            }
            fn is_dir(&self, path: &str) -> bool {
                self.0.is_dir(path)
            }
        }
        let t = Counting(Table(vec!["/s/a_0001.png", "/s/b_0001.png", "/s/b_0002.png"]), Default::default());
        let g = group(&t, &strs(&["/s"]), SequenceOptions::default());
        assert_eq!(g.len(), 2, "{g:?}");
        assert_eq!(t.1.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    /// #431: `file.import` brings picked or dropped numbered stills in as stills; only a folder or
    /// an explicit `sequence: true` makes a sequence, as After Effects' Sequence checkbox does.
    #[test]
    fn import_takes_stills_unless_asked_for_a_sequence() {
        let t = Table(vec!["/s/a_0001.png", "/s/a_0002.png", "/s/a_0003.png", "/s/IMG_0001.jpg", "/s/IMG_0042.jpg"]);
        let opts = |p: serde_json::Value| SequenceOptions::for_import(&p);
        let none = opts(serde_json::json!({"drag": true}));
        assert_eq!(group(&t, &strs(&["/s/a_0002.png"]), none), [Source::File("/s/a_0002.png".into())]);
        assert_eq!(group(&t, &strs(&["/s/IMG_0001.jpg", "/s/IMG_0042.jpg"]), none).len(), 2);
        // A dropped folder: its runs as sequences (Alt-drag: `sequence: false`, files on their own).
        assert_eq!(group(&t, &strs(&["/s"]), none).len(), 2);
        assert_eq!(group(&t, &strs(&["/s"]), opts(serde_json::json!({"sequence": false}))).len(), 5);
        // The Sequence checkbox: one picked file brings its whole run.
        let on = group(&t, &strs(&["/s/a_0002.png"]), opts(serde_json::json!({"sequence": true})));
        assert!(matches!(on.as_slice(), [Source::Sequence { files, .. }] if files.len() == 3), "{on:?}");
    }

    #[test]
    fn windows_paths_and_reports() {
        let t = Table(vec!["C:\\r\\f_01.exr", "C:\\r\\f_02.exr", "C:\\r\\f_05.exr"]);
        let g = group(&t, &strs(&["C:\\r\\f_02.exr"]), SequenceOptions::default());
        assert_eq!(g, [Source::Sequence { files: strs(&["C:\\r\\f_01.exr", "C:\\r\\f_02.exr", "C:\\r\\f_05.exr"]), alphabetical: false }]);
        assert_eq!(missing_report(&strs(&["a_001.png", "a_002.png", "a_005.png", "a_007.png"])).as_deref(), Some("3 missing frames (3–4, 6)"));
        assert_eq!(missing_report(&strs(&["a1.png", "a2.png"])), None);
        assert_eq!(folder("/x.png"), "/");
        assert_eq!(file_name("C:\\r\\f_01.exr"), "f_01.exr");
    }
}
