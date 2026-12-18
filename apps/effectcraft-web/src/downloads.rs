//! Browser render downloads. Preserve frame numbers even when they are in a folder.
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use craft_zip::{Compression, Writer};

pub(crate) type Outputs = BTreeMap<String, Arc<[u8]>>;

/// Strip only the parent shared by every output. The first and last sorted
/// paths bound the common prefix, including for paths containing non-ASCII text.
pub(crate) fn archive(files: &Outputs) -> Result<Vec<u8>, craft_zip::Error> {
    let mut zip = Writer::new();
    let (Some(first), Some(last)) = (files.keys().next(), files.keys().next_back()) else { return zip.finish() };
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
            || name.split('/').any(|s| s.is_empty() || s == ".")
            || !seen.insert(name.to_lowercase())
    });
    // Check after collecting every name. Case folding can put the child
    // before its parent in the original order.
    let numbered = numbered || seen.iter().any(|path| path.match_indices('/').any(|(i, _)| seen.contains(&path[..i])));
    for (i, (mut name, data)) in names.into_iter().zip(files.values()).enumerate() {
        if numbered {
            let leaf = name.rsplit('/').next().and_then(craft_zip::sanitize_path).filter(|s| *s != "." && s.len() <= 255).unwrap_or("output");
            name = format!("{i:08}/{leaf}");
        }
        zip.add(&name, data, Compression::Stored)?;
    }
    zip.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_zip::{Archive, Limits};
    use effectcraft_engine::project::render_queue::sequence_path;

    #[test]
    fn frame_numbers_in_folders_survive_packaging() {
        let frames = (1..=2u8).map(|i| (sequence_path("/take/[####]/frame.png", i.into()), Arc::from([i]))).collect();
        let bytes = archive(&frames).unwrap();
        let mut zip = Archive::open(&bytes, Limits { max_entries: 2, max_total_bytes: 2 }).unwrap();
        assert_eq!(zip.len(), 2);
        assert_eq!(zip.read("0001/frame.png", 1).unwrap(), Some(vec![1]));
        assert_eq!(zip.read("0002/frame.png", 1).unwrap(), Some(vec![2]));
    }

    #[test]
    fn mixed_roots_and_aliases_still_deliver_every_file() {
        let frames =
            ["/A/shot.png", "a/shot.png", r"a\shot.png", "../shot.png"].into_iter().enumerate().map(|(i, p)| (p.to_owned(), Arc::from([i as u8]))).collect();
        let bytes = archive(&frames).unwrap();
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
            let bytes = archive(&frames).unwrap();
            let mut zip = Archive::open(&bytes, Limits { max_entries: 2, max_total_bytes: 2 }).unwrap();
            for (i, (path, data)) in frames.iter().enumerate() {
                let leaf = path.rsplit('/').next().unwrap();
                assert_eq!(zip.read(&format!("{i:08}/{leaf}"), 1).unwrap().as_deref(), Some(data.as_ref()));
            }
        }
    }

    #[test]
    fn a_long_sequence_keeps_the_last_frame_past_the_zip32_count_limit() {
        let frames = (0..=u16::MAX).map(|i| (format!("frames/{i:05}.png"), Arc::from(i.to_le_bytes()))).collect();
        let bytes = archive(&frames).unwrap();
        let mut zip = Archive::open(&bytes, Limits { max_entries: 65_536, max_total_bytes: 131_072 }).unwrap();
        assert_eq!(zip.len(), frames.len());
        assert_eq!(zip.read("65535.png", 2).unwrap(), Some(vec![255, 255]));
    }
}
