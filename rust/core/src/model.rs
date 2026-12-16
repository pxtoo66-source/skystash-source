//! What a stored message means: a file (or one piece of a split file) or a
//! folder marker. Same caption format and same saved-list shape as the
//! Electron app, so both versions read each other's drive and cache.
use grammers_tl_types as tl;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Enc {
    pub s: String,
    pub c: String,
    pub v: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: i32,
    #[serde(rename = "type")]
    pub kind: String, // "file" | "folder"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default)]
    pub date: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_index: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_count: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_size: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enc: Option<Enc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<String>,
}

pub fn norm_folder(p: &str) -> String {
    let parts: Vec<&str> = p.split('/').map(str::trim).filter(|s| !s.is_empty()).collect();
    format!("/{}", parts.join("/"))
}

pub fn join_folder(parent: &str, name: &str) -> String {
    norm_folder(&format!("{parent}/{name}"))
}

pub fn parent_of(p: &str) -> String {
    match p.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => norm_folder(&p[..i]),
    }
}

pub fn is_inside(folder: &str, candidate: &str) -> bool {
    candidate == folder || candidate.starts_with(&if folder == "/" { "/".to_string() } else { format!("{folder}/") })
}

/// The caption that describes a stored file (Electron's `fileMeta`).
pub fn file_meta(e: &Entry, folder: &str, name: &str) -> Value {
    let mut m = json!({ "td": 1, "p": folder, "n": name });
    let o = m.as_object_mut().unwrap();
    if let Some(g) = &e.group {
        o.insert("g".into(), json!(g));
        o.insert("i".into(), json!(e.part_index.unwrap_or(0)));
        o.insert("c".into(), json!(e.part_count.unwrap_or(0)));
        o.insert("s".into(), json!(e.total_size.unwrap_or(0)));
    }
    if let Some(enc) = &e.enc {
        o.insert("e".into(), json!(1));
        o.insert("es".into(), json!(enc.s));
        o.insert("ec".into(), json!(enc.c));
        o.insert("ev".into(), json!(enc.v));
    }
    if let Some(t) = e.mtime {
        o.insert("m".into(), json!(t));
    }
    if let Some(s) = &e.stamp {
        o.insert("v".into(), json!(s));
    }
    m
}

fn real_thumbs(doc: &tl::types::Document) -> bool {
    doc.thumbs.as_ref().map(|t| t.iter().any(|s| matches!(s, tl::enums::PhotoSize::Size(_) | tl::enums::PhotoSize::Progressive(_)))).unwrap_or(false)
}

pub fn document_of(m: &tl::types::Message) -> Option<&tl::types::Document> {
    match m.media.as_ref()? {
        tl::enums::MessageMedia::Document(d) => match d.document.as_ref()? {
            tl::enums::Document::Document(doc) => Some(doc),
            _ => None,
        },
        _ => None,
    }
}

fn doc_file_name(doc: &tl::types::Document) -> Option<String> {
    doc.attributes.iter().find_map(|a| match a {
        tl::enums::DocumentAttribute::Filename(f) => Some(f.file_name.clone()),
        _ => None,
    })
}

/// Electron's `_entry`: a raw message -> an entry, or None.
pub fn entry_of(m: &tl::types::Message) -> Option<Entry> {
    let meta: Option<Value> = if m.message.starts_with('{') {
        serde_json::from_str::<Value>(&m.message).ok().filter(|v| v.get("td") == Some(&json!(1)))
    } else {
        None
    };
    let s = |k: &str| meta.as_ref().and_then(|v| v.get(k)).and_then(|x| x.as_str()).map(String::from);
    let n = |k: &str| meta.as_ref().and_then(|v| v.get(k)).and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)).or_else(|| x.as_str().and_then(|s| s.parse().ok())));
    let date = m.date as i64 * 1000;
    if let Some(doc) = document_of(m) {
        let mut e = Entry {
            id: m.id,
            kind: "file".into(),
            name: Some(s("n").or_else(|| doc_file_name(doc)).unwrap_or_else(|| format!("file-{}", m.id))),
            folder: Some(norm_folder(&s("p").unwrap_or_default())),
            size: Some(doc.size),
            mime: Some(doc.mime_type.clone()),
            date,
            thumb: Some(real_thumbs(doc)),
            ..Default::default()
        };
        if let Some(g) = s("g") {
            e.group = Some(g);
            e.part_index = Some(n("i").unwrap_or(0) as i32);
            e.part_count = Some(n("c").unwrap_or(0) as i32);
            e.total_size = Some(n("s").filter(|x| *x > 0).unwrap_or(doc.size));
        }
        if n("e") == Some(1) {
            if let (Some(es), Some(ec), Some(ev)) = (s("es"), s("ec"), s("ev")) {
                e.enc = Some(Enc { s: es, c: ec, v: ev });
            }
        }
        e.mtime = n("m");
        e.stamp = meta.as_ref().and_then(|v| v.get("v")).map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string()));
        return Some(e);
    }
    if let Some(d) = s("d") {
        return Some(Entry { id: m.id, kind: "folder".into(), path: Some(norm_folder(&d)), date, ..Default::default() });
    }
    None
}

/// A file as the user sees it: the pieces of a split file become one.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LogicalFile {
    pub id: i32,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub name: String,
    pub folder: String,
    pub size: i64,
    pub mime: String,
    pub date: i64,
    pub thumb: bool,
    pub part_ids: Vec<i32>,
    pub enc: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub split: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part_count: Option<i32>,
}

pub fn logical(items: &BTreeMap<i32, Entry>) -> Vec<LogicalFile> {
    let mut groups: BTreeMap<String, Vec<&Entry>> = BTreeMap::new();
    let mut files = vec![];
    for e in items.values().filter(|e| e.kind == "file") {
        if let Some(g) = &e.group {
            groups.entry(g.clone()).or_default().push(e);
        } else {
            files.push(LogicalFile {
                id: e.id, kind: "file", name: e.name.clone().unwrap_or_default(), folder: e.folder.clone().unwrap_or_else(|| "/".into()),
                size: e.size.unwrap_or(0), mime: e.mime.clone().unwrap_or_default(), date: e.date, thumb: e.thumb.unwrap_or(false),
                part_ids: vec![e.id], enc: e.enc.is_some(), split: false, complete: None, part_count: None,
            });
        }
    }
    for mut parts in groups.into_values() {
        parts.sort_by_key(|p| p.part_index.unwrap_or(0));
        let first = parts[0];
        let count = first.part_count.unwrap_or(0);
        let complete = parts.len() as i32 == count && parts.iter().enumerate().all(|(i, p)| p.part_index == Some(i as i32));
        files.push(LogicalFile {
            id: first.id, kind: "file", name: first.name.clone().unwrap_or_default(), folder: first.folder.clone().unwrap_or_else(|| "/".into()),
            size: first.total_size.filter(|s| *s > 0).unwrap_or_else(|| parts.iter().map(|p| p.size.unwrap_or(0)).sum()),
            mime: first.mime.clone().unwrap_or_default(), date: parts.iter().map(|p| p.date).min().unwrap_or(0), thumb: false,
            part_ids: parts.iter().map(|p| p.id).collect(), enc: first.enc.is_some(), split: true, complete: Some(complete), part_count: Some(count),
        });
    }
    files
}

pub fn folders(items: &BTreeMap<i32, Entry>) -> Vec<String> {
    let mut set = BTreeSet::new();
    for e in items.values() {
        let mut cur = if e.kind == "file" { e.folder.clone().unwrap_or_default() } else { e.path.clone().unwrap_or_default() };
        cur = norm_folder(&cur);
        while cur != "/" {
            set.insert(cur.clone());
            cur = parent_of(&cur);
        }
    }
    set.into_iter().collect()
}
