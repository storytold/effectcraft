//! The helper side of the protocol: [`serve`] answers EffectCraft's requests with any set of
//! [`EffectPlugin`]s, so a helper program only has to provide its effects ([`Provider`]).
//! The fake helper in the tests and the OpenFX helper both use it.
//!
//! During a render the plug-in's [`PluginHost`] calls become requests to EffectCraft
//! ([`Reply::InputAt`], ...). While a helper waits for the answer, EffectCraft may send a nested
//! [`Request::Render`] (an effect of this helper further up the same layer's stack); it is
//! served right away, on the same stack, before the wait goes on.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::sync::Arc;

use effectcraft_effects::plugin::{EffectPlugin, PluginFrame, PluginHost, PluginImage, PluginManifest, PluginParamKind, PluginParams};

use crate::frames::Exchange;
use crate::protocol::{ImageRef, MAX_LINE, PROTOCOL_VERSION, PresetEffect, PresetTarget, RemoteEffect, RenderRequest, Reply, Request, reply_line};

/// How deep nested renders may go.
const MAX_DEPTH: u32 = 16;

/// What a helper program offers.
pub trait Provider {
    /// The helper's display name (`OpenFX`).
    fn name(&self) -> String;
    /// The helper's own version.
    fn version(&self) -> String {
        String::new()
    }
    /// File extensions [`Provider::load`] accepts (`["ofx"]`).
    fn loads(&self) -> Vec<String> {
        vec![]
    }
    /// The effects available at start-up, and errors worth reporting.
    fn effects(&mut self) -> (Vec<Arc<dyn EffectPlugin>>, Vec<String>);
    /// Load effects from a file or folder the user picked.
    fn load(&mut self, _path: &str) -> Result<(Vec<Arc<dyn EffectPlugin>>, Vec<String>), String> {
        Err("this helper does not load files".into())
    }
    /// Extensions of preset files the helper reads for its effects ([`Provider::preset_targets`]).
    fn presets(&self) -> Vec<String> {
        vec![]
    }
    /// For each of `paths`, the presets it holds for the helper's `effects`.
    fn preset_targets(&mut self, paths: &[String], _effects: &[&PluginManifest]) -> Vec<Vec<PresetTarget>> {
        vec![vec![]; paths.len()]
    }
    /// The effects preset `path` holds, with their values, and the values no parameter took.
    fn read_preset(
        &mut self,
        _path: &str,
        _pick: Option<&str>,
        _layer_size: [f64; 2],
        _effects: &[&PluginManifest],
    ) -> Result<(Vec<PresetEffect>, Vec<String>), String> {
        Err("this helper reads no presets".into())
    }
    /// Preset `path` as a whole EffectCraft preset (the `.ecpreset` JSON), for files that hold more
    /// than plug-in values; `None` leaves the file to [`Provider::read_preset`].
    fn read_whole_preset(&mut self, _path: &str, _layer_size: [f64; 2]) -> Option<Result<serde_json::Value, String>> {
        None
    }
    /// Whether EffectCraft should ask for padding before each render of `effect`.
    fn wants_padding(&self, _effect: &dyn EffectPlugin) -> bool {
        true
    }
    /// The effect instance is gone.
    fn destroy(&mut self, _instance: u64) {}
}

/// Serve requests on stdin / stdout until EffectCraft says `shutdown` or closes the pipe.
pub fn serve(provider: &mut dyn Provider) -> Result<(), String> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    serve_io(provider, stdin.lock(), stdout.lock())
}

/// [`serve`] on any reader / writer.
pub fn serve_io(provider: &mut dyn Provider, input: impl BufRead, output: impl Write) -> Result<(), String> {
    let mut s =
        Server { provider, input: Box::new(input), output: Box::new(output), exchange: None, buttons: false, effects: HashMap::new(), order: vec![], depth: 0 };
    loop {
        let Some(req) = s.next_request()? else { return Ok(()) };
        if matches!(req, Request::Shutdown) {
            return Ok(());
        }
        s.handle(req)?;
    }
}

struct Server<'p> {
    provider: &'p mut dyn Provider,
    input: Box<dyn BufRead + 'p>,
    output: Box<dyn Write + 'p>,
    exchange: Option<Exchange>,
    /// The host's hello said it knows buttons (see [`Request::Hello`]).
    buttons: bool,
    effects: HashMap<String, Arc<dyn EffectPlugin>>,
    /// Effect ids in the order they were described (presets of same-named effects go to the first).
    order: Vec<String>,
    depth: u32,
}

impl Server<'_> {
    /// The next request; `None` when the pipe closed.
    fn next_request(&mut self) -> Result<Option<Request>, String> {
        loop {
            let mut buf = vec![];
            let n = (&mut self.input).take(MAX_LINE).read_until(b'\n', &mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                return Ok(None);
            }
            let line = String::from_utf8_lossy(&buf);
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Request>(line.trim()) {
                Ok(r) => return Ok(Some(r)),
                Err(e) => self.send(&Reply::Error { message: format!("bad request: {e}") })?,
            }
        }
    }

    fn send(&mut self, r: &Reply) -> Result<(), String> {
        let line = reply_line(r)?;
        self.output.write_all(line.as_bytes()).and_then(|_| self.output.flush()).map_err(|e| e.to_string())
    }

    fn describe(&mut self, list: Vec<Arc<dyn EffectPlugin>>, errors: Vec<String>) -> Result<(), String> {
        let mut effects = vec![];
        for e in list {
            let manifest = e.manifest().clone();
            let mut sent = manifest.clone();
            if !self.buttons {
                // A button holds no values, so the others keep their places in `flat` / `texts`.
                sent.params.retain(|p| !matches!(p.kind, PluginParamKind::Button));
            }
            effects.push(RemoteEffect { padding: self.provider.wants_padding(e.as_ref()), manifest: sent });
            if self.effects.insert(manifest.id.clone(), e).is_none() {
                self.order.push(manifest.id);
            }
        }
        self.send(&Reply::Effects { effects, errors })
    }

    /// Answer one request (anything but `shutdown`).
    fn handle(&mut self, req: Request) -> Result<(), String> {
        match req {
            Request::Hello { version, frames, buttons } => {
                self.buttons = buttons;
                if version != PROTOCOL_VERSION {
                    return self.send(&Reply::Error { message: format!("this helper speaks protocol {PROTOCOL_VERSION}, not {version}") });
                }
                match Exchange::open(Path::new(&frames)) {
                    Ok(x) => self.exchange = Some(x),
                    Err(e) => return self.send(&Reply::Error { message: format!("can't open the frame exchange file: {e}") }),
                }
                let (name, helper_version, loads, presets) = (self.provider.name(), self.provider.version(), self.provider.loads(), self.provider.presets());
                self.send(&Reply::Hello { version: PROTOCOL_VERSION, name, helper_version, loads, presets })
            }
            Request::Describe => {
                let (list, errors) = self.provider.effects();
                self.describe(list, errors)
            }
            Request::Load { path } => match self.provider.load(&path) {
                Ok((list, errors)) => self.describe(list, errors),
                Err(message) => self.send(&Reply::Error { message }),
            },
            Request::Padding { effect, instance, time, scale, layer_size, flat, texts } => {
                let Some(e) = self.effects.get(&effect).cloned() else {
                    return self.send(&Reply::Error { message: format!("unknown effect `{effect}`") });
                };
                let params = PluginParams { manifest: e.manifest(), flat: &flat, texts: &texts };
                let pixels = e.padding(&params, time, scale, layer_size, instance);
                self.send(&Reply::Padding { pixels })
            }
            Request::Render(r) => match self.render(&r) {
                Ok(()) => {
                    let varies = self.effects.get(&r.effect).is_some_and(|e| e.reads_other_times());
                    self.send(&Reply::Done { varies })
                }
                Err(message) => self.send(&Reply::Error { message }),
            },
            Request::Destroy { instance } => {
                self.provider.destroy(instance);
                Ok(())
            }
            Request::Press { effect, instance, param, time, layer_size, flat, texts } => {
                let Some(e) = self.effects.get(&effect).cloned() else {
                    return self.send(&Reply::Error { message: format!("unknown effect `{effect}`") });
                };
                let params = PluginParams { manifest: e.manifest(), flat: &flat, texts: &texts };
                match e.press(&param, &params, time, layer_size, instance) {
                    Ok(changes) => self.send(&Reply::Changes { changes }),
                    Err(message) => self.send(&Reply::Error { message }),
                }
            }
            Request::Changes { effect, instance } => {
                let Some(e) = self.effects.get(&effect).cloned() else { return self.send(&Reply::Changes { changes: vec![] }) };
                // No render is running: the host's answers (the layer at other times) come back
                // the way a render's do; the rest of this stand-in request is unused.
                let req = RenderRequest {
                    effect,
                    instance,
                    time: 0.0,
                    frame: ImageRef { offset: 0, width: 0, height: 0, origin: [0.0; 2], scale: 1.0 },
                    layer_size: [0.0; 2],
                    flat: vec![],
                    texts: vec![],
                    key_times: Default::default(),
                    // shortcut: a common rate, not the comp's (not part of `Changes`); 0 would divide by zero in a window's frame steps. Send the comp's rate if a window needs it exactly.
                    frame_rate: 30.0,
                    frame_range: None,
                    params_static: false,
                    bit_depth: None,
                };
                let changes = {
                    let host = Callbacks { server: RefCell::new(&mut *self), req: &req };
                    e.changes_with(instance, &host)
                };
                self.send(&Reply::Changes { changes })
            }
            Request::PresetTargets { paths } => {
                let effects: Vec<&PluginManifest> = self.order.iter().filter_map(|id| self.effects.get(id)).map(|e| e.manifest()).collect();
                let targets = self.provider.preset_targets(&paths, &effects);
                self.send(&Reply::PresetTargets { targets })
            }
            Request::ReadPreset { path, pick, layer_size } => {
                if let Some(whole) = self.provider.read_whole_preset(&path, layer_size) {
                    return match whole {
                        Ok(preset) => self.send(&Reply::Preset { effects: vec![], skipped: vec![], preset: Some(preset) }),
                        Err(message) => self.send(&Reply::Error { message }),
                    };
                }
                let effects: Vec<&PluginManifest> = self.order.iter().filter_map(|id| self.effects.get(id)).map(|e| e.manifest()).collect();
                match self.provider.read_preset(&path, pick.as_deref(), layer_size, &effects) {
                    Ok((effects, skipped)) => self.send(&Reply::Preset { effects, skipped, preset: None }),
                    Err(message) => self.send(&Reply::Error { message }),
                }
            }
            Request::Ping => self.send(&Reply::Pong),
            Request::Image { .. } | Request::Params { .. } => self.send(&Reply::Error { message: "no callback is waiting for an answer".into() }),
            Request::Shutdown => Ok(()),
        }
    }

    fn render(&mut self, r: &RenderRequest) -> Result<(), String> {
        let e = self.effects.get(&r.effect).cloned().ok_or_else(|| format!("unknown effect `{}`", r.effect))?;
        if self.depth >= MAX_DEPTH {
            return Err("renders nested too deeply".into());
        }
        let started = std::time::Instant::now();
        let exchange = self.exchange.as_mut().ok_or("no frame exchange file (hello first)")?;
        // The plug-in renders straight into the shared mapping; a copy only where it can't be mapped.
        let mut mapped = exchange.take_frame(&r.frame);
        let mut copied = Vec::new();
        let pixels = match &mut mapped {
            Some(m) => m.pixels(),
            None => {
                copied = exchange.read(&r.frame)?;
                &mut copied[..]
            }
        };
        let read = started.elapsed();
        let params = PluginParams { manifest: e.manifest(), flat: &r.flat, texts: &r.texts };
        let mut frame =
            PluginFrame { width: r.frame.width, height: r.frame.height, pixels, scale: r.frame.scale, origin: r.frame.origin, layer_size: r.layer_size };
        self.depth += 1;
        let result = {
            let host = Callbacks { server: RefCell::new(&mut *self), req: r };
            e.render_v2(&mut frame, &params, r.time, &host)
        };
        self.depth = self.depth.saturating_sub(1);
        let rendered = started.elapsed();
        let exchange = self.exchange.as_mut().ok_or("no frame exchange file")?;
        match mapped {
            Some(m) => exchange.put_back(m),
            None if result.is_ok() => exchange.write(&r.frame, &copied)?,
            None => {}
        }
        result?;
        log::debug!(
            "helper render `{}` {}x{}: read frame {} ms, effect {} ms, write frame {} ms",
            r.effect,
            r.frame.width,
            r.frame.height,
            read.as_millis(),
            (rendered - read).as_millis(),
            (started.elapsed() - rendered).as_millis()
        );
        Ok(())
    }

    /// Ask EffectCraft something during a render and wait for the answer, serving nested
    /// requests meanwhile.
    fn ask(&mut self, q: &Reply) -> Result<Request, String> {
        self.send(q)?;
        loop {
            let req = self.next_request()?.ok_or("EffectCraft closed the pipe")?;
            match req {
                Request::Image { .. } | Request::Params { .. } => return Ok(req),
                Request::Shutdown => return Err("EffectCraft asked the helper to shut down".into()),
                other => self.handle(other)?,
            }
        }
    }

    fn image(&mut self, q: &Reply) -> Option<PluginImage> {
        let Ok(Request::Image { image: Some(at) }) = self.ask(q) else { return None };
        self.read_image(&at)
    }

    fn read_image(&mut self, at: &ImageRef) -> Option<PluginImage> {
        let pixels = self.exchange.as_mut()?.read(at).ok()?;
        Some(PluginImage { width: at.width, height: at.height, pixels, origin: at.origin, scale: at.scale })
    }
}

/// The [`PluginHost`] a helper's plug-in renders with: questions go back to EffectCraft.
struct Callbacks<'a, 'p> {
    server: RefCell<&'a mut Server<'p>>,
    req: &'a RenderRequest,
}

impl PluginHost for Callbacks<'_, '_> {
    fn input_at(&self, layer_time: f64) -> Option<PluginImage> {
        self.server.try_borrow_mut().ok()?.image(&Reply::InputAt { time: layer_time })
    }
    fn layer_input(&self, param_id: &str, layer_time: f64) -> Option<PluginImage> {
        self.server.try_borrow_mut().ok()?.image(&Reply::LayerInput { param: param_id.to_string(), time: layer_time })
    }
    fn params_at(&self, layer_time: f64) -> Option<(Vec<f64>, Vec<String>)> {
        match self.server.try_borrow_mut().ok()?.ask(&Reply::ParamsAt { time: layer_time, texts_known: true }) {
            Ok(Request::Params { values: Some((flat, mut texts)), same_texts }) => {
                for i in same_texts {
                    *texts.get_mut(i)? = self.req.texts.get(i)?.clone();
                }
                Some((flat, texts))
            }
            _ => None,
        }
    }
    fn param_key_times(&self, id: &str) -> Vec<f64> {
        self.req.key_times.get(id).cloned().unwrap_or_default()
    }
    fn params_static(&self) -> bool {
        self.req.params_static
    }
    fn bit_depth(&self) -> u32 {
        self.req.bit_depth.unwrap_or(32)
    }

    fn frame_rate(&self) -> f64 {
        self.req.frame_rate
    }
    fn time(&self) -> f64 {
        self.req.time
    }
    fn instance_key(&self) -> u64 {
        self.req.instance
    }
    fn frame_range(&self) -> Option<(f64, f64)> {
        self.req.frame_range
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fx(PluginManifest);
    impl EffectPlugin for Fx {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
        fn render(&self, _frame: &mut PluginFrame, _params: &PluginParams, _time: f64) -> Result<(), String> {
            Ok(())
        }
    }

    struct WithButton;
    impl Provider for WithButton {
        fn name(&self) -> String {
            "test".into()
        }
        fn effects(&mut self) -> (Vec<Arc<dyn EffectPlugin>>, Vec<String>) {
            let params = serde_json::json!([{"id": "a", "name": "A", "type": "text"}, {"id": "go", "name": "Go", "type": "button"}, {"id": "b", "name": "B", "type": "text"}]);
            let m = serde_json::json!({"api": 2, "id": "org.test.press", "name": "Press", "category": "Test", "params": params});
            (vec![Arc::new(Fx(serde_json::from_value(m).unwrap()))], vec![])
        }
    }

    /// The parameter ids the helper describes after a hello with or without `buttons`.
    fn described(buttons: bool) -> Vec<String> {
        let x = Exchange::create().unwrap();
        let hello = Request::Hello { version: PROTOCOL_VERSION, frames: x.path().to_string_lossy().into(), buttons };
        let input = crate::protocol::request_line(&hello).unwrap() + &crate::protocol::request_line(&Request::Describe).unwrap();
        let mut out = vec![];
        serve_io(&mut WithButton, input.as_bytes(), &mut out).unwrap();
        let effects = String::from_utf8(out).unwrap().lines().find_map(|l| match crate::protocol::parse_reply(l) {
            Some(Ok(Reply::Effects { effects, .. })) => Some(effects),
            _ => None,
        });
        effects.unwrap()[0].manifest.params.iter().map(|p| p.id.clone()).collect()
    }

    #[test]
    fn an_older_effectcraft_gets_the_effects_without_their_buttons() {
        assert_eq!(described(false), ["a", "b"]);
        assert_eq!(described(true), ["a", "go", "b"]);
    }
}
