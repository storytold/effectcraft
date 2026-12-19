//! Pre-rendered movies remain private until the timeline is ready to publish.

#[cfg(not(target_arch = "wasm32"))]
use crate::EngineError;
use crate::Session;
#[cfg(not(target_arch = "wasm32"))]
const FILES_PER_MOVIE: usize = 8;

pub(super) const MAX_MOVIES: usize = 4096;

/// A new browser timeline must not replace an earlier document's movie.
#[cfg(any(target_arch = "wasm32", test))]
pub(super) fn browser_instance_path(path: &str, bytes: &[u8], exists: impl Fn(&str) -> bool) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    // Archives from different tabs may be extracted into one folder.
    // Bind the name to the movie, including when clocks agree.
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
    // Independent tabs can both choose names from empty local tables.
    let base = "/edit/Cut_Host_Inner_9.mov";
    let name = |bytes: &[u8]| browser_instance_path(base, bytes, |_| false).unwrap();
    let first = name(b"opacity 25");
    let second = name(b"opacity 75");
    // Extract both archives into the same folder.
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
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Movie {
    fn drop(&mut self) {
        // Even an unpublished movie can already be referenced by another
        // project. Remove only empty folders, never their contents.
        if let Err(error) = std::fs::remove_dir(&self.directory)
            && !matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty)
        {
            log::warn!("kept staged timeline folder {}: {error}", self.directory.display());
        }
    }
}

impl Movie {
    pub fn new(path: &str) -> Result<Self, String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = std::path::Path::new(path);
            let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
            std::fs::create_dir_all(parent).map_err(|e| format!("cannot create pre-render folder {}: {e}", parent.display()))?;
            let prefix = "EffectCraft-Media-";
            let directory = tempfile::Builder::new().prefix(prefix).tempdir_in(parent).map_err(|e| format!("cannot stage pre-render: {e}"))?;
            let name = path.file_name().ok_or_else(|| format!("pre-render has no file name: {}", path.display()))?;
            let staged = directory.path().join(name).to_string_lossy().into_owned();
            Ok(Self { path: staged, directory: directory.keep() })
        }
        #[cfg(target_arch = "wasm32")]
        {
            // spawn_task is synchronous on WASM, so session mutations cannot interleave.
            Ok(Self { path: path.to_string(), bytes: Vec::new() })
        }
    }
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
        // Recheck live and saved sources immediately before publication.
        let protected = session.timeline_sources();
        if let Some(source) = files.iter().find(|source| protected.find(source).is_some()) {
            return Err(EngineError::Other(format!(
                "Timeline not published. Staged pre-render {} is now used by the project. Its temporary folder was kept",
                source.display()
            )));
        }
    }
    // Publish the document last. Existing movies stay intact if the write fails.
    #[cfg(target_arch = "wasm32")]
    debug_assert!(movies.is_empty());
    session.write_output(path, bytes)
}
