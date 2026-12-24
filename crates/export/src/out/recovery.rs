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
    let folder = parent(path);
    let folder = fs::canonicalize(folder).or_else(|_| std::path::absolute(folder)).unwrap_or_else(|_| folder.to_owned());
    folder.join(path.file_name().unwrap_or_default()).display().to_string().replace(char::is_control, "\u{fffd}")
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
    /// Also returns the open recovery file. `output` is the job's, `folder` that of a file it replaces.
    pub fn create(output: &str, folder: &Path, allows_write: Option<AllowsWrite<'_>>) -> io::Result<(Self, File)> {
        let mut result = Err(io::Error::other("no folder for a recovery file"));
        for place in places(folder, allows_write)? {
            result = Self::create_in(&place, output);
            if result.is_ok() {
                break;
            }
        }
        result
    }

    fn create_in(place: &Path, output: &str) -> io::Result<(Self, File)> {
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
        let _ = File::open(place).as_ref().map(sync);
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
        let above = folder.parent().filter(|above| allows_write.is_none_or(|allowed| allowed(above)) && above.metadata().is_ok_and(|m| m.dev() == device));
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
pub(crate) fn settle(output: &str, overflow: &[String], allows_write: Option<AllowsWrite<'_>>) -> io::Result<()> {
    settle_locking(output, overflow, allows_write, File::try_lock_shared)
}

// Shared: two renders that look at the same time must not take each other for the owner.
fn settle_locking(
    output: &str,
    overflow: &[String],
    allows_write: Option<AllowsWrite<'_>>,
    try_lock: impl Fn(&File) -> Result<(), fs::TryLockError>,
) -> io::Result<()> {
    let head = head(output);
    let folders = [parent(Path::new(output))].into_iter().chain(overflow.iter().map(Path::new));
    // (a folder that does not exist yet has nothing to lose)
    for place in folders.filter_map(|folder| places(folder, allows_write).ok()).flatten() {
        for entry in fs::read_dir(&place).into_iter().flatten().flatten() {
            if !entry.file_name().to_str().is_some_and(|name| name.starts_with(PREFIX) && name.ends_with(LIST)) {
                continue;
            }
            let list = entry.path();
            let Some(left) = Leftover::read(&list, &head, &try_lock) else { continue };
            // Never a path that the list gives.
            let path = list.with_extension("");
            let data = own_file(&path);
            // Emptied, it holds nothing: its render was removing it, with every output complete or restored.
            let emptied = data.as_ref().is_some_and(|data| data.metadata().is_ok_and(|meta| meta.len() == 0));
            if !emptied && (left.cut_off || !left.originals.is_empty()) {
                // (a list whose recovery file was taken away is left for whoever took it)
                if let Some(data) = data {
                    return Err(io::Error::other(format!(
                        "an earlier render was interrupted while it replaced files at this output, so this one did not start: {}",
                        how_to_restore(&data, &path, &left.originals)
                    )));
                }
            } else if left.dead {
                // Windows removes no file that is open.
                let here = data.is_some();
                drop(data);
                if !here || fs::remove_file(&path).is_ok() {
                    let _ = fs::remove_file(&list);
                }
            }
        }
    }
    Ok(())
}

/// Opens a file that others may have put there: no link, and on Unix only the user's own.
/// Only to read it, as the person may have protected it.
fn own_file(path: &Path) -> Option<File> {
    open_regular(path, File::options().read(true)).ok().filter(|file| file.metadata().is_ok_and(|meta| ours(&meta)))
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
        let mut file = own_file(list)?;
        let dead = match try_lock(&file) {
            Ok(()) => true,
            Err(fs::TryLockError::WouldBlock) => return None,
            Err(fs::TryLockError::Error(_)) => false,
        };
        let mut text = vec![];
        let read = file.read_to_end(&mut text);
        let text = String::from_utf8_lossy(&text);
        let lines = text.strip_prefix(head)?.split_inclusive('\n');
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

    #[test]
    fn the_render_after_a_killed_one_says_where_the_earlier_file_is() {
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_project::{Comp, ItemKind, Project};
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

        let mut project = Project::default();
        let comp = Comp::new(16, 8, effectcraft_time::FrameRate::FPS_25, effectcraft_time::Tick::from_seconds_f64(0.08));
        let comp = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let export = |skip_existing| {
            let job = crate::Job {
                project: &project,
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: None,
                comp,
                settings: &RenderSettings { skip_existing, ..Default::default() },
                output: &OutputModule::for_format(OutputFormat::PngSequence),
                path: &output,
                sink: None,
                nested_switches: true,
                options: crate::JobOptions { strict_footage: true, ..Default::default() },
            };
            crate::export(&job, &mut |_| true)
        };
        // Also a render that would find every frame there, and write none.
        for skip_existing in [true, false] {
            let error = export(skip_existing).unwrap_err().to_string();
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
        export(false).unwrap();
        assert!(fs::read(&first).unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn a_recovery_file_without_an_original_goes_once_its_render_is_dead() {
        let (dir, out, place) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        let clean = entries(&place);
        let (journal, data) = Journal::create(&output, &out, None).unwrap();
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
        let sibling = dir.path().join("sibling");
        fs::create_dir(&sibling).unwrap();
        settle(sibling.join("a.mov").to_str().unwrap(), &[], None).unwrap();
        fs::remove_dir(sibling).unwrap();
        // Without locks nobody can tell that its render is dead.
        settle_locking(&output, &[], None, |_| Err(fs::TryLockError::Error(io::ErrorKind::Unsupported.into()))).unwrap();
        assert_eq!(entries(&place), before);

        settle(&output, &[], None).unwrap();
        assert_eq!(entries(&place), clean);
    }

    #[test]
    fn the_recovery_file_of_an_overflow_folder_is_looked_for_there() {
        let (dir, out, _) = folder();
        let output = out.join("f_[#].png").to_str().unwrap().to_owned();
        let overflow = dir.path().join("other/overflow");
        fs::create_dir_all(&overflow).unwrap();
        let clean = entries(&place(&overflow));
        killed(Journal::create(&output, &overflow, None).unwrap().0);
        settle(&output, &[overflow.to_str().unwrap().to_owned()], None).unwrap();
        assert_eq!(entries(&place(&overflow)), clean);
    }

    /// A journal with an original of `output` in it, as before an overwrite.
    fn with_original(output: &str, folder: &Path, allows_write: Option<AllowsWrite<'_>>) -> Journal {
        let (mut journal, mut data) = Journal::create(output, folder, allows_write).unwrap();
        data.write_all(b"earlier").unwrap();
        journal.save(&data, output, &(0..7)).unwrap();
        journal
    }

    #[test]
    fn a_recovery_file_that_its_render_had_emptied_goes_with_its_list() {
        let (_dir, out, place) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        let clean = entries(&place);
        let data = killed(with_original(&output, &out, None));
        settle(&output, &[], None).unwrap_err();
        OpenOptions::new().write(true).open(data).unwrap().set_len(0).unwrap();
        settle(&output, &[], None).unwrap();
        assert_eq!(entries(&place), clean);
    }

    #[test]
    fn a_recovery_file_that_a_person_made_read_only_still_stops_the_next_render() {
        let (_dir, out, _) = folder();
        let output = out.join("a.mov").to_str().unwrap().to_owned();
        let data = killed(with_original(&output, &out, None));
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
        let inside: AllowsWrite<'_> = &|_| false;
        let journal = with_original(out.join("a.mov").to_str().unwrap(), &out, Some(inside));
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
        let journal = with_original(&output, &out, None);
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
        let (journal, _) = Journal::create(&output, &out, None).unwrap();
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
