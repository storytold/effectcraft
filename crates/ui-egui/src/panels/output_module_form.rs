//! Output Module Settings: one window for what an item's Output Module list sets one entry at a
//! time. It keeps only what was changed in it and runs one `renderQueue.setOutputModule` with
//! that, so with several items selected each keeps the rest. What it shows is what the command
//! would store for the item it was opened from.
//!
//! Automation ids: `outputModule.<setting>`, `outputModule.summary`, `outputModule.error`,
//! `outputModule.ok`, `outputModule.cancel`.

use crate::controls::EditorUi as _;
use crate::i18n::{tr, tr_args};
use effectcraft_engine::commands::output_module_after;
use effectcraft_engine::project::render_queue::{
    AlphaMode, AudioFormat, AudioOutput, Channels, CodecProfile, ExrBitDepth, ExrCompression, H264Preset, OpusApplication, OutputFormat, OutputModule,
    PostRenderAction, ProResProfile, RESIZE_PRESETS, RateControlMode, RenderQueueItem, ResizeQuality, VideoCodecOptions, WebmVideoCodec,
};
use egui::{Color32, Rect, vec2};
use serde_json::{Map, Value, json};

use crate::a11y;
use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp};

const COMMAND: &str = "renderQueue.setOutputModule";

/// The open window.
#[derive(Clone, Debug, Default)]
pub struct State {
    /// The item it was opened from: the one the window shows.
    item: u64,
    /// Every selected item, when the change goes to several.
    items: Vec<u64>,
    /// The command parameters for what was changed.
    changes: Map<String, Value>,
    /// The window has not been drawn yet.
    fresh: bool,
}

/// Open the window on item `item`'s first Output Module, for `picked` too when it is one of them.
pub fn open(app: &mut EffectcraftApp, item: u64, picked: &[u64]) {
    let items = if picked.len() > 1 && picked.contains(&item) { picked.to_vec() } else { vec![] };
    app.dialog_state.output_module = State { item, items, changes: Map::new(), fresh: true };
    app.dialog = Some(Dialog::OutputModule);
}

impl State {
    /// The command parameters.
    fn params(&self) -> Value {
        let mut m = self.changes.clone();
        if self.items.is_empty() {
            m.insert("item".into(), json!(self.item));
        } else {
            m.insert("items".into(), json!(self.items));
        }
        Value::Object(m)
    }
}

/// The rows of the window, drawn top to bottom.
struct Rows<'a> {
    changes: &'a mut Map<String, Value>,
    /// The settings that have a row: what was changed elsewhere is dropped.
    drawn: Vec<&'static str>,
    regs: Vec<(String, Rect, String)>,
    /// The first list takes the keyboard when the window opens.
    focus: bool,
    submitted: bool,
    escaped: bool,
}

impl Rows<'_> {
    fn heading(ui: &mut egui::Ui, text: &str, t: &Tokens) {
        ui.caption(egui::RichText::new(tr(text)).font(Tokens::semibold(12.5)).color(t.text));
        ui.end_row();
    }

    /// A list of (label, value) showing `current`; the value chosen this frame.
    fn list(&mut self, ui: &mut egui::Ui, id: &'static str, label: &str, current: &Value, options: &[(String, Value)]) -> Option<Value> {
        ui.caption(tr(label));
        let shown = options.iter().find(|o| o.1 == *current).map(|o| o.0.clone()).unwrap_or_default();
        let mut pick = current.clone();
        let r = crate::controls::Picker::new(("output-module", id)).selected_text(&shown).width(240.0).truncate().show_ui(ui, |ui| {
            for (l, v) in options {
                ui.choose(&mut pick, v.clone(), l);
            }
        });
        a11y::combo_box(&r.response, tr(label), &shown, true);
        if std::mem::take(&mut self.focus) {
            r.response.request_focus();
        }
        self.regs.push((format!("outputModule.{id}"), r.response.rect, shown));
        ui.end_row();
        (pick != *current).then_some(pick)
    }

    /// A list whose choice is the command parameter `key`.
    fn choice(&mut self, ui: &mut egui::Ui, key: &'static str, label: &str, current: Value, options: &[(String, Value)]) {
        self.drawn.push(key);
        let current = self.changes.get(key).cloned().unwrap_or(current);
        if let Some(v) = self.list(ui, key, label, &current, options) {
            self.changes.insert(key.into(), v);
        }
    }

    /// A number showing `value`; the value typed or dragged this frame.
    fn number(&mut self, ui: &mut egui::Ui, id: &str, label: &str, value: f64, range: (f64, f64), places: usize) -> Option<f64> {
        ui.caption(tr(label));
        let mut v = value;
        let (r, submitted, escaped) = crate::controls::Number::new(&mut v).name(tr(label)).range(range.0..=range.1).precision(places).render(ui, false);
        self.submitted |= submitted;
        self.escaped |= escaped;
        self.regs.push((format!("outputModule.{id}"), r.rect, label.into()));
        ui.end_row();
        (v != value).then_some(v)
    }

    /// A number that is the command parameter `key`.
    fn count(&mut self, ui: &mut egui::Ui, key: &'static str, label: &str, value: u32, range: (f64, f64)) {
        self.drawn.push(key);
        let value = self.changes.get(key).and_then(Value::as_f64).unwrap_or(f64::from(value));
        if let Some(v) = self.number(ui, key, label, value, range, 0) {
            self.changes.insert(key.into(), json!(v.round() as i64));
        }
    }

    fn tick(&mut self, ui: &mut egui::Ui, id: &str, label: &str, on: bool) -> Option<bool> {
        ui.caption(tr(label));
        let mut v = on;
        let r = crate::widgets::labelled_checkbox(ui, &mut v, "");
        a11y::check_box(&r, tr(label), v, true);
        self.regs.push((format!("outputModule.{id}"), r.rect, label.into()));
        ui.end_row();
        (v != on).then_some(v)
    }

    /// Set `field` of the object parameter `key`.
    fn set(&mut self, key: &str, field: &str, value: Value) {
        if let Some(o) = self.changes.entry(key).or_insert_with(|| json!({})).as_object_mut() {
            o.insert(field.into(), value);
        }
    }
}

fn options<T>(all: impl IntoIterator<Item = T>, label: impl Fn(&T) -> &str, value: impl Fn(&T) -> Value) -> Vec<(String, Value)> {
    all.into_iter().map(|o| (tr(label(&o)).to_string(), value(&o))).collect()
}

fn named(all: &[(&str, &str)]) -> Vec<(String, Value)> {
    options(all, |o| o.0, |o| json!(o.1))
}

fn channels_name(c: Channels) -> &'static str {
    match c {
        Channels::Rgb => "rgb",
        Channels::Rgba => "rgba",
        Channels::Alpha => "alpha",
    }
}

fn picture_rows(w: &mut Rows, ui: &mut egui::Ui, o: &OutputModule, available: &[OutputFormat], t: &Tokens) {
    let formats = options(OutputFormat::ALL.into_iter().filter(|f| available.contains(f) || *f == o.format), |f| f.label(), |f| json!(format!("{f:?}")));
    w.choice(ui, "format", "Format", json!(format!("{:?}", o.format)), &formats);
    if o.format.is_audio_only() {
        return;
    }
    let mut channels = vec![("RGB", "rgb"), ("RGB + Alpha", "rgba"), ("Alpha", "alpha")];
    channels.retain(|c| c.1 != "rgba" || o.supports_alpha());
    w.choice(ui, "channels", "Channels", json!(channels_name(o.channels)), &named(&channels));
    if o.channels == Channels::Rgba {
        let now = if o.alpha_mode == AlphaMode::Straight { "straight" } else { "premultiplied" };
        w.choice(ui, "color", "Color", json!(now), &named(&[("Straight (Unmatted)", "straight"), ("Premultiplied (Matted)", "premultiplied")]));
    }
    Rows::heading(ui, "Video", t);
    let webm = o.format == OutputFormat::WebM;
    if webm {
        let codecs = options([WebmVideoCodec::Vp9, WebmVideoCodec::Av1], |c| c.label(), |c| json!(c.label().to_ascii_lowercase()));
        w.choice(ui, "webmCodec", "Video Codec", json!(o.webm_codec.label().to_ascii_lowercase()), &codecs);
    }
    let coded = matches!(o.format, OutputFormat::Hevc | OutputFormat::Av1) || (webm && o.webm_codec == WebmVideoCodec::Av1);
    let lower = |v: &dyn std::fmt::Debug| json!(format!("{v:?}").to_ascii_lowercase());
    match o.format {
        OutputFormat::ProRes => {
            let kinds = options(ProResProfile::ALL, |p| p.label(), |p| json!(format!("{p:?}")));
            w.choice(ui, "proresProfile", "Profile", json!(format!("{:?}", o.prores_profile)), &kinds);
        }
        OutputFormat::H264 => {
            let presets = options(
                [(H264Preset::Speed, "Speed (no B-frames)"), (H264Preset::Balanced, "Balanced"), (H264Preset::Quality, "Quality")],
                |p| p.1,
                |p| json!(p.0),
            );
            w.choice(ui, "h264Preset", "Encoder", json!(o.h264_preset), &presets);
            bitrate_row(w, ui, o.bitrate_kbps);
        }
        OutputFormat::ExrSequence => {
            let compressions = options(ExrCompression::ALL, |c| c.label(), |c| json!(c.name()));
            let compressions: Vec<(String, Value)> = compressions
                .into_iter()
                .zip(ExrCompression::ALL)
                .map(|((label, v), c)| {
                    let label = if c.is_lossy(o.exr_bit_depth) { tr_args("{} (lossy)", &[&label]) } else { label };
                    (label, v)
                })
                .collect();
            w.choice(ui, "exrCompression", "Compression", json!(o.exr_compression.name()), &compressions);
            let depths = options(ExrBitDepth::ALL, |d| d.label(), |d| json!(d.name()));
            w.choice(ui, "exrBitDepth", "Bit Depth", json!(o.exr_bit_depth.name()), &depths);
        }
        OutputFormat::JpegSequence => w.count(ui, "quality", "Quality", u32::from(o.quality), (1.0, 100.0)),
        OutputFormat::Gif => {
            w.drawn.push("loop");
            if let Some(v) = w.tick(ui, "loop", "Loop Forever", o.gif_loop) {
                w.changes.insert("loop".into(), json!(v));
            }
        }
        _ => {}
    }
    if coded {
        let profiles = options(CodecProfile::ALL, |p| p.label(), |p| lower(p));
        w.choice(ui, "profile", "Profile", lower(&o.codec.profile), &profiles);
        let levels = if o.format == OutputFormat::Hevc { &VideoCodecOptions::HEVC_LEVELS[..] } else { &VideoCodecOptions::AV1_LEVELS[..] };
        let name = |l: &u8| format!("{}.{}", l / 10, l % 10);
        let mut all = vec![(tr("Auto").to_string(), json!("auto"))];
        all.extend(levels.iter().map(|l| (name(l), json!(name(l)))));
        w.choice(ui, "level", "Level", json!(o.codec.level.as_ref().map_or_else(|| "auto".into(), name)), &all);
        let rates = options([RateControlMode::Bitrate, RateControlMode::Quality], |r| r.label(), |r| lower(r));
        w.choice(ui, "rateControl", "Rate Control", lower(&o.codec.rate_control), &rates);
        if o.codec.rate_control == RateControlMode::Bitrate {
            bitrate_row(w, ui, o.bitrate_kbps);
        } else {
            w.count(ui, "quality", "Quality", u32::from(o.codec.quality), (1.0, 100.0));
        }
    } else if webm {
        let modes = vec![(tr("Quality").to_string(), json!(false)), (tr("Target Bitrate").to_string(), json!(true))];
        w.choice(ui, "webmBitrate", "Rate Control", json!(o.webm_bitrate), &modes);
        if o.webm_bitrate {
            bitrate_row(w, ui, o.bitrate_kbps);
        } else {
            w.count(ui, "quality", "Quality", u32::from(o.quality), (1.0, 100.0));
        }
    }
    if coded || webm || o.format == OutputFormat::H264 {
        w.count(ui, "keyframeInterval", "Key Frames (0 = 2 s)", o.keyframe_interval, (0.0, 100_000.0));
    }
}

/// The bitrate is typed in Mbps and sent in kbps.
fn bitrate_row(w: &mut Rows, ui: &mut egui::Ui, kbps: u32) {
    w.drawn.push("bitrate");
    let now = w.changes.get("bitrate").and_then(Value::as_f64).unwrap_or(f64::from(kbps));
    if let Some(v) = w.number(ui, "bitrate", "Bitrate (Mbps)", now / 1000.0, (0.05, 500.0), 2) {
        w.changes.insert("bitrate".into(), json!((v * 1000.0).round()));
    }
}

/// Resize and Crop. `size` is the frame this module makes of the item's picture.
fn size_rows(w: &mut Rows, ui: &mut egui::Ui, o: &OutputModule, size: (u32, u32), t: &Tokens) {
    Rows::heading(ui, "Size", t);
    w.drawn.extend(["resize", "crop"]);
    let preset = RESIZE_PRESETS.iter().find(|p| (p.1, p.2) == (o.resize.width, o.resize.height) && !o.resize.lock_aspect);
    let now = match preset {
        _ if !o.resize.enabled => json!("off"),
        Some(p) => json!(p.0),
        None => json!("custom"),
    };
    let mut all = named(&[("Off", "off")]);
    all.extend(RESIZE_PRESETS.iter().map(|(n, pw, ph)| (format!("{n} ({pw}×{ph})"), json!(n))));
    all.push((tr("Custom").to_string(), json!("custom")));
    if let Some(v) = w.list(ui, "resize", "Resize", &now, &all) {
        match v.as_str() {
            Some("off") => _ = w.changes.insert("resize".into(), json!({"enabled": false})),
            Some("custom") => w.set("resize", "enabled", json!(true)),
            _ => _ = w.changes.insert("resize".into(), json!({"preset": v})),
        }
    }
    if o.resize.enabled {
        let locked = o.resize.lock_aspect;
        for (field, label, shown, other) in [("width", "Width", size.0, "height"), ("height", "Height", size.1, "width")] {
            if let Some(v) = w.number(ui, field, label, f64::from(shown), (1.0, 30_000.0), 0) {
                w.set("resize", field, json!(v.round() as u32));
                if let Some(r) = w.changes.get_mut("resize").and_then(Value::as_object_mut) {
                    let from_preset = r.remove("preset").is_some();
                    if locked {
                        // Locked, the other side follows.
                        r.remove(other);
                        r.remove("keepShape");
                    } else if from_preset {
                        // A preset given up leaves its other side behind, unlocked as it set it.
                        let kept = if other == "width" { size.0 } else { size.1 };
                        r.insert(other.into(), json!(kept));
                        r.insert("lockAspect".into(), json!(false));
                    } else {
                        r.insert("keepShape".into(), json!(false));
                    }
                }
            }
        }
        if let Some(v) = w.tick(ui, "lockAspect", "Lock Aspect", locked) {
            w.set("resize", "lockAspect", json!(v));
            if let Some(r) = w.changes.get_mut("resize").and_then(Value::as_object_mut) {
                r.remove("keepShape");
            }
        }
        let now = if o.resize.quality == ResizeQuality::Low { "low" } else { "high" };
        if let Some(v) = w.list(ui, "resizeQuality", "Resize Quality", &json!(now), &named(&[("Low", "low"), ("High", "high")])) {
            w.set("resize", "quality", v);
        }
    }
    let now = match (o.crop.enabled, o.crop.use_roi) {
        (false, _) => "off",
        (true, true) => "roi",
        (true, false) => "edges",
    };
    let all = named(&[("Off", "off"), ("Region of Interest", "roi"), ("Edges", "edges")]);
    if let Some(v) = w.list(ui, "crop", "Crop", &json!(now), &all) {
        match v.as_str() {
            Some("off") => _ = w.changes.insert("crop".into(), json!({"enabled": false})),
            roi => _ = w.changes.insert("crop".into(), json!({"useRoi": roi == Some("roi")})),
        }
    }
    if now == "edges" {
        for (field, label, value) in
            [("top", "Top", o.crop.top), ("left", "Left", o.crop.left), ("bottom", "Bottom", o.crop.bottom), ("right", "Right", o.crop.right)]
        {
            if let Some(v) = w.number(ui, field, label, f64::from(value), (-20_000.0, 20_000.0), 0) {
                w.set("crop", field, json!(v.round() as i64));
            }
        }
    }
}

fn sound_rows(w: &mut Rows, ui: &mut egui::Ui, o: &OutputModule, t: &Tokens) {
    if !o.format.supports_audio() {
        return;
    }
    Rows::heading(ui, "Sound", t);
    let now = match o.audio {
        AudioOutput::Auto => "auto",
        AudioOutput::On => "on",
        AudioOutput::Off => "off",
    };
    w.choice(ui, "audio", "Audio Output", json!(now), &named(&[("Auto", "auto"), ("On", "on"), ("Off", "off")]));
    let webm = o.format == OutputFormat::WebM;
    if !webm {
        let mut rates = vec![44_100u32, 48_000, 96_000];
        if !rates.contains(&o.audio_sample_rate) {
            rates.push(o.audio_sample_rate);
        }
        let rates: Vec<(String, Value)> = rates.iter().map(|r| (format!("{:.1} kHz", f64::from(*r) / 1000.0), json!(r))).collect();
        w.choice(ui, "sampleRate", "Sample Rate", json!(o.audio_sample_rate), &rates);
    }
    let now = if o.audio_channels == 1 { "mono" } else { "stereo" };
    w.choice(ui, "audioChannels", "Audio Channels", json!(now), &named(&[("Mono", "mono"), ("Stereo", "stereo")]));
    if matches!(o.format, OutputFormat::ProRes | OutputFormat::Uncompressed | OutputFormat::Wav | OutputFormat::Aiff) {
        let formats = options([AudioFormat::S16, AudioFormat::S24, AudioFormat::F32], |f| f.label(), |f| json!(f.label()));
        w.choice(ui, "audioFormat", "Sample Format", json!(o.audio_format.label()), &formats);
    }
    if webm {
        w.count(ui, "audioBitrate", "Opus Bitrate (kbps)", o.opus_bitrate_kbps, (6.0, 510.0));
        let now = if o.opus_application == OpusApplication::Voip { "voice" } else { "audio" };
        let tunings = options([(OpusApplication::Audio, "audio"), (OpusApplication::Voip, "voice")], |a| a.0.label(), |a| json!(a.1));
        w.choice(ui, "opusApplication", "Opus Tuning", json!(now), &tunings);
    }
}

fn post_render_name(a: PostRenderAction) -> &'static str {
    match a {
        PostRenderAction::None => "none",
        PostRenderAction::Import => "import",
        PostRenderAction::ImportAndReplace => "importAndReplace",
        PostRenderAction::SetProxy => "setProxy",
    }
}

/// What is written: format, rate, frame and sound.
fn will_write(app: &EffectcraftApp, o: &OutputModule, item: &RenderQueueItem) -> String {
    let Some(comp) = app.session.project.comp(item.comp) else { return String::new() };
    let mut parts = vec![o.format.label().to_string()];
    let coded = matches!(o.format, OutputFormat::Hevc | OutputFormat::Av1) && o.codec.rate_control == RateControlMode::Bitrate;
    if o.format == OutputFormat::H264 || coded {
        parts.push(format!("{} Mbps", f64::from(o.bitrate_kbps) / 1000.0));
    }
    if !o.format.is_audio_only() {
        let (w, h) = o.output_size(comp, &item.settings);
        let fps = format!("{:.3}", item.settings.rate(comp).as_f64());
        parts.push(format!("{w}×{h}"));
        parts.push(tr_args("{} fps", &[&fps.trim_end_matches('0').trim_end_matches('.')]));
    }
    if o.format.supports_audio() && o.audio == AudioOutput::Off {
        parts.push(tr("no sound").to_string());
    }
    tr_args("Will write: {}", &[&parts.join(", ")])
}

pub fn show(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let mut st = app.dialog_state.output_module.clone();
    let Some(item) = app.session.project.render_queue.iter().find(|i| i.id == st.item).cloned() else {
        app.dialog = None;
        return;
    };
    // What the command would store for this item; while it would refuse, what the item holds.
    let mut one = st.changes.clone();
    one.insert("item".into(), json!(st.item));
    let shown = if st.changes.is_empty() {
        item.output.clone()
    } else {
        output_module_after(&app.session, &Value::Object(one)).ok().and_then(|mut m| m.pop()).unwrap_or_else(|| item.output.clone())
    };
    // The frame Width and Height say, before the format rounds it.
    let size = app.session.project.comp(item.comp).map_or((0, 0), |c| {
        let (w, h) = item.settings.output_size(c);
        shown.frame_size(w, h, item.settings.effective_scale(c))
    });
    let error = if st.changes.is_empty() { None } else { output_module_after(&app.session, &st.params()).err().map(|e| e.to_string()) };
    let comp_name = app.session.project.item(item.comp).map(|i| i.name.clone()).unwrap_or_default();
    let subject = if st.items.is_empty() { comp_name } else { tr_args("{} items: each keeps what is not changed here", &[&st.items.len()]) };
    let summary = will_write(app, &shown, &item);
    let available = app.session.exporter.as_ref().map(|e| e.formats()).unwrap_or_default();

    let (mut ok, mut close) = (false, false);
    // (Read before anything is drawn: Escape closes an open list in the frame of the key.)
    let on_list = crate::widgets::any_menu_open(ctx);
    let fresh = std::mem::take(&mut st.fresh);
    let mut w = Rows { changes: &mut st.changes, drawn: vec![], regs: vec![], focus: fresh, submitted: false, escaped: false };
    super::dialogs::modal_fit_placed(ctx, "Output Module Settings", vec2(480.0, 680.0), t, super::dialogs::Placement::default(), |ui, height| {
        ui.add(crate::controls::Caption::new(egui::RichText::new(&subject).color(t.text_dim)).truncate());
        ui.add_space(6.0);
        let line = ui.spacing().interact_size.y;
        let (mut body, _) = super::dialogs::above_footer(ui, (height - line - 6.0).max(80.0), |ui| {
            let row = vec2(ui.available_width(), line);
            ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let valid = error.is_none();
                let b = ui.add_enabled_control(valid, crate::controls::Action::new(egui::RichText::new(tr("   OK   ")).color(Color32::WHITE)).fill(t.accent));
                w.regs.push(("outputModule.ok".into(), b.rect, "OK".into()));
                ok |= b.clicked();
                let c = ui.action(tr("Cancel"));
                w.regs.push(("outputModule.cancel".into(), c.rect, "Cancel".into()));
                close |= c.clicked();
            });
            if let Some(error) = &error {
                let r = ui.add(crate::controls::Caption::new(egui::RichText::new(tr(error)).color(t.danger)).wrap());
                w.regs.push(("outputModule.error".into(), r.rect, error.to_string()));
            }
            let r = ui.add(crate::controls::Caption::new(egui::RichText::new(&summary).color(t.text)).wrap());
            w.regs.push(("outputModule.summary".into(), r.rect, summary.clone()));
        });
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut body, |ui| {
            egui::Grid::new("output-module-grid").num_columns(2).min_col_width(140.0).spacing([14.0, 10.0]).show(ui, |ui| {
                picture_rows(&mut w, ui, &shown, &available, t);
                if !shown.format.is_audio_only() {
                    size_rows(&mut w, ui, &shown, size, t);
                }
                sound_rows(&mut w, ui, &shown, t);
                Rows::heading(ui, "After the render", t);
                let posts = options(
                    [PostRenderAction::None, PostRenderAction::Import, PostRenderAction::ImportAndReplace, PostRenderAction::SetProxy],
                    |a| a.label(),
                    |a| json!(post_render_name(*a)),
                );
                w.choice(ui, "postRenderAction", "Then", json!(post_render_name(item.post_render)), &posts);
            });
        });
    });
    let Rows { drawn, regs, submitted, escaped, .. } = w;
    for (id, r, l) in regs {
        app.auto.add(&id, r, &l);
    }
    // (A setting whose row went away with the format is not sent.)
    st.changes.retain(|k, _| drawn.iter().any(|d| d == k));
    ok |= submitted || super::dialogs::ui_enter(ctx);
    close |= escaped || (!on_list && (ctx.input(|i| i.key_pressed(egui::Key::Escape)) || crate::framework::field_escape(ctx)));
    let params = st.params();
    app.dialog_state.output_module = st.clone();
    if close {
        app.dialog = None;
    } else if ok && !on_list && error.is_none() {
        app.dialog = None;
        // Choosing what an item already holds is no change: the command would refuse it.
        if same_as_stored(app, &st) {
            return;
        }
        if let Err(e) = crate::menus::invoke(app, ctx, COMMAND, params) {
            app.ui.status = e;
        }
    }
}

/// Whether the window's changes would leave every item as it is.
fn same_as_stored(app: &EffectcraftApp, st: &State) -> bool {
    if st.changes.is_empty() {
        return true;
    }
    let targets = if st.items.is_empty() { vec![st.item] } else { st.items.clone() };
    let queue = app.session.project.render_queue.iter().filter(|i| targets.contains(&i.id));
    let post = st.changes.get("postRenderAction").and_then(Value::as_str);
    if post.is_some_and(|p| queue.clone().any(|i| post_render_name(i.post_render) != p)) {
        return false;
    }
    output_module_after(&app.session, &st.params()).is_ok_and(|after| queue.map(|i| &i.output).eq(after.iter()))
}
