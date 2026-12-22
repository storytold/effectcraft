//! Relinking footage that moved together (gaps.md G4; After Effects' Replace Footage on a missing
//! file, which then finds the other missing files in the same place). Searching a folder for
//! compatible files is `file.relinkFootage` ([`super::relink`]).
//!
//! - `footage.relink {item, path}`: point a footage item at `path`, keeping its interpretation, and
//!   relink every other missing item that sits in the same place relative to it (the folder moved,
//!   or a drive was renamed). One undo step. Replace Footage on a missing item does the same.
//! - `footage.missing`: the missing items.
//! - When a project opens from a folder it wasn't saved in, the footage check ([`moved_candidates`])
//!   tries each missing file at the same place under the project's new folder.
//!
//! Paths are compared by their parts, split on `/` and `\`, so a project made on Windows relinks on
//! macOS and the other way round.

use std::io;

use effectcraft_project::{Footage, FootageKind, ItemId, ItemKind, Project};
use serde_json::{Value, json};

use super::{CommandSpec, bad, str_p, uint_p};
use crate::{Result, Services, Session, cmd};

/// Trailing parts of a path tried under a moved project's folder.
const MOVED_PARTS: usize = 4;

fn parts(path: &str) -> Vec<&str> {
    path.split(['/', '\\']).filter(|p| !p.is_empty()).collect()
}

/// The separator `path` uses (Windows paths keep theirs).
fn sep_of(path: &str) -> char {
    if path.contains('\\') && !path.contains('/') { '\\' } else { '/' }
}

pub(crate) fn file_name(path: &str) -> &str {
    parts(path).last().copied().unwrap_or("")
}

/// `prefix` and `rest` joined with `prefix`'s separator.
fn join(prefix: &str, rest: &[&str]) -> String {
    let sep = sep_of(prefix);
    let mut out = prefix.trim_end_matches(['/', '\\']).to_string();
    for p in rest {
        out.push(sep);
        out.push_str(p);
    }
    out
}

/// What moved: `old` became `new`. The parts they end with in common are the same file's place
/// inside the moved folder; what comes before is the folder's old and new location.
/// `("/a/b/shots/x.mov", "/c/shots/x.mov")` → `(["a", "b"], "/c")`.
fn moved_root<'a>(old: &'a str, new: &str) -> Option<(Vec<&'a str>, String)> {
    let (o, n) = (parts(old), parts(new));
    let common = o.iter().rev().zip(n.iter().rev()).take_while(|(a, b)| a == b).count();
    // At least the file name must match, else it's a different file (then only its folder moved).
    let common = common.max(1).min(o.len()).min(n.len());
    let old_root: Vec<&str> = o.get(..o.len() - common)?.to_vec();
    // The new root keeps a leading `/` or a drive letter as written.
    let new_parts = n.len() - common;
    let mut new_root = String::new();
    if new.starts_with('/') {
        new_root.push('/');
    } else if new.starts_with("\\\\") {
        new_root.push_str("\\\\");
    }
    let sep = sep_of(new);
    for (i, p) in n.iter().take(new_parts).enumerate() {
        if i > 0 {
            new_root.push(sep);
        }
        new_root.push_str(p);
    }
    Some((old_root, new_root))
}

/// `path` under the moved root, when it was under the old one.
fn remap(path: &str, old_root: &[&str], new_root: &str) -> Option<String> {
    let p = parts(path);
    if p.len() <= old_root.len() || p.get(..old_root.len())? != old_root {
        return None;
    }
    Some(join(new_root, p.get(old_root.len()..)?))
}

/// The item's file and, for an image sequence, every frame, moved by `f`; `None` unless its main
/// file maps.
fn moved_footage(footage: &Footage, f: impl Fn(&str) -> Option<String>) -> Option<Footage> {
    let mut nf = footage.clone();
    nf.path = f(&footage.path)?;
    nf.sequence = footage.sequence.iter().map(|p| f(p).unwrap_or_else(|| p.clone())).collect();
    nf.missing = false;
    Some(nf)
}

fn present(s: &dyn Services, stored: &crate::doc_path::StoredPaths, f: &Footage) -> bool {
    stored.exists(s, &f.path)
}

/// Footage items whose file is gone (flagged by the footage check, or not there now).
fn missing_items(s: &Session) -> Vec<(ItemId, Footage)> {
    s.project
        .items
        .values()
        .filter_map(|i| match &i.kind {
            ItemKind::Footage(f) if f.kind != FootageKind::Data && !f.path.is_empty() && (f.missing || !present(s.services.as_ref(), &s.stored_paths, f)) => {
                Some((i.id, f.clone()))
            }
            _ => None,
        })
        .collect()
}

/// Where a file a moved project lost may be now: the same place under the project's new folder,
/// trying the longest tail of its old path first (`/old/proj/shots/a.mov` with the project now in
/// `/new/proj` → `/new/proj/old/proj/shots/a.mov`, …, `/new/proj/shots/a.mov`, `/new/proj/a.mov`).
pub(crate) fn moved_candidates(project_dir: &str, path: &str) -> Vec<String> {
    let p = parts(path);
    // A Windows drive prefix (`D:\old\clip.png`, `D:/old/clip.png`): a tail that keeps it as
    // an interior component is not a valid Windows path (`C:\move\D:\old\clip.png`): opening
    // it fails with an error that is neither absence nor a refusal, which would stop the
    // search before the shorter tails. Genuine inspection errors still stop it (see
    // `find_moved`). A POSIX directory whose name ends in a colon (`/assets:/clip.png`, even
    // `/D:/clip.png`) is not a drive prefix: its full tail is a valid place to look, and
    // dropping it could miss the moved file or relink a same-named copy instead.
    let b = path.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    (1..=MOVED_PARTS.min(p.len()))
        .rev()
        .filter(|&k| !(drive && k == p.len()))
        .filter_map(|k| p.get(p.len() - k..))
        .map(|tail| join(project_dir, tail))
        .collect()
}

/// File size and time alone cannot distinguish two files exchanged
/// between the probe and publication. Browser writes have unique versions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Version {
    stamp: crate::footage_reload::Stamp,
    identity: Option<(u64, u64, Option<u64>)>,
}

impl Version {
    fn of(input: &crate::PictureInput) -> Option<Self> {
        match input {
            crate::PictureInput::Bytes { data, version } => Some(Self { stamp: (data.len() as u64, u128::from(*version)), identity: None }),
            #[cfg(any(unix, windows))]
            crate::PictureInput::File(file) => {
                let meta = file.metadata().ok()?;
                #[cfg(unix)]
                let id = {
                    use std::os::unix::fs::MetadataExt;
                    (meta.dev(), meta.ino(), None)
                };
                #[cfg(windows)]
                let id = crate::windows_file_id(file).ok()?;
                Some(Self { stamp: crate::services::metadata_stamp(&meta)?, identity: Some(id) })
            }
            #[cfg(not(any(unix, windows)))]
            crate::PictureInput::File(_) => None,
        }
    }

    /// The memory table's revision of a [`crate::PictureInput::Bytes`] candidate:
    /// its stamp's second half is the table version and it has no file identity.
    /// A native file's stamp is a modification time, never a table revision.
    fn table_version(&self) -> Option<u64> {
        self.identity.is_none().then(|| u64::try_from(self.stamp.1).ok()).flatten()
    }

    /// Whether `path` still holds this version. A file replaced at the same
    /// pathname is a different version, as is one that can no longer be opened.
    fn current(&self, services: &dyn Services, path: &str) -> bool {
        if self.identity.is_some() {
            return services.picture_input(path).ok().and_then(|input| Self::of(&input)) == Some(*self);
        }
        services.stamp(path) == Some(self.stamp)
    }
}

/// A failed probe, with the version it actually read when that is known.
/// The diagnostic describes that version only: a caller reporting it later
/// must first confirm the path still holds it, or a replacement file would
/// be reported as unreadable on its predecessor's evidence.
#[derive(Debug)]
pub(crate) struct ProbeError {
    pub(crate) why: String,
    // Keep the uncommon failed-file identity out of the successful Result's inline size.
    pub(crate) failed: Option<Box<(String, Version)>>,
}

impl ProbeError {
    fn plain(why: String) -> Self {
        Self { why, failed: None }
    }

    /// Whether the file that failed is still the file at its path.
    pub(crate) fn confirmed(&self, services: &dyn Services) -> bool {
        self.failed.as_deref().is_some_and(|(path, version)| version.current(services, path))
    }

    /// Whether no file version was ever acquired for this failure (the candidate could not
    /// be opened, or changed while opening), so it is attributed to no particular file: it
    /// can be reported as a source the check could not verify, never as the file now at the
    /// path being unreadable.
    pub(crate) fn unattributed(&self) -> bool {
        self.failed.is_none()
    }
}

/// Capture the version before probing. A background result can sit in the
/// job queue while another application finishes writing the same path.
pub(crate) struct Candidate {
    pub footage: Footage,
    pub(super) stamp: Option<Version>,
    /// Measured on the MPEG picture clock through
    /// [`crate::Importer::probe_picture_clock`], the probe a memory-backed
    /// importer defers installing until the committing operation reports it
    /// ([`crate::Importer::candidate_committed`]). An ordinary or indexed
    /// measurement of a picture-clock file is not this: that probe installed
    /// its bytes already, or never deferred them.
    pub(super) picture_verified: bool,
}

/// A picture-verified candidate's `(path, table version)`, for
/// [`crate::Importer::candidate_committed`] once its operation commits it.
pub(crate) type CommittedCandidate = (String, u64);

/// Report committed picture-verified candidates to `importer`, after the
/// edit that committed them has succeeded.
pub(crate) fn notify_committed(importer: Option<&dyn crate::Importer>, committed: impl IntoIterator<Item = Option<CommittedCandidate>>) {
    if let Some(importer) = importer {
        for (path, version) in committed.into_iter().flatten() {
            importer.candidate_committed(&path, version);
        }
    }
}

impl Candidate {
    pub(crate) fn probe(services: &dyn Services, importer: &dyn crate::Importer, path: &str, picture: bool) -> std::result::Result<Self, ProbeError> {
        Self::probe_noting(services, importer, path, picture).map(|(candidate, _)| candidate)
    }

    pub(super) fn probe_noting(
        services: &dyn Services,
        importer: &dyn crate::Importer,
        path: &str,
        picture: bool,
    ) -> std::result::Result<(Self, Option<String>), ProbeError> {
        let (input, version) =
            Self::open_candidate(services, path).map_err(|e| ProbeError::plain(e.to_string()))?.ok_or_else(|| ProbeError::plain(CHANGED.into()))?;
        let (footage, note) =
            importer.probe_relink_noting(path, input, picture).map_err(|why| ProbeError { why, failed: Some(Box::new((path.to_string(), version))) })?;
        // Only a probe that proved the picture clock deferred a candidate: a
        // readable mismatch installed nothing to commit.
        let picture_verified = picture && footage.mpeg_picture_clock;
        Ok((Self { footage, stamp: Some(version), picture_verified }, note))
    }

    /// Measure `path` for an edit and keep the version it had before the read.
    /// A `checked` (scoped) request decodes only the handle its policy opened,
    /// on the indexed clock, so a target swapped after the folder check is never
    /// read. Otherwise `probe` reads the path, and the version recorded before it
    /// lets the apply step refuse a file changed or removed in the meantime.
    pub(crate) fn measure(
        services: &dyn Services,
        importer: &dyn crate::Importer,
        path: &str,
        checked: bool,
        probe: impl FnOnce(&str) -> std::result::Result<Footage, String>,
    ) -> std::result::Result<Self, ProbeError> {
        if checked {
            return Self::probe(services, importer, path, false);
        }
        let stamp = match Self::observe(services, path) {
            Ok(Some(version)) => version,
            Ok(None) => return Err(ProbeError::plain(CHANGED.into())),
            // `observe` already falls back for backends without versioned
            // input. Any other error leaves the probe unverified, so it must
            // not be published as a measurement.
            Err(e) => return Err(ProbeError::plain(e.to_string())),
        };
        let footage = probe(path).map_err(|why| ProbeError { why, failed: stamp.map(|version| Box::new((path.to_string(), version))) })?;
        Ok(Self { footage, stamp, picture_verified: false })
    }

    /// An unscoped native video can use the same handle its version came from.
    /// Scoped requests, virtual files, and importers without this entry point keep
    /// their existing probe. Picture-relative edits already use `probe`.
    pub(crate) fn measure_indexed_video(
        services: &dyn Services,
        importer: &dyn crate::Importer,
        path: &str,
        checked: bool,
    ) -> std::result::Result<Self, ProbeError> {
        if checked {
            return Self::probe(services, importer, path, false);
        }
        let stamp = match Self::open_candidate(services, path) {
            Ok(Some((input, version))) => {
                if let crate::PictureInput::File(file) = input
                    && let Some(footage) = importer.probe_native_indexed_video(path, file)
                {
                    let footage = footage.map_err(|why| ProbeError { why, failed: Some(Box::new((path.to_string(), version))) })?;
                    return Ok(Self { footage, stamp: Some(version), picture_verified: false });
                }
                Some(version)
            }
            Ok(None) => return Err(ProbeError::plain(CHANGED.into())),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => services.stamp(path).map(|stamp| Version { stamp, identity: None }),
            Err(e) => return Err(ProbeError::plain(e.to_string())),
        };
        let footage =
            importer.probe_with_origin(path, false).map_err(|why| ProbeError { why, failed: stamp.map(|version| Box::new((path.to_string(), version))) })?;
        Ok(Self { footage, stamp, picture_verified: false })
    }

    /// An ordinary file's version, read without decoding it. `Ok(None)` when it
    /// changed while opening. Backends without recovery handles keep the size and
    /// time check, and existence alone when they have no stamps either.
    fn observe(services: &dyn Services, path: &str) -> io::Result<Option<Option<Version>>> {
        match Self::open_candidate(services, path) {
            Ok(found) => Ok(found.map(|(_, version)| Some(version))),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(Some(services.stamp(path).map(|stamp| Version { stamp, identity: None }))),
            Err(e) => Err(e),
        }
    }

    /// An ordinary location with the version it was found at, so a file replaced
    /// at the same pathname or removed before the apply step is not relinked.
    pub(crate) fn ordinary(services: &dyn Services, footage: Footage) -> io::Result<Option<Self>> {
        Ok(Self::observe(services, &footage.path)?.map(|stamp| Self { footage, stamp, picture_verified: false }))
    }

    /// Whether `other` read the same file version as this candidate. Without
    /// identities on both sides, only the size and time can be compared.
    pub(crate) fn same_version(&self, other: &Self) -> bool {
        match (self.stamp, other.stamp) {
            (Some(a), Some(b)) if a.identity.is_some() && b.identity.is_some() => a == b,
            (Some(a), Some(b)) => a.stamp == b.stamp,
            (None, _) => true,
            (Some(_), None) => false,
        }
    }

    /// Whether the policy permits the file and every saved sequence frame. Kept
    /// apart from existence: a permitted missing frame renders as a placeholder,
    /// a refused one stops the whole sequence from rendering.
    pub(crate) fn authorized(&self, services: &dyn Services) -> bool {
        authorized(services, &self.footage)
    }

    /// A concurrent write invalidates only this candidate. A refused open
    /// must remain an error so it cannot promote a less preferred location.
    fn open_candidate(services: &dyn Services, path: &str) -> io::Result<Option<(crate::PictureInput, Version)>> {
        let before = services.stamp(path);
        let input = services.picture_input(path)?;
        let unavailable = || io::Error::other("cannot verify the file version for footage recovery");
        let version = Version::of(&input).ok_or_else(unavailable)?;
        Ok((version.stamp == before.ok_or_else(unavailable)?).then_some((input, version)))
    }

    /// Read a selected still from the same handle whose version we recheck at apply time.
    /// An acquisition failure (the checked open, versioning or reading the file) is an
    /// unattributed [`ProbeError`], as in [`Self::probe`], so the caller can report a
    /// source it could not verify instead of silently keeping the saved page or layer
    /// unmeasured; `Ok(None)` is the measurement itself declining the bytes it read.
    pub(crate) fn selected_still(
        services: &dyn Services,
        saved: &Footage,
        measure: impl FnOnce(Vec<u8>) -> Option<Footage>,
    ) -> std::result::Result<Option<Self>, ProbeError> {
        use std::io::Read;
        let input = services.picture_input(&saved.path).map_err(|e| ProbeError::plain(e.to_string()))?;
        let version = Version::of(&input).ok_or_else(|| ProbeError::plain(CHANGED.into()))?;
        let bytes = match input {
            crate::PictureInput::Bytes { data, .. } => data.to_vec(),
            crate::PictureInput::File(file) => {
                let len = version.stamp.0;
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(usize::try_from(len).map_err(|_| ProbeError::plain(CHANGED.into()))?).map_err(|_| ProbeError::plain(CHANGED.into()))?;
                file.take(len).read_to_end(&mut bytes).map_err(|e| ProbeError::plain(e.to_string()))?;
                if bytes.len() as u64 != len {
                    return Err(ProbeError::plain(CHANGED.into()));
                }
                bytes
            }
        };
        Ok(measure(bytes).map(|footage| Self { footage, stamp: Some(version), picture_verified: false }))
    }

    // Location-based recovery keeps the saved metadata. Only picture-clock
    // edits require a probe, since playback refuses an indexed-only source.
    // Ordinary locations record their version without decoding.
    fn moved(services: &dyn Services, importer: Option<&dyn crate::Importer>, footage: Footage) -> io::Result<Option<Self>> {
        // A refused location is not proof of absence: an error stops the search
        // so a less preferred, unrelated suffix is never promoted over it.
        if !authorized(services, &footage) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if !footage.mpeg_picture_clock {
            return Self::ordinary(services, footage);
        }
        let Some(importer) = importer else { return Ok(None) };
        let Some((input, version)) = Self::open_candidate(services, &footage.path)? else { return Ok(None) };
        // A failed read cannot establish incompatibility. Leave this choice
        // to the user instead of silently promoting a shorter suffix. A decoder
        // that opened the file and proved the saved clock unsupported returns
        // `Ok` without the clock, which lets the search go on.
        let measured = importer.probe_picture_clock(&footage.path, input).map_err(io::Error::other)?;
        if !measured.mpeg_picture_clock {
            return Ok(None);
        }
        Ok(Some(Self { footage, stamp: Some(version), picture_verified: true }))
    }

    /// The deferred candidate this measurement verified, as `(path, table
    /// version)` for [`crate::Importer::candidate_committed`]: only a
    /// picture-verified candidate of a memory-backed (bytes) source has one.
    /// A native file's version is its identity and stamp, which no importer
    /// deferred, so it reports nothing.
    pub(crate) fn committed_candidate(&self) -> Option<CommittedCandidate> {
        if !self.picture_verified {
            return None;
        }
        self.stamp.and_then(|version| version.table_version()).map(|version| (self.footage.path.clone(), version))
    }

    fn check_version(&self, services: &dyn Services) -> io::Result<bool> {
        let Some(version) = self.stamp else { return Ok(true) };
        let path = &self.footage.path;
        if version.identity.is_some() {
            return Ok(Version::of(&services.picture_input(path)?) == Some(version));
        }
        Ok(services.stamp(path) == Some(version.stamp))
    }

    /// Like [`Self::current`], but keeps the error so callers can tell an
    /// access refusal from a changed file.
    pub(crate) fn recheck(&self, services: &dyn Services) -> io::Result<bool> {
        self.check_version(services)
    }

    pub(crate) fn current(&self, services: &dyn Services) -> bool {
        self.check_version(services).unwrap_or(false)
    }
}

const CHANGED: &str = "file changed while opening it; try again";

/// Whether `path` is there under `services`' policy and is still a regular file: a frame
/// that became a directory (or another non-file) while companions were probed is not the
/// frame that was selected. The checked input is opened and dropped, never decoded; a
/// backend without versioned input has no file type to offer, so its `exists` answer
/// stands, as in `presence`.
pub(crate) fn regular_file(services: &dyn Services, path: &str) -> bool {
    services.exists(path)
        && match services.picture_input(path) {
            Ok(_) => true,
            Err(e) => e.kind() == io::ErrorKind::Unsupported,
        }
}

/// Whether `services`' policy permits `f`'s file and every saved sequence frame,
/// whether or not each is there now.
pub(crate) fn authorized(services: &dyn Services, f: &Footage) -> bool {
    std::iter::once(&f.path).chain(&f.sequence).filter(|p| !p.is_empty()).all(|p| services.allows(p))
}

/// A confirmed absence: the file is not there, including when a folder on
/// its path has become a regular file. Permission and other inspection
/// errors are not absence and must stop fallback.
fn absent(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// Keep compatible alternatives in preference order until the edit is applied.
/// Even an ordinary file can disappear while the result waits to be applied.
pub(crate) struct Locations(Vec<Candidate>);

impl Locations {
    pub(crate) fn check(services: &dyn Services, importer: Option<&dyn crate::Importer>, paths: impl IntoIterator<Item = Footage>) -> Option<Self> {
        let mut locations = Vec::new();
        for f in paths {
            // A visible path may still be refused by the retained directory
            // grant. Only a missing or incompatible file permits a fallback.
            match Candidate::moved(services, importer, f) {
                Ok(Some(candidate)) => locations.push(candidate),
                Ok(None) => continue,
                Err(e) if absent(&e) => continue,
                Err(_) => break,
            }
        }
        (!locations.is_empty()).then_some(Self(locations))
    }

    /// The first location still current, with the deferred candidate it
    /// picture-verified ([`Candidate::committed_candidate`]), so the caller
    /// can report the commit of the location it actually selected — a
    /// fallback's candidate, not the preferred location that vanished.
    pub(crate) fn current(self, services: &dyn Services) -> Option<(Footage, Option<CommittedCandidate>)> {
        for candidate in self.0 {
            // The grant can also change after the worker finishes. Losing access
            // to a preferred match must not fall through to a shorter suffix.
            if !candidate.authorized(services) {
                break;
            }
            match candidate.check_version(services) {
                Ok(true) if candidate.stamp.is_some() || services.exists(&candidate.footage.path) => {
                    let committed = candidate.committed_candidate();
                    return Some((candidate.footage, committed));
                }
                Ok(_) => continue,
                Err(e) if absent(&e) => continue,
                Err(_) => break,
            }
        }
        None
    }
}

/// Whether a candidate location is there, as far as `services` can tell.
/// `exists` alone cannot tell a confirmed absence from a file that is there
/// but cannot be inspected (a folder without execute permission, a refused
/// open): skipping the latter would promote a less preferred location over
/// a better match that may exist. Opening the checked input distinguishes
/// them by error kind; the handle is dropped, never decoded here, and
/// [`Locations::check`] still opens the candidate it publishes. A backend
/// without versioned input has no fallible presence to offer, so its
/// `exists` answer stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Presence {
    Present,
    Absent,
    /// A policy refusal or an inspection error: not proof of absence.
    Blocked,
}

fn presence(services: &dyn Services, path: &str) -> Presence {
    if !services.allows(path) {
        return Presence::Blocked;
    }
    match services.picture_input(path) {
        Ok(_) => Presence::Present,
        Err(e) if absent(&e) => Presence::Absent,
        Err(e) if e.kind() == io::ErrorKind::Unsupported => {
            if services.exists(path) {
                Presence::Present
            } else {
                Presence::Absent
            }
        }
        Err(_) => Presence::Blocked,
    }
}

/// A missing item found again under a moved project's folder ([`moved_candidates`]), with its
/// sequence frames moved alongside.
pub(crate) fn find_moved(
    inventory: &dyn Services,
    services: &dyn Services,
    importer: Option<&dyn crate::Importer>,
    project_dir: &str,
    f: &Footage,
) -> Option<Locations> {
    // A restricted check must not prefer a shorter suffix just because
    // it cannot inspect a better match available to the project. Only a
    // confirmed absence is skipped: a refused or uninspectable path stops
    // the search, as does a copy the project can see but this request cannot.
    let mut paths = vec![];
    for hit in moved_candidates(project_dir, &f.path) {
        if !inventory.allows(&hit) || !services.allows(&hit) {
            break;
        }
        match presence(inventory, &hit) {
            Presence::Absent => continue,
            Presence::Blocked => break,
            Presence::Present => {}
        }
        if presence(services, &hit) != Presence::Present {
            break;
        }
        let Some((old_root, new_root)) = moved_root(&f.path, &hit) else { continue };
        if let Some(nf) = moved_footage(f, |q| if q == f.path { Some(hit.clone()) } else { remap(q, &old_root, &new_root) }) {
            paths.push(nf);
        }
    }
    Locations::check(services, importer, paths)
}

/// The folder a project file is in, with the path's own separator and its leading `/` or UNC `\\`.
pub(crate) fn project_dir(project_path: &str) -> Option<String> {
    let p = parts(project_path);
    let dir = p.get(..p.len().checked_sub(1)?).filter(|d| !d.is_empty())?;
    let root = if project_path.starts_with("\\\\") {
        "\\\\"
    } else if project_path.starts_with('/') {
        "/"
    } else {
        ""
    };
    Some(format!("{root}{}", dir.join(&sep_of(project_path).to_string())))
}

/// Relink `found` in one undo step and say how many.
fn apply(s: &mut Session, label: &str, found: Vec<(ItemId, Footage, Option<CommittedCandidate>)>) -> Result<Value> {
    if found.is_empty() {
        return Ok(json!({"relinked": [], "stillMissing": missing_items(s).len()}));
    }
    let ids: Vec<u64> = found.iter().map(|(id, _, _)| id.0).collect();
    for (_, nf, _) in &found {
        s.stored_paths.allow(nf);
    }
    let committed: Vec<Option<CommittedCandidate>> = found.iter().map(|(_, _, committed)| committed.clone()).collect();
    s.edit(label, None, |proj: &mut Project, _| {
        for (id, nf, _) in found {
            if let Some(it) = proj.item_mut(id) {
                it.kind = ItemKind::Footage(nf);
            }
        }
        Ok(())
    })?;
    notify_committed(s.importer.as_deref(), committed);
    s.events.push(crate::Event::PurgeCaches);
    let still = missing_items(s).len();
    s.toast(match still {
        0 => format!("Relinked {} footage item(s)", ids.len()),
        n => format!("Relinked {} footage item(s); {n} still missing", ids.len()),
    });
    Ok(json!({"relinked": ids, "stillMissing": still}))
}

/// The other missing items that moved the way `item` did (`old_path` → `new_path`): the same place
/// under the moved folder, else the same name in the new file's folder. Used by `footage.relink`
/// and by Replace Footage on a missing item.
pub(crate) fn moved_with(s: &Session, item: ItemId, old_path: &str, new_path: &str) -> Vec<(ItemId, Footage, Option<CommittedCandidate>)> {
    let Some((old_root, new_root)) = moved_root(old_path, new_path) else { return vec![] };
    let services = s.recovery_services();
    let new_dir = project_dir(new_path);
    let mut found = vec![];
    for (id, f) in missing_items(s) {
        if id == item {
            continue;
        }
        let same_place = moved_footage(&f, |q| remap(q, &old_root, &new_root));
        let relative = same_place.as_ref().map(|nf| nf.path.clone());
        let same_folder = || {
            let dir = new_dir.as_deref()?;
            let dir_parts = parts(dir);
            let old_dir_len = parts(&f.path).len().checked_sub(1)?;
            let old_dir: Vec<&str> = parts(&f.path).get(..old_dir_len)?.to_vec();
            moved_footage(&f, |q| remap(q, &old_dir, dir).or_else(|| Some(join(dir, &[file_name(q)])))).filter(|nf| {
                // Only frames in that one folder (a name match, not a guess deeper down).
                Some(&nf.path) != relative.as_ref() && parts(&nf.path).len() == dir_parts.len() + 1
            })
        };
        // Skip a confirmed absence; a refused or uninspectable location
        // stops the search, so the same-folder copy is never promoted over
        // a same-place copy that may be there but cannot be inspected.
        let mut paths = vec![];
        for nf in same_place.into_iter().chain(std::iter::once_with(same_folder).flatten()) {
            if !s.services.allows(&nf.path) || !services.allows(&nf.path) {
                break;
            }
            // A path the document policy does not follow is a refusal, not
            // an absence. Presence is checked at the followed path, as
            // `present` did.
            let Ok(followed) = s.stored_paths.follow(&nf.path) else { break };
            let Some(followed) = followed.to_str() else { break };
            match presence(s.services.as_ref(), followed) {
                Presence::Absent => continue,
                Presence::Blocked => break,
                Presence::Present => {}
            }
            if presence(services.as_ref(), followed) != Presence::Present {
                break;
            }
            paths.push(nf);
        }
        if let Some(locations) = Locations::check(services.as_ref(), s.importer.as_deref(), paths) {
            found.push((id, locations));
        }
    }
    found.into_iter().filter_map(|(id, locations)| locations.current(services.as_ref()).map(|(nf, committed)| (id, nf, committed))).collect()
}

/// `footage.relink {item, path}`
fn relink(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "footage.relink";
    let path = str_p(p, "path").filter(|p| !p.trim().is_empty()).ok_or_else(|| bad(CMD, "missing `path` (the file's new location)"))?.to_string();
    let item = uint_p(p, "item")?.map(ItemId).ok_or_else(|| bad(CMD, "missing `item` (a footage item id)"))?;
    let Some(ItemKind::Footage(old)) = s.project.item(item).map(|i| &i.kind) else { return Err(bad(CMD, "`item` is not a footage item")) };
    let old = old.clone();
    let services = s.selected_services();
    if !services.exists(&path) {
        return Err(bad(CMD, format!("there is no file at {path}")));
    }
    let (old_root, new_root) = moved_root(&old.path, &path).ok_or_else(|| bad(CMD, "cannot compare the old and new paths"))?;
    // The item itself: its file is `path`; its sequence frames move with it.
    let main =
        moved_footage(&old, |q| if q == old.path { Some(path.clone()) } else { remap(q, &old_root, &new_root) }).ok_or_else(|| bad(CMD, "cannot relink"))?;
    // An agent's selection must stay inside both its own and the project's
    // folders, every remapped frame included, or the sequence cannot render.
    if s.agent_footage.is_some() && !authorized(services.as_ref(), &main) {
        return Err(bad(CMD, "selected footage is outside the project folders"));
    }
    s.check_selected_playback(&main)?;
    // Probe the selected item first so no slow probe follows the final
    // companion stamp checks. Recheck the selected file after the search.
    let main = if main.mpeg_picture_clock {
        let importer = s.importer.as_deref().ok_or_else(|| bad(CMD, "no footage importer is available"))?;
        let probe = Candidate::probe(services.as_ref(), importer, &main.path, true).map_err(|e| bad(CMD, e.why))?;
        if !probe.footage.mpeg_picture_clock {
            return Err(bad(CMD, "this file does not support the saved MPEG picture timing; use Replace Footage to change timing"));
        }
        Candidate { footage: main, stamp: probe.stamp, picture_verified: probe.picture_verified }
    } else {
        // Record the ordinary file's version too, so a selection removed or
        // replaced while companions are probed is not relinked.
        Candidate::ordinary(services.as_ref(), main)
            .map_err(|e| bad(CMD, e.to_string()))?
            .ok_or_else(|| bad(CMD, "footage changed during relink; try again"))?
    };
    let mut found = moved_with(s, item, &old.path, &path);
    if !main.check_version(services.as_ref()).map_err(|e| bad(CMD, e.to_string()))? || (main.stamp.is_none() && !services.exists(&main.footage.path)) {
        return Err(bad(CMD, "footage changed during relink; try again"));
    }
    // The grant can change while companions are probed; a refused frame
    // stops the sequence from rendering. A permitted missing one does not.
    if s.agent_footage.is_some() && !main.authorized(services.as_ref()) {
        return Err(bad(CMD, "selected footage is outside the project folders"));
    }
    // The project's playback limits can change while companions are probed
    // too: recheck the final footage, not just the selection as first seen.
    s.check_selected_playback(&main.footage)?;
    let committed = main.committed_candidate();
    found.insert(0, (item, main.footage, committed));
    apply(s, "Relink Footage", found)
}

/// `footage.missing`: the missing footage items and where they were.
fn missing(s: &mut Session, _: &Value) -> Result<Value> {
    let list: Vec<Value> = missing_items(s)
        .into_iter()
        .map(|(id, f)| json!({"item": id.0, "name": s.project.item(id).map(|i| i.name.clone()).unwrap_or_default(), "path": f.path}))
        .collect();
    Ok(json!({"missing": list}))
}

fn has_footage(s: &Session) -> std::result::Result<(), String> {
    if s.project.items.values().any(|i| matches!(i.kind, ItemKind::Footage(_))) { Ok(()) } else { Err("the project has no footage".into()) }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "footage.relink",
            "Relink Footage",
            [],
            None,
            "{item, path} — point a footage item at its file's new location (keeps the interpretation) and relink the other missing files found in the same place",
            has_footage,
            relink
        ),
        crate::query!("footage.missing", "Missing Footage", "{} → {missing: [{item, name, path}]}", missing),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(unix, windows))]
    #[test]
    fn indexed_video_measurement_uses_its_native_handle_and_rechecks_before_apply() {
        use std::io::Read;

        struct Probe;
        impl crate::Importer for Probe {
            fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
                Ok(Footage { path: path.into(), kind: FootageKind::Video, width: 999, ..Footage::default() })
            }

            fn probe_native_indexed_video(&self, path: &str, mut file: std::fs::File) -> Option<std::result::Result<Footage, String>> {
                let mut token = [0];
                file.read_exact(&mut token).unwrap();
                Some(Ok(Footage { path: path.into(), kind: FootageKind::Video, width: u32::from(token[0]), ..Footage::default() }))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mov");
        // The fake reads a measurement token, not encoded media.
        std::fs::write(&path, [42]).unwrap();
        let native = crate::services::FsServices;
        let candidate = Candidate::measure_indexed_video(&native, &Probe, path.to_str().unwrap(), false).unwrap();
        assert_eq!(candidate.footage.width, 42, "the unrelated pathname probe must not supply the measurements");
        assert!(candidate.current(&native));
        std::fs::write(&path, [5, 0]).unwrap();
        assert!(!candidate.current(&native), "applying the measurement to a changed file is not allowed");
    }

    #[test]
    fn moved_roots_and_remaps() {
        let (old, new) = moved_root("/a/b/shots/x.mov", "/c/shots/x.mov").unwrap();
        assert_eq!((old, new.as_str()), (vec!["a", "b"], "/c"));
        assert_eq!(remap("/a/b/shots/y.mov", &["a", "b"], "/c").as_deref(), Some("/c/shots/y.mov"));
        assert_eq!(remap("/a/z/y.mov", &["a", "b"], "/c"), None);
        // Windows to macOS.
        let (old, new) = moved_root("D:\\Work\\Job\\audio\\m.wav", "/Volumes/Work/Job/audio/m.wav").unwrap();
        assert_eq!((old, new.as_str()), (vec!["D:"], "/Volumes"));
        assert_eq!(remap("D:\\Work\\Job\\img\\a.png", &["D:"], "/Volumes").as_deref(), Some("/Volumes/Work/Job/img/a.png"));
        // A different file name: only the folder moved.
        let (old, new) = moved_root("/a/x.mov", "/b/y.mov").unwrap();
        assert_eq!((old, new.as_str()), (vec!["a"], "/b"));
        assert_eq!(
            moved_candidates("/new/p", "/old/p/shots/a.mov"),
            ["/new/p/old/p/shots/a.mov", "/new/p/p/shots/a.mov", "/new/p/shots/a.mov", "/new/p/a.mov"]
        );
        assert_eq!(project_dir("/x/y/p.ecproj").as_deref(), Some("/x/y"));
        assert_eq!(project_dir("p.ecproj"), None);
        // Windows paths keep their separator, and a UNC share its `\\`.
        assert_eq!(project_dir("C:\\Work\\Job\\p.ecproj").as_deref(), Some("C:\\Work\\Job"));
        assert_eq!(project_dir("\\\\server\\share\\Job\\p.ecproj").as_deref(), Some("\\\\server\\share\\Job"));
        // No candidate keeps the saved drive letter as an interior component: that path is
        // invalid on Windows and its open error would stop the search.
        assert_eq!(
            moved_candidates("\\\\server\\share\\Job", "D:\\Old\\Job\\shots\\a.png"),
            [
                "\\\\server\\share\\Job\\Old\\Job\\shots\\a.png",
                "\\\\server\\share\\Job\\Job\\shots\\a.png",
                "\\\\server\\share\\Job\\shots\\a.png",
                "\\\\server\\share\\Job\\a.png"
            ]
        );
        assert_eq!(moved_candidates("C:\\move", "D:\\old\\clip.png"), ["C:\\move\\old\\clip.png", "C:\\move\\clip.png"]);
        assert_eq!(moved_candidates("/move", "D:/old/clip.png"), ["/move/old/clip.png", "/move/clip.png"]);
        // A POSIX directory name ending in a colon is not a drive prefix: the full tail is
        // tried first, so the moved file is found in its own folder, not a same-named copy.
        assert_eq!(moved_candidates("/move", "/assets:/clip.png"), ["/move/assets:/clip.png", "/move/clip.png"]);
        assert_eq!(moved_candidates("/move", "/D:/clip.png"), ["/move/D:/clip.png", "/move/clip.png"]);
        // Hostile input doesn't panic.
        for (a, b) in [("", ""), ("/", "/"), ("x", ""), ("\\\\", "//"), ("/a", "/a/b/c")] {
            let _ = moved_root(a, b);
            let _ = moved_candidates(b, a);
            let _ = project_dir(a);
        }
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ec-relink-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn add(s: &mut Session, path: &str) -> ItemId {
        let f = Footage { path: path.into(), width: 8, height: 8, has_video: true, missing: true, ..Default::default() };
        std::sync::Arc::make_mut(&mut s.project).add_item(file_name(path), crate::color::Label::None, None, ItemKind::Footage(f))
    }

    fn path_of(s: &Session, id: ItemId) -> String {
        match s.project.item(id).map(|i| &i.kind) {
            Some(ItemKind::Footage(f)) => f.path.clone(),
            _ => String::new(),
        }
    }

    #[test]
    fn relinking_one_file_finds_the_others_that_moved_with_it() {
        let d = temp("one");
        let new = d.join("moved");
        std::fs::create_dir_all(new.join("shots")).unwrap();
        std::fs::create_dir_all(new.join("audio")).unwrap();
        for f in ["shots/a.mov", "shots/b.mov", "audio/m.wav"] {
            std::fs::write(new.join(f), b"x").unwrap();
        }
        let mut s = Session::default();
        let a = add(&mut s, "/gone/proj/shots/a.mov");
        let b = add(&mut s, "/gone/proj/shots/b.mov");
        let m = add(&mut s, "/gone/proj/audio/m.wav");
        let other = add(&mut s, "/elsewhere/c.mov");
        let target = new.join("shots").join("a.mov").to_string_lossy().to_string();
        let r = s.execute("footage.relink", json!({"item": a.0, "path": target})).unwrap();
        assert_eq!(r["relinked"], json!([a.0, b.0, m.0]), "{r}");
        assert_eq!(r["stillMissing"], 1);
        assert_eq!(path_of(&s, m), new.join("audio").join("m.wav").to_string_lossy());
        assert_eq!(path_of(&s, other), "/elsewhere/c.mov");
        // One undo step brings every path back.
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(path_of(&s, b), "/gone/proj/shots/b.mov");
        // Errors: no such file, not footage.
        assert!(s.execute("footage.relink", json!({"item": a.0, "path": "/nope/a.mov"})).is_err());
        assert!(s.execute("footage.relink", json!({"item": 999_999, "path": target})).is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_folder_turned_file_is_absence_not_a_refusal() {
        // `shots` becomes a regular file: reopening `shots/clip.png` is
        // NotADirectory, a confirmed absence, so the checked fallback runs
        // both when locations are gathered and when they are applied.
        let d = temp("notadir");
        std::fs::create_dir_all(d.join("shots")).unwrap();
        std::fs::write(d.join("shots/clip.png"), b"preferred").unwrap();
        std::fs::write(d.join("clip.png"), b"fallback").unwrap();
        let at = |p: std::path::PathBuf| Footage { path: p.to_string_lossy().into_owned(), ..Default::default() };
        let paths = || [at(d.join("shots/clip.png")), at(d.join("clip.png"))];
        let found = Locations::check(&crate::FsServices, None, paths()).unwrap();
        std::fs::remove_dir_all(d.join("shots")).unwrap();
        std::fs::write(d.join("shots"), b"now a file").unwrap();
        assert_eq!(found.current(&crate::FsServices).unwrap().0.path, d.join("clip.png").to_string_lossy());
        let found = Locations::check(&crate::FsServices, None, paths()).unwrap();
        assert_eq!(found.current(&crate::FsServices).unwrap().0.path, d.join("clip.png").to_string_lossy());
        let _ = std::fs::remove_dir_all(d);
    }

    /// A memory table like the browser's: each path's bytes at a table version.
    struct Table(std::sync::Mutex<std::collections::HashMap<String, (std::sync::Arc<[u8]>, u64)>>);
    impl Table {
        fn new(entries: &[(&str, u64)]) -> Self {
            Self(std::sync::Mutex::new(entries.iter().map(|(path, version)| (path.to_string(), (std::sync::Arc::from(&b"media"[..]), *version))).collect()))
        }
    }
    impl crate::Services for Table {
        fn read_file(&self, path: &str) -> io::Result<Vec<u8>> {
            self.0.lock().unwrap().get(path).map(|(data, _)| data.to_vec()).ok_or_else(|| io::ErrorKind::NotFound.into())
        }
        fn write_file(&self, _: &str, _: &[u8]) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn exists(&self, path: &str) -> bool {
            self.0.lock().unwrap().contains_key(path)
        }
        fn picture_input(&self, path: &str) -> io::Result<crate::PictureInput> {
            self.0
                .lock()
                .unwrap()
                .get(path)
                .map(|(data, version)| crate::PictureInput::Bytes { data: data.clone(), version: *version })
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        }
        fn stamp(&self, path: &str) -> Option<(u64, u128)> {
            self.0.lock().unwrap().get(path).map(|(data, version)| (data.len() as u64, u128::from(*version)))
        }
    }

    /// An importer whose picture probe verifies (or, with `picture` off,
    /// refuses) the clock, recording every committed candidate it is told of.
    struct Recording {
        picture: bool,
        committed: std::sync::Arc<std::sync::Mutex<Vec<(String, u64)>>>,
    }
    impl Recording {
        fn footage(&self, path: &str, picture: bool) -> Footage {
            Footage {
                path: path.into(),
                kind: FootageKind::Video,
                width: 16,
                height: 16,
                has_video: true,
                codec: "MPEG-2".into(),
                mpeg_picture_clock: picture,
                ..Default::default()
            }
        }
    }
    impl crate::Importer for Recording {
        fn probe(&self, path: &str) -> std::result::Result<Footage, String> {
            Ok(self.footage(path, false))
        }
        fn probe_picture_clock(&self, path: &str, _: crate::PictureInput) -> std::result::Result<Footage, String> {
            Ok(self.footage(path, self.picture))
        }
        fn probe_relink(&self, path: &str, _: crate::PictureInput) -> std::result::Result<Footage, String> {
            Ok(self.footage(path, false))
        }
        fn candidate_committed(&self, path: &str, version: u64) {
            self.committed.lock().unwrap().push((path.to_string(), version));
        }
    }

    fn picture_item(s: &mut Session, path: &str) -> ItemId {
        let f = Footage {
            path: path.into(),
            kind: FootageKind::Video,
            width: 16,
            height: 16,
            has_video: true,
            codec: "MPEG-2".into(),
            mpeg_picture_clock: true,
            missing: true,
            ..Default::default()
        };
        std::sync::Arc::make_mut(&mut s.project).add_item(file_name(path), crate::color::Label::None, None, ItemKind::Footage(f))
    }

    /// Relinking a picture-clock item reports the exact table revisions it
    /// committed — the selection's and each picture companion's — so a
    /// memory-backed importer can install the candidates it deferred. An
    /// ordinary companion deferred nothing and is not reported; a refused
    /// relink commits and reports nothing.
    #[test]
    fn relink_reports_the_picture_candidates_it_commits() {
        for picture in [true, false] {
            let committed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let mut s = Session { importer: Some(std::sync::Arc::new(Recording { picture, committed: committed.clone() })), ..Default::default() };
            s.services = std::sync::Arc::new(Table::new(&[("/new/shots/a.ts", 7), ("/new/shots/b.ts", 9), ("/new/shots/c.png", 11)]));
            let a = picture_item(&mut s, "/old/shots/a.ts");
            let b = picture_item(&mut s, "/old/shots/b.ts");
            let c = add(&mut s, "/old/shots/c.png");
            let result = s.execute("footage.relink", json!({"item": a.0, "path": "/new/shots/a.ts"}));
            if picture {
                let result = result.unwrap();
                assert_eq!(result["relinked"], json!([a.0, b.0, c.0]), "{result}");
                let mut reported = committed.lock().unwrap().clone();
                reported.sort();
                assert_eq!(reported, [("/new/shots/a.ts".to_string(), 7), ("/new/shots/b.ts".to_string(), 9)]);
            } else {
                assert!(result.is_err());
                assert!(committed.lock().unwrap().is_empty(), "a refused relink committed nothing");
                assert_eq!(path_of(&s, b), "/old/shots/b.ts");
            }
        }
    }

    /// The selected location's candidate is the one reported: when the
    /// preferred copy vanishes before the apply step, the fallback's
    /// revision is committed, not the preferred one's. An ordinary location
    /// reports no candidate.
    #[test]
    fn locations_report_the_selected_candidates_version() {
        let table = Table::new(&[("/new/shots/a.ts", 3), ("/new/a.ts", 5), ("/new/plate.png", 8)]);
        let importer = Recording { picture: true, committed: Default::default() };
        let at = |path: &str, picture: bool| Footage { path: path.into(), mpeg_picture_clock: picture, ..Default::default() };
        let found = Locations::check(&table, Some(&importer), [at("/new/shots/a.ts", true), at("/new/a.ts", true)]).unwrap();
        table.0.lock().unwrap().remove("/new/shots/a.ts");
        let (footage, committed) = found.current(&table).unwrap();
        assert_eq!(footage.path, "/new/a.ts");
        assert_eq!(committed, Some(("/new/a.ts".to_string(), 5)));
        let found = Locations::check(&table, Some(&importer), [at("/new/plate.png", false)]).unwrap();
        assert_eq!(found.current(&table).unwrap().1, None, "an ordinary location deferred nothing");
    }
}
