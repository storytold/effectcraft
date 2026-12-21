//! Where tools run: an in-process session, or the desktop app over its control channel.

use effectcraft_engine::Session;
use effectcraft_engine::time::Tick;
use serde_json::{Value, json};

use crate::confine::{Access, ConfinedFootage, ConfinedServices, Confinement, Lookup};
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
    /// can't show footage from outside it.
    pub fn confine(&mut self, confinement: Confinement) {
        if let Target::Headless(s) = &mut self.target {
            s.footage = std::sync::Arc::new(ConfinedFootage::new(s.footage.clone(), confinement.clone()));
            s.services = std::sync::Arc::new(ConfinedServices::new(s.services.clone(), confinement.clone()));
            // The engine enforces the same roots at each command's execution boundary (including
            // nested batch steps), so launcher selectors resolve against the state at that step.
            s.command_gate = Some(confinement.clone().gate());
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
        let confinement = self.confinement.clone();
        let mut batch_commands: Vec<String> = Vec::new();
        let headless = matches!(self.target, Target::Headless(_));
        if let Some(c) = &confinement {
            if id == "engine.batch" {
                self.prepare_launcher_batch(c, &mut params, &mut batch_commands, headless)?;
            } else if id == "app.quickLauncher"
                && let Some(index) = params.get("favorite").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok())
            {
                // The frontend launcher command applies a favorite by index too: resolve it here
                // and apply the explicit target so this client's roots are checked.
                let target = self.favorite_target(index)?;
                check_resolved_target(c, &target)?;
                self.run("quickLauncher.apply", json!({"target": target}))?;
                return Ok(Value::Null);
            } else if !headless {
                // A headless session carries the client's gate, so the engine authorizes these at
                // execution; a bridge/live session needs the client-side check before forwarding.
                match id {
                    "quickLauncher.apply" => self.resolve_launcher_apply(c, &mut params)?,
                    "quickLauncher.favorite" => self.resolve_launcher_favorite(c, &mut params)?,
                    "quickLauncher.setFavoriteShortcut" => self.check_favorite_shortcut(c, &mut params)?,
                    _ => {}
                }
            }
            for lookup in c.check_command_for_target(id, &params, matches!(self.target, Target::Bridge(_)))? {
                let found = match lookup {
                    Lookup::ProjectFile | Lookup::ProjectRead | Lookup::QueueDefault => self.run("project.summary", json!({}))?,
                    Lookup::RenderOutputs => self.run("renderQueue.list", json!({}))?,
                };
                c.check_lookup(&lookup, &found)?;
            }
            if id == "quickLauncher.search" {
                if headless {
                    // The session gate hides inaccessible presets before the engine's cap.
                    let mut result = self.run(id, params)?;
                    filter_launcher_hits(&mut result, c);
                    return Ok(result);
                }
                // The desktop gate is wider than this client's roots: page through ranked
                // candidates, filter client-invisible presets, then keep the effective limit.
                return self.bridge_confined_search(c, &params);
            }
        }
        refuse_missing_footage(id, &mut params)?;
        let mut result = self.run(id, params)?;
        if let Some(c) = &confinement {
            match id {
                "quickLauncher.settings" | "quickLauncher.setSettings" => filter_launcher_settings(&mut result, c),
                "engine.batch" => filter_batch_results(&mut result, c, &batch_commands),
                _ => {}
            }
        }
        Ok(result)
    }

    /// Prepare nested batch steps for confinement. A headless session carries the client's gate,
    /// so launcher commands resolve, authorize and filter at each step's execution boundary. A
    /// bridge/live session runs the desktop's gate, not this client's narrower roots, so launcher
    /// commands are refused inside a batch (run them directly): their results cannot be filtered
    /// before downstream `$N` references consume them.
    fn prepare_launcher_batch(&mut self, _c: &Confinement, params: &mut Value, commands: &mut Vec<String>, headless: bool) -> Result<()> {
        let Some(steps) = params.get_mut("steps").and_then(Value::as_array_mut) else { return Ok(()) };
        for step in steps.iter_mut() {
            let inner = step.get("command").or_else(|| step.get("id")).and_then(Value::as_str).unwrap_or("?").to_string();
            commands.push(inner.clone());
            let inner_params = step.get("params").cloned().unwrap_or_else(|| json!({}));
            if !headless && (inner.starts_with("quickLauncher.") || inner == "app.quickLauncher") {
                return Err(Error::BadArgs(format!(
                    "`{inner}` can't run in a batch while file access is confined on a bridge/live session: run it as a direct command so its results and preset paths are checked against this client's roots"
                )));
            }
            if inner == "app.quickLauncher" && inner_params.get("favorite").is_some_and(|f| !f.is_null()) {
                return Err(Error::BadArgs(
                    "`app.quickLauncher` with `favorite` can't run in a batch while file access is confined; use `quickLauncher.apply`".into(),
                ));
            }
        }
        Ok(())
    }

    /// A confined bridge/live search: page through ranked candidates from the desktop, keep only
    /// hits whose user-preset path is inside this client's read roots, then apply the caller's
    /// offset to those visible hits and return the effective limit (and requested candidates).
    fn bridge_confined_search(&mut self, c: &Confinement, params: &Value) -> Result<Value> {
        const PAGE: usize = 200;
        let requested_offset = params.get("offset").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
        let wants_candidates = params.get("candidateLimit").and_then(Value::as_u64).is_some();
        let requested_candidates = params.get("candidateLimit").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).map(|n| n.clamp(1, PAGE));
        let mut desktop_offset = 0usize;
        let mut visible: Vec<Value> = Vec::new();
        let mut first: Option<Value> = None;
        let mut effective_limit: Option<usize> = None;
        let mut wanted: Option<usize> = None;
        loop {
            let mut page_params = params.clone();
            if let Some(o) = page_params.as_object_mut() {
                // Internal desktop paging always starts at zero; the caller's offset is applied
                // later, after client-invisible presets have been removed.
                o.insert("candidateLimit".into(), json!(PAGE));
                o.insert("offset".into(), json!(desktop_offset));
            }
            let mut result = self.run("quickLauncher.search", page_params)?;
            let limit = result.get("limit").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).unwrap_or(PAGE).clamp(1, PAGE);
            let limit = *effective_limit.get_or_insert(limit);
            let need = *wanted.get_or_insert_with(|| requested_offset.saturating_add(requested_candidates.unwrap_or(limit).max(limit)));
            // Take the page out of the response before keeping it as the template, so the
            // final reply does not carry the wider candidate list alongside the filtered hits.
            let candidates = result.get_mut("candidates").and_then(Value::as_array_mut).map(std::mem::take).unwrap_or_default();
            let page_len = candidates.len();
            visible.extend(candidates.into_iter().filter(|hit| hit.get("target").is_none_or(|target| target_allowed(c, target))));
            if first.is_none() {
                first = Some(result);
            }
            if visible.len() >= need || page_len < PAGE {
                break;
            }
            desktop_offset = desktop_offset.saturating_add(PAGE);
        }
        let limit = effective_limit.unwrap_or(PAGE);
        let candidate_count = requested_candidates.unwrap_or(limit).max(limit);
        let page: Vec<Value> = visible.into_iter().skip(requested_offset).take(candidate_count).collect();
        let hits: Vec<Value> = page.iter().take(limit).cloned().collect();
        let mut out = first.unwrap_or_else(|| json!({"query": "", "hits": [], "hasSelection": false, "favoritesOnly": true, "limit": limit}));
        if let Some(o) = out.as_object_mut() {
            o.insert("hits".into(), Value::Array(hits));
            if wants_candidates {
                o.insert("candidates".into(), Value::Array(page));
            } else {
                o.remove("candidates");
            }
        }
        Ok(out)
    }

    /// A confined launcher apply by favorite index or query would let the session that resolves
    /// it read a user preset path this client never sees. Resolve the target here and pass it
    /// explicitly, so the confinement check below sees the serialized `userPreset` path.
    fn resolve_launcher_apply(&mut self, c: &Confinement, params: &mut Value) -> Result<()> {
        let Some(obj) = params.as_object() else { return Ok(()) };
        let text = if let Some(n) = obj.get("favorite").filter(|v| !v.is_null()) {
            let Some(i) = n.as_u64().and_then(|i| usize::try_from(i).ok()) else {
                return Err(Error::BadArgs("`favorite` is a favorite index from quickLauncher.settings".into()));
            };
            Some(("favorite", self.favorite_target(i)?))
        } else if let Some(q) = obj.get("query").and_then(Value::as_str) {
            Some(("query", self.search_target(c, obj, q)?))
        } else {
            None
        };
        let Some((key, target)) = text else { return Ok(()) };
        check_resolved_target(c, &target)?;
        if let Some(obj) = params.as_object_mut() {
            obj.remove(key);
            obj.remove("favorite");
            obj.remove("query");
            obj.insert("target".into(), target);
        }
        Ok(())
    }

    /// The target of favorite `index` from the session's settings (entries keep their original
    /// index when earlier favorites are hidden).
    fn favorite_target(&mut self, index: usize) -> Result<Value> {
        let settings = self.run("quickLauncher.settings", json!({}))?;
        settings
            .get("favorites")
            .and_then(Value::as_array)
            .and_then(|f| f.iter().find(|entry| entry.get("index").and_then(Value::as_u64) == u64::try_from(index).ok()))
            .and_then(|f| f.get("target"))
            .cloned()
            .ok_or_else(|| Error::BadArgs(format!("no favorite #{index}")))
    }

    /// The same for persisting a favorite: a query must not bind (and a later shortcut apply) a
    /// user preset path outside this client's read roots.
    fn resolve_launcher_favorite(&mut self, c: &Confinement, params: &mut Value) -> Result<()> {
        let Some(obj) = params.as_object() else { return Ok(()) };
        let explicit = ["target", "effect", "textPreset", "builtinPreset", "userPreset"].iter().any(|k| obj.get(*k).is_some_and(|v| !v.is_null()));
        if explicit {
            return Ok(());
        }
        let Some(q) = obj.get("query").and_then(Value::as_str) else { return Ok(()) };
        let target = self.search_target(c, obj, q)?;
        check_resolved_target(c, &target)?;
        if let Some(obj) = params.as_object_mut() {
            obj.remove("query");
            obj.insert("target".into(), target);
        }
        Ok(())
    }

    /// A favorite whose target is a user preset outside the roots must not be given a shortcut a
    /// person could later trigger under the desktop's authority. The checked target rides along
    /// as `expectedTarget` so a concurrent favorite change rejects the write at execution.
    fn check_favorite_shortcut(&mut self, c: &Confinement, params: &mut Value) -> Result<()> {
        if params.get("keys").and_then(Value::as_str).is_none_or(str::is_empty) {
            return Ok(());
        }
        let Some(index) = params.get("index").or_else(|| params.get("favorite")).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()) else {
            return Ok(());
        };
        let target = self.favorite_target(index)?;
        if target.get("type").and_then(Value::as_str) == Some("userPreset") {
            let path = target.get("id").and_then(Value::as_str).ok_or_else(|| Error::BadArgs("the favorite preset has no path".into()))?;
            c.check(path, Access::Read).map_err(|_| Error::BadArgs("the favorite is a preset outside the automation read roots".into()))?;
        }
        if let Some(expected) = params.get("expectedTarget").filter(|v| !v.is_null()) {
            let expected: effectcraft_engine::launcher::Target =
                serde_json::from_value(expected.clone()).map_err(|e| Error::BadArgs(format!("`expectedTarget` is not a launcher target: {e}")))?;
            let checked: effectcraft_engine::launcher::Target =
                serde_json::from_value(target.clone()).map_err(|e| Error::BadArgs(format!("favorite target: {e}")))?;
            if expected != checked {
                return Err(Error::BadArgs("the favorite at `index` changed; retry".into()));
            }
        } else if let Some(o) = params.as_object_mut() {
            o.insert("expectedTarget".into(), target);
        }
        Ok(())
    }

    /// Resolve a query with the same parameters `quickLauncher.apply` uses for its search,
    /// choosing the first result whose user preset path is inside this client's read roots.
    fn search_target(&mut self, c: &Confinement, obj: &serde_json::Map<String, Value>, q: &str) -> Result<Value> {
        let mut search = serde_json::Map::new();
        search.insert("query".into(), json!(q));
        search.insert("limit".into(), json!(1));
        for k in ["layers", "layer", "comp"] {
            if let Some(v) = obj.get(k).filter(|v| !v.is_null()) {
                search.insert(k.into(), v.clone());
            }
        }
        let found = self.bridge_confined_search(c, &Value::Object(search))?;
        found
            .get("hits")
            .and_then(Value::as_array)
            .and_then(|h| h.first())
            .and_then(|h| h.get("target"))
            .cloned()
            .ok_or_else(|| Error::BadArgs(format!("nothing compatible with the selected layers matches `{q}`")))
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

/// A user preset target's path must be inside the client's read roots; other targets are fine.
fn target_allowed(c: &Confinement, target: &Value) -> bool {
    if target.get("type").and_then(Value::as_str) != Some("userPreset") {
        return true;
    }
    target.get("id").and_then(Value::as_str).is_some_and(|path| c.check(path, Access::Read).is_ok())
}

/// A resolved preset target is only acceptable when its path is inside the client's read roots.
fn check_resolved_target(c: &Confinement, target: &Value) -> Result<()> {
    if target_allowed(c, target) {
        return Ok(());
    }
    if target.get("type").and_then(Value::as_str) == Some("userPreset") && target.get("id").and_then(Value::as_str).is_none() {
        return Err(Error::BadArgs("the resolved preset has no path".into()));
    }
    Err(Error::BadArgs("the matching preset is outside the automation read roots".into()))
}

/// Leave only launcher hits whose user preset path is inside the client's read roots, so search
/// does not list host preset names and paths outside them.
fn filter_launcher_hits(result: &mut Value, c: &Confinement) {
    let Some(hits) = result.get_mut("hits").and_then(Value::as_array_mut) else { return };
    hits.retain(|hit| hit.get("target").is_none_or(|target| target_allowed(c, target)));
}

/// Apply the launcher response filters to each nested batch step result. Search steps keep the
/// limit the engine applied at their execution boundary (current settings / resolved `$N`).
fn filter_batch_results(result: &mut Value, c: &Confinement, commands: &[String]) {
    let Some(results) = result.get_mut("results").and_then(Value::as_array_mut) else { return };
    for (i, r) in results.iter_mut().enumerate() {
        match commands.get(i).map(String::as_str) {
            Some("quickLauncher.search") => filter_launcher_hits(r, c),
            Some("quickLauncher.settings") | Some("quickLauncher.setSettings") => filter_launcher_settings(r, c),
            _ => {}
        }
    }
}

/// Hide favorites targeting user presets outside the client's read roots as well. Each favorite
/// entry keeps its original `index`, so the remaining ones still work with the commands.
fn filter_launcher_settings(result: &mut Value, c: &Confinement) {
    if let Some(favorites) = result.get_mut("favorites").and_then(Value::as_array_mut) {
        favorites.retain(|f| f.get("target").is_none_or(|target| target_allowed(c, target)));
    }
    if let Some(favorites) = result.get_mut("settings").and_then(|s| s.get_mut("favorites")).and_then(Value::as_array_mut) {
        favorites.retain(|f| f.get("target").is_none_or(|target| target_allowed(c, target)));
    }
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
