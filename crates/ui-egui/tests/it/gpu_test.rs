//! Shared device-creation gate for the integration-test executable.

static GPU_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

thread_local! {
    static HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) struct Guard {
    held: Option<std::sync::MutexGuard<'static, ()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.held.is_some() {
            HELD.with(|held| held.set(false));
        }
    }
}

/// GPU-backed harnesses hold this for their whole test; screenshots may enter it again.
pub(crate) fn lock() -> Guard {
    // nextest runs each test in its own process, where this lock serialises nothing: the `gpu`
    // test group in `.config/nextest.toml` does. Outside it a device competes with others and
    // readback times out now and then, so fail at once instead.
    if let Ok(group) = std::env::var("NEXTEST_TEST_GROUP") {
        assert_eq!(group, "gpu", "this test makes a GPU device: name it in the `gpu` group's filter in .config/nextest.toml");
    }
    let held = if HELD.with(std::cell::Cell::get) {
        None
    } else {
        let guard = GPU_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        HELD.with(|held| held.set(true));
        Some(guard)
    };
    Guard { held }
}

/// Plain harnesses create their GPU renderer lazily on the first screenshot.
pub(crate) trait RenderSerial {
    fn render_serialized(&mut self) -> Result<image::RgbaImage, String>;
}

impl<State> RenderSerial for egui_kittest::Harness<'_, State> {
    fn render_serialized(&mut self) -> Result<image::RgbaImage, String> {
        let _device = lock();
        self.render().map_err(|error| format!("{error:?}"))
    }
}

/// `made`, or `None` (the test skips, saying why) when there is no GPU, unless
/// `EFFECTCRAFT_REQUIRE_GPU=1` (set on CI, as for effectcraft-gpu's tests): then it fails.
pub(crate) fn require_gpu<G, E: std::fmt::Display>(test: &str, made: Result<G, E>) -> Option<G> {
    match made {
        Ok(g) => Some(g),
        Err(e) if std::env::var("EFFECTCRAFT_REQUIRE_GPU").is_ok_and(|v| v == "1") => {
            panic!("{test}: EFFECTCRAFT_REQUIRE_GPU=1 but there is no GPU: {e}")
        }
        Err(e) => {
            eprintln!("{test}: no GPU ({e}): skipping");
            None
        }
    }
}
