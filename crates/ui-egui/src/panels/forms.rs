//! Menu dialogs: a generic parameter form (numeric Transform dialogs, Mask Feather/Opacity/
//! Expansion, Auto-Orient, Go to Time, Add Guide, Sequence Layers, Interpret Footage, Project
//! Settings, placeholders…), View Options and simple message boxes (Settings: `settings`;
//! Keyboard Shortcuts: `shortcut_editor`). Every form runs an engine command with the collected parameters, so whatever a
//! dialog does an agent can do with one `engine.execute`.

use crate::i18n::{tr, tr_args};
use egui::{Color32, vec2};
use serde_json::{Map, Value, json};

use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp};

/// One draft item. The editor keeps its cursor and undo history when the list is reordered.
#[derive(Clone, Debug)]
pub struct StringListItem {
    text: String,
    editor: Option<egui::Id>,
}

impl StringListItem {
    fn new(text: String) -> Self {
        Self { text, editor: None }
    }
}

#[derive(Clone, Debug)]
pub enum FieldKind {
    Number {
        value: f64,
        speed: f64,
    },
    Text(String),
    /// Ordered, nonempty item names. Each item has its own editor so its text remains verbatim.
    StringList {
        items: Vec<StringListItem>,
        next_editor: u64,
    },
    /// A file path with a Browse… button (the host's open dialog, these extensions), and a Clear
    /// button when `clear`. Without `browse` there is no Browse… button (the host can't pick one).
    Path {
        value: String,
        exts: Vec<String>,
        clear: bool,
        browse: bool,
    },
    /// A file to write, with a Browse… button (the host's save dialog).
    SavePath(String),
    /// Explanatory text (no parameter).
    Note(String),
    Bool(bool),
    /// Options as (label, value); `sel` is the chosen index.
    Choice {
        options: Vec<(String, Value)>,
        sel: usize,
    },
}

/// One form field. `key` may index into an array param (`value[1]`).
#[derive(Clone, Debug)]
pub struct Field {
    pub key: String,
    pub label: String,
    pub kind: FieldKind,
    /// Show this field only while the field named `.0` holds the value `.1` (see [`Form::shows`]).
    /// A hidden field keeps its value but is not applied: the command only receives fields that
    /// show.
    pub show_if: Option<(String, Value)>,
}

impl Field {
    /// Show this field only while the field keyed `key` holds `value` (see [`Field::show_if`]).
    pub fn shown_while(mut self, key: &str, value: Value) -> Field {
        self.show_if = Some((key.into(), value));
        self
    }

    /// The field's value as a command parameter; `None` for a Note, which has none.
    fn param_value(&self) -> Option<Value> {
        match &self.kind {
            FieldKind::Number { value, .. } => Some(json!(value)),
            FieldKind::Text(s) | FieldKind::Path { value: s, .. } | FieldKind::SavePath(s) => Some(json!(s)),
            FieldKind::StringList { items, .. } => Some(items.iter().map(|item| Value::String(item.text.clone())).collect()),
            FieldKind::Note(_) => None,
            FieldKind::Bool(b) => Some(json!(b)),
            FieldKind::Choice { options, sel } => Some(options.get(*sel).map(|o| o.1.clone()).unwrap_or(Value::Null)),
        }
    }

    pub fn num(key: &str, label: &str, value: f64) -> Field {
        Field { key: key.into(), label: label.into(), kind: FieldKind::Number { value, speed: 1.0 }, show_if: None }
    }
    pub fn text(key: &str, label: &str, value: &str) -> Field {
        Field { key: key.into(), label: label.into(), kind: FieldKind::Text(value.into()), show_if: None }
    }
    pub fn string_list(key: &str, label: &str, items: Vec<String>) -> Field {
        let items = items.into_iter().map(StringListItem::new).collect();
        Field { key: key.into(), label: label.into(), kind: FieldKind::StringList { items, next_editor: 0 }, show_if: None }
    }
    pub fn path(key: &str, label: &str, value: &str, exts: &[&str]) -> Field {
        Field {
            key: key.into(),
            label: label.into(),
            kind: FieldKind::Path { value: value.into(), exts: exts.iter().map(|e| e.to_string()).collect(), clear: false, browse: true },
            show_if: None,
        }
    }
    /// [`Field::path`] with a Clear button (an empty path is sent as "").
    pub fn clearable_path(key: &str, label: &str, value: &str, exts: &[&str]) -> Field {
        let mut f = Field::path(key, label, value, exts);
        if let FieldKind::Path { clear, .. } = &mut f.kind {
            *clear = true;
        }
        f
    }
    /// [`Field::clearable_path`] without Browse…: a stored path this host can only show or clear.
    pub fn stored_path(key: &str, label: &str, value: &str) -> Field {
        let mut f = Field::clearable_path(key, label, value, &[]);
        if let FieldKind::Path { browse, .. } = &mut f.kind {
            *browse = false;
        }
        f
    }
    pub fn save_path(key: &str, label: &str, value: &str) -> Field {
        Field { key: key.into(), label: label.into(), kind: FieldKind::SavePath(value.into()), show_if: None }
    }
    pub fn note(key: &str, text: &str) -> Field {
        Field { key: key.into(), label: String::new(), kind: FieldKind::Note(text.into()), show_if: None }
    }
    pub fn bool(key: &str, label: &str, value: bool) -> Field {
        Field { key: key.into(), label: label.into(), kind: FieldKind::Bool(value), show_if: None }
    }
    pub fn choice(key: &str, label: &str, options: &[(&str, Value)], sel: usize) -> Field {
        Field {
            key: key.into(),
            label: label.into(),
            kind: FieldKind::Choice { options: options.iter().map(|(l, v)| (l.to_string(), v.clone())).collect(), sel },
            show_if: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Form {
    pub title: String,
    pub command: String,
    pub base: Value,
    pub fields: Vec<Field>,
    pub preview: Option<FormPreview>,
    pub check: Option<FormCheck>,
    pub error: Option<String>,
}

pub type FormCheck = fn(&effectcraft_engine::Session, &Value) -> effectcraft_engine::Result<()>;

pub type FormDraft = fn(&effectcraft_engine::Session, &Value) -> effectcraft_engine::Result<std::sync::Arc<effectcraft_engine::project::Project>>;

#[derive(Clone, Debug)]
pub struct FormPreview {
    pub on: bool,
    target: std::sync::Arc<effectcraft_engine::MaskTarget>,
    pub draft: FormDraft,
    shown: Option<(DraftBasis, std::sync::Arc<effectcraft_engine::project::Project>)>,
}

#[derive(Clone, Debug)]
struct DraftBasis {
    params: Value,
    project: std::sync::Arc<effectcraft_engine::project::Project>,
    time: effectcraft_engine::time::Tick,
}

impl DraftBasis {
    fn of(s: &effectcraft_engine::Session, params: &Value) -> Self {
        let time = params.get("comp").and_then(Value::as_u64).map_or_else(|| s.time(), |c| s.time_of(effectcraft_engine::project::ItemId(c)));
        DraftBasis { params: params.clone(), project: s.project.clone(), time }
    }

    fn same(&self, other: &DraftBasis) -> bool {
        self.params == other.params && self.time == other.time && std::sync::Arc::ptr_eq(&self.project, &other.project)
    }
}

impl FormPreview {
    fn new(target: std::sync::Arc<effectcraft_engine::MaskTarget>, draft: FormDraft) -> Self {
        FormPreview { on: true, target, draft, shown: None }
    }

    fn follow(&mut self, s: &effectcraft_engine::Session, params: &Value, accepted: bool) -> bool {
        if !(self.on && accepted) {
            return self.shown.take().is_some();
        }
        let basis = DraftBasis::of(s, params);
        if self.shown.as_ref().is_some_and(|(b, _)| b.same(&basis)) {
            return false;
        }
        let was_visible = self.shown.is_some();
        self.shown = (self.draft)(s, params).ok().map(|p| (basis, p));
        was_visible || self.shown.is_some()
    }
}

impl Form {
    /// Whether a field shows: its `show_if`, if it has one, names a field that must hold the
    /// value it waits for. The command only gets fields that show.
    pub fn shows(&self, f: &Field) -> bool {
        match &f.show_if {
            None => true,
            Some((key, want)) => self.fields.iter().any(|o| &o.key == key && o.param_value().as_ref() == Some(want)),
        }
    }

    /// The command parameters: `base` plus every field that shows.
    pub fn params(&self) -> Value {
        let mut m: Map<String, Value> = self.base.as_object().cloned().unwrap_or_default();
        for f in &self.fields {
            if !self.shows(f) {
                continue;
            }
            let Some(v) = f.param_value() else { continue };
            match f.key.split_once('[') {
                Some((name, idx)) => {
                    let i: usize = idx.trim_end_matches(']').parse().unwrap_or(0);
                    let arr = m.entry(name.to_string()).or_insert_with(|| json!([]));
                    if let Value::Array(a) = arr {
                        while a.len() <= i {
                            a.push(json!(0));
                        }
                        a[i] = v;
                    }
                }
                None => {
                    m.insert(f.key.clone(), v);
                }
            }
        }
        Value::Object(m)
    }
}

/// Open a form dialog.
pub fn form(app: &mut EffectcraftApp, title: &str, command: &str, base: Value, fields: Vec<Field>) {
    app.dialog_state.form = Form { title: title.into(), command: command.into(), base, fields, preview: None, check: None, error: None };
    app.dialog = Some(Dialog::Form);
}

/// Open a message box.
pub fn info(app: &mut EffectcraftApp, title: &str, body: &str) {
    app.dialog_state.info = (title.into(), body.into());
    app.dialog = Some(Dialog::Info);
}

fn has(p: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|k| p.get(*k).is_some())
}

/// Whether `p` gives a setting the command `id` documents, other than the items it works on.
fn gives_setting(id: &str, p: &Value) -> bool {
    let keys = effectcraft_engine::find_command(id).and_then(|spec| effectcraft_engine::commands::accepted_params(spec.params)).unwrap_or_default();
    keys.iter().filter(|k| !matches!(k.as_str(), "items" | "item")).any(|k| p.get(k).is_some())
}

/// The files of an import's parameters (`paths` or `path`).
fn import_paths(p: &Value) -> Vec<String> {
    match p.get("paths").or(p.get("path")) {
        Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        Some(Value::String(x)) => vec![x.clone()],
        _ => vec![],
    }
}

/// The import includes a file with one of these (lowercase) extensions.
fn imports_ext(p: &Value, exts: &[&str]) -> bool {
    import_paths(p).iter().any(|s| s.rsplit('.').next().is_some_and(|e| exts.contains(&e.to_ascii_lowercase().as_str())))
}

/// The import includes a Photoshop document.
fn is_layered(p: &Value) -> bool {
    imports_ext(p, &["psd", "psb"])
}

/// The import includes a PDF or Illustrator file, or a VectorCraft document read through its
/// PDF (which may have several pages).
fn is_pdf(p: &Value) -> bool {
    imports_ext(p, &["pdf", "ai", "vectorcraft"])
}

/// File ▸ Import ▸ File… picked numbered stills that import as image sequences: ask, as After
/// Effects' `<format> Sequence` checkbox in its Import dialog does (rfd's native dialog can't
/// carry a checkbox), with Force Alphabetical Order and the frame rate. `p`: the import's
/// parameters. Returns whether the dialog opened. The checkbox starts off, as in After Effects:
/// unticked, the picked files import as stills. Dropped files and agents' `file.import` don't
/// ask (files import as stills, folders' runs as sequences).
pub fn open_import_sequence(app: &mut EffectcraftApp, p: &Value) -> bool {
    if has(p, &["sequence", "alphabetical"]) {
        return false;
    }
    let runs = effectcraft_engine::sequence::sequences(app.session.services.as_ref(), &import_paths(p), false);
    if runs.is_empty() {
        return false;
    }
    let mut fields = sequence_fields(&runs, false, false);
    fields.insert(3, Field::num("frameRate", "Frame rate (fps)", app.session.prefs.import.sequence_fps));
    form(app, "Import Image Sequence", "file.import", p.clone(), fields);
    true
}

/// File ▸ Replace Footage ▸ File… with a numbered still asks whether to bring its image sequence,
/// as Import does (#5198). The checkbox starts as the item is (#2073): ticked for a sequence,
/// with its Force Alphabetical Order, unticked for anything else. There is no frame rate field:
/// a sequence comes in at Settings ▸ Import ▸ Sequence Footage, as a sequence replacement
/// already did. `p`: the replacement's
/// parameters. Returns whether the dialog opened.
pub fn open_replace_sequence(app: &mut EffectcraftApp, p: &Value) -> bool {
    use effectcraft_engine::project::{FootageKind, ItemKind};
    if has(p, &["sequence", "alphabetical"]) {
        return false;
    }
    // The item the command replaces: `items`/`item`, else the selected footage. It is captured
    // in the form's parameters, so a selection change while the dialog is open cannot redirect
    // the replacement.
    let s = &app.session;
    let target_id = effectcraft_engine::commands::interpretation_targets(s, p, false).first().copied();
    let target = target_id.and_then(|i| s.project.item(i)).map(|it| &it.kind);
    let (sequence, alphabetical) = match target {
        Some(ItemKind::Footage(f)) if f.kind == FootageKind::Sequence => (true, f.alphabetical),
        _ => (false, false),
    };
    // The note describes what the starting checkbox state would bring.
    let runs = effectcraft_engine::sequence::sequences(app.session.services.as_ref(), &import_paths(p), alphabetical);
    if runs.is_empty() {
        return false;
    }
    let fields = sequence_fields(&runs, sequence, alphabetical);
    let mut params = p.clone();
    if let (Some(id), Some(obj)) = (target_id, params.as_object_mut())
        && !obj.contains_key("item")
        && !obj.contains_key("items")
    {
        obj.insert("item".into(), json!(id.0));
    }
    form(app, "Replace Footage", "file.replaceFootage", params, fields);
    true
}

/// The image sequence dialogs' fields for `runs` (each a sequence's files), with the
/// `<format> Sequence` and Force Alphabetical Order checkboxes starting as given.
fn sequence_fields(runs: &[Vec<String>], sequence: bool, alphabetical: bool) -> Vec<Field> {
    use effectcraft_engine::project::sequence::sequence_name;
    let first = runs.first().map(Vec::as_slice).unwrap_or_default();
    let ext = first.first().and_then(|f| f.rsplit_once('.')).map(|(_, e)| e.to_ascii_uppercase()).unwrap_or_default();
    // In Force Alphabetical Order the files play one after another: the item is named after its
    // first file and its numbering has no gaps to report.
    let what = |files: &[String]| {
        if alphabetical {
            let name = files.first().map(|f| effectcraft_engine::sequence::file_name(f)).unwrap_or_default();
            return format!("{name}: {} files", files.len());
        }
        let name = sequence_name(files).unwrap_or_default();
        match effectcraft_engine::sequence::missing_report(files) {
            Some(gaps) => format!("{name}: {} files, {gaps}", files.len()),
            None => format!("{name}: {} files", files.len()),
        }
    };
    let note = match runs {
        [one] => format!("{} – numbered stills of one image sequence.", what(one)),
        _ => format!("{} image sequences: {}.", runs.len(), runs.iter().map(|r| what(r)).collect::<Vec<_>>().join("; ")),
    };
    vec![
        Field::note("note", &note),
        Field::bool("sequence", &format!("{ext} Sequence"), sequence),
        Field::bool("alphabetical", "Force alphabetical order", alphabetical),
        Field::note("after", "Change the frame rate, alpha and start frame later with File ▸ Interpret Footage."),
    ]
}

/// Fields to type a numeric property value in (`value`, or `value[0]`… per dimension).
fn value_fields(name: &str, v: &effectcraft_engine::keyframe::Value) -> Option<Vec<Field>> {
    use effectcraft_engine::keyframe::Value as KV;
    Some(match v {
        KV::Scalar(v) => vec![Field::num("value", name, *v)],
        KV::Vec2(v) => vec![Field::num("value[0]", "X", v[0]), Field::num("value[1]", "Y", v[1])],
        KV::Vec3(v) => vec![Field::num("value[0]", "X", v[0]), Field::num("value[1]", "Y", v[1]), Field::num("value[2]", "Z", v[2])],
        _ => return None,
    })
}

/// The New Composition from Selection dialog's title and fields.
fn new_comp_from_selection_form(s: &effectcraft_engine::Session) -> (String, Vec<Field>) {
    let names: Vec<(String, Value)> =
        s.state.project_selection.iter().enumerate().filter_map(|(i, id)| s.project.item(*id).map(|it| (it.name.clone(), json!(i)))).collect();
    let names: Vec<(&str, Value)> = names.iter().map(|(n, v)| (n.as_str(), v.clone())).collect();
    let still = if s.prefs.import.still_footage == "seconds" { s.prefs.import.still_seconds } else { 10.0 };
    (
        "New Composition from Selection".into(),
        vec![
            Field::choice("single", "Create", &[("Single Composition", json!(true)), ("Multiple Compositions", json!(false))], 0),
            Field::choice("dimensionsFrom", "Use Dimensions From", &names, 0),
            Field::num("duration", "Still Duration (seconds)", still),
            Field::bool("addToRenderQueue", "Add to Render Queue", false),
            Field::bool("sequence", "Sequence Layers", false),
            Field::bool("overlap", "Overlap", false),
            Field::num("overlapDuration", "Duration (seconds)", 1.0),
            Field::choice(
                "transition",
                "Transition",
                &[("Off", json!("off")), ("Dissolve Front Layer", json!("dissolveFront")), ("Cross Dissolve Front and Back Layers", json!("crossDissolve"))],
                0,
            ),
        ],
    )
}

/// The Interpret Footage dialog for the footage the command changes (or its proxy), if there is
/// one: the first item the engine resolves from `items`/`item` in `base`, else from the selection.
fn interpret_footage_form(s: &effectcraft_engine::Session, proxy: bool, base: &mut Value) -> Option<(String, Vec<Field>)> {
    let targets = effectcraft_engine::commands::interpretation_targets(s, base, proxy);
    let f = targets.first().and_then(|i| s.project.item(*i)).and_then(|it| match (&it.kind, &it.proxy) {
        (_, Some(px)) if proxy => Some(px.footage.clone()),
        (effectcraft_engine::project::ItemKind::Footage(f), _) if !proxy => Some(f.clone()),
        _ => None,
    });
    let f = f?;
    let hex = |c: [f32; 3]| format!("#{:02x}{:02x}{:02x}", (c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8);
    let mut fields = vec![
        // Main Options ▸ Alpha.
        Field::choice(
            "alpha",
            "Alpha",
            &[
                ("Interpret Straight - Unmatted", json!("straight")),
                ("Interpret Premultiplied - Matted With Color", json!("premultiplied")),
                ("Ignore", json!("ignore")),
                ("Guess", json!("guess")),
            ],
            f.alpha as usize,
        ),
        Field::text("matteColor", "Matte color (premultiplied)", &hex(f.premul_color)),
        Field::bool("invertAlpha", "Invert Alpha", f.invert_alpha),
        // Main Options ▸ Frame Rate, Fields and Pulldown, Other Options.
        Field::num("frameRate", "Assume this frame rate", f.frame_rate.as_f64()),
        Field::choice(
            "fields",
            "Separate Fields",
            &[("Off", json!("off")), ("Upper Field First", json!("upper")), ("Lower Field First", json!("lower"))],
            f.fields as usize,
        ),
        Field::num("pixelAspect", "Pixel Aspect Ratio", f.pixel_aspect),
        Field::num("loop", "Loop (times)", f.loop_count as f64),
        // Color.
        Field::choice(
            "colorProfile",
            "Assign Profile",
            &[
                ("Embedded / sRGB", json!("auto")),
                ("sRGB IEC61966-2.1", json!("srgb")),
                ("HDTV (Rec. 709)", json!("rec709")),
                ("Rec. 2020", json!("rec2020")),
                ("Display P3", json!("p3")),
                ("ACEScg", json!("acescg")),
                ("ACES2065-1", json!("aces2065")),
                ("Rec. 2100 PQ", json!("rec2100pq")),
                ("Rec. 2100 HLG", json!("rec2100hlg")),
            ],
            f.color_profile.map_or(0, |c| 1 + effectcraft_engine::project::ColorSpace::ALL.iter().position(|x| *x == c).unwrap_or(0)),
        ),
        Field::bool("preserveRgb", "Preserve RGB", f.preserve_rgb),
        Field::bool("linearLight", "Interpret As Linear Light", f.linear_light),
    ];
    // Color: the file's Dolby Vision configuration and what is shown of it (read-only: no
    // parameter of the command changes it). It names the base layer, so it comes before the
    // profile that layer is read with.
    if let Some(dv) = &f.dolby_vision {
        let label = effectcraft_engine::project::dolby_vision::captioned(dv, |base| tr(base).to_owned());
        let at = fields.iter().position(|x| x.key == "colorProfile").unwrap_or(fields.len());
        fields.insert(at, Field::note("dolbyVision", &tr_args("{}: the base layer is shown; the Dolby Vision metadata is not applied.", &[&label])));
    }
    // Color ▸ Tone Map HDR to SDR: it shows while the dialog assigns Rec. 2100 HLG, in its place
    // after Assign Profile, and keeps its value while the selection moves away and back. Footage
    // the dialog newly assigns HLG starts with it on, as importing HLG footage does.
    let tone_map = f.tone_map_hdr_with(Some(effectcraft_engine::project::ColorSpace::Rec2100Hlg));
    let at = fields.iter().position(|x| x.key == "colorProfile").map_or(fields.len(), |i| i + 1);
    fields.insert(at, Field::bool("toneMapHdr", "Tone Map HDR to SDR", tone_map).shown_while("colorProfile", json!("rec2100hlg")));
    // Color ▸ Cineon Settings (DPX and Cineon files). The converted points show in the
    // footage's Units, and `pointUnits` reads them back in those units when Units changes.
    if f.is_cineon_file() {
        use effectcraft_engine::project::CineonUnits;
        let c = f.cineon;
        let units: Vec<(&str, Value)> = CineonUnits::ALL.iter().map(|u| (u.label(), json!(u.id()))).collect();
        fields.extend([
            Field::note("cineonSettings", "Cineon Settings"),
            Field::bool("logConversion", "Logarithmic Conversion", c.log_conversion),
            Field::num("convertedBlack", "Converted Black Point", c.units.from_ten_bit(f64::from(c.converted_black))),
            Field::num("convertedWhite", "Converted White Point", c.units.from_ten_bit(f64::from(c.converted_white))),
            Field::num("tenBitBlack", "10 Bit Black Point", f64::from(c.black)),
            Field::num("tenBitWhite", "10 Bit White Point", f64::from(c.white)),
            Field::num("currentGamma", "Current Gamma", f64::from(c.gamma)),
            Field::num("highlightRolloff", "Highlight Rolloff", f64::from(c.rolloff)),
            Field::choice("cineonUnits", "Units", &units, CineonUnits::ALL.iter().position(|u| *u == c.units).unwrap_or(0)),
        ]);
        if !base.is_object() {
            *base = json!({});
        }
        if let Some(m) = base.as_object_mut() {
            m.insert("pointUnits".into(), json!(c.units.id()));
        }
    }
    // After Frame Rate: an image sequence's frames (a missing one holds the previous frame),
    // then Start Timecode.
    let mut timing = Vec::new();
    if f.kind == effectcraft_engine::project::FootageKind::Sequence {
        let gaps = match effectcraft_engine::sequence::missing_report(&f.sequence) {
            _ if f.alphabetical => "files in alphabetical order".into(),
            Some(gaps) => format!("{gaps} (the previous frame is held)"),
            None => "no missing frames".into(),
        };
        timing.push(Field::note("sequenceInfo", &format!("Image sequence: {} files, {} frames; {gaps}.", f.sequence.len(), f.sequence_frames())));
    }
    if f.kind != effectcraft_engine::project::FootageKind::Still {
        timing.push(Field::choice(
            "overrideStart",
            "Start Timecode",
            &[("Use Source File Timecode", json!(false)), ("Override Start", json!(true))],
            usize::from(f.start_timecode.is_some()),
        ));
        timing.push(Field::text("startTimecode", "Override Start", &f.timecode(0)));
    }
    let at = fields.iter().position(|x| x.key == "frameRate").map_or(fields.len(), |i| i + 1);
    fields.splice(at..at, timing);
    Some((if proxy { "Interpret Footage: Proxy".into() } else { "Interpret Footage".into() }, fields))
}

/// The Project Settings dialog's title and fields.
fn project_settings_form(s: &effectcraft_engine::Session) -> (String, Vec<Field>) {
    let st = &s.project.settings;
    // The catalogue row is `GPU Acceleration ({})`, so the value goes through
    // tr_args: wrapping the assembled string in tr() would look up the backend's name.
    let gpu_label = match &s.accel {
        Some(a) => tr_args("GPU Acceleration ({})", &[&a.name()]),
        None => tr("GPU Acceleration (no GPU: software)").to_string(),
    };
    let env = s.ocio_env.as_deref();
    let studio = s.prefs.project.default_ocio_config.as_str();
    let ocio = effectcraft_engine::ocio_project::active(env, st, Some(studio));
    let engine_ocio_label = if ocio.path.is_some() { "OCIO (config file below)" } else { "OCIO (built-in ACES config)" };
    let depth = match st.bit_depth.label() {
        l if l.starts_with("16") => 1,
        l if l.starts_with("32") => 2,
        _ => 0,
    };
    let mut fields = vec![
        Field::choice(
            "bitDepth",
            "Depth",
            &[("8 bits per channel", json!(8)), ("16 bits per channel", json!(16)), ("32 bits per channel (float)", json!(32))],
            depth,
        ),
        Field::choice(
            "timeDisplay",
            "Time display style",
            &[
                ("Timecode", json!("timecode")),
                ("Frames", json!("frames")),
                ("Feet + Frames (35mm)", json!("feet35")),
                ("Feet + Frames (16mm)", json!("feet16")),
            ],
            {
                use effectcraft_engine::project::TimeDisplayStyle as T;
                match st.time_display {
                    T::Timecode => 0,
                    T::Frames => 1,
                    T::Feet35 => 2,
                    T::Feet16 => 3,
                }
            },
        ),
        // Time Display Style ▸ Frames ▸ Frame Count (also numbers Feet + Frames).
        Field::choice("frameStart", "Frame count", &[("Start at 0", json!(0)), ("Start at 1", json!(1))], usize::from(st.frame_start == 1)),
        Field::choice(
            "colorEngine",
            "Color engine",
            &[("Adobe-style built-in", json!("adobe")), (engine_ocio_label, json!("ocio"))],
            usize::from(st.color_engine == effectcraft_engine::project::ColorEngine::Ocio),
        ),
    ];
    // Color ▸ OCIO Config: locked while the OCIO environment variable chooses it.
    let stored = st.ocio_config.as_deref().unwrap_or("");
    if !s.services.reads_ocio_configs() {
        // The browser: a config a desktop project stores can be cleared, none can be chosen.
        if !stored.is_empty() {
            fields.push(Field::stored_path("ocioConfig", "OCIO config", stored));
        }
    } else if ocio.source != effectcraft_engine::ocio_project::Source::Env {
        fields.push(Field::clearable_path("ocioConfig", "OCIO config", stored, &["ocio"]));
    }
    fields.push(Field::note("ocioConfigStatus", &ocio_config_note(s)));
    fields.extend([
        Field::choice(
            "workingSpace",
            "Working space",
            &[
                ("None", json!("none")),
                ("sRGB IEC61966-2.1", json!("srgb")),
                ("HDTV (Rec. 709)", json!("rec709")),
                ("Rec. 2020", json!("rec2020")),
                ("Display P3", json!("p3")),
                ("ACEScg", json!("acescg")),
                ("ACES2065-1", json!("aces2065")),
            ],
            st.working_space.map_or(0, |c| 1 + effectcraft_engine::project::ColorSpace::WORKING.iter().position(|x| *x == c).unwrap_or(0)),
        ),
        // With Working Space None (After Effects' Working Gamma, 2.2 or 2.4).
        Field::choice("workingGamma", "Working gamma", &[("2.2", json!(2.2)), ("2.4", json!(2.4))], usize::from(st.working_gamma_24())),
        Field::bool("linearize", "Linearize working space", st.linearize),
        Field::bool("blendLinear", "Blend colors using 1.0 gamma", st.blend_linear),
        Field::choice(
            "hdr",
            "HDR on SDR displays and outputs",
            &[("Clip", json!("clip")), ("Compand", json!("compand")), ("Tone map", json!("toneMap"))],
            st.hdr as usize,
        ),
        Field::choice(
            "outputSpace",
            "Output color space",
            &[
                ("sRGB IEC61966-2.1 (default)", json!("default")),
                ("HDTV (Rec. 709)", json!("rec709")),
                ("Rec. 2020", json!("rec2020")),
                ("Display P3", json!("p3")),
                ("Rec. 2100 PQ (HDR)", json!("rec2100pq")),
                ("Rec. 2100 HLG (HDR)", json!("rec2100hlg")),
            ],
            {
                use effectcraft_engine::project::ColorSpace as C;
                match st.output_space {
                    Some(C::Rec709) => 1,
                    Some(C::Rec2020) => 2,
                    Some(C::DisplayP3) => 3,
                    Some(C::Rec2100Pq) => 4,
                    Some(C::Rec2100Hlg) => 5,
                    _ => 0,
                }
            },
        ),
        // Video Rendering and Effects ▸ Use.
        Field::choice(
            "renderer",
            "Video rendering and effects",
            &[(gpu_label.as_str(), json!("gpu")), ("Software Rendering", json!("software"))],
            usize::from(!st.gpu_acceleration),
        ),
    ]);
    ("Project Settings".into(), fields)
}

/// Project Settings ▸ OCIO config: which config is active, where it comes from, what it sets,
/// and that the rest of it is not applied yet.
fn ocio_config_note(s: &effectcraft_engine::Session) -> String {
    let status = s.ocio_status();
    let path = status["path"].as_str().unwrap_or("");
    let mut out = match status["source"].as_str() {
        Some("env") => tr_args("Active config: {} (set by the OCIO environment variable, which overrides the project's choice).", &[&path]),
        Some("studioDefault") => tr_args("Active config: {} (the project's, from the studio default).", &[&path]),
        Some("project") => tr_args("Active config: {} (the project's).", &[&path]),
        _ => tr("Active config: the built-in ACES config.").to_string(),
    };
    if status["inUse"] == false {
        out.push(' ');
        out.push_str(tr("It applies when the color engine is OCIO."));
    }
    if let Some(e) = status["error"].as_str() {
        out.push(' ');
        out.push_str(&tr_args("Can't read it ({}): the built-in ACES config is used instead.", &[&e]));
    } else if let Some(e) = status["workingSpaceError"].as_str() {
        out.push(' ');
        out.push_str(&tr_args("It can't set the working space: {}.", &[&e]));
    }
    if path.is_empty() {
        if !s.services.reads_ocio_configs() {
            out.push(' ');
            out.push_str(tr("OCIO config files can be chosen in the desktop app only for now."));
        }
        return out;
    }
    out.push(' ');
    out.push_str(tr("Only its scene_linear working space is used; its displays, views, looks and output transforms are not applied yet."));
    out
}

/// The Export Adobe Premiere Pro Project dialog's title and fields.
fn export_timeline_form(s: &effectcraft_engine::Session) -> (String, Vec<Field>) {
    let name = s.active_comp_id().and_then(|c| s.project.item(c)).map(|i| i.name.clone()).unwrap_or_else(|| "Composition".into());
    let dir = s.path.as_deref().and_then(|p| std::path::Path::new(p).parent()).map(|d| d.to_path_buf()).unwrap_or_default();
    let path = dir.join(format!("{name}.xml")).to_string_lossy().to_string();
    (
        "Export Adobe Premiere Pro Project".into(),
        vec![
            Field::note("note", "Writes Final Cut Pro XML (.xml), which Premiere Pro opens with File ▸ Import. Native .prproj files are not written."),
            Field::save_path("path", "File", &path),
            Field::choice(
                "format",
                "Format",
                &[
                    ("Final Cut Pro XML (.xml) – Premiere Pro", json!("xml")),
                    ("FCPXML (.fcpxml)", json!("fcpxml")),
                    ("OpenTimelineIO (.otio)", json!("otio")),
                    ("CMX 3600 EDL (.edl, V1 only)", json!("edl")),
                    ("AAF (.aaf)", json!("aaf")),
                    ("OMF (.omf, audio)", json!("omf")),
                ],
                0,
            ),
            Field::choice(
                "prerender",
                "Pre-render (ProRes 4444)",
                &[
                    ("Layers Premiere can't show (text, shapes, effects…)", json!("unsupported")),
                    ("All layers", json!("all")),
                    ("None (leave them out)", json!("none")),
                ],
                0,
            ),
            Field::choice("precomps", "Precomps", &[("Nested sequences", json!("nest")), ("Pre-render", json!("prerender"))], 0),
        ],
    )
}

/// The Layer ▸ Transform value dialog for the property named by `p` (default Position).
fn transform_form(p: &Value, layer: Option<&effectcraft_engine::project::Layer>, lt: effectcraft_engine::time::Tick) -> (String, Vec<Field>) {
    let prop = p.get("prop").and_then(Value::as_str).unwrap_or("position");
    let cur = layer.and_then(|l| l.transform()).and_then(|tr| tr.get(if prop == "anchorPoint" { "anchor" } else { prop })).map(|pr| pr.value_at(lt));
    let v = cur.map(|c| c.as_vec3()).unwrap_or([0.0; 3]);
    let three = layer.is_some_and(|l| l.is_3d());
    let title = match prop {
        "anchor" => "Anchor Point",
        "position" => "Position",
        "scale" => "Scale",
        "orientation" => "Orientation",
        "rotation" => "Rotation",
        _ => "Opacity",
    };
    let fields = match prop {
        "rotation" | "opacity" => vec![Field::num("value", if prop == "rotation" { "Degrees" } else { "Opacity (%)" }, v[0])],
        "orientation" => vec![Field::num("value[0]", "X", v[0]), Field::num("value[1]", "Y", v[1]), Field::num("value[2]", "Z", v[2])],
        _ if three => vec![Field::num("value[0]", "X", v[0]), Field::num("value[1]", "Y", v[1]), Field::num("value[2]", "Z", v[2])],
        _ => vec![Field::num("value[0]", "X", v[0]), Field::num("value[1]", "Y", v[1])],
    };
    (title.into(), fields)
}

/// The Import dialog's note on how a PhotoCraft file imports as a composition.
fn pcraft_note() -> Field {
    Field::note("pcraftNote", "Composition uses canvas-sized saved pixels. Masks, effects and profiles may differ; use Footage for the saved appearance.")
}

/// If `id` is a dialog command invoked without its parameters, open its form and return true.
pub fn open_form(app: &mut EffectcraftApp, id: &str, p: &Value) -> bool {
    let s = &app.session;
    let comp = s.active_comp();
    let layer = comp.and_then(|c| s.state.selected_layers.first().and_then(|l| c.layer(*l)));
    let t = s.time();
    let lt = layer.map(|l| l.layer_time(t)).unwrap_or(t);
    let mut base = p.clone();
    let (title, fields): (String, Vec<Field>) = match id {
        "file.import" if !has(p, &["importAs"]) && imports_ext(p, &["pcraft"]) && !is_layered(p) => {
            let drag = p.get("drag").and_then(Value::as_bool).unwrap_or(false);
            let sel = usize::from(drag && s.prefs.drag_import_as() != "footage");
            let mut fields =
                vec![Field::choice("importAs", "Import Kind", &[("Footage", json!("footage")), ("Composition", json!("composition"))], sel), pcraft_note()];
            // A PDF or Illustrator file picked with it keeps its Page field.
            if is_pdf(p) && !has(p, &["page"]) {
                fields.push(Field::num("page", "Page", 1.0));
            }
            ("Import PhotoCraft File".into(), fields)
        }
        // Photoshop files: Import Kind (Footage / Composition / – Retain Layer Sizes). Dropped
        // files start at Settings ▸ Import ▸ Default Drag Import As.
        "file.import" if !has(p, &["importAs"]) && is_layered(p) => {
            let kinds =
                [("Footage", json!("footage")), ("Composition", json!("composition")), ("Composition - Retain Layer Sizes", json!("compositionLayerSizes"))];
            let drag = p.get("drag").and_then(Value::as_bool).unwrap_or(false);
            let sel = if drag { kinds.iter().position(|(_, v)| v.as_str() == Some(s.prefs.drag_import_as())).unwrap_or(0) } else { 1 };
            let mut fields = vec![Field::choice("importAs", "Import Kind", &kinds, sel)];
            // A PhotoCraft file picked with it keeps its compatibility note.
            fields.extend(imports_ext(p, &["pcraft"]).then(pcraft_note));
            ("Import Photoshop File".into(), fields)
        }
        // PDF / Illustrator files: Import Kind and the page.
        "file.import" if !has(p, &["importAs", "page"]) && is_pdf(p) => (
            "Import PDF / Illustrator File".into(),
            vec![
                Field::choice(
                    "importAs",
                    "Import Kind",
                    &[
                        ("Footage", json!("footage")),
                        ("Composition", json!("composition")),
                        ("Composition - Retain Layer Sizes", json!("compositionLayerSizes")),
                    ],
                    0,
                ),
                Field::num("page", "Page", 1.0),
            ],
        ),
        // Puppet tool ▸ Follow-Through.
        "puppet.follow" if !has(p, &["delay", "amount", "cascade"]) => (
            "Puppet Follow-Through".into(),
            vec![
                Field::num("delay", "Delay (s)", 0.1),
                Field::num("amount", "Amount (%)", 100.0),
                Field::bool("cascade", "Cascade (farther pins trail longer)", true),
            ],
        ),
        // Puppet tool ▸ Record Options.
        "puppet.recordOptions" if !has(p, &["speed", "smoothing", "useDraftDeformation", "showMesh"]) => {
            let o = &s.state.puppet;
            (
                "Puppet Record Options".into(),
                vec![
                    Field::num("speed", "Speed (%)", o.record_speed),
                    Field::num("smoothing", "Smoothing", o.record_smoothing),
                    Field::bool("useDraftDeformation", "Use Draft Deformation", o.record_draft),
                    Field::bool("showMesh", "Show Mesh", o.record_show_mesh),
                ],
            )
        }
        // Double-click a keyframe (or its context menu ▸ Edit Value…): the property's value at
        // that key, like After Effects' value dialog.
        "keys.set" if !has(p, &["value", "newTime"]) => {
            let l = p.get("layer").and_then(Value::as_u64).and_then(|l| comp?.layer(effectcraft_engine::project::LayerId(l)));
            let pr = l.and_then(|l| l.props.find(p.get("prop").and_then(Value::as_u64)?));
            let t = p.get("time").and_then(Value::as_f64).map(effectcraft_engine::time::Tick::from_seconds_f64);
            let Some((pr, t)) = pr.zip(t) else { return false };
            let Some(k) = pr.keys.iter().min_by_key(|k| (k.time.0 - t.0).abs()) else { return false };
            let Some(fields) = value_fields(&pr.name, &k.value) else { return false };
            (pr.name.clone(), fields)
        }
        // A property's context menu ▸ Edit Value…: its value at the current time.
        "prop.set" if !has(p, &["value"]) => {
            let l = p.get("layer").and_then(Value::as_u64).and_then(|l| comp?.layer(effectcraft_engine::project::LayerId(l)));
            let Some((l, pr)) = l.and_then(|l| Some((l, l.props.find(p.get("prop").and_then(Value::as_u64)?)?))) else { return false };
            let Some(fields) = value_fields(&pr.name, &pr.value_at(l.layer_time(t))) else { return false };
            (pr.name.clone(), fields)
        }
        "layer.setTransform" if !has(p, &["value"]) => transform_form(p, layer, lt),
        "path.freeTransform" if !has(p, &["scale", "rotation", "offset"]) => (
            "Free Transform Points".into(),
            vec![
                Field::num("scale[0]", "Scale X (%)", 100.0),
                Field::num("scale[1]", "Scale Y (%)", 100.0),
                Field::num("rotation", "Rotation (degrees)", 0.0),
                Field::num("offset[0]", "Move X", 0.0),
                Field::num("offset[1]", "Move Y", 0.0),
            ],
        ),
        "layer.mask.set" if !has(p, &["value"]) => {
            let field = p.get("field").and_then(Value::as_str).unwrap_or("feather");
            let first = layer.and_then(|l| l.masks()).and_then(|m| m.groups().next()).and_then(|g| g.get(field)).map(|pr| pr.value_at(lt).as_f64());
            let (title, label, d) = match field {
                "feather" => ("Mask Feather", "Feather (pixels)", 0.0),
                "opacity" => ("Mask Opacity", "Opacity (%)", 100.0),
                _ => ("Mask Expansion", "Expansion (pixels)", 0.0),
            };
            (title.into(), vec![Field::num("value", label, first.unwrap_or(d))])
        }
        "layer.mask.shape" if !has(p, &["rect", "bounds"]) => return open_mask_shape(app, p),
        "layer.autoOrient" if !has(p, &["mode"]) => {
            let cur = layer.map(|l| l.auto_orient as usize).unwrap_or(0);
            (
                "Auto-Orientation".into(),
                vec![Field::choice(
                    "mode",
                    "Mode",
                    &[
                        ("Off", json!("off")),
                        ("Orient Along Path", json!("alongPath")),
                        ("Orient Towards Camera", json!("towardsCamera")),
                        ("Orient Towards Point of Interest", json!("towardsPointOfInterest")),
                    ],
                    cur.min(3),
                )],
            )
        }
        // The time as the project displays it (timecode, or frames from Start Numbering Frames At,
        // or feet + frames), which `time.set` reads back the same way.
        "time.set" if !has(p, &["time", "frame", "timecode"]) => {
            let shown = comp.map(|c| crate::panels::timecode(s, c, t)).unwrap_or_default();
            ("Go to Time".into(), vec![Field::text("timecode", "Time", &shown)])
        }
        "view.addGuide" if !has(p, &["position"]) => {
            let (w, _) = comp.map(|c| (c.width, c.height)).unwrap_or((1920, 1080));
            (
                "Add Guide".into(),
                vec![
                    Field::choice("orientation", "Orientation", &[("Vertical", json!("vertical")), ("Horizontal", json!("horizontal"))], 0),
                    Field::num("position", "Position (pixels)", w as f64 / 2.0),
                ],
            )
        }
        "view.addPercentGuide" if !has(p, &["position"]) => (
            "Add Percentage Guide".into(),
            vec![
                Field::choice("orientation", "Orientation", &[("Vertical", json!("vertical")), ("Horizontal", json!("horizontal"))], 0),
                Field::num("position", "Position (percent of the composition)", 50.0),
            ],
        ),
        // Several items selected: After Effects' New Composition from Selection dialog.
        "file.newCompFromSelection"
            if s.state.project_selection.len() > 1 && !has(p, &["single", "dimensionsFrom", "duration", "sequence", "addToRenderQueue"]) =>
        {
            new_comp_from_selection_form(s)
        }
        "layer.sequence" if !has(p, &["overlap"]) => (
            "Sequence Layers".into(),
            vec![
                Field::bool("overlap", "Overlap", false),
                Field::num("duration", "Duration (seconds)", 1.0),
                Field::choice(
                    "transition",
                    "Transition",
                    &[
                        ("Off", json!("off")),
                        ("Dissolve Front Layer", json!("dissolveFront")),
                        ("Cross Dissolve Front and Back Layers", json!("crossDissolve")),
                    ],
                    0,
                ),
            ],
        ),
        // A setting the command knows applies without the dialog (the dialog would send its own
        // value for it). Naming only the footage opens it, and so do keys the command doesn't
        // know, which would otherwise change nothing without a word.
        "file.interpretFootage" | "file.interpretProxy" if !gives_setting(id, p) => {
            let proxy = id == "file.interpretProxy";
            let Some(form) = interpret_footage_form(s, proxy, &mut base) else { return false };
            form
        }
        "file.projectSettings" if p.as_object().is_none_or(|m| m.is_empty()) => project_settings_form(s),
        "layer.autoTrace" if !has(p, &["channel", "timeSpan", "threshold"]) => (
            "Auto-trace".into(),
            vec![
                Field::choice("timeSpan", "Time Span", &[("Current Frame", json!("currentFrame")), ("Work Area", json!("workArea"))], 0),
                Field::choice(
                    "channel",
                    "Channel",
                    &[("Alpha", json!("alpha")), ("Red", json!("red")), ("Green", json!("green")), ("Blue", json!("blue")), ("Luminance", json!("luminance"))],
                    0,
                ),
                Field::bool("invert", "Invert", false),
                Field::num("blur", "Blur (pixels before auto-trace)", 1.0),
                Field::num("tolerance", "Tolerance (pixels)", 1.0),
                Field::num("threshold", "Threshold (%)", 50.0),
                Field::num("minimumArea", "Minimum Area (pixels)", 10.0),
                Field::num("cornerRoundness", "Corner Roundness (%)", 50.0),
                Field::bool("applyToNewLayer", "Apply To New Layer", false),
            ],
        ),
        "layer.sceneEditDetection" if !has(p, &["mode"]) => (
            "Scene Edit Detection".into(),
            vec![
                Field::choice(
                    "mode",
                    "Action",
                    &[("Create Markers", json!("markers")), ("Split Layers", json!("split")), ("Split and Precompose", json!("splitPrecompose"))],
                    0,
                ),
                Field::num("threshold", "Sensitivity threshold (0–1, lower finds more)", 0.25),
            ],
        ),
        "layer.alignVideoToData" if !has(p, &["data", "videoStart"]) => {
            let data: Vec<(String, Value)> = s
                .project
                .items
                .values()
                .filter(|i| matches!(&i.kind, effectcraft_engine::project::ItemKind::Footage(f) if f.kind == effectcraft_engine::project::FootageKind::Data))
                .map(|i| (i.name.clone(), json!(i.id.0)))
                .collect();
            if data.is_empty() {
                info(app, "Align Video to Data", "Import a data file (JSON, CSV or TSV with a time column) first: File ▸ Import.");
                return true;
            }
            let opts: Vec<(&str, Value)> = data.iter().map(|(n, v)| (n.as_str(), v.clone())).collect();
            (
                "Align Video to Data".into(),
                vec![
                    Field::choice("data", "Data", &opts, 0),
                    Field::text("key", "Time field (empty: automatic)", ""),
                    Field::text("videoStart", "Video start (ISO date-time, hh:mm:ss, timecode; empty: file date)", ""),
                    Field::num("dataStart", "First sample at (comp seconds)", 0.0),
                ],
            )
        }
        // File ▸ Export ▸ Adobe Premiere Pro Project…: Final Cut Pro XML (or FCPXML / OTIO / EDL).
        "file.exportTimeline" if !has(p, &["path"]) => {
            // Its pre-renders run as a job in Window ▸ Progress, not with the window waiting (#2269).
            match base.as_object_mut() {
                Some(m) => {
                    m.insert("background".into(), json!(true));
                }
                None => base = json!({"background": true}),
            }
            export_timeline_form(s)
        }
        "file.importPlaceholder" | "file.replaceWithPlaceholder" if p.as_object().is_none_or(|m| m.is_empty()) => (
            "New Placeholder".into(),
            vec![
                Field::text("name", "Name", "Placeholder"),
                Field::num("width", "Width", 1920.0),
                Field::num("height", "Height", 1080.0),
                Field::num("frameRate", "Frame rate", 29.97),
                Field::num("duration", "Duration (seconds)", 30.0),
            ],
        ),
        "file.importSolid" | "file.replaceWithSolid" if p.as_object().is_none_or(|m| m.is_empty()) => {
            let (w, h) = comp.map(|c| (c.width, c.height)).unwrap_or((1920, 1080));
            (
                "Solid Settings".into(),
                vec![
                    Field::text("name", "Name", "Solid"),
                    Field::text("color", "Color (#rrggbb)", "#808080"),
                    Field::num("width", "Width", w as f64),
                    Field::num("height", "Height", h as f64),
                ],
            )
        }
        // File ▸ Save as Template…
        "templates.saveAs" if !has(p, &["name"]) => {
            let name = s
                .path
                .as_deref()
                .and_then(|p| std::path::Path::new(p).file_stem().map(|n| n.to_string_lossy().to_string()))
                .or_else(|| s.active_comp_id().and_then(|c| s.project.item(c)).map(|i| i.name.clone()))
                .unwrap_or_else(|| "My Template".into());
            (
                "Save as Template".into(),
                vec![
                    Field::text("name", "Template name", &name),
                    Field::text("description", "Description", ""),
                    Field::text("category", "Category", "My Templates"),
                    Field::bool("embedFootage", "Embed footage files", true),
                    Field::num("embedLimitMB", "Embed up to (MB)", effectcraft_engine::templates::EMBED_LIMIT_MB),
                ],
            )
        }
        // View ▸ Simulate Output ▸ My Custom RGB…
        "view.customRgb" if p.as_object().is_none_or(|m| m.is_empty()) => {
            let c = &s.prefs.custom_rgb;
            let num = |k: &str, l: &str, v: f64| Field { key: k.into(), label: l.into(), kind: FieldKind::Number { value: v, speed: 0.001 }, show_if: None };
            (
                "My Custom RGB".into(),
                vec![
                    Field::text("name", "Name", &c.name),
                    num("red[0]", "Red x", c.red[0]),
                    num("red[1]", "Red y", c.red[1]),
                    num("green[0]", "Green x", c.green[0]),
                    num("green[1]", "Green y", c.green[1]),
                    num("blue[0]", "Blue x", c.blue[0]),
                    num("blue[1]", "Blue y", c.blue[1]),
                    num("white[0]", "White point x", c.white[0]),
                    num("white[1]", "White point y", c.white[1]),
                    num("gamma", "Gamma", c.gamma),
                    Field::bool("srgbCurve", "Use the sRGB curve (ignore Gamma)", c.srgb_curve),
                    Field::path("icc", "ICC profile (replaces the numbers)", &c.icc, &["icc", "icm"]),
                    Field::bool("preserveRgb", "Preserve RGB", s.state.viewer.simulation.preserve_rgb),
                ],
            )
        }
        _ => return false,
    };
    form(app, &title, id, base, fields);
    true
}

fn open_mask_shape(app: &mut EffectcraftApp, p: &Value) -> bool {
    let Ok((comp, layer, mask, b)) = effectcraft_engine::commands::mask_shape_target(&app.session, p) else { return false };
    let fields = vec![
        Field::num("bounds[1]", "Top (pixels)", b[1]),
        Field::num("bounds[0]", "Left (pixels)", b[0]),
        Field::num("bounds[2]", "Right (pixels)", b[2]),
        Field::num("bounds[3]", "Bottom (pixels)", b[3]),
        Field::choice("shape", "Shape", &[("Keep Shape", json!("keep")), ("Rectangle", json!("rect")), ("Ellipse", json!("ellipse"))], 0),
    ];
    form(app, "Mask Shape", "layer.mask.shape", json!({"comp": comp.0, "layer": layer.0, "mask": mask}), fields);
    app.dialog_state.form.check = Some(effectcraft_engine::commands::mask_shape_check);
    let target = app.session.track_mask_target(comp, layer, mask);
    app.dialog_state.form.preview = Some(FormPreview::new(target, effectcraft_engine::commands::mask_shape_preview));
    true
}

pub fn previewed(app: &EffectcraftApp) -> Option<&std::sync::Arc<effectcraft_engine::project::Project>> {
    let form = &app.dialog_state.form;
    let preview = form.preview.as_ref().filter(|p| app.dialog == Some(Dialog::Form) && app.session.tracks_mask(&p.target))?;
    let (basis, draft) = preview.shown.as_ref()?;
    basis.same(&DraftBasis::of(&app.session, &form.params())).then_some(draft)
}

pub fn previewing(app: &EffectcraftApp) -> bool {
    app.dialog == Some(Dialog::Form) && app.dialog_state.form.preview.is_some()
}

/// Edit a list in the form draft. In particular, a comma or newline within a label is ordinary text.
fn string_list(
    ui: &mut egui::Ui,
    key: &str,
    items: &mut Vec<StringListItem>,
    next_editor: &mut u64,
    regs: &mut Vec<(String, egui::Rect, String)>,
) -> egui::Rect {
    let prefix = format!("form.field.{key}");
    let len = items.len();
    let mut remove = None;
    let mut swap = None;
    ui.vertical(|ui| {
        for (i, item) in items.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let id = *item.editor.get_or_insert_with(|| {
                    // Reuse IDs between dialogs, but never their previous text edit state.
                    let id = egui::Id::unique(("form-string-list", key, *next_editor));
                    *next_editor = next_editor.saturating_add(1);
                    ui.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(id));
                    id
                });
                let edit = ui.add(egui::TextEdit::multiline(&mut item.text).id(id).desired_rows(1).desired_width(160.0).hint_text(tr("Item name")));
                regs.push((format!("{prefix}.{i}"), edit.rect, item.text.clone()));
                let row = i + 1;
                crate::a11y::name(&edit, &tr_args("Item {}", &[&row]));
                let mut button = |action: &str, symbol: &str, label: &str, enabled: bool| {
                    let b = ui.add_enabled(enabled, egui::Button::new(symbol)).on_hover_text(tr(label));
                    // The glyph stays first (WCAG 2.5.3); the row says which item the action is for.
                    crate::a11y::button(&b, &tr_args("{} {}, item {}", &[&symbol, &tr(label), &row]), enabled);
                    regs.push((format!("{prefix}.{action}.{i}"), b.rect, label.into()));
                    b.clicked()
                };
                if button("up", "↑", "Move Up", i > 0) {
                    swap = Some((i, i.saturating_sub(1)));
                }
                if button("down", "↓", "Move Down", i + 1 < len) {
                    swap = Some((i, i + 1));
                }
                if button("remove", "−", "Remove", len > 1) {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            if let Some(id) = items.remove(i).editor {
                ui.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(id));
            }
        } else if let Some((from, to)) = swap {
            items.swap(from, to);
        }
        let add = ui.button(tr("Add Item"));
        regs.push((format!("{prefix}.add"), add.rect, "Add Item".into()));
        if add.clicked() {
            items.push(StringListItem::new(String::new()));
        }
    })
    .response
    .rect
}

/// The label and control rows of a form: the part of [`show_form`] that scrolls.
fn form_grid(ui: &mut egui::Ui, f: &mut Form, regs: &mut Vec<(String, egui::Rect, String)>, browse: &mut Option<usize>, focused: &mut bool) {
    egui::Grid::new("form-grid").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
        // A field that does not show gets no row at all: no label, no control, no automation id,
        // and no place in the keyboard order.
        for i in 0..f.fields.len() {
            // Read as the row is drawn: a choice drawn above can change which fields show.
            if !f.shows(&f.fields[i]) {
                continue;
            }
            let fl = &mut f.fields[i];
            let label = ui.label(tr(&fl.label));
            let r = match &mut fl.kind {
                FieldKind::Number { value, speed } => {
                    let dec = if *speed < 0.01 { 5 } else { 3 };
                    let r = ui.add(crate::widgets::drag_value(egui::DragValue::new(value).speed(*speed).max_decimals(dec)));
                    // The first field takes the keyboard when the form opens. (A number edits
                    // as text once focused; the selection is clamped to what it shows.)
                    if !std::mem::replace(focused, true) {
                        crate::widgets::focus_on_open(ui.ctx(), &r, &" ".repeat(64));
                    }
                    r.rect
                }
                FieldKind::Text(s) => {
                    let r = ui.add(egui::TextEdit::singleline(s).desired_width(220.0));
                    if !std::mem::replace(focused, true) {
                        crate::widgets::focus_on_open(ui.ctx(), &r, s);
                    }
                    r.rect
                }
                FieldKind::StringList { items, next_editor } => string_list(ui, &fl.key, items, next_editor, regs),
                FieldKind::Path { value, clear, browse: can_browse, .. } => {
                    ui.horizontal(|ui| {
                        let width = if *clear { 110.0 } else { 150.0 };
                        let r = ui.add(egui::TextEdit::singleline(value).desired_width(width)).labelled_by(label.id).rect;
                        if *can_browse {
                            let b = ui.button(tr("Browse…"));
                            regs.push((format!("form.field.{}.browse", fl.key), b.rect, "Browse…".into()));
                            if b.clicked() {
                                *browse = Some(i);
                            }
                        }
                        if *clear {
                            // Empties the field; the command applies it on OK.
                            let c = ui.add_enabled(!value.is_empty(), egui::Button::new(tr("Clear")));
                            regs.push((format!("form.field.{}.clear", fl.key), c.rect, "Clear".into()));
                            if c.clicked() {
                                value.clear();
                            }
                        }
                        r
                    })
                    .inner
                }
                FieldKind::SavePath(value) => {
                    ui.horizontal(|ui| {
                        let r = ui.add(egui::TextEdit::singleline(value).desired_width(150.0)).rect;
                        let b = ui.button(tr("Browse…"));
                        regs.push((format!("form.field.{}.browse", fl.key), b.rect, "Browse…".into()));
                        if b.clicked() {
                            *browse = Some(i);
                        }
                        r
                    })
                    .inner
                }
                // A fixed width: in the grid's value column a wrapping label would otherwise
                // shrink to a word per line.
                FieldKind::Note(text) => {
                    ui.scope(|ui| {
                        ui.set_width(220.0);
                        ui.add(egui::Label::new(egui::RichText::new(tr(text.as_str())).small()).wrap())
                    })
                    .inner
                    .rect
                }
                FieldKind::Bool(b) => {
                    // the label is drawn in the left column, so a screen reader finds no name on
                    // the box itself
                    let r = crate::widgets::labelled_checkbox(ui, b, "");
                    crate::a11y::check_box(&r, tr(&fl.label), *b, true);
                    r.rect
                }
                FieldKind::Choice { options, sel } => {
                    let cur = options.get(*sel).map(|o| o.0.clone()).unwrap_or_default();
                    // The column keeps its width: a long choice (a GPU adapter's name) ends in an
                    // ellipsis instead of widening the form past the dialog (#978).
                    egui::ComboBox::from_id_salt(("form", fl.key.as_str()))
                        .selected_text(tr(&cur))
                        .width(240.0)
                        .truncate()
                        .show_ui(ui, |ui| {
                            for (i, (l, _)) in options.iter().enumerate() {
                                ui.selectable_value(sel, i, tr(l));
                            }
                        })
                        .response
                        .rect
                }
            };
            regs.push((format!("form.field.{}", fl.key), r, fl.label.clone()));
            ui.end_row();
        }
    });
}

pub fn show_form(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let mut f = app.dialog_state.form.clone();
    if f.preview.as_ref().is_some_and(|p| !app.session.tracks_mask(&p.target)) {
        app.dialog = None;
        app.dialog_state.form = Form::default();
        app.ui.status = tr("The original mask is no longer available. The dialog was closed without changes.").to_string();
        return;
    }
    let previewing = f.preview.is_some();
    let place = if previewing { super::live_preview::PLACE } else { super::dialogs::Placement::default() };
    let mut preview_on = f.preview.as_ref().is_some_and(|p| p.on);
    let (mut ok, mut close) = (false, false);
    let mut valid = true;
    // Rows are 30 px; a note wraps at about 40 characters a line, so OK and Cancel stay in view.
    let rows: f32 = f
        .fields
        .iter()
        .filter(|fl| f.shows(fl))
        .map(|fl| match &fl.kind {
            FieldKind::Note(text) => 10.0 + 15.0 * (text.chars().count() as f32 / 40.0).ceil().max(1.0),
            FieldKind::StringList { items, .. } => 30.0 * (items.len() as f32 + 1.0),
            _ => 30.0,
        })
        .sum();
    let h = 120.0 + rows + if previewing { 30.0 } else { 0.0 } + if f.check.is_some() { 24.0 } else { 0.0 };
    let mut regs: Vec<(String, egui::Rect, String)> = vec![];
    let mut browse: Option<usize> = None;
    let mut focused = false;
    // Wide enough for a label column and a 240 px popup. Only the fields scroll, and only
    // vertically: OK and Cancel sit under the scroll area, so they are always in view (#978).
    super::dialogs::modal_fit_placed(ctx, &f.title.clone(), vec2(480.0, h), t, place, |ui, _| {
        let footer = 14.0 + ui.spacing().interact_size.y + 2.0 * ui.spacing().item_spacing.y;
        let max_height = (super::dialogs::modal_space(ctx).y - 84.0 - footer).max(40.0);
        egui::ScrollArea::vertical().max_height(max_height).auto_shrink([false, true]).show(ui, |ui| {
            form_grid(ui, &mut f, &mut regs, &mut browse, &mut focused);
        });
        if previewing {
            super::live_preview::checkbox(ui, &mut app.auto, &mut preview_on, "form.preview");
        }
        // Check the fields as this frame shows them, so the message and OK's state are not a frame behind.
        f.error = f.check.and_then(|check| check(&app.session, &f.params()).err()).map(|e| e.to_string());
        if f.check.is_some() {
            let r = ui.colored_label(t.danger, f.error.as_deref().map(tr).unwrap_or_default());
            if let Some(error) = &f.error {
                regs.push(("form.error".into(), r.rect, error.clone()));
            }
        }
        // A hidden field does not block OK: only the fields that show are checked.
        valid = f.error.is_none()
            && f.fields.iter().filter(|fl| f.shows(fl)).all(|field| match &field.kind {
                FieldKind::StringList { items, .. } => !items.is_empty() && items.iter().all(|item| !item.text.is_empty()),
                _ => true,
            });
        ui.add_space(14.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let b = ui.add_enabled(valid, egui::Button::new(egui::RichText::new(tr("   OK   ")).color(Color32::WHITE)).fill(t.accent));
            regs.push(("form.ok".into(), b.rect, "OK".into()));
            if b.clicked() {
                ok = true;
            }
            let c = ui.button(tr("Cancel"));
            regs.push(("form.cancel".into(), c.rect, "Cancel".into()));
            if c.clicked() {
                close = true;
            }
        });
    });
    for (id, r, l) in regs {
        app.auto.add(&id, r, &l);
    }
    if let Some(i) = browse
        && let Some(FieldKind::Path { value, exts, .. }) = f.fields.get_mut(i).map(|f| &mut f.kind)
    {
        let exts: Vec<&str> = exts.iter().map(String::as_str).collect();
        match app.hooks.pick_files.as_ref() {
            Some(pick) => {
                if let Some(path) = pick(&exts).into_iter().next() {
                    *value = path;
                }
            }
            None => app.ui.status = "no file dialog available: type the path".into(),
        }
    }
    if let Some(i) = browse
        && let Some(FieldKind::SavePath(value)) = f.fields.get_mut(i).map(|f| &mut f.kind)
    {
        match app.hooks.save_dialog(value) {
            Some(Some(path)) => *value = path,
            Some(None) => {}
            None => app.ui.status = "no file dialog available: type the path".into(),
        }
    }
    let enter = !ctx.egui_wants_keyboard_input() && ctx.input(|i| i.key_pressed(egui::Key::Enter));
    if browse.is_some() {
        // A picked path changed the fields after the dialog was drawn; draw the new check next frame.
        ctx.request_repaint();
    }
    f.error = f.check.and_then(|check| check(&app.session, &f.params()).err()).map(|e| e.to_string());
    valid &= f.error.is_none();
    let params = f.params();
    if let Some(p) = f.preview.as_mut() {
        p.on = preview_on;
        if p.follow(&app.session, &params, valid) {
            ctx.request_repaint();
        }
    }
    app.dialog_state.form = f.clone();
    if valid && (ok || enter) {
        app.dialog = None;
        match app.session.execute(&f.command, params) {
            Ok(r) => {
                app.report_import_errors(&f.command, &r);
                app.dialog_state.form.preview = None;
            }
            Err(e) if f.check.is_some() => {
                // The check passed but the command refused: the status line keeps the reason, since the
                // next frame's check no longer has an error to show.
                app.ui.status = e.to_string();
                app.dialog = Some(Dialog::Form);
                app.dialog_state.form.error = Some(e.to_string());
                ctx.request_repaint();
            }
            Err(e) => app.ui.status = e.to_string(),
        }
        return;
    }
    if close {
        app.dialog = None;
        app.dialog_state.form.preview = None;
    }
}

/// Whether `dialog` opens over Settings (GPU Information, Purge). It closes back to Settings only
/// when Settings was open when it opened; a Purge from the menu closes to no dialog.
pub(crate) fn opens_over_settings(dialog: Option<Dialog>) -> bool {
    matches!(dialog, Some(Dialog::Info | Dialog::PurgeCaches))
}

/// Close the information dialog without abandoning a pending Settings transaction.
pub(crate) fn close_info(app: &mut EffectcraftApp) {
    app.dialog = app.dialog_state.prefs_snapshot.is_some().then_some(Dialog::Settings);
}

pub fn show_info(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let (title, body) = app.dialog_state.info.clone();
    // Enter presses OK, the default (and only) button.
    let mut close = !ctx.egui_wants_keyboard_input() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
    // The text wraps within this small dialog; avoid a horizontal scrollbar changing its height.
    super::dialogs::modal_vertical(ctx, &title, vec2(440.0, 160.0), t, |ui| {
        ui.label(tr(&body));
        ui.add_space(16.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(egui::Button::new(egui::RichText::new(tr("   OK   ")).color(Color32::WHITE)).fill(t.accent)).clicked() {
                close = true;
            }
        });
    });
    if close {
        close_info(app);
    }
}

pub fn show_view_options(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let mut close = false;
    super::dialogs::modal(ctx, "View Options", vec2(360.0, 330.0), t, |ui| {
        let v = &mut app.ui.viewer;
        crate::widgets::labelled_checkbox(ui, &mut v.show_layer_controls, tr("Layer controls"));
        crate::widgets::labelled_checkbox(ui, &mut v.show_masks, tr("Masks"));
        crate::widgets::labelled_checkbox(ui, &mut v.rulers, tr("Rulers"));
        crate::widgets::labelled_checkbox(ui, &mut v.guides, tr("Guides"));
        crate::widgets::labelled_checkbox(ui, &mut v.grid, tr("Grid"));
        crate::widgets::labelled_checkbox(ui, &mut v.safe_margins, tr("Title/action safe"));
        crate::widgets::labelled_checkbox(ui, &mut v.transparency_grid, tr("Transparency grid"));
        ui.add_space(12.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(egui::Button::new(egui::RichText::new(tr("   OK   ")).color(Color32::WHITE)).fill(t.accent)).clicked() {
                close = true;
            }
        });
    });
    if close {
        app.dialog = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photocraft_import_offers_footage_or_canvas_sized_layers() {
        for (pref, expected) in [("footage", "footage"), ("comp", "composition"), ("compLayerSizes", "composition")] {
            let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
            app.session.prefs.import.drag_import_as = pref.into();
            let reply = crate::menus::invoke(&mut app, &egui::Context::default(), "file.import", json!({"paths":["/picked.pcraft"],"drag":true})).unwrap();
            assert_eq!(reply["dialog"], "file.import");
            assert_eq!(app.dialog_state.form.title, "Import PhotoCraft File");
            assert_eq!(app.dialog_state.form.params()["importAs"], expected);
            assert!(app.dialog_state.form.params().get("pcraftNote").is_none());
            let FieldKind::Choice { options, .. } = &app.dialog_state.form.fields[0].kind else { panic!("no import choices") };
            assert_eq!(options.len(), 2, "Retain Layer Sizes is not offered for canvas-sized PhotoCraft pixels");
            assert!(app.dialog_state.form.params().get("page").is_none(), "no page without a PDF");
        }
    }

    #[test]
    fn photocraft_import_with_a_pdf_keeps_the_page_field() {
        for pdf in ["/picked.pdf", "/picked.ai"] {
            let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
            let reply =
                crate::menus::invoke(&mut app, &egui::Context::default(), "file.import", json!({"paths": ["/picked.pcraft", pdf], "drag": true})).unwrap();
            assert_eq!(reply["dialog"], "file.import");
            assert_eq!(app.dialog_state.form.title, "Import PhotoCraft File");
            assert_eq!(app.dialog_state.form.params()["page"], json!(1.0), "{pdf}");
        }
    }

    #[test]
    fn photocraft_import_with_a_photoshop_file_keeps_the_note() {
        let has_note = |paths: Value| {
            let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
            let reply = crate::menus::invoke(&mut app, &egui::Context::default(), "file.import", json!({"paths": paths, "drag": true})).unwrap();
            assert_eq!(reply["dialog"], "file.import");
            assert_eq!(app.dialog_state.form.title, "Import Photoshop File");
            let FieldKind::Choice { options, .. } = &app.dialog_state.form.fields[0].kind else { panic!("no import choices") };
            assert_eq!(options.len(), 3);
            app.dialog_state.form.fields.iter().any(|f| f.key == "pcraftNote")
        };
        for psd in ["/picked.psd", "/picked.psb"] {
            assert!(has_note(json!(["/picked.pcraft", psd])), "{psd}");
            assert!(!has_note(json!([psd])), "{psd}");
        }
    }

    #[test]
    fn renderer_form_keeps_descriptive_labels_and_stable_option_values() {
        crate::i18n::set_current("en");
        let (_, fields) = project_settings_form(&effectcraft_engine::Session::default());
        let renderer = fields.iter().find(|field| field.key == "renderer").unwrap();
        let FieldKind::Choice { options, .. } = &renderer.kind else { panic!("renderer must be a choice") };
        assert_eq!(
            options.as_slice(),
            &[("GPU Acceleration (no GPU: software)".to_string(), json!("gpu")), ("Software Rendering".to_string(), json!("software"))]
        );
    }

    /// Project Settings ▸ OCIO config: a path with Clear, or, while the OCIO environment variable
    /// chooses the config, no field to send at all (the command would refuse it).
    #[test]
    fn ocio_config_row_is_locked_by_the_environment_variable() {
        crate::i18n::set_current("en");
        let mut s = effectcraft_engine::Session::default();
        let (_, fields) = project_settings_form(&s);
        assert!(fields.iter().any(|f| f.key == "ocioConfig" && matches!(f.kind, FieldKind::Path { clear: true, .. })));
        s.ocio_env = Some("/studio/config.ocio".into());
        let (_, fields) = project_settings_form(&s);
        assert!(fields.iter().all(|f| f.key != "ocioConfig"));
        let note = fields.iter().find_map(|f| match &f.kind {
            FieldKind::Note(t) if f.key == "ocioConfigStatus" => Some(t.clone()),
            _ => None,
        });
        assert!(note.is_some_and(|n| n.contains("/studio/config.ocio") && n.contains("environment variable")));
    }

    /// The browser, which can't read a config: no row to choose one, and a stored one can only be
    /// cleared.
    #[test]
    fn a_host_that_reads_no_configs_offers_only_clearing_a_stored_one() {
        struct NoConfigs;
        impl effectcraft_engine::Services for NoConfigs {
            fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::NotFound.into())
            }
            fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::ErrorKind::Unsupported.into())
            }
            fn reads_ocio_configs(&self) -> bool {
                false
            }
        }
        crate::i18n::set_current("en");
        let mut s = effectcraft_engine::Session { services: std::sync::Arc::new(NoConfigs), ..Default::default() };
        let (_, fields) = project_settings_form(&s);
        assert!(fields.iter().all(|f| f.key != "ocioConfig"));
        assert!(fields.iter().any(|f| matches!(&f.kind, FieldKind::Note(t) if f.key == "ocioConfigStatus" && t.contains("desktop app"))));
        std::sync::Arc::make_mut(&mut s.project).settings.ocio_config = Some("/studio/a.ocio".into());
        let (_, fields) = project_settings_form(&s);
        assert!(fields.iter().any(|f| f.key == "ocioConfig" && matches!(f.kind, FieldKind::Path { clear: true, browse: false, .. })));
    }

    /// An `OCIO` variable set to blanks is unset: the form shows the config row, and submitting it
    /// as displayed, then cleared, is accepted.
    #[test]
    fn a_blank_environment_variable_leaves_the_ocio_config_row_editable() {
        crate::i18n::set_current("en");
        let mut s = effectcraft_engine::Session { ocio_env: Some("   ".into()), ..Default::default() };
        let st = &mut std::sync::Arc::make_mut(&mut s.project).settings;
        st.ocio_config = Some("/studio/a.ocio".into());
        st.color_engine = effectcraft_engine::project::ColorEngine::Ocio;
        let (title, fields) = project_settings_form(&s);
        assert!(fields.iter().any(|f| f.key == "ocioConfig"), "the row is shown");
        let form = Form { title, command: "file.projectSettings".into(), base: json!({}), fields, preview: None, check: None, error: None };
        let mut p = form.params();
        assert_eq!(p["ocioConfig"], "/studio/a.ocio");
        s.execute("file.projectSettings", p).expect("the displayed form is accepted");
        // Opened again, as the dialog builds it from the settings now.
        let (title, fields) = project_settings_form(&s);
        p = Form { title, command: "file.projectSettings".into(), base: json!({}), fields, preview: None, check: None, error: None }.params();
        p["ocioConfig"] = json!("");
        s.execute("file.projectSettings", p).expect("clearing the displayed field is accepted");
        assert!(s.project.settings.ocio_config.is_none());
    }

    /// The Clear button is reached with Tab and pressed with Space, like the other buttons.
    #[test]
    fn a_clearable_path_clears_from_the_keyboard() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let ctx = egui::Context::default();
        crate::theme::install(&ctx, &app.tokens, crate::i18n::language(&app));
        app.dialog_state.form = Form {
            title: "Project Settings".into(),
            command: "file.projectSettings".into(),
            base: json!({}),
            fields: vec![Field::clearable_path("ocioConfig", "OCIO config", "/studio/config.ocio", &["ocio"])],
            preview: None,
            check: None,
            error: None,
        };
        app.dialog = Some(Dialog::Form);
        let key = |key: egui::Key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        let frame = |app: &mut EffectcraftApp, events: Vec<egui::Event>| {
            let raw = egui::RawInput { events, ..Default::default() };
            ctx.run_ui(raw, |ui| {
                app.auto.begin_frame();
                crate::panels::dialogs::show(app, ui.ctx());
            })
            .textures_delta
            .clear();
        };
        frame(&mut app, vec![]);
        // The path, Browse…, then Clear.
        for _ in 0..3 {
            frame(&mut app, vec![key(egui::Key::Tab)]);
        }
        assert_eq!(app.dialog_state.form.params()["ocioConfig"], "/studio/config.ocio", "nothing typed into the path");
        frame(&mut app, vec![key(egui::Key::Space)]);
        frame(&mut app, vec![]);
        assert_eq!(app.dialog_state.form.params()["ocioConfig"], "");
        assert!(app.dialog.is_some(), "Clear only empties the field; OK applies it");
    }

    #[test]
    fn form_params_build_arrays_and_choices() {
        let f = Form {
            title: "T".into(),
            command: "layer.setTransform".into(),
            base: json!({"prop": "position"}),
            fields: vec![
                Field::num("value[0]", "X", 10.0),
                Field::num("value[1]", "Y", 20.0),
                Field::choice("mode", "M", &[("A", json!("a")), ("B", json!("b"))], 1),
            ],
            preview: None,
            check: None,
            error: None,
        };
        assert_eq!(f.params(), json!({"prop": "position", "value": [10.0, 20.0], "mode": "b"}));
    }

    #[test]
    fn import_form_shows_errors_returned_in_a_successful_result() {
        let folder = std::env::temp_dir().join(format!("effectcraft-form-import-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("no-pdf.vectorcraft");
        std::fs::write(&path, br#"{"format":"vectorcraft","version":4,"document":{"artboards":[],"layers":[]}}"#).unwrap();
        for (import_as, background) in [("footage", false), ("composition", true), ("compositionLayerSizes", true)] {
            let mut app = EffectcraftApp::new(effectcraft_host::session());
            let ctx = egui::Context::default();
            crate::framework::install_headless(&ctx);
            crate::theme::install(&ctx, &app.tokens, crate::i18n::language(&app));
            app.dialog_state.form = Form {
                title: "Import".into(),
                command: "file.import".into(),
                base: json!({"paths": [path, path], "importAs": import_as, "background": background}),
                fields: vec![],
                preview: None,
                check: None,
                error: None,
            };
            app.dialog = Some(Dialog::Form);
            let raw = egui::RawInput {
                events: vec![egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }],
                ..Default::default()
            };
            let tokens = app.tokens;
            ctx.run_ui(raw, |ui| show_form(&mut app, ui.ctx(), &tokens)).textures_delta.clear();
            assert!(app.dialog.is_none());
            assert!(app.ui.status.contains("no-pdf.vectorcraft") && app.ui.status.contains("Create PDF-Compatible File"), "{import_as}: {}", app.ui.status);
            assert!(app.ui.status.ends_with("(and 1 more)"), "{}", app.ui.status);
            assert!(!app.ui.status.contains('\n'));
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// A numeric form (Layer ▸ Transform ▸ Position…) opens with its first number being edited
    /// and selected: typing replaces it, and one Enter confirms.
    #[test]
    fn a_numeric_form_opens_with_its_first_number_selected() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        crate::theme::install(&ctx, &app.tokens, crate::i18n::language(&app));
        app.dialog_state.form = Form {
            title: "Position".into(),
            command: "layer.setTransform".into(),
            base: json!({"prop": "position"}),
            fields: vec![Field::num("value[0]", "X", 960.0), Field::num("value[1]", "Y", 540.0)],
            preview: None,
            check: None,
            error: None,
        };
        app.dialog = Some(Dialog::Form);
        let frame = |app: &mut EffectcraftApp, events: Vec<egui::Event>| {
            let raw = egui::RawInput { events, ..Default::default() };
            ctx.run_ui(raw, |ui| {
                app.auto.begin_frame();
                crate::panels::dialogs::show(app, ui.ctx());
            })
            .textures_delta
            .clear();
        };
        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        frame(&mut app, vec![egui::Event::Text("42".into())]);
        assert_eq!(app.dialog_state.form.params()["value"], json!([42.0, 540.0]));
        frame(&mut app, vec![egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
        assert!(app.dialog.is_none(), "one Enter confirms");
    }

    /// A Mask Shape form with a mask to reshape, for the tests below.
    fn mask_shape_form(app: &mut EffectcraftApp, bounds: serde_json::Value) {
        app.session.execute("comp.new", json!({"name": "Comp", "width": 640, "height": 360, "frameRate": 24, "duration": 1})).unwrap();
        let layer = app.session.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
        let mask = app.session.execute("layer.addMask", json!({})).unwrap()["mask"].as_u64().unwrap();
        let comp = app.session.active_comp_id().unwrap().0;
        app.dialog_state.form = Form {
            title: "Mask Shape".into(),
            command: "layer.mask.shape".into(),
            base: json!({"comp": comp, "layer": layer, "mask": mask, "bounds": bounds}),
            fields: vec![],
            preview: None,
            check: Some(effectcraft_engine::commands::mask_shape_check),
            error: None,
        };
        app.dialog = Some(Dialog::Form);
    }

    /// The check passes, but the command refuses (here a command gate). The refusal reaches the
    /// status line, not only the dialog, which the next frame's check would clear.
    #[test]
    fn a_mask_shape_refused_after_its_check_says_why_on_the_status_line() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        mask_shape_form(&mut app, json!([0, 0, 40, 30]));
        app.session.command_gate =
            Some(std::sync::Arc::new(|_: &mut effectcraft_engine::Session, _: &str, _: &serde_json::Value| -> std::result::Result<(), String> {
                Err("gate refused it".into())
            }));
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        crate::theme::install(&ctx, &app.tokens, crate::i18n::language(&app));
        let enter = egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        let tokens = app.tokens;
        ctx.run_ui(egui::RawInput { events: vec![enter], ..Default::default() }, |ui| show_form(&mut app, ui.ctx(), &tokens)).textures_delta.clear();
        assert!(matches!(app.dialog, Some(Dialog::Form)), "the dialog stays open for a fix");
        assert!(app.ui.status.contains("gate refused it"), "the status line says why: {:?}", app.ui.status);
    }

    /// The validation message and OK's state come from the fields this frame shows, so an invalid
    /// box is reported on the frame it is drawn, not one frame later.
    #[test]
    fn a_mask_shape_form_reports_an_invalid_box_on_its_first_frame() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        mask_shape_form(&mut app, json!([50, 0, 40, 30]));
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        crate::theme::install(&ctx, &app.tokens, crate::i18n::language(&app));
        let tokens = app.tokens;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            app.auto.begin_frame();
            show_form(&mut app, ui.ctx(), &tokens);
        })
        .textures_delta
        .clear();
        assert!(app.auto.elements.iter().any(|e| e.id == "form.error"), "the first frame already shows the message");
    }

    /// Go to Time shows the time as the project displays it, so with Frames numbered from 1 the
    /// viewer's frame 00013 opens as 00013 and 00020 goes to the frame displayed 00020 (the
    /// engine's frame 19). The dialog used to show and take the engine's own frame number (#3373).
    #[test]
    fn go_to_time_uses_the_projects_frame_numbering() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.execute("comp.new", json!({"name": "Main", "width": 64, "height": 36, "frameRate": 24, "duration": 4})).unwrap();
        app.session.execute("file.projectSettings", json!({"timeDisplay": "frames", "frameStart": 1})).unwrap();
        app.session.execute("time.set", json!({"frame": 12})).unwrap();
        assert!(open_form(&mut app, "time.set", &json!({})));
        let f = &app.dialog_state.form;
        assert_eq!(f.command, "time.set");
        assert!(matches!(&f.fields[0].kind, FieldKind::Text(t) if t == "00013"), "{:?}", f.fields[0]);
        app.dialog_state.form.fields[0].kind = FieldKind::Text("00020".into());
        let (command, params) = (app.dialog_state.form.command.clone(), app.dialog_state.form.params());
        app.session.execute(&command, params).unwrap();
        let at = app.session.active_comp().unwrap().frame_rate.frame_at(app.session.time());
        assert_eq!(at, 19, "displayed 00020 with frames starting at 1");
    }

    /// In a comp that starts 1 s before 0, Go to Time at frame 12 opens on the negative time the
    /// viewer shows, and OK without editing it stays on frame 12 (it used to jump to frame 0).
    #[test]
    fn go_to_time_ok_keeps_a_negative_displayed_time() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.execute("comp.new", json!({"name": "Main", "width": 64, "height": 36, "frameRate": 24, "duration": 4, "startTime": -1})).unwrap();
        app.session.execute("time.set", json!({"frame": 12})).unwrap();
        assert!(open_form(&mut app, "time.set", &json!({})));
        let f = &app.dialog_state.form;
        assert!(matches!(&f.fields[0].kind, FieldKind::Text(t) if t == "-0:00:00:12"), "{:?}", f.fields[0]);
        let (command, params) = (f.command.clone(), f.params());
        app.session.execute(&command, params).unwrap();
        let at = app.session.active_comp().unwrap().frame_rate.frame_at(app.session.time());
        assert_eq!(at, 12, "OK on the unedited time stays put");
    }

    #[test]
    fn premiere_export_dialog() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        crate::theme::install(&ctx, &app.tokens, crate::i18n::language(&app));
        app.session.execute("comp.new", json!({"name": "Spot", "width": 64, "height": 36, "frameRate": 25, "duration": 1})).unwrap();
        app.session.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap();
        crate::menus::invoke(&mut app, &ctx, "file.exportTimeline", json!({})).unwrap();
        assert!(matches!(app.dialog, Some(Dialog::Form)));
        let f = &app.dialog_state.form;
        assert_eq!(f.command, "file.exportTimeline");
        assert!(matches!(&f.fields[0].kind, FieldKind::Note(t) if t.contains("Final Cut Pro XML (.xml)")));
        let dir = std::env::temp_dir().join(format!("effectcraft-ui-premiere-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Spot.xml").to_string_lossy().to_string();
        app.dialog_state.form.fields[1].kind = FieldKind::SavePath(path.clone());
        ctx.run_ui(Default::default(), |ui| {
            app.auto.begin_frame();
            crate::panels::dialogs::show(&mut app, ui.ctx());
        })
        .textures_delta
        .clear();
        let params = app.dialog_state.form.params();
        assert!(params.get("note").is_none());
        assert_eq!(params["format"], "xml");
        assert_eq!(params["background"], true, "the dialog exports in the background");
        assert!(app.session.execute("file.exportTimeline", params).unwrap()["job"].is_string());
        app.session.wait_jobs();
        let done = app.session.job_log.last().unwrap();
        assert_eq!((done.status.as_str(), &done.result["path"]), ("done", &json!(path)));
        assert!(std::fs::read_to_string(&path).unwrap().contains("<xmeml"));
    }

    /// An app whose project holds a selected HLG clip, tone mapped, with an enabled proxy of it.
    fn app_with_hlg_clip() -> (EffectcraftApp, effectcraft_engine::project::ItemId) {
        use effectcraft_engine::project::{ColorSpace, Footage, FootageKind, ItemKind, Proxy};
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let footage = Footage {
            path: "/m/clip.mov".into(),
            kind: FootageKind::Video,
            width: 4,
            height: 4,
            has_video: true,
            duration: effectcraft_engine::time::Tick::from_seconds_f64(1.0),
            color_profile: Some(ColorSpace::Rec2100Hlg),
            tone_map_hdr: true,
            ..Default::default()
        };
        let project = std::sync::Arc::make_mut(&mut app.session.project);
        let item = project.add_item("clip.mov", Default::default(), None, ItemKind::Footage(footage.clone()));
        project.item_mut(item).unwrap().proxy = Some(Box::new(Proxy { footage, enabled: true }));
        app.session.state.project_selection = vec![item];
        (app, item)
    }

    /// Interpret Footage parameters given explicitly apply without the dialog, through both
    /// commands, and keep the values given: the dialog would send its own fields' values for
    /// them (Tone Map HDR to SDR on for HLG footage that has it on, Preserve RGB off, the matte
    /// colour, Start Timecode). Naming only the footage opens the dialog.
    #[test]
    fn interpretation_menu_applies_explicit_parameters_without_a_dialog() {
        use effectcraft_engine::project::ItemKind;
        for command in ["file.interpretFootage", "file.interpretProxy"] {
            let (mut app, item) = app_with_hlg_clip();
            let ctx = egui::Context::default();
            for params in [
                json!({"toneMapHdr": false}),
                json!({"preserveRgb": true}),
                json!({"premulColor": [1.0, 0.0, 0.0]}),
                json!({"overrideStart": false}),
                json!({"startTimecode": 25}),
                json!({"guessAlpha": true}),
            ] {
                crate::menus::invoke(&mut app, &ctx, command, params.clone()).unwrap();
                assert!(app.dialog.is_none(), "{command}: {params}");
            }
            let it = app.session.project.item(item).unwrap();
            let footage = if command == "file.interpretProxy" {
                &it.proxy.as_ref().unwrap().footage
            } else {
                let ItemKind::Footage(footage) = &it.kind else { panic!("not footage") };
                footage
            };
            assert!(!footage.tone_map_hdr && footage.preserve_rgb, "{command}: {footage:?}");
            assert_eq!((footage.premul_color, footage.start_timecode), ([1.0, 0.0, 0.0], Some(25)), "{command}");
            // Naming only the footage opens the dialog, with either key.
            for params in [json!({"items": [item.0]}), json!({"item": item.0})] {
                app.dialog = None;
                crate::menus::invoke(&mut app, &ctx, command, params.clone()).unwrap();
                assert!(matches!(app.dialog, Some(Dialog::Form)), "{command}: {params}");
            }
        }
    }

    /// An Interpret Footage call that gives no setting either command knows opens the dialog, as
    /// one naming only the footage does, instead of running the command to change nothing.
    #[test]
    fn interpretation_menu_opens_the_dialog_for_settings_it_does_not_know() {
        for command in ["file.interpretFootage", "file.interpretProxy"] {
            let (mut app, item) = app_with_hlg_clip();
            let ctx = egui::Context::default();
            for params in [json!({"toneMapHDR": false}), json!({"item": item.0, "tonemap": false, "gamma": 2.4})] {
                app.dialog = None;
                crate::menus::invoke(&mut app, &ctx, command, params.clone()).unwrap();
                assert!(matches!(app.dialog, Some(Dialog::Form)), "{command}: {params}");
            }
        }
    }

    #[test]
    fn interpretation_menu_applies_explicit_cineon_parameters_without_a_dialog() {
        use effectcraft_engine::project::{Footage, FootageKind, ItemKind, Proxy};
        for command in ["file.interpretFootage", "file.interpretProxy"] {
            let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
            let footage = Footage { path: "/m/scan.dpx".into(), kind: FootageKind::Still, width: 4, height: 4, has_video: true, ..Default::default() };
            let project = std::sync::Arc::make_mut(&mut app.session.project);
            let item = project.add_item("scan.dpx", Default::default(), None, ItemKind::Footage(footage.clone()));
            project.item_mut(item).unwrap().proxy = Some(Box::new(Proxy { footage, enabled: true }));
            app.session.state.project_selection = vec![item];
            let ctx = egui::Context::default();
            for params in [
                json!({"logConversion": true}),
                json!({"cineonUnits": "10bit"}),
                json!({"pointUnits": "10bit"}),
                json!({"convertedBlack": 10.0}),
                json!({"convertedWhite": 900.0}),
                json!({"tenBitBlack": 90.0}),
                json!({"tenBitWhite": 690.0}),
                json!({"currentGamma": 2.2}),
                json!({"highlightRolloff": 30.0}),
            ] {
                crate::menus::invoke(&mut app, &ctx, command, params.clone()).unwrap();
                assert!(app.dialog.is_none(), "{command}: {params}");
            }
            let item = app.session.project.item(item).unwrap();
            let footage = if command == "file.interpretProxy" {
                &item.proxy.as_ref().unwrap().footage
            } else {
                let ItemKind::Footage(footage) = &item.kind else { panic!("not footage") };
                footage
            };
            assert!(footage.cineon.log_conversion);
            assert_eq!(footage.cineon.gamma, 2.2);
            assert_eq!(footage.cineon.converted_white, 900.0);
        }
    }

    /// Footage items A, B and C with different interpretations (with `proxy`, each also has a
    /// proxy interpreted differently again), A selected: (app, [A, B, C]).
    fn three_clips(proxy: bool) -> (EffectcraftApp, [effectcraft_engine::project::ItemId; 3]) {
        use effectcraft_engine::project::{AlphaMode, ColorSpace, Footage, FootageKind, ItemKind, Proxy};
        use effectcraft_engine::time::{FrameRate, Tick};
        let clip = |fps: f64, loop_count: u32, alpha: AlphaMode, color_profile: Option<ColorSpace>, invert_alpha: bool| Footage {
            path: format!("/m/clip{fps}.mov"),
            kind: FootageKind::Video,
            width: 4,
            height: 4,
            has_video: true,
            duration: Tick::from_seconds_f64(1.0),
            frame_rate: FrameRate::from_f64(fps),
            native_rate: Some(FrameRate::from_f64(fps)),
            loop_count,
            alpha,
            color_profile,
            invert_alpha,
            ..Default::default()
        };
        let looks = [
            (24.0, 1, AlphaMode::Straight, None, false),
            (30.0, 3, AlphaMode::Premultiplied, Some(ColorSpace::Rec709), true),
            (50.0, 2, AlphaMode::Ignore, Some(ColorSpace::DisplayP3), false),
        ];
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let project = std::sync::Arc::make_mut(&mut app.session.project);
        let ids = looks.map(|(fps, loops, alpha, profile, invert)| {
            if !proxy {
                return project.add_item("clip.mov", Default::default(), None, ItemKind::Footage(clip(fps, loops, alpha, profile, invert)));
            }
            let main = clip(fps + 1.0, 5, AlphaMode::Straight, Some(ColorSpace::Rec2020), false);
            let id = project.add_item("clip.mov", Default::default(), None, ItemKind::Footage(main));
            let footage = clip(fps, loops, alpha, profile, invert);
            if let Some(it) = project.item_mut(id) {
                it.proxy = Some(Box::new(Proxy { footage, enabled: true }));
            }
            id
        });
        app.session.state.project_selection = vec![ids[0]];
        (app, ids)
    }

    /// Interpret Footage opened on named footage (`item`, or the first of `items`) through
    /// `ui.menu.invoke` shows that footage's settings, not the selected footage's, so OK without
    /// edits leaves it as it was (and gives the other named items its settings); with neither, it
    /// shows the selection. Interpret Footage ▸ Proxy does the same with the items' proxies.
    #[test]
    fn interpret_footage_opens_on_the_named_footage() {
        for command in ["file.interpretFootage", "file.interpretProxy"] {
            let proxy = command == "file.interpretProxy";
            let (mut app, [a, b, c]) = three_clips(proxy);
            let ctx = egui::Context::default();
            let shown = |app: &EffectcraftApp| {
                let p = app.dialog_state.form.params();
                (p["frameRate"].clone(), p["loop"].clone(), p["alpha"].clone(), p["colorProfile"].clone(), p["invertAlpha"].clone())
            };
            let b_shows = (json!(30.0), json!(3.0), json!("premultiplied"), json!("rec709"), json!(true));
            let (a_was, b_was) = (app.session.project.item(a).cloned(), app.session.project.item(b).cloned());
            for params in [json!({"item": b.0}), json!({"items": [b.0, c.0]})] {
                app.dialog = None;
                crate::menus::invoke(&mut app, &ctx, command, params.clone()).unwrap();
                assert!(matches!(app.dialog, Some(Dialog::Form)), "{command}: {params}");
                assert_eq!(app.dialog_state.form.command, command);
                assert_eq!(shown(&app), b_shows, "{command}: {params}");
                // OK.
                let form = app.dialog_state.form.clone();
                app.session.execute(&form.command, form.params()).unwrap();
                assert_eq!(app.session.project.item(b).cloned(), b_was, "{command}: {params} leaves B as it was");
                assert_eq!(app.session.project.item(a).cloned(), a_was, "{command}: {params} leaves the selected A alone");
            }
            // C took B's settings.
            app.dialog = None;
            crate::menus::invoke(&mut app, &ctx, command, json!({"item": c.0})).unwrap();
            assert_eq!(shown(&app), b_shows, "{command}: C");
            // Neither: the selection.
            app.dialog = None;
            crate::menus::invoke(&mut app, &ctx, command, json!({})).unwrap();
            assert!(matches!(app.dialog, Some(Dialog::Form)), "{command}");
            assert_eq!(shown(&app), (json!(24.0), json!(1.0), json!("straight"), json!("auto"), json!(false)), "{command}: {{}}");
        }
    }

    /// Interpret Footage named at an item it can't change (missing, not footage, or for Proxy
    /// without a proxy) doesn't open on the selected footage: as with nothing selected, the
    /// command runs with the parameters given, and nothing changes. Main skips what isn't
    /// footage and succeeds; Proxy reports that nothing named has a proxy.
    #[test]
    fn interpret_footage_named_at_no_footage_opens_no_dialog() {
        for command in ["file.interpretFootage", "file.interpretProxy"] {
            let proxy = command == "file.interpretProxy";
            let (mut app, [a, ..]) = three_clips(true);
            let ctx = egui::Context::default();
            app.session.execute("comp.new", json!({"name": "Comp", "width": 4, "height": 4, "frameRate": 24, "duration": 1})).unwrap();
            let comp = app.session.active_comp_id().unwrap();
            app.session.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap();
            let solid = app.session.project.items.values().find(|i| matches!(i.kind, effectcraft_engine::project::ItemKind::Solid(_))).unwrap().id;
            // Footage without a proxy.
            let kind = app.session.project.item(a).unwrap().kind.clone();
            let plain = std::sync::Arc::make_mut(&mut app.session.project).add_item("plain.mov", Default::default(), None, kind);
            app.session.state.project_selection = vec![a];
            let mut invalid = vec![json!({"item": 999}), json!({"items": [999]}), json!({"item": comp.0}), json!({"item": solid.0})];
            if proxy {
                invalid.push(json!({"item": plain.0}));
            }
            let before = app.session.project.clone();
            for params in invalid {
                let r = crate::menus::invoke(&mut app, &ctx, command, params.clone());
                assert!(app.dialog.is_none(), "{command}: {params}");
                if proxy {
                    let e = r.unwrap_err();
                    assert!(e.contains("no proxy"), "{command}: {params}: {e}");
                    assert_eq!(app.ui.status, e, "the status line says why");
                } else {
                    assert_eq!(r, Ok(json!({"items": []})), "{command}: {params}");
                }
            }
            assert_eq!(*app.session.project, *before);
        }
    }

    /// Interpret Footage on an image sequence with a gap says the previous frame is held there
    /// (what the media pool shows), not colour bars.
    #[test]
    fn interpret_footage_says_a_sequence_gap_holds_the_previous_frame() {
        use effectcraft_engine::project::{Footage, FootageKind, ItemKind};
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let sequence: Vec<String> = ["/m/a_001.png", "/m/a_002.png", "/m/a_005.png"].map(String::from).to_vec();
        let footage = Footage { path: sequence[0].clone(), kind: FootageKind::Sequence, sequence, width: 4, height: 4, has_video: true, ..Default::default() };
        let project = std::sync::Arc::make_mut(&mut app.session.project);
        let item = project.add_item("a_[001-005].png", Default::default(), None, ItemKind::Footage(footage));
        app.session.state.project_selection = vec![item];
        assert!(open_form(&mut app, "file.interpretFootage", &json!({})));
        let note = app.dialog_state.form.fields.iter().find(|f| f.key == "sequenceInfo").map(|f| f.kind.clone());
        let Some(FieldKind::Note(text)) = note else { panic!("no sequence note: {note:?}") };
        assert!(text.contains("2 missing frames (3–4)") && text.contains("the previous frame is held"), "{text}");
        assert!(!text.contains("color bars"), "{text}");
    }

    /// Interpret Footage names a movie's Dolby Vision configuration, read-only (no parameter of the
    /// command carries it), above the profile its base layer is read with and, for an HLG one,
    /// Tone Map HDR to SDR; footage without a configuration has no such line.
    #[test]
    fn interpret_footage_names_the_dolby_vision_configuration() {
        use effectcraft_engine::project::dolby_vision::{DolbyVisionSummary, captioned};
        use effectcraft_engine::project::{ColorSpace, Footage, FootageKind, ItemKind};
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let movie = |dolby_vision| {
            ItemKind::Footage(Footage {
                path: "/m/clip.mov".into(),
                kind: FootageKind::Video,
                width: 4,
                height: 4,
                has_video: true,
                color_profile: Some(ColorSpace::Rec2100Hlg),
                tone_map_hdr: true,
                dolby_vision,
                ..Default::default()
            })
        };
        let iphone = DolbyVisionSummary::from_record(&[1, 0, 0x10, 0x25, 0x40]);
        let project = std::sync::Arc::make_mut(&mut app.session.project);
        let with = project.add_item("iphone.mov", Default::default(), None, movie(iphone));
        let plain = project.add_item("plain.mov", Default::default(), None, movie(None));
        let note = |app: &mut EffectcraftApp, item| {
            app.session.state.project_selection = vec![item];
            assert!(open_form(app, "file.interpretFootage", &json!({})));
            assert!(app.dialog_state.form.params().get("dolbyVision").is_none(), "{}", app.dialog_state.form.params());
            app.dialog_state.form.fields.iter().find(|f| f.key == "dolbyVision").map(|f| f.kind.clone())
        };
        let Some(FieldKind::Note(text)) = note(&mut app, with) else { panic!("no Dolby Vision note") };
        let named = captioned(&iphone.expect("an 8.4 record"), String::from);
        assert!(text.starts_with(&format!("{named}: ")), "{text}");
        let form = &app.dialog_state.form;
        let keys: Vec<_> = form.fields.iter().filter(|f| form.shows(f)).map(|f| f.key.as_str()).collect();
        assert!(keys.windows(3).any(|k| k == ["dolbyVision", "colorProfile", "toneMapHdr"]), "{keys:?}");
        assert!(note(&mut app, plain).is_none());
    }

    /// Interpret Footage ▸ Color shows Tone Map HDR to SDR for Rec. 2100 HLG footage only, with
    /// an automation id, and OK sets it through `file.interpretFootage`.
    #[test]
    fn interpret_footage_shows_tone_map_hdr_for_hlg() {
        use effectcraft_engine::project::{ColorSpace, Footage, FootageKind, ItemKind};
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let ctx = egui::Context::default();
        crate::theme::install(&ctx, &app.tokens, crate::i18n::language(&app));
        let clip = |profile: Option<ColorSpace>| {
            ItemKind::Footage(Footage {
                path: "/m/clip.mov".into(),
                kind: FootageKind::Video,
                width: 4,
                height: 4,
                has_video: true,
                color_profile: profile,
                tone_map_hdr: profile == Some(ColorSpace::Rec2100Hlg),
                ..Default::default()
            })
        };
        let project = std::sync::Arc::make_mut(&mut app.session.project);
        let hlg = project.add_item("hlg.mov", Default::default(), None, clip(Some(ColorSpace::Rec2100Hlg)));
        let pq = project.add_item("pq.mov", Default::default(), None, clip(Some(ColorSpace::Rec2100Pq)));
        let keys = |app: &EffectcraftApp| {
            let f = &app.dialog_state.form;
            f.fields.iter().filter(|fl| f.shows(fl)).map(|f| f.key.clone()).collect::<Vec<_>>()
        };
        app.session.state.project_selection = vec![pq];
        assert!(open_form(&mut app, "file.interpretFootage", &json!({})));
        assert!(!keys(&app).iter().any(|k| k == "toneMapHdr"), "the checkbox shows for a profile that is not Rec. 2100 HLG: {:?}", keys(&app));
        app.session.state.project_selection = vec![hlg];
        assert!(open_form(&mut app, "file.interpretFootage", &json!({})));
        let k = keys(&app);
        let at = k.iter().position(|k| k == "toneMapHdr").unwrap_or_else(|| panic!("no toneMapHdr: {k:?}"));
        assert_eq!(k[at - 1], "colorProfile", "{k:?}");
        assert!(matches!(app.dialog_state.form.fields[at].kind, FieldKind::Bool(true)));
        ctx.run_ui(Default::default(), |ui| {
            app.auto.begin_frame();
            crate::panels::dialogs::show(&mut app, ui.ctx());
        })
        .textures_delta
        .clear();
        assert!(app.auto.find("form.field.toneMapHdr").is_some());
        // Unticked, OK turns it off.
        app.dialog_state.form.fields[at].kind = FieldKind::Bool(false);
        let params = app.dialog_state.form.params();
        assert_eq!(params["toneMapHdr"], false, "{params}");
        app.session.execute("file.interpretFootage", params).unwrap();
        let Some(ItemKind::Footage(f)) = app.session.project.item(hlg).map(|i| &i.kind) else { panic!("not footage") };
        assert!(!f.tone_map_hdr && f.color_profile == Some(ColorSpace::Rec2100Hlg));
        // Opened again, the box shows it off.
        assert!(open_form(&mut app, "file.interpretFootage", &json!({})));
        assert!(matches!(app.dialog_state.form.fields[at].kind, FieldKind::Bool(false)), "{:?}", keys(&app));
    }

    /// Tone Map HDR to SDR follows the profile selected in the dialog, not the saved one: it
    /// shows exactly while Assign Profile is Rec. 2100 HLG, in its place right after it, and
    /// keeps its value while the selection moves away and comes back. While it does not show,
    /// OK sends nothing, so the footage keeps what it stored; a newly assigned HLG profile
    /// starts the box on, as an HLG import does.
    #[test]
    fn interpret_footage_tone_map_follows_the_assigned_profile() {
        use effectcraft_engine::project::{ColorSpace, Footage, FootageKind, ItemKind};
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let ctx = egui::Context::default();
        crate::theme::install(&ctx, &app.tokens, crate::i18n::language(&app));
        let clip = std::sync::Arc::make_mut(&mut app.session.project).add_item(
            "rec709.mov",
            Default::default(),
            None,
            ItemKind::Footage(Footage {
                path: "/m/rec709.mov".into(),
                kind: FootageKind::Video,
                width: 4,
                height: 4,
                has_video: true,
                color_profile: Some(ColorSpace::Rec709),
                ..Default::default()
            }),
        );
        app.session.state.project_selection = vec![clip];
        assert!(open_form(&mut app, "file.interpretFootage", &json!({})));
        let show = |app: &mut EffectcraftApp| {
            ctx.run_ui(Default::default(), |ui| {
                app.auto.begin_frame();
                crate::panels::dialogs::show(app, ui.ctx());
            })
            .textures_delta
            .clear();
        };
        let pick = |app: &mut EffectcraftApp, profile: &str| {
            let f = app.dialog_state.form.fields.iter_mut().find(|f| f.key == "colorProfile").expect("no Assign Profile");
            let FieldKind::Choice { options, sel } = &mut f.kind else { panic!("Assign Profile is not a choice") };
            *sel = options.iter().position(|(_, v)| v == profile).unwrap();
        };
        // Only the last drawn frame counts: `Registry::find` also answers from the previous one.
        let tone_shown = |app: &EffectcraftApp| app.auto.elements.iter().any(|e| e.id == "form.field.toneMapHdr");
        let tone_field = |app: &EffectcraftApp| app.dialog_state.form.fields.iter().find(|f| f.key == "toneMapHdr").map(|f| f.kind.clone());

        // Assign Profile is Rec. 709: no checkbox, and OK sends no toneMapHdr — even though a
        // newly assigned HLG profile would default the box on, that value must not leak out.
        show(&mut app);
        assert!(!tone_shown(&app), "the checkbox shows for a profile that is not Rec. 2100 HLG");
        assert!(app.dialog_state.form.params().get("toneMapHdr").is_none(), "{:?}", app.dialog_state.form.params());
        let params = app.dialog_state.form.params();
        app.session.execute("file.interpretFootage", params).unwrap();
        let Some(ItemKind::Footage(f)) = app.session.project.item(clip).map(|i| &i.kind) else { panic!("not footage") };
        assert!(!f.tone_map_hdr && f.color_profile == Some(ColorSpace::Rec709));

        // Picking Rec. 2100 HLG in the dialog makes the checkbox appear on, right after
        // Assign Profile: a newly assigned HLG profile tone maps, as its import would.
        pick(&mut app, "rec2100hlg");
        show(&mut app);
        assert!(tone_shown(&app), "assigning Rec. 2100 HLG shows no Tone Map checkbox");
        assert!(matches!(tone_field(&app), Some(FieldKind::Bool(true))), "a newly assigned HLG profile must start tone mapped");
        // The checkbox is in its place after Assign Profile: it comes next in the drawn order
        // the automation registry records (and the keyboard walks).
        let drawn: Vec<&str> = app.auto.elements.iter().map(|e| e.id.as_str()).collect();
        let prof = drawn.iter().position(|id| *id == "form.field.colorProfile").unwrap();
        assert_eq!(drawn.get(prof + 1).copied(), Some("form.field.toneMapHdr"), "the checkbox is not right after Assign Profile: {drawn:?}");
        // A screen reader gets the label as the checkbox's name.
        ctx.enable_accesskit();
        let out = ctx.run_ui(Default::default(), |ui| {
            app.auto.begin_frame();
            crate::panels::dialogs::show(&mut app, ui.ctx());
        });
        let tree = out.platform_output.accesskit_update.expect("a frame drawn with the accessibility tree on");
        let want = crate::i18n::tr("Tone Map HDR to SDR");
        let names: Vec<&str> =
            tree.nodes.iter().filter(|(_, n)| n.role() == egui::accesskit::Role::CheckBox).map(|(_, n)| n.label().unwrap_or_default()).collect();
        assert!(names.contains(&want), "the form checkbox is not named by its label: {names:?}");

        // Moving the selection away hides it and back restores the value edited in the dialog.
        let at = app.dialog_state.form.fields.iter().position(|f| f.key == "toneMapHdr").unwrap();
        app.dialog_state.form.fields[at].kind = FieldKind::Bool(false);
        pick(&mut app, "rec709");
        show(&mut app);
        assert!(!tone_shown(&app), "the checkbox stayed while the profile moved away");
        assert!(app.dialog_state.form.params().get("toneMapHdr").is_none(), "{:?}", app.dialog_state.form.params());
        pick(&mut app, "rec2100hlg");
        show(&mut app);
        assert!(tone_shown(&app), "the checkbox did not come back with the profile");
        assert!(matches!(tone_field(&app), Some(FieldKind::Bool(false))), "the checkbox lost its value while hidden");
        assert_eq!(app.dialog_state.form.params()["toneMapHdr"], false);

        // OK applies both values, as `file.interpretFootage` does with both.
        let params = app.dialog_state.form.params();
        assert_eq!(params["colorProfile"], "rec2100hlg", "{params}");
        app.session.execute("file.interpretFootage", params).unwrap();
        let Some(ItemKind::Footage(f)) = app.session.project.item(clip).map(|i| &i.kind) else { panic!("not footage") };
        assert!(!f.tone_map_hdr && f.color_profile == Some(ColorSpace::Rec2100Hlg));
    }

    /// Interpret Footage shows Cineon Settings for DPX footage only. The converted points show in
    /// the footage's Units, and choosing other Units reads the shown values in the old ones.
    #[test]
    fn interpret_footage_shows_cineon_settings_for_dpx() {
        use effectcraft_engine::project::{CineonUnits, Footage, FootageKind, ItemKind};
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let still =
            |path: &str| ItemKind::Footage(Footage { path: path.into(), kind: FootageKind::Still, width: 4, height: 4, has_video: true, ..Default::default() });
        let project = std::sync::Arc::make_mut(&mut app.session.project);
        let dpx = project.add_item("scan.dpx", Default::default(), None, still("/m/scan.dpx"));
        let png = project.add_item("still.png", Default::default(), None, still("/m/still.png"));
        let keys = |app: &EffectcraftApp| app.dialog_state.form.fields.iter().map(|f| f.key.clone()).collect::<Vec<_>>();
        app.session.state.project_selection = vec![png];
        assert!(open_form(&mut app, "file.interpretFootage", &json!({})));
        assert!(!keys(&app).iter().any(|k| k == "logConversion"), "{:?}", keys(&app));
        app.session.state.project_selection = vec![dpx];
        assert!(open_form(&mut app, "file.interpretFootage", &json!({})));
        for k in ["logConversion", "convertedBlack", "convertedWhite", "tenBitBlack", "tenBitWhite", "currentGamma", "highlightRolloff", "cineonUnits"] {
            assert!(keys(&app).iter().any(|x| x == k), "{k}: {:?}", keys(&app));
        }
        // Units ▸ 8-bit with Converted White Point still showing 1023 (10-bit).
        let form = &mut app.dialog_state.form;
        for f in form.fields.iter_mut() {
            match (f.key.as_str(), &mut f.kind) {
                ("cineonUnits", FieldKind::Choice { sel, .. }) => *sel = 1,
                ("logConversion", FieldKind::Bool(b)) => *b = true,
                _ => {}
            }
        }
        let params = form.params();
        assert_eq!((params["pointUnits"].as_str(), params["cineonUnits"].as_str()), (Some("10bit"), Some("8bit")), "{params}");
        app.session.execute("file.interpretFootage", params).unwrap();
        let Some(ItemKind::Footage(f)) = app.session.project.item(dpx).map(|i| &i.kind) else { panic!("not footage") };
        assert!(f.cineon.log_conversion && f.cineon.units == CineonUnits::EightBit, "{:?}", f.cineon);
        assert!((f.cineon.converted_white - 1023.0).abs() < 1e-3, "{:?}", f.cineon);
        // Opened again, the point shows in 8-bit units.
        assert!(open_form(&mut app, "file.interpretFootage", &json!({})));
        let white = app.dialog_state.form.fields.iter().find(|f| f.key == "convertedWhite").map(|f| f.kind.clone());
        assert!(matches!(white, Some(FieldKind::Number { value, .. }) if (value - 255.0).abs() < 1e-6), "{white:?}");
    }
}
