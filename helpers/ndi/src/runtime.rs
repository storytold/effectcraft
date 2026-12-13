//! The NDI runtime, loaded at run time from the copy the user installed. This is the only module
//! with `unsafe`: each block says what it relies on. Nothing from the NDI SDK is bundled or linked;
//! the structs below are the plain C layouts the SDK documents for these calls.

use std::ffi::{CString, c_char, c_void};
use std::path::PathBuf;
use std::rc::Rc;

use libloading::Library;

/// `NDIlib_send_create_t`.
#[repr(C)]
struct SendCreate {
    name: *const c_char,
    groups: *const c_char,
    clock_video: bool,
    clock_audio: bool,
}

/// `NDIlib_video_frame_v2_t`. `stride` is the line stride when `data` is uncompressed.
#[repr(C)]
struct VideoFrame {
    xres: i32,
    yres: i32,
    four_cc: u32,
    rate_n: i32,
    rate_d: i32,
    aspect: f32,
    format: i32,
    timecode: i64,
    data: *const u8,
    stride: i32,
    metadata: *const c_char,
    timestamp: i64,
}

/// `NDIlib_FourCC_video_type_RGBA`: the bytes 'R' 'G' 'B' 'A' in memory order.
const FOURCC_RGBA: u32 = u32::from_le_bytes(*b"RGBA");
/// `NDIlib_frame_format_type_progressive`.
const PROGRESSIVE: i32 = 1;
/// `NDIlib_send_timecode_synthesize`: the runtime stamps the frame itself.
const SYNTHESIZE: i64 = i64::MAX;

type Initialize = unsafe extern "C" fn() -> bool;
type Destroy = unsafe extern "C" fn();
type SendCreateFn = unsafe extern "C" fn(*const SendCreate) -> *mut c_void;
type SendDestroy = unsafe extern "C" fn(*mut c_void);
type SendVideo = unsafe extern "C" fn(*mut c_void, *const VideoFrame);

/// A loaded runtime. Dropping it shuts the runtime down and unloads it.
pub struct Runtime {
    destroy: Destroy,
    send_create: SendCreateFn,
    send_destroy: SendDestroy,
    send_video: SendVideo,
    // Last: the function pointers above point into it.
    _lib: Library,
}

impl Runtime {
    pub fn load() -> Result<Runtime, String> {
        let mut tried = vec![];
        for path in candidates() {
            // SAFETY: opening the library runs its initialisers, which is the point: it is the
            // NDI runtime the user installed, found where its installer says it lives.
            match unsafe { open(&path) } {
                Ok(lib) => return Runtime::bind(lib),
                Err(e) => tried.push(format!("{}: {e}", path.display())),
            }
        }
        Err(format!("the NDI runtime is not installed (install NDI Tools or the NDI Runtime from ndi.video); tried {}", tried.join("; ")))
    }

    fn bind(lib: Library) -> Result<Runtime, String> {
        // SAFETY: these are the documented exports of the runtime, and the types above are their
        // C signatures.
        unsafe {
            let sym = |name: &[u8]| format!("the NDI runtime has no {}", String::from_utf8_lossy(name));
            let initialize: Initialize = *lib.get::<Initialize>(b"NDIlib_initialize\0").map_err(|_| sym(b"NDIlib_initialize"))?;
            let destroy: Destroy = *lib.get::<Destroy>(b"NDIlib_destroy\0").map_err(|_| sym(b"NDIlib_destroy"))?;
            let send_create: SendCreateFn = *lib.get::<SendCreateFn>(b"NDIlib_send_create\0").map_err(|_| sym(b"NDIlib_send_create"))?;
            let send_destroy: SendDestroy = *lib.get::<SendDestroy>(b"NDIlib_send_destroy\0").map_err(|_| sym(b"NDIlib_send_destroy"))?;
            let send_video: SendVideo = *lib.get::<SendVideo>(b"NDIlib_send_send_video_v2\0").map_err(|_| sym(b"NDIlib_send_send_video_v2"))?;
            if !initialize() {
                return Err("the NDI runtime did not start (this computer's CPU may not be supported)".into());
            }
            Ok(Runtime { destroy, send_create, send_destroy, send_video, _lib: lib })
        }
    }

    /// A sender other computers see as `name`. Frames are sent when we have them, not on a clock.
    pub fn sender(self: &Rc<Self>, name: &str) -> Result<Sender, String> {
        let name = CString::new(name.replace('\0', "")).map_err(|e| e.to_string())?;
        let create = SendCreate { name: name.as_ptr(), groups: std::ptr::null(), clock_video: false, clock_audio: false };
        // SAFETY: `create` and the name it points at outlive the call, which copies what it keeps.
        let raw = unsafe { (self.send_create)(&create) };
        if raw.is_null() { Err("the NDI runtime could not create the sender".into()) } else { Ok(Sender { rt: Rc::clone(self), raw }) }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: every sender holds an `Rc` of the runtime, so none is left.
        unsafe { (self.destroy)() }
    }
}

pub struct Sender {
    rt: Rc<Runtime>,
    raw: *mut c_void,
}

impl Sender {
    /// Send one 8-bit, non-premultiplied RGBA picture (`width × height × 4` bytes). The call
    /// returns when the runtime no longer needs `rgba`.
    pub fn send(&self, width: u32, height: u32, rate: [u32; 2], rgba: &[u8]) -> Result<(), String> {
        let (w, h) = (i32::try_from(width).map_err(|e| e.to_string())?, i32::try_from(height).map_err(|e| e.to_string())?);
        if rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
            return Err(format!("a {width}×{height} picture needs {} bytes, not {}", u64::from(width) * u64::from(height) * 4, rgba.len()));
        }
        let frame = VideoFrame {
            xres: w,
            yres: h,
            four_cc: FOURCC_RGBA,
            rate_n: i32::try_from(rate[0]).map_err(|e| e.to_string())?,
            rate_d: i32::try_from(rate[1]).map_err(|e| e.to_string())?,
            aspect: width as f32 / height as f32,
            format: PROGRESSIVE,
            timecode: SYNTHESIZE,
            data: rgba.as_ptr(),
            stride: w.checked_mul(4).ok_or("the picture is too wide")?,
            metadata: std::ptr::null(),
            timestamp: 0,
        };
        // SAFETY: `raw` is a live sender, `frame` describes exactly `rgba` (length checked above),
        // and the synchronous send is finished with the buffer when it returns.
        unsafe { (self.rt.send_video)(self.raw, &frame) };
        Ok(())
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        // SAFETY: `raw` came from `send_create` and is destroyed once.
        unsafe { (self.rt.send_destroy)(self.raw) }
    }
}

/// On Windows only the full path is opened, with the search limited to the library's own folder
/// and the system's: a bare name would also look in the current folder and `PATH`, where another
/// program could have left a library of that name.
///
/// # Safety
/// As [`Library::new`]: the library's initialisers run.
#[cfg(windows)]
unsafe fn open(path: &std::path::Path) -> Result<Library, libloading::Error> {
    use libloading::os::windows::{LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library as Win};
    // SAFETY: as the caller promises.
    unsafe { Win::load_with_flags(path, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS | LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR).map(Library::from) }
}

/// # Safety
/// As [`Library::new`]: the library's initialisers run.
#[cfg(not(windows))]
unsafe fn open(path: &std::path::Path) -> Result<Library, libloading::Error> {
    // SAFETY: as the caller promises.
    unsafe { Library::new(path) }
}

/// Where the installed runtime is: the folder its installer names in `NDI_RUNTIME_DIR_V6`, and on
/// Windows its usual install folder; elsewhere then the platform's usual library search.
fn candidates() -> Vec<PathBuf> {
    let file = if cfg!(windows) {
        if cfg!(target_arch = "aarch64") { "Processing.NDI.Lib.arm64.dll" } else { "Processing.NDI.Lib.x64.dll" }
    } else if cfg!(target_os = "macos") {
        "libndi.dylib"
    } else {
        "libndi.so.6"
    };
    let mut out = vec![];
    if let Some(dir) = std::env::var_os("NDI_RUNTIME_DIR_V6") {
        out.push(PathBuf::from(dir).join(file));
    }
    if cfg!(windows) {
        out.push(PathBuf::from(r"C:\Program Files\NDI\NDI 6 Runtime\v6").join(file));
    } else {
        out.push(PathBuf::from(file));
    }
    out
}
