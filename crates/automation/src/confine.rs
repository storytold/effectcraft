//! File access confinement for automation (`effectcraft-cli mcp --automation-read-root DIR
//! --automation-write-root DIR`, as in PhotoCraft): an agent may only read files under a read
//! root (or a write root) and only write under a write root.
//!
//! Every engine command an agent runs ([`crate::Backend::exec`], also each step of an
//! `engine.batch`) is checked before it runs: its file parameters must be absolute paths inside
//! the roots (symbolic links resolved, no `..`), any other absolute path in its parameters too,
//! and on Windows a network path (`\\server\share`, `\\?\UNC\...`, WebDAV's `\\host@SSL\share`), a
//! device path (`\\.\...`) or a verbatim path that isn't a disk (a volume by its `\\?\Volume{…}` name is local) is refused by its name before the
//! file system is asked about it, unless a root is on that same server and share (or the same
//! verbatim prefix): looking it up would contact a host the agent chose. A link whose text leads
//! to one is refused before it is followed,
//! and commands that write to a file they are not given (Save, Increment and Save, rendering the
//! Render Queue, the media a template import extracts beside the template) are checked against
//! where they would write. Queueing a render without naming its output needs a saved project, because the default output of an unsaved one is the home
//! folder. In a headless session the footage and other files a project or an imported file names
//! are read only inside the roots ([`ConfinedFootage`], [`ConfinedServices`]). The desktop app
//! lists folders itself, so over the bridge a command that would take a file outside the read
//! roots from a folder (an import, Replace Footage, a proxy, Reload Footage) is refused, as is
//! turning on the app's own reloading of sequences ([`Confinement::check_discovered`]). That
//! check is of a listing of its own, made just before the command is forwarded: the app lists the
//! folder again when it runs, so a link another process adds or points elsewhere in between is
//! not caught. The same goes for the import after a render (Post-Render Action): a render's output
//! folder is checked for links that lead outside the write roots when the render starts
//! ([`Confinement::check_command`], [`Lookup::RenderOutputs`]), and the app imports from the
//! folder as it is when the render ends. A link in
//! a listed folder is followed only while it stays inside a root or on the way to one. Commands that run
//! code or open other applications (scripts, ScriptUI panels and the events that reach them,
//! Execute File, effect helpers, Reveal in Finder…) are refused while confined, as is granting scripts the file
//! and network access the user withheld.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};

use effectcraft_engine::project::{Footage, ItemId};
use effectcraft_engine::raster::{AuxChannels, Image};
use effectcraft_engine::render::{FloatCurve, FootageSource, RenderRead};
use effectcraft_engine::sequence::{self, SequenceOptions, Source};
use effectcraft_engine::time::Tick;
use effectcraft_engine::{FsServices, Services};
use serde_json::{Value, json};

use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

#[cfg(unix)]
type DirectoryIdentity = same_file::Handle;
#[cfg(windows)]
type DirectoryIdentity = (u64, u64, Option<u64>);

#[cfg(any(unix, windows))]
fn directory_identity(dir: cap_std::fs::Dir) -> std::io::Result<DirectoryIdentity> {
    let file = dir.into_std_file();
    #[cfg(unix)]
    return same_file::Handle::from_file(file);
    #[cfg(windows)]
    effectcraft_engine::windows_file_id(&file)
}

/// Error returned when a bridged command could read footage outside the client's automation roots.
fn needs_headless(id: &str) -> Error {
    Error::BadArgs(format!(
        "`{id}` can make the window read footage outside this client's automation roots. Start a separate session with --headless and omit --bridge. Grant only folders allowed by both the client and desktop agent settings. Headless does not inherit desktop restrictions."
    ))
}

/// The folders an agent may read and write.
#[derive(Clone, Debug)]
pub struct Confinement {
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
    /// Absolute spellings of the read roots as configured, before canonicalization (e.g. a mapped drive).
    configured_read: Vec<PathBuf>,
    /// Absolute spellings of the write roots as configured, before canonicalization.
    configured_write: Vec<PathBuf>,
    /// Every path looked up on the way to the roots as they were given: a link may spell its
    /// target through them, with any of the links above or at a root already followed.
    way: Vec<PathBuf>,
    /// Remember each grant's identity. On Windows the non-share-delete
    /// directory handle is held only while opening a candidate.
    #[cfg(any(unix, windows))]
    directories: Arc<Vec<(PathBuf, DirectoryIdentity)>>,
}

/// Roots and recorded route allowed while preflight-walking a path and its links.
struct LinkScope<'a> {
    roots: &'a [&'a Path],
    configured: &'a [&'a Path],
    way: &'a [PathBuf],
}

/// Where a link in a listed folder leads ([`Confinement::follow`]).
enum Link {
    /// To a file, by a way that is all right to look at.
    File,
    /// Away from the roots: not looked up there.
    Outward,
    /// To no file (a folder, nothing, a loop or what can't be read).
    NoFile,
}

/// Links followed in one path before it counts as a loop.
const MAX_LINKS: usize = 40;

/// Commands that list folders their parameters don't name: of footage the project holds, or of
/// media a timeline names. Only the app can say which (`footage.folderReads`).
const APP_READS: &[&str] = &["file.reloadFootage", "footage.reloadChanged", "footage.check", "file.importTimeline"];

/// Asks the desktop app (a query and its parameters).
type Ask<'a> = dyn FnMut(&str, Value) -> Result<Value> + 'a;

/// Commands that run code, act outside the project or open other applications, besides the
/// commands that run scripts ([`effectcraft_engine::commands::scripts::RUNS_SCRIPTS`]).
const REFUSED: &[&str] = &[
    "file.installScript",
    "file.installScriptUIPanel",
    "file.uninstallScript",
    // Copies a plug-in (and a bundle's ScriptUI panels) from a user-chosen path into the folders
    // the app loads code from: an agent must not plant code that runs on every start, and its
    // sources are checked no better than `file.installScript`'s.
    "effect.plugins.install",
    // A ScriptUI panel's script runs when the panel opens, when an event reaches one of its
    // controls, and when one of its `app.scheduleTask` tasks comes due.
    "window.scriptPanel",
    "window.restoreScriptPanels",
    "script.runTasks",
    "scriptui.click",
    "scriptui.set",
    "scriptui.mouse",
    "scriptui.close",
    // Hands a script the file it waits on, so its code goes on.
    "scriptui.fileDialog",
    "file.executeFile",
    "effect.helpers.scan",
    "effect.helpers.load",
    "file.revealInFinder",
    "layer.openSource",
    "help.revealLogFile",
    // Hands the footage file to the platform's default application.
    "edit.editOriginal",
    "file.autoSave",
    // The Plug-in Library downloads code, installs it to load at start-up and reads `file://` catalogs.
    "library.refresh",
    "library.install",
    "library.update",
    "library.uninstall",
    "library.loadInstalled",
    "library.preview",
    // Watch Folder renders the projects it finds to the outputs they name and writes status
    // files into the watched folder: neither is a path the agent gives, so neither is checked.
    "file.watchFolder",
    "file.watchFolder.poll",
];

/// Most numbered folders `check_render_folder` inspects for one output; more are refused.
const MAX_NUMBERED_FOLDERS: usize = 4096;

/// Commands that read files named by these parameters.
const READS: &[(&str, &[&str])] = &[
    ("file.open", &["path"]),
    ("file.openRecent", &["path"]),
    ("file.import", &["path", "paths"]),
    ("file.importMultiple", &["path", "paths"]),
    ("file.importRecent", &["path"]),
    ("file.importLottie", &["path"]),
    ("file.importAep", &["path"]),
    ("file.importTimeline", &["path"]),
    ("file.replaceFootage", &["path"]),
    ("file.relinkFootage", &["folder"]),
    ("file.setProxy", &["path"]),
    ("anim.applyPreset", &["path"]),
    ("anim.applyRecentPreset", &["path"]),
    ("keys.rpfCameraImport", &["path"]),
    ("essential.importTemplate", &["path"]),
    ("view.importGuides", &["path"]),
    ("shortcuts.import", &["path"]),
    ("effect.plugins.load", &["path", "folder"]),
    ("mediaBrowser.go", &["path"]),
    ("mediaBrowser.addFavorite", &["path"]),
    // #1243: these read the files they are given but were missing, so a relative path went
    // unchecked.
    ("essential.templateInfo", &["path"]),
    ("file.importProject", &["path"]),
    ("footage.relink", &["path"]),
    ("layer.newModel", &["path"]),
    ("mediaBrowser.fileInfo", &["path"]),
    ("mediaBrowser.list", &["path"]),
    ("mediaBrowser.import", &["path", "paths"]),
    ("mediaBrowser.removeFavorite", &["path"]),
    ("face.model.install", &["path"]),
    ("roto.model.install", &["path"]),
    // Looks up what the file at `path` is (writable roots are readable too).
    ("file.checkOutput", &["path"]),
    // Reads the template at `path`; what it writes is in `MIXED_WRITES`.
    ("templates.create", &["path"]),
];

/// Commands that read some parameters (listed in [`READS`]) and write others.
const MIXED_WRITES: &[(&str, &[&str])] = &[("templates.create", &["projectPath", "footageDir"])];

/// Commands that write files named by these parameters.
const WRITES: &[(&str, &[&str])] = &[
    ("camera.exportBlender", &["path"]),
    ("file.save", &["path"]),
    ("file.saveAs", &["path"]),
    ("file.saveCopy", &["path"]),
    ("file.saveCopyAsXml", &["path"]),
    ("file.collectFiles", &["folder"]),
    // This query checks a proposed write destination, so it follows write confinement.
    ("file.checkOutput", &["path"]),
    ("file.exportLottie", &["path"]),
    ("file.exportAep", &["path"]),
    ("comp.saveFrameAs", &["path"]),
    ("comp.saveFrameAsPsd", &["path"]),
    ("comp.saveFrameAsExr", &["path"]),
    ("anim.savePreset", &["path"]),
    ("view.exportGuides", &["path"]),
    ("render.saveCurrentPreview", &["path"]),
    ("render.preRender", &["output"]),
    ("essential.exportTemplate", &["path"]),
    ("shortcuts.export", &["path"]),
    ("renderQueue.add", &["output", "path"]),
    ("file.exportTimeline", &["path"]),
    ("journal.export", &["path"]),
    ("help.exportRepro", &["path"]),
    // `path` / `output` may also be a file-name template, as for render.preRender.
    ("file.createProxy", &["path", "output"]),
];

/// Commands that write where they are not told: the project's file, the Render Queue's outputs.
const IMPLICIT_WRITES: &[&str] = &["file.save", "file.incrementAndSave", "renderQueue.render", "render.preRender"];

/// Commands that queue a render, whose output defaults to the project's folder when not given.
const QUEUES_AN_OUTPUT: &[&str] = &["renderQueue.add", "render.preRender", "file.createProxy"];

/// What must be looked up before an implicitly writing command may run.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    /// The open project's file (`project.summary` → `path`), which the command writes.
    ProjectFile,
    /// The open project's file, which the command reads again (`file.revert`).
    ProjectRead,
    /// Every output of the queued Render Queue items (`renderQueue.list`).
    RenderOutputs,
    /// Whether the open project has a file (`project.summary` → `path`): a render queued without
    /// `output` (Render Queue, Pre-render, Create Proxy) writes beside it, or to the home folder
    /// before the first save.
    QueueDefault,
    /// Where importing the template at this path extracts its media: the `<name> Media` folder
    /// beside it, written to (#2121). Needs no app query: the template is read and the folder
    /// worked out here, because the app's `essential.templateInfo` reply can be the template's
    /// own manifest.
    TemplateMedia(String),
}

impl Confinement {
    /// Roots that must exist (each resolved to its real path). With no write root nothing may be
    /// written; write roots may also be read.
    pub fn new(read: &[PathBuf], write: &[PathBuf]) -> Result<Self> {
        let real = |p: &PathBuf| p.canonicalize().map_err(|e| Error::BadArgs(format!("automation root {}: {e}", p.display())));
        let configured_read: Vec<PathBuf> = read.iter().filter_map(|p| std::path::absolute(p).ok()).collect();
        let configured_write: Vec<PathBuf> = write.iter().filter_map(|p| std::path::absolute(p).ok()).collect();
        let mut way = vec![];
        for root in configured_read.iter().chain(&configured_write) {
            walk(root.clone(), &mut |at| {
                way.push(at.to_path_buf());
                true
            });
        }
        let read = read.iter().map(real).collect::<Result<Vec<_>>>()?;
        let write = write.iter().map(real).collect::<Result<Vec<_>>>()?;
        #[cfg(any(unix, windows))]
        let directories = {
            let mut directories = Vec::new();
            for root in read.iter().chain(&write) {
                // A root that is a file, or a folder this system will not open for
                // listing (some Unix systems require read permission, Windows may refuse
                // it), still grants its ordinary reads and writes. Only picture
                // recovery needs the directory pinned, so it is refused through a grant
                // whose identity could not be pinned, while everything else works.
                let pinned = cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority()).and_then(directory_identity);
                if let Ok(identity) = pinned {
                    directories.push((root.clone(), identity));
                }
            }
            directories
        };
        Ok(Self {
            read,
            write,
            configured_read,
            configured_write,
            way,
            #[cfg(any(unix, windows))]
            directories: Arc::new(directories),
        })
    }

    /// The read roots (resolved); the write roots may be read too.
    pub fn read_roots(&self) -> &[PathBuf] {
        &self.read
    }

    /// The write roots (resolved).
    pub fn write_roots(&self) -> &[PathBuf] {
        &self.write
    }

    /// The check the desktop app runs before each command of an agent's request
    /// (`Session::command_gate`): [`Confinement::check_command`], with its lookups made in the
    /// session the command runs in, as [`crate::Backend::exec`] makes them headless.
    pub fn gate(self) -> effectcraft_engine::CommandGate {
        Arc::new(move |session: &mut effectcraft_engine::Session, id: &str, params: &Value| {
            let empty = Value::Object(Default::default());
            let params = if params.is_null() { &empty } else { params };
            for lookup in self.check_command(id, params).map_err(|e| e.to_string())? {
                let query = match &lookup {
                    Lookup::ProjectFile | Lookup::ProjectRead | Lookup::QueueDefault => "project.summary",
                    Lookup::RenderOutputs => "renderQueue.list",
                    // Checked from the template file itself, not from a reply.
                    Lookup::TemplateMedia(_) => "",
                };
                let found = if query.is_empty() { Value::Null } else { session.execute(query, empty.clone()).map_err(|e| e.to_string())? };
                self.check_lookup(&lookup, &found).map_err(|e| e.to_string())?;
            }
            Ok(())
        })
    }

    /// Follow `link`, an entry of a listed folder, one step at a time and only while the way
    /// stays inside a root or on the way to one, so that a link to a stalled mount elsewhere is
    /// never looked up. [`Self::check`] still decides what may be read.
    fn follow(&self, link: &str) -> Link {
        let link = Path::new(link);
        let roots: Vec<&Path> = self.roots(Access::Read).map(PathBuf::as_path).collect();
        let configured: Vec<&Path> = self.configured_roots(Access::Read).map(PathBuf::as_path).collect();
        let scope = LinkScope { roots: &roots, configured: &configured, way: &self.way };
        if cfg!(windows) && link_leads_to_refused_prefix(link, &scope).is_some() {
            return Link::Outward;
        }
        // The walk starts from the folder as it resolves, however it was spelled.
        let (Some(folder), Some(name)) = (link.parent().and_then(|p| resolve(p, &scope).ok()), link.file_name()) else { return Link::NoFile };
        match walk(folder.join(name), &mut |at| self.on_the_way(at)) {
            Walk::Stopped => Link::Outward,
            // Every step is all right to look at, so the system may follow the link itself: it
            // also knows that a target spelled as a folder (`a.png/`) is no file.
            Walk::Reached if std::fs::metadata(link).is_ok_and(|m| m.is_file()) => Link::File,
            Walk::Reached | Walk::Failed => Link::NoFile,
        }
    }

    /// Whether `at` is inside a root, or a folder or link on the way to one.
    fn on_the_way(&self, at: &Path) -> bool {
        let roots: Vec<&Path> = self.roots(Access::Read).map(PathBuf::as_path).collect();
        let configured: Vec<&Path> = self.configured_roots(Access::Read).map(PathBuf::as_path).collect();
        on_the_way_to_roots(at, &LinkScope { roots: &roots, configured: &configured, way: &self.way })
    }

    fn roots(&self, access: Access) -> impl Iterator<Item = &PathBuf> {
        let read = if access == Access::Read { &self.read[..] } else { &[] };
        read.iter().chain(&self.write)
    }

    /// Configured absolute spellings of the roots for `access`, before canonicalization.
    fn configured_roots(&self, access: Access) -> impl Iterator<Item = &PathBuf> {
        let read = if access == Access::Read { &self.configured_read[..] } else { &[] };
        read.iter().chain(&self.configured_write)
    }

    /// `path` resolved, if it is inside the roots for `access`.
    pub fn check(&self, path: &str, access: Access) -> Result<PathBuf> {
        self.check_path(path, access, true)
    }

    /// Like [`Confinement::check`] for a path whose last part is replaced, not followed: a link
    /// there is judged by where it sits, not by where it leads. Its folder is resolved.
    pub fn check_entry(&self, path: &str, access: Access) -> Result<PathBuf> {
        self.check_path(path, access, false)
    }

    /// Resolves `path` (or its parent when `follow_last` is false) and checks it against `access` roots.
    fn check_path(&self, path: &str, access: Access, follow_last: bool) -> Result<PathBuf> {
        let denied = |why: &str| {
            let kind = if access == Access::Read { "read" } else { "write" };
            let roots: Vec<String> = self.roots(access).map(|r| r.display().to_string()).collect();
            let roots = if roots.is_empty() { "none".to_string() } else { roots.join(", ") };
            Error::BadArgs(format!("cannot {kind} `{path}`: {why} (automation {kind} roots: {roots})"))
        };
        let p = Path::new(path);
        // Before the absolute-path rule: `\\server` alone is no absolute path to `std`, yet Windows reads it as a computer.
        let roots: Vec<&Path> = self.roots(access).map(PathBuf::as_path).collect();
        let configured: Vec<&Path> = self.configured_roots(access).map(PathBuf::as_path).collect();
        let scope = LinkScope { roots: &roots, configured: &configured, way: &self.way };
        if let Some(why) = refused_prefix_in_scope(p, &scope) {
            return Err(denied(why));
        }
        // Win32 trims a trailing period or space from a name where it looks one up, but not always from a name in the middle: refused as given.
        if cfg!(windows) && has_trimmed_name(p) {
            return Err(denied("a name Windows trims"));
        }
        if !p.is_absolute() {
            return Err(denied("give an absolute path"));
        }
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(denied("`..` is not allowed"));
        }
        let real = if follow_last {
            resolve(p, &scope).map_err(denied)?
        } else {
            let name = p.file_name().ok_or_else(|| denied("it can't be resolved"))?;
            let parent = p.parent().ok_or_else(|| denied("it can't be resolved"))?;
            resolve(parent, &scope).map_err(denied)?.join(name)
        };
        if self.roots(access).any(|r| real.starts_with(r)) { Ok(real) } else { Err(denied("it is outside the automation roots")) }
    }

    /// A render output's folder holds no symbolic link that leads outside the write roots. An
    /// image sequence is written to numbered names (`out_[#####].png` → `out_00001.png`, and a
    /// sequence output without `#` gets `_00001` too) that the check of its template never
    /// resolved, and each frame file is created through whatever link already sits at its name,
    /// truncating the file it points to. A link that can't be resolved counts as outside: the
    /// render would create its target. When the frame number is in a folder name, the same goes for
    /// each existing numbered folder and the folder it holds the frames in. This is also what
    /// keeps a Post-Render Action (import, Import & Replace Usage, Set Proxy) from taking such a
    /// link into the project: the app finds the rendered file's run in this folder when the
    /// render ends, and a render is refused while the folder holds a link leading outside. The
    /// check is made when the render starts; a link added during the render is not caught.
    fn check_render_folder(&self, output: &str) -> Result<()> {
        let real = self.check(output, Access::Write)?;
        if let Some(dir) = real.parent() {
            self.check_no_outward_links(dir, output)?;
        }
        // The frame number may sit in a folder name (`shots_[##]/f_[#####].png`): the folders the
        // frames go to are the numbered ones that exist, which the template's own parent is not.
        let (before, _, after) = effectcraft_engine::project::render_queue::sequence_parts(output);
        let sep = ['/', '\\'];
        let Some((dir_tail, rest)) = after.split_once(sep) else { return Ok(()) };
        let (parent, prefix) = before.rsplit_once(sep).unwrap_or(("", &before));
        // A parent that doesn't exist has no numbered folders; one that can't be listed might.
        let scan = if parent.is_empty() { Path::new("/") } else { Path::new(parent) };
        let entries = match std::fs::read_dir(scan) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(Error::BadArgs(format!("cannot render to `{output}`: its numbered folders in `{}` can't be checked: {e}", scan.display()))),
        };
        let write_roots: Vec<&Path> = self.roots(Access::Write).map(PathBuf::as_path).collect();
        let configured_write: Vec<&Path> = self.configured_roots(Access::Write).map(PathBuf::as_path).collect();
        let write_scope = LinkScope { roots: &write_roots, configured: &configured_write, way: &self.way };
        let mut seen = 0;
        for e in entries {
            let e =
                e.map_err(|e| Error::BadArgs(format!("cannot render to `{output}`: its numbered folders in `{}` can't be checked: {e}", scan.display())))?;
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(digits) = name.strip_prefix(prefix).and_then(|n| n.strip_suffix(dir_tail)) else { continue };
            if !digits.strip_prefix('-').unwrap_or(digits).bytes().all(|b| b.is_ascii_digit()) || digits.is_empty() {
                continue;
            }
            seen += 1;
            if seen > MAX_NUMBERED_FOLDERS {
                return Err(Error::BadArgs(format!("cannot render to `{output}`: more than {MAX_NUMBERED_FOLDERS} numbered folders already exist to check")));
            }
            // The numbered folder itself may be a link out; `check` resolves every existing part.
            let frame_file = e.path().join(rest);
            let frame_file = frame_file.to_string_lossy();
            self.check(&frame_file, Access::Write)?;
            if let Some(dir) = Path::new(&*frame_file).parent().and_then(|p| resolve(p, &write_scope).ok()) {
                self.check_no_outward_links(&dir, output)?;
            }
        }
        Ok(())
    }

    /// `dir` holds no symbolic link that leads outside the write roots.
    fn check_no_outward_links(&self, dir: &Path, output: &str) -> Result<()> {
        // A folder that does not exist yet holds no link; one that can't be listed might.
        let cannot = |e: std::io::Error| Error::BadArgs(format!("cannot render to `{output}`: its folder `{}` can't be checked for links: {e}", dir.display()));
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(cannot(e)),
        };
        let write_roots: Vec<&Path> = self.write.iter().map(PathBuf::as_path).collect();
        let configured_write: Vec<&Path> = self.configured_write.iter().map(PathBuf::as_path).collect();
        let write_scope = LinkScope { roots: &write_roots, configured: &configured_write, way: &self.way };
        for e in entries {
            let e = e.map_err(cannot)?;
            if !e.file_type().map_err(cannot)?.is_symlink() {
                continue;
            }
            let link = e.path();
            // Judged from its own text first: canonicalizing a link to a network path would open that host.
            let refused = if cfg!(windows) { link_leads_to_refused_prefix(&link, &write_scope) } else { None };
            if refused.is_some() || !link.canonicalize().is_ok_and(|r| self.write.iter().any(|w| r.starts_with(w))) {
                let why = refused.map_or(String::new(), |why| format!(" ({why})"));
                return Err(Error::BadArgs(format!(
                    "cannot render to `{output}`: its folder holds `{}`, a link that leads outside the automation write roots{why}, where a numbered frame could be written",
                    link.display()
                )));
            }
        }
        Ok(())
    }

    /// Check engine command `id` with `params` before it runs. Returns what must still be looked
    /// up and passed to [`Confinement::check_lookup`] for commands that write implicitly.
    pub fn check_command(&self, id: &str, params: &Value) -> Result<Vec<Lookup>> {
        self.check_command_for_target(id, params, false)
    }

    pub(crate) fn check_command_for_target(&self, id: &str, params: &Value, bridge: bool) -> Result<Vec<Lookup>> {
        // The control channel carries explicit arguments, not this client's directory grants.
        // Opening a project starts a desktop footage check. Relink and Replace can also probe
        // companions, and reload reads stored paths. Only the owning session can guard those reads.
        if bridge
            && matches!(
                id,
                "file.open"
                    | "file.openRecent"
                    | "file.revert"
                    | "file.importProject"
                    | "file.importAep"
                    | "footage.check"
                    | "footage.relink"
                    | "file.relinkFootage"
                    | "file.replaceFootage"
                    | "file.reloadFootage"
                    | "footage.reloadChanged"
            )
        {
            return Err(needs_headless(id));
        }
        if REFUSED.contains(&id) || effectcraft_engine::commands::scripts::RUNS_SCRIPTS.contains(&id) {
            return Err(Error::BadArgs(format!("`{id}` is not available while file access is confined (--automation-read-root/--automation-write-root)")));
        }
        // Scripts can't grant themselves the access the user withheld
        // (`effectcraft_engine::prefs::Scripting::same_permissions`), and neither may a confined
        // agent: `prefs.set` saves the settings file, so a script run long after this session
        // would still have it. (`prefs.reset` only puts the defaults back, which grant nothing.)
        if id == "prefs.set" && prefs_keys(params).iter().any(|k| is_scripting_pref(k)) {
            return Err(Error::BadArgs(
                "`prefs.set`: the Scripting settings decide what a script may do, so they can't be changed while file access is confined".into(),
            ));
        }
        // The query reads what `command` would, a timeline included: its params follow that
        // command's rules.
        if id == "footage.folderReads" {
            let command = params.get("command").and_then(Value::as_str).filter(|c| APP_READS.contains(c) || *c == "file.replaceFootage");
            let inner = params.get("params").unwrap_or(&Value::Null);
            return match command {
                Some(command) if matches!(inner, Value::Null | Value::Object(_)) => self.check_command(command, inner),
                _ => Err(Error::BadArgs("`footage.folderReads`: give `command` and its `params` as they are while file access is confined".into())),
            };
        }
        if id == "engine.batch" {
            for step in params.get("steps").and_then(Value::as_array).into_iter().flatten() {
                let Some(inner) = step.get("command").or_else(|| step.get("id")).and_then(Value::as_str) else { continue };
                let inner_params = step.get("params").cloned().unwrap_or(Value::Null);
                // A whole `params` given as a `$N` reference becomes an earlier step's result
                // only as the batch runs, so none of its file paths would have been checked
                // (`essential.templateInfo` returns a manifest naming any file at all).
                if !matches!(inner_params, Value::Null | Value::Object(_)) {
                    return Err(Error::BadArgs(format!("`{inner}` in a batch: `params` must be an object while file access is confined")));
                }
                let named = keys_of(READS, inner).or_else(|| keys_of(WRITES, inner)).unwrap_or(&[]);
                let mixed = keys_of(MIXED_WRITES, inner).unwrap_or(&[]);
                // A step's `$N` reference is resolved only as the batch runs: never for a file.
                if named.iter().chain(mixed).filter_map(|k| inner_params.get(*k)).any(has_reference) {
                    return Err(Error::BadArgs(format!("`{inner}` in a batch: file paths can't be `$N` references while file access is confined")));
                }
                if !self.check_command_for_target(inner, &inner_params, bridge)?.is_empty() {
                    return Err(Error::BadArgs(format!(
                        "`{inner}` writes to its project's or queue's files, or extracts a template's media: run it on its own while file access is confined"
                    )));
                }
            }
            return Ok(vec![]);
        }
        let (named, access) = match (keys_of(WRITES, id), keys_of(READS, id)) {
            (Some(k), _) => (k, Access::Write),
            (None, Some(k)) => (k, Access::Read),
            (None, None) if id.starts_with("renderQueue.") || id == "prefs.set" => (&[][..], Access::Write),
            (None, None) => (&[][..], Access::Read),
        };
        let mut given = false;
        // Whether one of them is a file: not a Render Queue template, whose own output is relative
        // and resolved like one the agent never gave, and not an array, which the commands that
        // take a single output read as nothing at all.
        let mut gave_a_file = false;
        for key in named {
            let Some(v) = params.get(*key).filter(|v| !v.is_null()) else { continue };
            given = true;
            let paths: Vec<&Value> = match v {
                Value::Array(a) => a.iter().collect(),
                v => vec![v],
            };
            for p in paths {
                // A Render Queue output may name a template instead of a file.
                match p.as_str() {
                    Some(s) if matches!(id, "render.preRender" | "file.createProxy") && !looks_like_path(s) => {}
                    Some(s) => {
                        // These commands can delegate to prepare_import, which merges
                        // project files before probing the remaining footage.
                        if bridge
                            && matches!(id, "file.import" | "file.importMultiple" | "file.importRecent" | "mediaBrowser.import" | "layer.newModel")
                            && (effectcraft_engine::commands::is_project_path(s) || effectcraft_engine::commands::is_aep_path(s))
                        {
                            return Err(needs_headless(id));
                        }
                        gave_a_file |= v.is_string();
                        self.check(s, access)?;
                        if id == "file.exportTimeline" {
                            // The engine stages movies beside the supplied name. A document
                            // link can resolve inside a grant while its parent is outside.
                            let folder = Path::new(s).parent().ok_or_else(|| Error::BadArgs("expected a timeline file path".into()))?;
                            self.check(&folder.to_string_lossy(), Access::Write)?;
                        }
                        if QUEUES_AN_OUTPUT.contains(&id) || id.starts_with("renderQueue.") {
                            self.check_render_folder(s)?;
                        }
                    }
                    None => return Err(Error::BadArgs(format!("`{id}`: `{key}` must be a path"))),
                }
            }
        }
        // Parameters of a reading command that it writes to.
        let mixed = keys_of(MIXED_WRITES, id).unwrap_or(&[]);
        for key in mixed {
            if let Some(p) = params.get(*key).filter(|v| !v.is_null()) {
                let p = p.as_str().ok_or_else(|| Error::BadArgs(format!("`{id}`: `{key}` must be a path")))?;
                self.check(p, Access::Write)?;
                // The engine strips trailing separators before it writes, so the path it will use
                // is checked too: on Unix `<root>/..\` has no `..` component until then.
                self.check(p.trim_end_matches(['/', '\\']), Access::Write)?;
            }
        }
        // Any other absolute path the command is given.
        let named: Vec<&str> = named.iter().chain(mixed).copied().collect();
        let mut other = vec![];
        absolute_strings(params, &named, &mut other);
        for s in other {
            self.check(&s, access)?;
        }
        // An entry of a recent list by index is a path the agent didn't give.
        if (id == "file.importRecent" && !gave_a_file) || (matches!(id, "file.openRecent" | "anim.applyRecentPreset") && !given) {
            return Err(Error::BadArgs(format!("`{id}`: give `path` while file access is confined")));
        }
        // The default repro destination is the settings store, not an automation write root.
        // Require a single explicit path so missing, null or array parameters cannot bypass it.
        if id == "help.exportRepro" && params.get("path").and_then(Value::as_str).is_none() {
            return Err(Error::BadArgs("`help.exportRepro`: give `path` inside an automation write root while file access is confined".into()));
        }
        // User templates live in the settings store (`templates.saveAs`, `templates.delete`, a
        // `user/…` id), which no automation root holds, and a template's embedded media is
        // extracted into a folder it names or, left out, one in the settings store.
        if matches!(id, "templates.saveAs" | "templates.delete") {
            return Err(Error::BadArgs(format!(
                "`{id}` keeps templates in the settings folder, outside the automation roots: it is not available while file access is confined"
            )));
        }
        if id == "templates.create"
            && (params.get("path").is_some_and(|p| !p.is_null()) || params.get("id").and_then(Value::as_str).is_some_and(|i| i.starts_with("user/")))
            && params.get("footageDir").and_then(Value::as_str).is_none_or(str::is_empty)
        {
            return Err(Error::BadArgs("`templates.create`: give `footageDir` inside an automation write root while file access is confined".into()));
        }
        let mut lookups = vec![];
        // An output the agent did not name is derived from where the project sits: the Default
        // Output Folder preference when that is set, beside the project file otherwise — and the
        // home folder when the project has never been saved, outside every root (#2479). Only
        // that last case is certainly outside, and reading the preference here would duplicate
        // the engine's precedence, so an unsaved project is told to name its output instead.
        if QUEUES_AN_OUTPUT.contains(&id) && !gave_a_file {
            lookups.push(Lookup::QueueDefault);
        }
        // Save with a `path` writes there, checked above; with anything else (an array, which it
        // ignores) it writes the open project's file.
        // Dry runs also inspect output paths. Apply the same grants as dispatch.
        if (IMPLICIT_WRITES.contains(&id) || id == "renderQueue.preflight") && !(gave_a_file && id == "file.save") {
            lookups.push(if id == "file.save" || id == "file.incrementAndSave" { Lookup::ProjectFile } else { Lookup::RenderOutputs });
        }
        // Revert reads the open project's file again, wherever it is.
        if id == "file.revert" {
            lookups.push(Lookup::ProjectRead);
        }
        // Importing a template extracts its media into a folder beside it, which it is not given
        // (#2121, #1227); the path itself was checked for reading above.
        if id == "essential.importTemplate"
            && let Some(path) = params.get("path").and_then(Value::as_str)
        {
            lookups.push(Lookup::TemplateMedia(path.to_string()));
        }
        Ok(lookups)
    }

    /// For a command bridged to the desktop app, after [`Self::check_command`]: the app lists
    /// folders itself and doesn't know the roots, so every file it would take from one (a picked
    /// folder's files, a sequence's run) is checked here, grouped as the command groups it, and
    /// one outside the read roots refuses the command. What only the app knows is asked of it
    /// (`ask`). Headless, [`ConfinedServices`] leaves such files out. Only a listing made here
    /// is checked: the app lists the folder again when it runs the command, and nothing ties
    /// that second listing to this one, so a link that appears or changes between the two is not
    /// caught.
    pub fn check_discovered(&self, id: &str, params: &Value, ask: &mut Ask) -> Result<()> {
        if id == "engine.batch" {
            for step in params.get("steps").and_then(Value::as_array).into_iter().flatten() {
                let Some(inner) = step.get("command").or_else(|| step.get("id")).and_then(Value::as_str) else { continue };
                // An earlier step can change which files these would read.
                if APP_READS.contains(&inner) {
                    return Err(Error::BadArgs(format!("`{inner}` in a batch: run it on its own while file access is confined")));
                }
                self.check_picked(inner, step.get("params").unwrap_or(&Value::Null), true, ask)?;
            }
            return Ok(());
        }
        if APP_READS.contains(&id) { self.check_reads(id, params, ask) } else { self.check_picked(id, params, false, ask) }
    }

    /// [`Self::check_discovered`] for a command that names the files it takes, or changes a
    /// setting that makes the app take some by itself.
    fn check_picked(&self, id: &str, params: &Value, in_batch: bool, ask: &mut Ask) -> Result<()> {
        if id == "prefs.set" && turns_on_sequence_reload(params) {
            return Err(Error::BadArgs(
                "`prefs.set`: with All Footage the app reloads changed sequences by itself, listing their folders unchecked, so it can't be turned on while file access is confined".into(),
            ));
        }
        let one = params.get("path");
        let many = params.get("paths").or(one);
        // Only a boolean says how it groups: a batch's `$N` reference becomes one later.
        let flag = |k: &str| match params.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(Error::BadArgs(format!("`{id}`: give `{k}` as true or false while file access is confined"))),
        };
        // Each command's options, as the engine makes them.
        let (given, options) = match id {
            "file.import" | "file.importMultiple" => {
                flag("sequence")?;
                flag("alphabetical")?;
                (many, vec![SequenceOptions::for_import(params)])
            }
            "mediaBrowser.import" => (many, vec![SequenceOptions::for_import(&json!({"sequence": flag("sequence")?.unwrap_or(true)}))]),
            "file.importRecent" | "layer.newModel" => (one, vec![SequenceOptions::for_import(&Value::Null)]),
            "file.setProxy" | "mediaBrowser.fileInfo" => (one, vec![SequenceOptions::default()]),
            "file.replaceFootage" => {
                let alphabetical = flag("alphabetical")?;
                let options = match flag("sequence")? {
                    Some(_) => vec![SequenceOptions::from_params(params)],
                    // Without `sequence` it follows the item, which the app knows.
                    None if !in_batch => return self.check_reads(id, params, ask),
                    // In a batch an earlier step can change the item: take it for a sequence, in
                    // either order.
                    None => alphabetical
                        .map_or_else(|| vec![false, true], |a| vec![a])
                        .into_iter()
                        .map(|alphabetical| SequenceOptions { sequence: true, folders: true, alphabetical, preserve_runs: false })
                        .collect(),
                };
                (one, options)
            }
            _ => return Ok(()),
        };
        let Some(given) = given else { return Ok(()) };
        let paths: Vec<String> =
            given.as_array().map_or_else(|| std::slice::from_ref(given), Vec::as_slice).iter().filter_map(Value::as_str).map(str::to_string).collect();
        for opts in options {
            self.check_taken(id, &paths, opts, true)?;
        }
        Ok(())
    }

    /// [`Self::check_discovered`] for the files the app says `id` would find the run of.
    fn check_reads(&self, id: &str, params: &Value, ask: &mut Ask) -> Result<()> {
        let unknown = |why: String| Error::App(format!("`{id}`: can't check which folders the app would read: {why}"));
        let found = ask("footage.folderReads", json!({"command": id, "params": params})).map_err(|e| unknown(e.to_string()))?;
        let reads = found["reads"].as_array().ok_or_else(|| unknown("update the connected app".into()))?;
        let roots: Vec<&Path> = self.roots(Access::Read).map(PathBuf::as_path).collect();
        let configured: Vec<&Path> = self.configured_roots(Access::Read).map(PathBuf::as_path).collect();
        let scope = LinkScope { roots: &roots, configured: &configured, way: &self.way };
        for read in reads {
            let path = read["path"].as_str().ok_or_else(|| unknown("update the connected app".into()))?;
            let sequence = read["sequence"] == true;
            let opts = SequenceOptions { sequence, folders: sequence, alphabetical: read["alphabetical"] == true, preserve_runs: false };
            // Replace Footage takes what its path gives; the others only add what a run brings.
            self.check_taken(id, &[without_dot_dot(path, &scope)], opts, id == "file.replaceFootage")?;
        }
        Ok(())
    }

    /// The files the app would take for `paths` with `opts` are inside the read roots: all of
    /// them (`single` too), or only those of the sequences it makes.
    fn check_taken(&self, id: &str, paths: &[String], opts: SequenceOptions, single: bool) -> Result<()> {
        let listing = Listing { confinement: self, outward: Default::default(), unread: Default::default() };
        let found = sequence::group(&listing, paths, opts);
        if let Some(why) = listing.unread.get() {
            return Err(Error::BadArgs(format!("`{id}`: the files it would take can't be checked: {why}")));
        }
        let outward = listing.outward.lock().unwrap_or_else(PoisonError::into_inner);
        for source in found {
            let files = match source {
                Source::File(f) if single => vec![f],
                Source::File(_) => vec![],
                Source::Sequence { files, .. } => files,
            };
            for f in files {
                if outward.contains(&f) {
                    return Err(Error::BadArgs(format!("`{id}` would take `{f}` from its folder, a link that leads outside the automation roots")));
                }
                self.check(&f, Access::Read).map_err(|e| Error::BadArgs(format!("`{id}` would take this file from its folder: {e}")))?;
            }
        }
        Ok(())
    }

    /// Check what a [`Lookup`] found: `project.summary` or `renderQueue.list`'s result (nothing
    /// for [`Lookup::TemplateMedia`], which reads the template itself).
    pub fn check_lookup(&self, lookup: &Lookup, found: &Value) -> Result<()> {
        match lookup {
            Lookup::ProjectFile => match found.get("path").and_then(Value::as_str) {
                // Increment and Save writes beside it.
                Some(p) => self.check(p, Access::Write).map(drop),
                None => Err(Error::BadArgs("the project has no file yet: give `path` (Save As) inside an automation write root".into())),
            },
            // Without a file there is nothing to read; the command says so itself.
            Lookup::ProjectRead => found.get("path").and_then(Value::as_str).map_or(Ok(()), |p| self.check(p, Access::Read).map(drop)),
            // A saved project's default output sits beside it, and rendering checks it then.
            Lookup::QueueDefault => match found.get("path").and_then(Value::as_str) {
                Some(_) => Ok(()),
                None => Err(Error::BadArgs(
                    "the project has no file yet, so the default output would go to the home folder: give `output` inside an automation write root, or save the project inside one first".into(),
                )),
            },
            Lookup::RenderOutputs => {
                let items = found.get("items").or(Some(found)).and_then(Value::as_array).cloned().unwrap_or_default();
                for it in items.iter().filter(|it| it.get("render").and_then(Value::as_bool) != Some(false)) {
                    let extra = it.get("extraOutputs").and_then(Value::as_array).into_iter().flatten().map(|o| o.get("outputPath"));
                    for p in std::iter::once(it.get("outputPath")).chain(extra).flatten() {
                        if let Some(p) = p.as_str() {
                            self.check(p, Access::Write)?;
                            self.check_render_folder(p)?;
                        }
                    }
                    // Every Log setting writes beside the output when a render fails, even with no
                    // `logPath` shown yet.
                    if let Some(p) = it.get("outputPath").and_then(Value::as_str) {
                        self.check(&effectcraft_engine::project::render_queue::log_path(p), Access::Write)?;
                    }
                }
                Ok(())
            }
            // A template with nothing to extract only needs to be readable. Nothing is taken from
            // `found`: it is the template's own manifest, which any connected app older than
            // `mediaFiles`/`mediaFolder` returns as written, so its author would decide both. The
            // folder and the count come from the template file and the engine's own rules.
            Lookup::TemplateMedia(path) => {
                // Fail closed: a template that can't be read or parsed is not imported.
                let cannot = |why: String| Error::BadArgs(format!("cannot import `{path}`: where its media would be extracted can't be checked: {why}"));
                let read = self.check(path, Access::Read)?;
                let bytes = std::fs::read(&read).map_err(|e| cannot(e.to_string()))?;
                let media = effectcraft_engine::commands::essential::template_media_files(path, &bytes).map_err(cannot)?;
                if media == 0 {
                    return Ok(());
                }
                let folder = effectcraft_engine::commands::essential::template_media_dir(path);
                self.check(&folder.to_string_lossy(), Access::Write).map(drop)
            }
        }
    }
}

/// The session's footage, read only inside the read roots (#2131 F-11, "Indirect reads"). The
/// commands an agent runs are checked by the paths they are given, but a project opened or
/// imported from a read root names its own footage, which is read when it renders: a file
/// outside the roots shows as missing footage instead.
pub struct ConfinedFootage {
    inner: Arc<dyn FootageSource>,
    confinement: Confinement,
}

impl ConfinedFootage {
    pub fn new(inner: Arc<dyn FootageSource>, confinement: Confinement) -> Self {
        Self { inner, confinement }
    }

    /// Whether every file of `f` (its file and each frame of a sequence) is inside the roots.
    /// Checked on every read, not remembered: a symbolic link inside a root can be pointed
    /// elsewhere after it was first read.
    fn inside(&self, f: &Footage) -> bool {
        std::iter::once(&f.path).chain(&f.sequence).filter(|p| !p.is_empty()).all(|p| self.confinement.check(p, Access::Read).is_ok())
    }

    fn access_problem(&self, footage: &Footage) -> Option<String> {
        (!self.inside(footage)).then(|| format!("{} is outside the automation read roots, so it is not read", footage.path))
    }

    /// [`Self::inside`] for a read: a refused one is counted on this thread, so the render
    /// [`recording`](FootageSource::recording) it can't list what it made without the footage.
    fn readable(&self, f: &Footage) -> bool {
        let inside = self.inside(f);
        if !inside {
            let _ = REFUSED_READS.try_with(|n| n.set(n.get().wrapping_add(1)));
        }
        inside
    }
}

thread_local! {
    /// Footage reads refused on this thread (see [`ConfinedFootage::readable`]).
    static REFUSED_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The number of reads this thread has refused for lying outside the allowed roots.
fn refused_reads() -> u64 {
    REFUSED_READS.try_with(std::cell::Cell::get).unwrap_or(0)
}

impl FootageSource for ConfinedFootage {
    /// The frame from the inner source, or `None` when the footage lies outside the allowed roots.
    fn frame(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.readable(footage).then(|| self.inner.frame(item, footage, t)).flatten()
    }
    /// The frame scaled to `width` by `height`, or `None` when the footage lies outside the allowed roots.
    fn frame_at_size(&self, item: ItemId, footage: &Footage, t: Tick, width: u32, height: u32) -> Option<Arc<Image>> {
        self.readable(footage).then(|| self.inner.frame_at_size(item, footage, t, width, height)).flatten()
    }
    /// The frame with an explicit size and float curve, or `None` when the footage lies outside the allowed roots.
    fn frame_with(&self, item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Image>> {
        self.readable(footage).then(|| self.inner.frame_with(item, footage, t, size, float)).flatten()
    }
    /// Some rows of the frame, or `None` when the footage lies outside the allowed roots.
    fn frame_rows(&self, item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve, rows: (i64, i64)) -> Option<Arc<Image>> {
        self.readable(footage).then(|| self.inner.frame_rows(item, footage, t, size, float, rows)).flatten()
    }
    /// Whether the inner source reads only the rows asked for (footage outside the roots: no).
    fn reads_rows(&self, footage: &Footage, t: Tick) -> bool {
        self.readable(footage) && self.inner.reads_rows(footage, t)
    }
    /// The frame as 8-bit levels, or `None` when the footage lies outside the allowed roots.
    fn frame8(
        &self,
        item: ItemId,
        footage: &Footage,
        t: Tick,
        size: Option<(u32, u32)>,
        float: FloatCurve,
    ) -> Option<Arc<effectcraft_engine::render::disk_cache::Frame8>> {
        self.readable(footage).then(|| self.inner.frame8(item, footage, t, size, float)).flatten()
    }
    /// The footage audio from the inner source, or `None` when the footage lies outside the allowed roots.
    fn audio(&self, item: ItemId, footage: &Footage, t: Tick, frames: usize, rate: u32) -> Option<Vec<f32>> {
        self.readable(footage).then(|| self.inner.audio(item, footage, t, frames, rate)).flatten()
    }
    /// The fallible footage audio from the inner source, or `None` when the footage lies outside the allowed roots.
    fn try_audio(&self, item: ItemId, footage: &Footage, t: Tick, frames: usize, rate: u32) -> std::result::Result<Option<Vec<f32>>, String> {
        if !self.readable(footage) {
            return Ok(None);
        }
        self.inner.try_audio(item, footage, t, frames, rate)
    }
    /// The auxiliary channels of the footage frame, or `None` when the footage lies outside the allowed roots.
    fn aux(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<AuxChannels>> {
        self.readable(footage).then(|| self.inner.aux(item, footage, t)).flatten()
    }
    /// The channels `need` reads of the footage frame, or `None` when the footage lies outside the allowed roots.
    fn aux_for(&self, item: ItemId, footage: &Footage, t: Tick, need: &effectcraft_engine::raster::channels3d::AuxNeed) -> Option<Arc<AuxChannels>> {
        self.readable(footage).then(|| self.inner.aux_for(item, footage, t, need)).flatten()
    }
    /// The channel names of the footage frame, or `None` when the footage lies outside the allowed roots.
    fn aux_names(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<AuxChannels>> {
        self.readable(footage).then(|| self.inner.aux_names(item, footage, t)).flatten()
    }
    /// Forwards the auxiliary footage paths to the inner source.
    fn set_aux_footage(&self, paths: &[String]) {
        self.inner.set_aux_footage(paths)
    }
    /// Forwards the localizer settings to the inner source.
    fn set_localizer(&self, config: Option<effectcraft_engine::render::LocalizeConfig>) {
        self.inner.set_localizer(config)
    }
    /// The inner source's localizer state.
    fn localize_status(&self) -> Option<effectcraft_engine::render::LocalizeReport> {
        self.inner.localize_status()
    }
    /// Forwards the disk cache to the inner source.
    fn set_disk_cache(&self, cache: Option<Arc<effectcraft_engine::render::disk_cache::DiskCache>>) {
        self.inner.set_disk_cache(cache)
    }
    /// Forwards what effects read of each auxiliary footage to the inner source.
    fn set_aux_needs(&self, needs: &[(String, effectcraft_engine::raster::channels3d::AuxNeed)]) {
        self.inner.set_aux_needs(needs)
    }
    /// The 3D model for the footage, or `None` when the footage lies outside the allowed roots.
    fn model(&self, item: ItemId, footage: &Footage) -> Option<Arc<effectcraft_model::Model>> {
        self.readable(footage).then(|| self.inner.model(item, footage)).flatten()
    }
    /// The rasterised vector footage at `scale`, or `None` when the footage lies outside the allowed roots.
    fn vector_frame(&self, item: ItemId, footage: &Footage, scale: f64) -> Option<Arc<Image>> {
        self.readable(footage).then(|| self.inner.vector_frame(item, footage, scale)).flatten()
    }
    fn clock_problem(&self, footage: &Footage) -> Option<String> {
        if !self.readable(footage) {
            return Some("Movie outside the automation read roots".into());
        }
        self.inner.clock_problem(footage)
    }
    /// Says why footage outside the roots shows nothing, so the agent can act on it.
    fn problem(&self, footage: &Footage) -> Option<String> {
        self.access_problem(footage).or_else(|| self.inner.problem(footage))
    }
    fn render_problem(&self, footage: &Footage, usage: RenderRead) -> Option<String> {
        self.access_problem(footage).or_else(|| self.inner.render_problem(footage, usage))
    }
    fn set_cache_budget(&self, bytes: usize) {
        self.inner.set_cache_budget(bytes)
    }
    fn purge(&self) {
        self.inner.purge()
    }
    fn forget(&self, path: &str) {
        self.inner.forget(path)
    }
    fn set_conform_folder(&self, folder: Option<PathBuf>) {
        self.inner.set_conform_folder(folder)
    }
    /// The inner source's cache budget.
    fn cache_budget(&self) -> Option<usize> {
        self.inner.cache_budget()
    }
    /// Runs `f` under the inner source's cancel flag.
    fn cancellable(&self, cancel: &Arc<AtomicBool>, f: &mut dyn FnMut()) {
        self.inner.cancellable(cancel, f)
    }
    /// Whether the inner source has been called off.
    fn called_off(&self) -> bool {
        self.inner.called_off()
    }
    /// The files read inside the roots, as the inner source notes them. Footage outside reads
    /// nothing, and what is made without it can't be listed by its files: a refused read makes
    /// the list incomplete, so it never outlives the session in a disk cache (another session
    /// with other roots would read the footage).
    fn recording(&self, reads: &effectcraft_engine::render::reads::ReadLog, f: &mut dyn FnMut()) {
        let refused = refused_reads();
        self.inner.recording(reads, f);
        if refused_reads() != refused {
            reads.mark_incomplete();
        }
    }
}

/// The session's file reads, only inside the read roots: what a project or an imported file
/// pulls in by itself (an SVG's or Lottie's images, a timeline's media) is checked like a path
/// the agent gives. Writes are left to the command checks.
pub struct ConfinedServices {
    inner: Arc<dyn Services>,
    confinement: Confinement,
}

impl ConfinedServices {
    pub fn new(inner: Arc<dyn Services>, confinement: Confinement) -> Self {
        Self { inner, confinement }
    }

    /// A picture recovery read must use the directory that granted it.
    /// A replacement at the same path needs a new grant for recovery.
    #[cfg(any(unix, windows))]
    fn recovery_dir<'a>(&self, resolved: &'a Path) -> std::io::Result<(cap_std::fs::Dir, &'a Path)> {
        // Nested grants are independent. A stale ancestor cannot invalidate
        // a directory which is still reachable under its own grant.
        self.confinement
            .directories
            .iter()
            .find_map(|(root, dir)| {
                let relative = resolved.strip_prefix(root).ok()?;
                let current = cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority()).ok()?;
                let now = directory_identity(current.try_clone().ok()?).ok()?;
                (*dir == now).then_some((current, relative))
            })
            .ok_or_else(|| std::io::ErrorKind::PermissionDenied.into())
    }

    fn inside(&self, path: &str) -> bool {
        self.confinement.check(path, Access::Read).is_ok()
    }
}

impl Services for ConfinedServices {
    #[cfg(any(unix, windows))]
    fn open_picture_file(&self, path: &str) -> std::io::Result<std::fs::File> {
        use std::io::ErrorKind;
        // This policy may belong to the project rather than the caller.
        // Refuse the read without exposing its list of granted folders.
        let resolved = self.confinement.check(path, Access::Read).map_err(|_| ErrorKind::PermissionDenied)?;
        let (dir, relative) = self.recovery_dir(&resolved)?;
        let mut options = cap_std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
        }
        let file = dir.open_with(relative, &options)?.into_std();
        if !file.metadata()?.is_file() {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.inner.verify_picture_file(path, &file)?;
        Ok(file)
    }

    #[cfg(any(unix, windows))]
    fn verify_picture_file(&self, path: &str, file: &std::fs::File) -> std::io::Result<()> {
        // Each policy opens through its own directory handle. Only publish a
        // handle to the decoder if all policies granted the same file.
        let granted = self.open_picture_file(path)?;
        if same_file::Handle::from_file(granted)? != same_file::Handle::from_file(file.try_clone()?)? {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.confinement.check(path, Access::Read).map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
        self.inner.read_file(path)
    }
    fn file_fingerprint(&self, path: &str) -> std::io::Result<[u8; 32]> {
        self.confinement.check(path, Access::Read).map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
        self.inner.file_fingerprint(path)
    }
    /// The command was checked before it ran, and the save has followed links since: check the file
    /// it is about to replace. The write replaces the entry `path` names without following it, so
    /// the real folder is what decides where it lands, and writing by that path leaves no link in
    /// it to follow again. That entry itself must be inside the write roots, whatever it is or
    /// leads to: a link outside them that points inside is replaced, so it is refused.
    fn write_project(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        let p = Path::new(path);
        let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { return Err(std::io::ErrorKind::InvalidInput.into()) };
        let real = dir.canonicalize()?.join(name);
        let real = real.to_str().ok_or(std::io::ErrorKind::InvalidInput)?;
        self.confinement.check_entry(real, Access::Write).map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
        self.inner.write_project(real, data)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.inner.write_file(path, data)
    }
    fn allows(&self, path: &str) -> bool {
        self.inside(path) && self.inner.allows(path)
    }
    fn exists(&self, path: &str) -> bool {
        self.inside(path) && self.inner.exists(path)
    }
    fn stamp(&self, path: &str) -> Option<(u64, u128)> {
        // Like read_file, saves and watchers follow the permitted path. Only
        // picture recovery needs the retained directory in open_picture_file.
        if !self.inside(path) {
            return None;
        }
        self.inner.stamp(path)
    }
    fn store_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.inner.store_file(path, data)
    }
    fn list_dir(&self, dir: &str) -> Vec<String> {
        // A link in the folder can point at a file outside the roots, and the entries are opened
        // (probed) without another check: keep what resolves inside the read roots.
        if !self.inside(dir) {
            return vec![];
        }
        let counts = |link: &str| matches!(self.confinement.follow(link), Link::File);
        self.inner.list_dir_with_links(dir, &counts).into_iter().filter(|p| self.inside(p)).collect()
    }
    /// Whether `path` is a directory the read roots allow. The root check runs first, so a refused path is never looked up.
    fn is_dir(&self, path: &str) -> bool {
        self.inside(path) && self.inner.is_dir(path)
    }
    fn full_path(&self, path: &str) -> Option<String> {
        self.inner.full_path(path)
    }
}

/// Whether `prefs.set` may turn on All Footage reloading (a `$N` reference of a batch counts).
fn turns_on_sequence_reload(params: &Value) -> bool {
    let off = |v: &Value| matches!(v.as_str(), Some("off" | "nonSequence"));
    let values = params.get("values").filter(|v| !v.is_null());
    if values.is_some_and(|v| !v.is_object()) {
        return true;
    }
    let one = params.get("key").and_then(Value::as_str).zip(params.get("value"));
    let listed = values.and_then(Value::as_object).into_iter().flatten().map(|(k, v)| (k.as_str(), v));
    one.into_iter().chain(listed).any(|(key, value)| match key.replace('.', "/").as_str() {
        "import/autoReloadFootage" => !off(value),
        // The whole page.
        "import" => value.as_object().is_none_or(|page| page.get("autoReloadFootage").is_some_and(|v| !off(v))),
        key => key.starts_with('$') && !off(value),
    })
}

/// `path` with its folder resolved where it climbs with `..` (a timeline's media may), which
/// [`Confinement::check`] would refuse as spelled.
fn without_dot_dot(path: &str, scope: &LinkScope<'_>) -> String {
    let p = Path::new(path);
    if p.components().any(|c| matches!(c, Component::ParentDir))
        && refused_prefix_in_scope(p, scope).is_none()
        && let (Some(folder), Some(name)) = (p.parent().and_then(|parent| resolve(parent, scope).ok()), p.file_name())
    {
        return folder.join(name).to_string_lossy().into_owned();
    }
    path.to_string()
}

/// The folder listing the desktop app makes, with the links that lead away from the roots listed
/// but not looked up, and a folder that is there but can't be read noted.
struct Listing<'a> {
    confinement: &'a Confinement,
    outward: Mutex<std::collections::HashSet<String>>,
    unread: std::sync::OnceLock<String>,
}

impl Services for Listing<'_> {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        FsServices.read_file(path)
    }
    fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    /// Reports whether `path` is a directory only after refusing disallowed Windows prefixes and links.
    fn is_dir(&self, path: &str) -> bool {
        let roots: Vec<&Path> = self.confinement.roots(Access::Read).map(PathBuf::as_path).collect();
        let configured: Vec<&Path> = self.confinement.configured_roots(Access::Read).map(PathBuf::as_path).collect();
        let scope = LinkScope { roots: &roots, configured: &configured, way: &self.confinement.way };
        let p = Path::new(path);
        if refused_prefix_in_scope(p, &scope).is_some() || (cfg!(windows) && link_leads_to_refused_prefix(p, &scope).is_some()) {
            return false;
        }
        p.is_dir()
    }
    /// Lists `dir` without following links outside the roots, refusing disallowed Windows prefixes before opening it.
    fn list_dir(&self, dir: &str) -> Vec<String> {
        let roots: Vec<&Path> = self.confinement.roots(Access::Read).map(PathBuf::as_path).collect();
        let configured: Vec<&Path> = self.confinement.configured_roots(Access::Read).map(PathBuf::as_path).collect();
        let scope = LinkScope { roots: &roots, configured: &configured, way: &self.confinement.way };
        let dir_path = Path::new(dir);
        if let Some(why) = refused_prefix_in_scope(dir_path, &scope).or_else(|| cfg!(windows).then(|| link_leads_to_refused_prefix(dir_path, &scope)).flatten())
        {
            let _ = self.unread.set(format!("cannot read the folder `{dir}`: {why}"));
            return vec![];
        }
        if let Err(e) = std::fs::read_dir(dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            let _ = self.unread.set(format!("cannot read the folder `{dir}`: {e}"));
        }
        FsServices.list_dir_with_links(dir, &|link| match self.confinement.follow(link) {
            Link::File => true,
            Link::Outward => {
                self.outward.lock().unwrap_or_else(PoisonError::into_inner).insert(link.to_string());
                true
            }
            Link::NoFile => false,
        })
    }
}

/// Where [`walk`] ended.
enum Walk {
    /// At what the path names, every link followed.
    Reached,
    /// Before a path that `look` refused.
    Stopped,
    /// At nothing, at what can't be read, or after [`MAX_LINKS`] links.
    Failed,
}

/// Follow `path` one step at a time, each link as it comes. `look` sees every path before it is
/// looked up (free of links up to its last part), and `false` stops there.
fn walk(mut path: PathBuf, look: &mut dyn FnMut(&Path) -> bool) -> Walk {
    'link: for _ in 0..=MAX_LINKS {
        let mut at = PathBuf::new();
        let mut rest = path.components();
        while let Some(part) = rest.next() {
            match part {
                Component::Prefix(_) | Component::RootDir => {
                    at.push(part);
                    continue;
                }
                Component::CurDir => continue,
                // `at` holds no link, so its parent is the folder above.
                Component::ParentDir => {
                    at.pop();
                    continue;
                }
                Component::Normal(_) => at.push(part),
            }
            if !look(&at) {
                return Walk::Stopped;
            }
            let Ok(meta) = std::fs::symlink_metadata(&at) else { return Walk::Failed };
            if meta.is_symlink() {
                let Ok(target) = std::fs::read_link(&at) else { return Walk::Failed };
                at.pop();
                path = at.join(target).join(rest.as_path());
                continue 'link;
            }
        }
        return Walk::Reached;
    }
    Walk::Failed
}

/// `p` as comparable parts, for [`Confinement::on_the_way`]: Windows' drive or share without
/// case, and its `\\?\` (including lowercase `\\?\unc\`) form as the plain one. Names compare
/// exactly, as [`Confinement::check`] compares them, so that another folder spelled with other
/// case is never looked into.
fn parts(p: &Path) -> Vec<OsString> {
    let mut comps = p.components();
    let mut out = Vec::new();
    while let Some(part) = comps.next() {
        match part {
            Component::RootDir => {}
            Component::Prefix(prefix) => out.push(prefix_part(prefix.kind(), &mut comps, prefix.as_os_str())),
            other => out.push(other.as_os_str().to_os_string()),
        }
    }
    out
}

/// Normalizes a Windows path prefix into a comparable component, folding lowercase `\\?\unc\server\share`
/// into the same `//server/share` spelling used by `Prefix::UNC` and `Prefix::VerbatimUNC`.
fn prefix_part(kind: Prefix<'_>, rest: &mut std::path::Components<'_>, raw: &OsStr) -> OsString {
    match kind {
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => OsString::from(format!("{}:", char::from(d)).to_lowercase()),
        Prefix::UNC(host, share) | Prefix::VerbatimUNC(host, share) => {
            OsString::from(format!("//{}/{}", host.to_string_lossy(), share.to_string_lossy()).to_lowercase())
        }
        Prefix::Verbatim(name) if name.eq_ignore_ascii_case("UNC") => {
            let mut look = rest.clone();
            if matches!(look.clone().next(), Some(Component::RootDir)) {
                look.next();
            }
            if let (Some(Component::Normal(host)), Some(Component::Normal(share))) = (look.next(), look.next()) {
                *rest = look;
                OsString::from(format!("//{}/{}", host.to_string_lossy(), share.to_string_lossy()).to_lowercase())
            } else {
                OsString::from(raw.to_string_lossy().to_lowercase())
            }
        }
        _ => OsString::from(raw.to_string_lossy().to_lowercase()),
    }
}

/// Whether a `prefs.set` key reaches the Scripting page. `Prefs::set` turns the key into a JSON
/// pointer (`key.replace('.', "/")`), so `scripting/allowScriptsWriteFiles` resolves as well as
/// the dotted spelling, and the page on its own replaces every setting on it.
fn is_scripting_pref(key: &str) -> bool {
    key.split(['.', '/']).next().is_some_and(|page| page.eq_ignore_ascii_case("scripting"))
}

/// The settings `prefs.set` is given: `key`, and the keys of `values`.
fn prefs_keys(params: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = params.get("key").and_then(Value::as_str).into_iter().collect();
    if let Some(Value::Object(m)) = params.get("values") {
        keys.extend(m.keys().map(String::as_str));
    }
    keys
}

fn keys_of(table: &[(&str, &'static [&'static str])], id: &str) -> Option<&'static [&'static str]> {
    table.iter().find(|(c, _)| *c == id).map(|(_, k)| *k)
}

fn has_reference(v: &Value) -> bool {
    match v {
        Value::String(s) => s.starts_with('$'),
        Value::Array(a) => a.iter().any(has_reference),
        _ => false,
    }
}

/// A file path rather than a template name: has a separator or an extension.
fn looks_like_path(s: &str) -> bool {
    s.contains(['/', '\\']) || Path::new(s).extension().is_some()
}

/// Strings in `v` (recursively, except under the top-level `skip` keys) that are absolute paths,
/// `~` paths or `file:` URLs.
fn absolute_strings(v: &Value, skip: &[&str], out: &mut Vec<String>) {
    fn walk(v: &Value, out: &mut Vec<String>, depth: usize) {
        if depth > 64 {
            return;
        }
        match v {
            Value::String(s) => {
                let t = s.trim();
                let drive = t.len() > 2 && t.as_bytes().get(1) == Some(&b':') && t.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
                if t.starts_with('/') || t.starts_with('\\') || t.starts_with('~') || drive || t.to_ascii_lowercase().starts_with("file:") {
                    out.push(t.to_string());
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out, depth + 1)),
            Value::Object(o) => o.values().for_each(|x| walk(x, out, depth + 1)),
            _ => {}
        }
    }
    match v {
        Value::Object(o) => o.iter().filter(|(k, _)| !skip.contains(&k.as_str())).for_each(|(_, x)| walk(x, out, 0)),
        v => walk(v, out, 0),
    }
}

/// `p` with symbolic links resolved: its longest existing ancestor's real path plus the rest
/// (which doesn't exist yet, so can't be a link). `Err` says why not: a link whose text leads to a
/// Windows network, device or non-disk verbatim path that none of `roots` stands on is refused
/// before it is followed, and a path that can't be resolved says so.
fn resolve(p: &Path, scope: &LinkScope<'_>) -> std::result::Result<PathBuf, &'static str> {
    const CANT: &str = "it can't be resolved";
    // A link is judged by its own text: canonicalizing one that leads to a network path would
    // contact that host. Only Windows has such prefixes. One walk of the whole path covers every
    // shorter one the loop below tries.
    if cfg!(windows)
        && let Some(why) = link_leads_to_refused_prefix(p, scope)
    {
        return Err(why);
    }
    let mut rest = vec![];
    let mut at = p;
    loop {
        if let Ok(real) = at.canonicalize() {
            return Ok(rest.iter().rev().fold(real, |acc: PathBuf, c| acc.join(c)));
        }
        rest.push(at.file_name().ok_or(CANT)?.to_os_string());
        at = at.parent().ok_or(CANT)?;
    }
}

/// A Windows path prefix that isn't a local disk: opening or even resolving a path that starts
/// with one can reach another computer.
#[derive(Debug)]
enum OffDisk {
    /// `\\server\share` or `\\?\UNC\server\share`; WebDAV's `\\host@SSL\share` is a server name too.
    Unc(OsString, OsString),
    /// `\\.\device`, which no root stands on: a configured one is canonicalized to a disk path.
    Device,
    /// `\\?\` followed by anything but a drive or `UNC`.
    Verbatim(OsString),
}

impl OffDisk {
    /// The prefix of `path` when it isn't a local disk. A drive letter, a path without a prefix
    /// and every path off Windows give `None`.
    fn of(path: &Path) -> Option<Self> {
        let Some(Component::Prefix(prefix)) = path.components().next() else { return Self::unparsed(path) };
        match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => None,
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some(Self::Unc(server.to_os_string(), share.to_os_string())),
            Prefix::DeviceNS(_) => Some(Self::Device),
            // `std` knows only the upper-case marker: `\\?\unc\server\share` is the same share to Windows.
            Prefix::Verbatim(rest) if rest.eq_ignore_ascii_case("UNC") => {
                let mut names = path.components().skip(1).filter_map(|c| match c {
                    Component::Normal(n) => Some(n.to_os_string()),
                    _ => None,
                });
                Some(Self::Unc(names.next().unwrap_or_default(), names.next().unwrap_or_default()))
            }
            // A volume named by its GUID (a folder a volume is mounted in) is on this computer.
            Prefix::Verbatim(rest) if is_volume_name(rest) => None,
            Prefix::Verbatim(rest) => Some(Self::Verbatim(rest.to_os_string())),
        }
    }

    /// A Windows path `std` finds no prefix in, though Windows reads one: two separators that aren't a whole
    /// `\\server\share` (`\\server`, `\\\x`) name a computer, so that is a UNC path with no share; `\??\` is
    /// the NT form of `\\?\` (`\??\UNC\server\share`), so that is a device path.
    fn unparsed(path: &Path) -> Option<Self> {
        let bytes = path.as_os_str().as_encoded_bytes();
        let separator = |b: Option<&u8>| matches!(b, Some(b'\\' | b'/'));
        if !cfg!(windows) {
            None
        } else if separator(bytes.first()) && separator(bytes.get(1)) {
            Some(Self::Unc(OsString::new(), OsString::new()))
        } else if bytes.get(..4).is_some_and(|b| b.eq_ignore_ascii_case(br"\??\")) {
            Some(Self::Device)
        } else {
            None
        }
    }

    /// The refusal for a path with this prefix, which names the prefix.
    fn refusal(&self) -> &'static str {
        match self {
            Self::Unc(..) => "UNC paths are refused unless a root is on the same server and share",
            Self::Device => "device paths are refused",
            Self::Verbatim(_) => "verbatim paths are refused unless a root uses the same prefix",
        }
    }

    /// Whether `other` is the same server and share, or the same verbatim prefix, the ASCII case aside. This
    /// decides only whether that host may be contacted; the roots still decide the folder.
    fn same_as(&self, other: &Self) -> bool {
        let same = |a: &OsString, b: &OsString| a.eq_ignore_ascii_case(b);
        match (self, other) {
            (Self::Unc(server, share), Self::Unc(other_server, other_share)) => same(server, other_server) && same(share, other_share),
            (Self::Verbatim(rest), Self::Verbatim(other)) => same(rest, other),
            _ => false,
        }
    }
}

/// Why `path` must not be looked up: it starts with a Windows network, device or non-disk
/// verbatim prefix and none of `roots` stands on that same server and share or verbatim prefix. A local path gives `None`.
#[cfg(test)]
fn refused_prefix(path: &Path, roots: &[&Path]) -> Option<&'static str> {
    let prefix = OffDisk::of(path)?;
    if roots.iter().filter_map(|root| OffDisk::of(root)).any(|root| root.same_as(&prefix)) { None } else { Some(prefix.refusal()) }
}

/// Like [`refused_prefix`], checking both canonical and configured roots in `scope`.
fn refused_prefix_in_scope(path: &Path, scope: &LinkScope<'_>) -> Option<&'static str> {
    let prefix = OffDisk::of(path)?;
    if scope.roots.iter().chain(scope.configured.iter()).filter_map(|root| OffDisk::of(root)).any(|root| root.same_as(&prefix)) {
        None
    } else {
        Some(prefix.refusal())
    }
}

/// How many links in a row [`link_leads_to_refused_prefix`] follows before it gives up and refuses.
const MAX_LINK_HOPS: usize = 40;

/// How many spellings of a path one walk scans in all, so a hostile set of links can't make it
/// scan without end.
const MAX_SPELLINGS: usize = 1024;

/// The refusal for a link in `path`, taken from the link's own text.
///
/// Folders are inspected from the top down with [`std::fs::symlink_metadata`], which doesn't follow
/// a link, and a link's target is read with [`std::fs::read_link`]. A link to a network path is
/// therefore refused before [`std::fs::canonicalize`] could open that host, also when the link is
/// only an ancestor of the name. A link whose target can't be read, the one after
/// [`MAX_LINK_HOPS`] in a row, or a walk past [`MAX_SPELLINGS`] spellings, is refused rather than
/// opened.
fn link_leads_to_refused_prefix(path: &Path, scope: &LinkScope<'_>) -> Option<&'static str> {
    follow_links(path, scope, &mut std::collections::HashSet::new(), MAX_LINK_HOPS)
}

/// [`link_leads_to_refused_prefix`] for one spelling of the path. `judged` holds every spelling the
/// walk has scanned (so none is scanned twice, nor in a cycle forever) and `hops_left` the links
/// still allowed in this chain, which the other spelling of a target does not use up.
fn follow_links(path: &Path, scope: &LinkScope<'_>, judged: &mut std::collections::HashSet<PathBuf>, hops_left: usize) -> Option<&'static str> {
    // Without a trailing separator, the rest as written: Windows reads `remote\` as a folder to go into, so the probe itself would follow a link
    // named `remote` to wherever it leads instead of seeing a link.
    let normalized = without_trailing_separator(path);
    let path = normalized.as_path();
    if !judged.insert(path.to_path_buf()) {
        return None;
    }
    if judged.len() > MAX_SPELLINGS {
        return Some("too many links");
    }
    // The whole path decides about its prefix: a shorter ancestor can be the bare prefix (`\\?\unc\`), which names no share.
    if let Some(why) = refused_prefix_in_scope(path, scope) {
        return Some(why);
    }
    for prefix in link_walk_ancestors(path) {
        if !on_the_way_to_roots(prefix, scope) {
            return Some("outside the automation roots");
        }
        let meta = match std::fs::symlink_metadata(prefix) {
            Ok(meta) => meta,
            // Nothing is there, so no link is below it; Windows still folds `..` by name.
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                let by_name = lexical(path);
                if by_name.as_os_str() == path.as_os_str() {
                    return None;
                }
                return follow_links(&by_name, scope, judged, hops_left);
            }
            // Anything else (no permission to look): a link below it can't be seen, so don't go on.
            Err(_) => return Some("a folder that can't be looked at"),
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        if hops_left == 0 {
            return Some("too many links");
        }
        let Ok(target) = std::fs::read_link(prefix) else { return Some("a link that leads nowhere") };
        if cfg!(windows) && is_native_name(&target) {
            return Some("device paths are refused");
        }
        if cfg!(windows) && is_drive_relative(&target) {
            return Some("drive-relative link targets are refused");
        }
        // Win32 lookups trim a trailing period or space, the kernel follows a link target as written: the two could name different things.
        if cfg!(windows) && has_trimmed_name(&target) {
            return Some("a link to a name Windows trims");
        }
        // Judged as written: joined onto the link's folder, a bare `\\server` would keep that folder's drive.
        if let Some(why) = refused_prefix_in_scope(&target, scope) {
            return Some(why);
        }
        let joined = match prefix.parent() {
            Some(parent) if !target.is_absolute() && !parent.as_os_str().is_empty() => join_as_written(parent, &target),
            _ => target,
        };
        let next = match path.strip_prefix(prefix) {
            Ok(rest) if !rest.as_os_str().is_empty() => join_as_written(&joined, rest),
            _ => joined,
        };
        if let Some(why) = refused_prefix_in_scope(&next, scope) {
            return Some(why);
        }
        // Windows takes the `..` of a relative target by name, so `missing\..\remote` is `remote`
        // though `missing` isn't there: judge that spelling as well as the one written.
        let by_name = lexical(&next);
        if by_name.as_os_str() != next.as_os_str()
            && let Some(why) = follow_links(&by_name, scope, judged, hops_left - 1)
        {
            return Some(why);
        }
        return follow_links(&next, scope, judged, hops_left - 1);
    }
    None
}

/// Whether `at` is within a canonical or configured root, an ancestor of one, or on a recorded route.
fn on_the_way_to_roots(at: &Path, scope: &LinkScope<'_>) -> bool {
    // Fold `..` by name: callers walk root-to-leaf and follow any earlier symlink first, so preceding parts are real folders.
    let folded = if at.components().any(|c| matches!(c, Component::ParentDir)) { lexical(at) } else { at.to_path_buf() };
    let at = parts(&folded);
    scope.roots.iter().chain(scope.configured).map(|root| parts(root)).any(|root| at.starts_with(&root) || root.starts_with(&at))
        || scope.way.iter().any(|p| parts(p).starts_with(&at))
}

/// Returns ancestors of `path` that are safe lookup targets (skipping empty paths and incomplete UNC prefixes).
fn link_walk_ancestors(path: &Path) -> Vec<&Path> {
    // The full path was checked first; a bare UNC marker or server is not a lookup target.
    let mut ancestors: Vec<_> = path.ancestors().filter(|ancestor| !ancestor.as_os_str().is_empty() && !has_incomplete_unc_prefix(ancestor)).collect();
    ancestors.reverse();
    ancestors
}

/// Whether `path` is an incomplete UNC prefix missing either its server or share name.
fn has_incomplete_unc_prefix(path: &Path) -> bool {
    matches!(OffDisk::of(path), Some(OffDisk::Unc(server, share)) if server.is_empty() || share.is_empty())
}

/// Whether `rest` (the part after `\\?\`) names a volume by its GUID, `Volume{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`: a local volume, such as the one
/// a folder is a mount point of.
fn is_volume_name(rest: &OsStr) -> bool {
    let bytes = rest.as_encoded_bytes();
    bytes.len() == 44
        && bytes.get(..7).is_some_and(|b| b.eq_ignore_ascii_case(b"Volume{"))
        && bytes.ends_with(b"}")
        && bytes[7..43].iter().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { *b == b'-' } else { b.is_ascii_hexdigit() })
}

/// Whether `path` is a name that starts with one separator and no drive (`\Device\Mup\server\share`, `\RPC Control\x`,
/// `\??\UNC\x`, `\work`), as a link may hold one: `std` sees no prefix in it, yet the system reads it in its own object
/// namespace or on the link's drive, and may follow it to wherever it names. Joined onto the link's folder it would look local.
fn is_native_name(path: &Path) -> bool {
    matches!(path.as_os_str().as_encoded_bytes(), [b'\\', rest @ ..] if rest.first() != Some(&b'\\'))
}

/// Whether `path` has a Windows drive prefix without a root (such as `C:remote`), which Windows resolves against that
/// drive's current directory rather than the link's folder.
fn is_drive_relative(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Prefix(_))) && !path.is_absolute()
}

/// `base` and `rest` as one path, each as it was written: `Path::join` onto a verbatim path (`\\?\C:\work`) drops a `..` of `rest`
/// together with the name before it, which would hide that name (a link) from the walk.
fn join_as_written(base: &Path, rest: &Path) -> PathBuf {
    let mut joined = base.as_os_str().to_owned();
    if !matches!(joined.as_encoded_bytes().last(), Some(b'\\' | b'/')) {
        joined.push(std::path::MAIN_SEPARATOR_STR);
    }
    joined.push(rest.as_os_str());
    PathBuf::from(joined)
}

/// `path` without the separator it ends in, when it has a name to end in: `C:\work\remote\` is `C:\work\remote`, but the
/// root `C:\` and a path ending in `..` are kept. Every other component is kept as it was written, `..` included.
fn without_trailing_separator(path: &Path) -> PathBuf {
    let ends_in_separator = matches!(path.as_os_str().as_encoded_bytes().last(), Some(b'\\' | b'/'));
    match (ends_in_separator, path.parent(), path.file_name()) {
        // `Path::join` onto a `\\?\` path normalizes it, which would drop a `..` and the link named before it.
        (true, Some(parent), Some(name)) if !parent.as_os_str().is_empty() => join_as_written(parent, Path::new(name)),
        (true, Some(_), Some(name)) => PathBuf::from(name),
        _ => path.to_path_buf(),
    }
}

/// Whether any plain name in `path` ends in a period or a space, which Win32 path handling trims before it looks the name up.
fn has_trimmed_name(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::Normal(n) if n.as_encoded_bytes().last().is_some_and(|b| matches!(b, b'.' | b' '))))
}

/// `path` with its `.` and `..` taken by name, never above its root.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Commands whose parameters are named like files but aren't: property paths
    /// (`path|prop`), project folders, layers to track or target.
    const NOT_FILES: &[&str] = &[
        "camera.createFromSolve",
        "edit.label",
        "edit.pasteReversedKeyframes",
        "effect.editDropdown",
        "essential.addProperty",
        "essential.canAdd",
        "essential.linkProperty",
        "essential.unlinkProperty",
        "keys.paste",
        "keys.set",
        "keys.setEase",
        "keys.setSpatialTangents",
        "paths.nullsFollowPoints",
        "paths.pointsFollowNulls",
        "paths.tracePath",
        "project.move",
        "prop.addKey",
        "prop.convertExpressionToKeyframes",
        "prop.deselect",
        "prop.editGradient",
        "prop.get",
        "prop.pickWhip",
        "prop.reset",
        "prop.select",
        "prop.set",
        "prop.setExpression",
        "prop.toggleAnimation",
        "prop.toggleKey",
        "swatch.link",
        "swatch.unlink",
        "track.new",
        "track.property",
        "track.setTarget",
    ];

    #[cfg(any(unix, windows))]
    #[test]
    fn recovery_uses_a_regular_file_in_a_granted_directory() {
        use std::io::Read;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("shots/clip.ts");
        std::fs::create_dir(tmp.path().join("shots")).unwrap();
        std::fs::write(&path, b"original").unwrap();
        for (read, write) in [(vec![tmp.path().to_owned()], vec![]), (vec![], vec![tmp.path().to_owned()])] {
            let services = ConfinedServices::new(Arc::new(effectcraft_engine::FsServices), Confinement::new(&read, &write).unwrap());
            let mut file = services.open_picture_file(&path.to_string_lossy()).unwrap();
            let mut contents = String::new();
            file.read_to_string(&mut contents).unwrap();
            assert_eq!(contents, "original");
            assert!(services.open_picture_file(&tmp.path().join("shots").to_string_lossy()).is_err());
        }
        let no_roots = ConfinedServices::new(Arc::new(effectcraft_engine::FsServices), Confinement::new(&[], &[]).unwrap());
        assert!(no_roots.open_picture_file(&path.to_string_lossy()).is_err());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn picture_recovery_stops_when_the_granted_directory_is_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("shots");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("clip.ts");
        std::fs::write(&path, b"original").unwrap();
        let grant = Confinement::new(std::slice::from_ref(&root), &[]).unwrap();
        let services = ConfinedServices::new(Arc::new(effectcraft_engine::FsServices), grant);
        let name = path.to_string_lossy();
        assert!(services.stamp(&name).is_some());
        assert!(services.open_picture_file(&name).is_ok());
        std::fs::rename(&root, tmp.path().join("previous")).unwrap();
        std::fs::create_dir(&root).unwrap();
        std::fs::write(&path, b"replacement").unwrap();
        assert!(services.open_picture_file(&name).is_err());
        assert!(services.picture_input(&name).is_err());
        // Ordinary project saves and file watchers still follow the permitted path.
        assert_eq!(services.read_file(&name).unwrap(), b"replacement");
        assert_eq!(services.stamp(&name).unwrap().0, b"replacement".len() as u64);
        assert!(services.stamp(&tmp.path().join("previous/clip.ts").to_string_lossy()).is_none());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn picture_recovery_uses_a_surviving_nested_grant_in_either_order() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("project");
        let shots = parent.join("shots");
        let previous = tmp.path().join("previous");
        std::fs::create_dir_all(&shots).unwrap();
        let clip = shots.join("clip.ts");
        std::fs::write(&clip, b"clip").unwrap();
        let scopes = [[parent.clone(), shots.clone()], [shots.clone(), parent.clone()]]
            .map(|roots| ConfinedServices::new(Arc::new(effectcraft_engine::FsServices), Confinement::new(&roots, &[]).unwrap()));
        // Both grants must survive a move without locking either folder.
        // Only the original nested directory returns to its old path.
        let held = tmp.path().join("held");
        std::fs::rename(&shots, &held).unwrap();
        std::fs::rename(&parent, &previous).unwrap();
        std::fs::create_dir(&parent).unwrap();
        std::fs::rename(&held, &shots).unwrap();
        for scope in scopes {
            assert!(scope.stamp(&clip.to_string_lossy()).is_some());
            assert!(scope.open_picture_file(&clip.to_string_lossy()).is_ok());
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn picture_recovery_requires_both_project_and_request_grants() {
        let tmp = tempfile::tempdir().unwrap();
        let shots = tmp.path().join("shots");
        std::fs::create_dir(&shots).unwrap();
        let inside = shots.join("clip.ts");
        let other = tmp.path().join("other.ts");
        std::fs::write(&inside, b"clip").unwrap();
        std::fs::write(&other, b"other").unwrap();
        let narrow = Confinement::new(&[shots], &[]).unwrap();
        let wide = Confinement::new(&[tmp.path().to_owned()], &[]).unwrap();
        let broad = ConfinedServices::new(Arc::new(effectcraft_engine::FsServices), wide.clone());
        let different = broad.open_picture_file(&other.to_string_lossy()).unwrap();
        assert!(broad.verify_picture_file(&inside.to_string_lossy(), &different).is_err());
        for (project, request) in [(narrow.clone(), wide.clone()), (wide, narrow)] {
            let inner = ConfinedServices::new(Arc::new(effectcraft_engine::FsServices), project);
            let services = ConfinedServices::new(Arc::new(inner), request);
            assert!(services.open_picture_file(&inside.to_string_lossy()).is_ok());
            let denial = services.open_picture_file(&other.to_string_lossy()).unwrap_err();
            assert_eq!(denial.kind(), std::io::ErrorKind::PermissionDenied);
            assert!(!denial.to_string().contains("shots"), "a nested refusal should not list the other policy's folders");
        }
    }

    #[cfg(unix)]
    #[test]
    fn picture_recovery_rejects_a_pipe_without_waiting_for_a_writer() {
        use effectcraft_engine::FsServices;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("clip.ts");
        assert!(std::process::Command::new("mkfifo").arg(&path).status().unwrap().success());
        let grant = Confinement::new(&[tmp.path().to_owned()], &[]).unwrap();
        let confined = ConfinedServices::new(Arc::new(FsServices), grant);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let path = path.to_string_lossy();
            let refused = FsServices.open_picture_file(&path).is_err() && confined.open_picture_file(&path).is_err();
            let _ = tx.send(refused);
        });
        assert!(rx.recv_timeout(std::time::Duration::from_secs(5)).expect("opening a pipe blocked"));
    }

    /// Every engine command with a parameter named like a file is classified, so a new one
    /// can't silently skip confinement (#1243): it reads or writes the files it is given, is
    /// refused, writes where it isn't told (checked by a lookup), sets Render Queue outputs
    /// (checked when the queue renders), or is listed in `NOT_FILES`.
    #[test]
    fn every_command_with_file_parameters_is_classified() {
        const FILE_KEYS: &[&str] =
            &["path", "paths", "folder", "file", "files", "dir", "directory", "output", "outputs", "source", "target", "projectPath", "footageDir"];
        let mut missing = vec![];
        for spec in effectcraft_engine::command_specs() {
            let Some(params) = effectcraft_engine::commands::accepted_params(spec.params) else { continue };
            let id = spec.id;
            let classified = keys_of(READS, id).is_some()
                || keys_of(WRITES, id).is_some()
                || REFUSED.contains(&id)
                || effectcraft_engine::commands::scripts::RUNS_SCRIPTS.contains(&id)
                || IMPLICIT_WRITES.contains(&id)
                || id.starts_with("renderQueue.")
                || id == "render.addOutputModule"
                || NOT_FILES.contains(&id);
            if params.iter().any(|p| FILE_KEYS.contains(&p.as_str())) && !classified {
                missing.push(format!("{id} {}", spec.params));
            }
        }
        assert!(missing.is_empty(), "add these to READS / WRITES / REFUSED or NOT_FILES:\n{}", missing.join("\n"));
        // And every listed command exists.
        for id in READS.iter().chain(WRITES).chain(MIXED_WRITES).map(|(c, _)| *c).chain(NOT_FILES.iter().copied()) {
            assert!(effectcraft_engine::command_specs().iter().any(|s| s.id == id), "{id} is not a command");
        }
    }

    /// Footage outside the roots shows nothing: a render that asked for it can't be listed by its
    /// files (#3184), or a disk cache would keep the empty picture for a session with other
    /// roots. Reads inside the roots record as the inner source tells.
    #[test]
    fn a_refused_footage_read_makes_the_render_unlisted() {
        use effectcraft_engine::render::reads::{FileStamp, ReadFile, ReadLog};
        /// Reads every file, noting it.
        struct Noting;
        impl FootageSource for Noting {
            /// Returns a 1x1 frame and notes the footage path it was asked for.
            fn frame(&self, _: ItemId, f: &Footage, _: Tick) -> Option<Arc<Image>> {
                NOTED.with(|n| n.borrow_mut().push(f.path.clone()));
                Some(Arc::new(Image::new(1, 1)))
            }
            fn render_problem(&self, _: &Footage, usage: RenderRead) -> Option<String> {
                matches!(usage, RenderRead::Continuous { .. }).then(|| "continuous draw failed".to_string())
            }
            /// Runs `f`, then reports every path noted meanwhile to `reads` as a file with a missing stamp.
            fn recording(&self, reads: &ReadLog, f: &mut dyn FnMut()) {
                f();
                for p in NOTED.with(|n| std::mem::take(&mut *n.borrow_mut())) {
                    reads.note(ReadFile::new(p, FileStamp::Missing));
                }
            }
        }
        thread_local! {
            static NOTED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        // (a fresh directory, removed when the test ends, panicking or not)
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let (inside, outside) = (base.join("in"), base.join("elsewhere"));
        for d in [&inside, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        let c = Confinement::new(std::slice::from_ref(&inside), &[]).unwrap();
        let src = ConfinedFootage::new(Arc::new(Noting), c);
        let footage = |d: &std::path::Path| Footage { path: d.join("a.png").to_string_lossy().into_owned(), ..Default::default() };
        assert_eq!(src.render_problem(&footage(&inside), RenderRead::Ordinary), None);
        assert_eq!(
            src.render_problem(&footage(&inside), RenderRead::Continuous { scale: Some(1.0), fallback_failed: false }).as_deref(),
            Some("continuous draw failed")
        );
        for usage in [RenderRead::Ordinary, RenderRead::Continuous { scale: None, fallback_failed: true }, RenderRead::Fallback] {
            assert!(src.render_problem(&footage(&outside), usage).unwrap().contains("outside the automation read roots"));
        }
        let read = |f: &Footage| {
            let log = ReadLog::new();
            let mut got = None;
            src.recording(&log, &mut || got = src.frame(ItemId(1), f, Tick::ZERO));
            (got.is_some(), log.into_files())
        };
        let (shown, files) = read(&footage(&inside));
        assert!(shown && files.is_complete() && files.len() == 1, "inside the roots: {files:?}");
        let (shown, files) = read(&footage(&outside));
        assert!(!shown && !files.is_complete(), "outside the roots: {files:?}");
        // The next render on the thread is not affected.
        assert!(read(&footage(&inside)).1.is_complete());
    }

    /// The link tests need Windows' right to make symbolic links. Without it they fail, so that a run which could not
    /// build the link never counts as a pass; `EFFECTCRAFT_SKIP_LINK_TESTS=1` skips them knowingly.
    #[cfg(windows)]
    fn no_link_fixture(why: &str) {
        assert!(
            std::env::var("EFFECTCRAFT_SKIP_LINK_TESTS").as_deref() == Ok("1"),
            "not tested, {why} (turn on Developer Mode, or set EFFECTCRAFT_SKIP_LINK_TESTS=1)"
        );
        eprintln!("skipped: {why}");
    }

    /// A path with no Windows prefix, a drive letter, and every path off Windows have no off-disk prefix to refuse.
    #[test]
    fn a_local_path_has_no_off_disk_prefix() {
        for p in ["/home/me/a.aep", "a.aep", r"C:\Projects\a.aep", r"\\?\C:\Projects\a.aep"] {
            assert!(OffDisk::of(Path::new(p)).is_none(), "{p}");
            assert_eq!(refused_prefix(Path::new(p), &[]), None, "{p}");
        }
    }

    /// A network, device or non-disk verbatim path is refused by its name before the file system is
    /// asked, so no host the agent names is contacted. The error names the prefix; it is not the
    /// error that opening the path would give. Nothing here touches the network.
    #[cfg(windows)]
    #[test]
    fn a_network_path_is_refused_before_it_is_opened() {
        let dir = std::env::temp_dir().join(format!("ec-network-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = Confinement::new(std::slice::from_ref(&dir), std::slice::from_ref(&dir)).unwrap();
        let paths = [
            (r"\\203.0.113.5\s\x.aep", "UNC"),
            (r"\\?\UNC\203.0.113.5\s\x.aep", "UNC"),
            ("//203.0.113.5/s/x.aep", "UNC"),
            (r"\\host@SSL\share\x.aep", "UNC"),
            (r"\\host@SSL@443\share\x.aep", "UNC"),
            (r"\\203.0.113.5", "UNC"),
            (r"\\\203.0.113.5\s\x.aep", "UNC"),
            ("//203.0.113.5", "UNC"),
            (r"\\.\PhysicalDrive0", "device path"),
            (r"\\?\GLOBALROOT\Device\Mup\203.0.113.5\s\x.aep", "verbatim path"),
            (r"\??\UNC\203.0.113.5\s\x.aep", "device path"),
        ];
        for (p, kind) in paths {
            for access in [Access::Read, Access::Write] {
                let e = c.check(p, access).unwrap_err().to_string();
                assert!(e.contains(kind), "{p}: {e}");
                assert!(!e.contains("can't be resolved") && !e.to_ascii_lowercase().contains("os error"), "{p}: {e}");
            }
        }
        let local = dir.join("a.aep");
        assert!(c.check(&local.to_string_lossy(), Access::Write).is_ok(), "a local path inside is still allowed");
        let verbatim = format!(r"\\?\{}", local.display());
        assert!(c.check(&verbatim, Access::Write).is_ok(), "a verbatim disk path is a local path: {verbatim}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A root on a share lets that server and share through (either spelling, any ASCII case) and nothing else.
    #[cfg(windows)]
    #[test]
    fn a_root_on_a_share_lets_only_that_share_through() {
        assert!(OffDisk::of(Path::new(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\x")).is_none(), "a volume by GUID is local");
        assert!(OffDisk::of(Path::new(r"\\?\Volume{remote}\x")).is_some(), "a name that is not a GUID is not a volume");
        let share = [Path::new(r"\\?\UNC\FileServer\Projects\work")];
        assert_eq!(refused_prefix(Path::new(r"\\fileserver\projects\a.aep"), &share), None);
        assert_eq!(refused_prefix(Path::new(r"\\?\UNC\FILESERVER\PROJECTS\a.aep"), &share), None);
        assert_eq!(refused_prefix(Path::new(r"\\?\unc\FileServer\Projects\a.aep"), &share), None, "the marker in lower case");
        assert_eq!(refused_prefix(Path::new(r"\\?\Unc\FILESERVER\projects\a.aep"), &share), None, "the marker in mixed case");
        assert!(refused_prefix(Path::new(r"\\?\unc\FileServer\secret\a.aep"), &share).is_some(), "another share, marker in lower case");
        assert!(refused_prefix(Path::new(r"\\?\unc\203.0.113.5\Projects\a.aep"), &share).is_some(), "another server, marker in lower case");
        assert!(refused_prefix(Path::new(r"\\fileserver\secret\a.aep"), &share).is_some(), "another share");
        assert!(refused_prefix(Path::new(r"\\203.0.113.5\Projects\a.aep"), &share).is_some(), "another server");
        let work = [Path::new(r"\\?\UNC\work\Projects\w")];
        assert!(refused_prefix(Path::new("\\\\wor\u{212a}\\Projects\\a.aep"), &work).is_some(), "U+212A is not k");
        assert!(refused_prefix(Path::new(r"\\.\PhysicalDrive0"), &share).is_some(), "a share is not a device");
        let device = [Path::new(r"\\.\PhysicalDrive0")];
        assert!(refused_prefix(Path::new(r"\\.\PhysicalDrive0"), &device).is_some(), "a device is refused even when a root names it");
    }

    /// Incomplete verbatim UNC ancestors (`\\?\unc\`, `\\?\unc\server`) are skipped during link walking.
    #[cfg(windows)]
    #[test]
    fn link_walk_skips_incomplete_verbatim_unc_ancestors() {
        let ancestors = link_walk_ancestors(Path::new(r"\\?\unc\server\share\folder\file.aep"));
        assert!(!ancestors.contains(&Path::new(r"\\?\unc\")));
        assert!(!ancestors.contains(&Path::new(r"\\?\unc\server")));
        assert!(ancestors.contains(&Path::new(r"\\?\unc\server\share")));
    }

    /// A link-prefix preflight doesn't inspect a local target outside the granted roots.
    #[test]
    fn link_prefix_preflight_stops_at_a_path_outside_the_roots() {
        let base = std::env::temp_dir().join(format!("ec-preflight-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("granted");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let roots = [root.as_path()];
        let scope = LinkScope { roots: &roots, configured: &roots, way: &[] };
        let res = link_leads_to_refused_prefix(&outside.join("stalled/frame.png"), &scope);
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(res, Some("outside the automation roots"));
    }

    /// Configured root spellings and their ancestors remain usable when canonicalization resolves to another path (e.g. a symlink or mapped drive).
    #[cfg(unix)]
    #[test]
    fn configured_symlink_root_spelling_is_accepted_by_check() {
        let base = std::env::temp_dir().join(format!("ec-configured-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real = base.join("real");
        let alias = base.join("alias");
        let clip = real.join("clip.aep");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(&clip, b"").unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let c = Confinement::new(std::slice::from_ref(&alias), &[]).unwrap();
        let ok = c.check(&alias.join("clip.aep").to_string_lossy(), Access::Read);
        let outside = c.check(&base.join("other/clip.aep").to_string_lossy(), Access::Read);
        let _ = std::fs::remove_dir_all(&base);
        assert!(ok.is_ok(), "{ok:?}");
        assert!(outside.is_err(), "{outside:?}");
    }

    /// A mapped-drive root spelling (`P:\work`) and its drive ancestor (`P:\`) stay on the route when the canonical root is UNC.
    #[cfg(windows)]
    #[test]
    fn mapped_drive_route_is_accepted_when_canonical_root_is_unc() {
        let canonical = [Path::new(r"\\server\share\work")];
        let configured = [Path::new(r"P:\work")];
        let way = [PathBuf::from(r"P:\work")];
        let scope = LinkScope { roots: &canonical, configured: &configured, way: &way };
        assert!(on_the_way_to_roots(Path::new(r"P:\"), &scope));
        assert!(on_the_way_to_roots(Path::new(r"P:\work\clip.aep"), &scope));
        assert!(!on_the_way_to_roots(Path::new(r"P:\other\clip.aep"), &scope));
    }

    /// Lowercase `\\?\unc\server\share` normalizes to the same `parts` and route match as `\\SERVER\SHARE`.
    #[cfg(windows)]
    #[test]
    fn lowercase_verbatim_unc_matches_plain_unc_in_route_comparison() {
        let plain = Path::new(r"\\SERVER\SHARE\work\a.aep");
        let lower_verbatim = Path::new(r"\\?\unc\server\share\work\a.aep");
        assert_eq!(parts(lower_verbatim), parts(plain));
        let roots = [Path::new(r"\\SERVER\SHARE\work")];
        let scope = LinkScope { roots: &roots, configured: &roots, way: &[] };
        assert!(on_the_way_to_roots(Path::new(r"\\?\unc\server\share"), &scope));
        assert!(on_the_way_to_roots(lower_verbatim, &scope));
    }

    /// A configured alias root whose relative symlink target contains `..` stays usable during as-written walking.
    #[cfg(windows)]
    #[test]
    fn configured_root_with_parent_dir_link_target_stays_on_route() {
        let canonical = [Path::new(r"C:\base\real")];
        let configured = [Path::new(r"C:\base\links\alias")];
        let way = [PathBuf::from(r"C:\base\links\alias"), PathBuf::from(r"C:\base\real")];
        let scope = LinkScope { roots: &canonical, configured: &configured, way: &way };
        assert!(on_the_way_to_roots(Path::new(r"C:\base\links\.."), &scope));
        assert!(on_the_way_to_roots(Path::new(r"C:\base\links\..\real\clip.aep"), &scope));
        assert!(!on_the_way_to_roots(Path::new(r"C:\base\links\..\other\clip.aep"), &scope));
    }

    /// A link whose text is a bare `\\server` (no share) is refused as written: joined onto the link's folder
    /// it would read as a local path and pass.
    #[cfg(windows)]
    #[test]
    fn a_link_to_a_bare_server_name_is_refused() {
        let base = std::env::temp_dir().join(format!("ec-network-bare-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let c = Confinement::new(std::slice::from_ref(&base), &[]).unwrap();
        let link = base.join("bare");
        if std::os::windows::fs::symlink_dir(r"\\203.0.113.5", &link).is_err() {
            no_link_fixture("symbolic links can't be made here");
            let _ = std::fs::remove_dir_all(base);
            return;
        }
        let e = c.check(&link.join("x.aep").to_string_lossy(), Access::Read).unwrap_err().to_string();
        assert!(e.contains("UNC"), "{e}");
        assert!(!e.contains("cannot resolve") && !e.to_ascii_lowercase().contains("os error"), "{e}");
        let _ = std::fs::remove_dir_all(base);
    }

    /// Drive-relative targets (`C:remote`) are classified as drive-relative so `follow_links` refuses them before
    /// lookup, whereas absolute (`C:\remote`), rooted (`\rooted`), and plain relative targets are not.
    #[cfg(windows)]
    #[test]
    fn a_drive_relative_link_target_is_refused() {
        assert!(is_drive_relative(Path::new(r"C:remote")));
        assert!(is_drive_relative(Path::new(r"c:dir\file")));
        assert!(!is_drive_relative(Path::new(r"C:\remote")));
        assert!(!is_drive_relative(Path::new(r"relative\dir")));
        assert!(!is_drive_relative(Path::new(r"\rooted")));
    }

    /// A configured UNC root spelling is accepted by prefix checks even when its canonical target is on another share.
    #[cfg(windows)]
    #[test]
    fn configured_unc_root_spelling_is_accepted_by_prefix_check() {
        let canonical = [Path::new(r"\\serverB\shareB\work")];
        let configured = [Path::new(r"\\serverA\shareA\alias")];
        let scope = LinkScope { roots: &canonical, configured: &configured, way: &[] };
        assert_eq!(refused_prefix_in_scope(Path::new(r"\\serverA\shareA\alias\clip.aep"), &scope), None);
        assert_eq!(refused_prefix_in_scope(Path::new(r"\\serverB\shareB\work\clip.aep"), &scope), None);
        assert!(refused_prefix_in_scope(Path::new(r"\\serverC\shareC\x.aep"), &scope).is_some());
        assert!(refused_prefix_in_scope(Path::new(r"\\serverA\other\x.aep"), &scope).is_some());
    }

    /// `Listing::is_dir` refuses a link to a UNC share before probing it while still allowing local folders inside read roots.
    #[cfg(windows)]
    #[test]
    fn listing_is_dir_refuses_unc_link_and_allows_local_folder() {
        let base = std::env::temp_dir().join(format!("ec-listing-is-dir-{}", std::process::id()));
        let local = base.join("local");
        std::fs::create_dir_all(&local).unwrap();
        let clip = local.join("clip.txt");
        std::fs::write(&clip, b"ok").unwrap();
        let link = base.join("remote");
        if std::os::windows::fs::symlink_dir(r"\\203.0.113.5\share", &link).is_err() {
            no_link_fixture("symbolic links can't be made here");
            let _ = std::fs::remove_dir_all(base);
            return;
        }
        let c = Confinement::new(std::slice::from_ref(&base), &[]).unwrap();
        let listing = Listing { confinement: &c, outward: std::sync::Mutex::default(), unread: std::sync::OnceLock::new() };
        assert!(!listing.is_dir(&link.to_string_lossy()));
        assert!(listing.is_dir(&local.to_string_lossy()));
        let listed = listing.list_dir(&local.to_string_lossy());
        assert!(listed.iter().any(|entry| entry.ends_with("clip.txt")), "{listed:?}");
        let _ = std::fs::remove_dir_all(base);
    }

    /// A missing ancestor followed by `..` still judges the folded spelling so a link to a UNC share is refused before lookup.
    #[cfg(windows)]
    #[test]
    fn folded_spelling_is_judged_when_an_ancestor_is_missing() {
        let base = std::env::temp_dir().join(format!("ec-folded-missing-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let link = base.join("remote");
        if std::os::windows::fs::symlink_dir(r"\\203.0.113.5\share", &link).is_err() {
            no_link_fixture("symbolic links can't be made here");
            let _ = std::fs::remove_dir_all(base);
            return;
        }
        let canonical = base.canonicalize().unwrap();
        let roots = [canonical.as_path()];
        let configured = [base.as_path()];
        let way = [base.clone(), canonical.clone()];
        let scope = LinkScope { roots: &roots, configured: &configured, way: &way };
        let path = base.join("missing").join("..").join("remote").join("x.aep");
        let why = link_leads_to_refused_prefix(&path, &scope).unwrap();
        assert!(why.contains("UNC"), "{why}");
        let _ = std::fs::remove_dir_all(base);
    }

    /// Nine links that each go through `sub\..\` to the next are nine links, not a reason to give up: both
    /// spellings of each target are judged once.
    #[cfg(windows)]
    #[test]
    fn a_chain_of_links_with_parent_names_is_followed_in_few_steps() {
        let base = std::env::temp_dir().join(format!("ec-network-chain-{}", std::process::id()));
        let folder = base.clone();
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        let c = Confinement::new(std::slice::from_ref(&base), &[]).unwrap();
        for n in 1..=9 {
            let target = if n == 9 { "sub".to_string() } else { format!(r"sub\..\l{}", n + 1) };
            if std::os::windows::fs::symlink_dir(&target, folder.join(format!("l{n}"))).is_err() {
                no_link_fixture("symbolic links can't be made here");
                let _ = std::fs::remove_dir_all(base);
                return;
            }
        }
        assert!(c.check(&folder.join("l1").join("x.aep").to_string_lossy(), Access::Read).is_ok());
        let _ = std::fs::remove_dir_all(base);
    }

    /// A name that starts with one separator and no drive is a native or rooted name, whichever object directory it
    /// names (`\Device`, `\RPC Control`, `\BaseNamedObjects`, `\??`): a link to it is refused, and it is the same
    /// with the rest of the path after it.
    #[test]
    fn rooted_names_without_a_drive_are_native_names() {
        for p in [r"\Device", r"\Device\Mup\203.0.113.5\s", r"\RPC Control\remote", r"\BaseNamedObjects\x", r"\??\UNC\x\y", r"\GLOBAL??", r"\work", r"\"] {
            assert!(is_native_name(Path::new(p)), "{p}");
        }
        for p in [r"Device", r"work\x", r"C:\x", r"C:\Device", r"\\server\share", r"\\?\C:\x", ""] {
            assert!(!is_native_name(Path::new(p)), "{p}");
        }
    }

    /// A link whose text is a native NT name (`\Device\Mup\server\share`) isn't a local path just because
    /// `std` sees no prefix in it: it is refused as written, before it is joined onto the link's folder.
    #[cfg(windows)]
    #[test]
    fn a_link_to_a_native_device_name_is_refused() {
        let base = std::env::temp_dir().join(format!("ec-network-native-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let c = Confinement::new(std::slice::from_ref(&base), &[]).unwrap();
        let link = base.join("native");
        if std::os::windows::fs::symlink_dir(r"\Device\Mup\203.0.113.5\s", &link).is_err() {
            no_link_fixture("this system can't make that link, or stores its text differently");
            let _ = std::fs::remove_dir_all(base);
            return;
        }
        let preserved_native_target = std::fs::read_link(&link).ok().as_deref() == Some(std::path::Path::new(r"\Device\Mup\203.0.113.5\s"));
        let e = c.check(&link.join("x.aep").to_string_lossy(), Access::Read).unwrap_err().to_string();
        if preserved_native_target {
            assert!(e.contains("device path"), "{e}");
        }
        let _ = std::fs::remove_dir_all(base);
    }

    /// A link whose target ends in a period or a space (`remote.`) is refused as written: Win32 lookups trim
    /// that ending but the kernel follows the text as it is, so the two could name different things.
    #[cfg(windows)]
    #[test]
    fn a_link_to_a_name_windows_trims_is_refused() {
        let base = std::env::temp_dir().join(format!("ec-network-trimmed-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let c = Confinement::new(std::slice::from_ref(&base), &[]).unwrap();
        let link = base.join("trimmed");
        if std::os::windows::fs::symlink_dir(r"remote.", &link).is_err() {
            no_link_fixture("symbolic links can't be made here");
            let _ = std::fs::remove_dir_all(base);
            return;
        }
        let e = c.check(&link.join("x.aep").to_string_lossy(), Access::Read).unwrap_err().to_string();
        assert!(e.contains("name Windows trims"), "{e}");
        assert!(!e.contains("cannot resolve") && !e.to_ascii_lowercase().contains("os error"), "{e}");
        let _ = std::fs::remove_dir_all(base);
    }

    /// Two paths are joined with every component as written, `..` included, even onto a verbatim path.
    #[test]
    fn paths_are_joined_as_written() {
        assert_eq!(join_as_written(Path::new("/a/b"), Path::new("c/../d")), Path::new("/a/b/c/../d"));
        assert_eq!(join_as_written(Path::new("/a/b/"), Path::new("c")), Path::new("/a/b/c"));
        #[cfg(windows)]
        assert_eq!(join_as_written(Path::new(r"\\?\C:\work"), Path::new(r"remote\..\a.docx")).as_os_str(), r"\\?\C:\work\remote\..\a.docx");
    }

    /// A trailing separator is dropped from the last name only: the root, a `..` and the other names stay as written.
    #[test]
    fn a_trailing_separator_is_dropped_from_the_last_name_only() {
        assert_eq!(without_trailing_separator(Path::new("a/b/")), Path::new("a/b"));
        assert_eq!(without_trailing_separator(Path::new("a/b//")), Path::new("a/b"));
        assert_eq!(without_trailing_separator(Path::new("a/b")), Path::new("a/b"));
        assert_eq!(without_trailing_separator(Path::new("a/b/../c/")), Path::new("a/b/../c"));
        assert_eq!(without_trailing_separator(Path::new("a/b/../")), Path::new("a/b/../"));
        #[cfg(windows)]
        {
            assert_eq!(without_trailing_separator(Path::new(r"C:\")), Path::new(r"C:\"));
            assert_eq!(without_trailing_separator(Path::new(r"\\?\C:\work\remote\..\a")), Path::new(r"\\?\C:\work\remote\..\a"));
            assert_eq!(without_trailing_separator(Path::new(r"\\?\C:\work\remote\")), Path::new(r"\\?\C:\work\remote"));
            let kept = without_trailing_separator(Path::new(r"\\?\C:\work\remote\..\safe\"));
            assert_eq!(kept.as_os_str(), r"\\?\C:\work\remote\..\safe", "the parent's `..` stays");
        }
    }

    /// A path that names a link with a trailing separator (`remote\`) is judged as the link: Windows reads that as a
    /// folder to go into, and would follow the link to a network path to find out what it is.
    #[cfg(windows)]
    #[test]
    fn a_link_with_a_trailing_separator_is_judged_as_the_link() {
        let base = std::env::temp_dir().join(format!("ec-network-slashed-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let c = Confinement::new(std::slice::from_ref(&base), &[]).unwrap();
        let link = base.join("slashed");
        if std::os::windows::fs::symlink_dir(r"\\203.0.113.5\s", &link).is_err() {
            no_link_fixture("symbolic links can't be made here");
            let _ = std::fs::remove_dir_all(base);
            return;
        }
        let e = c.check(&format!(r"{}\", link.display()), Access::Read).unwrap_err().to_string();
        assert!(e.contains("UNC"), "{e}");
        assert!(!e.contains("cannot resolve") && !e.to_ascii_lowercase().contains("os error"), "{e}");
        let _ = std::fs::remove_dir_all(base);
    }

    /// A path with a name that ends in a space (`remote \x`) is refused as given: Windows keeps that space in the
    /// middle of a path but trims it when it looks the folder up by itself, so the two could name different things.
    #[cfg(windows)]
    #[test]
    fn a_path_with_a_name_windows_trims_is_refused() {
        let base = std::env::temp_dir().join(format!("ec-network-trimmed-path-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let c = Confinement::new(std::slice::from_ref(&base), &[]).unwrap();
        let e = c.check(&base.join("remote ").join("x.aep").to_string_lossy(), Access::Read).unwrap_err().to_string();
        assert!(e.contains("name Windows trims"), "{e}");
        assert!(!e.contains("cannot resolve") && !e.to_ascii_lowercase().contains("os error"), "{e}");
        let _ = std::fs::remove_dir_all(base);
    }

    /// A link whose relative target goes through a missing folder and back (`missing\..\remote`) is
    /// judged with the `..` taken by name too, as Windows takes it: `remote` is a link to a network path.
    #[cfg(windows)]
    #[test]
    fn a_relative_link_through_a_missing_folder_still_reaches_the_network_check() {
        let base = std::env::temp_dir().join(format!("ec-network-dotdot-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let c = Confinement::new(std::slice::from_ref(&base), &[]).unwrap();
        let (remote, alias) = (base.join("remote"), base.join("alias"));
        if std::os::windows::fs::symlink_dir(r"\\203.0.113.5\s", &remote).is_err() {
            no_link_fixture("symbolic links can't be made here");
            let _ = std::fs::remove_dir_all(base);
            return;
        }
        assert!(std::os::windows::fs::symlink_dir(r"missing\..\remote", &alias).is_ok());
        let e = c.check(&alias.join("x.aep").to_string_lossy(), Access::Read).unwrap_err().to_string();
        assert!(e.contains("UNC"), "{e}");
        assert!(!e.contains("cannot resolve") && !e.to_ascii_lowercase().contains("os error"), "{e}");
        let _ = std::fs::remove_dir_all(base);
    }

    /// A numbered frame that is a link to a network path is refused from the link's text, before
    /// the scan of a render folder canonicalizes it and so opens that host.
    #[cfg(windows)]
    #[test]
    fn a_frame_link_to_a_network_path_is_refused_before_it_is_opened() {
        let dir = std::env::temp_dir().join(format!("ec-render-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = Confinement::new(&[], std::slice::from_ref(&dir)).unwrap();
        if std::os::windows::fs::symlink_file(r"\\203.0.113.5\s\victim.png", dir.join("frames_00001.png")).is_err() {
            no_link_fixture("symbolic links can't be made here");
            let _ = std::fs::remove_dir_all(dir);
            return;
        }
        let e = c.check_no_outward_links(&dir, "frames_[#####].png").unwrap_err().to_string();
        assert!(e.contains("UNC"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A link whose text names a network path, or that has one as a folder on the way, is refused
    /// from that text before the link is followed: following it would contact the host.
    #[cfg(windows)]
    #[test]
    fn a_link_to_a_network_path_is_refused_before_it_is_followed() {
        let dir = std::env::temp_dir().join(format!("ec-network-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = Confinement::new(std::slice::from_ref(&dir), &[]).unwrap();
        let file_link = dir.join("leak.aep");
        if std::os::windows::fs::symlink_file(r"\\203.0.113.5\s\x.aep", &file_link).is_err() {
            no_link_fixture("symbolic links can't be made here");
            let _ = std::fs::remove_dir_all(dir);
            return;
        }
        let folder_link = dir.join("folder-leak");
        assert!(std::os::windows::fs::symlink_dir(r"\\203.0.113.5\s", &folder_link).is_ok());
        for path in [file_link, folder_link.join("x.aep")] {
            let e = c.check(&path.to_string_lossy(), Access::Read).unwrap_err().to_string();
            assert!(e.contains("UNC"), "{}: {e}", path.display());
            assert!(!e.contains("can't be resolved") && !e.to_ascii_lowercase().contains("os error"), "{}: {e}", path.display());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn watch_folder_and_edit_original_are_refused_while_confined() {
        let dir = std::env::temp_dir();
        let c = Confinement::new(std::slice::from_ref(&dir), std::slice::from_ref(&dir)).unwrap();
        for id in ["file.watchFolder", "file.watchFolder.poll", "edit.editOriginal"] {
            let e = c.check_command(id, &serde_json::json!({"folder": dir.to_string_lossy()})).unwrap_err().to_string();
            assert!(e.contains("not available while file access is confined"), "{id}: {e}");
        }
    }

    #[test]
    fn relative_and_outside_paths_of_newly_listed_commands_are_refused() {
        let base = std::env::temp_dir().join(format!("ec-confine-1243-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (read, write, outside) = (base.join("in"), base.join("out"), base.join("elsewhere"));
        for d in [&read, &write, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        let c = Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap();
        let p = |d: &std::path::Path, f: &str| d.join(f).to_string_lossy().into_owned();
        let up = format!("{}/../elsewhere/t.ectemplate", read.display());
        for (id, key) in [
            ("essential.templateInfo", "path"),
            ("file.importProject", "path"),
            ("footage.relink", "path"),
            ("layer.newModel", "path"),
            ("mediaBrowser.fileInfo", "path"),
            ("mediaBrowser.list", "path"),
            ("face.model.install", "path"),
            ("templates.create", "path"),
        ] {
            for bad in ["t.ectemplate".to_string(), "../elsewhere/t.ectemplate".to_string(), up.clone(), p(&outside, "t.ectemplate")] {
                assert!(c.check_command(id, &serde_json::json!({key: bad})).is_err(), "{id} {key}={bad}");
            }
            let mut ok = serde_json::json!({key: p(&read, "t.ectemplate")});
            if id == "templates.create" {
                // Its embedded media is extracted somewhere: a folder in a write root.
                assert!(c.check_command(id, &ok).is_err(), "{id} without a footage folder");
                ok["footageDir"] = serde_json::json!(p(&write, "media"));
            }
            assert!(c.check_command(id, &ok).is_ok(), "{id} in a read root");
        }
        // User templates live in the settings store, which no root holds.
        for (id, params) in [
            ("templates.saveAs", serde_json::json!({"name": "T"})),
            ("templates.delete", serde_json::json!({"id": "user/T.ectemplate"})),
            ("templates.create", serde_json::json!({"id": "user/T.ectemplate"})),
        ] {
            assert!(c.check_command(id, &params).is_err(), "{id}");
        }
        assert!(c.check_command("templates.create", &serde_json::json!({"id": "blank"})).is_ok(), "a built-in template needs no folder");
        // Batched too.
        let steps = serde_json::json!({"steps": [{"command": "essential.templateInfo", "params": {"path": "t.ectemplate"}}]});
        assert!(c.check_command("engine.batch", &steps).is_err());
        // Writes: into a write root only.
        for id in ["file.exportTimeline", "file.checkOutput"] {
            for bad in ["cut.xml".to_string(), p(&read, "cut.xml"), p(&outside, "cut.xml")] {
                assert!(c.check_command(id, &serde_json::json!({"path": bad})).is_err(), "{id} {bad}");
            }
            assert!(c.check_command(id, &serde_json::json!({"path": p(&write, "cut.xml")})).is_ok());
        }
        let create = |project: String| serde_json::json!({"path": p(&read, "t.ectemplate"), "projectPath": project, "footageDir": p(&write, "media")});
        assert!(c.check_command("templates.create", &create(p(&read, "new.ecproj"))).is_err(), "templates.create writes projectPath");
        assert!(c.check_command("templates.create", &create(p(&write, "new.ecproj"))).is_ok());
        // The engine strips trailing separators from `footageDir` before writing: `<root>/..\`
        // is `<root>/..` by then, so it is refused here.
        let mut escaped = create(p(&write, "new.ecproj"));
        escaped["footageDir"] = serde_json::json!(format!("{}/..\\", write.display()));
        assert!(c.check_command("templates.create", &escaped).is_err(), "a trailing backslash does not escape the write root");
        assert!(c.check_command("file.createProxy", &serde_json::json!({"output": "[compName]_proxy"})).is_ok(), "a template name");
        assert!(c.check_command("file.createProxy", &serde_json::json!({"output": p(&outside, "proxy.mov")})).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Installing a plug-in plants code the app runs at every start, so confinement refuses it
    /// even when the file is inside a read root (like `file.installScript`).
    #[test]
    fn installing_plugins_is_refused_while_confined() {
        let base = std::env::temp_dir().join(format!("ec-confine-plugins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let read = base.join("in");
        std::fs::create_dir_all(&read).unwrap();
        let c = Confinement::new(std::slice::from_ref(&read), &[]).unwrap();
        let inside = read.join("a.wasm").to_string_lossy().into_owned();
        for params in [
            serde_json::json!({"path": inside}),
            serde_json::json!({"folder": read.to_string_lossy()}),
            serde_json::json!({"path": "a.wasm"}),
            serde_json::json!({"bundle": true}),
        ] {
            assert!(c.check_command("effect.plugins.install", &params).is_err(), "{params}");
        }
    }

    #[test]
    fn a_batch_step_whose_params_are_a_reference_is_refused() {
        let base = std::env::temp_dir().join(format!("ec-confine-batch-ref-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (read, write) = (base.join("in"), base.join("out"));
        for d in [&read, &write] {
            std::fs::create_dir_all(d).unwrap();
        }
        let c = Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap();
        let info = read.join("t.ectemplate").to_string_lossy().into_owned();
        // Step 2's params are step 1's result, which can name any `path`.
        let steps = serde_json::json!({"steps": [
            {"command": "essential.templateInfo", "params": {"path": info}},
            {"command": "file.saveAs", "params": "$1"},
        ]});
        let e = c.check_command("engine.batch", &steps).unwrap_err().to_string();
        assert!(e.contains("must be an object"), "{e}");
        for params in [serde_json::json!("$1.manifest"), serde_json::json!(["$1"]), serde_json::json!(7)] {
            let steps = serde_json::json!({"steps": [{"command": "file.saveAs", "params": params}]});
            assert!(c.check_command("engine.batch", &steps).is_err(), "{params}");
        }
        // Object params (or none) are checked as before.
        let saved = write.join("p.ecproj").to_string_lossy().into_owned();
        let steps = serde_json::json!({"steps": [{"command": "file.saveAs", "params": {"path": saved}}, {"command": "edit.undo"}]});
        assert!(c.check_command("engine.batch", &steps).is_ok());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn timeline_export_requires_a_writable_media_folder() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let doc = out.join("Cut.xml");
        std::fs::write(&doc, b"previous timeline").unwrap();
        let link = dir.path().join("Cut.xml");
        std::os::unix::fs::symlink(&doc, &link).unwrap();
        let c = Confinement::new(&[], &[out]).unwrap();
        assert!(c.check_command("file.exportTimeline", &serde_json::json!({"path":doc})).is_ok());
        assert!(c.check_command("file.exportTimeline", &serde_json::json!({"path":link})).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_render_folder_with_a_link_out_of_the_write_roots_is_refused() {
        let base = std::env::temp_dir().join(format!("ec-confine-seq-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (read, write, outside) = (base.join("in"), base.join("out"), base.join("elsewhere"));
        for d in [&read, &write, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        let c = Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap();
        let template = write.join("frames_[#####].png").to_string_lossy().into_owned();
        let add = serde_json::json!({"output": template});
        let queue = serde_json::json!({"items": [{"outputPath": template}]});
        assert!(c.check_command("renderQueue.add", &add).is_ok());
        assert!(c.check_lookup(&Lookup::RenderOutputs, &queue).is_ok());
        // A link inside the write root is fine.
        std::os::unix::fs::symlink(write.join("kept.png"), write.join("frames_00002.png")).unwrap();
        std::fs::write(write.join("kept.png"), b"x").unwrap();
        assert!(c.check_lookup(&Lookup::RenderOutputs, &queue).is_ok());
        // Frame 1's name leads outside: rendering would truncate that file.
        std::os::unix::fs::symlink(outside.join("victim"), write.join("frames_00001.png")).unwrap();
        assert!(c.check_command("renderQueue.add", &add).is_err());
        assert!(c.check_command("render.preRender", &add).is_err());
        let checks = c.check_command("renderQueue.preflight", &serde_json::json!({})).unwrap();
        assert!(checks.iter().any(|lookup| c.check_lookup(lookup, &queue).is_err()));
        let e = c.check_lookup(&Lookup::RenderOutputs, &queue).unwrap_err().to_string();
        assert!(e.contains("frames_00001.png"), "{e}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn a_render_folder_that_cannot_be_listed_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("ec-confine-seq-nolist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let write = base.join("out");
        std::fs::create_dir_all(&write).unwrap();
        let template = write.join("frames_[#####].png").to_string_lossy().into_owned();
        let add = serde_json::json!({"output": template});
        // Writable and searchable but not listable: a link in it could not be seen.
        std::fs::set_permissions(&write, std::fs::Permissions::from_mode(0o300)).unwrap();
        let c = Confinement::new(&[], std::slice::from_ref(&write)).unwrap();
        assert!(c.check_command("file.saveAs", &serde_json::json!({"path": write.join("cut.ecproj")})).is_ok());
        // A user who can list it anyway (root) sees no difference to test.
        if std::fs::read_dir(&write).is_err() {
            assert!(c.check_command("renderQueue.add", &add).is_err());
        }
        std::fs::set_permissions(&write, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(c.check_command("renderQueue.add", &add).is_ok());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn an_errors_only_render_log_linked_out_of_the_write_roots_is_refused_without_log_path() {
        let base = std::env::temp_dir().join(format!("ec-confine-log-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (write, outside) = (base.join("out"), base.join("elsewhere"));
        for d in [&write.join("sub"), &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        let c = Confinement::new(&[], std::slice::from_ref(&write)).unwrap();
        // The output is a link to another folder inside the root, so scanning the output's real
        // folder for links does not see the log's name beside the output.
        std::fs::write(write.join("sub/shot.mp4"), b"x").unwrap();
        std::os::unix::fs::symlink(write.join("sub/shot.mp4"), write.join("shot.mp4")).unwrap();
        let output = write.join("shot.mp4").to_string_lossy().into_owned();
        let log = effectcraft_engine::project::render_queue::log_path(&output);
        let item = serde_json::json!({"outputPath": output, "logLabel": "Errors Only"});
        let queue = serde_json::json!({"items": [item]});
        assert!(c.check_lookup(&Lookup::RenderOutputs, &queue).is_ok());
        std::fs::write(outside.join("victim"), b"x").unwrap();
        std::os::unix::fs::symlink(outside.join("victim"), &log).unwrap();
        let with_log = serde_json::json!({"items": [{"outputPath": output, "logLabel": "Errors Only", "logPath": log}]});
        assert!(c.check_lookup(&Lookup::RenderOutputs, &with_log).is_err(), "refused when the item names its log");
        // An Errors Only item that has not failed reports no `logPath`, but a failed render would
        // still write its log there.
        assert!(c.check_lookup(&Lookup::RenderOutputs, &queue).is_err(), "refused when the item names no log");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn numbered_render_folders_with_links_out_of_the_write_roots_are_refused() {
        let base = std::env::temp_dir().join(format!("ec-confine-seq-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (write, outside) = (base.join("out"), base.join("elsewhere"));
        for d in [&write, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        let c = Confinement::new(&[], std::slice::from_ref(&write)).unwrap();
        let template = write.join("shot_[###]/f_[#####].png").to_string_lossy().into_owned();
        let add = serde_json::json!({"output": template});
        assert!(c.check_command("renderQueue.add", &add).is_ok(), "no numbered folder exists yet");
        // A numbered folder inside the roots holding a link out is refused.
        std::fs::create_dir(write.join("shot_001")).unwrap();
        assert!(c.check_command("renderQueue.add", &add).is_ok());
        std::os::unix::fs::symlink(outside.join("victim"), write.join("shot_001/f_00001.png")).unwrap();
        assert!(c.check_command("renderQueue.add", &add).is_err());
        std::fs::remove_file(write.join("shot_001/f_00001.png")).unwrap();
        // A numbered folder that is itself a link out is refused.
        std::os::unix::fs::symlink(&outside, write.join("shot_002")).unwrap();
        assert!(c.check_command("render.preRender", &add).is_err());
        // Unrelated names are left alone.
        std::fs::remove_file(write.join("shot_002")).unwrap();
        std::os::unix::fs::symlink(&outside, write.join("shot_notes")).unwrap();
        assert!(c.check_command("renderQueue.add", &add).is_ok());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A root that is a file has no directory to pin: it still grants its own path, and only
    /// picture recovery through it is refused.
    #[test]
    fn a_root_that_is_a_file_still_starts_and_grants_its_path() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("clip.ts");
        std::fs::write(&path, b"original").unwrap();
        let grant = Confinement::new(std::slice::from_ref(&path), &[]).unwrap();
        assert!(grant.check(&path.to_string_lossy(), Access::Read).is_ok());
        let services = ConfinedServices::new(Arc::new(effectcraft_engine::FsServices), grant);
        assert!(services.open_picture_file(&path.to_string_lossy()).is_err());
    }
}
