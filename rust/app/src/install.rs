//! Setup without an installer. The first time the downloaded skystash.exe is
//! opened, it asks once, then copies itself to
//! %LOCALAPPDATA%\Programs\SkyStash, adds a desktop and a Start menu shortcut,
//! adds itself to Windows' "Installed apps", reopens from there and deletes
//! the downloaded file. Uninstall undoes all of it.
use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const EXE_NAME: &str = "skystash.exe";
const OLD_NAME: &str = "skystash-old.exe";
const NEW_NAME: &str = "skystash-new.exe";

/// Where everything lives. Debug builds can point it all at a test folder
/// (SKYSTASH_TEST_INSTALL_ROOT) so tests never touch the real desktop.
pub struct Places {
    pub dir: PathBuf,
    pub desktop: PathBuf,
    pub programs: PathBuf,
    pub data: PathBuf,
    pub webview: PathBuf,
    pub reg_key: String,
}

fn test_root() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Ok(r) = std::env::var("SKYSTASH_TEST_INSTALL_ROOT") {
        return Some(PathBuf::from(r));
    }
    None
}

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var(name).unwrap_or_default())
}

pub fn places() -> Places {
    if let Some(r) = test_root() {
        return Places {
            dir: r.join("Programs").join("SkyStash Rust"),
            desktop: r.join("Desktop"),
            programs: r.join("StartMenu"),
            data: r.join("AppData").join("SkyStash Rust"),
            webview: r.join("webview"),
            reg_key: r"Software\Microsoft\Windows\CurrentVersion\Uninstall\SkyStashTest".into(),
        };
    }
    let local = env_path("LOCALAPPDATA");
    Places {
        // Not "Programs\SkyStash": that is where the Electron app installs.
        dir: local.join("Programs").join("SkyStash Rust"),
        desktop: known_folder(Folder::Desktop).unwrap_or_else(|| env_path("USERPROFILE").join("Desktop")),
        programs: known_folder(Folder::Programs).unwrap_or_else(|| env_path("APPDATA").join(r"Microsoft\Windows\Start Menu\Programs")),
        data: env_path("APPDATA").join("SkyStash Rust"),
        webview: local.join("com.skystash.app"),
        reg_key: r"Software\Microsoft\Windows\CurrentVersion\Uninstall\SkyStash".into(),
    }
}

impl Places {
    pub fn exe(&self) -> PathBuf {
        self.dir.join(EXE_NAME)
    }
    /// Where our shortcut goes in `folder`: "SkyStash", unless a SkyStash
    /// shortcut there belongs to another program (the Electron app).
    fn link_in(&self, folder: &Path) -> PathBuf {
        let plain = folder.join("SkyStash.lnk");
        match link_target(&plain) {
            Some(t) if !same_path(&t, &self.exe()) => folder.join("SkyStash (Rust).lnk"),
            _ => plain,
        }
    }
    /// Our shortcuts only: both names, and only if they point at our program.
    fn our_links(&self) -> Vec<PathBuf> {
        let mut v = vec![];
        for f in [&self.desktop, &self.programs] {
            for n in ["SkyStash.lnk", "SkyStash (Rust).lnk"] {
                let l = f.join(n);
                if link_target(&l).map(|t| same_path(&t, &self.exe())).unwrap_or(false) {
                    v.push(l);
                }
            }
        }
        v
    }
}

enum Folder {
    Desktop,
    Programs,
}

#[cfg(windows)]
fn known_folder(f: Folder) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Desktop, FOLDERID_Programs, KNOWN_FOLDER_FLAG};
    unsafe {
        let id = match f {
            Folder::Desktop => &FOLDERID_Desktop,
            Folder::Programs => &FOLDERID_Programs,
        };
        let p = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

#[cfg(not(windows))]
fn known_folder(_: Folder) -> Option<PathBuf> {
    None
}

pub fn current_exe() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()).map(clean).unwrap_or_default()
}

/// Windows' canonicalize adds a \\?\ prefix; shortcuts and cmd do not want it.
fn clean(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s).to_string())
}

fn same_path(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\");
    n(a) == n(b)
}

pub fn is_installed_copy() -> bool {
    same_path(&current_exe(), &places().exe())
}

fn file_hash(p: &Path) -> Option<[u8; 32]> {
    let mut f = std::fs::File::open(p).ok()?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h).ok()?;
    Some(h.finalize().into())
}

/// "0.5.10" > "0.5.9".
pub fn newer(a: &str, b: &str) -> bool {
    let parse = |s: &str| s.trim().trim_start_matches('v').split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    parse(a) > parse(b)
}

// ---------- start-up ----------

pub enum Next {
    Run,
    Exit,
}

/// What a start's command line asks for.
#[derive(Default)]
pub struct Args {
    pub uninstall: bool,
    pub installed_from: Option<PathBuf>,
    pub wait_pid: Option<u32>,
    pub updated: bool,
}

pub fn args() -> Args {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--uninstall" => a.uninstall = true,
            "--updated" => a.updated = true,
            "--installed-from" => a.installed_from = it.next().map(PathBuf::from),
            "--wait-pid" => a.wait_pid = it.next().and_then(|p| p.parse().ok()),
            _ => {}
        }
    }
    a
}

/// Waits (up to 15 s) for the copy that started this one to close, so the
/// single-window rule does not send this start back to it.
#[cfg(windows)]
pub fn wait_for(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(h, 15000);
            let _ = CloseHandle(h);
        }
    }
}

#[cfg(not(windows))]
pub fn wait_for(_: u32) {}

/// Starts `exe` and lets this process close.
pub fn launch(exe: &Path, extra: &[&str]) -> Result<()> {
    let mut c = std::process::Command::new(exe);
    c.args(extra).arg("--wait-pid").arg(std::process::id().to_string());
    if let Some(dir) = exe.parent() {
        c.current_dir(dir);
    }
    c.spawn().with_context(|| format!("could not start {}", exe.display()))?;
    Ok(())
}

/// Tidies up after an update or an install: the old copy and the download.
pub fn after_start(a: &Args) {
    let me = current_exe();
    if let Some(dir) = me.parent() {
        let _ = std::fs::remove_file(dir.join(OLD_NAME));
        let _ = std::fs::remove_file(dir.join(NEW_NAME));
    }
    if let Some(from) = a.installed_from.clone() {
        // Only ever a copy of this very program, and never this file itself.
        if !same_path(&from, &me) && from.extension().map(|e| e.eq_ignore_ascii_case("exe")).unwrap_or(false) {
            let mine = file_hash(&me);
            std::thread::spawn(move || {
                for _ in 0..40 {
                    if !from.exists() {
                        return;
                    }
                    if mine.is_some() && file_hash(&from) == mine && std::fs::remove_file(&from).is_ok() {
                        return;
                    }
                    if file_hash(&from).is_some() && file_hash(&from) != mine {
                        return; // a different file now: leave it alone
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            });
        }
    }
}

/// Paths the user chose "Just run it" for, so they are not asked again.
fn portable_file() -> PathBuf {
    places().data.join("run-here.txt")
}

fn chose_portable(me: &Path) -> bool {
    std::fs::read_to_string(portable_file()).map(|t| t.lines().any(|l| same_path(Path::new(l), me))).unwrap_or(false)
}

fn remember_portable(me: &Path) {
    let f = portable_file();
    let _ = std::fs::create_dir_all(f.parent().unwrap());
    let mut t = std::fs::read_to_string(&f).unwrap_or_default();
    t.push_str(&format!("{}\n", me.display()));
    let _ = std::fs::write(f, t);
}

/// Asks once: install on this PC, or just run from here.
fn ask_install() -> bool {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("SKYSTASH_TEST_INSTALL") {
        return v == "install";
    }
    let r = rfd::MessageDialog::new()
        .set_title("SkyStash")
        .set_level(rfd::MessageLevel::Info)
        .set_description(
            "Install SkyStash on this PC?\n\n\
             OK = install it, with a shortcut on your desktop.\n\
             Cancel = just run it from here.",
        )
        .set_buttons(rfd::MessageButtons::OkCancelCustom("Install".into(), "Just run it".into()))
        .show();
    matches!(r, rfd::MessageDialogResult::Custom(ref s) if s == "Install") || matches!(r, rfd::MessageDialogResult::Ok)
}

fn error_box(text: &str) {
    #[cfg(debug_assertions)]
    if std::env::var("SKYSTASH_TEST_INSTALL").is_ok() {
        eprintln!("{text}");
        return;
    }
    rfd::MessageDialog::new().set_title("SkyStash").set_level(rfd::MessageLevel::Warning).set_description(text).show();
}

/// A test build may only install, update or uninstall inside a test folder.
pub fn allowed() -> bool {
    cfg!(not(debug_assertions)) || test_root().is_some()
}

/// A folder SkyStash Rust put there itself, never the Electron app's.
fn ours(dir: &Path) -> bool {
    dir.join("version.txt").exists() && !dir.join("resources").exists() && !dir.join("Uninstall SkyStash.exe").exists()
}

/// Runs before the window opens. Decides whether this copy keeps running.
pub fn first_run(version: &str) -> Next {
    if !allowed() {
        return Next::Run;
    }
    let p = places();
    let me = current_exe();
    if same_path(&me, &p.exe()) || me.as_os_str().is_empty() {
        return Next::Run;
    }
    if p.exe().exists() && ours(&p.dir) {
        // Already installed: bring the downloaded version in if it is newer
        // (only possible while the installed copy is closed), then open that.
        let installed = std::fs::read_to_string(p.dir.join("version.txt")).unwrap_or_default();
        if newer(version, &installed) {
            let _ = put_exe(&me, &p);
        }
        return match launch(&p.exe(), &["--installed-from", &me.to_string_lossy()]) {
            Ok(()) => Next::Exit,
            Err(_) => Next::Run,
        };
    }
    if chose_portable(&me) {
        return Next::Run;
    }
    if !ask_install() {
        remember_portable(&me);
        return Next::Run;
    }
    match install(&me, version, &p).and_then(|_| launch(&p.exe(), &["--installed-from", &me.to_string_lossy()])) {
        Ok(()) => Next::Exit,
        Err(e) => {
            error_box(&format!("SkyStash could not be installed, so it will run from here this time.\n\n{e}"));
            Next::Run
        }
    }
}

/// Copies this program into the apps folder (through a temporary name, so a
/// half-copied file is never left as skystash.exe).
fn put_exe(me: &Path, p: &Places) -> Result<()> {
    if p.dir.exists() && std::fs::read_dir(&p.dir).map(|mut d| d.next().is_some()).unwrap_or(false) && !ours(&p.dir) {
        bail!("{} holds another program, so nothing was changed there", p.dir.display());
    }
    std::fs::create_dir_all(&p.dir)?;
    let tmp = p.dir.join(NEW_NAME);
    std::fs::copy(me, &tmp)?;
    if p.exe().exists() {
        std::fs::remove_file(p.exe()).context("the installed SkyStash is open")?;
    }
    std::fs::rename(&tmp, p.exe())?;
    Ok(())
}

fn install(me: &Path, version: &str, p: &Places) -> Result<()> {
    put_exe(me, p)?;
    set_version(p, version);
    for link in [p.link_in(&p.desktop), p.link_in(&p.programs)] {
        if let Some(d) = link.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        make_link(&link, &p.exe(), &p.dir).with_context(|| format!("shortcut {}", link.display()))?;
    }
    let _ = register(p, version);
    Ok(())
}

/// Called after an update too, so Windows shows the right version.
pub fn set_version(p: &Places, version: &str) {
    let _ = std::fs::write(p.dir.join("version.txt"), version);
    #[cfg(windows)]
    if let Ok(k) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).open_subkey_with_flags(&p.reg_key, winreg::enums::KEY_WRITE) {
        let _ = k.set_value("DisplayVersion", &version);
    }
}

#[cfg(windows)]
fn make_link(link: &Path, exe: &Path, dir: &Path) -> Result<()> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        sl.SetPath(&HSTRING::from(exe.as_os_str()))?;
        sl.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        sl.SetDescription(&HSTRING::from("SkyStash: your files in your own Telegram"))?;
        sl.SetIconLocation(&HSTRING::from(exe.as_os_str()), 0)?;
        let pf: IPersistFile = sl.cast()?;
        pf.Save(&HSTRING::from(link.as_os_str()), true)?;
    }
    Ok(())
}

/// The program a shortcut opens, if it is a shortcut.
#[cfg(windows)]
fn link_target(link: &Path) -> Option<PathBuf> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    if !link.exists() {
        return None;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let pf: IPersistFile = sl.cast().ok()?;
        pf.Load(&HSTRING::from(link.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        sl.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]);
        if s.is_empty() { None } else { Some(PathBuf::from(s)) }
    }
}

#[cfg(not(windows))]
fn link_target(_: &Path) -> Option<PathBuf> {
    None
}

#[cfg(not(windows))]
fn make_link(_: &Path, _: &Path, _: &Path) -> Result<()> {
    bail!("shortcuts are Windows only")
}

/// The entry in Windows Settings > Apps > Installed apps.
#[cfg(windows)]
fn register(p: &Places, version: &str) -> Result<()> {
    use winreg::enums::HKEY_CURRENT_USER;
    let (k, _) = winreg::RegKey::predef(HKEY_CURRENT_USER).create_subkey(&p.reg_key)?;
    let exe = p.exe().display().to_string();
    let size_kb = std::fs::metadata(p.exe()).map(|m| (m.len() / 1024) as u32).unwrap_or(0);
    k.set_value("DisplayName", &"SkyStash")?;
    k.set_value("DisplayVersion", &version)?;
    k.set_value("Publisher", &"pxtoo66-source")?;
    k.set_value("DisplayIcon", &exe)?;
    k.set_value("InstallLocation", &p.dir.display().to_string())?;
    k.set_value("UninstallString", &format!("\"{exe}\" --uninstall"))?;
    k.set_value("NoModify", &1u32)?;
    k.set_value("NoRepair", &1u32)?;
    k.set_value("EstimatedSize", &size_kb)?;
    Ok(())
}

#[cfg(not(windows))]
fn register(_: &Places, _: &str) -> Result<()> {
    Ok(())
}

// ---------- uninstall ----------

/// Removes SkyStash from this PC. Files in Telegram are never touched.
/// `keep_login` keeps the saved sign-in and settings for a later reinstall.
/// The program folder itself is deleted a moment after this process closes.
pub fn uninstall(keep_login: bool) -> Result<()> {
    let p = places();
    if !allowed() {
        bail!("a test build only uninstalls inside its test folder");
    }
    crate::mcp::unlink_everything();
    for l in p.our_links() {
        let _ = std::fs::remove_file(l);
    }
    #[cfg(windows)]
    {
        let _ = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).delete_subkey_all(&p.reg_key);
    }
    if !keep_login && p.data.exists() {
        std::fs::remove_dir_all(&p.data).map_err(|e| anyhow!("could not remove the saved sign-in: {e}"))?;
    }
    let mut later = vec![p.webview.clone()];
    if is_installed_copy() {
        later.push(p.dir.clone());
    }
    remove_after_exit(&later);
    Ok(())
}

/// A running program cannot delete itself: a hidden helper waits a moment,
/// then removes the folders.
#[cfg(windows)]
fn remove_after_exit(dirs: &[PathBuf]) {
    use std::os::windows::process::CommandExt;
    let mut cmd = String::from("/c ping -n 4 127.0.0.1 >nul");
    for d in dirs {
        let s = d.display().to_string();
        if s.len() > 10 && !s.contains('"') {
            cmd.push_str(&format!(" & rmdir /s /q \"{s}\""));
        }
    }
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let _ = std::process::Command::new(PathBuf::from(sysroot).join(r"System32\cmd.exe"))
        .raw_arg(cmd)
        .current_dir(std::env::temp_dir())
        .creation_flags(0x0800_0000) // no window
        .spawn();
}

#[cfg(not(windows))]
fn remove_after_exit(_: &[PathBuf]) {}

/// Windows' "Uninstall" button: asks, then removes everything.
pub fn uninstall_from_windows() {
    #[cfg(debug_assertions)]
    let answer = std::env::var("SKYSTASH_TEST_UNINSTALL").ok();
    #[cfg(not(debug_assertions))]
    let answer: Option<String> = None;
    let choice = answer.unwrap_or_else(|| {
        let r = rfd::MessageDialog::new()
            .set_title("Uninstall SkyStash")
            .set_level(rfd::MessageLevel::Warning)
            .set_description(
                "Remove SkyStash from this PC? Your files stay safe in your Telegram account.\n\n\
                 Yes = remove everything, also your sign-in on this PC.\n\
                 No = remove the app but keep your sign-in, for when you install it again.\n\
                 Cancel = don't uninstall.",
            )
            .set_buttons(rfd::MessageButtons::YesNoCancelCustom("Remove all".into(), "Keep sign-in".into(), "Cancel".into()))
            .show();
        match r {
            rfd::MessageDialogResult::Custom(s) if s == "Remove all" => "all".into(),
            rfd::MessageDialogResult::Custom(s) if s == "Keep sign-in" => "keep".into(),
            rfd::MessageDialogResult::Yes => "all".into(),
            rfd::MessageDialogResult::No => "keep".into(),
            _ => "cancel".into(),
        }
    });
    if choice == "cancel" {
        return;
    }
    if let Err(e) = uninstall(choice == "keep") {
        error_box(&format!("SkyStash could not be removed completely.\n\n{e}"));
    }
}

// ---------- update swap ----------

/// Puts a downloaded, checked new version in place of this one and starts it.
/// Windows lets a running program be renamed, not overwritten.
pub fn swap_in(new_file: &Path, version: &str) -> Result<()> {
    if !allowed() {
        bail!("a test build only updates inside its test folder");
    }
    let me = current_exe();
    let dir = me.parent().ok_or_else(|| anyhow!("no folder"))?.to_path_buf();
    let old = dir.join(OLD_NAME);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&me, &old).context("could not move the running copy aside")?;
    if let Err(e) = std::fs::rename(new_file, &me) {
        let _ = std::fs::rename(&old, &me); // put it back
        bail!("could not put the new version in place: {e}");
    }
    if is_installed_copy() {
        set_version(&places(), version);
    }
    if let Err(e) = launch(&me, &["--updated"]) {
        let _ = std::fs::remove_file(&me);
        let _ = std::fs::rename(&old, &me);
        bail!("{e}");
    }
    Ok(())
}

pub fn new_file_path() -> PathBuf {
    current_exe().parent().map(|d| d.join(NEW_NAME)).unwrap_or_else(|| PathBuf::from(NEW_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(newer("0.5.10", "0.5.9"));
        assert!(newer("1.0.0", "0.9.9"));
        assert!(newer("v0.6.0", "0.5.0"));
        assert!(!newer("0.5.0", "0.5.0"));
        assert!(!newer("0.4.9", "0.5.0"));
        assert!(newer("0.5.0", ""));
    }

    #[test]
    fn paths_compare() {
        assert!(same_path(Path::new(r"C:\A\b.exe"), Path::new("c:/a/B.EXE")));
        assert_eq!(clean(PathBuf::from(r"\\?\C:\x\y.exe")), PathBuf::from(r"C:\x\y.exe"));
    }
}
