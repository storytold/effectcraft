//! The library's GPU tests skip without a GPU, unless `EFFECTCRAFT_REQUIRE_GPU=1` (set on CI).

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
