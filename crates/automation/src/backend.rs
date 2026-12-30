//! Where tools run: an in-process session, or the desktop app over its control channel.

use effectcraft_engine::Session;
use effectcraft_engine::time::Tick;
use serde_json::{Value, json};

use crate::confine::{ConfinedFootage, ConfinedServices, Confinement, Lookup};
use crate::{BridgeClient, Error, Result, base64, encode_png, fit, recompress_png};

pub struct Backend {
    target: Target,
    /// File access confined to folders (`--automation-read-root` / `--automation-write-root`).
    confinement: Option<Confinement>,
    /// What a tool that needs the window answers here.
    no_window: &'static str,
}

enum Target {
    /// An in-process session (no window): engine commands, inspection and rendering.
    Headless(Box<Session>),
    /// A running desktop app reached over its control channel: everything, plus the live UI.
    Bridge(BridgeClient),
    /// Plain `effectcraft-cli mcp`: the open window while agents may use it, otherwise a headless
    /// session, looked up before every call ([`crate::agents::live`]).
    Live(Box<crate::agents::Live>),
}

/// A render an agent or the CLI starts fails for an item whose footage is missing or unreadable
/// (outside the read roots) unless the caller gives `allowMissing` (#4365): the file would
/// otherwise be written without that footage and look like a good render. The engine's own default
/// stays "render anyway" for the window and for scripts, so this sets it for `renderQueue.render`,
/// also as a step of `engine.batch`. A step whose params are a `$N` reference is refused: the
/// result it stands for is only known once the batch runs, too late to set the default.
fn refuse_missing_footage(id: &str, params: &mut Value) -> Result<()> {
    const GIVE_AN_OBJECT: &str =
        "renderQueue.render takes its params as an object here, not a reference: write them out, with allowMissing if the render may leave footage out";
    fn default_off(params: &mut Value) -> Result<()> {
        let Some(o) = params.as_object_mut() else { return Err(Error::BadArgs(GIVE_AN_OBJECT.into())) };
        // `null` is an unset value, not an answer.
        match o.get_mut("allowMissing") {
            None => {
                o.insert("allowMissing".into(), json!(false));
            }
            Some(v) if v.is_null() => *v = json!(false),
            Some(_) => {}
        }
        Ok(())
    }
    match id {
        "renderQueue.render" => default_off(params)?,
        "engine.batch" => {
            for step in params.get_mut("steps").and_then(Value::as_array_mut).into_iter().flatten() {
                if step.get("command").or_else(|| step.get("id")).and_then(Value::as_str) != Some("renderQueue.render") {
                    continue;
                }
                match step.get_mut("params") {
                    Some(p) if p.is_null() => *p = json!({"allowMissing": false}),
                    Some(p) => default_off(p)?,
                    None => {
                        if let Some(o) = step.as_object_mut() {
                            o.insert("params".into(), json!({"allowMissing": false}));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// A rendered comp frame.
pub struct Frame {
    pub png: Vec<u8>,
    pub comp: Value,
    pub time: f64,
    pub width: u32,
    pub height: u32,
}

/// A rendered comp frame as straight RGBA8 pixels, for callers that compose frames.
pub struct Pixels {
    pub image: image::RgbaImage,
    pub comp: Value,
    pub time: f64,
}

impl Backend {
    pub fn headless(session: Session) -> Self {
        Backend { target: Target::Headless(Box::new(session)), confinement: None, no_window: NEED_BRIDGE }
    }

    /// Bridge to the app's control channel at `addr` (`9877` or `127.0.0.1:9877`), signed in as
    /// `sign_in` says (the CLI: the port's control token).
    pub fn bridge(addr: &str, sign_in: crate::SignIn) -> Result<Self> {
        Ok(Self::window(BridgeClient::new(addr, sign_in)?))
    }

    /// The desktop app reached through `client`.
    pub fn window(client: BridgeClient) -> Self {
        Backend { target: Target::Bridge(client), confinement: None, no_window: NEED_BRIDGE }
    }

    /// The open window or a headless session, looked up before every call.
    pub(crate) fn live(live: crate::agents::Live) -> Self {
        Backend { target: Target::Live(Box::new(live)), confinement: None, no_window: NEED_BRIDGE }
    }

    /// A headless session of plain `mcp`: a tool that needs the window says there is none.
    pub(crate) fn set_no_window(&mut self) {
        self.no_window = NO_WINDOW;
    }

    /// Where a live backend sends this call: the window's client or the headless session. `None`
    /// for the other backends, which run calls themselves.
    fn routed(&self) -> Result<Option<std::sync::Arc<std::sync::Mutex<Backend>>>> {
        let Target::Live(live) = &self.target else { return Ok(None) };
        Ok(Some(match live.resolve().map_err(crate::agents::route_error)? {
            craft_control::agents::Route::Window(w) => w,
            craft_control::agents::Route::Headless(h) => h,
        }))
    }

    /// Whether this is plain `mcp`'s live backend.
    pub fn is_live(&self) -> bool {
        matches!(self.target, Target::Live(_))
    }

    /// The folders this session's file commands may use (the `agent_folders` tool): the window
    /// answers from the folders it opened for agents.
    pub fn agent_folders(&mut self) -> Result<Value> {
        if let Some(inner) = self.routed()? {
            return lock(&inner).agent_folders();
        }
        match (&mut self.target, &self.confinement) {
            // The command's folders bind the window too: name only what both allow.
            (Target::Bridge(b), Some(c)) => Ok(narrow_folders(b.call(crate::agents::FOLDERS_METHOD, json!({}))?, c)),
            (Target::Bridge(b), None) => b.call(crate::agents::FOLDERS_METHOD, json!({})),
            _ => Ok(crate::agents::folders_answer(self.confinement.as_ref())),
        }
    }

    /// Where a tool's calls all go: plain `mcp`'s live backend picks the window or the headless
    /// session once per tool, so a tool's later calls can't land in another session than its
    /// first (a window that closed in between). `None`: this backend runs them itself.
    pub(crate) fn route(&self) -> Result<Option<std::sync::Arc<std::sync::Mutex<Backend>>>> {
        self.routed()
    }

    /// Runs `f` on the in-process session calls run in: this backend's own, or the headless
    /// session plain `mcp` routes to. `None` when calls go to a window.
    pub fn with_session<R>(&mut self, f: impl FnOnce(&mut Session) -> R) -> Option<R> {
        if let Ok(Some(inner)) = self.routed() {
            return lock(&inner).with_session(f);
        }
        self.session().map(f)
    }

    /// Confine the files the commands run here may read and write ([`Confinement`]). In-process,
    /// the session's own footage and file reads are confined too, so a project from a read root
    /// can't show footage from outside it. Bridged, the app's folder listing isn't confined, so
    /// [`Self::exec`] checks what a command would take from a folder before forwarding it. That
    /// check is a snapshot: the app lists the folder again when it runs the command.
    pub fn confine(&mut self, confinement: Confinement) {
        if let Target::Headless(s) = &mut self.target {
            // Effects read the LUTs and OCIO files their parameters name when they render, not
            // when the command runs: the same roots decide which of them may be opened.
            let gate = std::sync::Arc::new(ConfinedServices::new(s.services.clone(), confinement.clone()));
            s.footage = std::sync::Arc::new(ConfinedFootage::new(s.footage.clone(), confinement.clone()));
            s.services = gate.clone();
            // Open through the pinned directory where the grant has one, as picture recovery does,
            // and by the resolved path under a grant that could not be pinned (a root that is a
            // file). Never reopen the parameter path after the grant has been checked.
            effectcraft_engine::effects::set_read_gate(Some(std::sync::Arc::new(move |path: &str| {
                #[cfg(any(unix, windows))]
                {
                    gate.open_effect_file(path)
                }
                #[cfg(not(any(unix, windows)))]
                {
                    let _ = path;
                    Err(std::io::ErrorKind::Unsupported.into())
                }
            })));
        }
        self.confinement = Some(confinement);
    }

    pub fn confinement(&self) -> Option<&Confinement> {
        self.confinement.as_ref()
    }

    /// Whether the window's tools may work here: a bridge, or the live backend, which may reach
    /// the open window.
    pub fn is_bridge(&self) -> bool {
        matches!(self.target, Target::Bridge(_) | Target::Live(_))
    }

    pub fn session(&mut self) -> Option<&mut Session> {
        match &mut self.target {
            Target::Headless(s) => Some(s),
            Target::Bridge(_) | Target::Live(_) => None,
        }
    }

    /// Run an engine command by id (checked against the [`Confinement`], if any).
    pub fn exec(&mut self, id: &str, params: Value) -> Result<Value> {
        if let Some(inner) = self.routed()? {
            return lock(&inner).exec(id, params);
        }
        let mut params = if params.is_null() { json!({}) } else { params };
        if let Some(c) = self.confinement.clone() {
            let lookups = c.check_command_for_target(id, &params, matches!(self.target, Target::Bridge(_)))?;
            if self.is_bridge() {
                c.check_discovered(id, &params, &mut |query, p| self.run(query, p))?;
            }
            for lookup in lookups {
                let found = match &lookup {
                    Lookup::ProjectFile | Lookup::ProjectRead | Lookup::QueueDefault => self.run("project.summary", json!({}))?,
                    Lookup::RenderOutputs => self.run("renderQueue.list", json!({}))?,
                    // Checked from the template file itself: the app's reply is its own manifest.
                    Lookup::TemplateMedia(_) => Value::Null,
                };
                c.check_lookup(&lookup, &found)?;
            }
        }
        refuse_missing_footage(id, &mut params)?;
        self.run(id, params)
    }

    fn run(&mut self, id: &str, params: Value) -> Result<Value> {
        match &mut self.target {
            Target::Headless(s) => {
                let r = s.execute_checked(id, params);
                s.drain_events();
                Ok(r?)
            }
            Target::Bridge(b) => b.call("engine.execute", json!({"command": id, "params": params})),
            Target::Live(_) => Err(Error::Other(UNROUTED.into())),
        }
    }

    /// Query whether the current project protects `path`. This is an advisory snapshot, not a
    /// reservation: use [`Self::render_to_file`] to validate and write in the owning session.
    /// Relative paths are resolved against this process's folder, because the app has its own.
    pub fn check_output(&mut self, path: &str) -> Result<()> {
        let absolute = std::path::absolute(path).map_err(|e| Error::BadArgs(format!("cannot resolve {path}: {e}")))?;
        let found = self.exec("file.checkOutput", json!({"path": absolute.to_string_lossy()}))?;
        match found.get("blocked").and_then(Value::as_bool) {
            Some(false) => Ok(()),
            _ => Err(Error::BadArgs(found.get("reason").and_then(Value::as_str).unwrap_or("this file is one the project reads").to_string())),
        }
    }

    /// Call a raw control-channel method (bridge only).
    pub fn control(&mut self, method: &str, params: Value) -> Result<Value> {
        if let Some(inner) = self.routed()? {
            return lock(&inner).control(method, params);
        }
        match &mut self.target {
            Target::Bridge(b) => b.call(method, if params.is_null() { json!({}) } else { params }),
            Target::Headless(_) | Target::Live(_) => Err(Error::BadArgs(self.no_window.into())),
        }
    }

    /// Render a comp frame (comp time `time` seconds, default the CTI) as PNG, longest side at most
    /// `max_side` (0 = full size).
    pub fn render(&mut self, comp: Option<&Value>, time: Option<f64>, max_side: u32) -> Result<Frame> {
        self.render_with(comp, time, max_side, false)
    }

    /// [`Backend::render`]; `transparent` keeps the frame's alpha instead of compositing it over
    /// the comp's background colour.
    pub fn render_with(&mut self, comp: Option<&Value>, time: Option<f64>, max_side: u32, transparent: bool) -> Result<Frame> {
        self.render_output(comp, time, max_side, transparent, None)
    }

    /// Render and save in the owning session. In bridge mode, checking and writing are one
    /// desktop operation, so another command cannot make the destination protected in between.
    pub fn render_to_file(&mut self, comp: Option<&Value>, time: Option<f64>, max_side: u32, transparent: bool, path: &str) -> Result<Frame> {
        if let Some(inner) = self.routed()? {
            return lock(&inner).render_to_file(comp, time, max_side, transparent, path);
        }
        if let Some(confinement) = self.confinement() {
            confinement.check(path, crate::confine::Access::Write)?;
        }
        let absolute = std::path::absolute(path).map_err(|e| Error::BadArgs(format!("cannot resolve {path}: {e}")))?;
        self.render_output(comp, time, max_side, transparent, Some(&absolute.to_string_lossy()))
    }

    /// [`Backend::render_with`] at comp time `time` seconds, as pixels instead of a PNG, longest
    /// side at most `max_side` (0 = full size).
    pub fn render_pixels(&mut self, comp: Option<&Value>, time: f64, max_side: u32, transparent: bool) -> Result<Pixels> {
        if let Some(inner) = self.routed()? {
            return lock(&inner).render_pixels(comp, time, max_side, transparent);
        }
        match &mut self.target {
            Target::Live(_) => Err(Error::Other(UNROUTED.into())),
            Target::Headless(s) => {
                let cid = s.resolve_comp(comp).map_err(|_| no_comp(comp))?;
                let t = Tick::from_seconds_f64(time);
                let (w, h, rgba) = s.render_rgba8_alpha(cid, t, max_side, transparent)?;
                let image = image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| Error::Other("bad image buffer".into()))?;
                Ok(Pixels { image: fit(image, max_side), comp: json!(cid.0), time: t.seconds() })
            }
            Target::Bridge(b) => {
                let r = b.call("render.frame", frame_params(comp, Some(time), max_side, transparent))?;
                let raw = frame_png(&r)?;
                let image = image::load_from_memory(&raw).map_err(|e| Error::Other(format!("png: {e}")))?.to_rgba8();
                // The time the app rendered, or the time asked for when its reply leaves it out.
                let time = r["time"].as_f64().unwrap_or(time);
                Ok(Pixels { image: fit(image, max_side), comp: r["comp"].clone(), time })
            }
        }
    }

    /// Check `path` before composing an image here to save there (a contact sheet): the
    /// [`Confinement`] and the open project's own files, as [`Backend::render_to_file`] checks a
    /// frame. Returns the absolute path to give [`Backend::write_composed`]. The desktop app
    /// only saves frames it renders itself, so this is headless only.
    pub fn composed_output(&mut self, path: &str) -> Result<String> {
        if let Some(inner) = self.routed()? {
            return lock(&inner).composed_output(path);
        }
        if let Some(confinement) = self.confinement() {
            confinement.check(path, crate::confine::Access::Write)?;
        }
        let absolute = std::path::absolute(path).map_err(|e| Error::BadArgs(format!("cannot resolve {path}: {e}")))?;
        let absolute = absolute.to_string_lossy().into_owned();
        match &mut self.target {
            Target::Headless(s) => {
                s.refuse_export(&absolute)?;
                Ok(absolute)
            }
            Target::Bridge(_) | Target::Live(_) => Err(Error::BadArgs(NO_BRIDGED_SHEET.into())),
        }
    }

    /// Save bytes composed here to a path from [`Backend::composed_output`], through the session,
    /// which refuses the files the project reads.
    pub fn write_composed(&mut self, path: &str, bytes: &[u8]) -> Result<()> {
        if let Some(inner) = self.routed()? {
            return lock(&inner).write_composed(path, bytes);
        }
        match &mut self.target {
            Target::Headless(s) => Ok(s.write_output(path, bytes)?),
            Target::Bridge(_) | Target::Live(_) => Err(Error::BadArgs(NO_BRIDGED_SHEET.into())),
        }
    }

    fn render_output(&mut self, comp: Option<&Value>, time: Option<f64>, max_side: u32, transparent: bool, path: Option<&str>) -> Result<Frame> {
        if let Some(inner) = self.routed()? {
            return lock(&inner).render_output(comp, time, max_side, transparent, path);
        }
        match &mut self.target {
            Target::Live(_) => Err(Error::Other(UNROUTED.into())),
            Target::Headless(s) => {
                if let Some(path) = path {
                    s.refuse_export(path)?;
                }
                let cid = s.resolve_comp(comp).map_err(|_| no_comp(comp))?;
                let t = time.map(Tick::from_seconds_f64).unwrap_or_else(|| s.time());
                let (w, h, rgba) = s.render_rgba8_alpha(cid, t, max_side, transparent)?;
                let png = encode_png(w, h, rgba, max_side)?;
                if let Some(path) = path {
                    s.write_output(path, &png)?;
                }
                Ok(Frame { png, comp: json!(cid.0), time: t.seconds(), width: w, height: h })
            }
            Target::Bridge(b) => {
                let mut p = frame_params(comp, time, max_side, transparent);
                if let Some(path) = path {
                    p["path"] = json!(path);
                    p["write"] = json!(true);
                }
                let r = b.call("render.frame", p)?;
                if let Some(path) = path
                    && r.get("path").and_then(Value::as_str) != Some(path)
                {
                    return Err(Error::App("render.frame did not confirm the saved path; update the connected app before saving frames".into()));
                }
                let raw = frame_png(&r)?;
                let (png, width, height) = recompress_png(&raw, max_side)?;
                Ok(Frame { png, comp: r["comp"].clone(), time: r["time"].as_f64().unwrap_or(0.0), width, height })
            }
        }
    }
}

/// `render.frame` parameters for an inline (base64) frame.
fn frame_params(comp: Option<&Value>, time: Option<f64>, max_side: u32, transparent: bool) -> Value {
    let mut p = json!({"max_side": max_side, "base64": true});
    if transparent {
        p["transparent"] = json!(true);
    }
    if let Some(t) = time {
        p["time"] = json!(t);
    }
    if let Some(c) = comp.filter(|c| !c.is_null()) {
        p["comp"] = c.clone();
    }
    p
}

/// The PNG bytes of a `render.frame` reply.
fn frame_png(r: &Value) -> Result<Vec<u8>> {
    let data = r.get("png").and_then(Value::as_str).ok_or_else(|| Error::App("render.frame returned no `png`".into()))?;
    base64::decode(data).ok_or_else(|| Error::App("render.frame: bad base64".into()))
}

const NO_BRIDGED_SHEET: &str = "saving a contact sheet (`times` with `path`) needs the headless MCP server: the desktop app only saves frames it renders itself. Leave out `path` to get the sheet inline, or save single frames with `time`";

fn no_comp(comp: Option<&Value>) -> Error {
    match comp.filter(|c| !c.is_null()) {
        Some(c) => Error::BadArgs(format!("no composition {c} (see get_project)")),
        None => Error::BadArgs("no active composition: create one (execute_command comp.new) or open a project".into()),
    }
}

/// A live session's backend, whichever thread used it last.
/// The window's `agent_folders` answer, narrowed to `confinement` (the command's folders): a
/// window folder inside one of them stays, a command folder inside the window's takes its place,
/// and folders that don't nest leave that direction with none.
pub(crate) fn narrow_folders(mut answer: Value, confinement: &Confinement) -> Value {
    let reads: Vec<&std::path::PathBuf> = confinement.read_roots().iter().chain(confinement.write_roots()).collect();
    let writes: Vec<&std::path::PathBuf> = confinement.write_roots().iter().collect();
    for (key, roots) in [("read_folder", reads), ("write_folder", writes)] {
        let window = answer.get(key).and_then(Value::as_str).map(std::path::PathBuf::from);
        let both =
            window.and_then(|w| if roots.iter().any(|r| w.starts_with(r)) { Some(w) } else { roots.iter().find(|r| r.starts_with(&w)).map(|r| (*r).clone()) });
        answer[key] = both.map_or(Value::Null, |p| json!(p.to_string_lossy()));
    }
    answer
}

pub(crate) fn lock(inner: &std::sync::Mutex<Backend>) -> std::sync::MutexGuard<'_, Backend> {
    inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A live backend runs nothing itself: [`Backend::routed`] hands each call on first.
const UNROUTED: &str = "the live session found no window and no headless session for this call";

/// What a tool that needs the window answers in plain `mcp`'s session without one.
pub const NO_WINDOW: &str = "this tool needs the open EffectCraft window, and this session has none: open EffectCraft and turn on the ArtCraft Launcher's Settings › AI agents switch, or start `effectcraft-cli mcp --when-closed launch`";

pub const NEED_BRIDGE: &str =
    "this tool drives the live app: start it with `effectcraft --control 9877` and run the MCP server as `effectcraft-cli mcp --bridge 9877`";
