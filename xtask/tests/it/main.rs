//! xtask's integration tests: one binary, modules in `tests/it/`.

#[cfg(target_os = "linux")]
mod audio_probe;
mod bench;
