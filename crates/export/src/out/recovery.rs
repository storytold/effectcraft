//! The recovery file of a strict job that replaces files: the new files, then each original
//! before it is overwritten. A list beside it names the originals it holds, for the person
//! whose render was killed and for the next render to the same output.
//!
//! The render holds a lock on the list until it ends, so a list that can be locked was left
//! behind. The system releases the lock however the render ends.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use effectcraft_project::render_queue::{sequence_frame, sequence_parts};

use super::storage::{Identity, LockedOutput, OwnFile, location, open_regular, ours, parent, sync};
use crate::AllowsWrite;

const PREFIX: &str = "effectcraft-recovery-";
/// Added to the name of a recovery file: its list.
const LIST: &str = ".txt";

/// The first lines of a list. The next render finds its own output's lists by them, so with
/// another wording it would no longer recognise the older ones.
fn head(output: &str) -> String {
    let output = full_path(output);
    format!("EffectCraft recovery list 1\nOutput: {output}\nEarlier files in the file of the same name without {LIST} (offset, length, path):\n")
}

/// `path` for a list and for messages: whole, however its folder was spelled, and on one line.
fn full_path(path: &str) -> String {
    let path = Path::new(path);
    resolved(parent(path)).join(path.file_name().unwrap_or_default()).display().to_string().replace(char::is_control, "\u{fffd}")
}

/// The same whether `folder` exists or not, as the log of a refused render can make a `shot_[##]`.
fn resolved(folder: &Path) -> PathBuf {
    fs::canonicalize(folder).unwrap_or_else(|_| match folder.file_name() {
        Some(name) => resolved(parent(folder)).join(name),
        None => std::path::absolute(folder).unwrap_or_else(|_| folder.to_owned()),
    })
}

/// Where a recovery file holds the contents a file had before the render.
pub(super) struct Original {
    path: String,
    offset: u64,
    len: u64,
}

impl Original {
    pub fn new(path: &str, bytes: &Range<u64>) -> Self {
        Self { path: full_path(path), offset: bytes.start, len: bytes.end - bytes.start }
    }

    fn line(&self) -> String {
        format!("{} {} {}\n", self.offset, self.len, self.path)
    }

    fn parse(line: &str) -> Option<Self> {
        let (offset, rest) = line.strip_suffix('\n')?.split_once(' ')?;
        let (len, path) = rest.split_once(' ')?;
        Some(Self { path: path.replace(char::is_control, "\u{fffd}"), offset: offset.parse().ok()?, len: len.parse().ok()? })
    }
}

/// A running job's recovery file and its list, both removed when this is dropped: the list last,
/// as nobody could tell what a recovery file without one holds, and unlocked only after that.
pub(super) struct Journal {
    data: OwnFile,
    list: OwnFile,
    lines: LockedOutput,
}

impl Journal {
    /// Also returns the open recovery file. `output` is the job's, `path` the first file it replaces.
    pub fn create(output: &str, path: &str, allows_write: Option<AllowsWrite<'_>>) -> io::Result<(Self, File)> {
        // Around numbered folders, as the next render may start at another one. Only if no file can
        // be made there in the frame's own folder: that is not found again, but the job can go on.
        let around = sequence_frame(output, path).map(|_| unnumbered(output)).filter(|folder| may_write(allows_write, folder));
        let mut result = Err(io::Error::other("no folder for a recovery file"));
        for folder in around.into_iter().chain([parent(Path::new(path)).to_owned()]) {
            for place in places(&folder, allows_write)? {
                result = Self::create_in(&place, output);
                if result.is_ok() {
                    return result;
                }
            }
        }
        result
    }

    fn create_in(place: &Path, output: &str) -> io::Result<(Self, File)> {
        // The next render could not find them in a folder that cannot be listed.
        fs::read_dir(place)?;
        let (list, lines) = OwnFile::new(tempfile::Builder::new().prefix(PREFIX).suffix(LIST).tempfile_in(place)?)?;
        // Waits only for another render that is just looking at the new list.
        lines.lock().map_err(|e| io::Error::other(format!("cannot lock {}: {e}", list.path.display())))?;
        let mut lines = LockedOutput(lines);
        lines.0.write_all(head(output).as_bytes())?;
        // The recovery file comes second, so there is none whose list cannot be recognised.
        sync(&lines.0)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let path = list.path.with_extension("");
        let file = options.open(&path)?;
        let (data, file) = OwnFile::new(tempfile::NamedTempFile::from_parts(file, tempfile::TempPath::try_from_path(path)?))?;
        // The names have to survive a power cut too, where the system can sync a folder.
        #[cfg(unix)]
        if let Err(error) = sync(&File::open(place)?)
            && !super::storage::unsupported(&error)
        {
            return Err(error);
        }
        Ok((Self { data, list, lines }, file))
    }

    /// Only after this may `path` be overwritten: its contents, at `bytes` of the recovery
    /// file, and their place in the list are on the disk.
    pub fn save(&mut self, data: &File, path: &str, bytes: &Range<u64>) -> io::Result<()> {
        for (file, name) in [(data, &self.data.path), (&self.lines.0, &self.list.path)] {
            if !Identity::capture(file)?.matches(name).unwrap_or(false) {
                return Err(io::Error::other(format!("{} was moved or removed during the render", name.display())));
            }
        }
        sync(data)?;
        self.lines.0.write_all(Original::new(path, bytes).line().as_bytes())?;
        sync(&self.lines.0)
    }

    /// Leaves both files for the person, and says how to get back what could not be restored.
    pub fn keep(mut self, data: &File, originals: &[Original]) -> String {
        self.data.keep();
        self.list.keep();
        how_to_restore(data, &self.data.path, originals)
    }
}

fn may_write(allows_write: Option<AllowsWrite<'_>>, folder: &Path) -> bool {
    allows_write.is_none_or(|allowed| allowed(folder))
}

/// The folder that all frames of `output` are in. If the frame number is in the name of a folder,
/// that is the one around the numbered folders.
fn unnumbered(output: &str) -> PathBuf {
    let (before, ..) = sequence_parts(output);
    parent(Path::new(&format!("{before}0"))).to_owned()
}

/// The folders for the recovery file of a job that replaces files in `folder`, best first.
fn places(folder: &Path, allows_write: Option<AllowsWrite<'_>>) -> io::Result<Vec<PathBuf>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Keep the recovery path valid if the output folder moves, but never
        // cross a mount point, leave the folders the job may write in or
        // require write access above the output folder.
        let folder = fs::canonicalize(folder)?;
        let device = folder.metadata()?.dev();
        let above = folder.parent().filter(|above| may_write(allows_write, above) && above.metadata().is_ok_and(|m| m.dev() == device));
        Ok(above.map(Path::to_owned).into_iter().chain([folder.clone()]).collect())
    }
    #[cfg(not(unix))]
    {
        let _ = allows_write;
        Ok(vec![folder.to_owned()])
    }
}

/// What a person has to do with the recovery file `data` that holds `originals`.
fn how_to_restore(data: &File, path: &Path, originals: &[Original]) -> String {
    const NAMED: usize = 3;
    let mut held: Vec<_> = originals.iter().take(NAMED).map(|o| format!("{} (offset {}, length {})", o.path, o.offset, o.len)).collect();
    if originals.len() > NAMED {
        held.push(format!("{} more", originals.len() - NAMED));
    }
    let held = if held.is_empty() { "possibly one, as the list is cut off".into() } else { held.join(", ") };
    format!(
        "the recovery file holds earlier files, listed in the {LIST} file beside it: {held}. Copy each to a file of its own and check it, then move both files away; {}",
        location(data, path, "recovery file: ", "recovery file")
    )
}

/// Looks for the recovery files that killed renders to `output` left, before a job writes there.
/// One that holds no original is removed. One that holds an original, or may hold one, is left
/// alone and is an error: the output may be damaged, and only a person can say what to keep.
/// `own` is the job's, if it has one by now.
pub(super) fn settle_locking(
    output: &str,
    overflow: &[String],
    allows_write: Option<AllowsWrite<'_>>,
    own: Option<&Journal>,
    try_lock: impl Fn(&File) -> Result<(), fs::TryLockError>,
) -> io::Result<()> {
    let head = head(output);
    // The job writes in the folder of its output in any case.
    let mut folders = vec![parent(Path::new(output)).to_owned()];
    folders.extend([unnumbered(output)].into_iter().chain(overflow.iter().map(PathBuf::from)).filter(|folder| may_write(allows_write, folder)));
    folders.dedup();
    for place in folders.iter().filter_map(|folder| places(folder, allows_write).ok()).flatten() {
        // (none is made in a folder that does not exist or cannot be listed)
        for entry in fs::read_dir(&place).into_iter().flatten().flatten() {
            if !entry.file_name().to_str().is_some_and(|name| name.starts_with(PREFIX) && name.ends_with(LIST)) {
                continue;
            }
            let list = entry.path();
            // Not even opened: on a share, macOS gives a process a lock it already has, and closing
            // the file then ends that lock.
            if own.is_some_and(|own| *own.list.path == *list) {
                continue;
            }
            let Some(left) = Leftover::read(&list, &head, &try_lock) else { continue };
            // Never a path that the list gives.
            let path = list.with_extension("");
            let holds = left.cut_off || !left.originals.is_empty();
            let stopped = |why: String| {
                io::Error::other(format!(
                    "an earlier render was interrupted while it replaced files at this output, so this one stopped before it replaced any: {why}"
                ))
            };
            let here = match own_file(&path) {
                // Emptied, it holds nothing: its render was removing it, with every output complete or restored.
                Ok(data) if holds && !data.metadata().is_ok_and(|meta| meta.len() == 0) => {
                    return Err(stopped(how_to_restore(&data, &path, &left.originals)));
                }
                Ok(_) => true,
                Err(error) if holds && error.kind() != io::ErrorKind::NotFound => {
                    let (path, list) = (path.display(), list.display());
                    return Err(stopped(format!(
                        "{list} names earlier files in the recovery file {path}, which cannot be read: {error}. Make it readable, or move both files away"
                    )));
                }
                Err(error) if !holds && error.kind() == io::ErrorKind::NotFound => false,
                // (a list whose recovery file was taken away is left for whoever took it)
                Err(_) => continue,
            };
            // (closed by now, as Windows removes no file that is open)
            if left.dead && (!here || fs::remove_file(&path).is_ok()) {
                let _ = fs::remove_file(&list);
            }
        }
    }
    Ok(())
}

/// Opens a file that others may have put there: no link, and on Unix only the user's own.
/// Only to read it, as the person may have protected it.
fn own_file(path: &Path) -> io::Result<File> {
    let file = open_regular(path, File::options().read(true))?;
    if ours(&file.metadata()?) { Ok(file) } else { Err(io::Error::other("it belongs to another user")) }
}

/// What a list says that no running render holds.
struct Leftover {
    originals: Vec<Original>,
    /// Something follows that is not a whole line.
    cut_off: bool,
    /// False where the file system has no locks, so its render may still be running.
    dead: bool,
}

impl Leftover {
    fn read(list: &Path, head: &str, try_lock: impl Fn(&File) -> Result<(), fs::TryLockError>) -> Option<Self> {
        let mut file = own_file(list).ok()?;
        let dead = match try_lock(&file) {
            Ok(()) => true,
            Err(fs::TryLockError::WouldBlock) => return None,
            // How a share says that another computer holds the lock.
            Err(fs::TryLockError::Error(error)) if error.kind() == io::ErrorKind::PermissionDenied => return None,
            Err(fs::TryLockError::Error(_)) => false,
        };
        let mut text = vec![0; head.len()];
        file.read_exact(&mut text).ok()?;
        if text != head.as_bytes() {
            return None;
        }
        text.clear();
        let read = file.read_to_end(&mut text);
        let text = String::from_utf8_lossy(&text);
        let lines = text.split_inclusive('\n');
        let originals: Vec<_> = lines.clone().map_while(Original::parse).collect();
        Some(Self { cut_off: read.is_err() || originals.len() < lines.count(), originals, dead })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::out::Written;

    /// A folder of the test's own with the output folder of a job in it, and the folder that its
    /// recovery file goes to: one of the two, by system.
    fn folder() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        let place = place(&out);
        (dir, out, place)
    }

    fn place(out: &Path) -> PathBuf {
        places(out, None).unwrap().swap_remove(0)
    }

    fn entries(folder: &Path) -> Vec<PathBuf> {
        let mut paths: Vec<_> = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()).collect();
        paths.sort();
        paths
    }

    /// What is left of a killed render: its files, and no lock. Returns the recovery file.
    fn killed(journal: Journal) -> PathBuf {
        let path = journal.data.path.to_path_buf();
        journal.keep(&File::open(&path).unwrap(), &[]);
        path
    }

    /// The look before a job has a recovery file of its own.
    fn settle(output: &str, overflow: &[String], allows_write: Option<AllowsWrite<'_>>) -> io::Result<()> {
        settle_locking(output, overflow, allows_write, None, File::try_lock_shared)
    }

    /// Renders two small frames to `output`. `during` runs once they are made, before any replaces a file.
    fn export(output: &str, skip_existing: bool, options: crate::JobOptions<'_>, mut during: impl FnMut()) -> crate::Result<crate::Report> {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_project::{Comp, ItemKind, Project};
        let mut project = Project::default();
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, effectcraft_time::Tick::from_seconds_f64(0.08));
        let comp = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let job = crate::Job {
            project: &project,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: None,
            comp,
            settings: &RenderSettings { skip_existing, ..Default::default() },
            output: &OutputModule::for_format(OutputFormat::PngSequence),
            path: output,
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { strict_footage: true, ..options },
        };
        crate::export(&job, &mut |_| {
            during();
            true
        })
    }

    #[test]
    fn the_render_after_a_killed_one_says_where_the_earlier_file_is() {
        use std::io::BufRead;
        use std::process::{Command, Stdio};

        const OUTPUT: &str = "EFFECTCRAFT_TEST_KILLED_RENDER";
        let frames = |output: &str| ["0", "1"].map(|n| output.replace("[#]", n));
        if let Ok(output) = std::env::var(OUTPUT) {
            let [first, second] = frames(&output);
            let mut files = Written::new(&output, None);
            for path in [&first, &second] {
                files.frame(path, true, b"new").unwrap();
            }
            files
                .publish_with(None, |path| {
                    if path == second {
                        println!("\nreplaced the first");
                        // Ends by itself if the test does.
                        let _ = io::stdin().read(&mut [0]);
                    }
                })
                .unwrap();
            return;
        }

        let (_dir, out, _) = folder();
        let output = out.join("f_[#].png").to_str().unwrap().to_owned();
        let [first, second] = frames(&output);
        fs::write(&first, b"the first").unwrap();
        fs::write(&second, b"the second").unwrap();
        let mut render = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "out::recovery::tests::the_render_after_a_killed_one_says_where_the_earlier_file_is", "--nocapture"])
            .env(OUTPUT, &output)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = io::BufReader::new(render.stdout.take().unwrap()).lines().map_while(io::Result::ok);
        assert!(said.any(|line| line.contains("replaced the first")));
        render.kill().unwrap();
        render.wait().unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"new");

        // Also a render that would find every frame there, and write none.
        for skip_existing in [true, false] {
            let error = export(&output, skip_existing, Default::default(), || panic!("it rendered first")).unwrap_err().to_string();
            let (_, place) = error.split_once(&format!("{} (offset ", full_path(&first))).expect(&error);
            let (offset, rest) = place.split_once(", length ").unwrap();
            let (offset, len): (usize, usize) = (offset.parse().unwrap(), rest.split_once(')').unwrap().0.parse().unwrap());
            let (_, file) = error.split_once("recovery file: ").unwrap();
            assert_eq!(&fs::read(file).unwrap()[offset..][..len], b"the first");
            assert!(!error.contains(&full_path(&second)), "{error}");
            assert_eq!(fs::read(&first).unwrap(), b"new");
            assert_eq!(fs::read(&second).unwrap(), b"the second");
            if !skip_existing {
                // The person takes both files away.
                fs::remove_file(file).unwrap();
                fs::remove_file(format!("{file}{LIST}")).unwrap();
            }
        }
        export(&output, false, Default::default(), || ()).unwrap();
        assert!(fs::read(&first).unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn a_recovery_file_without_an_original_goes_once_its_render_is_dead() {
        let (dir, out, place) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        let clean = entries(&place);
        let (journal, data) = Journal::create(&output, &output, None).unwrap();
        let before = entries(&place);
        assert_eq!(before.len(), clean.len() + 2, "the recovery file and its list");
        settle(&output, &[], None).unwrap();
        assert_eq!(entries(&place), before, "its render is running");
        drop(data);
        // As a process that is just being started has one.
        let _duplicate = journal.lines.0.try_clone().unwrap();
        killed(journal);

        // The folder above is out of bounds for this one.
        #[cfg(unix)]
        settle(&output, &[], Some(&|folder: &Path| folder.ends_with("out"))).unwrap();
        // The recovery files of both folders can be in the one above.
        let sibling = dir.path().join("two");
        fs::create_dir(&sibling).unwrap();
        settle(sibling.join("a.mov").to_str().unwrap(), &[], None).unwrap();
        fs::remove_dir(sibling).unwrap();
        // Without locks nobody can tell that its render is dead.
        settle_locking(&output, &[], None, None, |_| Err(fs::TryLockError::Error(io::ErrorKind::Unsupported.into()))).unwrap();
        assert_eq!(entries(&place), before);

        settle(&output, &[], None).unwrap();
        assert_eq!(entries(&place), clean);
    }

    #[test]
    fn overflow_folders_are_looked_in_only_by_a_job_that_can_use_them() {
        struct Room;
        impl effectcraft_project::render_queue::StorageQuota for Room {
            fn has_room(&self, _: &str, _: u64) -> bool {
                true
            }
        }
        let (dir, out, _) = folder();
        let output = out.join("f_[#].png").to_str().unwrap().to_owned();
        let overflow = dir.path().join("other/overflow");
        fs::create_dir_all(&overflow).unwrap();
        let beside: AllowsWrite<'_> = &|folder| folder.ends_with("overflow");
        killed(with_original(&output, overflow.join("f_0.png").to_str().unwrap(), Some(beside)));
        let export = |skip_existing, storage, allows_write| {
            let overflow = vec![overflow.to_str().unwrap().to_owned()];
            export(&output, skip_existing, crate::JobOptions { storage, overflow, allows_write, ..Default::default() }, || ())
        };
        export(false, None, None).unwrap();
        export(false, Some(&Room), Some(&|folder| !folder.ends_with("overflow"))).unwrap();
        export(false, Some(&Room), None).unwrap_err();
        // It would take the damaged frame there for a finished one.
        export(true, None, None).unwrap_err();
    }

    /// A journal with an original of `path` in it, as before an overwrite.
    fn with_original(output: &str, path: &str, allows_write: Option<AllowsWrite<'_>>) -> Journal {
        let (mut journal, mut data) = Journal::create(output, path, allows_write).unwrap();
        data.write_all(b"earlier").unwrap();
        journal.save(&data, path, &(0..7)).unwrap();
        journal
    }

    #[test]
    fn a_render_that_is_killed_while_the_next_one_runs_still_stops_it() {
        // With Skip Existing Files the next one opens no file.
        for skip_existing in [true, false] {
            let (_dir, out, _) = folder();
            let output = out.join("f_[#].png").to_str().unwrap().to_owned();
            let frames = ["f_0.png", "f_1.png"].map(|name| out.join(name));
            for path in &frames {
                fs::write(path, b"damaged").unwrap();
            }
            let mut running = Some(with_original(&output, frames[0].to_str().unwrap(), None));
            let error = export(&output, skip_existing, Default::default(), || drop(running.take().map(killed))).unwrap_err();
            assert!(running.is_none() && error.to_string().contains("offset 0, length 7"), "{error}");
            for path in &frames {
                assert_eq!(fs::read(path).unwrap(), b"damaged");
            }
        }
    }

    #[test]
    fn a_frame_number_in_a_folder_name_does_not_hide_the_recovery_file() {
        let (_dir, out, _) = folder();
        #[cfg(unix)]
        let out = {
            let link = out.join("link");
            std::os::unix::fs::symlink(&out, &link).unwrap();
            link
        };
        let output = out.join("shot_[##]").join("still").join("a.png").to_str().unwrap().to_owned();
        let frame = output.replace("[##]", "07");
        fs::create_dir_all(parent(Path::new(&frame))).unwrap();
        killed(with_original(&output, &frame, None));
        assert!(settle(&output, &[], None).unwrap_err().to_string().contains(&full_path(&frame)));
        // As the log of the refused render makes it.
        fs::create_dir_all(parent(Path::new(&output))).unwrap();
        settle(&output, &[], None).unwrap_err();
        // A movie's name is no template, and the folder around `take #7` is not its own.
        let movie = out.join("take #7").join("a.mov").to_str().unwrap().to_owned();
        fs::create_dir(parent(Path::new(&movie))).unwrap();
        killed(with_original(&movie, out.join("a.mov").to_str().unwrap(), Some(&|_| false)));
        settle(&movie, &[], Some(&|folder| folder.ends_with("take #7"))).unwrap();
        settle(&movie, &[], None).unwrap_err();
    }

    #[test]
    fn the_output_folder_is_looked_in_even_if_no_other_folder_may_be() {
        let (_dir, out, _) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        // As for an agent whose project was opened with other write roots.
        let nowhere: AllowsWrite<'_> = &|_| false;
        killed(with_original(&output, &output, Some(nowhere)));
        settle(&output, &[], Some(nowhere)).unwrap_err();
    }

    #[test]
    fn the_locks_of_a_share_make_no_running_render_a_killed_one() {
        let (_dir, out, place) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        // A second lock on the job's own list is no error there.
        let (own, _data) = Journal::create(&output, &output, None).unwrap();
        let before = entries(&place);
        settle_locking(&output, &[], None, Some(&own), |_| Ok(())).unwrap();
        assert_eq!(entries(&place), before);
        drop(own);
        // The list of a render on another computer.
        let _running = with_original(&output, &output, None);
        settle_locking(&output, &[], None, None, |_| Err(fs::TryLockError::Error(io::ErrorKind::PermissionDenied.into()))).unwrap();
    }

    #[test]
    fn a_job_confined_to_numbered_folders_makes_no_file_around_them() {
        let (_dir, out, _) = folder();
        let output = out.join("shot_[##]").join("a.png").to_str().unwrap().to_owned();
        let shot = out.join("shot_07");
        fs::create_dir(&shot).unwrap();
        let (journal, _data) = Journal::create(&output, shot.join("a.png").to_str().unwrap(), Some(&|folder| folder.ends_with("shot_07"))).unwrap();
        assert!(parent(&journal.data.path).ends_with("shot_07") && parent(&journal.list.path).ends_with("shot_07"));
    }

    #[cfg(unix)]
    #[test]
    fn numbered_folders_can_be_in_one_that_takes_no_new_file() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, out, _) = folder();
        let output = out.join("shot_[##]").join("a.png").to_str().unwrap().to_owned();
        let frame = output.replace("[##]", "07");
        fs::create_dir(parent(Path::new(&frame))).unwrap();
        let mode = |mode| [&out, dir.path()].map(|folder| fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap());
        mode(0o500);
        let result = Journal::create(&output, &frame, None);
        mode(0o700);
        result.map(drop).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn no_recovery_file_is_made_where_the_next_render_could_not_find_it() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, out, _) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        let mode = |mode| fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).unwrap();
        // The folder above takes new files, but cannot be listed.
        mode(0o300);
        killed(with_original(&output, &output, None));
        let result = settle(&output, &[], None);
        mode(0o700);
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_recovery_file_that_cannot_be_read_still_stops_the_next_render() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, out, _) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        let data = killed(with_original(&output, &output, None));
        fs::set_permissions(&data, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(settle(&output, &[], None).unwrap_err().to_string().contains(data.to_str().unwrap()));
    }

    #[test]
    fn a_recovery_file_that_its_render_had_emptied_goes_with_its_list() {
        let (_dir, out, place) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        let clean = entries(&place);
        let data = killed(with_original(&output, &output, None));
        settle(&output, &[], None).unwrap_err();
        OpenOptions::new().write(true).open(data).unwrap().set_len(0).unwrap();
        settle(&output, &[], None).unwrap();
        assert_eq!(entries(&place), clean);
    }

    #[test]
    fn a_recovery_file_that_a_person_made_read_only_still_stops_the_next_render() {
        let (_dir, out, _) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        let data = killed(with_original(&output, &output, None));
        let list = data.with_extension("txt");
        let writable = list.metadata().unwrap().permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        for path in [&data, &list] {
            fs::set_permissions(path, read_only.clone()).unwrap();
        }
        let result = settle(&output, &[], None);
        // (Windows deletes no read-only file with the test's folder)
        for path in [&data, &list] {
            fs::set_permissions(path, writable.clone()).unwrap();
        }
        assert!(result.unwrap_err().to_string().contains("offset 0, length 7"));
    }

    #[cfg(unix)]
    #[test]
    fn what_a_render_leaves_in_a_folder_that_moved_stops_no_other_render() {
        let (dir, out, _) = folder();
        let moved = dir.path().join("moved");
        fs::write(out.join("a.mov"), b"earlier").unwrap();
        // The files are beside the output, and move along.
        let inside: AllowsWrite<'_> = &|folder| folder.ends_with("out") || folder.ends_with("moved");
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        let journal = with_original(&output, &output, Some(inside));
        fs::rename(&out, &moved).unwrap();
        drop(journal);
        let left: Vec<_> = entries(&moved).into_iter().filter(|path| !path.ends_with("a.mov")).collect();
        assert_eq!(left.len(), 2);
        assert!(left.iter().all(|path| path.metadata().unwrap().len() == 0));

        let render = |folder: &Path, bytes: &[u8]| {
            let output = folder.join("a.mov");
            settle(output.to_str().unwrap(), &[], Some(inside)).unwrap();
            let mut files = Written::new(output.to_str().unwrap(), Some(inside));
            files.frame(output.to_str().unwrap(), true, bytes).unwrap();
            files.publish(None).unwrap();
            assert_eq!(fs::read(output).unwrap(), bytes);
        };
        render(&moved, b"in the moved folder");
        fs::rename(&moved, &out).unwrap();
        render(&out, b"in the folder it was made in");
    }

    #[test]
    fn no_output_is_written_once_its_recovery_file_or_the_list_is_gone() {
        for list in [false, true] {
            let (_dir, out, place) = folder();
            let output = out.join("a.mov");
            fs::write(&output, b"earlier").unwrap();
            let before = output.metadata().unwrap().modified().unwrap();
            let mut files = Written::new(output.to_str().unwrap(), None);
            let clean = entries(&place);
            files.frame(output.to_str().unwrap(), true, b"new").unwrap();
            let gone = entries(&place).into_iter().find(|path| !clean.contains(path) && path.extension().is_some() == list).unwrap();
            fs::remove_file(gone).unwrap();
            assert!(files.publish(None).is_err());
            assert_eq!(fs::read(&output).unwrap(), b"earlier");
            assert_eq!(output.metadata().unwrap().modified().unwrap(), before, "written and restored");
        }
    }

    #[test]
    fn a_list_that_was_cut_off_counts_as_holding_an_original() {
        let (_dir, out, place) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        let journal = with_original(&output, &output, None);
        let list = OpenOptions::new().write(true).open(&journal.list.path).unwrap();
        let whole = list.metadata().unwrap().len();
        killed(journal);
        let before = entries(&place);
        for len in (head(&output).len() as u64 + 1..=whole).rev() {
            list.set_len(len).unwrap();
            assert!(settle(&output, &[], None).is_err(), "{len} of {whole} bytes");
            assert_eq!(entries(&place), before);
        }
    }

    #[cfg(unix)]
    #[test]
    fn planted_links_are_neither_followed_nor_removed() {
        use std::os::unix::fs::symlink;
        let (dir, out, _) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        let (journal, _) = Journal::create(&output, &output, None).unwrap();
        let data = killed(journal);
        // One link in place of a recovery file, and one in place of a list that holds nothing.
        let theirs = dir.path().join("theirs");
        fs::rename(&data, &theirs).unwrap();
        symlink(&theirs, &data).unwrap();
        let list = dir.path().join("list");
        fs::write(&list, head(&output)).unwrap();
        let planted = dir.path().join(format!("{PREFIX}planted"));
        fs::write(&planted, b"theirs").unwrap();
        symlink(&list, planted.with_extension("txt")).unwrap();
        settle(&output, &[], None).unwrap();
        assert!(fs::symlink_metadata(&data).unwrap().is_symlink());
        assert_eq!([&theirs, &planted, &list].map(|path| path.exists()), [true; 3]);
        assert!(planted.with_extension("txt").exists());
    }
}
