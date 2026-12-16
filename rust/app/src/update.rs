//! Self-update without an installer. At start-up the app reads a small file
//! from the latest GitHub release:
//!   skystash-update.json  {"version":"0.5.1","file":"skystash.exe","size":123,"sha256":"..."}
//! If that version is newer, the window shows the same progress bar as the
//! Electron app while the new skystash.exe downloads next to this one. Only a
//! file of exactly that size and fingerprint is used. Then the running copy is
//! renamed aside, the new one takes its name, and it reopens by itself.
//! Any failure (offline, no release yet) just lets the app carry on.
use crate::backend::Ui;
use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

const RELEASES: &str = "https://github.com/pxtoo66-source/skystash/releases/latest/download/";
const INFO_FILE: &str = "skystash-update.json";

#[derive(Deserialize)]
struct Info {
    version: String,
    file: String,
    size: u64,
    sha256: String,
}

fn base() -> String {
    #[cfg(debug_assertions)]
    if let Ok(u) = std::env::var("SKYSTASH_TEST_UPDATE_URL") {
        return if u.ends_with('/') { u } else { format!("{u}/") };
    }
    RELEASES.into()
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(15)).timeout_read(Duration::from_secs(60)).build()
}

fn safe_file_name(n: &str) -> bool {
    !n.is_empty() && n.len() < 100 && n.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) && n.to_ascii_lowercase().ends_with(".exe")
}

/// Checks for a newer version and, if there is one, installs it and returns
/// true (the caller then closes the app).
fn run(ui: &Arc<dyn Ui>) -> Result<bool> {
    if !crate::install::allowed() {
        return Ok(false);
    }
    let mine = ui.version();
    let a = agent();
    let resp = match a.get(&format!("{}{INFO_FILE}", base())).call() {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) => return Ok(false), // no Rust release yet
        Err(e) => bail!("{e}"),
    };
    let info: Info = serde_json::from_reader(resp.into_reader().take(64 * 1024))?;
    if !crate::install::newer(&info.version, &mine) {
        return Ok(false);
    }
    if !safe_file_name(&info.file) || info.size < 1024 * 1024 || info.size > 500 * 1024 * 1024 || info.sha256.len() != 64 {
        bail!("the update description looks wrong");
    }
    let version = info.version.clone();
    ui.emit("update", json!({ "state": "downloading", "version": version, "percent": 0 }));
    let tmp = crate::install::new_file_path();
    let res = (|| -> Result<()> {
        let resp = a.get(&format!("{}{}", base(), info.file)).call()?;
        let mut body = resp.into_reader().take(info.size + 1);
        let mut out = std::fs::File::create(&tmp)?;
        let mut hash = Sha256::new();
        let mut got = 0u64;
        let mut shown = 0u64;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = body.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
            got += n as u64;
            let pct = (got * 100 / info.size).min(99);
            if pct != shown {
                shown = pct;
                ui.emit("update", json!({ "state": "downloading", "version": version, "percent": pct }));
            }
        }
        out.sync_all()?;
        drop(out);
        let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if got != info.size || digest != info.sha256.to_ascii_lowercase() {
            bail!("the downloaded file is not the expected one");
        }
        Ok(())
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    ui.emit("update", json!({ "state": "installing", "version": version, "percent": 100 }));
    std::thread::sleep(Duration::from_millis(900)); // let the bar reach the end
    crate::install::swap_in(&tmp, &version).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow!("{e}")
    })?;
    Ok(true)
}

/// Started a few seconds after the window opens (so the page is listening).
pub fn check(ui: Arc<dyn Ui>, on_installed: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        match run(&ui) {
            Ok(true) => on_installed(),
            Ok(false) => {}
            Err(e) => {
                eprintln!("update: {e}");
                ui.emit("update", json!({ "state": "none" }));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names() {
        assert!(safe_file_name("skystash.exe"));
        assert!(safe_file_name("SkyStash-0.5.1.exe"));
        assert!(!safe_file_name("../evil.exe"));
        assert!(!safe_file_name("a/b.exe"));
        assert!(!safe_file_name("skystash.bat"));
    }
}
