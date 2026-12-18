//! Files in the browser: a virtual file table in place of the file system, `<input type=file>`
//! pickers for Open/Import, and downloads for what the user saves and renders.
//!
//! Picked or dropped files are read into the table under `/<name>`; the engine, the media pool and
//! the exporter read and write through it ([`WebServices`], [`WebImporter`], [`export_sink`]).
//! The table is the persistent [`Store`]'s file namespace: imported media, saved projects and
//! auto-saves survive reloads ([`crate::persist`]); render outputs don't (they download).

use std::sync::{Arc, LazyLock, Mutex, Weak};

use effectcraft_engine::Services;
use effectcraft_engine::project::{Footage, ItemKind, Project};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use crate::media_handoff::Accepted;
use crate::store::Store;

/// The page's store (each worker has its own, unpersisted).
pub static STORE: LazyLock<Arc<Store>> = LazyLock::new(|| {
    let s = Arc::new(Store::default());
    let _ = s.clock.set(js_sys::Date::now);
    s
});
/// The bytes the page's media pool plays per path, which its workers are sent.
pub static ACCEPTED: LazyLock<Accepted> = LazyLock::new(Accepted::default);
/// Render outputs written since the last [`flush_downloads`].
static OUTPUTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Saves that write to browser storage only (no download): `api.saveToBrowser`.
static QUIET: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Store a file in the table (persisted).
pub fn put(path: &str, data: Arc<[u8]>) {
    STORE.put_file(path, data, true);
}

pub fn get(path: &str) -> Option<Arc<[u8]>> {
    STORE.file(path)
}

/// A file's bytes and version (new with every write: workers resend a file whose version they
/// haven't seen).
pub fn get_versioned(path: &str) -> Option<(Arc<[u8]>, u64)> {
    STORE.file_versioned(path)
}

/// What a worker must decode for `path`: the page pool's accepted bytes, which can be older than
/// the table's when a replacement was deferred or refused ([`Accepted::for_worker`]).
pub fn get_for_worker(path: &str) -> Option<(Arc<[u8]>, u64)> {
    ACCEPTED.for_worker(&STORE, path)
}

/// Give `path`'s `bytes` to `pool` and remember them for the workers.
pub fn add_to_pool(pool: &effectcraft_media::MediaPool, path: &str, bytes: Arc<[u8]>) {
    pool.add_bytes(path, bytes.clone());
    ACCEPTED.record(&STORE, path, bytes);
}

/// The page pool [`reconcile_accepted`] installs restored revisions into (the session's pool
/// is only reachable as a `dyn FootageSource` from the app).
static POOL: Mutex<Option<Weak<effectcraft_media::MediaPool>>> = Mutex::new(None);

/// Remember the page's media pool for [`reconcile_accepted`].
pub fn note_pool(pool: &Arc<effectcraft_media::MediaPool>) {
    *POOL.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(pool));
}

/// Size and content hash of the source disk-cache entries for `path` are checked against:
/// the accepted revision the workers decode (and named when they stored the entry), not a
/// deferred replacement sitting in the table; the table's identity for unrecorded paths.
pub fn source_identity(path: &str) -> Option<(u64, u64)> {
    ACCEPTED.identity(&STORE, path)
}

/// Remove a stored file and forget its accepted revision with it, so a later job is not sent
/// retained bytes browser storage no longer holds. Returns whether either existed.
pub fn remove_stored(path: &str) -> bool {
    let table = STORE.remove_file(path);
    let accepted = ACCEPTED.remove(path);
    table || accepted
}

/// Forget `path`'s accepted revision (its stored file was cleared by kind).
pub fn forget_accepted(path: &str) {
    ACCEPTED.remove(path);
}

/// Put back, per path, the accepted revision the project's strictest timing clock can play
/// ([`Accepted::reconcile`]): after an undoable reload moved an edit off the MPEG picture
/// clock, Undo (or a sibling edit still on that clock) needs the prior bytes the importer
/// replaced before the engine committed the edit; Redo needs the replacement again. Called
/// every frame and before a frame render; a no-op unless a kept revision must swap.
pub fn reconcile_accepted(project: &Project) {
    let swaps = ACCEPTED.reconcile(|path| {
        project.items.values().any(|item| {
            matches!(&item.kind, ItemKind::Footage(f) if f.path == path && f.mpeg_picture_clock)
                || item.proxy.as_ref().is_some_and(|p| p.enabled && p.footage.path == path && p.footage.mpeg_picture_clock)
        })
    });
    if swaps.is_empty() {
        return;
    }
    let pool = POOL.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().and_then(Weak::upgrade);
    for (path, bytes) in swaps {
        log::info!("footage {path}: restored the accepted revision the project's timing clock can play");
        if let Some(pool) = &pool {
            pool.add_bytes(&path, bytes);
        }
    }
}

/// `(path, size)` of every file in the table.
pub fn list() -> Vec<(String, usize)> {
    STORE.files().into_iter().map(|(p, n, _, _)| (p, n)).collect()
}

/// The next write of `path` goes to browser storage only (no download).
pub fn save_quietly(path: &str) {
    QUIET.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(path.to_string());
}

/// A rendered file (from the page's exporter or a worker): kept in the table unpersisted and
/// downloaded at the next [`flush_downloads`].
pub fn add_output(path: &str, data: Arc<[u8]>) {
    STORE.put_file(path, data, false);
    OUTPUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(path.to_string());
}

/// The table path for a picked/dropped file name.
pub fn path_for(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    format!("/{base}")
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("effectcraft-output")
}

fn mime(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "tif" | "tiff" => "image/tiff",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "zip" => "application/zip",
        "ecproj" => "application/json",
        _ => "application/octet-stream",
    }
}

/// Offer `data` as a download named `name`.
pub fn download(name: &str, data: &[u8]) -> Result<(), JsValue> {
    let doc = web_sys::window().and_then(|w| w.document()).ok_or("no document")?;
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(data));
    let bag = web_sys::BlobPropertyBag::new();
    bag.set_type(mime(name));
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &bag)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)?;
    let a: web_sys::HtmlAnchorElement = doc.create_element("a")?.dyn_into()?;
    a.set_href(&url);
    a.set_download(name);
    a.style().set_property("display", "none")?;
    doc.body().ok_or("no body")?.append_child(&a)?;
    a.click();
    a.remove();
    // Revoke once the browser has started the download.
    let revoke = Closure::once_into_js(move || {
        let _ = web_sys::Url::revoke_object_url(&url);
    });
    if let Some(w) = web_sys::window() {
        let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(revoke.unchecked_ref(), 60_000);
    }
    Ok(())
}

/// Engine file access (projects): reads from the table; writes go to the table (persisted) and
/// download, except [`save_quietly`] saves.
pub struct WebServices;

impl Services for WebServices {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        get(path)
            .map(|d| d.to_vec())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("{path}: open it with File ▸ Open (or drop it on the page)")))
    }
    /// Checks the size before copying the stored bytes.
    fn read_pcraft(&self, path: &str) -> std::io::Result<Vec<u8>> {
        let data =
            get(path).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("{path}: open it with File ▸ Open (or drop it on the page)")))?;
        if data.len() as u64 > effectcraft_engine::PCRAFT_MAX_INPUT {
            return Err(effectcraft_engine::pcraft_too_large());
        }
        Ok(data.to_vec())
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        put(path, data.into());
        let quiet = {
            let mut q = QUIET.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let n = q.len();
            q.retain(|p| p != path);
            q.len() != n
        };
        if quiet || crate::is_worker() {
            return Ok(());
        }
        download(file_name(path), data).map_err(|e| std::io::Error::other(format!("download failed: {e:?}")))
    }
    fn store_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        put(path, data.into());
        // A job worker's files (Content-Aware Fill) go to the page's storage.
        if crate::is_worker() {
            crate::worker::post_store(path, data);
        }
        Ok(())
    }
    /// The table's files in `dir` (picked and dropped files sit in `/`): picking or dropping a
    /// numbered file finds the other frames of its image sequence loaded before.
    fn list_dir(&self, dir: &str) -> Vec<String> {
        let dir = dir.trim_end_matches('/');
        list().into_iter().map(|(p, _)| p).filter(|p| p.rsplit_once('/').is_some_and(|(d, _)| d == dir)).collect()
    }
    /// The table's files (the default asks `std::fs`, which has no files on wasm32).
    fn exists(&self, path: &str) -> bool {
        get(path).is_some()
    }
    fn picture_input(&self, path: &str) -> std::io::Result<effectcraft_engine::PictureInput> {
        let (data, version) = get_versioned(path).ok_or(std::io::ErrorKind::NotFound)?;
        Ok(effectcraft_engine::PictureInput::Bytes { data, version })
    }
    fn stamp(&self, path: &str) -> Option<(u64, u128)> {
        STORE.file_stamp(path)
    }
    fn is_dir(&self, _path: &str) -> bool {
        false
    }
    /// The table's keys are the paths themselves.
    fn full_path(&self, path: &str) -> Option<String> {
        Some(path.to_string())
    }
}

/// Media import from the table (the bytes are also handed to the media pool, which decodes them).
pub struct WebImporter {
    pub pool: Arc<effectcraft_media::MediaPool>,
}

impl effectcraft_engine::Importer for WebImporter {
    fn probe(&self, path: &str) -> Result<Footage, String> {
        self.probe_noting(path).map(|(footage, _)| footage)
    }
    fn probe_noting(&self, path: &str) -> Result<(Footage, Option<String>), String> {
        self.probe_bytes(path, true)
    }
    fn can_refresh_picture_source(&self, path: &str) -> bool {
        get(path).is_some_and(|bytes| effectcraft_media::probe_picture_clock_bytes(path, bytes).is_ok())
    }
    fn probe_with_origin(&self, path: &str, mpeg_picture_clock: bool) -> Result<Footage, String> {
        self.probe_bytes(path, mpeg_picture_clock).map(|(footage, _)| footage)
    }

    fn probe_picture_clock(&self, path: &str, input: effectcraft_engine::PictureInput) -> Result<Footage, String> {
        let effectcraft_engine::PictureInput::Bytes { data: bytes, version } = input else { return Err("expected browser media".into()) };
        // A readable mismatch lets recovery try another copy without publishing rejected bytes.
        let footage = effectcraft_media::probe_picture_clock_bytes_outcome(path, bytes.clone()).map_err(|e| e.to_string())?;
        if footage.mpeg_picture_clock {
            note_pool(&self.pool);
            self.pool.add_bytes(path, bytes.clone());
            ACCEPTED.record_probed(path, bytes, version, Some(true));
        }
        Ok(footage)
    }

    fn register(&self, path: &str, data: &[u8]) {
        add_to_pool(&self.pool, path, get(path).unwrap_or_else(|| data.into()));
    }
    fn add_frames(&self, paths: &[String]) {
        for p in paths {
            if let Some(bytes) = get(p) {
                add_to_pool(&self.pool, p, bytes);
            }
        }
    }
}

impl WebImporter {
    fn probe_bytes(&self, path: &str, mpeg_picture_clock: bool) -> Result<(Footage, Option<String>), String> {
        let (bytes, version) = get_versioned(path).ok_or_else(|| format!("{path}: not loaded (import it with File ▸ Import or drop it on the page)"))?;
        // What the file left out (streams nothing can play, textures over the limits) comes back
        // as the import's warning, the same as through a file-based importer. Refused bytes never
        // reach the pool, so items sharing the path keep playing what they had. The install
        // happens here, before the engine commits any undoable edit the probe feeds; when it
        // loses the picture clock the registry keeps the prior revision so Undo can restore
        // it ([`reconcile_accepted`]).
        let probed = self.pool.probe_and_add_bytes(path, bytes.clone(), mpeg_picture_clock).map_err(|e| e.to_string())?;
        note_pool(&self.pool);
        let picture = if mpeg_picture_clock {
            Some(probed.0.mpeg_picture_clock)
        } else if ACCEPTED.recorded(path) {
            // A legacy-clock probe doesn't measure picture-clock support; when it replaces a
            // recorded revision, measure whether the replacement keeps it, so the prior
            // revision is kept if a sibling edit (or Undo) still needs it.
            Some(effectcraft_media::probe_picture_clock_bytes(path, bytes.clone()).is_ok())
        } else {
            None
        };
        if picture == Some(false) && !ACCEPTED.current_picture(path) {
            // The revision being replaced was recorded unmeasured (restored media): measure
            // it now, while it is still the accepted one, so it is kept if it had the clock.
            if let Some((current, current_version)) = ACCEPTED.for_worker(&STORE, path)
                && !Arc::ptr_eq(&current, &bytes)
                && effectcraft_media::probe_picture_clock_bytes(path, current.clone()).is_ok()
            {
                ACCEPTED.record_probed(path, current, current_version, Some(true));
            }
        }
        ACCEPTED.record_probed(path, bytes, version, picture);
        Ok(probed)
    }
}

/// Render Queue output: files land in the table and are downloaded after the render
/// ([`flush_downloads`]; several files, e.g. an image sequence, as one `.zip`).
pub fn export_sink() -> Arc<effectcraft_export::Sink> {
    Arc::new(|path: &str, data: Vec<u8>| add_output(path, data.into()))
}

/// Download the render outputs written since the last call.
pub fn flush_downloads() {
    let paths = std::mem::take(&mut *OUTPUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    let mut out: Vec<(String, Arc<[u8]>)> = paths.into_iter().filter_map(|p| get(&p).map(|d| (file_name(&p).to_string(), d))).collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    let r = match out.len() {
        0 => return,
        1 => download(&out[0].0, &out[0].1),
        n => {
            let first = &out[0].0;
            let stem = first.rsplit_once('.').map_or(first.as_str(), |(s, _)| s).trim_end_matches(|c: char| c.is_ascii_digit() || c == '_');
            let stem = if stem.is_empty() { "render" } else { stem };
            log::info!("render: {n} files → {stem}.zip");
            download(&format!("{stem}.zip"), &zip_store(&out))
        }
    };
    if let Err(e) = r {
        log::warn!("download failed: {e:?}");
    }
}

/// A `.zip` with the files stored uncompressed (PKWARE APPNOTE 6.3: local headers, central
/// directory, end record; no data descriptors, no ZIP64).
pub fn zip_store(entries: &[(String, Arc<[u8]>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let (crc, n, off) = (crc32fast::hash(data), data.len() as u32, out.len() as u32);
        let common = |v: &mut Vec<u8>| {
            v.extend_from_slice(&20u16.to_le_bytes()); // version needed
            v.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8 names
            v.extend_from_slice(&0u16.to_le_bytes()); // stored
            v.extend_from_slice(&0u16.to_le_bytes()); // time
            v.extend_from_slice(&0x21u16.to_le_bytes()); // date: 1980-01-01
            v.extend_from_slice(&crc.to_le_bytes());
            v.extend_from_slice(&n.to_le_bytes());
            v.extend_from_slice(&n.to_le_bytes());
            v.extend_from_slice(&(name.len() as u16).to_le_bytes());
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
    let (cd_off, cd_len, count) = (out.len() as u32, central.len() as u32, entries.len() as u16);
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]); // disk numbers
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Show the browser's file picker; `then` gets the picked files' table paths once they are read.
pub fn pick(accept: &str, multiple: bool, then: impl FnOnce(Vec<String>) + 'static) -> Result<(), JsValue> {
    let doc = web_sys::window().and_then(|w| w.document()).ok_or("no document")?;
    let input: web_sys::HtmlInputElement = doc.create_element("input")?.dyn_into()?;
    input.set_type("file");
    input.set_accept(accept);
    input.set_multiple(multiple);
    let inp = input.clone();
    let on_change = Closure::once_into_js(move || {
        let Some(list) = inp.files() else { return };
        read_files((0..list.length()).filter_map(|i| list.get(i)).collect(), then);
    });
    input.add_event_listener_with_callback("change", on_change.unchecked_ref())?;
    input.click();
    Ok(())
}

/// Read browser files into the table (asynchronously); `then` gets their table paths.
pub fn read_files(picked: Vec<web_sys::File>, then: impl FnOnce(Vec<String>) + 'static) {
    wasm_bindgen_futures::spawn_local(async move {
        let mut paths = Vec::new();
        for f in picked {
            match wasm_bindgen_futures::JsFuture::from(f.array_buffer()).await {
                Ok(buf) => {
                    let path = path_for(&f.name());
                    put(&path, js_sys::Uint8Array::new(&buf).to_vec().into());
                    paths.push(path);
                }
                Err(e) => log::warn!("cannot read {}: {e:?}", f.name()),
            }
        }
        then(paths);
    });
}
