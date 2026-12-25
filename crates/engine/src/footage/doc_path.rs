//! Footage paths stored in a document (the project file, an imported project, the New Project
//! template) reach the file system only through [`resolve`]: a relative path is taken from the
//! document's folder, and only local files, or files on the network share the document itself is
//! on, are followed (see `craft_docpath`). For a project reached through a symbolic link, the
//! document is the file the link leads to ([`document_of`]).
//!
//! Loading a document resolves its footage paths once (`resolve_footage`): followed paths are
//! replaced by the resolved path, and an item with a refused path is marked missing, so the media
//! layer never reads it. The session then remembers which paths came from which document
//! ([`StoredPaths`]); the footage check, the changed-on-disk scan, Reload Footage, Relink, Edit
//! Original and Reveal in Finder follow a path only through it. Paths the user imports or relinks
//! in this session are followed as given.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use craft_docpath::Refused;
use effectcraft_project::{Footage, ItemId, ItemKind, Project};

/// Why a stored path is not followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotFollowed {
    /// The path is not a local file, or is not on the project's own share.
    Refused(Refused),
    /// The path is relative and the project has no folder to take it from.
    NoProjectFolder,
}

impl fmt::Display for NotFollowed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(r) => r.fmt(f),
            Self::NoProjectFolder => f.write_str("the path is relative and the project has not been saved"),
        }
    }
}

impl std::error::Error for NotFollowed {}

/// The document that the relative footage of the project at `path` is taken from: `path` as
/// written, or the file it leads to when it is a symbolic link. That file holds the paths and a
/// save writes them into it (#2873), so they are beside it, not beside the link. Links in the
/// folders on the way to a linked file are resolved too, so a `..` in a link's target starts at
/// the real folder (not on Windows, where the resolved form is a `\\?\` path nobody wrote).
///
/// A link that leads to a path that isn't valid Unicode is an error: the footage paths can't be
/// taken from that folder, and taking them from the link's folder would load footage the project
/// doesn't mean.
pub(crate) fn document_of(path: &str) -> std::io::Result<String> {
    // not a link, or one that can't be followed (reading or saving it reports why)
    document_at(path, crate::config::follow_links(Path::new(path)).ok())
}

/// [`document_of`] for `path` whose links were followed to `target` (`None`: they can't be).
pub(crate) fn document_at(path: &str, target: Option<PathBuf>) -> std::io::Result<String> {
    let target = match target {
        Some(target) if target != Path::new(path) => target,
        _ => return Ok(path.to_string()),
    };
    let real = if cfg!(windows) { None } else { target.canonicalize().ok() };
    real.unwrap_or(target)
        .into_os_string()
        .into_string()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("the symbolic link at {path} points to a path that isn't valid Unicode")))
}

/// The folder `document` is really in, with every link on the way resolved. `None` when it can't be
/// told (no such folder, or no file system: the web app).
pub(crate) fn real_folder(document: &str) -> Option<PathBuf> {
    std::path::absolute(document).ok()?.parent()?.canonicalize().ok()
}

/// `document` as written while its folder still leads to `folder`, where it was when the project was
/// opened or last saved, or the file in `folder` once a link on the way was pointed elsewhere.
/// `None` when that file's path isn't valid Unicode.
pub(crate) fn document_in(document: &str, folder: Option<&Path>) -> Option<String> {
    match folder.filter(|was| real_folder(document).as_deref() != Some(*was)) {
        Some(was) => was.join(Path::new(document).file_name()?).to_str().map(str::to_string),
        None => Some(document.to_string()),
    }
}

/// The file to open for `stored`, a footage path or `file:` URL stored in the project saved at
/// `project` (`None` for a project without a file), or why it is not followed. A relative
/// `project` is taken from the working directory, where it was opened from.
pub fn resolve(stored: &str, project: Option<&str>) -> Result<PathBuf, NotFollowed> {
    let project = project.filter(|p| !p.is_empty()).map(|p| {
        let p = Path::new(p);
        std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
    });
    craft_docpath::resolve_absolute(stored, project.as_deref()).map_err(|why| match why {
        // Resolved, but still relative: it would be taken from the working directory, which the
        // project does not choose. A Windows drive or share path (`C:\x`) stays invalid outside
        // Windows even with a project.
        Refused::Invalid if project.is_none() && craft_docpath::resolve(stored, None).is_ok_and(|p| cfg!(windows) || !is_windows_rooted(&p)) => {
            NotFollowed::NoProjectFolder
        }
        why => NotFollowed::Refused(why),
    })
}

/// Whether `p` is a Windows drive or share path, which a project cannot make absolute outside Windows.
fn is_windows_rooted(p: &Path) -> bool {
    let s = p.to_string_lossy();
    let b = s.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || s.starts_with(r"\\") || s.starts_with("//")
}

/// The paths of `f` (its file and every frame of an image sequence) resolved against the document
/// saved at `document`, or why one of them is not followed.
fn footage_paths(f: &Footage, document: Option<&str>) -> Result<(String, Vec<String>), (String, NotFollowed)> {
    let one = |q: &String| -> Result<String, (String, NotFollowed)> {
        if q.is_empty() {
            return Ok(String::new());
        }
        resolve(q, document).map(|p| p.to_string_lossy().into_owned()).map_err(|why| (q.clone(), why))
    };
    Ok((one(&f.path)?, f.sequence.iter().map(one).collect::<Result<_, _>>()?))
}

fn paths_of(f: &Footage) -> impl Iterator<Item = &String> {
    std::iter::once(&f.path).chain(&f.sequence).filter(|q| !q.is_empty())
}

/// Footage paths that came from a document, with the path of that document (`None`: one without
/// a file). Any other path was chosen in this session and is followed as given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredPaths(Arc<HashMap<String, Option<String>>>);

impl StoredPaths {
    /// Record the footage paths of `p`, loaded from the document at `document`. A path already
    /// recorded keeps the document it came from first.
    pub(crate) fn add(&mut self, p: &Project, document: Option<&str>) {
        self.add_items(p, |_| true, document);
    }

    /// Record the footage paths of the items of `p` that `pick` selects, loaded from the document
    /// at `document` (an imported file: the rest of the project keeps its own origin).
    pub(crate) fn add_items(&mut self, p: &Project, pick: impl Fn(ItemId) -> bool, document: Option<&str>) {
        let map = Arc::make_mut(&mut self.0);
        for item in p.items.values().filter(|i| pick(i.id)) {
            let original = match &item.kind {
                ItemKind::Footage(f) => Some(f),
                _ => None,
            };
            for f in original.into_iter().chain(item.proxy.as_ref().map(|p| &p.footage)) {
                for q in paths_of(f) {
                    map.entry(q.clone()).or_insert_with(|| document.map(str::to_string));
                }
            }
        }
    }

    /// The user chose the files of `f` in this session (import, relink, Replace Footage): follow
    /// them as given from now on.
    pub(crate) fn allow(&mut self, f: &Footage) {
        if paths_of(f).any(|q| self.0.contains_key(q)) {
            let map = Arc::make_mut(&mut self.0);
            for q in paths_of(f) {
                map.remove(q);
            }
        }
    }

    /// The file to open for footage path `path`.
    pub fn follow(&self, path: &str) -> Result<PathBuf, NotFollowed> {
        match self.0.get(path) {
            Some(document) => resolve(path, document.as_deref()),
            None => Ok(PathBuf::from(path)),
        }
    }

    /// Whether the file at footage path `path` exists. A path that is not followed is not looked
    /// for.
    pub(crate) fn exists(&self, services: &dyn crate::Services, path: &str) -> bool {
        !path.is_empty() && self.follow(path).is_ok_and(|p| p.to_str().is_some_and(|p| services.exists(p)))
    }

    /// Whether every file of `f` is followed, or the first that is not and why.
    pub(crate) fn check(&self, f: &Footage) -> Result<(), (String, NotFollowed)> {
        paths_of(f).try_for_each(|q| self.follow(q).map(|_| ()).map_err(|why| (q.clone(), why)))
    }
}

/// Resolve the footage paths stored in `p`, the project saved at `project`: followed paths are
/// replaced by the file they resolve to, and an item with a path that is not followed is marked
/// missing. Returns those items with the refused path and why.
pub(crate) fn resolve_footage(p: &mut Project, project: Option<&str>) -> Vec<(ItemId, String, NotFollowed)> {
    resolve_footage_of(p, |_| true, project)
}

/// [`resolve_footage`] for the items of `p` that `pick` selects (the ones an import added).
pub(crate) fn resolve_footage_of(p: &mut Project, pick: impl Fn(ItemId) -> bool, project: Option<&str>) -> Vec<(ItemId, String, NotFollowed)> {
    let mut refused = vec![];
    for item in p.items.values_mut().filter(|i| pick(i.id)) {
        let original = match &mut item.kind {
            ItemKind::Footage(f) => Some(f),
            _ => None,
        };
        for f in original.into_iter().chain(item.proxy.as_mut().map(|p| &mut p.footage)) {
            match footage_paths(f, project) {
                Ok((path, sequence)) => {
                    f.path = path;
                    f.sequence = sequence;
                }
                Err((path, why)) => {
                    f.missing = true;
                    refused.push((item.id, path, why));
                }
            }
        }
    }
    refused
}

/// The message for footage whose stored path is not followed.
pub(crate) fn refusal(stored: &str, why: NotFollowed) -> String {
    format!("the footage file {stored} is not opened: {why}")
}

impl crate::Session {
    /// The file to open for footage path `stored` in this session's project.
    pub fn stored_path(&self, stored: &str) -> Result<PathBuf, NotFollowed> {
        self.stored_paths.follow(stored)
    }
}

#[cfg(test)]
mod tests;
