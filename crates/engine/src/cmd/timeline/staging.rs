//! Pre-rendered movies remain private until the timeline is ready to publish.

use crate::{EngineError, Session};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(not(target_arch = "wasm32"))]
const FILES_PER_MOVIE: usize = 8;

pub(super) const MAX_MOVIES: usize = 4096;

/// A new browser timeline must not replace an earlier document's movie.
#[cfg(any(target_arch = "wasm32", test))]
pub(super) fn browser_instance_path(path: &str, bytes: &[u8], exists: impl Fn(&str) -> bool) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    // Other tabs can publish into the same store without seeing each other's
    // pending files. Bind the name to the movie, including when clocks agree.
    let stem = path.strip_suffix(".mov").unwrap_or(path);
    let (dir, name) = stem.split_at(stem.rfind('/').map_or(0, |i| i + 1));
    let digest = Sha256::new().chain_update(name).chain_update([0]).chain_update(bytes).finalize();
    let key = format!("{digest:x}");
    // Leave space in the ZIP entry for the digest, collision index and extension.
    let label = &name[..name.floor_char_boundary(210)];
    (0..MAX_MOVIES)
        .map(|i| format!("{dir}{label}_{}_{i}.mov", &key[..32]))
        .find(|candidate| !exists(candidate))
        .ok_or_else(|| format!("cannot find an unused pre-render name for {path}"))
}

#[test]
fn browser_instance_movies_survive_same_stem_exports_in_one_tick() {
    let base = "/Cut_Host_Inner_9.mov";
    let mut files = std::collections::HashMap::from([(base.to_owned(), "legacy")]);
    let first = browser_instance_path(base, b"same movie", |p| files.contains_key(p)).unwrap();
    files.insert(first.clone(), "published");
    let next = browser_instance_path(base, b"same movie", |p| files.contains_key(p)).unwrap();
    files.insert(next, "aborted");
    assert_eq!(files[base], "legacy");
    assert_eq!(files[&first], "published");
    assert!(browser_instance_path(base, b"same movie", |_| true).is_err());
}

#[test]
fn browser_instance_movies_from_two_tabs_cannot_swap_pictures() {
    // Independent tabs see empty local stores even when they share a backing database.
    let base = "/edit/Cut_Host_Inner_9.mov";
    let name = |bytes: &[u8]| browser_instance_path(base, bytes, |_| false).unwrap();
    let first = name(b"opacity 25");
    let second = name(b"opacity 75");
    // Both movies arrive before the first tab finishes writing its timeline.
    let stored = std::collections::HashMap::from([(first.clone(), "25%"), (second, "75%")]);
    assert_eq!(stored[&first], "25%");
    // Truncating a long display name must not drop the layer identity.
    let long = "/edit/".to_owned() + &"映".repeat(100);
    let movie = |id| browser_instance_path(&format!("{long}_{id}.mov"), b"same", |_| false).unwrap();
    assert_ne!(movie(1), movie(2));
    assert!(movie(1).strip_prefix("/edit/").unwrap().len() <= 255);
}

pub(super) struct Movie {
    pub path: String,
    #[cfg(target_arch = "wasm32")]
    pub bytes: Vec<u8>,
    #[cfg(not(target_arch = "wasm32"))]
    directory: std::path::PathBuf,
    #[cfg(not(target_arch = "wasm32"))]
    published: Arc<AtomicBool>,
}

impl Movie {
    pub fn new(path: &str, ctl: &crate::jobs::TaskCtl) -> Result<Self, String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = std::path::Path::new(path);
            let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
            std::fs::create_dir_all(parent).map_err(|e| format!("cannot create pre-render folder {}: {e}", parent.display()))?;
            let prefix = "EffectCraft-Media-";
            let mut directory = tempfile::Builder::new().prefix(prefix).tempdir_in(parent).map_err(|e| format!("cannot stage pre-render: {e}"))?;
            let name = path.file_name().ok_or_else(|| format!("pre-render has no file name: {}", path.display()))?;
            let staged = directory.path().join(name).to_string_lossy().into_owned();
            let folder = directory.path().to_owned();
            let published = Arc::new(AtomicBool::new(false));
            let keep = published.clone();
            // Dropping a session without finishing its jobs gives us no live
            // sources to check. Only the checked callback may remove files.
            directory.disable_cleanup(true);
            ctl.defer_cleanup(move |protected| {
                // Leave unreadable or unexpected contents alone. A movie or
                // sidecar may have been imported after the worker started.
                if !keep.load(Ordering::Acquire)
                    && can_discard(directory.path(), protected)
                    && let Err(error) = directory.close()
                {
                    log::warn!("cannot remove staged timeline movie: {error}");
                }
            });
            Ok(Self { path: staged, directory: folder, published })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = ctl;
            // spawn_task is synchronous on WASM, so session mutations cannot interleave.
            Ok(Self { path: path.to_string(), bytes: Vec::new() })
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn can_discard(dir: &std::path::Path, protected: &crate::output_guard::Protected) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    entries
        .take(FILES_PER_MOVIE + 1)
        .enumerate()
        .all(|(i, e)| i < FILES_PER_MOVIE && e.is_ok_and(|file| file.file_type().is_ok_and(|kind| kind.is_file()) && protected.find(&file.path()).is_none()))
}

pub(super) fn commit(movies: Vec<Movie>, session: &Session, path: &str, bytes: &[u8]) -> crate::Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if movies.len() > MAX_MOVIES {
            return Err(EngineError::Other("too many staged pre-render movies".into()));
        }
        let mut files = Vec::new();
        let mut path_bytes = 0usize;
        for movie in &movies {
            if !std::path::Path::new(&movie.path).is_file() {
                return Err(EngineError::Other(format!("missing pre-render {}", movie.path)));
            }
            let entries = std::fs::read_dir(&movie.directory).map_err(|e| EngineError::Other(format!("cannot read staged pre-render: {e}")))?;
            for (index, entry) in entries.take(FILES_PER_MOVIE + 1).enumerate() {
                if index == FILES_PER_MOVIE {
                    return Err(EngineError::Other("too many files in a staged pre-render".into()));
                }
                let entry = entry.map_err(|e| EngineError::Other(format!("cannot read staged pre-render entry: {e}")))?;
                let kind = entry.file_type().map_err(|e| EngineError::Other(format!("cannot inspect staged pre-render: {e}")))?;
                if !kind.is_file() {
                    return Err(EngineError::Other("a staged pre-render contains an unexpected directory or link".into()));
                }
                let source = entry.path();
                path_bytes = path_bytes.saturating_add(source.as_os_str().len());
                if path_bytes > 16 * 1024 * 1024 {
                    return Err(EngineError::Other("staged pre-render paths exceed the 16 MiB limit".into()));
                }
                files.push(source);
            }
        }
        // Cleanup will preserve any folder that now holds a project source.
        let protected = session.protected_files();
        if let Some(source) = files.iter().find(|source| protected.find(source).is_some()) {
            let source = source.display().to_string();
            return Err(EngineError::Other(format!("staged pre-render {source} is now used by the project; its temporary folder was kept")));
        }
    }
    // Keep the guard until the document write succeeds. A failed write
    // drops only this export's private folders, leaving earlier movies intact.
    #[cfg(target_arch = "wasm32")]
    if !movies.is_empty() {
        let media = movies.into_iter().map(|movie| (movie.path, movie.bytes)).collect();
        return session.services.write_timeline(path, bytes, media).map_err(|e| EngineError::Other(format!("cannot write {path}: {e}")));
    }
    session.write_output(path, bytes)?;
    #[cfg(not(target_arch = "wasm32"))]
    for movie in movies {
        movie.published.store(true, Ordering::Release);
    }
    Ok(())
}
