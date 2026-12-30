//! The library's GPU tests skip without a GPU, unless `EFFECTCRAFT_REQUIRE_GPU=1` (set on CI), and
//! run one at a time.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Held by a test from before it makes a wgpu instance until its device is gone. `cargo test` runs
/// the tests on threads of one process, and the Vulkan loader (1.4.309 on Linux, for one) crashes
/// when one thread makes an instance or a device while another uses its own.
pub(crate) fn lock() -> MutexGuard<'static, ()> {
    static GPU_TEST_LOCK: Mutex<()> = Mutex::new(());
    // nextest runs each test in its own process, where the `gpu` test group serialises instead.
    if let Ok(group) = std::env::var("NEXTEST_TEST_GROUP") {
        assert_eq!(group, "gpu", "this test makes a GPU device: name it in the `gpu` group's filter in .config/nextest.toml");
    }
    GPU_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `made`, or `None` (the test skips, saying why) when there is no GPU, unless
/// `EFFECTCRAFT_REQUIRE_GPU=1`: then it fails, as effectcraft-gpu's tests do.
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
