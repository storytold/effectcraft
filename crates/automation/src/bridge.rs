//! Blocking client for the desktop app's JSON-lines control channel (`docs/control-protocol.md`).
//! One persistent loopback connection. Only explicitly read-only queries can be resent.
//!
//! Both of the app's channels authenticate each connection with the challenge handshake: the app
//! proves it holds the token before the client sends its own proof, so the token never crosses the
//! wire and a program that took a stale port learns nothing derived from it. The channel the app
//! opens for agents ([`BridgeClient::agents`]) uses the connection file's token; `--control`
//! ([`BridgeClient::new`]) the per-launch token the app writes for its port ([`crate::control_token`]).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::{Value, json};

use crate::{Error, Result};

/// The longest handshake reply read: the challenge's two hex nonces and proofs are a few hundred
/// bytes, and a listener that can't prove it holds the token gets no more than this read.
const HANDSHAKE_REPLY_LIMIT: u64 = 64 * 1024;
/// Slightly longer than the app's own 60 s per-request timeout, so its error reply wins.
const READ_TIMEOUT: Duration = Duration::from_secs(65);
/// The desktop control protocol's request-line limit, excluding the newline.
/// Reject locally before writing, since closing an oversized request can reset the TCP stream.
const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;

pub struct BridgeClient {
    addr: String,
    conn: Option<(BufReader<TcpStream>, TcpStream)>,
    next_id: u64,
    /// How each connection signs in.
    sign_in: SignIn,
    /// The longest request line the app accepts.
    max_request: usize,
}

/// How a [`BridgeClient`] signs in on each connection.
pub enum SignIn {
    /// It doesn't (a test's stand-in for the app).
    None,
    /// With this token: the agents channel's, from its connection file.
    Token(String),
    /// With the `--control` channel's per-launch token for the address's port, read again on every
    /// connection, so the client keeps working across app restarts ([`crate::control_token`]).
    Control(craft_control::auth::App),
}

impl BridgeClient {
    /// The app's `--control` channel at `addr`, a port (`9877`) or `host:port` on loopback
    /// (`127.0.0.1`, `localhost`, `[::1]`), signed in as `sign_in` says.
    pub fn new(addr: &str, sign_in: SignIn) -> Result<Self> {
        let addr = if addr.parse::<u16>().is_ok() { format!("127.0.0.1:{addr}") } else { addr.to_string() };
        let host = addr.rsplit_once(':').map(|(h, _)| h).unwrap_or(&addr);
        if !matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1") {
            return Err(Error::BadArgs(format!("bridge address must be loopback (PORT or 127.0.0.1:PORT), got `{addr}`")));
        }
        Ok(Self { addr, conn: None, next_id: 1, sign_in, max_request: MAX_REQUEST_BYTES })
    }

    /// The open window's agents channel on `127.0.0.1:port`, signed in with `token` (the
    /// connection file's token) through the challenge handshake on every connection.
    pub fn agents(port: u16, token: String) -> Self {
        Self {
            addr: format!("127.0.0.1:{port}"),
            conn: None,
            next_id: 1,
            sign_in: SignIn::Token(token),
            max_request: craft_automation::security::MAX_REQUEST_BYTES,
        }
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }

    /// Connects (and signs in on the agents channel) now rather than on the first call.
    pub fn sign_in_now(&mut self) -> Result<()> {
        if self.conn.is_none() {
            self.conn = Some(self.connect()?);
        }
        Ok(())
    }

    fn connect(&self) -> Result<(BufReader<TcpStream>, TcpStream)> {
        let sa = self
            .addr
            .to_socket_addrs()
            .map_err(|e| Error::Bridge(format!("{}: {e}", self.addr)))?
            .next()
            .ok_or_else(|| Error::Bridge(format!("cannot resolve {}", self.addr)))?;
        let s = TcpStream::connect_timeout(&sa, Duration::from_secs(5))
            .map_err(|e| Error::Bridge(format!("cannot connect to {} ({e}); start the app with `effectcraft --control <port>`", self.addr)))?;
        s.set_read_timeout(Some(READ_TIMEOUT)).ok();
        s.set_nodelay(true).ok();
        let r = s.try_clone().map_err(|e| Error::Bridge(e.to_string()))?;
        let mut conn = (BufReader::new(r), s);
        match &self.sign_in {
            SignIn::None => {}
            SignIn::Token(token) => self.sign_in(&mut conn, token, "agent token")?,
            SignIn::Control(app) => {
                let port = self.addr.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok()).unwrap_or(0);
                let Some(found) = app.client_token(port, None) else {
                    return Err(Error::Bridge(format!(
                        "no control token for port {port}: EffectCraft writes one when started with `effectcraft --control {port}` by this user (or set EFFECTCRAFT_CONTROL_TOKEN for both)"
                    )));
                };
                self.sign_in(&mut conn, &found.token, "control token").map_err(|e| match e {
                    Error::Bridge(m) => Error::Bridge(found.explain_error(&m)),
                    e => e,
                })?;
            }
        }
        Ok(conn)
    }

    /// The challenge handshake: `auth.challenge` with our nonce, check the app's proof, then send
    /// ours. Nothing derived from the token goes to a listener that can't prove it holds it.
    fn sign_in(&self, conn: &mut (BufReader<TcpStream>, TcpStream), token: &str, what: &str) -> Result<()> {
        use craft_automation::security::{self, ProofRole};
        let failed = |e: craft_automation::security::AutomationError| Error::Bridge(e.to_string());
        let client_nonce = security::generate_nonce().map_err(failed)?;
        let challenge = round_trip(conn, security::CHALLENGE_METHOD, json!({"clientNonce": client_nonce}))?
            .map_err(|e| Error::Bridge(format!("{} refused challenge authentication ({e}); the {what} was not used", self.addr)))?;
        let field = |key: &str| challenge.get(key).and_then(Value::as_str).filter(|v| security::is_hex256(v)).map(str::to_owned);
        let (Some(server_nonce), Some(server_proof)) = (field("serverNonce"), field("serverProof")) else {
            return Err(Error::Bridge(format!("{} answered the challenge without a proof; the {what} was not used", self.addr)));
        };
        if !security::proof_matches(token, ProofRole::Server, &client_nonce, &server_nonce, &server_proof) {
            return Err(Error::Bridge(format!("{} could not prove it holds EffectCraft's {what}; nothing was sent to it", self.addr)));
        }
        let proof = security::handshake_proof(token, ProofRole::Client, &client_nonce, &server_nonce).map_err(failed)?;
        round_trip(conn, security::AUTH_METHOD, json!({"proof": proof}))?
            .map_err(|e| Error::Bridge(format!("unauthorized: EffectCraft refused the {what}: {e}")))?;
        Ok(())
    }

    /// Call a control method; returns the reply's `result`, or the app's `error` as [`Error::App`].
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let retry_read =
            matches!(method, "engine.commands" | "ui.menu.list" | "ui.inspect" | "ui.elements" | "ui.viewer.locate" | "ui.viewer.hit" | "ui.timeline.locate")
                || (method == "ui.playback" && params["action"] == "status");
        let unknown = |error| Error::Bridge(format!("`{method}` request outcome is unknown: {error}; inspect the app before retrying"));
        let mut last = Error::Bridge("not attempted".into());
        for attempt in 0..2 {
            let id = self.next_id;
            let line = format!("{}\n", json!({"id": id, "method": method, "params": params}));
            if line.len() - 1 > self.max_request {
                return Err(Error::BadArgs(format!(
                    "control request exceeds {} bytes; it was not sent; split the script into smaller calls",
                    self.max_request
                )));
            }
            if self.conn.is_none() {
                self.conn = Some(self.connect()?);
            }
            self.next_id = self.next_id.checked_add(1).ok_or_else(|| Error::Bridge("control request id space exhausted".into()))?;
            let Some((r, w)) = self.conn.as_mut() else { continue };
            // `Ok(Err(_))`: transmission/reply failed (the app may have applied the request);
            // `Err(_)`: a timeout or bad reply (never resent: the app may have run the request).
            let res = (|| -> Result<std::result::Result<Value, Error>> {
                if let Err(e) = w.write_all(line.as_bytes()) {
                    return Ok(Err(Error::Bridge(e.to_string())));
                }
                let mut buf = String::new();
                match r.read_line(&mut buf) {
                    Ok(0) => return Ok(Err(Error::Bridge("connection closed by the app".into()))),
                    Ok(_) => {}
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                        return Err(Error::Bridge(format!("no reply to `{method}` within {}s (is the app window running?)", READ_TIMEOUT.as_secs())));
                    }
                    Err(e) => return Ok(Err(Error::Bridge(e.to_string()))),
                }
                serde_json::from_str(&buf).map(Ok).map_err(|e| Error::Bridge(format!("bad reply: {e}")))
            })();
            match res {
                Ok(Ok(v)) if v.get("ok").and_then(Value::as_bool) == Some(true) => return Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                Ok(Ok(v)) => {
                    let error = v.get("error").and_then(Value::as_str).unwrap_or("error");
                    // The server stops waiting after 60 seconds, but cannot interrupt a
                    // script already running on the UI thread. Its edits can still complete.
                    if error == "timeout" && !retry_read {
                        return Err(unknown(Error::App(error.to_string())));
                    }
                    return Err(Error::App(error.to_string()));
                }
                Ok(Err(e)) => {
                    self.conn = None;
                    if !retry_read {
                        return Err(unknown(e));
                    }
                    // A read-only query can be repeated after a stale connection or lost reply.
                    last = e;
                    if attempt == 1 {
                        break;
                    }
                }
                Err(e) => {
                    // The stream may still deliver the late reply: start fresh next call.
                    self.conn = None;
                    return Err(if retry_read { e } else { unknown(e) });
                }
            }
        }
        Err(last)
    }
}

/// One handshake request (id 0) and its reply: `Err` when the connection failed, `Ok(Err)` when the
/// app answered with an error.
fn round_trip(conn: &mut (BufReader<TcpStream>, TcpStream), method: &str, params: Value) -> Result<std::result::Result<Value, String>> {
    let (r, w) = conn;
    let line = format!(
        "{}
",
        json!({"id": 0, "method": method, "params": params})
    );
    w.write_all(line.as_bytes()).and_then(|()| w.flush()).map_err(|e| Error::Bridge(e.to_string()))?;
    let mut buf = String::new();
    match r.by_ref().take(HANDSHAKE_REPLY_LIMIT).read_line(&mut buf) {
        Ok(0) => return Err(Error::Bridge("connection closed by the app".into())),
        Ok(_) => {}
        Err(e) => return Err(Error::Bridge(e.to_string())),
    }
    if !buf.ends_with('\n') {
        return Err(Error::Bridge(format!("the handshake reply is longer than {HANDSHAKE_REPLY_LIMIT} bytes; the token was not used")));
    }
    let v: Value = serde_json::from_str(&buf).map_err(|e| Error::Bridge(format!("bad reply: {e}")))?;
    Ok(if v.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(v.get("error").and_then(Value::as_str).unwrap_or("error").to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_serialized_script_is_refused_before_connecting() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut client = BridgeClient::new(&listener.local_addr().unwrap().to_string(), SignIn::None).unwrap();
        // Escaping doubles the bytes: checking the source length alone is insufficient.
        let code = "\"".repeat(MAX_REQUEST_BYTES / 2);
        let error = client.call("engine.execute", json!({"command": "script.run", "params": {"code": code}})).unwrap_err();
        assert!(error.to_string().contains("not sent"), "{error}");
        assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
        assert_eq!(client.next_id, 1);
    }
}
