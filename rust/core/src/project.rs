//! Projects saved by AI tools: /<tool>/<project>, with older copies of
//! changed files in /<tool>/_history/<project>/<time of the save>/...
//! Mirrors the project part of `src/tg.js`.
use crate::model::{is_inside, join_folder, norm_folder, Entry, LogicalFile};
use anyhow::{bail, Result};
use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const HISTORY_DIR: &str = "_history";
pub const HISTORY_KEEP: usize = 5;
const PROJECT_FILE_LIMIT: usize = 3000;
const AI_FOLDERS: [&str; 8] = ["Claude", "Cursor", "VS Code", "ChatGPT", "Gemini", "Copilot", "Windsurf", "AI"];
const SKIP_DIRS: [&str; 13] = ["node_modules", ".git", ".hg", ".svn", ".venv", "venv", "__pycache__", ".next", ".nuxt", ".gradle", ".idea", ".vs", ".cache"];

/// A save's time as text that sorts by date and is fine as a folder name.
pub fn make_stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H.%M.%S").to_string()
}

struct Rule {
    neg: bool,
    dir_only: bool,
    re: Regex,
}

/// The patterns of a .gitignore file: names, folders/, *.ext, paths, ** and !negation.
fn gitignore_rules(text: &str) -> Vec<Rule> {
    let mut rules = vec![];
    for line in text.lines() {
        let mut line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let neg = line.starts_with('!');
        if neg {
            line = &line[1..];
        }
        let dir_only = line.ends_with('/');
        if dir_only {
            line = &line[..line.len() - 1];
        }
        let anchored = line.contains('/');
        let line = line.strip_prefix('/').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let mut re = String::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c == '*' {
                if chars.get(i + 1) == Some(&'*') {
                    i += 1;
                    if chars.get(i + 1) == Some(&'/') {
                        i += 1;
                        re.push_str("(?:.*/)?");
                    } else {
                        re.push_str(".*");
                    }
                } else {
                    re.push_str("[^/]*");
                }
            } else if c == '?' {
                re.push_str("[^/]");
            } else {
                re.push_str(&regex::escape(&c.to_string()));
            }
            i += 1;
        }
        let full = format!("{}{}$", if anchored { "^" } else { "(?:^|/)" }, re);
        if let Ok(re) = Regex::new(&full) {
            rules.push(Rule { neg, dir_only, re });
        }
    }
    rules
}

/// Says whether a project entry (relative path, is it a folder) is left out.
pub struct Ignore {
    rules: Vec<Rule>,
    secret: Regex,
    example: Regex,
}

impl Ignore {
    pub fn for_root(root: &Path) -> Self {
        let text = std::fs::read_to_string(root.join(".gitignore")).unwrap_or_default();
        Self { rules: gitignore_rules(&text), secret: Regex::new(r"(?i)^\.env(\..+)?$").unwrap(), example: Regex::new(r"(?i)\.(example|sample|template|dist)$").unwrap() }
    }

    pub fn skips(&self, rel: &str, is_dir: bool) -> bool {
        let base = rel.rsplit('/').next().unwrap_or(rel);
        if is_dir && SKIP_DIRS.contains(&base) {
            return true;
        }
        if !is_dir && self.secret.is_match(base) && !self.example.is_match(base) {
            return true;
        }
        let mut out = false;
        for r in &self.rules {
            if r.dir_only && !is_dir {
                continue;
            }
            if r.re.is_match(rel) {
                out = !r.neg;
            }
        }
        out
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Version {
    pub stamp: String,
    pub files: usize,
}

#[derive(Serialize, Clone, Debug)]
pub struct Project {
    pub top: String,
    pub name: String,
    pub folder: String,
    pub history: String,
    pub files: usize,
    pub size: i64,
    pub last: i64,
    pub versions: Vec<Version>,
}

fn sorted_versions(map: BTreeMap<String, usize>) -> Vec<Version> {
    let mut v: Vec<Version> = map.into_iter().map(|(stamp, files)| Version { stamp, files }).collect();
    v.sort_by(|a, b| b.stamp.cmp(&a.stamp));
    v
}

/// Every project saved by an AI tool, newest first.
pub fn projects(files: &[LogicalFile], items: &BTreeMap<i32, Entry>) -> Vec<Project> {
    let mut map: Vec<(String, Project, BTreeMap<String, usize>)> = vec![];
    for f in files {
        let segs: Vec<&str> = f.folder.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() < 2 {
            continue;
        }
        let top = segs[0];
        let stamped = items.get(&f.id).map(|e| e.stamp.is_some()).unwrap_or(false);
        if !AI_FOLDERS.contains(&top) && !stamped {
            continue;
        }
        let old = segs[1] == HISTORY_DIR;
        let name = if old { segs.get(2).copied() } else { Some(segs[1]) };
        let Some(name) = name else { continue };
        if old && segs.get(3).is_none() {
            continue;
        }
        let key = format!("{top}\n{name}");
        let at = match map.iter().position(|(k, ..)| *k == key) {
            Some(i) => i,
            None => {
                map.push((
                    key,
                    Project { top: top.into(), name: name.into(), folder: format!("/{top}/{name}"), history: format!("/{top}/{HISTORY_DIR}/{name}"), files: 0, size: 0, last: 0, versions: vec![] },
                    BTreeMap::new(),
                ));
                map.len() - 1
            }
        };
        let (_, p, versions) = &mut map[at];
        if old {
            *versions.entry(segs[3].to_string()).or_default() += 1;
        } else {
            p.files += 1;
            p.size += f.size;
            p.last = p.last.max(f.date);
        }
    }
    let mut out: Vec<Project> = map.into_iter().filter(|(_, p, _)| p.files > 0).map(|(_, mut p, v)| { p.versions = sorted_versions(v); p }).collect();
    out.sort_by(|a, b| b.last.cmp(&a.last));
    out
}

/// The saved versions of a project, newest first.
pub fn project_versions(files: &[LogicalFile], history: &str) -> Vec<Version> {
    let history = norm_folder(history);
    let mut by = BTreeMap::new();
    for f in files {
        if !is_inside(&history, &f.folder) || f.folder == history {
            continue;
        }
        let stamp = f.folder[history.len() + 1..].split('/').next().unwrap_or("").to_string();
        *by.entry(stamp).or_default() += 1;
    }
    sorted_versions(by)
}

/// The files of a project now, or as it was just before the save at `stamp`,
/// each with its folder inside the project ("" for the top).
pub fn project_files<'a>(files: &'a [LogicalFile], items: &BTreeMap<i32, Entry>, folder: &str, history: &str, stamp: Option<&str>) -> Vec<(&'a LogicalFile, String)> {
    let folder = norm_folder(folder);
    let rel = |f: &LogicalFile, base: &str| f.folder.get(base.len() + 1..).unwrap_or("").to_string();
    let now: Vec<&LogicalFile> = files.iter().filter(|f| is_inside(&folder, &f.folder)).collect();
    let Some(stamp) = stamp else {
        return now.into_iter().map(|f| (f, rel(f, &folder))).collect();
    };
    let history = norm_folder(history);
    let stamp_of = |id: i32| items.get(&id).and_then(|e| e.stamp.clone());
    let mut then: HashMap<String, (String, &LogicalFile, String)> = HashMap::new();
    for f in files {
        if !is_inside(&history, &f.folder) || f.folder == history {
            continue;
        }
        let inner = &f.folder[history.len() + 1..];
        let s = inner.split('/').next().unwrap_or("").to_string();
        if s.as_str() < stamp {
            continue;
        }
        if stamp_of(f.id).map(|own| own.as_str() >= stamp).unwrap_or(false) {
            continue; // did not exist yet
        }
        let dir = inner.get(s.len() + 1..).unwrap_or("").to_string();
        let key = format!("{dir}\n{}", f.name);
        let older = then.get(&key).map(|(t, ..)| s < *t).unwrap_or(true);
        if older {
            then.insert(key, (s, f, dir));
        }
    }
    let mut out: Vec<(&LogicalFile, String)> = then.values().map(|(_, f, d)| (*f, d.clone())).collect();
    for f in now {
        let dir = rel(f, &folder);
        if then.contains_key(&format!("{dir}\n{}", f.name)) {
            continue;
        }
        if stamp_of(f.id).map(|own| own.as_str() >= stamp).unwrap_or(false) {
            continue;
        }
        out.push((f, dir));
    }
    out
}

/// One file a save sends.
#[derive(Debug, Clone)]
pub struct SaveFile {
    pub abs: PathBuf,
    pub dest: String,
    pub replaces: Vec<i32>,
    pub archive_to: Option<String>,
}

#[derive(Serialize, Debug, Default)]
pub struct SaveResult {
    pub queued: usize,
    pub unchanged: usize,
    pub ignored: usize,
    pub empty: usize,
    pub bytes: u64,
    pub replaced: usize,
    pub stamp: String,
}

/// Works out what saving `src_dir` into `dest_folder` sends. `waiting` holds
/// "<folder>\n<source path>" of uploads already on their way. Returns the
/// files to send, the counts, and the history messages to delete so only the
/// last versions stay.
pub fn plan_save(src_dir: &Path, dest_folder: &str, history: Option<&str>, files: &[LogicalFile], items: &BTreeMap<i32, Entry>, waiting: &HashSet<String>) -> Result<(Vec<SaveFile>, SaveResult, Vec<i32>)> {
    let dest_folder = norm_folder(dest_folder);
    let history = history.map(norm_folder);
    let stamp = make_stamp();
    let root = std::fs::canonicalize(src_dir).unwrap_or_else(|_| src_dir.to_path_buf());
    let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
    if !root.is_dir() {
        bail!("That folder does not exist on this computer: {}", src_dir.display());
    }
    let ignore = Ignore::for_root(&root);
    let mut res = SaveResult { stamp: stamp.clone(), ..Default::default() };
    let mut found: Vec<(PathBuf, String, u64, Option<i64>)> = vec![];
    fn walk(dir: &Path, rel: &str, ignore: &Ignore, res: &mut SaveResult, found: &mut Vec<(PathBuf, String, u64, Option<i64>)>) -> Result<()> {
        for ent in std::fs::read_dir(dir)?.flatten() {
            let Ok(ft) = ent.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if ignore.skips(&r, ft.is_dir()) {
                res.ignored += 1;
                continue;
            }
            if ft.is_dir() {
                walk(&ent.path(), &r, ignore, res, found)?;
            } else if ft.is_file() {
                let Ok(meta) = ent.metadata() else { continue };
                if meta.len() == 0 {
                    res.empty += 1;
                    continue;
                }
                let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
                found.push((ent.path(), r, meta.len(), mtime));
                if found.len() > PROJECT_FILE_LIMIT {
                    bail!("This folder has more than {PROJECT_FILE_LIMIT} files to save, which is too many to send to Telegram one by one. Add the generated or downloaded folders to .gitignore, or save a smaller folder.");
                }
            }
        }
        Ok(())
    }
    walk(&root, "", &ignore, &mut res, &mut found)?;

    let mut stored: HashMap<String, &LogicalFile> = HashMap::new();
    for f in files.iter().filter(|f| is_inside(&dest_folder, &f.folder)) {
        stored.insert(format!("{}\n{}", f.folder, f.name), f);
    }
    let mut out = vec![];
    for (abs, rel, size, mtime) in found {
        let sub = rel.rsplit_once('/').map(|(d, _)| d.to_string());
        let dest = match &sub {
            Some(s) => join_folder(&dest_folder, s),
            None => dest_folder.clone(),
        };
        if waiting.contains(&format!("{dest}\n{}", abs.display())) {
            continue;
        }
        let base = abs.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let old = stored.get(&format!("{dest}\n{base}")).copied();
        if let Some(old) = old {
            let e = items.get(&old.id);
            let same = old.complete != Some(false) && old.size as u64 == size && matches!((e.and_then(|e| e.mtime), mtime), (Some(a), Some(b)) if (a - b).abs() < 2);
            if same {
                res.unchanged += 1;
                continue;
            }
            res.replaced += 1;
        }
        let archive_to = match (old, &history) {
            (Some(_), Some(h)) => Some(match &sub {
                Some(s) => join_folder(&join_folder(h, &stamp), s),
                None => join_folder(h, &stamp),
            }),
            _ => None,
        };
        res.queued += 1;
        res.bytes += size;
        out.push(SaveFile { abs, dest, replaces: old.map(|o| o.part_ids.clone()).unwrap_or_default(), archive_to });
    }
    // Keep the last few versions only: the oldest make room for this one.
    let mut prune = vec![];
    if let (Some(h), true) = (&history, res.replaced > 0) {
        let gone: HashSet<String> = project_versions(files, h).into_iter().skip(HISTORY_KEEP - 1).map(|v| v.stamp).collect();
        if !gone.is_empty() {
            for e in items.values() {
                if e.kind != "file" {
                    continue;
                }
                let folder = e.folder.as_deref().unwrap_or("/");
                if is_inside(h, folder) && folder != h && gone.contains(folder[h.len() + 1..].split('/').next().unwrap_or("")) {
                    prune.push(e.id);
                }
            }
        }
    }
    Ok((out, res, prune))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gitignore_basics() {
        let dir = std::env::temp_dir().join(format!("sky-ign-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".gitignore"), "dist/\n*.log\n/build\n!keep.log\ndocs/**/*.tmp\n").unwrap();
        let ig = Ignore::for_root(&dir);
        assert!(ig.skips("dist", true));
        assert!(!ig.skips("dist", false));
        assert!(ig.skips("a/b/x.log", false));
        assert!(!ig.skips("keep.log", false));
        assert!(ig.skips("build", true));
        assert!(!ig.skips("src/build", true));
        assert!(ig.skips("docs/a/b/c.tmp", false));
        assert!(ig.skips("node_modules", true));
        assert!(ig.skips(".env", false));
        assert!(ig.skips(".env.local", false));
        assert!(!ig.skips(".env.example", false));
        assert!(!ig.skips("src/main.rs", false));
        std::fs::remove_dir_all(&dir).ok();
    }
}
