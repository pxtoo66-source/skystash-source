//! Everything the screens ask for: the Rust copy of `src/main.js` and the
//! connection / transfer parts of `src/tg.js`. Answers keep the Electron
//! shapes, so the same screens (src/ui) work unchanged.
use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use grammers_client::{Client, SignInError};
use grammers_tl_types as tl;
use serde_json::{json, Map, Value};
use sha2::Digest;
use skystash_core::drive::{self, retry, rpc_name, Ctl, Drive, EncState, Progress, Stop, UploadJob, PART_SIZE};
use skystash_core::model::{self, Entry};
use skystash_core::telegram::{self, Connection};
use skystash_core::{crypt, gramjs, project, vault::Vault};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

pub const CHANNEL_TITLE: &str = "SkyStash Storage";
const OLD_CHANNEL_TITLE: &str = "TeleDrive Storage";
const CHANNEL_ABOUT: &str = "Files stored by SkyStash. Do not delete this channel.";
const CHANNEL_PHOTO: &[u8] = include_bytes!("../../../src/channel.jpg");

/// What the back end needs from the window.
pub trait Ui: Send + Sync {
    fn emit(&self, channel: &str, payload: Value);
    fn version(&self) -> String;
    fn downloads_dir(&self) -> PathBuf;
    fn documents_dir(&self) -> PathBuf;
}

/// Telegram's error codes, said in plain words.
pub fn friendly(e: &anyhow::Error) -> String {
    let name = rpc_name(e);
    let text = match name.as_str() {
        "PHONE_NUMBER_INVALID" => "That phone number is not valid. Include the country code, e.g. +1 555 123 4567.",
        "PHONE_CODE_INVALID" => "That code is not correct. Try again.",
        "PHONE_CODE_EXPIRED" => "That code has expired. Start again to get a new one.",
        "PHONE_CODE_EMPTY" => "Enter the code Telegram sent you.",
        "PASSWORD_HASH_INVALID" => "That two-step verification password is not correct.",
        "PHONE_NUMBER_BANNED" => "This phone number is banned from Telegram.",
        "PHONE_NUMBER_FLOOD" => "Too many attempts with this number. Try again later.",
        "API_ID_INVALID" => "The Telegram API keys are not valid.",
        "AUTH_KEY_UNREGISTERED" => "This session was signed out. Sign in again.",
        "CHANNEL_PRIVATE" => "The storage channel is missing in Telegram. Press Refresh to create a new one.",
        _ => "",
    };
    if !text.is_empty() {
        return text.into();
    }
    if let Some(grammers_mtsender::InvocationError::Rpc(r)) = e.downcast_ref::<grammers_mtsender::InvocationError>() {
        if r.name == "FLOOD_WAIT" {
            return format!("Telegram asks you to wait {} seconds before trying again.", r.value.unwrap_or(0));
        }
    }
    let s = e.to_string();
    if s.is_empty() { "Something went wrong.".into() } else { s }
}

fn channel_gone(e: &anyhow::Error) -> bool {
    let n = rpc_name(e);
    let s = e.to_string();
    ["CHANNEL_PRIVATE", "CHANNEL_INVALID", "CHAT_ID_INVALID"].iter().any(|c| n == *c || s.contains(c))
}

fn signed_out(e: &anyhow::Error) -> bool {
    let n = rpc_name(e);
    ["AUTH_KEY_UNREGISTERED", "SESSION_REVOKED", "USER_DEACTIVATED"].iter().any(|c| n.starts_with(c))
}

/// The app's built-in API keys (scrambled at build time, see build.rs).
fn baked_keys() -> Option<(i32, String)> {
    let p: Vec<&str> = env!("SKY_KEY_P").split('|').collect();
    if p.len() != 3 || p[1].is_empty() {
        return None;
    }
    let mut mask = B64.decode(p[0]).ok()?;
    mask.extend(B64.decode(p[2]).ok()?);
    let mixed = B64.decode(p[1]).ok()?;
    if mask.is_empty() {
        return None;
    }
    let plain: Vec<u8> = mixed.iter().enumerate().map(|(i, b)| b ^ mask[i % mask.len()] ^ ((i * 31 + 7) & 255) as u8).collect();
    let v: Value = serde_json::from_slice(&plain).ok()?;
    Some((v.get(0)?.as_i64()? as i32, v.get(1)?.as_str()?.to_string()))
}

// ---------- transfers ----------

enum Kind {
    Upload(Box<UploadJob>),
    Download { id: i32, dest: PathBuf },
    Mkdir(String),
}

struct Job {
    tid: u64,
    name: String,
    size: u64,
    kind: Kind,
    ctl: Arc<Ctl>,
}

impl Job {
    fn kind_name(&self) -> &'static str {
        match self.kind {
            Kind::Upload(_) => "upload",
            Kind::Download { .. } => "download",
            Kind::Mkdir(_) => "mkdir",
        }
    }
    fn fraction(&self) -> f64 {
        match &self.kind {
            Kind::Upload(u) if u.size > 0 => ((u.done as u64 * PART_SIZE as u64) as f64 / u.size as f64).min(1.0),
            _ => 0.0,
        }
    }
}

#[derive(Default)]
struct Transfers {
    next: u64,
    queue: VecDeque<Job>,
    paused: Vec<Job>,
    /// The running job's id, name, kind and control, plus its upload state.
    current: Option<(u64, Arc<Ctl>, Option<UploadJob>)>,
    current_info: Option<(String, &'static str)>,
    running: bool,
}

// ---------- the back end ----------

pub struct Backend {
    ui: Arc<dyn Ui>,
    pub vault: Mutex<Vault>,
    drive: RwLock<Option<Arc<Drive>>>,
    /// Background check of the saved channel after unlock.
    ready: tokio::sync::Mutex<Option<Result<(), String>>>,
    login: Mutex<Option<oneshot::Sender<String>>>,
    login_seq: Mutex<u64>,
    transfers: Mutex<Transfers>,
    /// Paths of files dropped onto the window, by drop number (see shim.js).
    pub drops: Mutex<BTreeMap<u64, Vec<String>>>,
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

impl Backend {
    pub fn new(ui: Arc<dyn Ui>, vault_file: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            ui,
            vault: Mutex::new(Vault::new(vault_file)),
            drive: RwLock::new(None),
            ready: tokio::sync::Mutex::new(None),
            login: Mutex::new(None),
            login_seq: Mutex::new(0),
            transfers: Mutex::new(Transfers { next: 1, ..Default::default() }),
            drops: Mutex::new(BTreeMap::new()),
        })
    }

    fn emit(&self, ch: &str, v: Value) {
        self.ui.emit(ch, v);
    }

    fn vget(&self, k: &str) -> Option<Value> {
        self.vault.lock().unwrap().get(k).cloned()
    }

    fn vstr(&self, k: &str) -> String {
        self.vault.lock().unwrap().get_str(k).unwrap_or_default()
    }

    fn vset(&self, v: Value) {
        let mut vault = self.vault.lock().unwrap();
        if vault.unlocked() {
            let _ = vault.set(obj(v));
        }
    }

    pub fn drive(&self) -> Option<Arc<Drive>> {
        self.drive.read().unwrap().clone()
    }

    fn need_drive(&self) -> Result<Arc<Drive>> {
        self.drive().ok_or_else(|| anyhow!("Unlock SkyStash first."))
    }

    fn stage(&self) -> &'static str {
        let v = self.vault.lock().unwrap();
        if !v.exists() {
            return "create";
        }
        if !v.unlocked() {
            return "locked";
        }
        if v.get_str("apiId").unwrap_or_default().is_empty() || v.get_str("apiHash").unwrap_or_default().is_empty() {
            return "keys";
        }
        drop(v);
        if self.drive().is_none() {
            return "login";
        }
        "drive"
    }

    pub fn is_drive_open(&self) -> bool {
        self.stage() == "drive"
    }

    /// The drive's list and settings, as the screens draw them.
    fn snapshot(&self) -> Value {
        match self.drive() {
            Some(d) => {
                let mut s = d.snapshot();
                s["enc"] = self.enc_status(&d);
                s
            }
            None => json!({ "files": [], "folders": [], "used": 0, "enc": { "on": false, "ready": false, "used": false } }),
        }
    }

    fn enc_status(&self, d: &Drive) -> Value {
        let e = self.vget("enc").and_then(|e| serde_json::from_value::<EncState>(e).ok());
        json!({ "on": e.as_ref().map(|e| e.on).unwrap_or(false), "ready": e.is_some(), "used": d.enc_sample().is_some() })
    }

    pub fn state(&self, extra: Value) -> Value {
        let mut s = obj(extra);
        let stage = self.stage();
        s.insert("stage".into(), json!(stage));
        s.insert("owner".into(), json!(false));
        let api_id = self.vget("apiId").filter(|v| !v.is_null() && v != "");
        s.insert("apiId".into(), api_id.unwrap_or(Value::Null));
        if stage == "drive" {
            s.insert("drive".into(), self.snapshot());
            let me = self.vget("me").unwrap_or(Value::Null);
            s.insert("me".into(), me.clone());
            let version = self.ui.version();
            if self.vstr("seenVersion") != version {
                self.vset(json!({ "seenVersion": version }));
                if let Some(items) = whats_new(&version) {
                    s.insert("news".into(), json!({ "version": version, "items": items }));
                }
            }
            if me.is_null() {
                if let Some(d) = self.drive() {
                    let me2 = self.clone_handle();
                    tokio::spawn(async move {
                        if let Ok(m) = me2.fetch_me(&d.conn.client).await {
                            me2.emit("me", m);
                            me2.emit("owner", json!({ "owner": false }));
                        }
                    });
                }
            }
        }
        Value::Object(s)
    }

    fn clone_handle(&self) -> Arc<Self> {
        // Every Backend lives in an Arc made by `new`; get it back from the global.
        crate::BACKEND.get().expect("backend").clone()
    }

    async fn fetch_me(&self, client: &Client) -> Result<Value> {
        let req = tl::functions::users::GetUsers { id: vec![tl::enums::InputUser::UserSelf] };
        let users = retry(|| client.invoke(&req)).await?;
        let Some(tl::enums::User::User(u)) = users.into_iter().next() else { bail!("no user") };
        let name = [u.first_name.clone(), u.last_name.clone()].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
        let name = if name.is_empty() { u.username.clone().unwrap_or_else(|| "You".into()) } else { name };
        let me = json!({ "name": name, "phone": u.phone.map(|p| format!("+{p}")).unwrap_or_default() });
        self.vset(json!({ "me": me }));
        Ok(me)
    }

    // ---------- unlock and connection ----------

    async fn after_unlock(&self) -> Value {
        if self.vstr("apiId").is_empty() {
            if let Some((id, hash)) = baked_keys() {
                self.vset(json!({ "apiId": id, "apiHash": hash }));
            }
        }
        if self.stage() != "login" {
            return self.state(json!({}));
        }
        match self.resume().await {
            Ok(_) => self.state(json!({})),
            Err(e) => {
                self.disconnect().await;
                self.state(json!({ "error": format!("Could not reach Telegram: {}", friendly(&e)) }))
            }
        }
    }

    /// Opens the saved login: shows the saved list at once and checks the
    /// channel in the background.
    async fn resume(&self) -> Result<bool> {
        let login = self.vstr("session");
        if login.is_empty() {
            return Ok(false);
        }
        let api_id: i32 = self.vstr("apiId").parse()?;
        let (id, hash) = (self.vstr("channelId"), self.vstr("channelHash"));
        let session = gramjs::parse(&login)?;
        let conn = Connection::from_session(&session, api_id).await?;
        let (id, hash) = if id.is_empty() || hash.is_empty() {
            let (i, h) = self.open_channel(&conn.client, None).await?;
            (i.to_string(), h.to_string())
        } else {
            (id, hash)
        };
        conn.close().await;
        let d = Arc::new(Drive::open(&login, api_id, id.parse()?, hash.parse()?).await?);
        if let Some(saved) = self.vget("index") {
            if let Ok(list) = serde_json::from_value::<Vec<Entry>>(saved) {
                d.set_items(list.into_iter().map(|e| (e.id, e)).collect());
            }
        }
        self.load_enc(&d);
        self.load_limits(&d);
        *self.drive.write().unwrap() = Some(d.clone());
        *self.ready.lock().await = None;
        let me = self.clone_handle();
        tokio::spawn(async move {
            let r = me.check_channel(&d).await;
            *me.ready.lock().await = Some(r.map_err(|e| e.to_string()));
            me.restore_uploads();
        });
        Ok(true)
    }

    /// Makes sure the saved channel still exists; brands it.
    async fn check_channel(&self, d: &Drive) -> Result<()> {
        let req = tl::functions::channels::GetChannels { id: vec![d.channel.clone()] };
        let chats = match d.call(&req).await? {
            tl::enums::messages::Chats::Chats(c) => c.chats,
            tl::enums::messages::Chats::Slice(c) => c.chats,
        };
        match chats.into_iter().next() {
            Some(tl::enums::Chat::Channel(c)) if !c.left => {
                if c.title == OLD_CHANNEL_TITLE {
                    self.rename_channel(d).await;
                }
                self.brand_channel(d).await;
                Ok(())
            }
            _ => Err(anyhow!("CHANNEL_PRIVATE")),
        }
    }

    /// Finds the storage channel (made here or on another device) or makes one.
    async fn open_channel(&self, client: &Client, skip: Option<i64>) -> Result<(i64, i64)> {
        let mut offset_date = 0;
        let mut offset_id = 0;
        let mut offset_peer = tl::enums::InputPeer::Empty;
        let mut found = None;
        'pages: for _ in 0..20 {
            let req = tl::functions::messages::GetDialogs { exclude_pinned: false, folder_id: None, offset_date, offset_id, offset_peer: offset_peer.clone(), limit: 100, hash: 0 };
            let res = retry(|| client.invoke(&req)).await?;
            let (dialogs, messages, chats) = match res {
                tl::enums::messages::Dialogs::Dialogs(d) => (d.dialogs, d.messages, d.chats),
                tl::enums::messages::Dialogs::Slice(d) => (d.dialogs, d.messages, d.chats),
                tl::enums::messages::Dialogs::NotModified(_) => break,
            };
            for c in &chats {
                if let tl::enums::Chat::Channel(c) = c {
                    if c.creator && !c.left && (c.title == CHANNEL_TITLE || c.title == OLD_CHANNEL_TITLE) && Some(c.id) != skip {
                        if let Some(h) = c.access_hash {
                            found = Some((c.id, h, c.title == OLD_CHANNEL_TITLE));
                            break 'pages;
                        }
                    }
                }
            }
            if dialogs.len() < 100 {
                break;
            }
            // next page starts after the last dialog
            let Some(last) = messages.last() else { break };
            if let tl::enums::Message::Message(m) = last {
                offset_date = m.date;
                offset_id = m.id;
            } else {
                break;
            }
            offset_peer = tl::enums::InputPeer::Empty;
            let _ = &mut offset_peer;
        }
        let (id, hash, old) = match found {
            Some(f) => f,
            None => {
                let req = tl::functions::channels::CreateChannel { broadcast: true, megagroup: false, for_import: false, forum: false, title: CHANNEL_TITLE.into(), about: CHANNEL_ABOUT.into(), geo_point: None, address: None, ttl_period: None };
                let u = retry(|| client.invoke(&req)).await?;
                let chats = match u {
                    tl::enums::Updates::Updates(x) => x.chats,
                    tl::enums::Updates::Combined(x) => x.chats,
                    _ => vec![],
                };
                let Some(tl::enums::Chat::Channel(c)) = chats.into_iter().find(|c| matches!(c, tl::enums::Chat::Channel(_))) else { bail!("Telegram did not make the storage channel.") };
                (c.id, c.access_hash.unwrap_or(0), false)
            }
        };
        self.vset(json!({ "channelId": id.to_string(), "channelHash": hash.to_string() }));
        if old {
            let req = tl::functions::channels::EditTitle { channel: tl::enums::InputChannel::Channel(tl::types::InputChannel { channel_id: id, access_hash: hash }), title: CHANNEL_TITLE.into() };
            let _ = retry(|| client.invoke(&req)).await;
        }
        Ok((id, hash))
    }

    async fn rename_channel(&self, d: &Drive) {
        let _ = d.call(&tl::functions::channels::EditTitle { channel: d.channel.clone(), title: CHANNEL_TITLE.into() }).await;
        let _ = d.call(&tl::functions::messages::EditChatAbout { peer: d.peer.clone(), about: CHANNEL_ABOUT.into() }).await;
    }

    /// Gives the storage channel the app's logo, once per logo.
    async fn brand_channel(&self, d: &Drive) {
        let sum: String = sha2::Sha256::digest(CHANNEL_PHOTO).iter().take(10).map(|b| format!("{b:02x}")).collect();
        let mark = format!("{}:{sum}", d.channel_id);
        if self.vstr("channelPhoto") == mark {
            return;
        }
        let file_id: i64 = rand::random::<i64>() >> 1;
        let parts: Vec<&[u8]> = CHANNEL_PHOTO.chunks(PART_SIZE).collect();
        for (i, bytes) in parts.iter().enumerate() {
            if d.call(&tl::functions::upload::SaveFilePart { file_id, file_part: i as i32, bytes: bytes.to_vec() }).await.is_err() {
                return;
            }
        }
        let photo = tl::enums::InputChatPhoto::InputChatUploadedPhoto(tl::types::InputChatUploadedPhoto {
            file: Some(tl::enums::InputFile::File(tl::types::InputFile { id: file_id, parts: parts.len() as i32, name: "logo.jpg".into(), md5_checksum: String::new() })),
            video: None,
            video_start_ts: None,
            video_emoji_markup: None,
        });
        if d.call(&tl::functions::channels::EditPhoto { channel: d.channel.clone(), photo }).await.is_ok() {
            self.vset(json!({ "channelPhoto": mark }));
        }
    }

    /// Waits for the background channel check; a failed check is tried again.
    async fn up(&self) -> Result<Arc<Drive>> {
        let d = self.need_drive()?;
        let mut ready = self.ready.lock().await;
        if let Some(Err(_)) = &*ready {
            let r = self.check_channel(&d).await;
            *ready = Some(r.map_err(|e| e.to_string()));
        }
        if let Some(Err(e)) = &*ready {
            let e = e.clone();
            *ready = None;
            return Err(anyhow!(e));
        }
        Ok(d)
    }

    fn persist(&self) {
        if let Some(d) = self.drive() {
            let list: Vec<Entry> = d.items().into_values().collect();
            self.vset(json!({ "index": list }));
        }
    }

    pub async fn disconnect(&self) {
        self.cancel_login();
        let d = self.drive.write().unwrap().take();
        {
            let mut t = self.transfers.lock().unwrap();
            if let Some((_, ctl, _)) = &t.current {
                ctl.pause.store(true, Ordering::SeqCst);
            }
            t.queue.clear();
            t.paused.clear();
        }
        if let Some(d) = d {
            d.conn.client.disconnect();
        }
    }

    /// Saves where every upload got, so it continues there next time.
    pub fn save_progress(&self) {
        let t = self.transfers.lock().unwrap();
        let mut list = vec![];
        let row = |u: &UploadJob, paused: bool| {
            let mut v = serde_json::to_value(u).unwrap_or(json!({}));
            v["name"] = json!(u.label());
            v["paused"] = json!(paused);
            v
        };
        if let Some((_, ctl, Some(u))) = &t.current {
            if !ctl.cancel.load(Ordering::SeqCst) {
                list.push(row(u, ctl.pause.load(Ordering::SeqCst)));
            }
        }
        for j in &t.queue {
            if let Kind::Upload(u) = &j.kind {
                list.push(row(u, false));
            }
        }
        for j in &t.paused {
            if let Kind::Upload(u) = &j.kind {
                list.push(row(u, true));
            }
        }
        drop(t);
        self.vset(json!({ "uploads": list }));
    }

    /// Puts back the uploads that were unfinished when the app last closed.
    fn restore_uploads(self: &Arc<Self>) {
        let Some(Value::Array(saved)) = self.vget("uploads") else { return };
        for mut u in saved {
            let paused = u.get("paused").and_then(|p| p.as_bool()).unwrap_or(false);
            // Electron may have saved numbers where strings are expected.
            if let Some(f) = u.get("fileId").cloned() {
                u["fileId"] = match f {
                    Value::String(s) if s.parse::<i64>().is_ok() => Value::String(s),
                    Value::Number(n) => Value::String(n.to_string()),
                    _ => Value::Null,
                };
            }
            if u.get("replaces").map(|r| r.is_null()).unwrap_or(false) {
                u["replaces"] = json!([]);
            }
            let Ok(mut job) = serde_json::from_value::<UploadJob>(u) else { continue };
            let Ok(meta) = std::fs::metadata(&job.src) else { continue };
            let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
            let same = mtime == job.mtime && (job.group.is_some() || meta.len() == job.size);
            if !same {
                job.file_id = None;
                job.done = 0;
                if let Some(e) = &mut job.enc {
                    e.v = drive::new_iv();
                }
            }
            job.mtime = mtime;
            self.enqueue(Kind::Upload(Box::new(job)), paused);
        }
    }

    fn load_enc(&self, d: &Drive) {
        *d.enc.lock().unwrap() = self.vget("enc").and_then(|e| serde_json::from_value::<EncState>(e).ok()).filter(|e| !e.key.is_empty());
    }

    fn limits(&self) -> Value {
        let l = self.vget("limits").unwrap_or(json!({}));
        let n = |k: &str| l.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0) as u64;
        json!({ "up": n("up"), "down": n("down") })
    }

    fn load_limits(&self, d: &Drive) {
        let l = self.limits();
        d.limiter.up.store(l["up"].as_u64().unwrap_or(0), Ordering::SeqCst);
        d.limiter.down.store(l["down"].as_u64().unwrap_or(0), Ordering::SeqCst);
        d.limiter.reset();
    }

    // ---------- sign-in ----------

    fn cancel_login(&self) {
        self.login.lock().unwrap().take();
        *self.login_seq.lock().unwrap() += 1;
    }

    /// Asks the screen for the phone, code or password; None when cancelled.
    async fn ask(&self, step: &str) -> Option<String> {
        let (tx, rx) = oneshot::channel();
        *self.login.lock().unwrap() = Some(tx);
        self.emit("login", json!({ "step": step }));
        rx.await.ok()
    }

    pub fn provide(&self, value: &str) {
        if let Some(tx) = self.login.lock().unwrap().take() {
            let _ = tx.send(value.trim().to_string());
        }
    }

    /// Phone -> code -> (two-step password). Errors in between are shown and asked again.
    async fn login(&self, phone: String) -> Result<()> {
        self.disconnect().await;
        let seq = {
            let mut s = self.login_seq.lock().unwrap();
            *s += 1;
            *s
        };
        let alive = || *self.login_seq.lock().unwrap() == seq;
        let api_id: i32 = self.vstr("apiId").parse()?;
        let api_hash = self.vstr("apiHash");
        let conn = Connection::fresh(api_id);
        let client = conn.client.clone();
        let result: Result<()> = async {
            let mut phone = phone;
            let token = loop {
                match client.request_login_code(&phone, &api_hash).await {
                    Ok(t) => break t,
                    Err(e) => {
                        let e = anyhow::Error::from(e);
                        let n = rpc_name(&e);
                        if n == "API_ID_INVALID" || n == "PHONE_NUMBER_BANNED" || n.starts_with("FLOOD") || !alive() {
                            return Err(e);
                        }
                        self.emit("login", json!({ "error": friendly(&e) }));
                        phone = self.ask("phone").await.ok_or_else(|| anyhow!("cancelled"))?;
                    }
                }
            };
            let mut password_token = None;
            loop {
                let code = self.ask("code").await.ok_or_else(|| anyhow!("cancelled"))?;
                match client.sign_in(&token, &code).await {
                    Ok(_) => break,
                    Err(SignInError::PasswordRequired(t)) => {
                        password_token = Some(t);
                        break;
                    }
                    Err(SignInError::InvalidCode) => self.emit("login", json!({ "error": "That code is not correct. Try again." })),
                    Err(SignInError::SignUpRequired) => bail!("This phone number has no Telegram account yet. Make one in the Telegram app first."),
                    Err(SignInError::Other(e)) => {
                        let e = anyhow::Error::from(e);
                        if rpc_name(&e) == "PHONE_CODE_EXPIRED" {
                            return Err(e);
                        }
                        self.emit("login", json!({ "error": friendly(&e) }));
                    }
                    Err(SignInError::InvalidPassword(_)) => bail!("Sign-in did not complete."),
                }
            }
            while let Some(t) = password_token.take() {
                let pw = self.ask("password").await.ok_or_else(|| anyhow!("cancelled"))?;
                match client.check_password(t, pw.as_bytes()).await {
                    Ok(_) => {}
                    Err(SignInError::InvalidPassword(t2)) => {
                        self.emit("login", json!({ "error": "That two-step verification password is not correct." }));
                        password_token = Some(t2);
                    }
                    Err(SignInError::Other(e)) => return Err(e.into()),
                    Err(e) => bail!("{e}"),
                }
            }
            Ok(())
        }
        .await;
        if let Err(e) = result {
            conn.close().await;
            if !alive() || e.to_string() == "cancelled" {
                bail!("cancelled");
            }
            return Err(e);
        }
        let login = gramjs::write(&conn.export()?);
        self.vset(json!({ "session": login }));
        let _ = self.fetch_me(&client).await;
        let skip = None;
        let (id, hash) = self.open_channel(&client, skip).await?;
        conn.close().await;
        let d = Arc::new(Drive::open(&login, api_id, id, hash).await?);
        self.load_enc(&d);
        self.load_limits(&d);
        *self.drive.write().unwrap() = Some(d.clone());
        *self.ready.lock().await = Some(Ok(()));
        let _ = d.refresh().await;
        self.persist();
        self.brand_channel(&d).await;
        Ok(())
    }

    async fn logout(&self) {
        if let Some(d) = self.drive() {
            let _ = d.conn.client.invoke(&tl::functions::auth::LogOut {}).await;
        }
        self.vset(json!({ "session": "", "channelId": "", "channelHash": "", "channelPhoto": "", "me": null, "index": null, "uploads": null }));
        self.disconnect().await;
    }

    /// The channel was deleted in Telegram: make a new one so the app keeps working.
    async fn recover(&self) -> Result<()> {
        let old = self.need_drive()?;
        let login = self.vstr("session");
        let api_id: i32 = self.vstr("apiId").parse()?;
        self.vset(json!({ "channelId": "", "channelHash": "", "channelPhoto": "" }));
        let (id, hash) = self.open_channel(&old.conn.client, Some(old.channel_id)).await?;
        let d = Arc::new(Drive::open(&login, api_id, id, hash).await?);
        self.load_enc(&d);
        self.load_limits(&d);
        *self.drive.write().unwrap() = Some(d.clone());
        *self.ready.lock().await = Some(Ok(()));
        old.conn.client.disconnect();
        self.persist();
        self.emit("changed", self.snapshot());
        self.emit("notice", json!("Your storage channel was deleted in Telegram, so a new empty one was created."));
        Ok(())
    }

    /// Runs a drive action; handles a signed-out session and a deleted channel.
    async fn healing<F, Fut>(&self, f: F) -> Result<Value>
    where
        F: Fn(Arc<Drive>) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let run = async {
            let d = self.up().await?;
            f(d).await
        };
        match run.await {
            Ok(()) => {
                self.persist();
                Ok(json!({ "drive": self.snapshot() }))
            }
            Err(e) if signed_out(&e) => {
                self.vset(json!({ "session": "", "me": null, "index": null }));
                self.disconnect().await;
                Ok(self.state(json!({ "error": "You were signed out of Telegram. Sign in again." })))
            }
            Err(e) if channel_gone(&e) => {
                self.recover().await?;
                f(self.need_drive()?).await?;
                self.persist();
                Ok(json!({ "drive": self.snapshot() }))
            }
            Err(e) => Err(e),
        }
    }

    // ---------- transfers ----------

    fn enqueue(self: &Arc<Self>, kind: Kind, paused: bool) {
        let (name, size) = match &kind {
            Kind::Upload(u) => (u.label(), u.size),
            Kind::Download { id, .. } => self.drive().and_then(|d| d.file(*id)).map(|f| (f.name, f.size as u64)).unwrap_or(("file".into(), 0)),
            Kind::Mkdir(f) => (f.rsplit('/').next().unwrap_or("folder").to_string(), 0),
        };
        let mut t = self.transfers.lock().unwrap();
        let tid = t.next;
        t.next += 1;
        let job = Job { tid, name, size, kind, ctl: Arc::new(Ctl::default()) };
        if paused {
            self.report(&job, "paused", job.fraction(), None, 0.0);
            t.paused.push(job);
        } else {
            self.report(&job, "queued", job.fraction(), None, 0.0);
            t.queue.push_back(job);
        }
        drop(t);
        self.save_progress();
        self.pump();
    }

    fn report(&self, job: &Job, status: &str, progress: f64, error: Option<String>, speed: f64) {
        self.emit("transfer", json!({ "tid": job.tid, "kind": job.kind_name(), "name": job.name, "size": job.size, "status": status, "progress": progress, "error": error, "speed": speed }));
    }

    fn pump(self: &Arc<Self>) {
        {
            let mut t = self.transfers.lock().unwrap();
            if t.running {
                return;
            }
            t.running = true;
        }
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let job = {
                    let mut t = me.transfers.lock().unwrap();
                    match t.queue.pop_front() {
                        Some(j) => {
                            let up = if let Kind::Upload(u) = &j.kind { Some((**u).clone()) } else { None };
                            t.current = Some((j.tid, j.ctl.clone(), up));
                            t.current_info = Some((j.name.clone(), j.kind_name()));
                            j
                        }
                        None => {
                            t.running = false;
                            t.current = None;
                            t.current_info = None;
                            break;
                        }
                    }
                };
                me.run(job).await;
                let mut t = me.transfers.lock().unwrap();
                t.current = None;
                t.current_info = None;
            }
        });
    }

    async fn run(self: &Arc<Self>, mut job: Job) {
        let Some(d) = self.drive() else { return };
        self.report(&job, "active", job.fraction(), None, 0.0);
        // progress: at most 5 updates a second, with a smoothed speed
        let last = Arc::new(Mutex::new((Instant::now() - Duration::from_secs(1), 0u64, Instant::now(), 0.0f64)));
        let me = self.clone();
        let (tid, kname, name, size) = (job.tid, job.kind_name(), job.name.clone(), job.size);
        let progress: Progress = Arc::new(move |done, total| {
            let mut l = last.lock().unwrap();
            let now = Instant::now();
            if now.duration_since(l.0) < Duration::from_millis(200) {
                return;
            }
            let dt = now.duration_since(l.2).as_secs_f64();
            if dt > 0.0 && done >= l.1 {
                let inst = (done - l.1) as f64 / dt;
                l.3 = if l.3 > 0.0 { l.3 * 0.6 + inst * 0.4 } else { inst };
            }
            *l = (now, done, now, l.3);
            let frac = if total > 0 { (done as f64 / total as f64).min(1.0) } else { 0.0 };
            me.emit("transfer", json!({ "tid": tid, "kind": kname, "name": name, "size": size, "status": "active", "progress": frac, "error": null, "speed": l.3 }));
        });
        let ctl = job.ctl.clone();
        let waiting = {
            let me = self.clone();
            let (tid, name, size) = (job.tid, job.name.clone(), job.size);
            move |frac: f64| me.emit("transfer", json!({ "tid": tid, "kind": "upload", "name": name, "size": size, "status": "waiting", "progress": frac, "error": null, "speed": 0 }))
        };
        let result: Result<()> = match &mut job.kind {
            Kind::Upload(u) => {
                // Offline: keep trying until Telegram answers or refuses.
                let r = loop {
                    let r = d.upload(u, &ctl, Some(progress.clone())).await;
                    if let Some((_, _, Some(cur))) = &mut self.transfers.lock().unwrap().current {
                        *cur = (**u).clone();
                    }
                    match &r {
                        Err(e) if e.downcast_ref::<Stop>().is_none() && rpc_name(e).is_empty() && self.drive().is_some() && !ctl.cancel.load(Ordering::SeqCst) => {
                            waiting(if u.size > 0 { ((u.done as u64 * PART_SIZE as u64) as f64 / u.size as f64).min(1.0) } else { 0.0 });
                            tokio::time::sleep(Duration::from_secs(3)).await;
                        }
                        _ => break r,
                    }
                };
                r.map(|_| ())
            }
            Kind::Download { id, dest } => d.download(*id, dest, &ctl, Some(progress)).await.map(|_| ()),
            Kind::Mkdir(f) => d.ensure_folder(f).await,
        };
        match result {
            Ok(()) => self.report(&job, "done", 1.0, None, 0.0),
            Err(e) => match e.downcast_ref::<Stop>() {
                Some(Stop::Paused) if self.drive().is_some() => {
                    job.ctl = Arc::new(Ctl::default());
                    self.report(&job, "paused", job.fraction(), None, 0.0);
                    self.transfers.lock().unwrap().paused.push(job);
                    self.save_progress();
                    return;
                }
                Some(Stop::Paused) => return, // locked: stays saved for next time
                Some(Stop::Cancelled) => self.report(&job, "cancelled", 0.0, None, 0.0),
                None if channel_gone(&e) => {
                    if self.recover().await.is_ok() {
                        job.ctl = Arc::new(Ctl::default());
                        self.transfers.lock().unwrap().queue.push_front(job);
                        return;
                    }
                    self.report(&job, "error", 0.0, Some(friendly(&e)), 0.0);
                }
                None => self.report(&job, "error", 0.0, Some(friendly(&e)), 0.0),
            },
        }
        if !matches!(job.kind, Kind::Download { .. }) {
            self.persist();
            self.emit("changed", self.snapshot());
        }
        self.save_progress();
    }

    fn pause(&self, tid: u64) {
        let mut t = self.transfers.lock().unwrap();
        if let Some(i) = t.queue.iter().position(|j| j.tid == tid) {
            let j = t.queue.remove(i).unwrap();
            self.report(&j, "paused", j.fraction(), None, 0.0);
            t.paused.push(j);
        } else if let Some((ctid, ctl, Some(_))) = &t.current {
            if *ctid == tid {
                ctl.pause.store(true, Ordering::SeqCst);
            }
        }
        drop(t);
        self.save_progress();
    }

    fn resume_transfer(self: &Arc<Self>, tid: u64) {
        let mut t = self.transfers.lock().unwrap();
        if let Some(i) = t.paused.iter().position(|j| j.tid == tid) {
            let j = t.paused.remove(i);
            self.report(&j, "queued", j.fraction(), None, 0.0);
            t.queue.push_front(j);
        }
        drop(t);
        self.save_progress();
        self.pump();
    }

    fn cancel(&self, tid: u64) {
        let mut t = self.transfers.lock().unwrap();
        if let Some(i) = t.queue.iter().position(|j| j.tid == tid) {
            let j = t.queue.remove(i).unwrap();
            self.report(&j, "cancelled", 0.0, None, 0.0);
        } else if let Some(i) = t.paused.iter().position(|j| j.tid == tid) {
            let j = t.paused.remove(i);
            self.report(&j, "cancelled", 0.0, None, 0.0);
        } else if let Some((ctid, ctl, _)) = &t.current {
            if *ctid == tid {
                ctl.cancel.store(true, Ordering::SeqCst);
            }
        }
        drop(t);
        self.save_progress();
    }

    /// Local files or whole folders -> upload jobs under `folder`.
    pub fn enqueue_uploads(self: &Arc<Self>, paths: &[String], folder: &str) {
        let enc = self.drive().and_then(|d| d.new_enc());
        fn walk(me: &Arc<Backend>, p: &Path, dest: &str, enc: &Option<model::Enc>) {
            let Ok(meta) = std::fs::metadata(p) else { return };
            let base = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if meta.is_dir() {
                let sub = model::join_folder(dest, &base);
                let mut names: Vec<PathBuf> = std::fs::read_dir(p).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default();
                names.sort();
                if names.is_empty() {
                    me.enqueue(Kind::Mkdir(sub.clone()), false);
                }
                for n in names {
                    walk(me, &n, &sub, enc);
                }
            } else if meta.is_file() {
                let enc = enc.as_ref().map(|e| model::Enc { v: drive::new_iv(), ..e.clone() });
                if let Ok(jobs) = UploadJob::for_file(p, dest, enc) {
                    for j in jobs {
                        me.enqueue(Kind::Upload(Box::new(j)), false);
                    }
                }
            }
        }
        for p in paths {
            walk(self, Path::new(p), &model::norm_folder(folder), &enc);
        }
    }

    fn enqueue_downloads(self: &Arc<Self>, ids: &[i32], dir: &Path) {
        for id in ids {
            self.enqueue(Kind::Download { id: *id, dest: dir.to_path_buf() }, false);
        }
    }

    fn enqueue_folder_download(self: &Arc<Self>, folder: &str, dir: &Path) {
        let folder = model::norm_folder(folder);
        let base = model::parent_of(&folder);
        let Some(d) = self.drive() else { return };
        for f in d.files() {
            if model::is_inside(&folder, &f.folder) {
                let rel = &f.folder[if base == "/" { 1 } else { base.len() + 1 }..];
                let dest = rel.split('/').fold(dir.to_path_buf(), |p, s| p.join(s));
                self.enqueue(Kind::Download { id: f.id, dest }, false);
            }
        }
    }

    // ---------- projects (AI tools) ----------

    pub fn projects(&self) -> Vec<project::Project> {
        match self.drive() {
            Some(d) => project::projects(&d.files(), &d.items()),
            None => vec![],
        }
    }

    /// Downloads a project (or an older version) into `target`.
    pub fn restore_project(self: &Arc<Self>, folder: &str, history: &str, stamp: Option<&str>, target: &Path) -> Result<(usize, u64)> {
        let d = self.need_drive()?;
        let files = d.files();
        let items = d.items();
        let list = project::project_files(&files, &items, folder, history, stamp);
        let mut bytes = 0;
        for (f, dir) in &list {
            let dest = if dir.is_empty() { target.to_path_buf() } else { dir.split('/').fold(target.to_path_buf(), |p, s| p.join(s)) };
            bytes += f.size as u64;
            self.enqueue(Kind::Download { id: f.id, dest }, false);
        }
        Ok((list.len(), bytes))
    }

    /// Saves a project folder: only new and changed files go up.
    pub fn save_project(self: &Arc<Self>, src: &Path, dest: &str, history: Option<&str>) -> Result<project::SaveResult> {
        let d = self.need_drive()?;
        let waiting: HashSet<String> = {
            let t = self.transfers.lock().unwrap();
            let cur = t.current.as_ref().and_then(|(_, _, u)| u.clone());
            cur.into_iter().chain(t.queue.iter().filter_map(|j| if let Kind::Upload(u) = &j.kind { Some((**u).clone()) } else { None })).map(|u| format!("{}\n{}", u.folder, u.src)).collect()
        };
        let (files, res, prune) = project::plan_save(src, dest, history, &d.files(), &d.items(), &waiting)?;
        for f in files {
            let enc = d.new_enc();
            if let Ok(mut jobs) = UploadJob::for_file(&f.abs, &f.dest, enc) {
                let n = jobs.len();
                for (i, j) in jobs.iter_mut().enumerate() {
                    j.stamp = Some(res.stamp.clone());
                    j.archive_to = f.archive_to.clone();
                    if i == n - 1 {
                        j.replaces = f.replaces.clone(); // only after the last piece is in
                    }
                }
                for j in jobs {
                    self.enqueue(Kind::Upload(Box::new(j)), false);
                }
            }
        }
        if !prune.is_empty() {
            let me = self.clone();
            tokio::spawn(async move {
                if let Some(d) = me.drive() {
                    if d.delete_messages(&prune).await.is_ok() {
                        me.persist();
                    }
                }
            });
        }
        Ok(res)
    }

    /// What is moving now, for the AI connector.
    pub fn transfer_list(&self) -> Value {
        let t = self.transfers.lock().unwrap();
        let row = |j: &Job, status: &str| json!({ "name": j.name, "kind": j.kind_name(), "size": j.size, "status": status });
        let mut out: Vec<Value> = t.queue.iter().map(|j| row(j, "queued")).collect();
        out.extend(t.paused.iter().map(|j| row(j, "paused")));
        let (current, kind) = t.current_info.clone().map(|(n, k)| (Value::from(n), Value::from(k))).unwrap_or((Value::Null, Value::Null));
        json!({ "active": t.current.is_some(), "current": current, "currentKind": kind, "waiting": out })
    }

    /// Asks where to save. Development builds can skip the box for tests.
    async fn pick_save_dir(&self) -> Option<PathBuf> {
        #[cfg(debug_assertions)]
        if let Ok(d) = std::env::var("SKYSTASH_TEST_DIR") {
            return Some(PathBuf::from(d));
        }
        rfd::AsyncFileDialog::new().set_title("Save to").set_directory(self.ui.downloads_dir()).pick_folder().await.map(|d| d.path().to_path_buf())
    }

    // ---------- the screens' calls ----------

    pub async fn call(self: &Arc<Self>, channel: &str, args: Vec<Value>) -> Value {
        match self.dispatch(channel, &args).await {
            Ok(Value::Object(mut m)) => {
                m.insert("ok".into(), json!(true));
                Value::Object(m)
            }
            Ok(_) => json!({ "ok": true }),
            Err(e) => json!({ "ok": false, "error": friendly(&e) }),
        }
    }

    async fn dispatch(self: &Arc<Self>, channel: &str, a: &[Value]) -> Result<Value> {
        let s = |i: usize| a.get(i).map(|v| v.as_str().map(String::from).unwrap_or_else(|| if v.is_null() { String::new() } else { v.to_string() })).unwrap_or_default();
        let ids = |i: usize| -> Vec<i32> { a.get(i).and_then(|v| v.as_array()).map(|x| x.iter().filter_map(|v| v.as_i64().map(|n| n as i32).or_else(|| v.as_str().and_then(|s| s.parse().ok()))).collect()).unwrap_or_default() };
        match channel {
            "state" => Ok(self.state(json!({}))),
            "vault:create" => {
                let pw = s(0);
                if self.vault.lock().unwrap().exists() {
                    bail!("A password is already set.");
                }
                if pw.chars().count() < 6 {
                    bail!("Use at least 6 characters.");
                }
                self.vault.lock().unwrap().create(&pw)?;
                Ok(self.after_unlock().await)
            }
            "vault:unlock" => {
                let pw = s(0);
                let ok = tokio::task::block_in_place(|| self.vault.lock().unwrap().unlock(&pw))?;
                if !ok {
                    bail!("Wrong password.");
                }
                Ok(self.after_unlock().await)
            }
            "vault:change" => {
                let (old, new) = (s(0), s(1));
                if new.chars().count() < 6 {
                    bail!("Use at least 6 characters.");
                }
                if !tokio::task::block_in_place(|| self.vault.lock().unwrap().change_password(&old, &new))? {
                    bail!("Wrong current password.");
                }
                Ok(json!({}))
            }
            "vault:lock" => {
                self.save_progress();
                self.disconnect().await;
                self.vault.lock().unwrap().lock();
                Ok(self.state(json!({})))
            }
            "vault:reset" => {
                self.disconnect().await;
                let file = self.vault.lock().unwrap().file().to_path_buf();
                let _ = std::fs::remove_file(&file);
                self.vault.lock().unwrap().lock();
                Ok(self.state(json!({})))
            }
            "keys:set" | "keys:replace" => {
                if channel == "keys:replace" {
                    bail!("Only the app owner can change the API keys.");
                }
                let id: i64 = s(0).trim().parse().map_err(|_| anyhow!("The API ID is a number."))?;
                let hash = s(1).trim().to_string();
                if id <= 0 {
                    bail!("The API ID is a number.");
                }
                if hash.len() != 32 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                    bail!("The API hash is 32 letters and digits.");
                }
                self.vset(json!({ "apiId": id, "apiHash": hash }));
                Ok(self.state(json!({})))
            }
            "login:start" => match self.login(s(0).trim().to_string()).await {
                Ok(()) => Ok(self.state(json!({}))),
                Err(e) if e.to_string() == "cancelled" => Ok(self.state(json!({}))),
                Err(e) => {
                    self.disconnect().await;
                    Err(e)
                }
            },
            "login:provide" => {
                self.provide(&s(0));
                Ok(json!({}))
            }
            "login:cancel" => {
                self.disconnect().await;
                Ok(self.state(json!({})))
            }
            "logout" => {
                self.logout().await;
                Ok(self.state(json!({})))
            }
            "enc:set" => {
                let pass = s(0);
                if pass.chars().count() < 8 {
                    bail!("Use at least 8 characters.");
                }
                let d = self.need_drive()?;
                let sample = d.enc_sample();
                let salt = match &sample {
                    Some(e) => e.s.clone(),
                    None => B64.encode(&sha2::Sha256::digest(format!("skystash-enc:{}", self.vstr("channelId")).as_bytes())[..16]),
                };
                let key = tokio::task::block_in_place(|| crypt::enc_key_from(&pass, &B64.decode(&salt).unwrap_or_default()));
                let check = crypt::enc_check(&key);
                if sample.map(|e| e.c != check).unwrap_or(false) {
                    bail!("That is not the passphrase your encrypted files were made with.");
                }
                self.vset(json!({ "enc": { "on": true, "salt": salt, "check": check, "key": B64.encode(key) } }));
                self.load_enc(&d);
                Ok(json!({ "drive": self.snapshot() }))
            }
            "enc:on" => {
                let mut e: EncState = self.vget("enc").and_then(|e| serde_json::from_value(e).ok()).filter(|e: &EncState| !e.key.is_empty()).ok_or_else(|| anyhow!("Set an encryption passphrase first."))?;
                e.on = a.first().and_then(|v| v.as_bool()).unwrap_or(false);
                self.vset(json!({ "enc": e }));
                if let Some(d) = self.drive() {
                    self.load_enc(&d);
                }
                Ok(json!({ "drive": self.snapshot() }))
            }
            "drive:refresh" => self.healing(|d| async move { d.refresh().await }).await,
            "drive:mkdir" => {
                let (p, n) = (s(0), s(1));
                self.healing(|d| {
                    let (p, n) = (p.clone(), n.clone());
                    async move { d.create_folder(&p, &n).await.map(|_| ()) }
                })
                .await
            }
            "drive:moveFolder" => {
                let (f, t) = (s(0), s(1));
                self.healing(|d| {
                    let (f, t) = (f.clone(), t.clone());
                    async move { d.move_folder(&f, &t).await }
                })
                .await
            }
            "drive:deleteFolder" => {
                let f = s(0);
                self.healing(|d| {
                    let f = f.clone();
                    async move { d.delete_folder(&f).await }
                })
                .await
            }
            "drive:deleteFiles" => {
                let list = ids(0);
                self.healing(|d| {
                    let list = list.clone();
                    async move { d.delete_files(&list).await }
                })
                .await
            }
            "drive:updateFile" => {
                let id = a.first().and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let ch = a.get(1).cloned().unwrap_or(json!({}));
                let name = ch.get("name").and_then(|v| v.as_str()).map(String::from);
                let folder = ch.get("folder").and_then(|v| v.as_str()).map(String::from);
                self.healing(|d| {
                    let (name, folder) = (name.clone(), folder.clone());
                    async move { d.update_file(id, name.as_deref(), folder.as_deref()).await }
                })
                .await
            }
            "drive:copy" => {
                let list = ids(0);
                let folders: Vec<String> = a.get(1).and_then(|v| v.as_array()).map(|x| x.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                let dest = if s(2).is_empty() { "/".to_string() } else { s(2) };
                self.healing(|d| {
                    let (list, folders, dest) = (list.clone(), folders.clone(), dest.clone());
                    async move { d.copy_items(&list, &folders, &dest).await }
                })
                .await
            }
            "limits:get" => Ok(json!({ "limits": self.limits() })),
            "limits:set" => {
                let l = a.first().cloned().unwrap_or(json!({}));
                let clean = |k: &str| -> Result<u64> {
                    let n = l.get(k).map(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).unwrap_or(f64::NAN)).unwrap_or(0.0);
                    if !n.is_finite() || n < 0.0 {
                        bail!("Type a number, or 0 for no limit.");
                    }
                    let n = n.floor() as u64;
                    if n > 0 && n < 16 {
                        bail!("The smallest limit is 16 KB/s.");
                    }
                    Ok(n.min(10_000_000))
                };
                let (up, down) = (clean("up")?, clean("down")?);
                self.vset(json!({ "limits": { "up": up, "down": down } }));
                if let Some(d) = self.drive() {
                    self.load_limits(&d);
                }
                Ok(json!({ "limits": self.limits() }))
            }
            "drive:thumb" => {
                let id = a.first().and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let data = match self.drive() {
                    Some(d) => d.thumbnail(id).await,
                    None => None,
                };
                Ok(json!({ "data": data }))
            }
            "upload:pick" => {
                let folder = s(0);
                let picked = rfd::AsyncFileDialog::new().set_title("Upload to SkyStash").pick_files().await;
                if let Some(files) = picked {
                    let paths: Vec<String> = files.iter().map(|f| f.path().to_string_lossy().to_string()).collect();
                    self.enqueue_uploads(&paths, &folder);
                }
                Ok(json!({}))
            }
            "upload:paths" => {
                let mut paths = vec![];
                for p in a.first().and_then(|v| v.as_array()).cloned().unwrap_or_default() {
                    let Some(p) = p.as_str() else { continue };
                    if let Some(n) = p.strip_prefix("\u{1}drop:").and_then(|n| n.parse::<u64>().ok()) {
                        // files dropped on the window: their paths come in a moment
                        for _ in 0..40 {
                            if let Some(list) = self.drops.lock().unwrap().remove(&n) {
                                paths.extend(list);
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    } else if !p.is_empty() {
                        paths.push(p.to_string());
                    }
                }
                self.enqueue_uploads(&paths, &s(1));
                Ok(json!({}))
            }
            "transfer:pause" => {
                self.pause(a.first().and_then(|v| v.as_u64()).unwrap_or(0));
                Ok(json!({}))
            }
            "transfer:resume" => {
                self.resume_transfer(a.first().and_then(|v| v.as_u64()).unwrap_or(0));
                Ok(json!({}))
            }
            "transfer:cancel" => {
                self.cancel(a.first().and_then(|v| v.as_u64()).unwrap_or(0));
                Ok(json!({}))
            }
            "download:files" | "download:folder" => {
                let Some(dir) = self.pick_save_dir().await else { return Ok(json!({ "dir": null })) };
                if channel == "download:files" {
                    self.enqueue_downloads(&ids(0), &dir);
                } else {
                    self.enqueue_folder_download(&s(0), &dir);
                }
                Ok(json!({ "dir": dir.to_string_lossy() }))
            }
            "projects:list" => Ok(json!({ "projects": self.projects() })),
            "projects:restore" => {
                let (folder, stamp) = (s(0), s(1));
                let p = self.projects().into_iter().find(|p| p.folder == folder).ok_or_else(|| anyhow!("That project is no longer there. Click Refresh."))?;
                if !stamp.is_empty() && !p.versions.iter().any(|v| v.stamp == stamp) {
                    bail!("That version is no longer there.");
                }
                let picked = rfd::AsyncFileDialog::new().set_title(format!("Restore \"{}\" into", p.name)).set_directory(self.ui.documents_dir()).pick_folder().await;
                let Some(dir) = picked else { return Ok(json!({ "dir": null })) };
                let target = dir.path().join(if stamp.is_empty() { p.name.clone() } else { format!("{} ({stamp})", p.name) });
                if target.exists() && std::fs::read_dir(&target).map(|mut r| r.next().is_some()).unwrap_or(false) {
                    bail!("{} already has files in it. Choose another folder so nothing is overwritten.", target.display());
                }
                let (files, _) = self.restore_project(&p.folder, &p.history, if stamp.is_empty() { None } else { Some(&stamp) }, &target)?;
                Ok(json!({ "dir": target.to_string_lossy(), "files": files }))
            }
            "app:info" => Ok(json!({ "installed": crate::install::is_installed_copy(), "version": self.ui.version() })),
            "app:uninstall" => {
                let keep = a.first().and_then(|v| v.as_bool()).unwrap_or(true);
                if keep {
                    crate::mcp::forget_links(self);
                }
                crate::uninstalling();
                crate::install::uninstall(keep)?;
                crate::quit_soon();
                Ok(json!({}))
            }
            ch if ch.starts_with("mcp:") => crate::mcp::call(self, ch, a).await,
            _ => bail!("Unknown channel {channel}"),
        }
    }
}

#[allow(dead_code)]
fn _unused() {
    let _ = telegram::channel_peer;
}

/// What changed in each version, shown once after the app updates.
/// Add the newest version at the top. Keep each line short and plain.
fn whats_new(version: &str) -> Option<Vec<&'static str>> {
    Some(match version {
        "0.4.2" => vec![
            "We updated the update problem 😄",
            "This version came to you by itself: SkyStash now updates on its own.",
            "Settings shows an AI tool as linked only when it really is.",
        ],
        _ => return None,
    })
}
