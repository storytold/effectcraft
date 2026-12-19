//! A minimal stored (uncompressed) `.zip` writer for the render download.
//!
//! Plain PKWARE APPNOTE 6.3 records: no data descriptors and no ZIP64, so an archive needs at
//! most 65 535 entries and every size and offset must fit in 32 bits. A render beyond that is
//! refused with an error instead of writing an archive whose counts and offsets wrapped.

use std::sync::Arc;

fn too_big(what: &str) -> String {
    format!("the render is too large for a .zip download ({what})")
}

/// A `.zip` with the files stored uncompressed, or an error when it would not fit the classic
/// (non-ZIP64) format: more than 65 535 entries, a name over 65 535 bytes, or more than 4 GiB.
pub fn zip_store(entries: &[(String, Arc<[u8]>)]) -> Result<Vec<u8>, String> {
    let count = u16::try_from(entries.len()).map_err(|_| too_big("more than 65535 files"))?;
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let crc = crc32fast::hash(data);
        let n = u32::try_from(data.len()).map_err(|_| too_big("a file over 4 GiB"))?;
        let off = u32::try_from(out.len()).map_err(|_| too_big("more than 4 GiB in total"))?;
        let name_len = u16::try_from(name.len()).map_err(|_| too_big("a file name over 65535 bytes"))?;
        let common = |v: &mut Vec<u8>| {
            v.extend_from_slice(&20u16.to_le_bytes()); // version needed
            v.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8 names
            v.extend_from_slice(&0u16.to_le_bytes()); // stored
            v.extend_from_slice(&0u16.to_le_bytes()); // time
            v.extend_from_slice(&0x21u16.to_le_bytes()); // date: 1980-01-01
            v.extend_from_slice(&crc.to_le_bytes());
            v.extend_from_slice(&n.to_le_bytes());
            v.extend_from_slice(&n.to_le_bytes());
            v.extend_from_slice(&name_len.to_le_bytes());
            v.extend_from_slice(&0u16.to_le_bytes()); // extra
        };
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        common(&mut out);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        common(&mut central);
        central.extend_from_slice(&[0; 6]); // comment len, disk, internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&off.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_off = u32::try_from(out.len()).map_err(|_| too_big("more than 4 GiB in total"))?;
    let cd_len = u32::try_from(central.len()).map_err(|_| too_big("the directory is over 4 GiB"))?;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]); // disk numbers
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, data: &[u8]) -> (String, Arc<[u8]>) {
        (name.to_string(), Arc::from(data))
    }

    fn u16_at(b: &[u8], i: usize) -> u16 {
        u16::from_le_bytes([b[i], b[i + 1]])
    }

    #[test]
    fn small_archive_has_matching_end_record() {
        let zip = zip_store(&[entry("a.txt", b"hello"), entry("b.txt", b"xy")]).unwrap_or_default();
        let end = zip.len() - 22;
        assert_eq!(&zip[end..end + 4], &0x0605_4b50u32.to_le_bytes());
        assert_eq!(u16_at(&zip, end + 8), 2);
        assert_eq!(u16_at(&zip, end + 10), 2);
    }

    #[test]
    fn more_than_65535_entries_is_refused() {
        let empty: Arc<[u8]> = Arc::from(&b""[..]);
        let entries: Vec<(String, Arc<[u8]>)> = (0..65_536).map(|i| (format!("f{i}"), empty.clone())).collect();
        assert!(zip_store(&entries).is_err());
        assert!(zip_store(&entries[..65_535]).is_ok());
    }
}
