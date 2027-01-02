//! The frame exchange file: pixels shared between EffectCraft and a helper without going
//! through the control pipe. EffectCraft creates it (in `/dev/shm` when there is one, else the temp folder as a
//! Windows temporary file, so it stays in memory) and both sides read and write it at the offsets the
//! messages name, with plain file I/O. A helper may map the file instead ([`set_mapper`]: shared
//! memory, a 4K frame costs one copy instead of a ~30 ms file write or read); mapping needs
//! `unsafe`, which EffectCraft's crates don't use, so the helper brings its own.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::DerefMut;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::protocol::ImageRef;

/// A writable view of a whole file (a memory mapping).
pub type Mapping = Box<dyn DerefMut<Target = [u8]> + Send>;

/// Maps a file into memory; `None` when it can't.
pub type Mapper = fn(&File) -> Option<Mapping>;

static MAPPER: OnceLock<Mapper> = OnceLock::new();

/// Map exchange files with `mapper` in this process (a helper calls it once at start). The
/// mapper must keep the file's bytes shared with other processes that have it open.
pub fn set_mapper(mapper: Mapper) {
    let _ = MAPPER.set(mapper);
}

/// Bytes per write call to the exchange file.
const WRITE_CHUNK: usize = 4 << 20;

/// An open frame exchange file.
pub struct Exchange {
    file: File,
    path: PathBuf,
    /// Remove the file when dropped (the side that created it).
    owned: bool,
    /// The file mapped into memory; `None` before the first image, while a helper renders into
    /// it ([`Exchange::take_frame`]) or where mapping failed.
    map: Option<Mapping>,
}

/// An image inside the mapped exchange file, taken out of it so a helper renders in place.
pub struct MappedFrame {
    map: Mapping,
    start: usize,
    len: usize,
}

impl MappedFrame {
    /// The image's pixels, in the shared mapping.
    pub fn pixels(&mut self) -> &mut [[f32; 4]] {
        // Checked when taken: in bounds and aligned.
        self.map.get_mut(self.start..self.start + self.len).and_then(|b| bytemuck::try_cast_slice_mut(b).ok()).unwrap_or_default()
    }
}

/// Map the exchange file, where a mapper was set.
fn map(file: &File) -> Option<Mapping> {
    MAPPER.get().and_then(|m| m(file))
}

impl Exchange {
    /// Create a new, empty exchange file (EffectCraft's side).
    pub fn create() -> std::io::Result<Exchange> {
        static N: AtomicU64 = AtomicU64::new(0);
        let shm = Path::new("/dev/shm");
        let dir = if cfg!(target_os = "linux") && shm.is_dir() { shm.to_path_buf() } else { std::env::temp_dir() };
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        let path = dir.join(format!("effectcraft-helper-{}-{}-{nanos}.frames", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create_new(true);
        // Frames are the user's pixels and /dev/shm is shared: only this user may read them
        // (the helper runs as the same user).
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        // FILE_ATTRIBUTE_TEMPORARY: Windows keeps the pages in memory instead of writing every
        // frame out to disk (the Windows counterpart of /dev/shm).
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::attributes(&mut opts, 0x100);
        let file = opts.open(&path)?;
        Ok(Exchange { file, path, owned: true, map: None })
    }

    /// Open an exchange file EffectCraft created (the helper's side).
    pub fn open(path: &Path) -> std::io::Result<Exchange> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        Ok(Exchange { file, path: path.to_path_buf(), owned: false, map: None })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Remove the file's name once both sides have it open (Unix keeps the open file usable),
    /// so nothing is left behind if either side dies.
    pub fn unlink(&mut self) {
        if cfg!(unix) && self.owned && std::fs::remove_file(&self.path).is_ok() {
            self.owned = false;
        }
    }

    /// A mapping of the whole file that covers `at` (the file grows to cover it).
    fn take_map(&mut self, at: &ImageRef) -> Option<Mapping> {
        MAPPER.get()?;
        let end = at.offset.checked_add(u64::try_from(at.pixels()?.checked_mul(16)?).ok()?)?;
        if self.map.as_ref().is_some_and(|m| m.len() as u64 >= end) {
            return self.map.take();
        }
        self.map = None;
        if self.file.metadata().ok()?.len() < end {
            self.file.set_len(end).ok()?;
        }
        map(&self.file)
    }

    /// The image `at` describes, inside the mapping, taken out of the exchange (reads and
    /// writes meanwhile map the file again or use file I/O). Give it back with
    /// [`Exchange::put_back`]. `None` where the file can't be mapped.
    pub fn take_frame(&mut self, at: &ImageRef) -> Option<MappedFrame> {
        let mut map = self.take_map(at)?;
        let start = usize::try_from(at.offset).ok()?;
        let len = at.pixels()?.checked_mul(16)?;
        let ok = map.get_mut(start..start.checked_add(len)?).is_some_and(|b| bytemuck::try_cast_slice_mut::<u8, [f32; 4]>(b).is_ok());
        if !ok {
            self.map = Some(map);
            return None;
        }
        Some(MappedFrame { map, start, len })
    }

    /// Return a frame [`Exchange::take_frame`] took: its pixels are in the file.
    pub fn put_back(&mut self, frame: MappedFrame) {
        self.map = Some(frame.map);
    }

    /// Write `pixels` as the image `at` describes.
    pub fn write(&mut self, at: &ImageRef, pixels: &[[f32; 4]]) -> Result<(), String> {
        if at.pixels() != Some(pixels.len()) {
            return Err(format!("image is {}×{} but has {} pixels", at.width, at.height, pixels.len()));
        }
        if let Some(mut f) = self.take_frame(at) {
            f.pixels().copy_from_slice(pixels);
            self.put_back(f);
            return Ok(());
        }
        self.file.seek(SeekFrom::Start(at.offset)).map_err(io)?;
        // Windows writes one huge call (130 MB at 4K) ~3x slower than the same bytes in 4 MB pieces.
        let bytes: &[u8] = bytemuck::cast_slice(pixels);
        bytes.chunks(WRITE_CHUNK).try_for_each(|c| self.file.write_all(c)).map_err(io)
    }

    /// Read the image `at` describes into `out` (which must have its size).
    pub fn read_into(&mut self, at: &ImageRef, out: &mut [[f32; 4]]) -> Result<(), String> {
        if at.pixels() != Some(out.len()) {
            return Err(format!("image is {}×{} but the buffer has {} pixels", at.width, at.height, out.len()));
        }
        if let Some(mut f) = self.take_frame(at) {
            out.copy_from_slice(f.pixels());
            self.put_back(f);
            return Ok(());
        }
        self.file.seek(SeekFrom::Start(at.offset)).map_err(io)?;
        self.file.read_exact(bytemuck::cast_slice_mut(out)).map_err(io)
    }

    /// Read the image `at` describes.
    pub fn read(&mut self, at: &ImageRef) -> Result<Vec<[f32; 4]>, String> {
        let n = at.pixels().ok_or_else(|| format!("image {}×{} is too large", at.width, at.height))?;
        let mut out = vec![[0.0f32; 4]; n];
        self.read_into(at, &mut out)?;
        Ok(out)
    }
}

fn io(e: std::io::Error) -> String {
    format!("frame exchange: {e}")
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.map = None;
        if self.owned {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_see_the_same_pixels() {
        let mut a = Exchange::create().unwrap();
        let mut b = Exchange::open(a.path()).unwrap();
        // Owner-only: frames are the user's pixels and /dev/shm is shared.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(a.path()).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let at = ImageRef { offset: 64, width: 2, height: 1, origin: [0.0; 2], scale: 1.0 };
        a.write(&at, &[[0.1, 0.2, 0.3, 0.4], [1.0, 2.0, 3.0, 4.0]]).unwrap();
        assert_eq!(b.read(&at).unwrap()[1], [1.0, 2.0, 3.0, 4.0]);
        assert!(b.write(&at, &[[0.0; 4]]).is_err(), "size mismatch is an error");
        let p = a.path().to_path_buf();
        a.unlink();
        drop(a);
        drop(b);
        assert!(!p.exists());
    }

    #[test]
    fn an_image_larger_than_one_write_chunk_arrives_whole() {
        let mut a = Exchange::create().unwrap();
        let mut b = Exchange::open(a.path()).unwrap();
        // 600×1000 px = 9.6 MB: two full chunks and a partial one, at an offset.
        let at = ImageRef { offset: 128, width: 600, height: 1000, origin: [0.0; 2], scale: 1.0 };
        let px: Vec<[f32; 4]> = (0..600_000u32).map(|i| [i as f32, 0.5, -1.0, 2.0]).collect();
        a.write(&at, &px).unwrap();
        assert_eq!(b.read(&at).unwrap(), px);
    }

    #[test]
    fn without_a_mapper_images_go_through_the_file() {
        let mut a = Exchange::create().unwrap();
        let mut b = Exchange::open(a.path()).unwrap();
        let at = ImageRef { offset: 256, width: 3, height: 2, origin: [0.0; 2], scale: 1.0 };
        a.write(&at, &[[1.0; 4]; 6]).unwrap();
        assert!(b.take_frame(&at).is_none(), "EffectCraft sets no mapper");
        b.write(&at, &[[2.0; 4]; 6]).unwrap();
        assert_eq!(a.read(&at).unwrap()[5], [2.0; 4]);
    }
}
