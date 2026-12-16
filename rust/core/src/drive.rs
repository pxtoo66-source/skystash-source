//! The drive: list, upload, download, delete, move, copy, previews.
//! Mirrors `src/tg.js`. Every method takes `&self`, so screen actions and
//! several transfers can run at the same time.
use crate::crypt::crypt_part;
use crate::gramjs::{self, GramJsSession};
use crate::model::{self, Enc, Entry, LogicalFile};
use crate::telegram::{self, Connection};
use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use grammers_mtsender::InvocationError;
use grammers_tl_types as tl;
use rand::{Rng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

pub const PART_SIZE: usize = 512 * 1024;
/// grammers accepts answers up to 1 MB in total, so downloads use 512 KB parts too.
pub const DL_PART: usize = 512 * 1024;
pub const DL_CONNS: usize = 8;
const DL_MANY_FROM: i64 = 8 * 1024 * 1024;
/// Telegram refuses one file over 2 GB; bigger files go up as pieces of this size.
pub const PART_LIMIT: u64 = 1900 * 1024 * 1024;

pub type Progress = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// Lets the user pause or cancel a running transfer.
#[derive(Default)]
pub struct Ctl {
    pub cancel: AtomicBool,
    pub pause: AtomicBool,
}

#[derive(Debug, PartialEq)]
pub enum Stop {
    Cancelled,
    Paused,
}
impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", match self { Stop::Cancelled => "CANCELLED", Stop::Paused => "PAUSED" })
    }
}
impl std::error::Error for Stop {}

impl Ctl {
    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(Stop::Cancelled.into());
        }
        if self.pause.load(Ordering::SeqCst) {
            return Err(Stop::Paused.into());
        }
        Ok(())
    }
}

/// Upload and download speed limits in KB/s (0 = none), shared by every part.
#[derive(Default)]
pub struct Limiter {
    pub up: AtomicU64,
    pub down: AtomicU64,
    next: Mutex<[Option<Instant>; 2]>,
}

impl Limiter {
    pub async fn pace(&self, down: bool, bytes: usize) {
        let rate = if down { self.down.load(Ordering::SeqCst) } else { self.up.load(Ordering::SeqCst) } * 1024;
        if rate == 0 {
            return;
        }
        let wait = {
            let mut n = self.next.lock().unwrap();
            let slot = &mut n[down as usize];
            let now = Instant::now();
            let start = slot.filter(|s| *s > now).unwrap_or(now);
            *slot = Some(start + Duration::from_secs_f64(bytes as f64 / rate as f64));
            start.saturating_duration_since(now)
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    pub fn reset(&self) {
        *self.next.lock().unwrap() = [None, None];
    }
}

/// One Telegram file to send: a whole local file, or one piece of a big one.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UploadJob {
    pub src: String,
    pub file_name: String,
    pub folder: String,
    pub size: u64,
    #[serde(default)]
    pub mtime: Option<i64>,
    #[serde(default)]
    pub part_offset: u64,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub part_index: Option<i32>,
    #[serde(default)]
    pub part_count: Option<i32>,
    #[serde(default)]
    pub total_size: Option<i64>,
    #[serde(default)]
    pub enc: Option<Enc>,
    #[serde(default)]
    pub stamp: Option<String>,
    #[serde(default)]
    pub archive_to: Option<String>,
    #[serde(default)]
    pub replaces: Vec<i32>,
    /// Resume state: the Telegram upload id and the parts already sent in a row.
    #[serde(default)]
    pub file_id: Option<String>,
    #[serde(default)]
    pub done: u32,
}

impl UploadJob {
    /// The job(s) for one local file: one, or several pieces when it is over the limit.
    pub fn for_file(src: &Path, folder: &str, enc: Option<Enc>) -> Result<Vec<UploadJob>> {
        let meta = std::fs::metadata(src)?;
        let size = meta.len();
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
        let name = src.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
        let base = UploadJob { src: src.to_string_lossy().into(), file_name: name, folder: model::norm_folder(folder), size, mtime, ..Default::default() };
        if size <= PART_LIMIT {
            return Ok(vec![UploadJob { enc, ..base }]);
        }
        let group = format!("{:016x}", rand::thread_rng().gen::<u64>());
        let count = size.div_ceil(PART_LIMIT) as i32;
        Ok((0..count)
            .map(|i| {
                let offset = i as u64 * PART_LIMIT;
                UploadJob {
                    size: PART_LIMIT.min(size - offset),
                    part_offset: offset,
                    group: Some(group.clone()),
                    part_index: Some(i),
                    part_count: Some(count),
                    total_size: Some(size as i64),
                    enc: enc.as_ref().map(|e| Enc { v: new_iv(), ..e.clone() }),
                    ..base.clone()
                }
            })
            .collect())
    }

    /// What the transfer list shows.
    pub fn label(&self) -> String {
        match (self.part_index, self.part_count) {
            (Some(i), Some(c)) if c > 1 => format!("{} (part {} of {})", self.file_name, i + 1, c),
            _ => self.file_name.clone(),
        }
    }

    fn shape(&self) -> Entry {
        Entry {
            group: self.group.clone(),
            part_index: self.part_index,
            part_count: self.part_count,
            total_size: self.total_size,
            enc: self.enc.clone(),
            mtime: self.mtime,
            stamp: self.stamp.clone(),
            ..Default::default()
        }
    }
}

pub fn new_iv() -> String {
    let mut iv = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut iv);
    B64.encode(iv)
}

/// The optional encryption state kept in the vault (`enc`).
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct EncState {
    #[serde(default)]
    pub on: bool,
    pub salt: String,
    pub check: String,
    pub key: String,
}

pub struct Drive {
    pub session: GramJsSession,
    pub api_id: i32,
    pub conn: Connection,
    pub peer: tl::enums::InputPeer,
    pub channel: tl::enums::InputChannel,
    pub channel_id: i64,
    items: Mutex<BTreeMap<i32, Entry>>,
    pub enc: Mutex<Option<EncState>>,
    pub limiter: Limiter,
    thumbs: tokio::sync::Mutex<BTreeMap<i32, Option<String>>>,
}

/// The Telegram error name inside an error, or "".
pub fn rpc_name(e: &anyhow::Error) -> String {
    e.downcast_ref::<InvocationError>().and_then(|i| if let InvocationError::Rpc(r) = i { Some(r.name.clone()) } else { None }).unwrap_or_default()
}

/// True when Telegram itself said no, as opposed to a dropped connection.
fn is_refusal(e: &InvocationError) -> bool {
    matches!(e, InvocationError::Rpc(r) if [400, 401, 403, 406].contains(&r.code))
}

/// Runs one Telegram call; retries dropped connections and "slow down" answers.
pub async fn retry<T, F, Fut>(mut call: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, InvocationError>>,
{
    let mut tries = 0;
    loop {
        match tokio::time::timeout(Duration::from_secs(120), call()).await {
            Ok(Ok(v)) => return Ok(v),
            Ok(Err(e)) => {
                tries += 1;
                if is_refusal(&e) || tries > 8 {
                    return Err(e.into());
                }
                let wait = match &e {
                    InvocationError::Rpc(r) if r.name == "FLOOD_WAIT" => r.value.unwrap_or(2) as u64 * 1000 + 500,
                    _ => 1500,
                };
                tokio::time::sleep(Duration::from_millis(wait)).await;
            }
            Err(_) => {
                tries += 1;
                if tries > 8 {
                    bail!("Telegram did not answer in time.");
                }
            }
        }
    }
}

fn message_from_updates(u: tl::enums::Updates) -> Option<tl::types::Message> {
    let list = match u {
        tl::enums::Updates::Updates(x) => x.updates,
        tl::enums::Updates::Combined(x) => x.updates,
        _ => return None,
    };
    list.into_iter().find_map(|up| match up {
        tl::enums::Update::NewChannelMessage(tl::types::UpdateNewChannelMessage { message: tl::enums::Message::Message(m), .. }) => Some(m),
        tl::enums::Update::EditChannelMessage(tl::types::UpdateEditChannelMessage { message: tl::enums::Message::Message(m), .. }) => Some(m),
        _ => None,
    })
}

fn send_message(peer: &tl::enums::InputPeer, text: String) -> tl::functions::messages::SendMessage {
    tl::functions::messages::SendMessage {
        no_webpage: true,
        silent: true,
        background: false,
        clear_draft: false,
        noforwards: false,
        update_stickersets_order: false,
        invert_media: false,
        allow_paid_floodskip: false,
        peer: peer.clone(),
        reply_to: None,
        message: text,
        random_id: rand::thread_rng().gen(),
        reply_markup: None,
        entities: None,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_stars: None,
        suggested_post: None,
        rich_message: None,
    }
}

fn send_media(peer: &tl::enums::InputPeer, media: tl::enums::InputMedia, caption: String) -> tl::functions::messages::SendMedia {
    tl::functions::messages::SendMedia {
        silent: true,
        background: false,
        clear_draft: false,
        noforwards: false,
        update_stickersets_order: false,
        invert_media: false,
        allow_paid_floodskip: false,
        peer: peer.clone(),
        reply_to: None,
        media,
        message: caption,
        random_id: rand::thread_rng().gen(),
        reply_markup: None,
        entities: None,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_stars: None,
        suggested_post: None,
    }
}

impl Drive {
    pub async fn open(login: &str, api_id: i32, channel_id: i64, channel_hash: i64) -> Result<Self> {
        let session = gramjs::parse(login)?;
        let conn = Connection::from_session(&session, api_id).await?;
        Ok(Self {
            session,
            api_id,
            conn,
            peer: telegram::channel_peer(channel_id, channel_hash),
            channel: tl::enums::InputChannel::Channel(tl::types::InputChannel { channel_id, access_hash: channel_hash }),
            channel_id,
            items: Mutex::new(BTreeMap::new()),
            enc: Mutex::new(None),
            limiter: Limiter::default(),
            thumbs: tokio::sync::Mutex::new(BTreeMap::new()),
        })
    }

    pub async fn call<R: tl::RemoteCall>(&self, req: &R) -> Result<R::Return> {
        retry(|| self.conn.client.invoke(req)).await
    }

    // ---------- the list ----------

    pub fn items(&self) -> BTreeMap<i32, Entry> {
        self.items.lock().unwrap().clone()
    }

    pub fn set_items(&self, items: BTreeMap<i32, Entry>) {
        *self.items.lock().unwrap() = items;
    }

    pub fn put(&self, e: Entry) {
        self.items.lock().unwrap().insert(e.id, e);
    }

    /// Reads every message of the storage channel.
    pub async fn refresh(&self) -> Result<()> {
        let mut items = BTreeMap::new();
        let mut offset_id = 0;
        loop {
            let req = tl::functions::messages::GetHistory { peer: self.peer.clone(), offset_id, offset_date: 0, add_offset: 0, limit: 100, max_id: 0, min_id: 0, hash: 0 };
            let page = telegram::messages_of(self.call(&req).await?);
            for m in &page {
                offset_id = match m {
                    tl::enums::Message::Message(m) => {
                        if let Some(e) = model::entry_of(m) {
                            items.insert(e.id, e);
                        }
                        m.id
                    }
                    tl::enums::Message::Service(s) => s.id,
                    tl::enums::Message::Empty(s) => s.id,
                };
            }
            if page.len() < 100 {
                break;
            }
        }
        self.set_items(items);
        Ok(())
    }

    pub fn files(&self) -> Vec<LogicalFile> {
        model::logical(&self.items.lock().unwrap())
    }

    pub fn folders(&self) -> Vec<String> {
        model::folders(&self.items.lock().unwrap())
    }

    pub fn file(&self, id: i32) -> Option<LogicalFile> {
        self.files().into_iter().find(|f| f.id == id)
    }

    pub fn enc_status(&self) -> Value {
        let e = self.enc.lock().unwrap().clone();
        json!({ "on": e.as_ref().map(|e| e.on).unwrap_or(false), "ready": e.is_some(), "used": self.enc_sample().is_some() })
    }

    pub fn enc_sample(&self) -> Option<Enc> {
        self.items.lock().unwrap().values().find_map(|e| e.enc.clone())
    }

    /// What the screens show (Electron's `snapshot()`).
    pub fn snapshot(&self) -> Value {
        let files = self.files();
        let used: i64 = files.iter().map(|f| f.size).sum();
        json!({ "files": files, "folders": self.folders(), "used": used, "enc": self.enc_status() })
    }

    pub async fn get_messages(&self, ids: &[i32]) -> Result<Vec<tl::types::Message>> {
        let req = tl::functions::channels::GetMessages { channel: self.channel.clone(), id: ids.iter().map(|&id| tl::enums::InputMessage::Id(tl::types::InputMessageId { id })).collect() };
        Ok(telegram::messages_of(self.call(&req).await?).into_iter().filter_map(|m| if let tl::enums::Message::Message(m) = m { Some(m) } else { None }).collect())
    }

    // ---------- folders and captions ----------

    async fn add_marker(&self, p: &str) -> Result<()> {
        let u = self.call(&send_message(&self.peer, json!({ "td": 1, "d": p }).to_string())).await?;
        if let Some(e) = message_from_updates(u).and_then(|m| model::entry_of(&m)) {
            self.put(e);
        }
        Ok(())
    }

    pub async fn ensure_folder(&self, p: &str) -> Result<()> {
        let p = model::norm_folder(p);
        if p != "/" && !self.folders().contains(&p) {
            self.add_marker(&p).await?;
        }
        Ok(())
    }

    pub async fn create_folder(&self, parent: &str, name: &str) -> Result<String> {
        let clean = name.replace(['\\', '/'], " ").trim().to_string();
        if clean.is_empty() {
            bail!("Give the folder a name.");
        }
        let p = model::join_folder(parent, &clean);
        if self.folders().contains(&p) {
            bail!("A folder with that name already exists.");
        }
        self.add_marker(&p).await?;
        Ok(p)
    }

    pub async fn set_text(&self, id: i32, meta: &Value) -> Result<()> {
        let req = tl::functions::messages::EditMessage {
            no_webpage: true,
            invert_media: false,
            peer: self.peer.clone(),
            id,
            message: Some(meta.to_string()),
            media: None,
            reply_markup: None,
            entities: None,
            schedule_date: None,
            schedule_repeat_period: None,
            quick_reply_shortcut_id: None,
            rich_message: None,
        };
        match self.call(&req).await {
            Ok(_) => Ok(()),
            Err(e) if rpc_name(&e) == "MESSAGE_NOT_MODIFIED" => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub async fn delete_messages(&self, ids: &[i32]) -> Result<()> {
        for chunk in ids.chunks(100) {
            self.call(&tl::functions::channels::DeleteMessages { channel: self.channel.clone(), id: chunk.to_vec() }).await?;
            let mut items = self.items.lock().unwrap();
            for id in chunk {
                items.remove(id);
            }
        }
        Ok(())
    }

    pub async fn move_folder(&self, from: &str, to: &str) -> Result<()> {
        let (from, to) = (model::norm_folder(from), model::norm_folder(to));
        if from == "/" || from == to {
            return Ok(());
        }
        if model::is_inside(&from, &to) {
            bail!("A folder cannot be moved into itself.");
        }
        let swap = |p: &str| model::norm_folder(&format!("{}{}", to, &p[from.len()..]));
        let mut had_marker = false;
        for e in self.items().into_values() {
            if e.kind == "file" && model::is_inside(&from, e.folder.as_deref().unwrap_or("/")) {
                let folder = swap(e.folder.as_deref().unwrap_or("/"));
                self.set_text(e.id, &model::file_meta(&e, &folder, e.name.as_deref().unwrap_or(""))).await?;
                self.put(Entry { folder: Some(folder), ..e });
            } else if e.kind == "folder" && model::is_inside(&from, e.path.as_deref().unwrap_or("/")) {
                let p = swap(e.path.as_deref().unwrap_or("/"));
                self.set_text(e.id, &json!({ "td": 1, "d": p })).await?;
                self.put(Entry { path: Some(p), ..e });
                had_marker = true;
            }
        }
        if !had_marker {
            self.ensure_folder(&to).await?;
        }
        Ok(())
    }

    pub async fn delete_folder(&self, folder: &str) -> Result<()> {
        let folder = model::norm_folder(folder);
        if folder == "/" {
            bail!("The top folder cannot be deleted.");
        }
        let ids: Vec<i32> = self.items().values().filter(|e| model::is_inside(&folder, e.folder.as_deref().or(e.path.as_deref()).unwrap_or("/"))).map(|e| e.id).collect();
        self.delete_messages(&ids).await?;
        self.ensure_folder(&model::parent_of(&folder)).await
    }

    pub async fn delete_files(&self, ids: &[i32]) -> Result<()> {
        let mut folders = BTreeSet::new();
        let mut msg_ids = vec![];
        for id in ids {
            if let Some(f) = self.file(*id) {
                folders.insert(f.folder.clone());
                msg_ids.extend(f.part_ids);
            }
        }
        self.delete_messages(&msg_ids).await?;
        for f in folders {
            self.ensure_folder(&f).await?; // a folder does not vanish with its last file
        }
        Ok(())
    }

    /// Renames or moves a file (every piece of it).
    pub async fn update_file(&self, id: i32, name: Option<&str>, folder: Option<&str>) -> Result<()> {
        let f = self.file(id).ok_or_else(|| anyhow!("That file no longer exists."))?;
        let name = name.map(|n| n.replace(['\\', '/'], " ").trim().to_string()).unwrap_or(f.name.clone());
        if name.is_empty() {
            bail!("Give the file a name.");
        }
        let folder = folder.map(model::norm_folder).unwrap_or(f.folder.clone());
        if name == f.name && folder == f.folder {
            return Ok(());
        }
        for pid in f.part_ids {
            let Some(e) = self.items.lock().unwrap().get(&pid).cloned() else { continue };
            self.set_text(pid, &model::file_meta(&e, &folder, &name)).await?;
            self.put(Entry { name: Some(name.clone()), folder: Some(folder.clone()), ..e });
        }
        Ok(())
    }

    fn free_name(&self, folder: &str, name: &str) -> String {
        let files = self.files();
        let taken = |n: &str| files.iter().any(|f| f.folder == folder && f.name == n);
        if !taken(name) {
            return name.to_string();
        }
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => (&name[..i], &name[i..]),
            _ => (name, ""),
        };
        (1..).map(|i| format!("{stem} (copy{}){ext}", if i > 1 { format!(" {i}") } else { String::new() })).find(|n| !taken(n)).unwrap()
    }

    /// Copies files and folders into `dest` without uploading again.
    pub async fn copy_items(&self, ids: &[i32], folders: &[String], dest: &str) -> Result<()> {
        let dest = model::norm_folder(dest);
        let files = self.files();
        for id in ids {
            if let Some(f) = files.iter().find(|f| f.id == *id) {
                let name = self.free_name(&dest, &f.name);
                self.copy_file(f, &dest, &name).await?;
            }
        }
        for from in folders.iter().map(|f| model::norm_folder(f)) {
            if from == "/" {
                continue;
            }
            if model::is_inside(&from, &dest) {
                bail!("A folder cannot be copied into itself.");
            }
            let base = from.rsplit('/').next().unwrap_or("folder").to_string();
            let all = self.folders();
            let mut to = model::join_folder(&dest, &base);
            let mut i = 1;
            while all.contains(&to) {
                to = model::join_folder(&dest, &format!("{base} (copy{})", if i > 1 { format!(" {i}") } else { String::new() }));
                i += 1;
            }
            let inside: Vec<&LogicalFile> = files.iter().filter(|f| model::is_inside(&from, &f.folder)).collect();
            if inside.is_empty() {
                self.add_marker(&to).await?;
            }
            for f in inside {
                let folder = model::norm_folder(&format!("{}{}", to, &f.folder[from.len()..]));
                self.copy_file(f, &folder, &f.name).await?;
            }
        }
        Ok(())
    }

    async fn copy_file(&self, f: &LogicalFile, folder: &str, name: &str) -> Result<()> {
        let group = if f.split { Some(format!("{:016x}", rand::thread_rng().gen::<u64>())) } else { None };
        for m in self.get_messages(&f.part_ids).await? {
            let e = self.items.lock().unwrap().get(&m.id).cloned().ok_or_else(|| anyhow!("That file no longer exists."))?;
            let doc = model::document_of(&m).ok_or_else(|| anyhow!("That file no longer exists."))?;
            let shape = Entry { group: if f.split { group.clone() } else { None }, stamp: None, ..e };
            let meta = model::file_meta(&shape, folder, name);
            let media = tl::enums::InputMedia::Document(tl::types::InputMediaDocument {
                spoiler: false,
                id: tl::enums::InputDocument::Document(tl::types::InputDocument { id: doc.id, access_hash: doc.access_hash, file_reference: doc.file_reference.clone() }),
                video_cover: None,
                video_timestamp: None,
                ttl_seconds: None,
                query: None,
            });
            let u = self.call(&send_media(&self.peer, media, meta.to_string())).await?;
            if let Some(ne) = message_from_updates(u).and_then(|m| model::entry_of(&m)) {
                self.put(ne);
            }
        }
        Ok(())
    }

    // ---------- previews ----------

    /// Small preview of a file as a data: URL, or None. Kept in memory only.
    pub async fn thumbnail(&self, id: i32) -> Option<String> {
        let mut cache = self.thumbs.lock().await; // one at a time
        if let Some(t) = cache.get(&id) {
            return t.clone();
        }
        let got = async {
            let m = self.get_messages(&[id]).await.ok()?.into_iter().next()?;
            let doc = model::document_of(&m)?;
            let kinds: Vec<String> = doc
                .thumbs
                .as_ref()?
                .iter()
                .filter_map(|t| match t {
                    tl::enums::PhotoSize::Size(s) => Some(s.r#type.clone()),
                    tl::enums::PhotoSize::Progressive(s) => Some(s.r#type.clone()),
                    _ => None,
                })
                .collect();
            let kind = kinds.iter().find(|k| *k == "m").or(kinds.first())?.clone();
            let loc = tl::enums::InputFileLocation::InputDocumentFileLocation(tl::types::InputDocumentFileLocation { id: doc.id, access_hash: doc.access_hash, file_reference: doc.file_reference.clone(), thumb_size: kind });
            let f = self.call(&tl::functions::upload::GetFile { precise: false, cdn_supported: false, location: loc, offset: 0, limit: DL_PART as i32 }).await.ok()?;
            let tl::enums::upload::File::File(f) = f else { return None };
            Some(format!("data:image/jpeg;base64,{}", B64.encode(f.bytes)))
        }
        .await;
        cache.insert(id, got.clone());
        got
    }

    // ---------- encryption ----------

    pub fn key_for(&self, enc: &Enc) -> Option<[u8; 32]> {
        let e = self.enc.lock().unwrap().clone()?;
        if e.salt != enc.s || e.check != enc.c {
            return None;
        }
        B64.decode(e.key).ok()?.try_into().ok()
    }

    /// How a new upload is encrypted, or None when encryption is off.
    pub fn new_enc(&self) -> Option<Enc> {
        let e = self.enc.lock().unwrap().clone()?;
        if !e.on {
            return None;
        }
        Some(Enc { s: e.salt, c: e.check, v: new_iv() })
    }

    // ---------- upload ----------

    /// Sends one job, four parts at a time, continuing from `job.done`.
    /// Pausing keeps `job.file_id`/`job.done`, so the next call resumes.
    pub async fn upload(&self, job: &mut UploadJob, ctl: &Ctl, progress: Option<Progress>) -> Result<Entry> {
        if job.size == 0 {
            bail!("Telegram cannot store empty files.");
        }
        let key = match &job.enc {
            Some(enc) => {
                let k = self.key_for(enc).ok_or_else(|| anyhow!("This upload is encrypted. Enter your encryption passphrase in Settings, then add the file again."))?;
                let iv = <[u8; 16]>::try_from(B64.decode(&enc.v)?).map_err(|_| anyhow!("bad iv"))?;
                Some((k, iv))
            }
            None => None,
        };
        let total = job.size.div_ceil(PART_SIZE as u64) as u32;
        let big = job.size > 10 * 1024 * 1024;
        if job.file_id.is_none() {
            job.file_id = Some((rand::thread_rng().gen::<i64>() >> 1).abs().to_string());
            job.done = 0;
        }
        let file_id: i64 = job.file_id.as_ref().unwrap().parse()?;
        let next = Arc::new(AtomicUsize::new(job.done as usize));
        let finished = Arc::new(Mutex::new((job.done, BTreeSet::<u32>::new())));
        let sent = Arc::new(AtomicU64::new(job.done as u64 * PART_SIZE as u64));
        let (src, size, base) = (job.src.clone(), job.size, job.part_offset);
        let workers: Vec<_> = (0..4.min(total as usize))
            .map(|_| {
                let (next, finished, sent, progress, src) = (next.clone(), finished.clone(), sent.clone(), progress.clone(), src.clone());
                async move {
                    let mut f = tokio::fs::File::open(&src).await?;
                    loop {
                        ctl.check()?;
                        let i = next.fetch_add(1, Ordering::SeqCst);
                        if i >= total as usize {
                            return anyhow::Ok(());
                        }
                        let len = PART_SIZE.min((size - (i * PART_SIZE) as u64) as usize);
                        let mut bytes = vec![0u8; len];
                        f.seek(std::io::SeekFrom::Start(base + (i * PART_SIZE) as u64)).await?;
                        f.read_exact(&mut bytes).await?;
                        if let Some((k, iv)) = &key {
                            crypt_part(k, iv, (i * PART_SIZE) as u64, &mut bytes);
                        }
                        self.limiter.pace(false, len).await;
                        if big {
                            self.call(&tl::functions::upload::SaveBigFilePart { file_id, file_part: i as i32, file_total_parts: total as i32, bytes }).await?;
                        } else {
                            self.call(&tl::functions::upload::SaveFilePart { file_id, file_part: i as i32, bytes }).await?;
                        }
                        {
                            let mut fin = finished.lock().unwrap();
                            fin.1.insert(i as u32);
                            loop {
                                let want = fin.0;
                                if !fin.1.remove(&want) {
                                    break;
                                }
                                fin.0 += 1;
                            }
                        }
                        let d = sent.fetch_add(len as u64, Ordering::SeqCst) + len as u64;
                        if let Some(p) = &progress {
                            p(d.min(size), size);
                        }
                    }
                }
            })
            .collect();
        let results = futures::future::join_all(workers).await;
        job.done = finished.lock().unwrap().0;
        for r in results {
            r?;
        }
        let tg_name = match (&job.group, job.part_index) {
            (Some(_), Some(i)) => format!("{}.part{:03}", job.file_name, i + 1),
            _ => job.file_name.clone(),
        };
        let file = if big {
            tl::enums::InputFile::Big(tl::types::InputFileBig { id: file_id, parts: total as i32, name: tg_name.clone() })
        } else {
            tl::enums::InputFile::File(tl::types::InputFile { id: file_id, parts: total as i32, name: tg_name.clone(), md5_checksum: String::new() })
        };
        let caption = model::file_meta(&job.shape(), &job.folder, &job.file_name).to_string();
        let media = tl::enums::InputMedia::UploadedDocument(tl::types::InputMediaUploadedDocument {
            nosound_video: false,
            force_file: true,
            spoiler: false,
            file,
            thumb: None,
            mime_type: mime_for(&job.file_name).into(),
            attributes: vec![tl::enums::DocumentAttribute::Filename(tl::types::DocumentAttributeFilename { file_name: tg_name })],
            stickers: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        });
        let u = match self.call(&send_media(&self.peer, media, caption)).await {
            Ok(u) => u,
            Err(e) => {
                let n = rpc_name(&e);
                if n.starts_with("FILE_PART") || n == "FILE_ID_INVALID" || n.contains("MD5") {
                    // Telegram dropped the unfinished parts: send again from the start.
                    job.file_id = None;
                    job.done = 0;
                }
                return Err(e);
            }
        };
        let e = message_from_updates(u).and_then(|m| model::entry_of(&m)).ok_or_else(|| anyhow!("Telegram did not confirm the upload."))?;
        self.put(e.clone());
        // The older copy it replaces: kept as history, or removed.
        let old: Vec<i32> = job.replaces.iter().copied().filter(|id| *id != e.id).collect();
        if !old.is_empty() {
            if let Some(to) = &job.archive_to {
                for id in old {
                    let o = self.items.lock().unwrap().get(&id).cloned();
                    if let Some(o) = o {
                        if self.set_text(id, &model::file_meta(&o, to, o.name.as_deref().unwrap_or(""))).await.is_ok() {
                            self.put(Entry { folder: Some(to.clone()), ..o });
                        }
                    }
                }
            } else {
                let _ = self.delete_messages(&old).await;
            }
        }
        Ok(e)
    }

    // ---------- download ----------

    /// Downloads a file (all its pieces, decrypted) into `dest_dir`; returns the saved path.
    pub async fn download(&self, id: i32, dest_dir: &Path, ctl: &Ctl, progress: Option<Progress>) -> Result<PathBuf> {
        let f = self.file(id).ok_or_else(|| anyhow!("That file no longer exists."))?;
        if f.split && f.complete != Some(true) {
            bail!("This file did not finish uploading, so it cannot be downloaded yet.");
        }
        tokio::fs::create_dir_all(dest_dir).await?;
        let target = unique_path(&dest_dir.join(safe_name(&f.name)));
        let tmp = PathBuf::from(format!("{}.part", target.display()));
        let total = f.size as u64;
        let done = Arc::new(AtomicU64::new(0));
        let result: Result<()> = async {
            let out = Arc::new(tokio::sync::Mutex::new(tokio::fs::File::create(&tmp).await?));
            let mut at = 0u64;
            let msgs = self.get_messages(&f.part_ids).await?;
            for pid in &f.part_ids {
                let msg = msgs.iter().find(|m| m.id == *pid).ok_or_else(|| anyhow!("A piece of this file is missing in Telegram."))?;
                let doc = model::document_of(msg).ok_or_else(|| anyhow!("A piece of this file is missing in Telegram."))?.clone();
                let enc = self.items.lock().unwrap().get(pid).and_then(|e| e.enc.clone());
                let key = match enc {
                    None => None,
                    Some(enc) => Some((
                        self.key_for(&enc).ok_or_else(|| anyhow!("This file is encrypted. Enter your encryption passphrase in Settings to open it."))?,
                        <[u8; 16]>::try_from(B64.decode(&enc.v)?).map_err(|_| anyhow!("bad iv"))?,
                    )),
                };
                self.fetch(&doc, out.clone(), at, key, done.clone(), total, ctl, progress.clone()).await?;
                at += doc.size as u64;
            }
            out.lock().await.flush().await?;
            Ok(())
        }
        .await;
        if let Err(e) = result {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e);
        }
        tokio::fs::rename(&tmp, &target).await?;
        Ok(target)
    }

    /// One Telegram document, several parts at a time over several connections.
    #[allow(clippy::too_many_arguments)]
    async fn fetch(&self, doc: &tl::types::Document, out: Arc<tokio::sync::Mutex<tokio::fs::File>>, base: u64, key: Option<([u8; 32], [u8; 16])>, done: Arc<AtomicU64>, total: u64, ctl: &Ctl, progress: Option<Progress>) -> Result<()> {
        let size = doc.size as u64;
        let parts = size.div_ceil(DL_PART as u64) as usize;
        let location = tl::enums::InputFileLocation::InputDocumentFileLocation(tl::types::InputDocumentFileLocation {
            id: doc.id,
            access_hash: doc.access_hash,
            file_reference: doc.file_reference.clone(),
            thumb_size: String::new(),
        });
        let home = doc.dc_id == self.session.dc_id;
        // Each lane is its own connection: many internet lines give one connection little speed.
        let mut lanes = vec![self.conn.client.clone()];
        let mut extra = vec![];
        if doc.size >= DL_MANY_FROM && home {
            for _ in 0..DL_CONNS.min(parts) {
                if let Ok(c) = Connection::from_session(&self.session, self.api_id).await {
                    lanes.push(c.client.clone());
                    extra.push(c);
                }
            }
        }
        let dc = doc.dc_id;
        let next = Arc::new(AtomicUsize::new(0));
        let workers: Vec<_> = lanes
            .into_iter()
            .map(|client| {
                let (next, location, out, done, progress) = (next.clone(), location.clone(), out.clone(), done.clone(), progress.clone());
                async move {
                    loop {
                        ctl.check()?;
                        let i = next.fetch_add(1, Ordering::SeqCst);
                        if i >= parts {
                            return anyhow::Ok(());
                        }
                        let want = DL_PART.min((size - (i * DL_PART) as u64) as usize);
                        self.limiter.pace(true, want).await;
                        let req = tl::functions::upload::GetFile { precise: true, cdn_supported: false, location: location.clone(), offset: (i * DL_PART) as i64, limit: DL_PART as i32 };
                        let got = retry(|| async {
                            if home {
                                client.invoke(&req).await
                            } else {
                                client.invoke_in_dc(dc, &req).await
                            }
                        })
                        .await?;
                        let mut bytes = match got {
                            tl::enums::upload::File::File(f) => f.bytes,
                            tl::enums::upload::File::CdnRedirect(_) => bail!("CDN downloads are not supported."),
                        };
                        if bytes.len() != want {
                            bail!("Telegram sent a short part ({} of {} bytes).", bytes.len(), want);
                        }
                        if let Some((k, iv)) = &key {
                            crypt_part(k, iv, (i * DL_PART) as u64, &mut bytes);
                        }
                        {
                            let mut o = out.lock().await;
                            o.seek(std::io::SeekFrom::Start(base + (i * DL_PART) as u64)).await?;
                            o.write_all(&bytes).await?;
                        }
                        let d = done.fetch_add(bytes.len() as u64, Ordering::SeqCst) + bytes.len() as u64;
                        if let Some(p) = &progress {
                            p(d, total);
                        }
                    }
                }
            })
            .collect();
        let results = futures::future::join_all(workers).await;
        for c in extra {
            c.close().await;
        }
        for r in results {
            r?;
        }
        Ok(())
    }
}

fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "pdf" => "application/pdf",
        "txt" | "md" => "text/plain",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

pub fn safe_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if "<>:\"/\\|?*".contains(c) || (c as u32) < 32 { '_' } else { c }).collect();
    let t = s.trim_end_matches(['.', ' ']).to_string();
    if t.is_empty() {
        "file".into()
    } else {
        t
    }
}

pub fn unique_path(p: &Path) -> PathBuf {
    if !p.exists() {
        return p.to_path_buf();
    }
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = p.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    let dir = p.parent().unwrap_or(Path::new("."));
    (1..).map(|i| dir.join(format!("{stem} ({i}){ext}"))).find(|c| !c.exists()).unwrap()
}
