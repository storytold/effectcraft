//! Use --dir PATH for portable media and disk caches, --direct-gpu with --play and --gpu
//! to test native 8-bit textures, or --cpu-preview "Performance first" to select a CPU policy.
//! Background caching benchmark: how fast the RAM preview fills a comp, and where the time goes.
//!
//! `cargo run --release -p effectcraft-ui-egui --example cache_bench -- [options]`
//!
//! Without `--project` it builds a comp like a typical edit: eight 1080p30 H.264 clips one after
//! another (encoded once into `target/cache-bench/media` with the Render Queue, no committed
//! media) under an adjustment layer with Gaussian Blur. It then fills the comp's RAM preview the
//! way idle caching does, through [`Frames`], and prints frames per second with the decoder,
//! footage-cache and disk-cache counters.
//!
//! Options: `--project P --comp C` (a saved project's comp instead), `--scale S` (render scale,
//! default 0.5: a viewer at half size), `--frames N` (frames to cache, default the whole comp),
//! `--slots N` (frames in flight, at least 1, default one per lane as the app does when idle),
//! `--lane-width W` (threads per lane; the app's default when absent; `--play` takes it too),
//! `--disk` (with a fresh disk cache in `target/cache-bench/disk`), `--no-adjustment`,
//! `--gpu` (composite on a GPU of its own, as the desktop app does with Mercury GPU Acceleration:
//! the GPU or the CPU, whichever Auto measures faster per comp, read back to the CPU; the viewer's
//! backend), `--backend cpu|gpu|auto` (with `--gpu`: force one compositor, default `auto`).
//! `--verify-gpu-cache` compares each packed RAM frame to the float GPU readback after timing.
//! `--revisit` checks a forward loop and a reverse scrub after the fill, without pacing.
//! Add `--direct-gpu` to retain native textures instead of requesting RAM previews.
//! Use a fresh 8-bit SDR project with `--gpu --backend gpu` and no disk cache.
//!
//! `--play SECS` instead plays the comp in the app (headless, a viewer at 100 %, Resolution
//! Auto, nothing cached, Cache Frames When Idle off) for SECS seconds of wall time, as a first
//! playback, and prints the frames shown per second, the time stalled and the scale it played at.
//! With `--gpu` the app composites on the GPU (Mercury Auto), otherwise on the CPU; `--res N`
//! sets the comp's Resolution to every N-th pixel instead of Auto.
//! Add `--uncapped` to `--play` to remove the harness sleep. UI steps can repeat a frame.
//! The composition clock still determines when the next picture is due.
//! `--idle SECS` runs the same editor with Cache Frames When Idle on and playback stopped.
//! Use `--gpu --direct-gpu --res 1 --uncapped` with a saved composition for a native fill.

use std::sync::Arc;
use std::time::{Duration, Instant};

use effectcraft_engine::Session;
use effectcraft_engine::project::ItemId;
use effectcraft_engine::render::RenderOpts;
use effectcraft_ui_egui::frames::{FrameKey, Frames, RenderSource, opts_hash};
use serde_json::{Value, json};

fn arg(name: &str) -> Option<String> {
    let a: Vec<String> = std::env::args().collect();
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1).cloned())
}

/// `--lane-width W`: threads per frame lane (the app's default when absent).
fn lane_width() -> Option<usize> {
    arg("--lane-width").and_then(|v| v.parse().ok())
}

fn run(s: &mut Session, cmd: &str, p: Value) -> Value {
    s.execute(cmd, p).unwrap_or_else(|e| panic!("{cmd}: {e}"))
}

/// Eight copies of one generated clip (separate files: separate decoders, as with real clips).
fn clips(dir: &std::path::Path) -> Vec<String> {
    let media = dir.join("media");
    std::fs::create_dir_all(&media).expect("media folder");
    let first = media.join("clip0.mp4");
    if !first.exists() {
        eprintln!("encoding the source clip (once)…");
        let mut s = effectcraft_host::session();
        run(&mut s, "comp.new", json!({"name": "Src", "width": 1920, "height": 1080, "frameRate": 30, "duration": 4.25}));
        let l = run(&mut s, "layer.newSolid", json!({"color": "#808080"}))["layer"].clone();
        run(&mut s, "effect.apply", json!({"layers": [l], "effect": "Fractal Noise"}));
        run(&mut s, "prop.addKey", json!({"layer": l, "path": "effects/#1/evolution", "time": 0.0, "value": 0.0}));
        run(&mut s, "prop.addKey", json!({"layer": l, "path": "effects/#1/evolution", "time": 4.25, "value": 720.0}));
        run(&mut s, "renderQueue.add", json!({"comp": "Src", "format": "h264", "output": first.to_string_lossy()}));
        run(&mut s, "renderQueue.render", json!({"wait": true}));
    }
    (0..8)
        .map(|i| {
            let p = media.join(format!("clip{i}.mp4"));
            if !p.exists() {
                std::fs::copy(&first, &p).expect("copy clip");
            }
            p.to_string_lossy().to_string()
        })
        .collect()
}

fn main() {
    let verify = std::env::args().any(|a| a == "--verify-gpu-cache");
    let revisit = std::env::args().any(|a| a == "--revisit");
    let idle = std::env::args().any(|a| a == "--idle");
    if idle && (arg("--play").is_some() || verify || revisit || arg("--idle").and_then(|v| v.parse::<f64>().ok()).is_none_or(|t| !t.is_finite() || t <= 0.0)) {
        eprintln!("--idle requires a positive duration and runs separately from playback, verification and revisits");
        std::process::exit(2);
    }
    if verify && revisit {
        eprintln!("run --verify-gpu-cache and --revisit separately");
        std::process::exit(2);
    }
    if (verify || revisit)
        && (arg("--play").is_some()
            || !std::env::args().any(|a| a == "--gpu")
            || arg("--backend").as_deref() != Some("gpu")
            || std::env::args().any(|a| a == "--disk"))
    {
        let mode = if revisit { "--revisit" } else { "--verify-gpu-cache" };
        eprintln!("{mode} requires --gpu --backend gpu without --play or --disk");
        std::process::exit(2);
    }
    let dir =
        arg("--dir").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/cache-bench"));
    let mut s = effectcraft_host::session();
    let pool = Arc::new(effectcraft_media::MediaPool::new());
    s.footage = pool.clone();
    // Never clear an existing directory under a user-supplied media location.
    let disk_guard;
    if std::env::args().any(|a| a == "--disk") {
        std::fs::create_dir_all(&dir).expect("benchmark directory");
        disk_guard = tempfile::tempdir_in(&dir).expect("private disk cache");
        let disk = disk_guard.path();
        s.prefs.disk.disk_cache_enabled = true;
        s.prefs.disk.disk_cache_folder = disk.to_string_lossy().to_string();
        s.configure_disk_cache();
    }
    let cid = match arg("--project") {
        Some(p) => {
            run(&mut s, "file.open", json!({"path": p}));
            let comp = match arg("--comp") {
                Some(c) => s.project.comps().find(|(id, _)| s.project.item(**id).is_some_and(|it| it.name == c) || id.0.to_string() == c).map(|(id, _)| *id),
                None => s.active_comp_id(),
            };
            comp.unwrap_or_else(|| {
                eprintln!("no such composition: {}", arg("--comp").unwrap_or_else(|| "(no active comp; pass --comp)".into()));
                std::process::exit(2)
            })
        }
        None => {
            let paths = clips(&dir);
            let cid = ItemId(
                run(&mut s, "comp.new", json!({"name": "Edit", "width": 1920, "height": 1080, "frameRate": 30, "duration": 34}))["comp"]
                    .as_u64()
                    .expect("comp"),
            );
            let items = run(&mut s, "file.import", json!({"paths": paths}))["items"].clone();
            for (i, item) in items.as_array().expect("items").iter().enumerate() {
                let l = run(&mut s, "layer.addItem", json!({"item": item}))["layer"].as_u64().expect("layer");
                let c = Arc::make_mut(&mut s.project).comp_mut(cid).expect("comp");
                let fr = c.frame_rate;
                let l = c.layer_mut(effectcraft_engine::project::LayerId(l)).expect("layer");
                let at = fr.tick_of(i as i64 * 1275 / 10);
                (l.start_time, l.in_point, l.out_point) = (at, at, fr.tick_of((i as i64 + 1) * 1275 / 10));
            }
            if !std::env::args().any(|a| a == "--no-adjustment") {
                let adj = run(&mut s, "layer.newAdjustment", json!({}))["layer"].clone();
                run(&mut s, "effect.apply", json!({"layers": [adj], "effect": "Gaussian Blur"}));
                run(&mut s, "prop.set", json!({"layer": adj, "path": "effects/#1/blurriness", "value": 4.0}));
            }
            cid
        }
    };
    if let Some(secs) = arg(if idle { "--idle" } else { "--play" }).and_then(|v| v.parse().ok()) {
        viewer(s, cid, secs, std::env::args().any(|a| a == "--gpu"), idle);
        return;
    }
    let comp = s.project.comp(cid).expect("comp").clone();
    let total = comp.frame_rate.frame_at(comp.duration);
    let n = arg("--frames").and_then(|v| v.parse().ok()).unwrap_or(total).min(total);
    let scale: f64 = arg("--scale").and_then(|v| v.parse().ok()).unwrap_or(0.5);

    let frames = lane_width().map_or_else(Frames::default, Frames::with_lane_width);
    // (as Cache Frames When Idle: one frame per lane, see `app/prefetch.rs`)
    let slots: usize = arg("--slots").and_then(|v| v.parse().ok()).map(|n: usize| n.max(1)).unwrap_or(frames.lanes());
    // Raise the local RAM ceiling. The shared budget and GPU limits still apply.
    frames.set_budget(64 << 30);
    use effectcraft_engine::render::Backend;
    let backend = match arg("--backend").as_deref() {
        Some("cpu") => Backend::Cpu,
        Some("gpu") => Backend::Gpu,
        _ => Backend::Auto,
    };
    let opts = RenderOpts { scale, motion_blur: true, backend, ..Default::default() };
    let gpu = std::env::args().any(|a| a == "--gpu").then(|| {
        effectcraft_gpu::Gpu::headless().unwrap_or_else(|| {
            eprintln!("--gpu: no usable GPU adapter");
            std::process::exit(2)
        })
    });
    let src = RenderSource {
        project: s.project.clone(),
        footage: s.footage.clone(),
        expr: s.expr.clone(),
        layer_cache: s.layer_cache.clone(),
        gpu,
        gpu_display: revisit && std::env::args().any(|a| a == "--direct-gpu"),
        disk: if revisit { None } else { s.disk_cache.clone() },
    };
    let series = FrameKey {
        revision: 1,
        content: frames.content_of(&src.project, 1, cid),
        comp: cid.0,
        frame: 0,
        scale: (scale * 1000.0).round() as u32,
        view: 0,
        opts: opts_hash(&opts),
    };

    eprintln!(
        "caching {n} frames of {}×{} at scale {scale} with {slots} in flight on {} lanes{}…",
        comp.width,
        comp.height,
        frames.lanes(),
        if src.gpu.is_some() { " on the GPU" } else { "" }
    );
    let before = effectcraft_gpu::transfer_totals();
    let previous = packed_previews();
    let initial = frames.completed_frames();
    let (gop0, t0) = (effectcraft_media::gop_stats(), Instant::now());
    let mut next = 0;
    loop {
        while next < n && frames.inflight() < slots {
            frames.request_background(&src, FrameKey { frame: next, ..series }, cid, comp.frame_rate.tick_of(next), opts);
            next += 1;
        }
        if next >= n && frames.inflight() == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let secs = t0.elapsed().as_secs_f64();
    let after = effectcraft_gpu::transfer_totals();
    let packed = packed_previews();
    let count = packed.count - previous.count;
    if src.gpu.is_some() {
        println!(
            "image transfers   {} bytes uploaded, {} bytes read back, including {count} packed previews ({} bytes)",
            after.upload_bytes - before.upload_bytes,
            after.readback_bytes - before.readback_bytes,
            packed.bytes - previous.bytes
        );
    }
    let gop = effectcraft_media::gop_stats();
    let cached = frames.cached_frames(&series).len();
    println!("GPU scheduling    {}", frames.preview_admission());
    let completed = frames.completed_frames().saturating_sub(initial);
    // Keep the original line for consumers of complete, fully retained fills.
    let label = if completed == cached as u64 { "frames cached" } else { "frames completed" };
    println!("{label:<18}{completed}/{n} in {secs:.2} s: {:.1} frames/s, {:.1} ms each", completed as f64 / secs, secs * 1000.0 / completed.max(1) as f64);
    println!("frames retained   {cached}/{n} at the end of the run");
    println!(
        "video decoding    {:.2} s in decoders, {} samples decoded, {} seeks, {} cache hits",
        (gop.decode_ns - gop0.decode_ns) as f64 / 1e9,
        gop.decoded - gop0.decoded,
        gop.seeks - gop0.seeks,
        gop.hits - gop0.hits
    );
    if let Some(g) = &src.gpu
        && let Some(p) = effectcraft_engine::render::Accelerator::auto_pick(g)
        && let Some(a) = p.stats(effectcraft_engine::render::AutoKey::new(cid, scale, false))
    {
        let ms = |v: Option<f64>| v.map_or("–".into(), |v| format!("{v:.1} ms"));
        println!("auto (Mercury)    GPU {} over {} frames, CPU {} over {} frames", ms(a.gpu_ms), a.gpu_frames, ms(a.cpu_ms), a.cpu_frames);
    }
    let p = pool.stats();
    println!("footage cache     {} hits, {} misses, {} frames ({} MB) kept", p.hits, p.misses, p.frames, p.bytes >> 20);
    if let Some(dc) = &s.disk_cache {
        // (writes finish on the disk cache's own thread)
        let t = Instant::now();
        dc.flush();
        let flushed = t.elapsed().as_secs_f64();
        let d = dc.stats();
        println!("disk cache        {} written, {} dropped, {} entries ({} MB), flushed in {flushed:.2} s", d.writes, d.dropped, d.entries, d.bytes >> 20);
    }
    if revisit {
        if n <= 0 || completed != n as u64 {
            eprintln!("incomplete cold fill ({completed}/{n})");
            std::process::exit(1);
        }
        if let Err(message) = revisit_frames(&src, &frames, series, opts, n) {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
    if verify {
        if n <= 0 || count != n as u64 {
            eprintln!("expected {n} packed GPU previews, received {count}");
            std::process::exit(1);
        }
        if let Err(message) = verify_previews(&src, &frames, series, opts, cid, n) {
            eprintln!("{message}");
            std::process::exit(1);
        }
        println!("verified          {n} packed images match the float reference byte for byte");
    }
}

/// Feed one exact viewer request at a time. A late RAM copy can satisfy a
/// miss before a worker finishes, so count misses and completions separately.
fn revisit_frames(src: &RenderSource, frames: &Frames, series: FrameKey, opts: RenderOpts, n: i64) -> Result<(), String> {
    use effectcraft_ui_egui::frames::{FrameImage, Playhead};
    let cid = ItemId(series.comp);
    let comp = src.project.comp(cid).ok_or("no composition")?;
    for reverse in [false, true] {
        let name = if reverse { "reverse" } else { "loop" };
        let initial = frames.completed_frames();
        let before = effectcraft_gpu::transfer_totals();
        let (mut gpu, mut ram, mut misses) = (0, 0, 0);
        if reverse {
            frames.set_playhead(None);
        }
        for i in 0..n {
            let frame = if reverse { n - 1 - i } else { i };
            let key = FrameKey { frame, ..series };
            if !reverse {
                frames.set_playhead(Some(Playhead { series, cur: frame, start: 0, end: n - 1, step: 1, looping: true }));
            }
            match frames.get_for_viewer(&key, None) {
                Some((_, FrameImage::Gpu(_))) => gpu += 1,
                Some(_) => ram += 1,
                None => {
                    misses += 1;
                    let t = comp.frame_rate.tick_of(frame);
                    if reverse {
                        frames.request_urgent(src, key, cid, t, opts);
                    } else {
                        frames.request(src, key, cid, t, opts);
                    }
                    while frames.inflight() != 0 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    if frames.get_for_viewer(&key, None).is_none() {
                        return Err(format!("{name} missing frame {frame} after request"));
                    }
                }
            }
        }
        let after = effectcraft_gpu::transfer_totals();
        println!(
            "revisit {name}   {gpu} GPU hits, {ram} RAM hits, {misses} misses, {} worker results, {} bytes uploaded, {} bytes read back",
            frames.completed_frames().saturating_sub(initial),
            after.upload_bytes - before.upload_bytes,
            after.readback_bytes - before.readback_bytes,
        );
    }
    Ok(())
}

fn packed_previews() -> effectcraft_gpu::TransferCount {
    effectcraft_gpu::readback_reasons().into_iter().find(|(reason, _)| *reason == "ramPreviewRgba8").map(|(_, count)| count).unwrap_or_default()
}

fn verify_previews(src: &RenderSource, frames: &Frames, series: FrameKey, opts: RenderOpts, cid: ItemId, n: i64) -> Result<(), String> {
    use effectcraft_ui_egui::frames::{FrameImage, to_color_image};
    let gpu = src.gpu.as_ref().ok_or("no GPU")?;
    let comp = src.project.comp(cid).ok_or("no composition")?;
    let mut r = effectcraft_engine::render::Renderer::new(&src.project, src.footage.as_ref(), opts);
    r.accel = Some(gpu);
    r.expr = src.expr.as_deref();
    r.cache = Some(&src.layer_cache);
    for frame in 0..n {
        let Some(FrameImage::Cpu(actual)) = frames.get(&FrameKey { frame, ..series }) else {
            return Err(format!("missing RAM image for frame {frame}"));
        };
        let reference = gpu
            .within_memory(|| gpu.render(&r, cid, comp.frame_rate.tick_of(frame)))
            .map_err(|e| format!("GPU reference failed on frame {frame}: {e}"))?
            .ok_or_else(|| format!("no GPU reference for frame {frame}"))?;
        let expected = to_color_image(&reference);
        if actual.size != expected.size || actual.pixels != expected.pixels {
            return Err(format!("RAM pixels differ from the float reference on frame {frame}"));
        }
    }
    Ok(())
}

/// `--play`: a first playback of `cid` in the app, as someone pressing play in it would see.
fn viewer(session: effectcraft_engine::Session, cid: ItemId, secs: f64, gpu: bool, idle: bool) {
    use effectcraft_ui_egui::{ControlRequest, EffectcraftApp};
    let (tx, rx) = std::sync::mpsc::channel::<ControlRequest>();
    let builder = egui_kittest::Harness::builder()
        .with_size(egui::vec2(1920.0, 1200.0))
        .with_pixels_per_point(1.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless);
    let builder = if gpu { builder.wgpu() } else { builder };
    let mut h = builder.build_eframe(move |_| EffectcraftApp::new(session).with_control(rx));
    {
        let app = h.state_mut();
        if let Some(w) = lane_width() {
            app.frames = effectcraft_ui_egui::frames::Frames::with_lane_width(w);
        }
        let _ = app.session.execute("comp.open", json!({"comp": cid.0}));
        app.ui.viewer.zoom = Some(1.0);
        app.ui.cache_when_idle = false;
        app.ui.viewer.direct_gpu = std::env::args().any(|a| a == "--direct-gpu");
        if let Some(name) = arg("--cpu-preview") {
            app.ui.viewer.cpu_preview =
                craft_preview_policy::Mode::ALL.into_iter().find(|m| m.label().eq_ignore_ascii_case(&name)).expect("unknown CPU preview mode");
        }
        if let (Some(n), Some(c)) = (arg("--res").and_then(|v| v.parse().ok()), Arc::make_mut(&mut app.session.project).comp_mut(cid)) {
            c.resolution = effectcraft_engine::project::Resolution::from_factor(n);
        }
    }
    // Let the UI settle (fonts, the GPU compositor's pipelines) before the clock starts.
    let ready = Instant::now() + Duration::from_secs(if gpu { 8 } else { 2 });
    while Instant::now() < ready {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    if gpu {
        // Cold pipeline builds can outlast the entire measurement. Never
        // report CPU fallback throughput under a GPU label.
        let deadline = Instant::now() + Duration::from_secs(90);
        while h.state().gpu_adapter().is_none() && Instant::now() < deadline {
            h.step();
            std::thread::sleep(Duration::from_millis(20));
        }
        if h.state().gpu_adapter().is_none() {
            eprintln!("GPU unavailable: {:?}", h.state().session.accel_note);
            std::process::exit(2);
        }
    }
    h.state().frames.clear();
    let (reply, _r) = std::sync::mpsc::channel();
    if idle {
        h.state_mut().ui.cache_when_idle = true;
    } else {
        let _ = tx.send(ControlRequest {
            method: "ui.playback".into(),
            params: json!({"action": "play"}),
            reply,
            abandoned: Default::default(),
            agent: None,
            deadline: None,
        });
    }
    let uncapped = std::env::args().any(|a| a == "--uncapped");
    let t0 = Instant::now();
    let (mut started, mut stalled, mut last, mut scales) = (None, 0.0, t0, std::collections::BTreeMap::<u32, u64>::new());
    // When each new frame went on screen (seconds since play was pressed): the cadence. The
    // current time, not `Playback::shown`: frames shown while the clock holds don't count there.
    let fr = h.state().session.project.comp(cid).map(|c| c.frame_rate);
    let (mut shown_at, mut last_frame) = (Vec::<f64>::new(), None);
    while t0.elapsed().as_secs_f64() < secs {
        h.step();
        let now = Instant::now();
        let app = h.state();
        if app.playback.playing {
            let t = *started.get_or_insert(now);
            if app.playback.waiting && now > t {
                stalled += (now - last).as_secs_f64();
            }
        }
        let frame = fr.map(|fr| fr.frame_at(app.session.time()));
        if app.playback.playing && frame != last_frame {
            last_frame = frame;
            shown_at.push((now - t0).as_secs_f64());
        }
        *scales.entry(app.shown_series(cid).scale).or_default() += 1;
        last = now;
        if !uncapped {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let end = Instant::now();
    if uncapped {
        let steps = scales.values().sum::<u64>();
        let elapsed = (end - t0).as_secs_f64();
        println!("uncapped UI       {steps} steps in {elapsed:.3} s, {:.1} steps/s", steps as f64 / elapsed.max(1e-9));
    }
    let app = h.state();
    // Count only this composition at its final scale. This snapshot follows
    // the timed run and does not fetch pixels from the device.
    let series = app.shown_series(cid);
    let mut gpu_only = 0usize;
    let mut ram = 0usize;
    let mut gpu_bytes = 0usize;
    for frame in app.frames.cached_frames(&series) {
        use effectcraft_ui_egui::frames::{FrameImage, FrameKey};
        if let Some(img) = app.frames.get(&FrameKey { frame, ..series }) {
            if matches!(img, FrameImage::Gpu(_)) {
                gpu_only += 1;
                gpu_bytes += img.bytes();
            } else {
                ram += 1;
            }
        }
    }
    println!("retained series   {gpu_only} GPU-only frames ({gpu_bytes} bytes), {ram} RAM frames");
    let inspection = effectcraft_ui_egui::control::inspect(app, &h.ctx);
    println!("gpuPreview        {}", inspection["gpuPreview"]);
    println!("GPU scheduling    {}", app.frames.preview_admission());
    if idle {
        println!("idle viewer       {:.2} s, scale {}, {} in flight", (end - t0).as_secs_f64(), series.scale as f64 / 1000.0, app.frames.inflight());
        return;
    }
    let played = started.map_or(0.0, |t| (end - t).as_secs_f64());
    let shown = shown_at.len();
    let frame = fr.map_or(0, |fr| fr.frame_at(app.session.time()));
    println!(
        "played            {shown} frames shown in {played:.2} s: {:.1} frames/s, stalled {stalled:.2} s, reached frame {frame}{}",
        shown as f64 / played.max(1e-9),
        if gpu { " (GPU)" } else { "" }
    );
    // Cadence: how evenly the frames went on screen (the intervals between consecutive shown
    // frames after the first), and how long the first two took.
    let mut gaps: Vec<f64> = shown_at.windows(2).map(|w| w[1] - w[0]).collect();
    gaps.sort_by(f64::total_cmp);
    let at = |q: f64| gaps.get(((gaps.len() as f64 - 1.0) * q).round() as usize).copied().unwrap_or(0.0) * 1000.0;
    let holds = gaps.iter().filter(|g| **g > 0.2).count();
    println!(
        "cadence           first frame {:.2} s, second {:.2} s; gaps median {:.0} ms, p95 {:.0} ms, max {:.0} ms, {holds} holds > 200 ms",
        shown_at.first().copied().unwrap_or(0.0),
        shown_at.get(1).copied().unwrap_or(0.0),
        at(0.5),
        at(0.95),
        at(1.0)
    );
    // The opening (the first 3 s, before an adaptive step down can have taken effect): how
    // evenly the uncached frames at the starting resolution went on screen.
    let mut early: Vec<f64> = shown_at.windows(2).filter(|w| w[1] <= 3.0).map(|w| w[1] - w[0]).collect();
    early.sort_by(f64::total_cmp);
    let at = |q: f64| early.get(((early.len() as f64 - 1.0) * q).round() as usize).copied().unwrap_or(0.0) * 1000.0;
    println!(
        "opening (3 s)     {} frames; gaps median {:.0} ms, p95 {:.0} ms, max {:.0} ms, {} holds > 200 ms",
        early.len() + usize::from(!early.is_empty()),
        at(0.5),
        at(0.95),
        at(1.0),
        early.iter().filter(|g| **g > 0.2).count()
    );
    let passes: u64 = scales.values().sum();
    let s: Vec<String> = scales.iter().map(|(k, v)| format!("{:.3}: {:.0} %", *k as f64 / 1000.0, 100.0 * *v as f64 / passes.max(1) as f64)).collect();
    println!("viewer scale      {}", s.join(", "));
}
