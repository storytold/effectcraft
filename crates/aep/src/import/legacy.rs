//! The older footage alias record: `Pin /LIST Alas/alas` holds a binary record instead of the
//! JSON string newer files store in `Als2/alas` (#4503). The typed view only reads the JSON, so
//! the path (and the sequence flag and naming) of such an item are read here from the raw chunks.

use crate::{Item, SequenceInfo};

/// What the older binary alias of a footage item stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LegacyAlias {
    /// The stored path, NUL-terminated in the record. For a sequence, its folder.
    pub path: String,
    /// The file type is `ff ff ff fe`: the item is an image sequence.
    pub is_sequence: bool,
    /// The file name before the frame number (`pfix`), empty when not stored.
    prefix: String,
    /// The file name after the frame number (`sfix`), empty when not stored.
    suffix: String,
    /// Whether a `pfix` or `sfix` chunk was read at all.
    naming: bool,
    /// The `sspc` numbering (first frame, last frame, digits); absent when `sspc` is.
    start: Option<u32>,
    end: Option<u32>,
    digits: Option<u32>,
}

impl LegacyAlias {
    /// The sequence's naming and numbering, or `None` for a still, or a sequence whose naming or
    /// numbering was not stored (then the import reports it and links the folder).
    pub fn sequence_info(&self) -> Option<SequenceInfo> {
        if !(self.is_sequence && self.naming) {
            return None;
        }
        Some(SequenceInfo {
            prefix: self.prefix.clone(),
            suffix: self.suffix.clone(),
            start: self.start?,
            end: self.end?,
            digits: self.digits?,
            files: Vec::new(),
        })
        // Recorded zeros are After Effects' "not stored": no frame name is invented from them.
        .filter(|s| s.digits > 0 && s.end >= s.start)
    }
}

/// The older binary alias of `item`, or `None` when it has the newer JSON `Als2` alias (or no
/// footage alias at all).
pub(crate) fn legacy_alias(item: &Item<'_, '_>) -> Option<LegacyAlias> {
    let pin = item.chunk().child_list(b"Pin ")?;
    if pin.child_list(b"Als2").is_some() {
        return None;
    }
    let body = pin.child_list(b"Alas")?.child(b"alas")?.bytes()?;
    // `01 00 00 0d`, the file type (4), four zero bytes, the path length including the NUL as a
    // little-endian u16, the NUL-terminated path, then `01 1d`.
    let file_type = body.get(4..8)?;
    let len = usize::from(u16::from_le_bytes(body.get(12..14)?.try_into().ok()?));
    let path = body.get(14..14_usize.checked_add(len)?)?;
    let path = path.split(|b| *b == 0).next().unwrap_or(path);
    let path = String::from_utf8_lossy(path);
    let path = windows_path(&path).to_string();
    let is_sequence = file_type == [0xff, 0xff, 0xff, 0xfe].as_slice();
    // The naming sits between the alias and the `opti`, as with `Als2`.
    let mut prefix = String::new();
    let mut suffix = String::new();
    let mut naming = false;
    if let Some(after) = pin.children().position(|c| c.is_list(b"Alas")) {
        for c in pin.children().skip(after.saturating_add(1)).take_while(|c| !c.is(b"opti")) {
            let slot = if c.is(b"pfix") {
                &mut prefix
            } else if c.is(b"sfix") {
                &mut suffix
            } else {
                continue;
            };
            if let Some(bytes) = c.bytes() {
                *slot = text(bytes);
                naming = true;
            }
        }
    }
    let sspc = pin.child(b"sspc").and_then(|c| c.bytes());
    Some(LegacyAlias {
        path,
        is_sequence,
        prefix,
        suffix,
        naming,
        start: sspc.and_then(|b| be_u32(b, 172)),
        end: sspc.and_then(|b| be_u32(b, 176)),
        digits: sspc.and_then(|b| be_u32(b, 180)),
    })
}

/// The text of a NUL-terminated chunk body.
fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// `path` without the backslash Windows records put before the drive letter (`\E:\...`). The
/// check keys on the `:` byte, so it is the same on every host.
fn windows_path(path: &str) -> &str {
    match path.strip_prefix('\\') {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest,
        _ => path,
    }
}

/// The big-endian `u32` at `at`.
fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..at.checked_add(4)?)?.try_into().ok().map(u32::from_be_bytes)
}

#[cfg(test)]
mod tests {
    use super::windows_path;

    #[test]
    fn a_windows_drive_prefix_is_stripped_but_a_unc_path_is_not() {
        assert_eq!(windows_path("\\E:\\x\\art.png"), "E:\\x\\art.png");
        assert_eq!(windows_path("E:\\x\\art.png"), "E:\\x\\art.png");
        assert_eq!(windows_path("\\server\\share\\a.png"), "\\server\\share\\a.png");
    }
}
