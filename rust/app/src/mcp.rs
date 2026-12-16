//! The AI connector (Rust port of src/mcp.js, claude-link.js, tool-links.js):
//! lets an AI coding tool on this computer save and fetch projects through
//! SkyStash, using the Model Context Protocol over local HTTP.
//!
//! Safety rules (same as Electron):
//!  - it listens on 127.0.0.1 only, never on the network
//!  - every request needs a secret token: pasted by the user, linked from the
//!    app, or handed over only after the user clicks Allow in SkyStash's window
//!  - it runs only while the app is unlocked and signed in, and switched on
//!  - the tools can save, list and fetch. Nothing here deletes a project.
use crate::backend::Backend;
use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine;
use rand::RngCore;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const PORT: u16 = 47615;
const NAME: &str = "skystash";
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const HISTORY_DIR: &str = skystash_core::project::HISTORY_DIR;

fn base() -> String {
    format!("http://127.0.0.1:{PORT}")
}

fn random_id(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut b);
    B64URL.encode(b)
}

fn sha256(s: &[u8]) -> [u8; 32] {
    Sha256::digest(s).into()
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Compares two equal-length hashes without an early exit.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ---------- state ----------

struct Code {
    client: String,
    name: String,
    redirect: String,
    challenge: String,
    until: Instant,
}

#[derive(Default)]
struct Server {
    running: bool,
    error: String,
    stop: Option<tokio::sync::watch::Sender<bool>>,
    sessions: HashMap<String, String>, // session id -> top folder
    codes: HashMap<String, Code>,
}

static SERVER: Mutex<Option<Server>> = Mutex::new(None);
static ASKING: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut Server) -> R) -> R {
    let mut s = SERVER.lock().unwrap();
    f(s.get_or_insert_with(Server::default))
}

fn saved(b: &Backend) -> Map<String, Value> {
    let v = b.vault.lock().unwrap();
    if !v.unlocked() {
        return Map::new();
    }
    v.get("mcp").and_then(|m| m.as_object().cloned()).unwrap_or_default()
}

fn save(b: &Backend, m: Map<String, Value>) {
    let mut v = b.vault.lock().unwrap();
    if v.unlocked() {
        let mut top = Map::new();
        top.insert("mcp".into(), Value::Object(m));
        let _ = v.set(top);
    }
}

fn grants(m: &Map<String, Value>) -> Vec<Value> {
    m.get("grants").and_then(|g| g.as_array()).cloned().unwrap_or_default()
}

/// What the Settings screen shows.
fn raw_info(b: &Backend) -> Value {
    let m = saved(b);
    let url = format!("{}/mcp", base());
    let token = m.get("token").and_then(|t| t.as_str()).unwrap_or("").to_string();
    let (running, error) = with(|s| (s.running, s.error.clone()));
    json!({
        "on": m.get("on").and_then(|v| v.as_bool()).unwrap_or(false),
        "running": running,
        "error": error,
        "url": url,
        "token": token,
        "command": format!("claude mcp add --transport http skystash {url}"),
        "tokenCommand": if token.is_empty() { String::new() } else { format!("claude mcp add --transport http skystash {url} --header \"Authorization: Bearer {token}\"") },
        "linked": grants(&m).iter().map(|g| json!({ "name": g["name"], "at": g["at"] })).collect::<Vec<_>>(),
    })
}

fn set_on(b: &Backend, on: bool) {
    let mut m = saved(b);
    if m.get("token").and_then(|t| t.as_str()).unwrap_or("").is_empty() {
        m.insert("token".into(), json!(random_id(24)));
    }
    m.insert("on".into(), json!(on));
    save(b, m);
}

/// A link made from inside the app: its token directly. An older link under the same name is replaced.
fn grant(b: &Backend, name: &str) -> String {
    let token = random_id(32);
    let mut m = saved(b);
    let mut g: Vec<Value> = grants(&m).into_iter().filter(|g| g["name"] != name).collect();
    g.push(json!({ "hash": hex(&sha256(token.as_bytes())), "name": name, "at": now_ms() }));
    let start = g.len().saturating_sub(20);
    m.insert("grants".into(), json!(g[start..].to_vec()));
    save(b, m);
    token
}

/// Forgets linked tools by name or by when they were linked; returns their names.
fn revoke(b: &Backend, by: &Value) -> Vec<String> {
    let mut m = saved(b);
    let (gone, keep): (Vec<Value>, Vec<Value>) = grants(&m).into_iter().partition(|g| g["name"] == *by || g["at"] == *by || (by.is_number() && g["at"].as_f64() == by.as_f64()));
    m.insert("grants".into(), json!(keep));
    save(b, m);
    with(|s| s.sessions.clear());
    gone.iter().filter_map(|g| g["name"].as_str().map(String::from)).collect()
}

fn new_token(b: &Backend) {
    let mut m = saved(b);
    m.insert("token".into(), json!(random_id(24)));
    m.insert("grants".into(), json!([]));
    m.insert("clients".into(), json!([]));
    save(b, m);
    with(|s| {
        s.sessions.clear();
        s.codes.clear();
    });
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).filter_map(|i| u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()).collect()
}

// ---------- start / stop ----------

/// Starts or stops the listener to match the app (unlocked, signed in, switched on).
pub fn sync(b: &Arc<Backend>) {
    let m = saved(b);
    let want = b.is_drive_open() && m.get("on").and_then(|v| v.as_bool()).unwrap_or(false) && !m.get("token").and_then(|t| t.as_str()).unwrap_or("").is_empty();
    let running = with(|s| s.running);
    if want && !running {
        start(b.clone());
    } else if !want && running {
        stop();
    }
}

fn start(b: Arc<Backend>) {
    let (tx, mut rx) = tokio::sync::watch::channel(false);
    with(|s| {
        s.error.clear();
        s.running = true;
        s.stop = Some(tx);
    });
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], PORT));
    let listener = match std::net::TcpListener::bind(addr).and_then(|l| {
        l.set_nonblocking(true)?;
        TcpListener::from_std(l)
    }) {
        Ok(l) => l,
        Err(e) => {
            with(|s| {
                s.running = false;
                s.stop = None;
                s.error = if e.kind() == std::io::ErrorKind::AddrInUse { format!("Port {PORT} is already used by another program on this computer.") } else { e.to_string() };
            });
            return;
        }
    };
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = rx.changed() => break,
                got = listener.accept() => {
                    if let Ok((stream, _)) = got {
                        let b = b.clone();
                        tokio::spawn(async move { let _ = handle(b, stream).await; });
                    }
                }
            }
        }
    });
}

pub fn stop() {
    with(|s| {
        if let Some(tx) = s.stop.take() {
            let _ = tx.send(true);
        }
        s.running = false;
        s.sessions.clear();
    });
}

// ---------- HTTP ----------

struct Req {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct Res {
    code: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Res {
    fn json(code: u16, v: &Value) -> Self {
        Res { code, headers: vec![("Content-Type".into(), "application/json".into())], body: serde_json::to_vec(v).unwrap_or_default() }
    }
    fn empty(code: u16) -> Self {
        Res { code, headers: vec![], body: vec![] }
    }
    fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
}

fn decode_component(s: &str) -> String {
    let s = s.replace('+', " ");
    let bytes = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode_component(s: &str) -> String {
    s.bytes().map(|c| if c.is_ascii_alphanumeric() || b"-_.~".contains(&c) { (c as char).to_string() } else { format!("%{c:02X}") }).collect()
}

fn parse_query(q: &str) -> HashMap<String, String> {
    q.split('&').filter(|p| !p.is_empty()).map(|p| {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        (decode_component(k), decode_component(v))
    }).collect()
}

async fn read_req(stream: &mut TcpStream, limit: usize) -> Result<Option<Req>> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 8192];
    let head_end = loop {
        let n = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut tmp)).await??;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > 64 * 1024 {
            bail!("headers too large");
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let headers: HashMap<String, String> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if len > limit {
        return Ok(Some(Req { method, path: "\u{0}too-large".into(), query: HashMap::new(), headers, body: vec![] }));
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut tmp)).await??;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(len);
    let (path, q) = target.split_once('?').unwrap_or((&target, ""));
    Ok(Some(Req { method, path: path.to_string(), query: parse_query(q), headers, body }))
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        _ => "Error",
    }
}

async fn handle(b: Arc<Backend>, mut stream: TcpStream) -> Result<()> {
    let Some(req) = read_req(&mut stream, 1024 * 1024).await? else { return Ok(()) };
    let res = route(&b, req).await;
    let mut out = format!("HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n", res.code, reason(res.code), res.body.len());
    for (k, v) in &res.headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    stream.write_all(out.as_bytes()).await?;
    stream.write_all(&res.body).await?;
    stream.flush().await?;
    Ok(())
}

/// Where a tool may be sent back to: this computer, or its own app link (cursor://).
fn safe_redirect(uri: &str) -> bool {
    let Some((scheme, rest)) = uri.split_once(':') else { return false };
    let scheme = scheme.to_ascii_lowercase();
    if scheme == "http" {
        let host = rest.trim_start_matches("//").split(['/', '?', '#']).next().unwrap_or("");
        let host = if host.starts_with('[') { host.split(']').next().map(|h| format!("{h}]")).unwrap_or_default() } else { host.split(':').next().unwrap_or("").to_string() };
        return ["127.0.0.1", "localhost", "[::1]"].contains(&host.as_str());
    }
    !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) && !["https", "javascript", "data", "file"].contains(&scheme.as_str())
}

fn page(code: u16, text: &str) -> Res {
    Res { code, headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())], body: format!("<!doctype html><meta charset=\"utf-8\"><title>SkyStash</title><body style=\"font:16px system-ui;background:#121216;color:#eee;padding:48px\"><h2>SkyStash</h2><p>{text}</p>").into_bytes() }
}

async fn route(b: &Arc<Backend>, req: Req) -> Res {
    // A web page must never reach this: real tools send no Origin, or a local one.
    if let Some(o) = req.headers.get("origin") {
        let ol = o.to_ascii_lowercase();
        let local = ["http://localhost", "https://localhost", "http://127.0.0.1", "https://127.0.0.1"].iter().any(|p| ol == *p || (ol.starts_with(p) && ol[p.len()..].starts_with(':') && ol[p.len() + 1..].chars().all(|c| c.is_ascii_digit())));
        if !local {
            return Res::json(403, &json!({ "error": "Forbidden origin" }));
        }
    }
    let host = req.headers.get("host").map(|h| h.to_ascii_lowercase()).unwrap_or_default();
    if host != format!("127.0.0.1:{PORT}") && host != format!("localhost:{PORT}") {
        return Res::json(403, &json!({ "error": "Forbidden host" }));
    }
    if req.path == "\u{0}too-large" {
        return Res::json(413, &json!({ "error": "Request too large" }));
    }
    if let Some(r) = oauth(b, &req).await {
        return r;
    }
    if req.path != "/mcp" {
        return Res::json(404, &json!({ "error": "Not found" }));
    }
    let Some(who) = authorized(b, &req) else {
        return Res::json(401, &json!({ "error": "Missing or wrong SkyStash token" })).header("WWW-Authenticate", &format!("Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\"", base()));
    };
    let session = req.headers.get("mcp-session-id").cloned().unwrap_or_default();
    if req.method == "DELETE" {
        with(|s| s.sessions.remove(&session));
        return Res::empty(200);
    }
    if req.method != "POST" {
        return Res::json(405, &json!({ "error": "Use POST" })).header("Allow", "POST, DELETE");
    }
    let Ok(msg) = serde_json::from_slice::<Value>(&req.body) else {
        return Res::json(400, &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Parse error" } }));
    };
    let mut new_session = String::new();
    let list = if let Value::Array(a) = &msg { a.clone() } else { vec![msg.clone()] };
    let mut out = vec![];
    for m in list {
        if let Some(r) = message(b, &m, &session, &mut new_session, &who).await {
            out.push(r);
        }
    }
    if out.is_empty() {
        return Res::empty(202);
    }
    let body = if msg.is_array() { Value::Array(out) } else { out.remove(0) };
    let mut res = Res::json(200, &body);
    if !new_session.is_empty() {
        res = res.header("Mcp-Session-Id", &new_session);
    }
    res
}

/// Who is calling (Some(name), "" for the pasted token), or None.
fn authorized(b: &Backend, req: &Req) -> Option<String> {
    let m = saved(b);
    let token = m.get("token").and_then(|t| t.as_str()).unwrap_or("");
    let header = req.headers.get("authorization").cloned().unwrap_or_default();
    let got_token = header.strip_prefix("Bearer ")?;
    if token.is_empty() {
        return None;
    }
    let got = sha256(got_token.as_bytes());
    if same(&got, &sha256(token.as_bytes())) {
        return Some(String::new());
    }
    for g in grants(&m) {
        if same(&got, &unhex(g["hash"].as_str().unwrap_or(""))) {
            return Some(g["name"].as_str().unwrap_or("").to_string());
        }
    }
    None
}

/// The sign-in endpoints a tool uses to ask for access.
async fn oauth(b: &Arc<Backend>, req: &Req) -> Option<Res> {
    let p = req.path.as_str();
    let base = base();
    if req.method == "GET" && p.starts_with("/.well-known/oauth-protected-resource") {
        return Some(Res::json(200, &json!({ "resource": format!("{base}/mcp"), "authorization_servers": [base], "bearer_methods_supported": ["header"] })));
    }
    if req.method == "GET" && (p.starts_with("/.well-known/oauth-authorization-server") || p.starts_with("/.well-known/openid-configuration")) {
        return Some(Res::json(200, &json!({
            "issuer": base, "authorization_endpoint": format!("{base}/authorize"), "token_endpoint": format!("{base}/token"),
            "registration_endpoint": format!("{base}/register"), "response_types_supported": ["code"], "grant_types_supported": ["authorization_code"],
            "code_challenge_methods_supported": ["S256"], "token_endpoint_auth_methods_supported": ["none"],
        })));
    }
    if req.method == "POST" && p == "/register" {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let uris: Vec<String> = body.get("redirect_uris").and_then(|u| u.as_array()).map(|a| a.iter().map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).collect()).unwrap_or_default();
        if uris.is_empty() || uris.len() > 10 || !uris.iter().all(|u| safe_redirect(u)) {
            return Some(Res::json(400, &json!({ "error": "invalid_redirect_uri", "error_description": "Redirect addresses must be on this computer." })));
        }
        let name: String = body.get("client_name").and_then(|n| n.as_str()).unwrap_or("AI tool").chars().filter(|c| (' '..='~').contains(c)).take(60).collect();
        let name = if name.is_empty() { "AI tool".to_string() } else { name };
        let id = random_id(16);
        let mut m = saved(b);
        let mut clients = m.get("clients").and_then(|c| c.as_array()).cloned().unwrap_or_default();
        clients.push(json!({ "id": id, "name": name, "uris": uris }));
        let start = clients.len().saturating_sub(30);
        m.insert("clients".into(), json!(clients[start..].to_vec()));
        save(b, m);
        return Some(Res::json(201, &json!({ "client_id": id, "client_name": name, "redirect_uris": uris, "token_endpoint_auth_method": "none", "grant_types": ["authorization_code"], "response_types": ["code"] })));
    }
    if req.method == "GET" && p == "/authorize" {
        let q = &req.query;
        let get = |k: &str| q.get(k).cloned().unwrap_or_default();
        let m = saved(b);
        let client = m.get("clients").and_then(|c| c.as_array()).and_then(|c| c.iter().find(|c| c["id"].as_str() == Some(get("client_id").as_str())).cloned());
        let redirect = get("redirect_uri");
        let Some(client) = client.filter(|c| c["uris"].as_array().map(|u| u.iter().any(|x| x.as_str() == Some(redirect.as_str()))).unwrap_or(false)) else {
            return Some(page(400, "This link request is not valid. Start linking again from your AI tool."));
        };
        let back = |params: Vec<(&str, String)>| {
            let mut to = redirect.clone();
            let mut all = params;
            if !get("state").is_empty() {
                all.push(("state", get("state")));
            }
            for (k, v) in all {
                to.push(if to.contains('?') { '&' } else { '?' });
                to.push_str(&format!("{}={}", encode_component(k), encode_component(&v)));
            }
            Res::empty(302).header("Location", &to)
        };
        let challenge = get("code_challenge");
        let good_challenge = (43..=128).contains(&challenge.len()) && challenge.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if get("response_type") != "code" || get("code_challenge_method") != "S256" || !good_challenge {
            return Some(back(vec![("error", "invalid_request".into())]));
        }
        if ASKING.swap(true, Ordering::SeqCst) {
            return Some(page(409, "SkyStash is already asking about another link. Answer that one first, then try again."));
        }
        let name = client["name"].as_str().unwrap_or("AI tool").to_string();
        let allowed = confirm(&name).await;
        ASKING.store(false, Ordering::SeqCst);
        if !allowed {
            return Some(back(vec![("error", "access_denied".into())]));
        }
        let code = random_id(24);
        with(|s| s.codes.insert(code.clone(), Code { client: client["id"].as_str().unwrap_or("").into(), name, redirect: redirect.clone(), challenge, until: Instant::now() + Duration::from_secs(120) }));
        return Some(back(vec![("code", code)]));
    }
    if req.method == "POST" && p == "/token" {
        let raw = String::from_utf8_lossy(&req.body).to_string();
        let f: HashMap<String, String> = if raw.trim().starts_with('{') {
            serde_json::from_str::<Map<String, Value>>(&raw).map(|m| m.into_iter().map(|(k, v)| (k, v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect()).unwrap_or_default()
        } else {
            parse_query(&raw)
        };
        let get = |k: &str| f.get(k).cloned().unwrap_or_default();
        let c = with(|s| s.codes.remove(&get("code"))); // a code works once, right or wrong
        let good = c.as_ref().map(|c| c.until > Instant::now() && get("grant_type") == "authorization_code" && get("client_id") == c.client && get("redirect_uri") == c.redirect && B64URL.encode(sha256(get("code_verifier").as_bytes())) == c.challenge).unwrap_or(false);
        if !good {
            return Some(Res::json(400, &json!({ "error": "invalid_grant" })));
        }
        let c = c.unwrap();
        let token = random_id(32);
        let mut m = saved(b);
        let mut g = grants(&m);
        g.push(json!({ "hash": hex(&sha256(token.as_bytes())), "name": c.name, "at": now_ms() }));
        let start = g.len().saturating_sub(20);
        m.insert("grants".into(), json!(g[start..].to_vec()));
        save(b, m);
        return Some(Res::json(200, &json!({ "access_token": token, "token_type": "Bearer" })).header("Cache-Control", "no-store"));
    }
    None
}

/// Asks the user in SkyStash's own window whether a tool may link.
async fn confirm(name: &str) -> bool {
    #[cfg(debug_assertions)]
    if std::env::var("SKYSTASH_TEST_CONFIRM").as_deref() == Ok("deny") {
        return false;
    }
    crate::show_main();
    let r = rfd::AsyncMessageDialog::new()
        .set_title("SkyStash")
        .set_level(rfd::MessageLevel::Info)
        .set_description(format!("Allow \"{name}\" to use your SkyStash?\n\nIt will be able to save, list and restore projects in your drive. It cannot delete anything.\n\nOnly allow this if you just started linking an AI tool yourself."))
        .set_buttons(rfd::MessageButtons::OkCancelCustom("Allow".into(), "Deny".into()))
        .show()
        .await;
    match r {
        rfd::MessageDialogResult::Custom(ref s) => s == "Allow",
        rfd::MessageDialogResult::Ok => true, // plain OK/Cancel boxes: OK is Allow
        _ => false,
    }
}

// ---------- MCP messages ----------

/// "claude-code" -> "Claude": the top folder a tool's projects are kept in.
pub fn folder_for_client(name: &str) -> String {
    let n = name.to_lowercase();
    for (k, v) in [("claude", "Claude"), ("cursor", "Cursor")] {
        if n.contains(k) {
            return v.into();
        }
    }
    if n.contains("codex") || n.contains("openai") || n.contains("chatgpt") {
        return "ChatGPT".into();
    }
    if n.contains("gemini") {
        return "Gemini".into();
    }
    if n.contains("vscode") || n.contains("vs code") || n.contains("visual studio") {
        return "VS Code".into();
    }
    if n.contains("copilot") {
        return "Copilot".into();
    }
    if n.contains("windsurf") {
        return "Windsurf".into();
    }
    let clean: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || " _-".contains(c) { c } else { ' ' }).collect();
    let first = clean.split_whitespace().next().unwrap_or("");
    let mut ch = first.chars();
    match ch.next() {
        Some(c) => format!("{}{}", c.to_ascii_uppercase(), ch.take(23).collect::<String>()),
        None => "AI".into(),
    }
}

fn clean_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if "\\/<>:\"|?*".contains(c) || (c as u32) < 32 { ' ' } else { c }).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if !s.is_empty() && s.chars().all(|c| c == '.') { String::new() } else { s }
}

pub fn fmt_size(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    let units = ["KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    v /= 1024.0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v < 10.0 { format!("{v:.1} {}", units[i]) } else { format!("{v:.0} {}", units[i]) }
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn tools() -> Value {
    let project = json!({ "type": "string", "description": "Project name, as shown by list_projects." });
    json!([
        { "name": "save_project", "description": "Save a project folder from this computer into the user's SkyStash drive (their own Telegram storage). Files are uploaded as they are, keeping the folder structure. Saving the same project again only uploads new and changed files, and the old copies of changed files are kept as a version (the last 5 saves), see list_project_versions. Dependency folders (node_modules, .git, virtual environments), anything in the project's .gitignore and .env files are left out. Uploads continue in the background after this returns; use transfer_status to follow them.",
          "inputSchema": { "type": "object", "properties": { "path": { "type": "string", "description": "Absolute path of the project folder on this computer." }, "name": { "type": "string", "description": "Project name to store it under. Defaults to the folder's own name." } }, "required": ["path"] } },
        { "name": "list_projects", "description": "List the projects saved in SkyStash by this AI tool, with file counts and sizes.", "inputSchema": { "type": "object", "properties": {} } },
        { "name": "list_project_files", "description": "List the files stored for one saved project.", "inputSchema": { "type": "object", "properties": { "project": project }, "required": ["project"] } },
        { "name": "list_project_versions", "description": "List the older versions kept for a saved project. Each one is the project as it was just before a save that changed files.", "inputSchema": { "type": "object", "properties": { "project": project }, "required": ["project"] } },
        { "name": "restore_project", "description": "Download a saved project from SkyStash into a folder on this computer. It is written to <destination>/<project>, which must not already contain files, so nothing is overwritten. Downloads continue in the background; use transfer_status.",
          "inputSchema": { "type": "object", "properties": { "project": project, "destination": { "type": "string", "description": "Absolute path of an existing folder to restore into." }, "version": { "type": "string", "description": "Optional: a version from list_project_versions, to get the project as it was before that save. Leave out for the latest." } }, "required": ["project", "destination"] } },
        { "name": "transfer_status", "description": "How many uploads and downloads SkyStash still has to do, and what it is working on now.", "inputSchema": { "type": "object", "properties": {} } },
    ])
}

async fn message(b: &Arc<Backend>, m: &Value, session: &str, new_session: &mut String, who: &str) -> Option<Value> {
    let method = m.get("method").and_then(|x| x.as_str());
    if m.get("jsonrpc").and_then(|x| x.as_str()) != Some("2.0") || method.is_none() {
        if m.get("id").is_some() && m.get("method").is_none() {
            return None; // a reply to us
        }
        return Some(json!({ "jsonrpc": "2.0", "id": m.get("id").cloned().unwrap_or(Value::Null), "error": { "code": -32600, "message": "Invalid request" } }));
    }
    let id = m.get("id").cloned().unwrap_or(Value::Null);
    if id.is_null() {
        return None; // a notification needs no answer
    }
    let ok = |result: Value| Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    let p = m.get("params").cloned().unwrap_or(json!({}));
    match method.unwrap() {
        "initialize" => {
            let client = p.pointer("/clientInfo/name").and_then(|n| n.as_str()).unwrap_or(who);
            let folder = folder_for_client(client);
            *new_session = hex(&sha256(random_id(16).as_bytes())[..16]);
            with(|s| s.sessions.insert(new_session.clone(), folder.clone()));
            let mut mm = saved(b);
            mm.insert("client".into(), json!(folder));
            save(b, mm);
            let asked = p.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("");
            ok(json!({
                "protocolVersion": if VERSIONS.contains(&asked) { asked } else { VERSIONS[0] },
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "skystash", "title": "SkyStash", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "SkyStash stores files in the user's own Telegram account. Use save_project to back up a project folder and restore_project to bring one back. Projects are kept in a folder named after this AI tool. Nothing can be deleted from here; the user deletes files in the SkyStash app.",
            }))
        }
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({ "tools": tools() })),
        "tools/call" => {
            let top = with(|s| s.sessions.get(session).cloned())
                .or_else(|| if who.is_empty() { None } else { Some(folder_for_client(who)) })
                .or_else(|| saved(b).get("client").and_then(|c| c.as_str()).map(String::from))
                .unwrap_or_else(|| "AI".into());
            let name = p.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
            let args = p.get("arguments").cloned().unwrap_or(json!({}));
            match tool(b, &name, &args, &top) {
                Ok(text) => ok(json!({ "content": [{ "type": "text", "text": text }] })),
                Err(e) => ok(json!({ "content": [{ "type": "text", "text": e.to_string() }], "isError": true })),
            }
        }
        other => Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("Method not found: {other}") } })),
    }
}

fn project_folder(top: &str, project: &str) -> Result<(String, String, String)> {
    let name = clean_name(project);
    if name.is_empty() {
        bail!("Give the project a name.");
    }
    if name == HISTORY_DIR {
        bail!("That name is used by SkyStash itself. Choose another project name.");
    }
    Ok((name.clone(), format!("/{top}/{name}"), format!("/{top}/{HISTORY_DIR}/{name}")))
}

fn tool(b: &Arc<Backend>, name: &str, args: &Value, top: &str) -> Result<String> {
    let d = b.drive().ok_or_else(|| anyhow!("SkyStash is locked or signed out. Ask the user to open and unlock it."))?;
    let arg = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let files = d.files();
    let files_in = |folder: &str| files.iter().filter(|f| skystash_core::model::is_inside(folder, &f.folder)).cloned().collect::<Vec<_>>();
    match name {
        "save_project" => {
            let src = arg("path");
            let root = PathBuf::from(&src);
            if !root.is_absolute() {
                bail!("Give the full path of the project folder.");
            }
            let meta = std::fs::metadata(&root).map_err(|_| anyhow!("That folder does not exist: {}", root.display()))?;
            if !meta.is_dir() {
                bail!("That is a file, not a folder: {}", root.display());
            }
            if root.parent().is_none() || root.components().count() <= 1 || Path::new(&src).file_name().is_none() {
                bail!("A whole drive cannot be saved as a project. Give a project folder.");
            }
            let given = arg("name");
            let base = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let (project, folder, history) = project_folder(top, if given.is_empty() { &base } else { &given })?;
            let r = b.save_project(&root, &folder, Some(&history))?;
            let mut lines = vec![format!("Project \"{project}\" is being saved to SkyStash in {folder}.")];
            lines.push(format!("{} to upload ({}), {} already up to date.", plural(r.queued, "file"), fmt_size(r.bytes), r.unchanged));
            if r.replaced > 0 {
                lines.push(format!("{} changed file{}: the old cop{} kept as version \"{}\".", r.replaced, if r.replaced == 1 { "" } else { "s" }, if r.replaced == 1 { "y is" } else { "ies are" }, r.stamp));
            }
            if r.ignored > 0 {
                lines.push(format!("{} ignored item{} left out (dependency folders, .gitignore entries, .env files).", r.ignored, if r.ignored == 1 { "" } else { "s" }));
            }
            if r.empty > 0 {
                lines.push(format!("{} empty file{} skipped: Telegram cannot store empty files.", r.empty, if r.empty == 1 { " was" } else { "s were" }));
            }
            if r.queued > 0 {
                lines.push("Uploads run in the background while SkyStash stays open. Use transfer_status to check progress.".into());
            }
            Ok(lines.join("\n"))
        }
        "list_projects" => {
            let base = format!("/{top}");
            let projects: Vec<String> = d.folders().into_iter().filter(|f| f.starts_with(&format!("{base}/")) && !f[base.len() + 1..].contains('/') && *f != format!("{base}/{HISTORY_DIR}")).collect();
            if projects.is_empty() {
                return Ok(format!("No projects are saved in {base} yet."));
            }
            Ok(projects
                .iter()
                .map(|f| {
                    let fs = files_in(f);
                    let latest = fs.iter().map(|x| x.date).max().unwrap_or(0);
                    let size: i64 = fs.iter().map(|x| x.size).sum();
                    let day = if latest > 0 { chrono::DateTime::from_timestamp_millis(latest).map(|t| format!(", last saved {}", t.format("%Y-%m-%d"))).unwrap_or_default() } else { String::new() };
                    format!("{} - {}, {}{day}", &f[base.len() + 1..], plural(fs.len(), "file"), fmt_size(size as u64))
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "list_project_files" => {
            let (project, folder, _) = project_folder(top, &arg("project"))?;
            let fs = files_in(&folder);
            if fs.is_empty() {
                bail!("No saved project called \"{project}\". Use list_projects to see the names.");
            }
            let mut rows: Vec<String> = fs.iter().map(|f| format!("{} ({})", format!("{}/{}", f.folder, f.name)[folder.len() + 1..].to_string(), fmt_size(f.size as u64))).collect();
            rows.sort();
            let total = rows.len();
            rows.truncate(500);
            if total > 500 {
                rows.push(format!("... and {} more", total - 500));
            }
            Ok(rows.join("\n"))
        }
        "list_project_versions" => {
            let (project, folder, history) = project_folder(top, &arg("project"))?;
            if files_in(&folder).is_empty() {
                bail!("No saved project called \"{project}\". Use list_projects to see the names.");
            }
            let versions = skystash_core::project::project_versions(&files, &history);
            if versions.is_empty() {
                return Ok(format!("\"{project}\" has no older versions yet. One is kept each time a save changes files."));
            }
            Ok(versions.iter().map(|v| format!("{} - the project as it was before that save ({} changed file{})", v.stamp, v.files, if v.files == 1 { "" } else { "s" })).collect::<Vec<_>>().join("\n"))
        }
        "restore_project" => {
            let (project, folder, history) = project_folder(top, &arg("project"))?;
            let dest = PathBuf::from(arg("destination"));
            if !dest.is_absolute() {
                bail!("Give the full path of the folder to restore into.");
            }
            let meta = std::fs::metadata(&dest).map_err(|_| anyhow!("That destination folder does not exist: {}", dest.display()))?;
            if !meta.is_dir() {
                bail!("The destination is not a folder: {}", dest.display());
            }
            if files_in(&folder).is_empty() {
                bail!("No saved project called \"{project}\". Use list_projects to see the names.");
            }
            let version = arg("version");
            if !version.is_empty() && !skystash_core::project::project_versions(&files, &history).iter().any(|v| v.stamp == version) {
                bail!("\"{project}\" has no version \"{version}\". Use list_project_versions to see them.");
            }
            let target = dest.join(&project);
            if target.exists() && std::fs::read_dir(&target).map(|mut r| r.next().is_some()).unwrap_or(false) {
                bail!("{} already has files in it. Choose another destination so nothing is overwritten.", target.display());
            }
            let (n, bytes) = b.restore_project(&folder, &history, if version.is_empty() { None } else { Some(&version) }, &target)?;
            Ok(format!(
                "Restoring \"{project}\"{} ({}, {}) into {}. Downloads run in the background. Use transfer_status to check progress.",
                if version.is_empty() { String::new() } else { format!(" as it was before the save of {version}") },
                plural(n, "file"),
                fmt_size(bytes),
                target.display()
            ))
        }
        "transfer_status" => {
            let t = b.transfer_list();
            let waiting = t["waiting"].as_array().cloned().unwrap_or_default();
            let active = t["active"].as_bool().unwrap_or(false);
            let current = t["current"].as_str().unwrap_or("").to_string();
            let queued: Vec<&Value> = waiting.iter().filter(|j| j["status"] == "queued").collect();
            if !active && queued.is_empty() {
                return Ok("Nothing is uploading or downloading. Everything is finished.".into());
            }
            let mut up = queued.iter().filter(|j| j["kind"] == "upload").count();
            let mut down = queued.iter().filter(|j| j["kind"] == "download").count();
            match t["currentKind"].as_str() {
                Some("upload") => up += 1,
                Some("download") => down += 1,
                _ => {}
            }
            Ok(format!("{} and {} still to do.{}", plural(up, "upload"), plural(down, "download"), if current.is_empty() { String::new() } else { format!(" Working on: {current}.") }))
        }
        _ => bail!("Unknown tool: {name}"),
    }
}

// ---------- one-click links (claude-link.js, tool-links.js) ----------

fn home() -> PathBuf {
    #[cfg(debug_assertions)]
    if let Ok(h) = std::env::var("SKYSTASH_TEST_HOME") {
        return PathBuf::from(h);
    }
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default())
}

fn roaming() -> PathBuf {
    #[cfg(debug_assertions)]
    if let Ok(h) = std::env::var("SKYSTASH_TEST_HOME") {
        return PathBuf::from(h).join("AppData").join("Roaming");
    }
    PathBuf::from(std::env::var("APPDATA").unwrap_or_default())
}

/// Reads a settings file: None when missing; an error when it cannot be read safely.
fn read_json(file: &Path) -> Result<Option<Map<String, Value>>> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => bail!("The settings file could not be read, so nothing was changed: {}", file.display()),
    };
    if text.trim().is_empty() {
        return Ok(Some(Map::new()));
    }
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(m)) => Ok(Some(m)),
        _ => bail!("The settings file has something SkyStash cannot read (comments, maybe), so nothing was changed: {}", file.display()),
    }
}

/// Writes a settings file whole, keeping a backup of how it was.
fn write_json(file: &Path, data: &Map<String, Value>) -> Result<()> {
    if file.exists() {
        std::fs::copy(file, PathBuf::from(format!("{}.skystash-backup", file.display())))?;
    }
    let tmp = PathBuf::from(format!("{}.skystash-tmp", file.display()));
    std::fs::write(&tmp, serde_json::to_string_pretty(data)? + "\n")?;
    std::fs::rename(&tmp, file)?;
    Ok(())
}

struct Tool {
    id: &'static str,
    label: &'static str,
    grant: &'static str,
    desc: &'static str,
    file: fn() -> PathBuf,
    key: &'static str,
    typed: bool,
    /// Claude: counts as installed when its settings file exists.
    needs_file: bool,
}

const TOOLS: [Tool; 3] = [
    Tool { id: "claude", label: "Claude", grant: "Claude Code", desc: "Claude Code and the Code tab of the Claude desktop app", file: || home().join(".claude.json"), key: "mcpServers", typed: true, needs_file: true },
    Tool { id: "cursor", label: "Cursor", grant: "Cursor", desc: "The Cursor editor", file: || home().join(".cursor").join("mcp.json"), key: "mcpServers", typed: false, needs_file: false },
    Tool { id: "vscode", label: "VS Code", grant: "VS Code", desc: "Visual Studio Code (Copilot agent mode)", file: || roaming().join("Code").join("User").join("mcp.json"), key: "servers", typed: true, needs_file: false },
];

impl Tool {
    fn installed(&self) -> bool {
        let f = (self.file)();
        if self.needs_file { f.exists() } else { f.parent().map(|p| p.exists()).unwrap_or(false) }
    }
    fn entry(&self) -> Option<Value> {
        read_json(&(self.file)()).ok().flatten().and_then(|d| d.get(self.key).and_then(|k| k.get(NAME)).cloned())
    }
    fn linked(&self, url: &str) -> bool {
        self.entry().map(|e| e["url"] == url).unwrap_or(false)
    }
    fn link(&self, url: &str, token: &str) -> Result<()> {
        let file = (self.file)();
        if !self.installed() {
            if self.id == "claude" {
                bail!("Claude Code was not found on this computer. Install Claude Code or the Claude desktop app, open it once, then try again.");
            }
            bail!("That tool was not found on this computer. Install it, open it once, then try again.");
        }
        let mut data = read_json(&file)?.unwrap_or_default();
        let servers = data.entry(self.key.to_string()).or_insert_with(|| json!({}));
        let Some(servers) = servers.as_object_mut() else { bail!("The settings file has an unexpected shape, so nothing was changed: {}", file.display()) };
        let mut e = json!({ "url": url, "headers": { "Authorization": format!("Bearer {token}") } });
        if self.typed {
            e["type"] = json!("http");
        }
        servers.insert(NAME.into(), e);
        write_json(&file, &data)?;
        if self.entry().and_then(|e| e.pointer("/headers/Authorization").and_then(|a| a.as_str()).map(String::from)) != Some(format!("Bearer {token}")) {
            bail!("The settings could not be changed.");
        }
        Ok(())
    }
    fn unlink(&self) {
        let file = (self.file)();
        let Ok(Some(mut data)) = read_json(&file) else { return };
        let had = data.get_mut(self.key).and_then(|k| k.as_object_mut()).map(|k| k.remove(NAME).is_some()).unwrap_or(false);
        if had {
            let _ = write_json(&file, &data);
        }
    }
}

// The "save when you finish" rule in Claude's own instructions.
const RULE_TEXT: &str = "When you finish a piece of work in a project, save the project to SkyStash with the save_project tool (give it the full path of the project folder). If SkyStash does not answer, say so in one line and carry on.";
const RULE_START: &str = "<!-- skystash-rule:start -->";
const RULE_END: &str = "<!-- skystash-rule:end -->";

fn rule_file() -> PathBuf {
    home().join(".claude").join("CLAUDE.md")
}

fn rule_on() -> bool {
    std::fs::read_to_string(rule_file()).map(|t| t.contains(RULE_START) && t.contains(RULE_END)).unwrap_or(false)
}

fn rule_set(on: bool) -> Result<()> {
    let file = rule_file();
    if !file.parent().map(|p| p.exists()).unwrap_or(false) {
        bail!("Claude Code was not found on this computer.");
    }
    let mut text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => bail!("Claude's instructions file could not be read, so nothing was changed."),
    };
    if !text.is_empty() {
        std::fs::copy(&file, PathBuf::from(format!("{}.skystash-backup", file.display())))?;
    }
    if let (Some(a), Some(b)) = (text.find(RULE_START), text.find(RULE_END)) {
        if b > a {
            text = format!("{}\n{}", text[..a].trim_end(), text[b + RULE_END.len()..].trim_start()).trim().to_string();
        }
    }
    if on {
        text = format!("{}{RULE_START}\n## SkyStash backup\n{RULE_TEXT}\n{RULE_END}", if text.trim().is_empty() { String::new() } else { format!("{}\n\n", text.trim()) });
    }
    let tmp = PathBuf::from(format!("{}.skystash-tmp", file.display()));
    std::fs::write(&tmp, if text.is_empty() { String::new() } else { format!("{}\n", text.trim_end()) })?;
    std::fs::rename(&tmp, &file)?;
    Ok(())
}

/// Forgets links to Claude, Cursor and VS Code whose own settings no longer
/// point at SkyStash (removed there, or by an uninstall), so Settings never
/// shows a tool as linked when it is not.
fn prune_stale(b: &Backend) {
    let m = saved(b);
    let url = format!("{}/mcp", base());
    let all = grants(&m);
    let keep: Vec<Value> = all
        .iter()
        .filter(|g| match TOOLS.iter().find(|t| g["name"] == t.grant) {
            Some(t) => t.linked(&url),
            None => true, // a tool SkyStash cannot check: keep it
        })
        .cloned()
        .collect();
    if keep.len() != all.len() {
        let mut m = m;
        m.insert("grants".into(), json!(keep));
        save(b, m);
    }
}

/// Uninstall: no tool is linked any more.
pub fn forget_links(b: &Backend) {
    let mut m = saved(b);
    m.insert("grants".into(), json!([]));
    m.insert("clients".into(), json!([]));
    m.insert("on".into(), json!(false));
    save(b, m);
}

pub fn info(b: &Backend) -> Value {
    prune_stale(b);
    let mut i = raw_info(b);
    let url = i["url"].as_str().unwrap_or("").to_string();
    let linked = i["linked"].as_array().cloned().unwrap_or_default();
    let has = |name: &str| linked.iter().any(|g| g["name"] == name);
    i["tools"] = json!(TOOLS.iter().map(|t| json!({ "id": t.id, "label": t.label, "desc": t.desc, "grant": t.grant, "found": t.installed(), "linked": has(t.grant) && t.linked(&url) })).collect::<Vec<_>>());
    i["rule"] = json!({ "found": rule_file().parent().map(|p| p.exists()).unwrap_or(false), "on": rule_on(), "text": RULE_TEXT });
    json!({ "mcp": i })
}

fn unlink_tools(names: &[String]) {
    for t in &TOOLS {
        if names.iter().any(|n| n == t.grant) {
            t.unlink();
        }
    }
}

/// Uninstall: takes SkyStash out of every AI tool's settings and the rule out of Claude's instructions.
pub fn unlink_everything() {
    stop();
    for t in &TOOLS {
        t.unlink();
    }
    if rule_on() {
        let _ = rule_set(false);
    }
}

pub async fn call(b: &Arc<Backend>, channel: &str, args: &[Value]) -> Result<Value> {
    match channel {
        "mcp:info" => Ok(info(b)),
        "mcp:set" => {
            set_on(b, args.first().and_then(|v| v.as_bool()).unwrap_or(false));
            sync(b);
            tokio::time::sleep(Duration::from_millis(150)).await;
            Ok(info(b))
        }
        "mcp:connectTool" => {
            let id = args.first().and_then(|v| v.as_str()).unwrap_or("");
            let tool = TOOLS.iter().find(|t| t.id == id).ok_or_else(|| anyhow!("Unknown tool."))?;
            if !b.is_drive_open() {
                bail!("Unlock SkyStash first.");
            }
            set_on(b, true);
            sync(b);
            tokio::time::sleep(Duration::from_millis(150)).await;
            let i = raw_info(b);
            if !i["running"].as_bool().unwrap_or(false) {
                bail!("{}", i["error"].as_str().filter(|e| !e.is_empty()).unwrap_or("The connector could not start."));
            }
            let token = grant(b, tool.grant);
            if let Err(e) = tool.link(i["url"].as_str().unwrap_or(""), &token) {
                revoke(b, &json!(tool.grant));
                return Err(e);
            }
            Ok(info(b))
        }
        "mcp:unlink" => {
            let names = revoke(b, args.first().unwrap_or(&Value::Null));
            unlink_tools(&names);
            Ok(info(b))
        }
        "mcp:newToken" => {
            let names: Vec<String> = grants(&saved(b)).iter().filter_map(|g| g["name"].as_str().map(String::from)).collect();
            new_token(b);
            unlink_tools(&names);
            Ok(info(b))
        }
        "mcp:rule" => {
            rule_set(args.first().and_then(|v| v.as_bool()).unwrap_or(false))?;
            Ok(info(b))
        }
        _ => bail!("Unknown channel {channel}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects() {
        assert!(safe_redirect("http://127.0.0.1:3333/callback"));
        assert!(safe_redirect("http://localhost/cb"));
        assert!(safe_redirect("cursor://anysphere.cursor-retrieval/oauth"));
        assert!(!safe_redirect("https://evil.example/cb"));
        assert!(!safe_redirect("http://evil.example/cb"));
        assert!(!safe_redirect("javascript:alert(1)"));
        assert!(!safe_redirect("file:///c:/x"));
    }

    #[test]
    fn folders() {
        assert_eq!(folder_for_client("claude-code"), "Claude");
        assert_eq!(folder_for_client("Cursor"), "Cursor");
        assert_eq!(folder_for_client("Visual Studio Code"), "VS Code");
        assert_eq!(folder_for_client("openai-codex"), "ChatGPT");
        assert_eq!(folder_for_client("my tool!"), "My");
        assert_eq!(folder_for_client(""), "AI");
    }

    #[test]
    fn sizes_and_names() {
        assert_eq!(fmt_size(500), "500 B");
        assert_eq!(fmt_size(1536), "1.5 KB");
        assert_eq!(fmt_size(20 * 1024 * 1024), "20 MB");
        assert_eq!(clean_name("  my/proj:1 "), "my proj 1");
        assert_eq!(clean_name(".."), "");
    }

    #[test]
    fn query() {
        let q = parse_query("a=1&redirect_uri=http%3A%2F%2F127.0.0.1%3A5%2Fcb&s=a+b");
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:5/cb");
        assert_eq!(q["s"], "a b");
        assert_eq!(encode_component("a b/c"), "a%20b%2Fc");
    }
}
