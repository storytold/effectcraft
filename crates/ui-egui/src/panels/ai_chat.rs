//! Window ▸ AI Chat: chat with a local model or agents exposed by a local bridge.
//!
//! This panel connects only to loopback addresses over plain HTTP. A separately configured
//! bridge can reach remote services while keeping their credentials out of the app.
//! Requests run on a worker thread and are polled every frame so the interface stays responsive.

use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use craft_behavior::EditEvent;
use craft_ui::contract::{Bind, Entry, Show as _};
use craft_ui::pickers::ComboBox;
use egui::{Align2, Rect, Sense, pos2, vec2};
use serde::{Deserialize, Serialize};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Value, json};

use crate::EffectcraftApp;
use crate::a11y;
use crate::i18n::tr;
use crate::theme::Tokens;
use crate::widgets;

/// One line of the transcript.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
    /// `you`, `ai`, `error` or `info`.
    pub kind: String,
    pub text: String,
}

/// One message of the conversation sent to an agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// `user`, `assistant` or `system`.
    pub role: String,
    pub content: String,
}

/// An agent the bridge reported (`GET /agents`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub note: String,
}

/// The conversation history the panel keeps and sends: the most recent turns. A new turn drops
/// the oldest ones, so a long session cannot grow memory and request size without bound.
const MAX_HISTORY_TURNS: usize = 50;

/// In-memory AI Chat state, excluded from the parent UI state's serialization.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiChat {
    pub input: String,
    pub lines: Vec<Line>,
    pub history: Vec<Message>,
    /// The bridge's agents, last fetched.
    pub agents: Vec<Agent>,
    /// The conversation's own status (asking, ready, the last error) — never the bridge lookup's.
    pub status: String,
    /// The bridge lookup's status; shown only while the conversation itself has nothing to say.
    pub bridge_status: String,
}

impl AiChat {
    fn push(&mut self, kind: &str, text: &str) {
        self.lines.push(Line { kind: kind.into(), text: text.to_string() });
        if self.lines.len() > 500 {
            let extra = self.lines.len() - 500;
            self.lines.drain(..extra);
        }
    }

    /// Add a message to the conversation, keeping only the most recent [`MAX_HISTORY_TURNS`] turns.
    fn record(&mut self, message: Message) {
        self.history.push(message);
        let extra = self.history.len().saturating_sub(MAX_HISTORY_TURNS);
        self.history.drain(..extra);
    }

    /// Start a turn: the user's message joins the conversation uncapped, and the request carries
    /// the system prompt plus the most recent [`MAX_HISTORY_TURNS`] turns. Older turns are evicted
    /// only when a reply is recorded, so a failed request cannot erase committed history.
    fn begin_turn(&mut self, text: String, system_prompt: &str) -> Vec<Message> {
        self.history.push(Message { role: "user".into(), content: text });
        let start = self.history.len().saturating_sub(MAX_HISTORY_TURNS);
        let mut messages = Vec::with_capacity(self.history.len() - start + 1);
        messages.push(Message { role: "system".into(), content: system_prompt.to_string() });
        messages.extend(self.history[start..].iter().cloned());
        messages
    }

    /// Drop the pending turn after a failed request, so a retry doesn't duplicate it.
    fn fail_turn(&mut self) {
        self.history.pop();
    }
}

/// A finished model request: the reply text and the id of the model that answered it.
pub struct Reply {
    pub agent: String,
    pub result: Result<(String, Option<String>), String>,
}

/// Worker threads behind the panel (not serialized; lives on the app).
#[derive(Default)]
pub struct Runtime {
    reply: Option<Receiver<Reply>>,
    agents: Option<Receiver<Result<Vec<Agent>, String>>>,
    pub busy: bool,
    fetched: bool,
}

/// Validate an HTTP endpoint and return its authority, including its required port.
/// Address resolution and loopback enforcement happen at the connection boundary.
pub fn host_of(url: &str) -> Result<&str, String> {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("endpoint must not contain whitespace or control characters".into());
    }
    let authority = if let Some((scheme, rest)) = url.split_once("://") {
        if !scheme.eq_ignore_ascii_case("http") {
            return Err("unsupported endpoint scheme: only plain HTTP is supported (no HTTPS)".into());
        }
        rest
    } else {
        url
    };
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty() || authority.contains(['@', '/', '\\', '?', '#', '%']) {
        return Err("endpoint must be a host and port, without userinfo, path, query or fragment".into());
    }
    let port = if let Some(rest) = authority.strip_prefix('[') {
        let (ip, port) = rest.split_once("]:").ok_or("IPv6 endpoints require [address]:port")?;
        ip.parse::<std::net::Ipv6Addr>().map_err(|_| "invalid IPv6 endpoint address")?;
        port
    } else {
        let (host, port) = authority.rsplit_once(':').ok_or("endpoint requires an explicit port")?;
        if host.is_empty()
            || host.len() > 253
            || !host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return Err("invalid endpoint hostname or IPv4 address".into());
        }
        port
    };
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().ok().filter(|p| *p != 0).is_none() {
        return Err("endpoint port must be between 1 and 65535".into());
    }
    Ok(authority)
}

#[cfg(not(target_arch = "wasm32"))]
mod http {
    //! One HTTP/1.1 request to a local server, over `std::net` — the app has no HTTP client
    //! dependency. Only loopback destinations are allowed; TLS belongs to the bridge.

    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
    use std::time::{Duration, Instant};

    /// The largest response body the client accepts; larger responses fail mid-read.
    pub(super) const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
    /// Room for the response head and chunked framing inside the read buffer.
    const WIRE_SLACK: usize = 64 * 1024;

    pub(super) fn validate_addresses(addresses: &[SocketAddr]) -> Result<(), String> {
        if addresses.is_empty() {
            return Err("endpoint resolved to no addresses".into());
        }
        if addresses.iter().any(|addr| !addr.ip().is_loopback()) {
            return Err("endpoint must resolve only to loopback addresses".into());
        }
        Ok(())
    }

    /// A response being read from `s`: bytes arrive in whatever chunks the peer sends, and the
    /// framing methods below consume them in order. `fill` is the only place that waits, so the
    /// deadline and the size cap bound every wait.
    struct Wire<'s> {
        s: &'s mut TcpStream,
        buf: Vec<u8>,
        /// How much of `buf` the framing has consumed; compacted on the next fill.
        at: usize,
        deadline: Instant,
    }

    impl<'s> Wire<'s> {
        fn new(s: &'s mut TcpStream, deadline: Instant) -> Wire<'s> {
            Self { s, buf: Vec::new(), at: 0, deadline }
        }

        /// The bytes read but not yet consumed.
        fn pending(&self) -> &[u8] {
            &self.buf[self.at..]
        }

        /// Pull more bytes from the socket, within the deadline and the size cap; `Ok(0)` is the
        /// peer closing the connection.
        fn fill(&mut self, host: &str) -> Result<usize, String> {
            // Drop what the framing already consumed so the cap bounds the live response, not its history.
            if self.at > 0 {
                self.buf.drain(..self.at);
                self.at = 0;
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("request to {host} timed out"));
            }
            let _ = self.s.set_read_timeout(Some(left));
            let mut chunk = [0u8; 8192];
            match self.s.read(&mut chunk) {
                Ok(0) => Ok(0),
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    if self.buf.len() > MAX_BODY_BYTES + WIRE_SLACK {
                        return Err("response too large".into());
                    }
                    Ok(n)
                }
                Err(_) => Err(format!("request to {host} timed out")),
            }
        }

        /// Wait until at least `n` unconsumed bytes are buffered.
        fn need(&mut self, n: usize, host: &str) -> Result<(), String> {
            while self.pending().len() < n {
                if self.fill(host)? == 0 {
                    return Err(format!("connection to {host} closed mid-response"));
                }
            }
            Ok(())
        }

        /// Consume a CRLF-terminated line, without its CRLF.
        fn line(&mut self, host: &str) -> Result<String, String> {
            loop {
                if let Some(end) = self.pending().windows(2).position(|w| w == b"\r\n") {
                    let line = String::from_utf8_lossy(&self.buf[self.at..self.at + end]).into_owned();
                    self.at += end + 2;
                    return Ok(line);
                }
                if self.fill(host)? == 0 {
                    return Err(format!("connection to {host} closed mid-response"));
                }
            }
        }

        /// Consume exactly `n` bytes into `out`.
        fn take(&mut self, n: usize, out: &mut Vec<u8>, host: &str) -> Result<(), String> {
            self.need(n, host)?;
            let end = self.at + n;
            out.extend_from_slice(&self.buf[self.at..end]);
            self.at = end;
            Ok(())
        }

        /// Consume exactly `n` framing bytes (a chunk's trailing CRLF).
        fn skip(&mut self, n: usize, host: &str) -> Result<(), String> {
            self.need(n, host)?;
            self.at += n;
            Ok(())
        }

        /// Consume the head, through its blank line.
        fn head(&mut self, host: &str) -> Result<String, String> {
            loop {
                if let Some(end) = self.pending().windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&self.buf[self.at..self.at + end + 4]).into_owned();
                    self.at += end + 4;
                    return Ok(head);
                }
                if self.fill(host)? == 0 {
                    return Err(format!("no HTTP response from {host}"));
                }
            }
        }

        /// Decode `Transfer-Encoding: chunked` into `out`, stopping at the zero-size chunk.
        fn chunked(&mut self, out: &mut Vec<u8>, host: &str) -> Result<(), String> {
            loop {
                let size =
                    usize::from_str_radix(self.line(host)?.split(';').next().unwrap_or("").trim(), 16).map_err(|_| format!("bad chunk size from {host}"))?;
                if size == 0 {
                    return Ok(());
                }
                if out.len() + size > MAX_BODY_BYTES {
                    return Err("response too large".into());
                }
                self.take(size, out, host)?;
                self.skip(2, host)?;
            }
        }

        /// Consume everything until the peer closes (a response with neither framing).
        fn take_rest(&mut self, out: &mut Vec<u8>, host: &str) -> Result<(), String> {
            loop {
                out.extend_from_slice(self.pending());
                self.at = self.buf.len();
                if out.len() > MAX_BODY_BYTES {
                    return Err("response too large".into());
                }
                if self.fill(host)? == 0 {
                    return Ok(());
                }
            }
        }
    }

    /// One request/response exchange. `timeout` bounds the whole exchange — connect, write, read —
    /// so a peer that trickles bytes cannot hold the panel's Send button busy past it. The body is
    /// read to its framing: `Content-Length`, chunked transfer, or the connection's end.
    pub fn json(endpoint: &str, method: &str, path: &str, body: Option<&str>, timeout: Duration) -> Result<serde_json::Value, String> {
        let host = super::host_of(endpoint)?;
        if !matches!(method, "GET" | "POST") || !matches!(path, "/chat" | "/api/chat" | "/agents") {
            return Err("unsupported local API request".into());
        }
        let deadline = Instant::now() + timeout;
        let addresses: Vec<SocketAddr> = host.to_socket_addrs().map_err(|e| format!("bad address `{host}`: {e}"))?.collect();
        validate_addresses(&addresses)?;
        // Validate the entire resolution before connecting, and never resolve again when connecting.
        // Try both families so localhost works when the server listens on only IPv4 or IPv6.
        let mut connection = Err("no reachable loopback address".to_string());
        for addr in addresses {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("request to {host} timed out"));
            }
            connection = TcpStream::connect_timeout(&addr, left).map_err(|e| format!("cannot reach {host} ({e})"));
            if connection.is_ok() {
                break;
            }
        }
        let mut s = connection?;
        let _ = s.set_write_timeout(Some(deadline.saturating_duration_since(Instant::now())));
        let body = body.unwrap_or("");
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).and_then(|_| s.write_all(body.as_bytes())).map_err(|_| format!("request to {host} timed out"))?;
        let mut wire = Wire::new(&mut s, deadline);
        let head = wire.head(host)?;
        let status: u32 = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        let header = |name: &str| {
            head.lines().skip(1).find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_ascii_lowercase())
            })
        };
        let mut raw = Vec::new();
        if header("Transfer-Encoding").is_some_and(|v| v.contains("chunked")) {
            wire.chunked(&mut raw, host)?;
        } else if let Some(n) = header("Content-Length").and_then(|v| v.parse::<usize>().ok()) {
            if n > MAX_BODY_BYTES {
                return Err("response too large".into());
            }
            wire.take(n, &mut raw, host)?;
        } else {
            // No framing: the body runs to the connection's end (`Connection: close`).
            wire.take_rest(&mut raw, host)?;
        }
        // The status is read before the body is parsed, so an HTML error page reports the real
        // HTTP failure instead of "bad JSON".
        let body = String::from_utf8_lossy(&raw).into_owned();
        let parsed = serde_json::from_str::<serde_json::Value>(&body);
        if status != 200 {
            let detail = parsed.as_ref().ok().and_then(|v| v.get("error")).and_then(serde_json::Value::as_str).map_or_else(|| excerpt(&body), str::to_string);
            return Err(format!("{detail} (HTTP {status})"));
        }
        parsed.map_err(|e| format!("bad JSON from {host}: {e}"))
    }

    /// A short, single-line glimpse of a non-JSON error body, so the status line can show what the
    /// server actually said.
    pub(super) fn excerpt(body: &str) -> String {
        let mut out = body.split_whitespace().collect::<Vec<_>>().join(" ");
        if out.len() > 120 {
            let mut end = 120;
            while !out.is_char_boundary(end) {
                end -= 1;
            }
            out.truncate(end);
        }
        out
    }
}
/// One chat request; `ollama` talks to the local model, anything else to the bridge. The reply
/// carries the id of the model that answered (the bridge resolves `aiChat.agentModel`). Agent and
/// model preferences are trimmed here, the same way the picker and Settings display them.
#[cfg(not(target_arch = "wasm32"))]
fn request(agent: &str, messages: &[Message], prefs: &effectcraft_engine::prefs::AiChatPrefs) -> Result<(String, Option<String>), String> {
    let msgs: Vec<Value> = messages.iter().map(|m| json!({"role": m.role, "content": m.content})).collect();
    if agent == "ollama" || agent.is_empty() {
        let model = prefs.model.trim();
        if model.is_empty() {
            return Err("Configure an installed model in Settings ▸ AI Chat ▸ Ollama Model before sending.".into());
        }
        let body = json!({"model": model, "stream": false, "messages": msgs}).to_string();
        let v = http::json(&prefs.ollama_url, "POST", "/api/chat", Some(&body), Duration::from_secs(300))?;
        let reply = v.get("message").and_then(|m| m.get("content")).and_then(Value::as_str).unwrap_or_default();
        Ok((if reply.is_empty() { "(empty reply)".into() } else { reply.to_string() }, Some(model.to_string())))
    } else {
        let mut body = json!({"agent": agent, "messages": msgs});
        let model = prefs.agent_model.trim();
        if !model.is_empty() {
            body["model"] = json!(model);
        }
        let v = http::json(&prefs.bridge_url, "POST", "/chat", Some(&body.to_string()), Duration::from_secs(600))?;
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            return Err(e.to_string());
        }
        let reply = v.get("reply").and_then(Value::as_str).unwrap_or("(empty reply)").to_string();
        let answered = v.get("model").and_then(Value::as_str).map(str::to_string);
        Ok((reply, answered))
    }
}

/// Send the input as the next message (spawns a worker thread).
pub fn send(app: &mut EffectcraftApp, ctx: &egui::Context) {
    #[cfg(target_arch = "wasm32")]
    let _ = ctx;
    let text = app.ui.ai_chat.input.trim().to_string();
    if text.is_empty() || app.ai_chat.busy {
        return;
    }
    let prefs = app.session.prefs.ai_chat.clone();
    let agent = agent_pref(app);
    let chat = &mut app.ui.ai_chat;
    chat.input.clear();
    chat.push("you", &text);
    chat.status = format!("{} {agent} …", tr("asking"));
    let messages = chat.begin_turn(text, &prefs.system_prompt);

    if cfg!(target_arch = "wasm32") {
        chat.push("error", "The browser build can't reach local servers; the AI Chat panel runs in the desktop app.");
        chat.status = "not available in the browser".into();
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        app.ai_chat.reply = Some(rx);
        app.ai_chat.busy = true;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = request(&agent, &messages, &prefs);
            let _ = tx.send(Reply { agent, result });
            ctx.request_repaint();
        });
    }
}

/// Fetch the bridge's agent list (spawns a worker thread).
pub fn fetch_agents(app: &mut EffectcraftApp, ctx: &egui::Context) {
    #[cfg(target_arch = "wasm32")]
    let _ = ctx;
    if cfg!(target_arch = "wasm32") {
        app.ui.ai_chat.status = "the bridge runs beside the desktop app".into();
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if app.ai_chat.agents.is_some() {
            return;
        }
        let url = app.session.prefs.ai_chat.bridge_url.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        app.ai_chat.agents = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = http::json(&url, "GET", "/agents", None, Duration::from_secs(3))
                .map(|v| v.get("agents").and_then(Value::as_array).cloned().unwrap_or_default())
                .map(|list| list.iter().filter_map(|a| serde_json::from_value::<Agent>(a.clone()).ok()).collect::<Vec<_>>());
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }
}

/// Collect finished worker replies (called every frame).
pub fn poll(app: &mut EffectcraftApp, ctx: &egui::Context) {
    if let Some(rx) = &app.ai_chat.reply {
        match rx.try_recv() {
            Ok(r) => {
                app.ai_chat.reply = None;
                app.ai_chat.busy = false;
                let chat = &mut app.ui.ai_chat;
                match r.result {
                    Ok((text, model)) => {
                        chat.push("ai", &text);
                        chat.record(Message { role: "assistant".into(), content: text });
                        chat.status = match model {
                            Some(m) if !m.is_empty() => format!("ready · {m}"),
                            _ => "ready".into(),
                        };
                    }
                    Err(e) => {
                        chat.fail_turn();
                        chat.push("error", &e);
                        chat.status = format!("error: {e}");
                    }
                }
            }
            Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(150)),
            Err(TryRecvError::Disconnected) => {
                app.ai_chat.reply = None;
                app.ai_chat.busy = false;
                let chat = &mut app.ui.ai_chat;
                // The worker died before answering: the pending turn doesn't stay in the
                // conversation (the Err path drops it too), and the transcript says what happened.
                chat.fail_turn();
                chat.push("error", "the request thread stopped");
                chat.status = "the request thread stopped".into();
            }
        }
    }
    if let Some(rx) = &app.ai_chat.agents {
        match rx.try_recv() {
            Ok(Ok(list)) => {
                app.ai_chat.agents = None;
                let n = list.len();
                app.ui.ai_chat.agents = list;
                // Discovery status is kept apart from the chat's own status, so a failed optional
                // bridge lookup cannot replace a successful direct-model outcome.
                app.ui.ai_chat.bridge_status = format!("{}: {n}", tr("bridge agents"));
            }
            Ok(Err(e)) => {
                app.ai_chat.agents = None;
                app.ui.ai_chat.bridge_status = format!("{} ({e})", tr("bridge unavailable — check your local bridge"));
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => app.ai_chat.agents = None,
        }
    }
}

/// The agent the panel talks to: the pref, or `ollama` when it is empty.
fn agent_pref(app: &EffectcraftApp) -> String {
    let a = app.session.prefs.ai_chat.agent.trim();
    if a.is_empty() { "ollama".to_string() } else { a.to_string() }
}

/// The top bar: the agent picker and Refresh. The picker is the `aiChat.agent` pref as a
/// craft-ui combo box — the text is the value, and each listed agent a quick way to type its id —
/// so the panel and the Settings page edit one source of truth.
fn top_bar(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let bar_h = 26.0;
    let top = Rect::from_min_size(rect.min, vec2(rect.width(), bar_h));
    let options: Vec<Entry<String>> = std::iter::once(Entry::new("ollama".to_owned(), tr("Ollama (direct)")))
        .chain(app.ui.ai_chat.agents.iter().map(|a| {
            // A bridge may report an agent with an empty label; its id keeps the picker legible.
            let name = if a.label.trim().is_empty() { a.id.clone() } else { a.label.clone() };
            let label = if a.ready { name } else { format!("{name} — {}", tr("not ready")) };
            Entry::new(a.id.clone(), label)
        }))
        .collect();
    let selected = agent_pref(app);
    let mut landed: Option<String> = None;
    let mut refresh = false;
    let mut combo_rect = Rect::ZERO;
    {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(top));
        child.horizontal(|ui| {
            ui.label(tr("Agent:"));
            let out = ComboBox::new(tr("Agent"), Bind::given(selected), &options).show(ui);
            combo_rect = out.edit.response.rect;
            for event in out.edit.events.iter() {
                if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event {
                    landed = Some(after.clone());
                }
            }
            let refresh_resp = ui.button(tr("Refresh"));
            app.auto.add_response("aiChat.refresh", &refresh_resp, "Refresh");
            if refresh_resp.clicked() {
                refresh = true;
            }
        });
    }
    app.auto.add("aiChat.agent", combo_rect, "AI Chat agent");
    if let Some(id) = landed {
        // The `aiChat.agent` pref is the single source of truth (the Settings page edits it too).
        let ctx = ui.ctx().clone();
        let _ = crate::menus::invoke(app, &ctx, "prefs.set", serde_json::json!({"key": "aiChat.agent", "value": id}));
    }
    if refresh {
        let ctx = ui.ctx().clone();
        fetch_agents(app, &ctx);
    }
}

/// The transcript, newest at the bottom.
fn transcript(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect, top_max_y: f32, body_max_y: f32) {
    let body = Rect::from_min_max(pos2(rect.min.x, top_max_y + 2.0), pos2(rect.max.x, body_max_y));
    {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
        egui::ScrollArea::vertical().id_salt("ai-chat-log").auto_shrink([false, false]).stick_to_bottom(true).show(&mut child, |ui| {
            if app.ui.ai_chat.lines.is_empty() {
                ui.add_space(6.0);
                ui.weak(tr("Ask a local model about your project. Configure a local bridge to reach additional agents."));
            }
            let t = app.tokens;
            for l in &app.ui.ai_chat.lines {
                let color = match l.kind.as_str() {
                    "you" => t.text_faint,
                    "error" => t.danger,
                    _ => t.text,
                };
                ui.colored_label(color, &l.text);
                ui.add_space(3.0);
            }
        });
    }
    // The transcript is painted text; a screen reader gets the same lines as a log.
    let lines: Vec<&str> = app.ui.ai_chat.lines.iter().map(|l| l.text.as_str()).collect();
    a11y::log(ui, egui::Id::unique("ai-chat-transcript"), body, tr("AI Chat transcript"), &lines.join("\n"));
    app.auto.add("aiChat.transcript", body, "AI Chat transcript");
}

/// The message input; ⌘/Ctrl+Enter sends.
fn input_area(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect, in_min_y: f32) -> bool {
    let t = app.tokens;
    let input_h = 60.0;
    let in_rect = Rect::from_min_size(pos2(rect.min.x + 4.0, in_min_y), vec2(rect.width() - 8.0, input_h - 6.0));
    let mut send_now = false;
    {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(in_rect));
        let te = egui::TextEdit::multiline(&mut app.ui.ai_chat.input)
            // Id::unique hashes its source in this egui fork, so the id (and with it the input's
            // focus and cursor) is stable across frames.
            .id(egui::Id::unique("ai-chat-input"))
            .font(Tokens::ui(12.5))
            .desired_width(in_rect.width())
            .desired_rows(2)
            .hint_text(tr("Message… (⌘/Ctrl+Enter sends)"));
        let resp = child.add_sized(in_rect.size(), te);
        a11y::name(&resp, tr("Message… (⌘/Ctrl+Enter sends)"));
        widgets::focus_outline(ui, &resp, &t);
        if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.command) {
            send_now = true;
        }
    }
    app.auto.add("aiChat.input", in_rect, "AI Chat input");
    send_now
}

/// The status line and the Settings / Clear / Send buttons; `true` when Send was pressed.
fn bottom_bar(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect) -> bool {
    let t = app.tokens;
    let status_h = 26.0;
    let bar = Rect::from_min_size(pos2(rect.min.x, rect.max.y - status_h), vec2(rect.width(), status_h));
    let send_r = Rect::from_min_size(pos2(bar.max.x - 64.0, bar.center().y - 10.0), vec2(56.0, 20.0));
    let clear_r = Rect::from_min_size(pos2(send_r.min.x - 52.0, send_r.min.y), vec2(48.0, 20.0));
    let settings_r = Rect::from_min_size(pos2(clear_r.min.x - 68.0, send_r.min.y), vec2(64.0, 20.0));
    // Id::unique hashes its source in this egui fork, so each button keeps one stable id and a
    // press and release spanning frames still lands on the same widget.
    let send_resp = ui.interact(send_r, egui::Id::unique("ai-chat-send"), Sense::click());
    // Clear is disabled while a reply is pending, so it cannot drop the turn the worker will answer.
    let clear_resp = ui.interact(clear_r, egui::Id::unique("ai-chat-clear"), if app.ai_chat.busy { Sense::hover() } else { Sense::click() });
    let settings_resp = ui.interact(settings_r, egui::Id::unique("ai-chat-settings"), Sense::click());
    let p = ui.painter().with_clip_rect(rect);
    let accent = if app.ai_chat.busy {
        t.field_border
    } else if send_resp.hovered() {
        t.accent_hover
    } else {
        t.accent
    };
    p.rect_filled(send_r, 3.0, accent);
    p.text(send_r.center(), Align2::CENTER_CENTER, tr("Send"), Tokens::ui(12.0), egui::Color32::WHITE);
    p.rect_stroke(clear_r, 3.0, egui::Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);
    p.text(clear_r.center(), Align2::CENTER_CENTER, tr("Clear"), Tokens::ui(12.0), t.text);
    p.rect_stroke(settings_r, 3.0, egui::Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);
    p.text(settings_r.center(), Align2::CENTER_CENTER, tr("Settings"), Tokens::ui(12.0), t.text);
    a11y::button(&send_resp, tr("Send"), !app.ai_chat.busy);
    a11y::button(&clear_resp, tr("Clear"), !app.ui.ai_chat.lines.is_empty() && !app.ai_chat.busy);
    a11y::button(&settings_resp, tr("Settings"), true);
    widgets::focus_outline(ui, &send_resp, &t);
    widgets::focus_outline(ui, &clear_resp, &t);
    widgets::focus_outline(ui, &settings_resp, &t);
    app.auto.add("aiChat.send", send_r, "Send");
    app.auto.add("aiChat.clear", clear_r, "Clear");
    app.auto.add("aiChat.settings", settings_r, "AI Chat settings");
    let status = if app.ui.ai_chat.status.is_empty() { app.ui.ai_chat.bridge_status.clone() } else { app.ui.ai_chat.status.clone() };
    if !status.is_empty() {
        let sp = ui.painter().with_clip_rect(Rect::from_min_max(pos2(rect.min.x, bar.min.y), pos2(settings_r.min.x - 4.0, bar.max.y)));
        sp.text(pos2(rect.min.x + 6.0, bar.center().y), Align2::LEFT_CENTER, &status, Tokens::ui(11.0), t.text_faint);
    }
    if settings_resp.clicked() {
        // One click from the panel to its Settings page (also Settings ▸ AI Chat… in the menu bar).
        let ctx = ui.ctx().clone();
        let _ = crate::menus::invoke(app, &ctx, "app.settings", serde_json::json!({"page": "aiChat"}));
    }
    if clear_resp.clicked() {
        app.ui.ai_chat.lines.clear();
        app.ui.ai_chat.history.clear();
        app.ui.ai_chat.status = tr("cleared").into();
    }
    send_resp.clicked()
}

/// The AI Chat panel: agent picker and transcript, the message input, and status with the
/// Settings / Clear / Send buttons.
pub fn show(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect) {
    poll(app, ui.ctx());
    let input_h = 60.0;
    let status_h = 26.0;
    let bar_h = 26.0;

    // First open: try the bridge once.
    if !app.ai_chat.fetched && app.ai_chat.agents.is_none() && app.ui.ai_chat.agents.is_empty() {
        app.ai_chat.fetched = true;
        let ctx = ui.ctx().clone();
        fetch_agents(app, &ctx);
    }

    top_bar(app, ui, rect);
    let top_max_y = rect.min.y + bar_h;
    let body_max_y = rect.max.y - input_h - status_h - 6.0;
    transcript(app, ui, rect, top_max_y, body_max_y);
    let send_now = input_area(app, ui, rect, rect.max.y - input_h - status_h - 4.0);
    let clicked = bottom_bar(app, ui, rect);
    if send_now || clicked {
        let ctx = ui.ctx().clone();
        send(app, &ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_request_keeps_the_committed_history() {
        let mut chat = AiChat::default();
        for i in 0..MAX_HISTORY_TURNS {
            chat.record(Message { role: if i % 2 == 0 { "user" } else { "assistant" }.into(), content: format!("turn {i}") });
        }
        let committed = chat.history.clone();
        let messages = chat.begin_turn("next".into(), "system");
        assert_eq!(messages.len(), MAX_HISTORY_TURNS + 1, "the request is capped");
        assert_eq!(messages[0].role, "system");
        assert_eq!(messages.last().unwrap().content, "next");
        assert_eq!(messages[1].content, "turn 1");
        chat.fail_turn();
        assert_eq!(chat.history, committed, "a failure evicts nothing");
        chat.begin_turn("again".into(), "system");
        chat.record(Message { role: "assistant".into(), content: "ok".into() });
        assert_eq!(chat.history.len(), MAX_HISTORY_TURNS);
        assert_eq!(chat.history[0].content, "turn 2", "a reply evicts the oldest turns");
    }

    #[test]
    fn excerpt_truncates_on_a_char_boundary() {
        // 'é' is two bytes; with 119 ASCII bytes before it, byte 120 falls inside it.
        let body = format!("{}é tail", "a".repeat(119));
        assert_eq!(http::excerpt(&body), "a".repeat(119));
        assert_eq!(http::excerpt("short  body\n"), "short body");
    }

    #[test]
    fn host_of_validates_authority() {
        for (url, host) in [("http://127.0.0.1:8765/", "127.0.0.1:8765"), ("localhost:11434", "localhost:11434"), ("http://[::1]:8765/", "[::1]:8765")] {
            assert_eq!(host_of(url).unwrap(), host);
        }
        for url in [
            "https://127.0.0.1:8765",
            "ftp://localhost:8765",
            "file:///tmp/socket",
            "http://user@localhost:8765",
            "http://user:password@localhost:8765",
            "http://localhost:8765/chat",
            "http://localhost:8765//",
            "http://localhost:8765?x=1",
            "http://localhost:8765/#fragment",
            "localhost:8765\r\nX-Injected: yes",
            "localhost:8765\0",
            " localhost:8765",
            "localhost:8765 ",
            "local\thost:8765",
            "localhost:8765\\evil",
            "localhost%0d%0a:8765",
            "http://",
            "localhost",
            "localhost:",
            "localhost:0",
            "localhost:65536",
            "localhost:+80",
            ":8765",
            "::1:8765",
            "[::1]",
            "[bad]:8765",
            "http://http://localhost:8765",
            "-localhost:8765",
            "local..host:8765",
        ] {
            assert!(host_of(url).is_err(), "accepted {url:?}");
        }
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn rejects_non_loopback_addresses_before_connecting() {
        for ip in ["8.8.8.8", "10.0.0.1", "172.16.0.1", "192.168.1.1", "0.0.0.0", "::", "2001:4860:4860::8888", "fc00::1", "fe80::1", "::ffff:127.0.0.1"] {
            let addr = std::net::SocketAddr::new(ip.parse().unwrap(), 8765);
            let err = http::json(&addr.to_string(), "GET", "/agents", None, Duration::from_millis(50)).unwrap_err();
            assert!(err.contains("loopback"), "{ip}: {err}");
        }
        let local = "127.0.0.1:8765".parse().unwrap();
        let public = "8.8.8.8:8765".parse().unwrap();
        assert!(http::validate_addresses(&[local, public]).is_err());
        assert!(http::validate_addresses(&[public, local]).is_err());
        assert!(http::validate_addresses(&[]).is_err());
        assert!(http::validate_addresses(&[local, "[::1]:8765".parse().unwrap()]).is_ok());
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn https_and_injected_requests_never_connect() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        for scheme in ["https", "HTTPS", "ftp"] {
            let err = http::json(&format!("{scheme}://{addr}"), "GET", "/agents", None, Duration::from_secs(1)).unwrap_err();
            assert!(err.contains("scheme"), "{err}");
        }
        for (method, path) in [("GET\r\nInjected: yes", "/agents"), ("GET", "/agents\r\nInjected: yes")] {
            assert!(http::json(&addr.to_string(), method, path, None, Duration::from_secs(1)).is_err());
        }
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn localhost_and_ipv6_round_trip() {
        let (addr, server) = serve_once("HTTP/1.1 200 OK", r#"{"reply":"local"}"#);
        let endpoint = format!("http://localhost:{}/", addr.port());
        assert_eq!(http::json(&endpoint, "GET", "/agents", None, Duration::from_secs(2)).unwrap()["reply"], "local");
        assert!(server.join().unwrap().contains(&format!("Host: localhost:{}\r\n", addr.port())));

        let listener = std::net::TcpListener::bind("[::1]:0").unwrap();
        let (addr, server) = serve_listener(listener, "HTTP/1.1 200 OK", r#"{"reply":"ipv6"}"#);
        assert_eq!(http::json(&format!("http://{addr}/"), "GET", "/agents", None, Duration::from_secs(2)).unwrap()["reply"], "ipv6");
        server.join().unwrap();
    }

    #[test]
    fn ui_snapshots_omit_chat_and_ignore_legacy_conversations() {
        let mut ui = crate::state::UiState::default();
        ui.ai_chat.input = "private draft".into();
        ui.ai_chat.push("you", "private transcript");
        ui.ai_chat.history.push(Message { role: "user".into(), content: "private history".into() });
        let mut snapshot = serde_json::to_value(&ui).unwrap();
        assert!(snapshot.get("ai_chat").is_none());
        snapshot["ai_chat"] = serde_json::to_value(&ui.ai_chat).unwrap();
        let restored: crate::state::UiState = serde_json::from_value(snapshot).unwrap();
        assert_eq!(restored.ai_chat, AiChat::default());
    }

    #[test]
    fn push_keeps_the_transcript_bounded() {
        let mut chat = AiChat::default();
        for i in 0..520 {
            chat.push("ai", &format!("line {i}"));
        }
        assert_eq!(chat.lines.len(), 500);
        assert_eq!(chat.lines.first().map(|l| l.text.as_str()), Some("line 20"));
    }

    #[test]
    fn record_keeps_the_most_recent_turns() {
        let mut chat = AiChat::default();
        for i in 0..(MAX_HISTORY_TURNS + 10) {
            chat.record(Message { role: "user".into(), content: format!("turn {i}") });
        }
        assert_eq!(chat.history.len(), MAX_HISTORY_TURNS);
        assert_eq!(chat.history.first().map(|m| m.content.as_str()), Some("turn 10"));
    }

    /// A long conversation sends only its most recent turns: the request carries the system
    /// prompt plus [`MAX_HISTORY_TURNS`] messages, not the whole session.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn send_caps_the_history_in_the_request() {
        let (addr, server) = serve_once("HTTP/1.1 200 OK", r#"{"reply":"ok"}"#);
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.prefs.ai_chat.agent = "example-agent".into();
        app.session.prefs.ai_chat.bridge_url = addr.to_string();
        for i in 0..(MAX_HISTORY_TURNS + 5) {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            app.ui.ai_chat.history.push(Message { role: role.into(), content: format!("turn {i}") });
        }
        app.ui.ai_chat.input = "one more".into();
        let ctx = egui::Context::default();
        send(&mut app, &ctx);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while app.ai_chat.busy && std::time::Instant::now() < deadline {
            poll(&mut app, &ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.ai_chat.busy, "chat worker did not finish");
        let raw = server.join().unwrap();
        let (_, body) = raw.split_once("\r\n\r\n").unwrap();
        let sent: Value = serde_json::from_str(body).unwrap();
        let messages = sent["messages"].as_array().unwrap();
        assert_eq!(messages.len(), MAX_HISTORY_TURNS + 1, "system + the kept turns");
        assert_eq!(messages[1]["content"], "turn 6");
        assert_eq!(messages.last().unwrap()["content"], "one more");
    }

    /// A worker that dies without answering leaves no orphan user turn: the Disconnected path
    /// drops the pending message and reports it, like the Err path.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_dead_worker_drops_the_pending_turn_and_reports_it() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let (tx, rx) = std::sync::mpsc::channel::<Reply>();
        app.ai_chat.reply = Some(rx);
        app.ai_chat.busy = true;
        let chat = &mut app.ui.ai_chat;
        chat.push("you", "hello?");
        chat.history.push(Message { role: "user".into(), content: "hello?".into() });
        drop(tx);
        poll(&mut app, &egui::Context::default());
        assert!(!app.ai_chat.busy);
        assert!(app.ui.ai_chat.history.is_empty(), "the pending turn stayed in the conversation");
        assert!(app.ui.ai_chat.lines.last().is_some_and(|l| l.kind == "error"), "no error line in the transcript");
    }

    /// A failed bridge lookup is discovery status, not chat status: a successful direct reply in
    /// the same poll call stays `ready`, and the lookup failure is kept beside it.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_failed_bridge_lookup_leaves_the_chat_status_alone() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let (reply_tx, reply_rx) = std::sync::mpsc::channel::<Reply>();
        let (agents_tx, agents_rx) = std::sync::mpsc::channel::<Result<Vec<Agent>, String>>();
        app.ai_chat.reply = Some(reply_rx);
        app.ai_chat.busy = true;
        app.ai_chat.agents = Some(agents_rx);
        app.ui.ai_chat.history.push(Message { role: "user".into(), content: "hi".into() });
        reply_tx.send(Reply { agent: "ollama".into(), result: Ok(("here".into(), Some("llama3".into()))) }).unwrap();
        agents_tx.send(Err("connection refused".into())).unwrap();
        poll(&mut app, &egui::Context::default());
        assert_eq!(app.ui.ai_chat.status, "ready · llama3");
        assert!(app.ui.ai_chat.bridge_status.contains("bridge unavailable"), "{}", app.ui.ai_chat.bridge_status);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn http_json_round_trips_against_a_local_server() {
        let (addr, server) = serve_once("HTTP/1.1 200 OK", r#"{"reply":"pong"}"#);
        let v = http::json(&addr.to_string(), "POST", "/chat", Some("{}"), Duration::from_secs(5)).unwrap();
        assert_eq!(v["reply"], "pong");
        server.join().unwrap();
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn http_json_reports_http_errors() {
        let (addr, server) = serve_once("HTTP/1.1 500 Internal Server Error", r#"{"error":"boom"}"#);
        let e = http::json(&addr.to_string(), "POST", "/chat", Some("{}"), Duration::from_secs(5)).unwrap_err();
        assert!(e.contains("boom"), "{e}");
        server.join().unwrap();
    }

    /// A framed response (`Content-Length`) ends the read at its length, so a server that keeps
    /// the connection open cannot hold the request until its deadline.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_framed_response_is_read_without_waiting_for_the_connection_to_close() {
        let body = r#"{"reply":"framed"}"#;
        let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}", body.len());
        let (addr, server) = serve(std::net::TcpListener::bind("127.0.0.1:0").unwrap(), response, true);
        let started = std::time::Instant::now();
        let v = http::json(&addr.to_string(), "POST", "/chat", Some("{}"), Duration::from_secs(10)).unwrap();
        assert_eq!(v["reply"], "framed");
        assert!(started.elapsed() < Duration::from_secs(2), "waited {:?} for a framed body", started.elapsed());
        server.join().unwrap();
    }

    /// Ollama's collected replies can arrive chunked (Go's Gin sets no Content-Length): the
    /// chunk framing is decoded away before the JSON is parsed.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_chunked_response_is_decoded_before_parsing() {
        let body = r#"{"message":{"role":"assistant","content":"chunked reply"}}"#;
        let (head, tail) = body.split_at(10);
        let response = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{head}\r\n{:x}\r\n{tail}\r\n0\r\n\r\n",
            head.len(),
            tail.len()
        );
        let (addr, server) = serve(std::net::TcpListener::bind("127.0.0.1:0").unwrap(), response, false);
        let v = http::json(&addr.to_string(), "POST", "/api/chat", Some("{}"), Duration::from_secs(5)).unwrap();
        assert_eq!(v["message"]["content"], "chunked reply");
        server.join().unwrap();
    }

    /// A non-200 answer with an HTML body reports the status and a glimpse of the body, not
    /// "bad JSON".
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_non_json_error_page_reports_the_http_status() {
        let (addr, server) = serve_once("HTTP/1.1 502 Bad Gateway", "<html>proxy error page</html>");
        let e = http::json(&addr.to_string(), "POST", "/chat", Some("{}"), Duration::from_secs(5)).unwrap_err();
        assert!(e.contains("502"), "{e}");
        assert!(e.contains("proxy error page"), "{e}");
        assert!(!e.contains("bad JSON"), "{e}");
        server.join().unwrap();
    }

    /// A one-shot HTTP server that reads the whole request before replying (closing with unread
    /// request data would reset the connection instead of delivering the response). The thread
    /// returns the raw request it received.
    #[cfg(not(target_arch = "wasm32"))]
    fn serve_once(status_line: &str, body: &str) -> (std::net::SocketAddr, std::thread::JoinHandle<String>) {
        serve(std::net::TcpListener::bind("127.0.0.1:0").unwrap(), framed_response(status_line, body), false)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn serve_listener(listener: std::net::TcpListener, status_line: &str, body: &str) -> (std::net::SocketAddr, std::thread::JoinHandle<String>) {
        serve(listener, framed_response(status_line, body), false)
    }

    /// The response `serve_once` writes: a status line, the body's length, and the body.
    #[cfg(not(target_arch = "wasm32"))]
    fn framed_response(status_line: &str, body: &str) -> String {
        format!("{status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    /// Serve `response` verbatim, then — when `hold` — leave the connection open a few seconds
    /// before closing, the way a keep-alive server does.
    #[cfg(not(target_arch = "wasm32"))]
    fn serve(listener: std::net::TcpListener, response: String, hold: bool) -> (std::net::SocketAddr, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let mut s = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("test server did not accept a connection: {e}"),
                }
            };
            // The accepted socket inherits the listener's nonblocking mode; reads must block for
            // the request to arrive, or a WouldBlock read looks like the connection closing.
            s.set_nonblocking(false).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            s.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                if let Some(end) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&req[..end]).to_string();
                    let len: usize = head.lines().find_map(|l| l.strip_prefix("Content-Length: ").and_then(|v| v.trim().parse().ok())).unwrap_or(0);
                    if req.len() >= end + 4 + len {
                        break;
                    }
                }
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
            }
            let _ = s.write_all(response.as_bytes());
            if hold {
                std::thread::sleep(Duration::from_secs(3));
            }
            String::from_utf8_lossy(&req).into_owned()
        });
        (addr, handle)
    }

    /// The bridge gets `agent`, `messages` and — only when a model is chosen in Settings —
    /// `model`; it answers with the id of the model that replied, which the status line shows.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn request_sends_the_chosen_agent_model_to_the_bridge() {
        let (addr, server) = serve_once("HTTP/1.1 200 OK", r#"{"reply":"model ok","model":"example-model-resolved"}"#);
        let prefs = effectcraft_engine::prefs::AiChatPrefs {
            bridge_url: addr.to_string(),
            agent: "example-agent".into(),
            agent_model: "custom/model-v2:fast".into(),
            ..Default::default()
        };
        let (reply, model) = request("example-agent", &[Message { role: "user".into(), content: "hi".into() }], &prefs).unwrap();
        assert_eq!(reply, "model ok");
        assert_eq!(model.as_deref(), Some("example-model-resolved"));
        let req = server.join().unwrap();
        assert!(req.contains(r#""agent":"example-agent""#), "{req}");
        assert!(req.contains(r#""model":"custom/model-v2:fast""#), "{req}");
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn multi_turn_send_and_poll_preserve_history_over_tcp() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        let ctx = egui::Context::default();
        app.session.prefs.ai_chat.agent = "example-agent".into();
        app.session.prefs.ai_chat.system_prompt = "Be helpful.".into();
        let mut expected = vec![json!({"role": "system", "content": "Be helpful."})];
        for (input, answer) in [("first question", "first answer"), ("follow-up question", "follow-up answer")] {
            let body = json!({"reply": answer}).to_string();
            let (addr, server) = serve_once("HTTP/1.1 200 OK", &body);
            app.session.prefs.ai_chat.bridge_url = format!("http://{addr}");
            app.ui.ai_chat.input = input.into();
            send(&mut app, &ctx);
            assert!(app.ai_chat.busy);
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while app.ai_chat.busy && std::time::Instant::now() < deadline {
                poll(&mut app, &ctx);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!app.ai_chat.busy, "chat worker did not finish");
            let raw = server.join().unwrap();
            let (_, body) = raw.split_once("\r\n\r\n").unwrap();
            let sent: Value = serde_json::from_str(body).unwrap();
            expected.push(json!({"role": "user", "content": input}));
            assert_eq!(sent["messages"], json!(expected));
            expected.push(json!({"role": "assistant", "content": answer}));
            assert_eq!(serde_json::to_value(&app.ui.ai_chat.history).unwrap(), json!(&expected[1..]));
            assert_eq!(app.ui.ai_chat.lines.last().unwrap().text, answer);
        }
    }

    /// At Agent Default — no model, or one that is only whitespace — the request carries no
    /// `model`, so the agent keeps its own.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn request_omits_the_model_at_agent_default() {
        let (addr, server) = serve_once("HTTP/1.1 200 OK", r#"{"reply":"hi"}"#);
        let prefs = effectcraft_engine::prefs::AiChatPrefs {
            bridge_url: addr.to_string(),
            agent: "example-agent".into(),
            agent_model: "   ".into(),
            ..Default::default()
        };
        let (reply, model) = request("example-agent", &[Message { role: "user".into(), content: "hi".into() }], &prefs).unwrap();
        assert_eq!(reply, "hi");
        assert_eq!(model, None);
        let req = server.join().unwrap();
        assert!(!req.contains(r#""model""#), "{req}");
    }

    /// Whitespace around the preferences is trimmed on dispatch, the same way the picker and
    /// Settings display them: `" example-agent "` selects that agent, `" example-model "` is sent
    /// as `example-model`.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn send_trims_the_agent_and_model_preferences() {
        let (addr, server) = serve_once("HTTP/1.1 200 OK", r#"{"reply":"trimmed","model":"example-model"}"#);
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.prefs.ai_chat.agent = " example-agent ".into();
        app.session.prefs.ai_chat.agent_model = " example-model ".into();
        app.session.prefs.ai_chat.bridge_url = addr.to_string();
        app.ui.ai_chat.input = "hello".into();
        let ctx = egui::Context::default();
        send(&mut app, &ctx);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while app.ai_chat.busy && std::time::Instant::now() < deadline {
            poll(&mut app, &ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.ai_chat.busy, "chat worker did not finish");
        let raw = server.join().unwrap();
        let (_, body) = raw.split_once("\r\n\r\n").unwrap();
        let sent: Value = serde_json::from_str(body).unwrap();
        assert_eq!(sent["agent"], "example-agent");
        assert_eq!(sent["model"], "example-model");
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn request_trims_the_ollama_model() {
        let (addr, server) = serve_once("HTTP/1.1 200 OK", r#"{"message":{"content":"hello there"}}"#);
        let prefs = effectcraft_engine::prefs::AiChatPrefs { ollama_url: addr.to_string(), model: " llama3 ".into(), ..Default::default() };
        let (reply, model) = request("ollama", &[Message { role: "user".into(), content: "hi".into() }], &prefs).unwrap();
        assert_eq!(reply, "hello there");
        assert_eq!(model.as_deref(), Some("llama3"));
        let req = server.join().unwrap();
        assert!(req.contains(r#""model":"llama3""#), "{req}");
    }
}
