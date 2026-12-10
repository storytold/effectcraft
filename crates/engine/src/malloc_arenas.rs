//! Keep glibc's allocator from holding freed frame buffers in many arenas (Linux).
//!
//! glibc's `malloc` gives each thread that allocates its own arena, up to eight per core. Memory
//! freed into an arena stays there for the next allocation *from that arena*. A 1920x1080 RGBA
//! f32 frame is 33,177,600 bytes, just under the 32 MiB ceiling of glibc's self-raising `mmap`
//! threshold, so once the first frames are freed, frame buffers come from these arenas instead of
//! their own `mmap`. EffectCraft allocates and frees them
//! on many threads (preview lanes, rayon workers, decoders), so every thread's arena can sit on its
//! own share of freed buffers, which the process still holds as resident memory (#4771).
//!
//! `MALLOC_ARENA_MAX=2` makes all threads share two arenas, so a freed buffer is reused by the
//! next allocation on any thread. glibc reads the variable once, before `main`. A running
//! program can change the limit only through `mallopt`, which is `unsafe` FFI the workspace does
//! not allow, so [`limit_and_restart`] starts the same program again in place (`exec`: same
//! process id, arguments, working directory, standard streams and environment) with the variable
//! set. The restarted program sees the variable and does not restart again.
//!
//! It does nothing when the user already chose a limit (`MALLOC_ARENA_MAX`, with any value, or the
//! `glibc.malloc.arena_max` tunable in `GLIBC_TUNABLES`): setting either is how to opt out, for
//! example `MALLOC_ARENA_MAX=8`. It also does nothing on other systems and C libraries (macOS,
//! Windows, musl, the web), when the program was started through an explicit dynamic loader
//! (`ld-linux... program`), and when it cannot be started again: it then carries on with the
//! default arenas.
//!
//! `Command::exec` puts SIGPIPE back to its default action just before it calls `execvp` and leaves
//! it there when that call fails. A program that then wrote to a closed pipe (`effectcraft-cli
//! info --json | head`, a helper that exited) would be killed instead of getting the `EPIPE` it
//! handles. After a failed restart a SIGPIPE handler that does nothing is installed
//! (`signal-hook`, safe code), so such a write fails with `EPIPE` again, as in any Rust program.

use std::ffi::OsStr;
use std::sync::OnceLock;

/// The malloc arenas EffectCraft runs with on Linux with glibc, unless the user chose a limit.
pub const ARENAS: &str = "2";

/// Whether this build runs on glibc's allocator.
const GLIBC: bool = cfg!(all(target_os = "linux", target_env = "gnu"));

/// Why the restart with [`ARENAS`] arenas did not happen, for [`log_limit`] once logging is installed.
static RESTART_FAILED: OnceLock<String> = OnceLock::new();

/// Start this program again with [`ARENAS`] malloc arenas, unless the user already chose a limit or
/// the build does not use glibc. Call it first thing in `main`, before any thread starts. Returns
/// only when it did not restart.
pub fn limit_and_restart() {
    if needs_limit(GLIBC, std::env::var_os("MALLOC_ARENA_MAX").as_deref(), std::env::var_os("GLIBC_TUNABLES").as_deref()) {
        restart_with_limit();
    }
}

/// Whether to start again with the limit: on glibc only, and only when neither `MALLOC_ARENA_MAX`
/// (any value, even `0` or empty) nor the `glibc.malloc.arena_max` tunable is set. The restarted
/// program has the variable set, so this is also what keeps it from restarting again.
pub fn needs_limit(glibc: bool, arena_max: Option<&OsStr>, tunables: Option<&OsStr>) -> bool {
    glibc && arena_max.is_none() && !arena_max_tunable(tunables)
}

/// Whether `GLIBC_TUNABLES` sets `glibc.malloc.arena_max` (among any other tunables).
fn arena_max_tunable(tunables: Option<&OsStr>) -> bool {
    tunables.is_some_and(|t| t.to_string_lossy().contains("glibc.malloc.arena_max"))
}

/// Whether the running image is glibc's dynamic loader (`ld-linux-x86-64.so.2`, `ld.so`), which
/// means the program was started as `ld-linux... program args`. `current_exe()` is then the loader,
/// and running it with the program's own arguments would fail, so the restart is skipped.
#[cfg_attr(not(all(target_os = "linux", target_env = "gnu")), allow(dead_code))]
fn is_dynamic_loader(exe: &std::path::Path) -> bool {
    exe.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.starts_with("ld-") || name.starts_with("ld.so")
    })
}

/// Log once, at info level, which arena limit this run has (also when the user chose one through
/// `GLIBC_TUNABLES`) or why there was no restart, so a bug report about memory shows it. Call it
/// after logging is installed.
pub fn log_limit() {
    if let Some(reason) = RESTART_FAILED.get() {
        log::info!("malloc arenas: not started again with MALLOC_ARENA_MAX={ARENAS} ({reason}); running with glibc's default arenas");
    } else if GLIBC && std::env::var_os("MALLOC_ARENA_MAX").is_none() && arena_max_tunable(std::env::var_os("GLIBC_TUNABLES").as_deref()) {
        log::info!("malloc arenas: glibc.malloc.arena_max is set in GLIBC_TUNABLES; EffectCraft leaves it as it is");
    } else if GLIBC && let Some(value) = std::env::var_os("MALLOC_ARENA_MAX") {
        log::info!(
            "malloc arenas: MALLOC_ARENA_MAX={} (EffectCraft sets {ARENAS} when it is not set; set MALLOC_ARENA_MAX to choose another limit)",
            value.to_string_lossy()
        );
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn restart_with_limit() {
    use std::os::unix::process::CommandExt;
    // The running binary, not `$APPIMAGE` (that would mount the AppImage a second time). Not
    // `argv[0]` either: the packages' wrappers already exec the real binary, so `current_exe()` is
    // simply the reliable path (`argv[0]` can be a bare or relative name). The original `argv[0]` is
    // passed on below, so `ps` keeps showing the name the program was started with.
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            // Without `/proc` there is no path: keep the default arenas.
            let _ = RESTART_FAILED.set(format!("the program path is unknown: {e}"));
            return;
        }
    };
    // Started as `ld-linux... program args`: the running image is the loader, so do not restart.
    if is_dynamic_loader(&exe) {
        let _ = RESTART_FAILED.set("started through the dynamic loader".to_string());
        return;
    }
    let mut args = std::env::args_os();
    let mut command = std::process::Command::new(exe);
    if let Some(argv0) = args.next() {
        command.arg0(argv0);
    }
    command.args(args).env("MALLOC_ARENA_MAX", ARENAS);
    let error = exec_in_place(&mut command);
    let _ = RESTART_FAILED.set(error);
}

/// Other systems: [`needs_limit`] is false there, so this is never called.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn restart_with_limit() {}

/// `exec` `command` in place of this program. Returns only when that fails, with why, and with
/// SIGPIPE answered by a handler that does nothing, so writes to a closed pipe return `EPIPE` (see
/// the module docs).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn exec_in_place(command: &mut std::process::Command) -> String {
    use std::os::unix::process::CommandExt;
    static SIGPIPE_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let error = command.exec();
    // SIGPIPE is not one of signal-hook's forbidden signals, so this does not panic.
    match signal_hook::flag::register(signal_hook::consts::SIGPIPE, &SIGPIPE_SEEN) {
        Ok(_) => error.to_string(),
        Err(e) => format!("{error}; SIGPIPE is not handled: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{is_dynamic_loader, needs_limit};
    use std::ffi::OsStr;
    use std::path::Path;

    #[test]
    fn only_glibc_without_a_limit_the_user_chose_starts_again() {
        assert!(needs_limit(true, None, None));
        assert!(needs_limit(true, None, Some(OsStr::new("glibc.malloc.tcache_count=0"))));
        // musl, macOS, Windows and the web keep their allocator as it is
        assert!(!needs_limit(false, None, None));
        // any value the user set is kept, `0` and empty included; the restarted program sees the
        // value it was started with, so it never restarts again
        for value in ["2", "8", "0", ""] {
            assert!(!needs_limit(true, Some(OsStr::new(value)), None), "MALLOC_ARENA_MAX={value:?}");
        }
        assert!(!needs_limit(true, None, Some(OsStr::new("glibc.malloc.check=0:glibc.malloc.arena_max=8"))));
        // a start through an explicit dynamic loader is not restarted (the loader would be run with
        // the program's arguments); ordinary program names are
        for (exe, loader) in [
            ("/usr/lib64/ld-linux-x86-64.so.2", true),
            ("/lib64/ld.so", true),
            ("/opt/effectcraft/bin/effectcraft-cli", false),
            ("/opt/ldview/effectcraft", false),
        ] {
            assert_eq!(is_dynamic_loader(Path::new(exe)), loader, "{exe}");
        }
    }

    /// `Command::exec` resets SIGPIPE to its default before `execvp` and leaves it there when that
    /// fails; without the handler a write to a closed pipe kills the test binary.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn a_failed_restart_still_gets_epipe_from_a_closed_pipe() {
        use std::io::Write;
        let error = super::exec_in_place(&mut std::process::Command::new("/nonexistent/effectcraft-restart-test"));
        assert!(!error.contains("SIGPIPE"), "{error}");
        let (reader, mut writer) = std::io::pipe().unwrap();
        drop(reader);
        assert_eq!(writer.write_all(b"after the failed restart").unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
    }
}
