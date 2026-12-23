//! Browser render downloads. Preserve frame numbers even when they are in a folder.
//!
//! Outputs collect into a batch until a flush or a repeated path seals it. A sealed batch holds
//! its own bytes, so a later render to the same path cannot replace it. A batch becomes ZIP parts
//! of at most [`PART_BYTES`]: one part is offered at once, several wait for the user to download
//! each. A part that fails stays to retry. A downloaded part releases its bytes, and Dismiss
//! releases the whole batch.
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use craft_zip::{Compression, Writer};
use effectcraft_engine::project::render_queue::RenderStatus;
use effectcraft_engine::render_queue::ItemUpdate;

type Entry = (String, Arc<[u8]>);
pub(crate) type Outputs = BTreeMap<String, Arc<[u8]>>;

/// The largest ZIP offered as one download. A larger file gets a part of its own.
pub(crate) const PART_BYTES: usize = 64 << 20;
/// Two maximum-sized strict modules can wait for download in one tab.
pub(crate) const PENDING_BYTES: usize = 512 << 20;
/// A bound on the ZIP64 local header, central record and descriptor bytes of one entry, excluding its name.
const ENTRY_OVERHEAD: usize = 256;
/// A bound on the end records of one archive.
const ARCHIVE_OVERHEAD: usize = 256;

/// The last component of a path, either separator.
pub(crate) fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).unwrap_or("effectcraft-output")
}

/// Whether Windows treats a path component as a device name (`CON`, `nul.txt`, `COM1.png`).
/// Windows ignores the case, any extension and trailing spaces before it.
fn windows_reserved(component: &str) -> bool {
    let base = component.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || base
            .strip_prefix("COM")
            .or_else(|| base.strip_prefix("LPT"))
            .is_some_and(|n| matches!(n, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "\u{B9}" | "\u{B2}" | "\u{B3}"))
}

/// ZIP entry names for the whole batch, in key order. Strip only the parent shared by every
/// output. The first and last sorted paths bound the common prefix, including for paths
/// containing non-ASCII text. Names are chosen for the whole batch before any split, so every
/// part uses the same names as one archive would.
fn entry_names(files: &Outputs) -> Vec<String> {
    let (Some(first), Some(last)) = (files.keys().next(), files.keys().next_back()) else { return Vec::new() };
    let start = first
        .bytes()
        .zip(last.bytes())
        .take_while(|(a, b)| a == b)
        .enumerate()
        .filter_map(|(i, (byte, _))| matches!(byte, b'/' | b'\\').then_some(i + 1))
        .last()
        .unwrap_or(0);
    let names: Vec<_> = files.keys().map(|path| path[start..].replace('\\', "/")).collect();
    // Mixed roots, aliases and case-insensitive extractors can otherwise
    // collapse different files again. Use one numbered folder per output
    // if the relative names cannot be used together.
    let mut seen = HashSet::new();
    let numbered = names.iter().any(|name| {
        name.len() > u16::MAX as usize
            || craft_zip::has_traversal_component(name)
            // Windows extractors drop a trailing dot or space: `clip.mp4.` would become `clip.mp4`.
            || name.split('/').any(|s| s.is_empty() || s == "." || s.ends_with(['.', ' ']) || windows_reserved(s))
            || !seen.insert(name.to_lowercase())
    });
    // Check after collecting every name. Case folding can put the child
    // before its parent in the original order.
    let numbered = numbered || seen.iter().any(|path| path.match_indices('/').any(|(i, _)| seen.contains(&path[..i])));
    if !numbered {
        return names;
    }
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let leaf = name.rsplit('/').next().and_then(craft_zip::sanitize_path).filter(|s| *s != "." && s.len() <= 255).unwrap_or("output");
            // A device name cannot be a file on Windows either: `CON.png` becomes `_CON.png`.
            if windows_reserved(leaf) { format!("{i:08}/_{leaf}") } else { format!("{i:08}/{leaf}") }
        })
        .collect()
}

fn pack(entries: &[Entry]) -> Result<Vec<u8>, craft_zip::Error> {
    let mut zip = Writer::new();
    for (name, data) in entries {
        zip.add(name, data, Compression::Stored)?;
    }
    zip.finish()
}

/// The archive name for a batch: the first file's stem without its frame number.
fn stem(files: &Outputs) -> String {
    let first = files.keys().next().map_or("", |p| file_name(p));
    let stem = first.rsplit_once('.').map_or(first, |(s, _)| s).trim_end_matches(|c: char| c.is_ascii_digit() || c == '_');
    if stem.is_empty() { "render".to_owned() } else { stem.to_owned() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PartState {
    Ready,
    Offered,
    Failed(String),
    Delivered,
}

/// One download: a lone file, or a ZIP of consecutive entries of its batch.
pub(crate) struct Part {
    pub(crate) name: String,
    /// Released once delivered.
    entries: Vec<Entry>,
    zip: bool,
    pub(crate) files: usize,
    /// The files' size, kept after delivery for display.
    pub(crate) bytes: usize,
    pub(crate) state: PartState,
}

impl Part {
    fn new(entries: Vec<Entry>, zip: bool) -> Self {
        let bytes = entries.iter().map(|(_, d)| d.len()).sum();
        Self { name: String::new(), files: entries.len(), bytes, entries, zip, state: PartState::Ready }
    }

    /// The download's bytes. A lone file is not copied.
    fn payload(&self) -> Result<Cow<'_, [u8]>, String> {
        match (self.zip, self.entries.as_slice()) {
            (false, [(_, data)]) => Ok(Cow::Borrowed(data.as_ref())),
            (false, _) => Err("this part was already downloaded".into()),
            (true, entries) => pack(entries).map(Cow::Owned).map_err(|e| e.to_string()),
        }
    }
}

pub(crate) struct Batch {
    pub(crate) id: u64,
    pub(crate) stem: String,
    pub(crate) parts: Vec<Part>,
}

impl Batch {
    fn offered(&self) -> bool {
        matches!(self.parts.as_slice(), [part] if part.state == PartState::Offered)
    }
}

/// Split a batch into parts of at most `part_bytes`, estimated before packing. Entry order and
/// names match a single archive of the batch.
fn split(files: Outputs, part_bytes: usize) -> Vec<Part> {
    if files.len() == 1 {
        return files
            .into_iter()
            .map(|(path, data)| {
                let name = file_name(&path).to_owned();
                Part { name: name.clone(), ..Part::new(vec![(name, data)], false) }
            })
            .collect();
    }
    let names = entry_names(&files);
    let mut groups: Vec<Vec<Entry>> = Vec::new();
    let mut size = 0usize;
    for (name, data) in names.into_iter().zip(files.into_values()) {
        let cost = data.len().saturating_add(2 * name.len() + ENTRY_OVERHEAD);
        if groups.is_empty() || size.saturating_add(cost) > part_bytes {
            size = ARCHIVE_OVERHEAD;
            groups.push(Vec::new());
        }
        if let Some(group) = groups.last_mut() {
            group.push((name, data));
        }
        size = size.saturating_add(cost);
    }
    groups.into_iter().map(|entries| Part::new(entries, true)).collect()
}

/// Worker messages are ordered by queue item. Rejecting a module must prevent
/// its individual files (or a later module) from turning the same item into a
/// partial success. Start fresh at the next item, even after a worker error.
#[derive(Default)]
pub(crate) struct ItemDelivery {
    refused: bool,
}

impl ItemDelivery {
    pub(crate) fn accept(&mut self, pending: &Deliveries, bytes: usize) -> bool {
        self.refused |= !pending.fits(bytes);
        !self.refused
    }

    pub(crate) fn update(&mut self, update: &mut ItemUpdate, full: impl FnOnce() -> String) {
        if let ItemUpdate::Finished { status, output, timing, .. } = update {
            if self.refused && matches!(status, RenderStatus::Done) {
                *status = RenderStatus::Failed(full());
                *output = None;
                *timing = None;
            }
            self.refused = false;
        }
    }
}

/// Render outputs waiting to download, kept for the session until delivered or dismissed.
pub(crate) struct Deliveries {
    collecting: Outputs,
    retained: usize,
    limit: usize,
    batches: Vec<Batch>,
    next_id: u64,
    part_bytes: usize,
}

impl Deliveries {
    pub(crate) const fn new(part_bytes: usize) -> Self {
        Self { collecting: Outputs::new(), retained: 0, limit: PENDING_BYTES, batches: Vec::new(), next_id: 1, part_bytes }
    }

    /// Collect an output. A path already collected first seals the batch, so the earlier render
    /// keeps its bytes. Returns a part to offer at once.
    #[must_use]
    pub(crate) fn add(&mut self, path: &str, data: Arc<[u8]>) -> Option<(u64, usize)> {
        let offer = if self.collecting.contains_key(path) { self.seal() } else { None };
        self.make_room(data.len());
        self.retained += data.len();
        self.collecting.insert(path.to_owned(), data);
        offer
    }

    /// Seal the collected outputs into a batch. Returns its part when it has only one, to offer at
    /// once; a batch of several parts waits for the user.
    #[must_use]
    pub(crate) fn seal(&mut self) -> Option<(u64, usize)> {
        let files = std::mem::take(&mut self.collecting);
        if files.is_empty() {
            return None;
        }
        let stem = stem(&files);
        let mut parts = split(files, self.part_bytes);
        let n = parts.len();
        if parts.iter().all(|p| p.zip) {
            let width = n.to_string().len();
            for (k, part) in parts.iter_mut().enumerate() {
                part.name = if n == 1 { format!("{stem}.zip") } else { format!("{stem}-part-{:0width$}-of-{n}.zip", k + 1) };
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        self.batches.push(Batch { id, stem, parts });
        (n == 1).then_some((id, 0))
    }

    /// Package and send one part. On success the part releases its bytes, and a batch with
    /// every part delivered goes. On failure the part stays to retry.
    pub(crate) fn deliver(&mut self, id: u64, part: usize, send: impl FnOnce(&str, &[u8]) -> Result<(), String>) -> Result<(), String> {
        self.offer(id, part, false, send)
    }

    /// An automatic browser click can be blocked without throwing. Keep those bytes
    /// for retry until newer outputs need the space.
    pub(crate) fn offer(&mut self, id: u64, part: usize, automatic: bool, send: impl FnOnce(&str, &[u8]) -> Result<(), String>) -> Result<(), String> {
        let Some(b) = self.batches.iter().position(|b| b.id == id) else { return Err("this download was dismissed".into()) };
        let Some(p) = self.batches[b].parts.get_mut(part) else { return Err("no such part".into()) };
        if p.state == PartState::Delivered {
            return Ok(());
        }
        let result = p.payload().and_then(|bytes| send(&p.name, &bytes));
        match &result {
            Ok(()) if automatic => p.state = PartState::Offered,
            Ok(()) => {
                self.retained -= p.bytes;
                p.state = PartState::Delivered;
                p.entries = Vec::new();
                if self.batches[b].parts.iter().all(|p| p.state == PartState::Delivered) {
                    self.batches.remove(b);
                }
            }
            Err(e) => p.state = PartState::Failed(e.clone()),
        }
        result
    }

    /// Forget a batch and release its bytes.
    pub(crate) fn dismiss(&mut self, id: u64) {
        if let Some(i) = self.batches.iter().position(|b| b.id == id) {
            for p in self.batches.remove(i).parts {
                if p.state != PartState::Delivered {
                    self.retained -= p.bytes;
                }
            }
        }
    }

    /// Batches with a part still to download.
    pub(crate) fn batches(&self) -> &[Batch] {
        &self.batches
    }

    /// Count unflushed files too. A later write of the same path needs its own bytes.
    pub(crate) fn retained_bytes(&self) -> usize {
        self.retained
    }

    /// Whether Render Downloads must show. An offered batch counts: the browser may have
    /// silently blocked its automatic click, and the window's Retry is the only way back.
    /// Offered bytes still stay out of [`Self::pending_bytes`], so they cannot fill the limit.
    pub(crate) fn needs_window(&self) -> bool {
        !self.batches.is_empty()
    }

    // Automatic offers are single-part batches in creation order.
    fn make_room(&mut self, bytes: usize) {
        let remaining = self.limit.saturating_sub(bytes);
        if self.retained > remaining {
            self.batches.retain(|batch| {
                if self.retained > remaining && batch.offered() {
                    self.retained -= batch.parts[0].bytes;
                    return false;
                }
                true
            });
        }
    }

    pub(crate) fn pending_bytes(&self) -> usize {
        let offered: usize = self.batches.iter().filter(|batch| batch.offered()).map(|batch| batch.parts[0].bytes).sum();
        self.retained_bytes() - offered
    }

    /// A strict module is admitted in one step, before copying any file into the tab.
    pub(crate) fn fits(&self, bytes: usize) -> bool {
        bytes <= self.limit.saturating_sub(self.pending_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_zip::{Archive, Limits};
    use effectcraft_engine::project::render_queue::sequence_path;

    fn archive(files: &Outputs) -> Vec<u8> {
        let entries: Vec<_> = entry_names(files).into_iter().zip(files.values().cloned()).collect();
        pack(&entries).unwrap()
    }

    fn names(bytes: &[u8]) -> Vec<String> {
        Archive::open(bytes, Limits { max_entries: 1 << 20, max_total_bytes: 1 << 30 }).unwrap().names().map(Cow::into_owned).collect()
    }

    /// Deliver every part and return each download's name and bytes.
    fn deliver_all(d: &mut Deliveries, id: u64) -> Vec<(String, Vec<u8>)> {
        let n = d.batches().iter().find(|b| b.id == id).map_or(0, |b| b.parts.len());
        let mut sent = Vec::new();
        for k in 0..n {
            d.deliver(id, k, |name, bytes| {
                sent.push((name.to_owned(), bytes.to_vec()));
                Ok(())
            })
            .unwrap();
        }
        sent
    }

    #[test]
    fn frame_numbers_in_folders_survive_packaging() {
        let frames = (1..=2u8).map(|i| (sequence_path("/take/[####]/frame.png", i.into()), Arc::from([i]))).collect();
        let bytes = archive(&frames);
        let mut zip = Archive::open(&bytes, Limits { max_entries: 2, max_total_bytes: 2 }).unwrap();
        assert_eq!(zip.len(), 2);
        assert_eq!(zip.read("0001/frame.png", 1).unwrap(), Some(vec![1]));
        assert_eq!(zip.read("0002/frame.png", 1).unwrap(), Some(vec![2]));
    }

    #[test]
    fn mixed_roots_and_aliases_still_deliver_every_file() {
        let frames =
            ["/A/shot.png", "a/shot.png", r"a\shot.png", "../shot.png"].into_iter().enumerate().map(|(i, p)| (p.to_owned(), Arc::from([i as u8]))).collect();
        let bytes = archive(&frames);
        let mut zip = Archive::open(&bytes, Limits { max_entries: 4, max_total_bytes: 4 }).unwrap();
        assert_eq!(zip.len(), frames.len());
        for (i, data) in frames.values().enumerate() {
            assert_eq!(zip.read(&format!("{i:08}/shot.png"), 1).unwrap().as_deref(), Some(data.as_ref()));
        }
    }

    #[test]
    fn a_file_and_a_directory_with_the_same_name_extract_separately() {
        for parent in ["shot.mp4", "SHOT.MP4"] {
            let frames = Outputs::from([("/out/shot.mp4".to_owned(), Arc::from([1])), (format!("/out/{parent}/frame.mp4"), Arc::from([2]))]);
            let bytes = archive(&frames);
            let mut zip = Archive::open(&bytes, Limits { max_entries: 2, max_total_bytes: 2 }).unwrap();
            for (i, (path, data)) in frames.iter().enumerate() {
                let leaf = path.rsplit('/').next().unwrap();
                assert_eq!(zip.read(&format!("{i:08}/{leaf}"), 1).unwrap().as_deref(), Some(data.as_ref()));
            }
        }
    }

    #[test]
    fn a_folder_that_differs_only_by_a_trailing_dot_or_space_extracts_separately() {
        for parent in ["shot.mp4.", "shot.mp4 "] {
            let frames = Outputs::from([("/out/shot.mp4".to_owned(), Arc::from([1])), (format!("/out/{parent}/frame.mp4"), Arc::from([2]))]);
            let bytes = archive(&frames);
            assert_eq!(names(&bytes), ["00000000/shot.mp4", "00000001/frame.mp4"], "{parent:?}");
        }
    }

    #[test]
    fn a_long_sequence_keeps_the_last_frame_past_the_zip32_count_limit() {
        let frames = (0..=u16::MAX).map(|i| (format!("frames/{i:05}.png"), Arc::from(i.to_le_bytes()))).collect();
        let bytes = archive(&frames);
        let mut zip = Archive::open(&bytes, Limits { max_entries: 65_536, max_total_bytes: 131_072 }).unwrap();
        assert_eq!(zip.len(), frames.len());
        assert_eq!(zip.read("65535.png", 2).unwrap(), Some(vec![255, 255]));
    }

    #[test]
    fn a_small_sequence_is_offered_at_once_as_one_zip() {
        let mut d = Deliveries::new(PART_BYTES);
        for i in 1..=3u8 {
            assert_eq!(d.add(&format!("/out/shot_{i:04}.png"), Arc::from([i])), None);
        }
        let (id, part) = d.seal().expect("one part is offered at once");
        assert_eq!(d.batches()[0].stem, "shot");
        assert_eq!(d.batches()[0].parts[part].files, 3);
        let mut sent = Vec::new();
        d.deliver(id, part, |name, bytes| {
            sent.push((name.to_owned(), bytes.to_vec()));
            Ok(())
        })
        .unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "shot.zip");
        assert_eq!(names(&sent[0].1), ["shot_0001.png", "shot_0002.png", "shot_0003.png"]);
        assert!(d.batches().is_empty(), "a delivered batch is released");
    }

    #[test]
    fn a_large_sequence_waits_in_bounded_parts_with_every_frame_name() {
        let part_bytes = 4096;
        let mut files: Outputs = (0..40u16).map(|i| (format!("/take/{i:04}/frame.png"), Arc::from(vec![i as u8; 100 + 37 * usize::from(i)]))).collect();
        // A file larger than a part gets a part of its own.
        files.insert("/take/0020/frame.png".into(), Arc::from(vec![7; part_bytes * 2]));
        let whole = names(&archive(&files));
        let mut d = Deliveries::new(part_bytes);
        for (path, data) in &files {
            assert_eq!(d.add(path, data.clone()), None);
        }
        assert_eq!(d.seal(), None, "several parts wait for the user");
        let id = d.batches()[0].id;
        assert!(d.batches()[0].parts.len() > 2);
        let sent = deliver_all(&mut d, id);
        let mut joined = Vec::new();
        for (k, (name, bytes)) in sent.iter().enumerate() {
            assert!(name.starts_with("frame-part-") && name.ends_with(&format!("-of-{}.zip", sent.len())), "{name}");
            let part = names(bytes);
            assert!(bytes.len() <= part_bytes || part.len() == 1, "part {k} has {} bytes in {} files", bytes.len(), part.len());
            joined.extend(part);
        }
        assert_eq!(joined, whole, "parts keep the single archive's names and order");
        assert!(d.batches().is_empty());
    }

    #[test]
    fn windows_reserved_components_use_numbered_folders() {
        let frames: Outputs = (1..=2u8).map(|i| (sequence_path("/out/[####]/CON/frame.png", i.into()), Arc::from([i]))).collect();
        assert_eq!(names(&archive(&frames)), ["00000000/frame.png", "00000001/frame.png"]);
        let leaves: Outputs =
            [("/out/a/nul.txt", 1u8), ("/out/b/Com1.png", 2), ("/out/c/LPT3.log", 3)].into_iter().map(|(p, i)| (p.to_owned(), Arc::from([i]))).collect();
        assert_eq!(names(&archive(&leaves)), ["00000000/_nul.txt", "00000001/_Com1.png", "00000002/_LPT3.log"]);
        for ok in ["CONSOLE", "COM10", "LPT", "frame", "console.png", "com.png", "0001"] {
            assert!(!windows_reserved(ok), "{ok}");
        }
        for bad in ["con", "CON.tar.gz", "aux .png", "COM0", "lpt9.txt", "lpt\u{B9}", "CONIN$"] {
            assert!(windows_reserved(bad), "{bad}");
        }
    }

    #[test]
    fn numbered_folders_count_across_the_whole_batch() {
        let mut d = Deliveries::new(512);
        let paths = ["/A/shot.png", "/a/shot.png", "/b/shot.png", "/c/SHOT.png", "/c/shot.png"];
        for p in paths {
            let _ = d.add(p, Arc::from(vec![1; 200]));
        }
        let _ = d.seal();
        let id = d.batches()[0].id;
        let joined: Vec<_> = deliver_all(&mut d, id).iter().flat_map(|(_, b)| names(b)).collect();
        assert_eq!(joined, (0..paths.len()).map(|i| format!("{i:08}/{}", file_name(paths[i]))).collect::<Vec<_>>());
    }

    #[test]
    fn a_failed_part_stays_to_retry_and_others_still_deliver() {
        let mut d = Deliveries::new(1024);
        for i in 0..6u8 {
            let _ = d.add(&format!("/f/{i}.png"), Arc::from(vec![i; 600]));
        }
        let _ = d.seal();
        let id = d.batches()[0].id;
        let before = d.retained_bytes();
        assert_eq!(d.deliver(id, 1, |_, _| Err("blocked".into())), Err("blocked".into()));
        assert_eq!(d.batches()[0].parts[1].state, PartState::Failed("blocked".into()));
        assert_eq!(d.retained_bytes(), before, "a failed part keeps its bytes");
        d.deliver(id, 0, |_, _| Ok(())).unwrap();
        assert!(d.retained_bytes() < before, "a delivered part releases its bytes");
        let mut retried = None;
        d.deliver(id, 1, |_, b| {
            retried = Some(names(b));
            Ok(())
        })
        .unwrap();
        assert_eq!(retried.unwrap(), ["1.png"]);
        assert_eq!(d.batches().len(), 1, "undelivered parts keep the batch");
        d.dismiss(id);
        assert!(d.batches().is_empty());
        assert_eq!(d.retained_bytes(), 0);
        assert!(d.deliver(id, 2, |_, _| Ok(())).is_err());
    }

    #[test]
    fn a_refused_module_keeps_every_frame_out_and_fails_only_its_item() {
        let mut d = Deliveries::new(PART_BYTES);
        let _ = d.add("earlier", Arc::from([7]));
        let (earlier, _) = d.seal().unwrap();
        let mut item = ItemDelivery::default();
        assert!(!item.accept(&d, PENDING_BYTES));
        assert!(!item.accept(&d, 1), "even the first small frame must stay out");
        d.dismiss(earlier);
        assert!(!item.accept(&d, 1), "later modules cannot rescue a refused item");
        let done =
            |id| ItemUpdate::Finished { id, status: RenderStatus::Done, seconds: 1.0, output: Some("new".into()), reused_exr_frames: false, timing: None };
        let mut first = done(1);
        item.update(&mut first, || "full".into());
        assert!(matches!(first, ItemUpdate::Finished { status: RenderStatus::Failed(_), output: None, .. }));
        assert!(item.accept(&d, PENDING_BYTES));
        let mut second = done(2);
        item.update(&mut second, || "full".into());
        assert!(matches!(second, ItemUpdate::Finished { status: RenderStatus::Done, output: Some(_), .. }));
    }

    #[test]
    fn the_pending_budget_counts_repeated_paths_and_releases_only_delivered_or_dismissed_bytes() {
        let mut d = Deliveries::new(PART_BYTES);
        let _ = d.add("/out/a", Arc::from([1, 2]));
        assert_eq!(d.retained_bytes(), 2, "even before a flush");
        let (id, part) = d.seal().unwrap();
        assert!(d.deliver(id, part, |_, _| Err("offline".into())).is_err());
        let _ = d.add("/out/a", Arc::from([3, 4]));
        assert_eq!(d.retained_bytes(), 4);
        assert!(d.fits(PENDING_BYTES - 4));
        assert!(!d.fits(PENDING_BYTES - 3));
        assert!(!d.fits(usize::MAX));
        let (second, _) = d.seal().unwrap();
        d.deliver(id, part, |_, bytes| {
            assert_eq!(bytes, [1, 2]);
            Ok(())
        })
        .unwrap();
        assert_eq!(d.retained_bytes(), 2);
        assert!(d.fits(PENDING_BYTES - 2));
        d.dismiss(second);
        assert!(d.fits(PENDING_BYTES));
        assert_eq!(d.retained_bytes(), 0);
    }

    #[test]
    fn a_failed_single_file_is_retried_with_its_own_bytes_after_a_later_render_to_the_same_path() {
        let mut d = Deliveries::new(PART_BYTES);
        let _ = d.add("/out/movie.mp4", Arc::from([1]));
        let (first, part) = d.seal().unwrap();
        assert!(d.deliver(first, part, |_, _| Err("no body".into())).is_err());
        let _ = d.add("/out/movie.mp4", Arc::from([2]));
        let (second, _) = d.seal().unwrap();
        let mut got = Vec::new();
        for id in [first, second] {
            d.deliver(id, 0, |name, b| {
                got.push((name.to_owned(), b.to_vec()));
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(got, [("movie.mp4".to_owned(), vec![1]), ("movie.mp4".to_owned(), vec![2])]);
    }

    #[test]
    fn a_repeated_path_before_a_flush_seals_the_earlier_render() {
        let mut d = Deliveries::new(PART_BYTES);
        assert_eq!(d.add("/out/a.png", Arc::from([1])), None);
        let offered = d.add("/out/a.png", Arc::from([2])).expect("the earlier render is sealed");
        let mut got = Vec::new();
        d.deliver(offered.0, offered.1, |_, b| {
            got.push(b.to_vec());
            Ok(())
        })
        .unwrap();
        let (id, part) = d.seal().unwrap();
        d.deliver(id, part, |_, b| {
            got.push(b.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(got, [vec![1], vec![2]]);
    }

    #[test]
    fn automatic_offers_yield_space_oldest_first_without_evicting_failures() {
        let mut d = Deliveries::new(PART_BYTES);
        d.limit = 3;
        for byte in [1, 2, 3] {
            assert!(d.fits(2));
            let _ = d.add("clip", Arc::from([byte; 2]));
            let (id, part) = d.seal().unwrap();
            d.offer(id, part, true, |_, _| Ok(())).unwrap();
            assert!(d.needs_window(), "an offered download keeps its Retry window");
            assert_eq!(d.retained_bytes(), 2);
        }
        let last = d.batches()[0].id;
        assert_eq!(deliver_all(&mut d, last)[0].1, [3, 3]);

        for byte in [4, 5, 6] {
            let _ = d.add("clip", Arc::from([byte]));
            let (id, part) = d.seal().unwrap();
            d.offer(id, part, true, |_, _| Ok(())).unwrap();
        }
        let first = d.batches()[0].id;
        assert!(d.deliver(first, 0, |_, _| Err("blocked".into())).is_err());
        assert!(d.needs_window());
        assert!(!d.fits(d.limit));
        assert!(d.fits(d.limit - 1));
        let _ = d.add("clip", Arc::from([7]));
        assert_eq!(deliver_all(&mut d, first)[0].1, [4]);
        let last = d.batches()[0].id;
        assert_eq!(deliver_all(&mut d, last)[0].1, [6]);
    }

    #[test]
    fn a_blocked_automatic_download_keeps_its_retry_window() {
        // The browser can silently block the automatic click while `offer` reports success.
        // The single offered batch must still show Render Downloads, or Retry is unreachable.
        let mut d = Deliveries::new(1024);
        assert!(!d.needs_window());
        let _ = d.add("/clip.mp4", Arc::from([42]));
        let (id, index) = d.seal().unwrap();
        d.offer(id, index, true, |_, _| Ok(())).unwrap();
        assert_eq!(d.batches()[0].parts[index].state, PartState::Offered);
        assert!(d.needs_window(), "offered-only batch must keep the Retry window reachable");
        // Offered bytes stay out of the pending limit, but are still retained for Retry.
        assert_eq!(d.pending_bytes(), 0);
        assert_eq!(d.retained_bytes(), 1);
        assert!(d.fits(PENDING_BYTES));
        d.dismiss(id);
        assert!(!d.needs_window());
        assert_eq!(d.retained_bytes(), 0);
    }

    #[test]
    fn an_automatic_download_can_be_retried_even_if_the_browser_reported_success() {
        let mut d = Deliveries::new(1024);
        assert!(d.add("/clip.mp4", Arc::from([42])).is_none());
        let (id, index) = d.seal().unwrap();
        d.offer(id, index, true, |_, _| Ok(())).unwrap();
        assert_eq!(d.retained_bytes(), 1);
        assert_eq!(d.batches()[0].parts[index].state, PartState::Offered);
        d.deliver(id, index, |_, data| {
            assert_eq!(data, &[42]);
            Ok(())
        })
        .unwrap();
        assert_eq!(d.retained_bytes(), 0);
        assert!(d.batches().is_empty());
        assert!(!d.needs_window());
    }
}
