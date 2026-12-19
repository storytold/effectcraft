//! ScriptUI hosts: who owns a script window's JavaScript objects, and how user actions reach
//! its handlers.
//!
//! * **Script files** (native builds) run on a *script-host thread*. The caller's session moves
//!   to that thread while JavaScript runs and comes back whenever the script stops: at the end,
//!   while a modal dialog waits in `show()`, or while an opted-in frontend waits for rendering.
//!   Each [`ScriptUiEvent`] moves the session there
//!   again, runs the handler, and brings it back with the windows' new state. The host ends
//!   when its last window closes. Only one side holds the session at a time, so nothing runs
//!   concurrently and every edit is still an ordinary undoable engine command.
//! * **The Script Console** (and every run on the web) runs inline: its windows' handlers run in
//!   the console's (or a kept) context on the caller's thread, and dialogs don't block.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU32, Ordering};

use boa_engine::{Context, JsResult, JsValue, js_string};
use effectcraft_engine::Session;
use effectcraft_engine::scriptui::{FILE_DIALOG_EVENT, FileDialogKind, ScriptFileDialog, ScriptUiEvent, ScriptWindow, layout};
use serde_json::{Value as J, json};
use web_time::Instant;

use crate::runtime::{ACTIVE, Active, CONSOLE, Restore, ScriptError, arg_string, js_str, outcome, script_error, settle, throw, with_active};

pub(crate) const SCRIPTUI: &str = include_str!("scriptui.js");

/// The Script Console's host id.
pub(crate) const CONSOLE_HOST: u32 = u32::MAX;

static NEXT_WINDOW: AtomicU32 = AtomicU32::new(1);
static NEXT_HOST: AtomicU32 = AtomicU32::new(1);

pub(crate) fn new_host_id() -> u32 {
    NEXT_HOST.fetch_add(1, Ordering::Relaxed)
}

thread_local! {
    /// Contexts of inline runs whose palettes / panels are still open (dropped when they close).
    static INLINE: RefCell<BTreeMap<u32, ManuallyDrop<Context>>> = const { RefCell::new(BTreeMap::new()) };
}

pub(crate) fn keep_inline(host: u32, ctx: Context) {
    INLINE.with(|m| m.borrow_mut().insert(host, ManuallyDrop::new(ctx)));
}

fn drop_inline(host: u32) {
    if let Some(ctx) = INLINE.with(|m| m.borrow_mut().remove(&host)) {
        drop(ManuallyDrop::into_inner(ctx));
    }
}

// ---------------------------------------------------------------- JavaScript side

fn call_global(ctx: &mut Context, name: &str, args: &[JsValue]) -> JsResult<JsValue> {
    let f = ctx.global_object().get(js_string!(name), ctx)?;
    let f = f.as_object().ok_or_else(|| throw(format!("{name} is not defined")))?;
    f.call(&JsValue::undefined(), args, ctx)
}

/// The open windows of a context (closed ones are reported once, invisible, then forgotten).
pub(crate) fn snapshot(ctx: &mut Context) -> Vec<ScriptWindow> {
    let Ok(v) = call_global(ctx, "__uiSnapshot", &[]) else { return vec![] };
    let s = v.to_string(ctx).map(|s| s.to_std_string_escaped()).unwrap_or_default();
    serde_json::from_str(&s).unwrap_or_default()
}

/// Run a window event's handlers in `ctx`.
fn dispatch_js(ctx: &mut Context, ev: &ScriptUiEvent) -> Result<J, ScriptError> {
    let args = [JsValue::from(ev.window), JsValue::from(ev.widget), js_str(&ev.kind), js_str(&ev.value.to_string())];
    match call_global(ctx, "__uiDispatch", &args) {
        Ok(_) => Ok(J::Null),
        Err(e) => {
            let mut err = script_error(&e, ctx, "ScriptUI handler", "");
            err.message = format!("{} handler: {}", ev.kind, err.message);
            Err(err)
        }
    }
}

/// `__uiNewId()`: a window id unique in the process.
pub(crate) fn native_new_id(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(NEXT_WINDOW.fetch_add(1, Ordering::Relaxed)))
}

/// `__uiLayoutNative(windowJson)` → `{controlId: [x, y, width, height]}`: ScriptUI's automatic
/// layout ([`effectcraft_engine::scriptui::layout`]) for `layout.layout()`.
pub(crate) fn native_layout(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let s = arg_string(args, 0, ctx)?;
    let mut w: ScriptWindow = serde_json::from_str(&s).map_err(|e| throw(format!("layout: {e}")))?;
    layout(&mut w);
    let mut all = vec![];
    w.root.walk(&mut all);
    let map: serde_json::Map<String, J> = all.iter().map(|c| (c.id.to_string(), json!(c.bounds))).collect();
    Ok(js_str(&J::Object(map).to_string()))
}

/// `__uiModal(windowId)`: a dialog's `show()`. On a script-host thread it hands the session back
/// to the caller and waits for the dialog's events until it closes, returning its result. Inline
/// (Script Console, web) it returns `null` at once: the dialog stays open like a palette.
pub(crate) fn native_modal(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = args.first().cloned().unwrap_or_default().to_number(ctx)? as u32;
    let linked = with_active(|a| Ok(a.link.is_some())).unwrap_or(false);
    if !linked {
        return Ok(JsValue::null());
    }
    loop {
        let r = call_global(ctx, "__uiModalResult", &[JsValue::from(id)])?;
        if !r.is_null() && !r.is_undefined() {
            return Ok(r);
        }
        let windows = snapshot(ctx);
        let out = crate::Outcome { output: settle(), waiting: true, ..Default::default() };
        let Some(ev) = yield_wait(out, windows, false) else {
            // The caller went away: cancel the dialog.
            return Ok(JsValue::from(2));
        };
        if let Err(e) = dispatch_js(ctx, &ev) {
            let line = e.line.map(|l| format!(" (line {l})")).unwrap_or_default();
            let _ = with_active(|a| {
                a.output.push(format!("Error{line}: {}", e.message));
                Ok(())
            });
        }
    }
}

/// The extensions a ScriptUI file filter names, lower case: `"*.wav"`, `"Audio:*.mp3;*.wav,All
/// files:*.*"` (Windows), `"Audio (*.mp3, *.wav)|*.mp3;*.wav"`… Wildcard-only patterns (`*.*`)
/// name none; a filter without extensions (or a macOS filter function) offers every file.
pub(crate) fn filter_exts(filter: &str) -> Vec<String> {
    const MAX_EXTS: usize = 64;
    const MAX_LEN: usize = 16;
    let mut out: Vec<String> = vec![];
    for part in filter.split("*.").skip(1) {
        let ext: String = part.chars().take_while(char::is_ascii_alphanumeric).collect();
        if ext.is_empty() || ext.len() > MAX_LEN {
            continue;
        }
        let ext = ext.to_ascii_lowercase();
        if !out.contains(&ext) {
            out.push(ext);
        }
        if out.len() >= MAX_EXTS {
            break;
        }
    }
    out
}

/// The name a ScriptUI file filter gives its first entry (`"Audio"` in `"Audio:*.mp3;*.wav"`,
/// `"Audio (*.mp3)|*.mp3"`); empty when it gives none.
pub(crate) fn filter_label(filter: &str) -> String {
    const MAX_LEN: usize = 64;
    let Some(end) = filter.find([':', '|']) else { return String::new() };
    // "Audio (*.mp3, *.wav)": the name without its list of patterns.
    let label = filter.get(..end).unwrap_or_default();
    let label = label.split('(').next().unwrap_or_default().trim();
    if label.contains('*') { String::new() } else { label.chars().take(MAX_LEN).collect() }
}

/// Whether a ScriptUI file filter also offers every file (`*.*`, or a bare `*` pattern).
pub(crate) fn filter_any(filter: &str) -> bool {
    filter.contains("*.*") || filter.split([':', '|', ';', ',']).any(|p| p.trim() == "*")
}

static NEXT_FILE_DIALOG: AtomicU32 = AtomicU32::new(1);

/// Argument `i` as text; empty when null or missing.
fn text_arg(args: &[JsValue], i: usize, ctx: &mut Context) -> JsResult<String> {
    match args.get(i) {
        None => Ok(String::new()),
        Some(v) if v.is_null() || v.is_undefined() => Ok(String::new()),
        Some(v) => Ok(v.to_string(ctx)?.to_std_string_escaped()),
    }
}

/// `__fileDialog(kind, prompt, filter, multiSelect, start)` → `[path…]` JSON or `null`:
/// `File.openDialog`, `File.saveDialog`, `Folder.selectDialog` and the instance `openDlg` /
/// `saveDlg` / `selectDlg` (#2778). On a script-host thread, with a frontend that shows the
/// scripts' file dialogs ([`effectcraft_engine::scriptui::ScriptUi::answers_file_dialogs`]), it
/// asks for the dialog ([`ScriptFileDialog`]), hands the session back to the caller like a modal
/// dialog does and waits for `scriptui.fileDialog`'s answer. Elsewhere (the Script Console, the
/// web, headless runs) there is no dialog to wait on: `null`, as a cancelled dialog.
pub(crate) fn native_file_dialog(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let kind = match arg_string(args, 0, ctx)?.as_str() {
        "save" => FileDialogKind::Save,
        "folder" => FileDialogKind::Folder,
        _ => FileDialogKind::Open,
    };
    let prompt = text_arg(args, 1, ctx)?;
    let filter = text_arg(args, 2, ctx)?;
    let start = text_arg(args, 4, ctx)?;
    let many = kind == FileDialogKind::Open && args.get(3).is_some_and(JsValue::to_boolean);
    let id = NEXT_FILE_DIALOG.fetch_add(1, Ordering::Relaxed);
    let asked = with_active(|a| {
        if a.link.is_none() || !a.session.script_ui.answers_file_dialogs {
            return Ok(false);
        }
        // One dialog at a time per script.
        a.session.script_ui.file_dialogs.retain(|d| d.host != a.host);
        let folder = kind == FileDialogKind::Folder;
        let (exts, label, any) = if folder { (vec![], String::new(), false) } else { (filter_exts(&filter), filter_label(&filter), filter_any(&filter)) };
        a.session.script_ui.file_dialogs.push(ScriptFileDialog { id, host: a.host, kind, prompt, exts, label, any, many, start, shown: false });
        Ok(true)
    })
    .unwrap_or(false);
    if !asked {
        return Ok(JsValue::null());
    }
    let forget = || {
        let _ = with_active(|a| {
            a.session.script_ui.file_dialogs.retain(|d| d.id != id);
            Ok(())
        });
    };
    loop {
        let windows = snapshot(ctx);
        let out = crate::Outcome { output: settle(), waiting: true, ..Default::default() };
        // The caller went away: as cancelled.
        let Some(ev) = yield_wait(out, windows, false) else { return Ok(JsValue::null()) };
        if ev.kind == FILE_DIALOG_EVENT {
            // An answer to an earlier dialog of this script is not this one's.
            if ev.value.get("id").and_then(J::as_u64) == Some(u64::from(id)) {
                forget();
                let paths = ev.value.get("paths").cloned().unwrap_or(J::Null);
                // The user's pick: this script may read it (and, for a folder, what is in it).
                // Only a folder dialog's pick grants what is inside it.
                let folder = kind == FileDialogKind::Folder;
                let _ = with_active(|a| {
                    let picked: Vec<_> =
                        paths.as_array().into_iter().flatten().filter_map(J::as_str).map(|p| (a.host, crate::runtime::normalize(p), folder)).collect();
                    for pick in picked {
                        if !a.session.script_ui.picked_paths.contains(&pick) {
                            a.session.script_ui.picked_paths.push(pick);
                        }
                    }
                    Ok(())
                });
                return Ok(js_str(&paths.to_string()));
            }
        } else if ev.kind == "close" {
            // `dispatch_ui` refuses the script's window events while it waits; a close that got
            // here all the same ends the wait as cancelled, so the window can be closed.
            forget();
            return Ok(JsValue::null());
        }
    }
}

// ---------------------------------------------------------------- script-host threads

type Recovery = std::sync::Arc<std::sync::Mutex<Option<Session>>>;

/// Own the actual session throughout a handoff. Dropping an undelivered message or unwinding
/// the host returns it to the caller, including edits, history and host services, without cloning.
#[derive(Default)]
pub(crate) struct SessionParcel {
    session: Session,
    recovery: Option<Recovery>,
}

impl From<Session> for SessionParcel {
    fn from(session: Session) -> Self {
        Self { session, recovery: None }
    }
}

impl std::ops::Deref for SessionParcel {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.session
    }
}

impl std::ops::DerefMut for SessionParcel {
    fn deref_mut(&mut self) -> &mut Session {
        &mut self.session
    }
}

impl SessionParcel {
    pub(crate) fn recoverable(&self) -> bool {
        self.recovery.is_some()
    }

    fn handoff(session: &mut Session, recovery: &Recovery) -> Self {
        Self { session: std::mem::take(session), recovery: Some(recovery.clone()) }
    }

    pub(crate) fn into_session(mut self) -> Session {
        self.recovery = None;
        std::mem::take(&mut self.session)
    }
}

impl Drop for SessionParcel {
    fn drop(&mut self) {
        if let Some(recovery) = self.recovery.take() {
            *recovery.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::mem::take(&mut self.session));
        }
    }
}

pub(crate) enum ToHost {
    /// Run the script (script-host threads exist only off the web: the browser runs scripts
    /// inline).
    #[cfg(not(target_arch = "wasm32"))]
    Start(SessionParcel),
    Event(SessionParcel, ScriptUiEvent),
    /// Run the scheduled tasks due at this time (see [`crate::tasks`]; the web has no
    /// script-host threads).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Tick(SessionParcel, Instant),
    /// Resume the suspended native render call, never a callback or scheduled task.
    ResumeRender(SessionParcel),
}

impl ToHost {
    /// The session a message carries (given back when the host has gone).
    fn into_session(self) -> Session {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            ToHost::Start(s) => s.into_session(),
            ToHost::Event(s, _) | ToHost::Tick(s, _) | ToHost::ResumeRender(s) => s.into_session(),
        }
    }
}

pub(crate) struct FromHost {
    session: SessionParcel,
    outcome: crate::Outcome,
    windows: Vec<ScriptWindow>,
    name: String,
    /// The host thread has ended (no windows left).
    done: bool,
    /// When its next scheduled task is due.
    next_due: Option<Instant>,
    render_wait: bool,
}

/// The host thread's end of the hand-off.
pub(crate) struct Link {
    rx: std::sync::mpsc::Receiver<ToHost>,
    tx: std::sync::mpsc::Sender<FromHost>,
}

/// The caller's end.
struct HostEnd {
    tx: std::sync::mpsc::Sender<ToHost>,
    rx: std::sync::mpsc::Receiver<FromHost>,
    /// When the host's next scheduled task is due.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    next_due: Option<Instant>,
    /// [`effectcraft_engine::scriptui::ScriptUi::project_epoch`] when the host last ran.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    epoch: u64,
    /// Retained across render yields so a later error still names its included source file.
    source_map: Option<crate::include::Expanded>,
    recovery: Recovery,
    #[cfg(not(target_arch = "wasm32"))]
    thread: std::thread::JoinHandle<()>,
}

fn hosts() -> &'static std::sync::Mutex<BTreeMap<u32, HostEnd>> {
    static H: std::sync::OnceLock<std::sync::Mutex<BTreeMap<u32, HostEnd>>> = std::sync::OnceLock::new();
    H.get_or_init(Default::default)
}

// The session crosses to script-host threads and back.
const _: fn() = || {
    fn send<T: Send>() {}
    send::<Session>();
};

/// What wakes a script-host thread.
enum Wake {
    Event(ScriptUiEvent),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Tick(Instant),
    Render,
}

/// On the host thread: hand the session (with the windows' state and what the script printed)
/// back to the caller, and wait for the next event. `None` when the caller has gone. Scheduled
/// tasks wait while a modal dialog does.
fn yield_wait(outcome: crate::Outcome, windows: Vec<ScriptWindow>, done: bool) -> Option<ScriptUiEvent> {
    let mut out = outcome;
    loop {
        match yield_wake(out, windows.clone(), done, None)? {
            Wake::Event(ev) => return Some(ev),
            Wake::Tick(_) => out = crate::Outcome { waiting: true, ..Default::default() },
            Wake::Render => return None,
        }
    }
}

/// [`yield_wait`] that also wakes for the scheduled tasks due at `next_due`.
fn yield_wake(outcome: crate::Outcome, windows: Vec<ScriptWindow>, done: bool, next_due: Option<Instant>) -> Option<Wake> {
    let render_wait = outcome.render_host.is_some();
    let (session, link, name) = ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let a = a.as_mut()?;
        let link = a.link.take()?;
        Some((std::mem::take(&mut a.session), link, a.name.clone()))
    })?;
    if link.tx.send(FromHost { session, outcome, windows, name, done, next_due, render_wait }).is_err() {
        return None;
    }
    if done {
        return None;
    }
    let (s, wake) = match link.rx.recv() {
        Ok(ToHost::Event(s, ev)) => (s, Wake::Event(ev)),
        Ok(ToHost::Tick(s, now)) => (s, Wake::Tick(now)),
        Ok(ToHost::ResumeRender(s)) => (s, Wake::Render),
        _ => return None,
    };
    ACTIVE.with(|a| {
        if let Some(a) = a.borrow_mut().as_mut() {
            a.session = s;
            a.link = Some(link);
        }
    });
    Some(wake)
}

#[cfg(not(target_arch = "wasm32"))]
fn host_main(host: u32, name: String, code: String, link: Link) {
    let Ok(ToHost::Start(session)) = link.rx.recv() else { return };
    let mut a = Active::new(session, &name, host);
    a.link = Some(link);
    ACTIVE.with(|c| *c.borrow_mut() = Some(a));
    let file = if name.is_empty() { "script".to_string() } else { name.clone() };
    let body = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut ctx = match crate::runtime::new_context() {
            Ok(c) => c,
            Err(e) => {
                yield_wait(outcome(settle(), Err(ScriptError { message: e, file: file.clone(), ..Default::default() })), vec![], true);
                return;
            }
        };
        let r = crate::runtime::eval_with_tasks(&mut ctx, &code, &file, host);
        let mut out = outcome(settle(), r);
        let mut had_windows = false;
        loop {
            let windows = snapshot(&mut ctx);
            let open = windows.iter().any(|w| w.visible);
            had_windows |= open;
            // The host lives while its windows are open, or (a script that never showed one)
            // while it has scheduled tasks.
            let done = !open && (had_windows || !crate::tasks::has(host));
            match yield_wake(out, windows, done, crate::tasks::next_due(host)) {
                Some(Wake::Event(ev)) => {
                    let r = dispatch_js(&mut ctx, &ev);
                    out = outcome(settle(), r);
                }
                Some(Wake::Tick(now)) => {
                    let (ran, error) = crate::tasks::run_due(&mut ctx, host, now);
                    out = crate::Outcome { result: json!(ran), output: settle(), error, ..Default::default() };
                }
                Some(Wake::Render) => break,
                None => break,
            }
        }
        crate::tasks::drop_host(host);
    }));
    finish_host(file, name, body.is_err());
}

#[cfg(not(target_arch = "wasm32"))]
fn finish_host(file: String, name: String, panicked: bool) {
    // A panic: give the session back all the same.
    // Close the outer undo group before its saved pre-group history is dropped with Active.
    let output = if panicked { settle() } else { vec![] };
    let left = ACTIVE.with(|c| c.borrow_mut().take());
    if let Some(mut a) = left
        && let Some(link) = a.link.take()
    {
        crate::tasks::drop_host(a.host);
        let message = if panicked { "the script engine stopped unexpectedly" } else { "the script ended" };
        let out = crate::Outcome { output, error: Some(ScriptError { message: message.into(), file, ..Default::default() }), ..Default::default() };
        let _ = link.tx.send(FromHost {
            session: std::mem::take(&mut a.session),
            outcome: out,
            windows: vec![],
            name,
            done: true,
            next_due: None,
            render_wait: false,
        });
    }
}

/// Wait for the host to hand the session back; keep its link while it has windows open.
fn receive(session: &mut Session, host: u32, end: HostEnd) -> crate::Outcome {
    match end.rx.recv() {
        Ok(FromHost { session: s, mut outcome, windows, name, done, next_due, render_wait }) => {
            *session = s.into_session();
            session.script_ui.render_host = render_wait.then_some(host);
            if !render_wait
                && let Some(map) = &end.source_map
                && let Some(error) = &mut outcome.error
            {
                map.locate(error);
            }
            publish(session, host, &name, windows);
            if done {
                forget_host(session, host);
            } else if let Ok(mut h) = hosts().lock() {
                h.insert(host, HostEnd { next_due, epoch: session.script_ui.project_epoch, ..end });
            }
            outcome
        }
        Err(_) => {
            // The sender can drop just before the host's session. Join before taking recovery.
            #[cfg(not(target_arch = "wasm32"))]
            let _ = end.thread.join();
            if let Some(recovered) = end.recovery.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
                *session = recovered;
            }
            forget_host(session, host);
            crate::Outcome { error: Some(ScriptError { message: "the script host stopped unexpectedly".into(), ..Default::default() }), ..Default::default() }
        }
    }
}

/// A script host has ended: its windows close and nothing waits on its file dialogs.
fn forget_host(session: &mut Session, host: u32) {
    session.script_ui.windows.retain(|w| w.host != host);
    session.script_ui.file_dialogs.retain(|d| d.host != host);
    session.script_ui.picked_paths.retain(|(h, _, _)| *h != host);
    session.script_ui.revision += 1;
}

/// Run a script file on a new script-host thread (see the module docs). Not on the web, where
/// scripts run inline.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn run_threaded(session: &mut Session, req: &effectcraft_engine::ScriptRequest) -> crate::Outcome {
    let host = new_host_id();
    let (to_tx, to_rx) = std::sync::mpsc::channel();
    let (from_tx, from_rx) = std::sync::mpsc::channel();
    let (name, code) = (req.name.to_string(), req.code.to_string());
    let spawned = std::thread::Builder::new()
        .name(format!("script-{host}"))
        .stack_size(64 << 20)
        .spawn(move || host_main(host, name, code, Link { rx: to_rx, tx: from_tx }));
    let thread = match spawned {
        Ok(thread) => thread,
        Err(_) => {
            return crate::Outcome {
                error: Some(ScriptError { message: "the script host could not start".into(), ..Default::default() }),
                ..Default::default()
            };
        }
    };
    let recovery = Recovery::default();
    if let Err(std::sync::mpsc::SendError(msg)) = to_tx.send(ToHost::Start(SessionParcel::handoff(session, &recovery))) {
        *session = msg.into_session();
        return crate::Outcome { error: Some(ScriptError { message: "the script host did not start".into(), ..Default::default() }), ..Default::default() };
    }
    receive(session, host, HostEnd { tx: to_tx, rx: from_rx, next_due: None, epoch: 0, source_map: None, recovery, thread })
}

/// Suspend only the JavaScript stack, not the window's event loop (#3289). Keep the output
/// and open undo groups in `Active`: settling here would split the script's undo transaction.
pub(crate) fn wait_for_render(ctx: &mut Context, mut result: J) -> Result<J, String> {
    let host = with_active(|a| Ok(a.host))?;
    let windows = snapshot(ctx);
    let out = crate::Outcome { render_host: Some(host), ..Default::default() };
    if !matches!(yield_wake(out, windows, false, None), Some(Wake::Render)) {
        return Err("the frontend stopped waiting for the script's render".into());
    }
    with_active(|a| {
        let list = a.session.execute_for_script("renderQueue.list", json!({})).map_err(|e| e.to_string())?;
        let ids: Vec<J> = result["items"].as_array().into_iter().flatten().map(|i| i["id"].clone()).collect();
        result["items"] = json!(list["items"].as_array().into_iter().flatten().filter(|i| ids.contains(&i["id"])).collect::<Vec<_>>());
        result["rendering"] = list["rendering"].clone();
        Ok(result)
    })
}

pub(crate) fn keep_render_source_map(host: u32, map: crate::include::Expanded) {
    if let Ok(mut h) = hosts().lock()
        && let Some(end) = h.get_mut(&host)
    {
        end.source_map = Some(map);
    }
}

/// Called by the native frontend while its normal editing/callback tick is paused. Polling
/// applies terminal statuses and post-render actions before the suspended JS call returns.
pub(crate) fn poll_render_wait(session: &mut Session) -> Option<J> {
    let host = session.script_ui.render_host?;
    // Only this completion boundary may apply the render's own import/proxy undo steps.
    session.script_ui.render_host = None;
    session.poll_render();
    // A worker can finish after the poll's completion check. Resume only once the poll
    // has consumed that job and applied its final queue updates and post-render edits.
    if session.render_job.is_some() {
        session.script_ui.render_host = Some(host);
        return None;
    }
    session.script_ui.render_host = None;
    let fail = |message: &str| crate::Outcome { error: Some(ScriptError { message: message.into(), ..Default::default() }), ..Default::default() }.to_json();
    let Some(end) = hosts().lock().ok().and_then(|mut h| h.remove(&host)) else {
        return Some(fail("the script host stopped while rendering"));
    };
    if end.epoch != session.script_ui.project_epoch {
        return Some(fail("the project changed while the script was rendering"));
    }
    if let Err(std::sync::mpsc::SendError(msg)) = end.tx.send(ToHost::ResumeRender(SessionParcel::handoff(session, &end.recovery))) {
        *session = msg.into_session();
        return Some(fail("the script host stopped while rendering"));
    }
    let out = receive(session, host, end);
    // A second render in this invocation keeps the original control reply pending.
    out.render_host.is_none().then(|| out.to_json())
}

/// Record the windows a host published (named after the script that made them).
pub(crate) fn publish(session: &mut Session, host: u32, name: &str, mut windows: Vec<ScriptWindow>) {
    for w in &mut windows {
        if w.script.is_empty() {
            w.script = name.to_string();
        }
    }
    let had = session.script_ui.windows.iter().any(|w| w.host == host);
    if windows.is_empty() && !had {
        return;
    }
    session.script_ui.publish(host, windows);
    // Its last window closed: the context and its scheduled tasks go (a script that never showed
    // a window keeps them, see [`crate::tasks`]).
    if host != CONSOLE_HOST && !session.script_ui.windows.iter().any(|w| w.host == host) && (had || !crate::tasks::has(host)) {
        drop_inline(host);
        crate::tasks::drop_host(host);
    }
}

/// The [`effectcraft_engine::scriptui::ScriptUiDispatch`] this crate provides: run a window
/// event's handlers in the script that made the window, then publish its windows' new state.
/// Returns the handler run's `{ok, output, error, waiting?}`.
pub fn dispatch_ui(session: &mut Session, ev: &ScriptUiEvent) -> Result<J, String> {
    if ACTIVE.with(|a| a.try_borrow().map(|g| g.is_some()).unwrap_or(true)) {
        return Err("scripts can't drive script windows".into());
    }
    let host = if ev.kind == FILE_DIALOG_EVENT {
        // The answer to a file dialog goes to the script waiting on it (only script-host
        // threads wait on one, see [`native_file_dialog`]).
        let id = ev.value.get("id").and_then(J::as_u64);
        let asked = session.script_ui.file_dialogs.iter().find(|d| Some(u64::from(d.id)) == id);
        asked.map(|d| d.host).ok_or("no such file dialog")?
    } else {
        let w = session.script_ui.window(ev.window).ok_or_else(|| format!("no script window {}", ev.window))?;
        let (host, name) = (w.host, w.script.clone());
        // The script is inside its file dialog's call: its windows wait for the answer.
        if session.script_ui.file_dialogs.iter().any(|d| d.host == host) {
            return Err("the script is waiting for its file dialog".into());
        }
        let inline = host == CONSOLE_HOST || INLINE.with(|m| m.borrow().contains_key(&host));
        if inline {
            return Ok(dispatch_inline(session, host, &name, ev).to_json());
        }
        host
    };
    let end = hosts().lock().ok().and_then(|mut h| h.remove(&host));
    let Some(end) = end else {
        forget_host(session, host);
        return Err("the script that made this window has ended".into());
    };
    if let Err(std::sync::mpsc::SendError(msg)) = end.tx.send(ToHost::Event(SessionParcel::handoff(session, &end.recovery), ev.clone())) {
        *session = msg.into_session();
        forget_host(session, host);
        return Err("the script that made this window has ended".into());
    }
    Ok(receive(session, host, end).to_json())
}

fn dispatch_inline(session: &mut Session, host: u32, name: &str, ev: &ScriptUiEvent) -> crate::Outcome {
    let s = std::mem::take(session);
    ACTIVE.with(|a| *a.borrow_mut() = Some(Active::new(s, name, host)));
    let guard = Restore { target: session };
    let (r, windows) = if host == CONSOLE_HOST {
        CONSOLE.with(|c| match c.borrow_mut().as_mut() {
            Some(ctx) => {
                let r = dispatch_js(ctx, ev);
                (r, snapshot(ctx))
            }
            None => (Ok(J::Null), vec![]),
        })
    } else {
        INLINE.with(|m| match m.borrow_mut().get_mut(&host) {
            Some(ctx) => {
                let r = dispatch_js(ctx, ev);
                (r, snapshot(ctx))
            }
            None => (Ok(J::Null), vec![]),
        })
    };
    let output = settle();
    drop(guard);
    publish(session, host, name, windows);
    outcome(output, r)
}

// ---------------------------------------------------------------- scheduled tasks

/// Whether `host`'s tasks stop now that the project it ran with was closed: it has no window
/// open and is not a Startup script's.
fn ends_with_project(session: &Session, host: u32) -> bool {
    // A script waiting on its file dialog goes on when it is answered.
    !session.script_ui.windows.iter().any(|w| w.host == host)
        && !session.script_ui.startup_hosts.contains(&host)
        && !session.script_ui.file_dialogs.iter().any(|d| d.host == host)
}

/// Run the due tasks of the script-host threads; hosts without windows whose project was closed
/// end, except Startup scripts' hosts.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn tick_threaded(session: &mut Session, now: Instant, report: &mut crate::tasks::Report) {
    let epoch = session.script_ui.project_epoch;
    let (mut due, mut stale) = (vec![], vec![]);
    if let Ok(mut h) = hosts().lock() {
        for host in session.script_ui.task_hosts.clone() {
            let Some(end) = h.get(&host) else { continue };
            if end.epoch != epoch && ends_with_project(session, host) {
                // Dropping its end lets the host thread finish.
                stale.extend(h.remove(&host).map(|end| (host, end)));
            } else if end.next_due.is_some_and(|d| d <= now) {
                due.push(host);
            }
        }
    }
    for end in stale {
        forget_host(session, end.0);
        drop(end.1);
    }
    for host in due {
        if session.script_ui.render_host.is_some() {
            break;
        }
        let Some(end) = hosts().lock().ok().and_then(|mut h| h.remove(&host)) else { continue };
        if let Err(std::sync::mpsc::SendError(msg)) = end.tx.send(ToHost::Tick(SessionParcel::handoff(session, &end.recovery), now)) {
            *session = msg.into_session();
            forget_host(session, host);
            continue;
        }
        report.add(receive(session, host, end));
    }
    if let Ok(h) = hosts().lock() {
        for host in &session.script_ui.task_hosts {
            report.due(h.get(host).and_then(|end| end.next_due));
        }
    }
}

/// Run the due tasks of the inline hosts on this thread (the Script Console, web runs); those
/// without windows whose project was closed stop, except Startup scripts' hosts.
pub(crate) fn tick_inline(session: &mut Session, now: Instant, report: &mut crate::tasks::Report) {
    for (host, name, epoch) in crate::tasks::hosts() {
        if !session.script_ui.task_hosts.contains(&host) {
            continue;
        }
        let windowless = !session.script_ui.windows.iter().any(|w| w.host == host);
        let alive = host == CONSOLE_HOST || INLINE.with(|m| m.borrow().contains_key(&host));
        if !alive || (epoch != session.script_ui.project_epoch && ends_with_project(session, host)) {
            crate::tasks::drop_host(host);
            if host != CONSOLE_HOST && windowless {
                drop_inline(host);
            }
            continue;
        }
        if crate::tasks::next_due(host).is_some_and(|d| d <= now) {
            report.add(tick_inline_host(session, host, &name, now));
        }
        if host != CONSOLE_HOST && !crate::tasks::has(host) && !session.script_ui.windows.iter().any(|w| w.host == host) {
            // A script without windows whose tasks have all run.
            drop_inline(host);
        }
        report.due(crate::tasks::next_due(host));
    }
}

fn tick_inline_host(session: &mut Session, host: u32, name: &str, now: Instant) -> crate::Outcome {
    let s = std::mem::take(session);
    ACTIVE.with(|a| *a.borrow_mut() = Some(Active::new(s, name, host)));
    let guard = Restore { target: session };
    let run = |ctx: &mut Context| {
        let r = crate::tasks::run_due(ctx, host, now);
        (r, snapshot(ctx))
    };
    let ((ran, error), windows) = if host == CONSOLE_HOST {
        CONSOLE.with(|c| c.borrow_mut().as_mut().map(|ctx| run(ctx)))
    } else {
        INLINE.with(|m| m.borrow_mut().get_mut(&host).map(|ctx| run(ctx)))
    }
    .unwrap_or(((0, None), vec![]));
    let output = settle();
    drop(guard);
    crate::tasks::set_epoch(host, session.script_ui.project_epoch);
    publish(session, host, name, windows);
    crate::Outcome { result: json!(ran), output, error, ..Default::default() }
}

/// Forget the session's task hosts that have ended (inline ones: that have no tasks left).
pub(crate) fn prune_task_hosts(session: &mut Session) {
    let threaded = |host: &u32| hosts().lock().ok().is_some_and(|h| h.contains_key(host));
    session.script_ui.task_hosts.retain(|host| crate::tasks::has(*host) || threaded(host));
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod handoff_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn failed_host_closes_a_group_that_exceeded_the_undo_limit() {
        let mut session = Session::default();
        session.prefs.general.undo_levels = 2;
        session.execute("comp.new", json!({"name": "Before", "width": 64, "height": 64})).unwrap();
        let before = session.project.clone();
        let mut active = Active::new(session, "failed script", new_host_id());
        active.groups.push(("Partial script".into(), before.clone(), active.session.history.clone(), active.session.saved_baseline_generation));
        for _ in 0..4 {
            active.session.execute("layer.newNull", json!({})).unwrap();
        }
        let (_tx, rx) = std::sync::mpsc::channel();
        let (tx, replies) = std::sync::mpsc::channel();
        active.link = Some(Link { rx, tx });
        ACTIVE.with(|slot| *slot.borrow_mut() = Some(active));
        finish_host("failed script".into(), "failed script".into(), true);
        let reply = replies.recv().unwrap();
        assert!(reply.outcome.error.is_some());
        let mut session = reply.session.into_session();
        assert_eq!(session.active_comp().unwrap().layers.len(), 4);
        session.undo();
        assert_eq!(session.project, before, "partial script edits undo as one group");
        session.undo();
        assert_eq!(session.project.comps().count(), 0, "history from before the group survives");
    }

    #[test]
    fn a_disconnected_script_host_returns_the_actual_session_and_history() {
        for edited in [false, true] {
            let mut session = Session::default();
            crate::install(&mut session);
            session.prefs.general.undo_levels = 2;
            session.execute("comp.new", json!({"name": "Before", "width": 64, "height": 64})).unwrap();
            let before = session.project.clone();
            let services = session.services.clone();
            let recovery = Recovery::default();
            let (tx, to_host) = std::sync::mpsc::channel();
            let (from_host, rx) = std::sync::mpsc::channel();
            let host = new_host_id();
            let thread = std::thread::spawn(move || {
                let ToHost::Start(parcel) = to_host.recv().unwrap() else { panic!("expected start") };
                let mut active = Active::new(parcel, "failed script", host);
                if edited {
                    active.groups.push((
                        "Partial script".into(),
                        active.session.project.clone(),
                        active.session.history.clone(),
                        active.session.saved_baseline_generation,
                    ));
                    for _ in 0..4 {
                        active.session.execute("layer.newNull", json!({"name": "During script"})).unwrap();
                    }
                }
                // Disconnect first: receive must wait for the parcel's unwind before recovery.
                drop(from_host);
                panic!("injected script host failure");
            });
            tx.send(ToHost::Start(SessionParcel::handoff(&mut session, &recovery))).ok().unwrap();
            let result = receive(&mut session, host, HostEnd { tx, rx, next_due: None, epoch: 0, source_map: None, recovery, thread });
            assert!(result.error.is_some());
            assert!(std::sync::Arc::ptr_eq(&session.services, &services), "host services survive too");
            assert!(session.script.is_some());
            if edited {
                assert_eq!(session.active_comp().unwrap().layers.len(), 4, "partial script edits survive");
                session.undo();
            }
            assert_eq!(session.project, before, "the project and its prior undo history survive");
            session.undo();
            assert_eq!(session.project.comps().count(), 0, "pre-script undo history remains usable");
        }
    }
}
