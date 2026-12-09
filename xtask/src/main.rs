//! Workspace automation: `cargo xtask <layers|assets|test-binaries|pdf-deps|lock-patches|aep-corpus|wasm|web|ico|ci>`.
//!
//! - `layers`: enforces the dependency layering of `docs/architecture.md` §1 (downward-only edges,
//!   listed same-layer edges, no UI/OS crates below L5).
//! - `wasm`: `cargo check --target wasm32-unknown-unknown` for every crate in L0–L4, the egui UI
//!   and the web app.
//! - `web [--dev] [--serve PORT]`: build the web app (`apps/effectcraft-web`) into
//!   `<target>/web/dist` with `wasm-bindgen` (docs/web.md); `--serve` serves it on localhost.
//! - `test-binaries`: every crate's integration tests are one binary, `tests/it/main.rs`
//!   (`test_binaries.rs`).
//! - `lock-patches`: `Cargo.lock` records no unused `[patch]` entry (the Nix build cannot vendor one).
//! - `assets`: every asset file (image, icon, font, LUT, audio, video…) has a complete
//!   `<file>.attribution` sidecar and an entry in `ATTRIBUTION.md` (AGENTS.md §1).
//! - `aep-corpus [--dir DIR]`: fetch the After Effects test corpus at the commit pinned in
//!   `crates/aep/tests/fixtures/corpus.lock`, verify every file's SHA-256, install into `corpus/aep`.
//! - `ico <out.ico> <in.png>…`: pack PNGs into a Windows `.ico` (used by `packaging/icons.sh`).
//! - `ci`: fmt check, clippy -D warnings, tests (`cargo nextest run` when installed) and doctests,
//!   PDF dependency policy, lock patches, layers, assets, test binaries, wasm. Everything builds in the dev profile.
//!   On CI (`CI` set) the tests run with `EFFECTCRAFT_REQUIRE_GPU=1`, so a runner without a GPU
//!   adapter fails the GPU tests (effectcraft-gpu, ui-egui and sam2) instead of passing them as skips;
//!   sam2's still skip on an adapter SAM 2 refuses, such as lavapipe (`ci_required_env`, docs/testing.md).
//! - `ci --affected [--base REV] [--dry-run]`: the same gates for only the crates the change since
//!   REV (default: the merge-base with `main`) can affect; see `affected.rs` and docs/testing.md. With
//!   `RED_CHECK=true` (ci.yml sets it on a bug fix's pull request) the first test leg then runs
//!   `red-check` against REV.
//! - `ci --tests --shard K/N` (or `--shard=K/N`): one of N test legs' share of the tests (docs/testing.md).
//!   With `NEXTEST_ARCHIVE_FILE` set, the leg runs its share from that nextest archive instead of building.
//! - `ci --archive`: build the workspace's tests once into the nextest archive at `NEXTEST_ARCHIVE_FILE`,
//!   which the shard legs run; `ci --after-archive [--affected …]`: the tests outside nextest (the GPU
//!   suite, the translation report, the doctests) and red-check, on the build job that wrote the archive.
//! - `red-check [--base REV] [--dry-run] [--share-target]`: a bug fix's new or changed tests fail on the base tree
//!   with the fix left out; exits 0 proven or skipped, 1 not proven, 2 inconclusive, 3 on an error
//!   (`red_check.rs`, docs/testing.md).
//! - `bench [--bin CLI] [--quick] [--compare OLD.jsonl] …`: render benchmark of generated scenarios
//!   (memory, CPU, wall time) into `target/bench/results.jsonl` (`bench.rs`, docs/testing.md).

mod aep_corpus;
mod affected;
mod bench;
mod ico;
mod lock_patches;
mod pdf_deps;
mod red_check;
mod test_binaries;
mod version;

use std::process::{Command, ExitCode};

use serde_json::Value;

/// (crate name without the `effectcraft-` prefix, layer). See `docs/architecture.md` §1.
const LAYERS: &[(&str, u8)] = &[
    ("time", 0),
    ("geom", 0),
    ("color", 0),
    ("testkit", 0),
    ("raster", 1),
    ("keyframe", 1),
    ("path", 1),
    ("psd", 1),
    ("aep", 3),
    ("segment", 1),
    ("project", 2),
    ("text", 2),
    ("effects", 2),
    ("track", 2),
    ("svg", 2),
    ("pdf", 2),
    ("model", 2),
    ("render", 3),
    ("media", 3),
    ("expr", 3),
    ("export", 3),
    ("gpu", 3),
    ("sam2", 3),
    ("lottie", 3),
    ("format", 3),
    ("plugin", 3),
    ("helper-host", 3),
    ("interchange", 3),
    ("engine", 4),
    ("script", 4),
    ("host", 4),
    ("ui-egui", 5),
    ("automation", 5),
    ("effectcraft", 6),
    ("cli", 6),
    ("web", 6),
];

/// Allowed same-layer edges (from, to).
const SAME_LAYER: &[(&str, &str)] = &[
    ("path", "keyframe"),
    ("path", "raster"),
    ("text", "path"),
    ("pdf", "svg"),
    ("pdf", "text"),
    ("effects", "project"),
    ("effects", "text"),
    ("effects", "path"),
    ("effects", "track"),
    ("track", "project"),
    ("media", "render"),
    ("expr", "render"),
    ("export", "render"),
    ("export", "media"),
    ("gpu", "render"),
    ("lottie", "format"),
    ("host", "engine"),
    ("script", "engine"),
    ("host", "script"),
    ("cli", "effectcraft"),
];

/// Crates that must not appear below L5 (UI toolkits, windowing, OS audio/menus).
const UI_ONLY: &[&str] = &["craft-ui", "egui", "eframe", "egui-wgpu", "winit", "rfd", "cpal", "muda"];

fn short(name: &str) -> &str {
    name.strip_prefix("effectcraft-").unwrap_or(name)
}

fn layer_of(name: &str) -> Option<u8> {
    LAYERS.iter().find(|(n, _)| *n == short(name)).map(|(_, l)| *l)
}

fn metadata() -> Result<Value, String> {
    let out = Command::new(env!("CARGO")).args(["metadata", "--format-version", "1", "--no-deps"]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}

fn workspace_crates(md: &Value) -> Vec<(String, Vec<String>)> {
    md["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["name"] != "xtask")
        .map(|p| {
            let deps = p["dependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|d| d["kind"].is_null() || d["kind"] == "build")
                .filter_map(|d| d["name"].as_str().map(str::to_string))
                .collect();
            (p["name"].as_str().unwrap_or_default().to_string(), deps)
        })
        .collect()
}

fn layers() -> Result<(), String> {
    let md = metadata()?;
    let mut errors = Vec::new();
    for (name, deps) in workspace_crates(&md) {
        let Some(l) = layer_of(&name) else {
            errors.push(format!("{name}: not assigned a layer (add it to xtask LAYERS and docs/architecture.md §1)"));
            continue;
        };
        for d in &deps {
            if l < 5 && UI_ONLY.contains(&d.as_str()) {
                errors.push(format!("{name} (L{l}) depends on UI/OS crate `{d}`"));
            }
            if !d.starts_with("effectcraft-") {
                continue;
            }
            let Some(dl) = layer_of(d) else { continue };
            let (a, b) = (short(&name), short(d));
            if dl > l {
                errors.push(format!("{a} (L{l}) depends upward on {b} (L{dl})"));
            } else if dl == l && l > 0 && !SAME_LAYER.contains(&(a, b)) {
                errors.push(format!("{a} → {b}: same-layer edge (L{l}) not in the allowed list"));
            }
        }
    }
    if errors.is_empty() {
        println!("layers: ok");
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// File extensions that count as assets (AGENTS.md §1).
const ASSET_EXT: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "svg", "ico", "icns", "bmp", "tif", "tiff", "heic", "avif", "exr", "ttf", "otf", "ttc", "woff", "woff2", "cube",
    "3dl", "lut", "look", "wav", "mp3", "aac", "flac", "ogg", "opus", "m4a", "aif", "aiff", "mp4", "mov", "m4v", "mkv", "webm", "avi", "mxf", "psd", "ai",
    "eps", "pdf", "prproj", "ffx", "prfpset", "mogrt", "aep", "aepx",
];

/// Sidecar fields that must be present and non-empty.
const REQUIRED_FIELDS: &[&str] = &["asset", "title", "author", "source", "license", "added"];

fn repo_files() -> Result<Vec<String>, String> {
    let out = Command::new("git").args(["ls-files", "--cached", "--others", "--exclude-standard"]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).filter(|f| std::path::Path::new(f).exists()).collect())
}

fn is_asset(path: &str) -> bool {
    std::path::Path::new(path).extension().and_then(std::ffi::OsStr::to_str).is_some_and(|e| ASSET_EXT.contains(&e.to_ascii_lowercase().as_str()))
}

fn assets() -> Result<(), String> {
    let files = repo_files()?;
    let index = std::fs::read_to_string("ATTRIBUTION.md").map_err(|e| format!("ATTRIBUTION.md: {e}"))?;
    let mut errors = Vec::new();
    let mut n = 0;
    for f in files.iter().filter(|f| is_asset(f)) {
        n += 1;
        let lower = f.to_ascii_lowercase();
        if lower.contains("adobe") || lower.contains("aftereffects") || lower.contains("after-effects") {
            errors.push(format!("{f}: asset paths must not reference Adobe/After Effects (AGENTS.md §1)"));
        }
        let side = format!("{f}.attribution");
        match std::fs::read_to_string(&side) {
            Err(_) => errors.push(format!("{f}: missing attribution sidecar {side}")),
            Ok(text) => {
                for field in REQUIRED_FIELDS {
                    let ok = text.lines().any(|l| l.split_once(':').is_some_and(|(k, v)| k.trim() == *field && !v.trim().is_empty()));
                    if !ok {
                        errors.push(format!("{side}: field `{field}` missing or empty"));
                    }
                }
                let lic = text.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.trim() == "license").map(|(_, v)| v.trim().to_ascii_lowercase()));
                if lic.is_some_and(|l| l.contains("-nc") || l.contains("-nd") || l.contains("adobe") || l.contains("proprietary")) {
                    errors.push(format!("{side}: licence not allowed (no NC/ND, Adobe or proprietary licences)"));
                }
            }
        }
        if !index.contains(&format!("`{f}`")) {
            errors.push(format!("{f}: not listed in ATTRIBUTION.md"));
        }
    }
    for f in files.iter().filter(|f| f.ends_with(".attribution")) {
        let asset = f.trim_end_matches(".attribution");
        if !std::path::Path::new(asset).exists() {
            errors.push(format!("{f}: sidecar for a file that does not exist"));
        }
    }
    if errors.is_empty() {
        println!("assets: ok ({n} assets attributed)");
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// Variables that turn a test's skip into a failure, set on CI for the commands xtask runs through
/// `run` and `run_recording`: every build, test and doctest command. Commands it spawns directly
/// (`cargo metadata`, git, the `--no-run` build that finds a lib test binary) run no tests and do
/// not get them. GitHub Actions and most CI services set `CI`. A variable the job sets itself wins, so a
/// workflow can still opt a runner out (`EFFECTCRAFT_REQUIRE_GPU=0`).
///
/// Not here: `EFFECTCRAFT_FFMPEG_REQUIRED` (the Linux gate installs no FFmpeg; the nightly sets it),
/// `EFFECTCRAFT_AEP_FIXTURES_REQUIRED` (only jobs that fetch the corpus can satisfy it, so ci.yml
/// sets it) and `CRAFT_FONTS_REQUIRED` (the shared gate sets it when it checks out craft-fonts).
const CI_REQUIRED_ENV: &[(&str, &str)] = &[("EFFECTCRAFT_REQUIRE_GPU", "1")];

/// The `CI_REQUIRED_ENV` entries to add, given a lookup of xtask's own environment.
fn ci_required_env(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Vec<(&'static str, &'static str)> {
    let on_ci = var("CI").is_some_and(|v| !v.is_empty() && v != "false" && v != "0");
    if !on_ci {
        return vec![];
    }
    CI_REQUIRED_ENV.iter().copied().filter(|(k, _)| var(k).is_none()).collect()
}

fn run(cmd: &mut Command) -> Result<(), String> {
    cmd.envs(ci_required_env(|k| std::env::var_os(k)));
    eprintln!("$ {cmd:?}");
    let st = cmd.status().map_err(|e| e.to_string())?;
    if st.success() { Ok(()) } else { Err(format!("failed: {cmd:?}")) }
}

/// Crates above L4 that must also build for the web.
const WEB_CRATES: &[&str] = &["effectcraft-ui-egui", "effectcraft-web"];

fn wasm() -> Result<(), String> {
    let md = metadata()?;
    let mut cmd = Command::new(env!("CARGO"));
    cmd.args(["check", "--target", "wasm32-unknown-unknown", "--keep-going"]);
    let mut n = 0;
    for (name, _) in workspace_crates(&md) {
        if layer_of(&name).is_some_and(|l| l <= 4) || WEB_CRATES.contains(&name.as_str()) {
            cmd.args(["-p", &name]);
            n += 1;
        }
    }
    if n == 0 {
        return Ok(());
    }
    run(&mut cmd)?;
    println!("wasm: ok ({n} crates)");
    Ok(())
}

/// The wasm-bindgen CLI must match the `wasm-bindgen` crate version exactly.
const WASM_BINDGEN: &str = "0.2.129";

fn target_dir() -> std::path::PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from("target"))
}

/// Build the web app into `<target>/web/dist` (see docs/web.md).
fn web(args: &[String]) -> Result<(), String> {
    let dev = args.iter().any(|a| a == "--dev");
    let serve = args.iter().position(|a| a == "--serve").map(|i| args.get(i + 1).and_then(|p| p.parse::<u16>().ok()).unwrap_or(8765));
    let profile = if dev { "dev" } else { "release" };
    let mut build = Command::new(env!("CARGO"));
    build.args(["build", "--target", "wasm32-unknown-unknown", "-p", "effectcraft-web", "--profile", profile]);
    run(&mut build)?;
    let out = Command::new("wasm-bindgen")
        .arg("--version")
        .output()
        .map_err(|_| format!("wasm-bindgen CLI not found: cargo install wasm-bindgen-cli --version {WASM_BINDGEN} --locked"))?;
    let v = String::from_utf8_lossy(&out.stdout);
    if !v.contains(WASM_BINDGEN) {
        return Err(format!(
            "wasm-bindgen CLI is {} but the crate is {WASM_BINDGEN}: cargo install wasm-bindgen-cli --version {WASM_BINDGEN} --locked",
            v.trim()
        ));
    }
    let dir = if dev { "debug" } else { "release" };
    let wasm = target_dir().join("wasm32-unknown-unknown").join(dir).join("effectcraft_web.wasm");
    let dist = target_dir().join("web").join("dist");
    let _ = std::fs::remove_dir_all(&dist);
    std::fs::create_dir_all(&dist).map_err(|e| e.to_string())?;
    run(Command::new("wasm-bindgen").args(["--target", "web", "--no-typescript", "--out-dir"]).arg(&dist).arg(&wasm))?;
    let bg = dist.join("effectcraft_web_bg.wasm");
    if !dev && Command::new("wasm-opt").arg("--version").output().is_ok() {
        // optional: smaller and faster (binaryen); skipped when not installed
        let opt = dist.join("effectcraft_web_opt.wasm");
        run(Command::new("wasm-opt")
            .args(["-O2", "--enable-bulk-memory", "--enable-nontrapping-float-to-int", "--enable-sign-ext", "--enable-mutable-globals"])
            .arg(&bg)
            .arg("-o")
            .arg(&opt))?;
        std::fs::rename(&opt, &bg).map_err(|e| e.to_string())?;
    }
    let web = std::path::Path::new("apps/effectcraft-web/web");
    for e in std::fs::read_dir(web).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.ends_with(".attribution") {
            std::fs::copy(e.path(), dist.join(&name)).map_err(|e| format!("{name}: {e}"))?;
        }
    }
    // PWA icons: the app icon (assets/app-icon, attributed there).
    for n in [256, 512] {
        let src = format!("assets/app-icon/hicolor/{n}x{n}/apps/ai.storyteller.effectcraft.png");
        std::fs::copy(&src, dist.join(format!("icon-{n}.png"))).map_err(|e| format!("{src}: {e}"))?;
    }
    service_worker(&dist)?;
    let size = |p: &std::path::Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let total: u64 = dist_files(&dist).iter().map(|f| size(&dist.join(f))).sum();
    println!("web: {} ({:.1} MB wasm, {:.1} MB total)", dist.display(), size(&bg) as f64 / 1e6, total as f64 / 1e6);
    if let Some(port) = serve {
        serve_dir(&dist, port)?;
    }
    Ok(())
}

/// Every file under `dist`, as `/`-separated relative paths, sorted.
fn dist_files(dist: &std::path::Path) -> Vec<String> {
    fn walk(dir: &std::path::Path, rel: &str, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            if e.path().is_dir() {
                walk(&e.path(), &r, out);
            } else {
                out.push(r);
            }
        }
    }
    let mut v = vec![];
    walk(dist, "", &mut v);
    v.sort();
    v
}

/// Fill the service worker's precache list and version (a hash of the build's files).
fn service_worker(dist: &std::path::Path) -> Result<(), String> {
    let sw = dist.join("sw.js");
    let text = std::fs::read_to_string(&sw).map_err(|e| format!("sw.js: {e}"))?;
    let files: Vec<String> = dist_files(dist).into_iter().filter(|f| f != "sw.js").collect();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for f in &files {
        for b in f.bytes().chain(std::fs::read(dist.join(f)).map_err(|e| format!("{f}: {e}"))?) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    let list: Vec<String> = std::iter::once("./".to_string()).chain(files.iter().map(|f| format!("./{f}"))).map(|f| format!("{f:?}")).collect();
    let text = text.replace("__EC_VERSION__", &format!("{h:016x}")).replace("__EC_FILES__", &format!("[{}]", list.join(", ")));
    std::fs::write(&sw, text).map_err(|e| format!("sw.js: {e}"))
}

/// A tiny static file server for the web build (localhost only). Sends the cross-origin
/// isolation headers so `crossOriginIsolated` is true, like a production deployment would.
fn serve_dir(dir: &std::path::Path, port: u16) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("127.0.0.1:{port}: {e}"))?;
    println!("serving {} on http://127.0.0.1:{port}/", dir.display());
    for stream in listener.incoming().flatten() {
        let dir = dir.to_path_buf();
        // A client that connects and sends nothing gives its thread back after the timeout.
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
        // Out of threads: drop this connection rather than panic the server.
        let _ = std::thread::Builder::new().spawn(move || {
            let mut stream = stream;
            let mut line = String::new();
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(s) => s,
                Err(_) => return,
            });
            if reader.read_line(&mut line).is_err() {
                return;
            }
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).map(|n| n == 0).unwrap_or(true) || h.trim().is_empty() {
                    break;
                }
            }
            let path = line.split_whitespace().nth(1).unwrap_or("/").split(['?', '#']).next().unwrap_or("/").to_string();
            let file = served_file(&dir, &path);
            let (status, body) = match std::fs::read(&file) {
                Ok(b) => ("200 OK", b),
                Err(_) => ("404 Not Found", b"not found".to_vec()),
            };
            let mime = match file.extension().and_then(std::ffi::OsStr::to_str).unwrap_or("") {
                "html" => "text/html; charset=utf-8",
                "js" => "text/javascript",
                "wasm" => "application/wasm",
                "svg" => "image/svg+xml",
                "json" | "webmanifest" => "application/json",
                "png" => "image/png",
                "gif" => "image/gif",
                "ecproj" => "application/json",
                "mp4" => "video/mp4",
                "webm" => "video/webm",
                _ => "application/octet-stream",
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Embedder-Policy: require-corp\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(&body));
        });
    }
    Ok(())
}

/// The file under `dir` a request for `path` serves: only its normal components are kept (no
/// `..`, root, drive or empty ones), so the result stays inside `dir`.
fn served_file(dir: &std::path::Path, path: &str) -> std::path::PathBuf {
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|c| !c.is_empty() && *c != "." && *c != ".." && !c.contains(':')).collect();
    if parts.is_empty() { dir.join("index.html") } else { parts.iter().fold(dir.to_path_buf(), |p, c| p.join(c)) }
}

/// The guidance printed when the ALSA pkg-config package is missing. Split out so the tests can
/// check the package names without needing a machine that is actually missing them.
#[cfg(target_os = "linux")]
fn audio_backend_missing_hint(pkg_config_stderr: Option<&str>) -> String {
    let mut hint = String::from(
        "Linux audio needs the ALSA development package, and pkg-config cannot find it.\n\
         The desktop app plays preview sound through cpal, whose alsa-sys dependency asks\n\
         pkg-config for `alsa`; without the package the build dies minutes later with an\n\
         unrelated-looking linker error.\n\
         \n\
         Fedora:         sudo dnf install alsa-lib-devel\n\
         Debian/Ubuntu:  sudo apt install libasound2-dev\n\
         Arch:           sudo pacman -S alsa-lib\n\
         \n\
         Install one of those and run `cargo xtask ci` again. If you cannot install it, point\n\
         PKG_CONFIG_PATH at a directory holding an `alsa.pc` whose Libs line names your system's\n\
         libasound (usually `libasound.so.2`); every CI run will need that variable set.",
    );
    if let Some(stderr) = pkg_config_stderr {
        hint.push_str("\n\npkg-config said: ");
        hint.push_str(stderr);
    }
    hint
}

/// `cargo xtask ci` builds the desktop app on the host, so on Linux it needs a usable ALSA
/// pkg-config package before the build dies minutes later at link time. The probe goes through
/// the same `pkg-config` crate alsa-sys's build script uses, so the executable and search-path
/// lookup match by construction: `PKG_CONFIG` and its target-scoped variants, then `pkg-config`
/// on `PATH` with a `pkgconf` fallback, plus the scoped `PKG_CONFIG_PATH`/`LIBDIR`/`SYSROOT_DIR`.
/// A probe that ran and said no is "ALSA missing"; one that could not run is reported separately,
/// so a machine with only `pkgconf` does not fail a build that would succeed.
#[cfg(target_os = "linux")]
fn audio_backend() -> Result<(), String> {
    // cargo_metadata off: xtask is not a build script, so the crate's rerun-if-env lines would
    // only clutter the ci log.
    match pkg_config::Config::new().cargo_metadata(false).probe("alsa") {
        Ok(_) => Ok(()),
        Err(pkg_config::Error::ProbeFailure { output, .. }) | Err(pkg_config::Error::Failure { output, .. }) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim();
            Err(audio_backend_missing_hint((!stderr.is_empty()).then_some(stderr)))
        }
        Err(e) => Err(format!(
            "The pkg-config probe for `alsa` could not be run: {e}. Install pkg-config (or pkgconf), \
             or point PKG_CONFIG at a working one — it is the same lookup alsa-sys's pkg-config \
             dependency performs."
        )),
    }
}

#[cfg(not(target_os = "linux"))]
fn audio_backend() -> Result<(), String> {
    Ok(())
}

/// Lib, bin and integration tests (examples aren't linked; clippy checked them), then doctests,
/// which nextest doesn't run.
///
/// `effectcraft-gpu`'s tests share one device and serialise on a lock inside their process (several
/// devices at once crash software Vulkan and GL), so they run in one `cargo test` process instead of
/// nextest's process per test.
///
/// Each run goes ahead when an earlier one fails; the error names every run that failed.
fn tests(shard: Option<Shard>) -> Result<(), String> {
    tests_plan(shard).run()
}

/// The whole workspace's tests, as `ci` runs them.
fn tests_plan(shard: Option<Shard>) -> TestPlan {
    TestPlan { packages: vec![], dirs: vec![], nextest: has_nextest(), has_lib: true, doctests: true, shard, archive_file: shard_archive(shard) }
}

/// The nextest archive a shard leg runs its share from: `NEXTEST_ARCHIVE_FILE`, which gate.yml sets
/// on the shard legs when the build job archived the tests (and on the build job itself, which is
/// no shard, so it never runs from it).
pub fn shard_archive(shard: Option<Shard>) -> Option<std::path::PathBuf> {
    shard.and_then(|_| std::env::var_os("NEXTEST_ARCHIVE_FILE").filter(|v| !v.is_empty()).map(std::path::PathBuf::from))
}

pub fn has_nextest() -> bool {
    Command::new(env!("CARGO")).args(["nextest", "--version"]).output().is_ok_and(|o| o.status.success())
}

/// The tests a gate runs: the whole workspace's, or (`--affected`) only those of `packages`.
///
/// With nextest the build is always the whole workspace's, as on main: Cargo unifies features
/// over the packages it builds, so building only `packages` would turn off features that other
/// members' dev-dependencies enable (`test-support`, codec and fixture features), give those crates
/// and everything above them other build hashes than main's cached build, and rebuild them. Unchanged
/// crates are fresh in that cache, so the wider build costs nothing; a filter then runs only the
/// selected packages' tests. Without nextest, `cargo test` has no such filter and builds `packages`.
pub struct TestPlan {
    /// Selected packages; empty selects the whole workspace.
    pub packages: Vec<String>,
    /// Their workspace-relative directories, which start the names of their doctests.
    pub dirs: Vec<String>,
    pub nextest: bool,
    /// Whether a selected package has a library (a bin-only set fails `cargo test --lib`).
    pub has_lib: bool,
    pub doctests: bool,
    /// The share of the tests this leg runs, when CI splits them over several legs.
    pub shard: Option<Shard>,
    /// With a shard: the nextest archive the build job wrote (`ci --archive`). The leg builds
    /// nothing and runs only its nextest share; the build job runs the rest (`ci --after-archive`).
    pub archive_file: Option<std::path::PathBuf>,
}

/// `--shard K/N` (or `--shard=K/N`): leg K of N that together run one gate's tests. Nextest splits
/// its tests over the legs by name hash, `hash:K/N`. When the GPU library suite runs, it runs in one
/// process on leg N with the translation report and the doctests (seconds), and nextest splits over
/// legs 1 to N-1 instead, `hash:K/(N-1)`, so leg N runs no nextest tests. Without the GPU suite every
/// leg runs a nextest share, and leg N also runs the rest. With N=1 the one leg runs everything, as an
/// unsharded gate does (`hash:1/1` is every nextest test). Every leg works out the same split from the
/// same plan, so any N gives each test to exactly one leg. A leg that runs from a nextest archive
/// runs only `hash:K/N` of the nextest tests: the build job runs the rest once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shard {
    /// 1..=n
    pub k: u32,
    pub n: u32,
}

/// A number in `--shard`: decimal digits only, so `+2` and `-1` are refused.
fn shard_number(t: &str) -> Option<u32> {
    if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) { t.parse().ok() } else { None }
}

impl Shard {
    pub fn parse(s: &str) -> Result<Shard, String> {
        let bad = || format!("--shard takes K/N with 1 <= K <= N, got `{s}`");
        let (k, n) = s.split_once('/').ok_or_else(bad)?;
        let (k, n) = (shard_number(k).ok_or_else(bad)?, shard_number(n).ok_or_else(bad)?);
        if k == 0 || k > n {
            return Err(bad());
        }
        Ok(Shard { k, n })
    }

    /// The `--shard K/N` or `--shard=K/N` in `args`. A second one, or a `--shard` with no value, is an error.
    pub fn from_args(args: &[String]) -> Result<Option<Shard>, String> {
        let mut found = None;
        for (i, arg) in args.iter().enumerate() {
            let value = if arg == "--shard" {
                args.get(i + 1).map(String::as_str).ok_or("--shard needs K/N")?
            } else if let Some(value) = arg.strip_prefix("--shard=") {
                value
            } else {
                continue;
            };
            if found.replace(Shard::parse(value)?).is_some() {
                return Err("--shard given twice: pass one K/N".into());
            }
        }
        Ok(found)
    }

    /// The nextest partition this leg runs; None when the leg runs only the GPU suite and the rest.
    fn partition(self, gpu_leg: bool) -> Option<String> {
        if gpu_leg && self.n > 1 { (self.k < self.n).then(|| format!("hash:{}/{}", self.k, self.n - 1)) } else { Some(format!("hash:{}/{}", self.k, self.n)) }
    }
}

impl TestPlan {
    fn includes(&self, name: &str) -> bool {
        self.packages.is_empty() || self.packages.iter().any(|p| p == name)
    }

    /// Whether the GPU library suite runs, in one process beside nextest.
    fn gpu_suite(&self) -> bool {
        self.nextest && self.includes("effectcraft-gpu")
    }

    /// This leg's nextest partition: Some(None) runs every nextest test, None none of them.
    fn nextest_share(&self) -> Option<Option<String>> {
        match self.shard {
            None => Some(None),
            Some(s) => s.partition(self.gpu_suite() && self.archive_file.is_none()).map(Some),
        }
    }

    /// Whether this leg runs the tests outside nextest's: the GPU suite, the translation report and
    /// the doctests. An archive's shards never do: the build job runs them (`ci --after-archive`).
    fn runs_rest(&self) -> bool {
        self.archive_file.is_none() && self.shard.is_none_or(|s| s.k == s.n)
    }

    /// `--workspace`, unless `cargo test` runs a package selection.
    fn build_selection(&self) -> Vec<String> {
        if self.packages.is_empty() || self.nextest {
            vec!["--workspace".into()]
        } else {
            self.packages.iter().flat_map(|p| ["-p".into(), p.clone()]).collect()
        }
    }

    /// The nextest filter: the selected packages, without the GPU suite, which runs separately.
    fn filter(&self) -> String {
        const NOT_GPU: &str = "not package(effectcraft-gpu)";
        if self.packages.is_empty() {
            return NOT_GPU.into();
        }
        let any: Vec<String> = self.packages.iter().map(|p| format!("package(={p})")).collect();
        format!("({}) & {NOT_GPU}", any.join(" | "))
    }

    /// Lib, bin and integration tests. `record` asks Cargo for the JSON messages a unit record keeps.
    pub fn test_command(&self, record: bool) -> Command {
        let mut c = Command::new(env!("CARGO"));
        if self.nextest {
            c.args(["nextest", "run"]);
            // A selected package can have no tests, or only GPU tests that run separately, and a
            // share of a few packages' tests can be empty. The whole workspace's tests, or a share of
            // them, are never empty, so there an empty run still fails.
            if !self.packages.is_empty() {
                c.arg("--no-tests=pass");
            }
            // The archive holds the built tests: nextest takes no build options with it.
            if let Some(archive) = &self.archive_file {
                c.arg("--archive-file").arg(archive).args(["--workspace-remap", ".", "--no-fail-fast", "-E", &self.filter()]);
                if let Some(Some(p)) = self.nextest_share() {
                    c.args(["--partition", &p]);
                }
                return c;
            }
        } else {
            c.arg("test");
        }
        c.args(self.build_selection());
        if self.nextest || self.packages.is_empty() || self.has_lib {
            c.arg("--lib");
        }
        c.args(["--bins", "--tests", "--no-fail-fast"]);
        if record {
            c.args(if self.nextest { ["--cargo-message-format", JSON_MESSAGES] } else { ["--message-format", JSON_MESSAGES] });
        }
        if self.nextest {
            c.args(["-E", &self.filter()]);
            if let Some(Some(p)) = self.nextest_share() {
                c.args(["--partition", &p]);
            }
        }
        c
    }

    /// `ci --archive`: builds the workspace's lib, bin and integration tests, as `test_command` does,
    /// into a nextest archive for the shard legs.
    pub fn archive_command(&self, archive: &std::path::Path, record: bool) -> Command {
        let mut c = Command::new(env!("CARGO"));
        c.args(["nextest", "archive", "--archive-file"]).arg(archive).args(self.build_selection()).args(["--lib", "--bins", "--tests"]);
        if record {
            c.args(["--cargo-message-format", JSON_MESSAGES]);
        }
        c
    }

    /// Doctests. A workspace build runs only the selected packages' through libtest name filters:
    /// a doctest's name starts with its file's path from the workspace root.
    pub fn doctest_command(&self, record: bool) -> Command {
        let mut c = Command::new(env!("CARGO"));
        c.arg("test").args(self.build_selection()).args(["--doc", "--no-fail-fast"]);
        if record {
            c.args(["--message-format", JSON_MESSAGES]);
        }
        if self.nextest && !self.packages.is_empty() {
            // rustdoc names a doctest with its file's path in the platform's separator
            let sep = std::path::MAIN_SEPARATOR_STR;
            c.arg("--").args(self.dirs.iter().map(|d| format!("{}{sep}", d.replace('/', sep))));
        }
        c
    }

    /// The commands `run` runs, for `ci --affected --dry-run`, or the error `run` gives instead.
    pub fn describe(&self) -> Result<Vec<String>, String> {
        self.check_shard()?;
        let mut v = vec![];
        if self.nextest_share().is_some() {
            v.push(shown(&self.test_command(false)));
        }
        if self.runs_rest() {
            v.extend(self.describe_rest());
        }
        Ok(v)
    }

    /// The tests outside nextest's that `run_rest` runs, for a dry run.
    pub fn describe_rest(&self) -> Vec<String> {
        let mut v = vec![];
        let build = shown(Command::new(env!("CARGO")).arg("test").args(self.build_selection()).args(["--lib", "--bins", "--tests", "--no-run"]));
        if self.gpu_suite() {
            v.push(format!("effectcraft-gpu lib test binary from `{build}`, in one process"));
        }
        if self.includes("effectcraft-ui-egui") {
            v.push(format!("effectcraft-ui-egui lib test binary from `{build}` missing_translations_report --ignored --nocapture"));
        }
        if self.doctests {
            v.push(shown(&self.doctest_command(false)));
        }
        v
    }

    /// A shard needs nextest, which splits the tests; `cargo test` cannot, so every leg would run them all.
    /// `describe` and `run` both check it first, so a dry run gives the error that a real run gives.
    fn check_shard(&self) -> Result<(), String> {
        if self.shard.is_some() && !self.nextest {
            return Err("--shard needs cargo-nextest: cargo test cannot split the tests (install: cargo install cargo-nextest --locked)".into());
        }
        Ok(())
    }

    /// The unit record of a leg that saves the cache, with `cargo xtask`'s own units in it: this
    /// binary was built for the run, and the trim would drop units nobody recorded.
    fn record() -> Option<std::path::PathBuf> {
        let record = unit_record();
        if let Some(r) = &record {
            let mut c = Command::new(env!("CARGO"));
            c.args(["build", "--quiet", "--package", "xtask", "--bins", "--message-format", JSON_MESSAGES]);
            if let Err(e) = run_recording(&mut c, r) {
                eprintln!("ci: xtask's build units are not recorded: {e}");
            }
        }
        record
    }

    fn run(&self) -> Result<(), String> {
        self.check_shard()?;
        if !self.nextest {
            println!("cargo-nextest not found, running cargo test (install: cargo install cargo-nextest --locked)");
        }
        // An archive's shard builds nothing, so it has nothing to record.
        let record = if self.archive_file.is_some() { None } else { Self::record() };
        let record = record.as_deref();
        let mut runs = vec![];
        if self.nextest_share().is_some() {
            runs.push(run_recorded(&mut self.test_command(record.is_some()), record));
        }
        if self.runs_rest() {
            runs.extend(self.run_rest(record));
        }
        // Last: its base tree builds in this target directory.
        if let Some(r) = red_check::gate() {
            runs.push(r);
        }
        let failed: Vec<String> = runs.into_iter().filter_map(Result::err).collect();
        if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) }
    }

    /// `ci --archive`: the build job's test build, into the archive at `NEXTEST_ARCHIVE_FILE`.
    fn archive(&self) -> Result<(), String> {
        if !self.nextest {
            return Err("--archive needs cargo-nextest (install: cargo install cargo-nextest --locked)".into());
        }
        let archive = std::env::var_os("NEXTEST_ARCHIVE_FILE")
            .filter(|v| !v.is_empty())
            .ok_or("--archive writes the archive NEXTEST_ARCHIVE_FILE names, and it is not set")?;
        let record = Self::record();
        run_recorded(&mut self.archive_command(std::path::Path::new(&archive), record.is_some()), record.as_deref())
    }

    /// `ci --after-archive`: on the build job, after the archive, the tests the shards leave out
    /// (the GPU suite, the translation report, the doctests) from the same build, then red-check.
    pub fn after_archive(&self) -> Result<(), String> {
        // `ci --archive` recorded xtask's units on this job already.
        let record = unit_record();
        let mut runs = self.run_rest(record.as_deref());
        if let Some(r) = red_check::gate() {
            runs.push(r);
        }
        let failed: Vec<String> = runs.into_iter().filter_map(Result::err).collect();
        if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) }
    }

    /// The tests outside nextest's: the GPU suite, the translation report and the doctests.
    fn run_rest(&self, record: Option<&std::path::Path>) -> Vec<Result<(), String>> {
        let mut runs = vec![];
        let selection = self.build_selection();
        if self.gpu_suite() {
            // GPU tests share one device, so reuse the selected build in one libtest process.
            runs.push(lib_test_binary("effectcraft-gpu", &selection, record).and_then(|mut c| run(&mut c)));
        }
        // The always-passing report is #[ignore]d, so no test run runs it; it runs here, from the
        // binary already built, with --nocapture so its output shows.
        if self.includes("effectcraft-ui-egui") {
            runs.push(
                lib_test_binary("effectcraft-ui-egui", &selection, record)
                    .and_then(|mut c| run(c.args(["missing_translations_report", "--ignored", "--nocapture"]))),
            );
        }
        if self.doctests {
            runs.push(run_recorded(&mut self.doctest_command(record.is_some()), record));
        }
        runs
    }
}

/// Cargo's JSON messages with diagnostics rendered for people on stderr, the format
/// actions/cache-trim reads.
const JSON_MESSAGES: &str = "json-render-diagnostics";

/// The file actions/rust-cache names in `CRAFT_CACHE_UNITS` on a CI leg that saves the cache:
/// actions/cache-trim keeps only the build units recorded in it (Cargo's `{"reason":…}` lines).
fn unit_record() -> Option<std::path::PathBuf> {
    std::env::var_os("CRAFT_CACHE_UNITS").filter(|v| !v.is_empty()).map(std::path::PathBuf::from)
}

/// A command line for people: the program's file name and the arguments, quoted where needed.
fn shown(cmd: &Command) -> String {
    let program = std::path::Path::new(cmd.get_program()).file_stem().unwrap_or(cmd.get_program()).to_string_lossy().into_owned();
    let args = cmd.get_args().map(|a| {
        let a = a.to_string_lossy();
        if a.is_empty() || a.contains(|c: char| !(c.is_ascii_alphanumeric() || "-_=./,:@".contains(c))) { format!("'{a}'") } else { a.into_owned() }
    });
    std::iter::once(program).chain(args).collect::<Vec<_>>().join(" ")
}

/// `run`, appending the command's Cargo JSON messages to `record` when there is one.
fn run_recorded(cmd: &mut Command, record: Option<&std::path::Path>) -> Result<(), String> {
    match record {
        Some(r) => run_recording(cmd, r),
        None => run(cmd),
    }
}

/// Runs `cmd`, appending the stdout lines that are Cargo messages to `record` and passing the
/// others (test output) through.
fn run_recording(cmd: &mut Command, record: &std::path::Path) -> Result<(), String> {
    use std::io::{BufRead, Write};
    cmd.envs(ci_required_env(|k| std::env::var_os(k)));
    eprintln!("$ {cmd:?}");
    let mut file = match std::fs::OpenOptions::new().create(true).append(true).open(record) {
        Ok(f) => Some(f),
        Err(e) => {
            eprintln!("ci: opening {} failed, its units are not recorded: {e}", record.display());
            None
        }
    };
    let mut child = cmd.stdout(std::process::Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let mut unrecorded = None;
    if let Some(out) = child.stdout.take() {
        let mut stdout = std::io::stdout().lock();
        for line in std::io::BufReader::new(out).split(b'\n').map_while(Result::ok) {
            let r = if line.starts_with(br#"{"reason":"#) {
                file.as_mut().map_or(Ok(()), |f| f.write_all(&line).and_then(|()| f.write_all(b"\n")))
            } else {
                stdout.write_all(&line).and_then(|()| stdout.write_all(b"\n"))
            };
            if let Err(e) = r {
                unrecorded.get_or_insert(e);
            }
        }
    }
    let st = child.wait().map_err(|e| e.to_string())?;
    if let Some(e) = unrecorded {
        eprintln!("ci: writing {} or stdout failed: {e}", record.display());
    }
    if st.success() { Ok(()) } else { Err(format!("failed: {cmd:?}")) }
}

/// A command running `package`'s lib test binary from the test build above, the way `cargo test`
/// runs it (from the package directory), found with `--no-run` and the same package selection
/// so nothing rebuilds: `cargo test -p <package>` resolves features for that package alone and
/// recompiles much of the workspace.
fn lib_test_binary(package: &str, selection: &[String], record: Option<&std::path::Path>) -> Result<Command, String> {
    let out = Command::new(env!("CARGO"))
        .arg("test")
        .args(selection)
        .args(["--lib", "--bins", "--tests", "--no-run", "--message-format", JSON_MESSAGES])
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| format!("cargo test --no-run: {e}"))?;
    if !out.status.success() {
        return Err(format!("cargo test --no-run: exited with {}", out.status));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    if let Some(r) = record {
        use std::io::Write;
        let lines: String = stdout.lines().filter(|l| l.starts_with(r#"{"reason":"#)).flat_map(|l| [l, "\n"]).collect();
        if let Err(e) = std::fs::OpenOptions::new().create(true).append(true).open(r).and_then(|mut f| f.write_all(lines.as_bytes())) {
            eprintln!("ci: writing {} failed: {e}", r.display());
        }
    }
    let lib = package.replace('-', "_");
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|m| {
            m["reason"] == "compiler-artifact"
                && m["profile"]["test"] == true
                && m["target"]["name"] == lib.as_str()
                && m["target"]["kind"].as_array().is_some_and(|k| k.iter().any(|k| k == "lib"))
        })
        .and_then(|m| {
            let mut c = Command::new(m["executable"].as_str()?);
            c.current_dir(std::path::Path::new(m["manifest_path"].as_str()?).parent()?);
            Some(c)
        })
        .ok_or_else(|| format!("no {package} lib test binary in the test build"))
}

/// Which gate steps `cargo xtask ci` runs: `--lint` every check except running the tests (CI's
/// `lint` leg; clippy still checks the test targets), `--tests` the tests (the `gate` leg), neither
/// of them everything. `--archive` and `--after-archive` split the tests' build job when the shard
/// legs run from a nextest archive: the build into the archive, then the tests outside nextest's.
/// Each runs the audio backend check first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    All,
    Lint,
    Tests,
    Archive,
    AfterArchive,
}

impl Part {
    pub fn from_args(args: &[String]) -> Result<Part, String> {
        let flags = [("--lint", Part::Lint), ("--tests", Part::Tests), ("--archive", Part::Archive), ("--after-archive", Part::AfterArchive)];
        let given: Vec<Part> = flags.iter().filter(|(flag, _)| args.iter().any(|a| a == flag)).map(|(_, part)| *part).collect();
        match given[..] {
            [] => Ok(Part::All),
            [part] => Ok(part),
            _ => Err("ci: pass one of --lint, --tests, --archive and --after-archive".into()),
        }
    }

    /// Whether this part runs a step of `leg`.
    pub fn runs(self, leg: Leg) -> bool {
        match self {
            Part::All => true,
            Part::Lint => leg != Leg::Tests,
            Part::Tests | Part::Archive | Part::AfterArchive => leg != Leg::Lint,
        }
    }
}

/// The CI leg a gate step belongs to: `Tests` runs on `gate`, `Lint` on `lint`, `Both` on each.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Leg {
    Lint,
    Tests,
    Both,
}

/// Every stage runs even when an earlier one fails, so one run reports all the problems.
fn ci(part: Part, shard: Option<Shard>) -> Result<(), String> {
    let tests = move || match part {
        Part::Archive => tests_plan(None).archive(),
        Part::AfterArchive => tests_plan(None).after_archive(),
        _ => tests(shard),
    };
    let stages: [(&str, Leg, &dyn Fn() -> Result<(), String>); 10] = [
        ("audio backend", Leg::Both, &audio_backend),
        ("fmt", Leg::Lint, &|| run(Command::new(env!("CARGO")).args(["fmt", "--check"]))),
        ("clippy", Leg::Lint, &|| run(Command::new(env!("CARGO")).args(["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"]))),
        ("tests", Leg::Tests, &tests),
        ("pdf-deps", Leg::Lint, &|| pdf_deps::run(&root())),
        ("lock-patches", Leg::Lint, &|| lock_patches::run(&root())),
        ("layers", Leg::Lint, &layers),
        ("assets", Leg::Lint, &assets),
        ("test-binaries", Leg::Lint, &test_binaries::run),
        ("wasm", Leg::Lint, &wasm),
    ];
    let failed: Vec<&str> = stages
        .iter()
        .filter(|(_, leg, _)| part.runs(*leg))
        .filter_map(|(name, _, stage)| stage().map_err(|e| eprintln!("ci: {name} failed: {e}")).err().map(|()| *name))
        .collect();
    if failed.is_empty() { Ok(()) } else { Err(format!("ci failed: {}", failed.join(", "))) }
}

fn main() -> ExitCode {
    let task = std::env::args().nth(1).unwrap_or_default();
    let r = match task.as_str() {
        "layers" => layers(),
        "wasm" => wasm(),
        "assets" => assets(),
        "test-binaries" => test_binaries::run(),
        "pdf-deps" => pdf_deps::run(&root()),
        "lock-patches" => lock_patches::run(&root()),
        "aep-corpus" => aep_corpus::run(&root(), &std::env::args().skip(2).collect::<Vec<_>>()),
        "ci" => {
            let rest: Vec<String> = std::env::args().skip(2).collect();
            for (k, v) in ci_required_env(|k| std::env::var_os(k)) {
                println!("ci: CI is set, so {k}={v}: the effectcraft-gpu tests fail instead of skipping without a GPU");
            }
            match (Part::from_args(&rest), Shard::from_args(&rest)) {
                (Err(e), _) | (_, Err(e)) => Err(e),
                (Ok(part), Ok(Some(_))) if part != Part::Tests => Err("ci: --shard splits the tests, so it needs --tests".into()),
                // The shards filter the archive's tests, so it holds the whole workspace's, as main's cache does.
                (Ok(Part::Archive), _) if rest.iter().any(|a| a == "--affected") => {
                    Err("ci: --archive builds the whole workspace's tests, so it takes no --affected".into())
                }
                (Ok(part), Ok(shard)) if rest.iter().any(|a| a == "--affected") => affected::run(&root(), &rest, part, shard),
                (Ok(part), Ok(shard)) => ci(part, shard),
            }
        }
        "audio-backend" => audio_backend(),
        "web" => web(&std::env::args().skip(2).collect::<Vec<_>>()),
        "red-check" => return red_check::main(&std::env::args().skip(2).collect::<Vec<_>>()),
        "bench" => bench::run(&root(), &std::env::args().skip(2).collect::<Vec<_>>()),
        "ico" => {
            let rest: Vec<String> = std::env::args().skip(2).collect();
            ico::run(&rest.iter().map(String::as_str).collect::<Vec<_>>())
        }
        "version" => {
            let rest: Vec<String> = std::env::args().skip(2).collect();
            version::run(&root(), &rest.iter().map(String::as_str).collect::<Vec<_>>())
        }
        _ => Err("usage: cargo xtask <layers|assets|test-binaries|pdf-deps|lock-patches|aep-corpus [--dir DIR]|wasm|web [--dev] [--serve PORT]|ico OUT.ico IN.png…|version [set X.Y.Z]|ci [--lint|--tests [--shard K/N|--shard=K/N]|--archive|--after-archive] [--affected [--base REV] [--dry-run]]|audio-backend|red-check [--base REV] [--dry-run] [--share-target]|bench [--bin CLI] [--quick] [--project F --comp C] [--compare OLD.jsonl] (--help)>".into()),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// The workspace root (the parent of `xtask/`).
pub fn root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().map(std::path::Path::to_path_buf).unwrap_or_else(|| std::path::PathBuf::from("."))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::audio_backend_missing_hint;

    #[test]
    fn alsa_missing_names_the_package_for_each_distro() {
        let e = audio_backend_missing_hint(None);
        for want in ["alsa-lib-devel", "libasound2-dev", "alsa-lib", "pkg-config", "PKG_CONFIG_PATH"] {
            assert!(e.contains(want), "hint lost `{want}`:\n{e}");
        }
    }

    #[test]
    fn alsa_missing_appends_pkg_config_s_own_detail() {
        let e = audio_backend_missing_hint(Some("Package 'alsa' not found"));
        assert!(e.contains("pkg-config said: Package 'alsa' not found"), "detail lost:\n{e}");
    }
}

#[cfg(test)]
mod ci_env_tests {
    use super::ci_required_env;
    use std::ffi::OsString;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let vars: Vec<(String, OsString)> = vars.iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect();
        move |k| vars.iter().find(|(name, _)| name == k).map(|(_, v)| v.clone())
    }

    #[test]
    fn ci_requires_a_gpu_unless_the_job_says_otherwise() {
        // (environment, what xtask adds)
        let cases: &[(&[(&str, &str)], &[(&str, &str)])] = &[
            (&[], &[]),
            (&[("CI", "true")], &[("EFFECTCRAFT_REQUIRE_GPU", "1")]),
            (&[("CI", "1")], &[("EFFECTCRAFT_REQUIRE_GPU", "1")]),
            (&[("CI", "")], &[]),
            (&[("CI", "false")], &[]),
            (&[("CI", "0")], &[]),
            // the job's own choice wins
            (&[("CI", "true"), ("EFFECTCRAFT_REQUIRE_GPU", "0")], &[]),
            (&[("CI", "true"), ("EFFECTCRAFT_REQUIRE_GPU", "1")], &[]),
            (&[("EFFECTCRAFT_REQUIRE_GPU", "1")], &[]),
        ];
        for (vars, want) in cases {
            assert_eq!(ci_required_env(env(vars)), *want, "{vars:?}");
        }
    }
}

#[cfg(test)]
mod serve_tests {
    #[test]
    fn served_files_stay_inside_the_served_folder() {
        let dir = std::path::Path::new("/srv/dist");
        for p in ["/..//etc/passwd", "/....//....//etc/passwd", "//etc/passwd", "/..\\..\\x", "/C:/Windows/win.ini", "/a/../../b"] {
            let f = super::served_file(dir, p);
            assert!(f.starts_with(dir) && f.components().count() > dir.components().count(), "{p} -> {}", f.display());
            assert!(!f.components().any(|c| matches!(c, std::path::Component::ParentDir)), "{p} -> {}", f.display());
        }
        assert_eq!(super::served_file(dir, "/"), dir.join("index.html"));
        assert_eq!(super::served_file(dir, "/pkg/app.wasm"), dir.join("pkg").join("app.wasm"));
    }
}

#[cfg(all(test, unix))]
mod record_tests {
    #[test]
    fn a_unit_record_that_cannot_open_warns_and_the_command_still_runs() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("missing").join("units.jsonl");
        let marker = dir.path().join("ran");
        super::run_recording(std::process::Command::new("sh").args(["-c", r#"touch "$0""#]).arg(&marker), &record).unwrap();
        assert!(marker.exists());
        assert!(!record.exists());
    }

    #[test]
    fn a_unit_record_keeps_cargo_messages_and_appends() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("units.jsonl");
        std::fs::write(&record, "{\"reason\":\"earlier\"}\n").unwrap();
        let script = r#"printf '%s\n' '{"reason":"compiler-artifact","executable":null}' '(a test output line, passed through)' '{"reason":"build-finished","success":true}'"#;
        super::run_recording(std::process::Command::new("sh").args(["-c", script]), &record).unwrap();
        let lines: Vec<String> = std::fs::read_to_string(&record).unwrap().lines().map(str::to_string).collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines.iter().all(|l| l.starts_with(r#"{"reason":"#)), "{lines:?}");
        assert!(super::run_recording(std::process::Command::new("sh").args(["-c", "exit 3"]), &record).is_err());
    }
}
