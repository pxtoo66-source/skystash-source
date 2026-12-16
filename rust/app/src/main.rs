// SkyStash in Rust: a small native window (WebView2) around the same screens
// as the Electron app, with the drive, transfers and connector in Rust.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod install;
mod mcp;
mod update;

use backend::{Backend, Ui};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, LogicalSize, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

pub static BACKEND: OnceLock<Arc<Backend>> = OnceLock::new();
static QUITTING: OnceLock<()> = OnceLock::new();
static UNINSTALLED: OnceLock<()> = OnceLock::new();

/// After an uninstall nothing may be written back (it would bring the
/// removed sign-in back).
pub fn uninstalling() {
    let _ = UNINSTALLED.set(());
}

/// Closes the app a moment later (after the answer reached the page).
pub fn quit_soon() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(600));
        if let Some(app) = APP.get() {
            quit(app);
        }
    });
}
static MODE: Mutex<&'static str> = Mutex::new("small");
static BIG_SIZE: Mutex<Option<(f64, f64)>> = Mutex::new(None);

struct TauriUi(AppHandle);

impl Ui for TauriUi {
    fn emit(&self, channel: &str, payload: Value) {
        let _ = self.0.emit("event", (channel, payload));
    }
    fn version(&self) -> String {
        self.0.package_info().version.to_string()
    }
    fn downloads_dir(&self) -> PathBuf {
        self.0.path().download_dir().unwrap_or_default()
    }
    fn documents_dir(&self) -> PathBuf {
        self.0.path().document_dir().unwrap_or_default()
    }
}

/// The vault this build uses: its own copy of the Electron app's, so both
/// can run side by side while the Rust one is being tested.
fn vault_file() -> PathBuf {
    let appdata = PathBuf::from(std::env::var("APPDATA").unwrap_or_default());
    let mine = install::places().data.join("vault.json");
    if !mine.exists() {
        let electron = appdata.join("SkyStash").join("vault.json");
        if electron.exists() {
            let _ = std::fs::create_dir_all(mine.parent().unwrap());
            let _ = std::fs::copy(electron, &mine);
        }
    }
    mine
}

fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

static APP: OnceLock<AppHandle> = OnceLock::new();

/// Brings the window to the front (the AI connector's Allow box needs it).
pub fn show_main() {
    if let Some(app) = APP.get() {
        show(app);
    }
}

fn show(app: &AppHandle) {
    if let Some(w) = main_window(app) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// The lock and sign-in screens get a small fixed window; the drive a big one.
fn set_mode(w: &WebviewWindow, mode: &str) {
    let mut cur = MODE.lock().unwrap();
    if *cur == mode || (mode != "small" && mode != "big") {
        return;
    }
    let _ = w.set_resizable(true);
    if mode == "big" {
        *cur = "big";
        let (bw, bh) = BIG_SIZE.lock().unwrap().unwrap_or((1120.0, 720.0));
        let _ = w.set_min_size(Some(LogicalSize::new(760.0, 520.0)));
        let _ = w.set_size(LogicalSize::new(bw, bh));
        let _ = w.set_maximizable(true);
    } else {
        *cur = "small";
        if w.is_maximized().unwrap_or(false) {
            let _ = w.unmaximize();
        } else if let (Ok(s), Ok(f)) = (w.inner_size(), w.scale_factor()) {
            *BIG_SIZE.lock().unwrap() = Some((s.width as f64 / f, s.height as f64 / f));
        }
        let _ = w.set_min_size(Some(LogicalSize::new(420.0, 540.0)));
        let _ = w.set_size(LogicalSize::new(420.0, 540.0));
        let _ = w.set_maximizable(false);
        let _ = w.set_resizable(false);
    }
    let _ = w.center();
}

#[tauri::command]
async fn call(window: WebviewWindow, channel: String, args: Vec<Value>) -> Value {
    if channel == "window:mode" {
        let mode = args.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
        set_mode(&window, &mode);
        return serde_json::json!({ "ok": true });
    }
    let b = BACKEND.get().expect("backend").clone();
    let res = b.call(&channel, args).await;
    mcp::sync(&b);
    res
}

/// Stops everything cleanly, then really closes.
fn quit(app: &AppHandle) {
    if QUITTING.set(()).is_err() {
        return;
    }
    if let Some(b) = BACKEND.get() {
        if UNINSTALLED.get().is_none() {
            b.save_progress();
        }
        mcp::stop();
    }
    app.exit(0);
}

/// Files dropped from the desktop: WebView2 gives their real paths here.
#[cfg(windows)]
fn watch_drops(w: &WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2File, ICoreWebView2WebMessageReceivedEventArgs2};
    use webview2_com::WebMessageReceivedEventHandler;
    use windows_core::Interface;
    let _ = w.with_webview(|wv| unsafe {
        let Ok(core) = wv.controller().CoreWebView2() else { return };
        let handler = WebMessageReceivedEventHandler::create(Box::new(|_, args| {
            let Some(args) = args else { return Ok(()) };
            let mut text = windows_core::PWSTR::null();
            if args.TryGetWebMessageAsString(&mut text).is_err() {
                return Ok(());
            }
            let text = webview2_com::take_pwstr(text);
            let Some(n) = text.strip_prefix("skystash-drop:").and_then(|n| n.parse::<u64>().ok()) else { return Ok(()) };
            let mut paths = vec![];
            if let Ok(objs) = args.cast::<ICoreWebView2WebMessageReceivedEventArgs2>().and_then(|a| a.AdditionalObjects()) {
                let mut count = 0u32;
                let _ = objs.Count(&mut count);
                for i in 0..count {
                    if let Ok(file) = objs.GetValueAtIndex(i).and_then(|o| o.cast::<ICoreWebView2File>()) {
                        let mut p = windows_core::PWSTR::null();
                        if file.Path(&mut p).is_ok() {
                            paths.push(webview2_com::take_pwstr(p));
                        }
                    }
                }
            }
            if let Some(b) = BACKEND.get() {
                b.drops.lock().unwrap().insert(n, paths);
            }
            Ok(())
        }));
        let mut token = 0i64;
        let _ = core.add_WebMessageReceived(&handler, &mut token);
    });
}

#[cfg(not(windows))]
fn watch_drops(_: &WebviewWindow) {}

fn main() {
    let args = install::args();
    if let Some(pid) = args.wait_pid {
        install::wait_for(pid);
    }
    if args.uninstall {
        install::uninstall_from_windows();
        return;
    }
    install::after_start(&args);
    if matches!(install::first_run(env!("CARGO_PKG_VERSION")), install::Next::Exit) {
        return;
    }
    let check_updates = !args.updated;
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show(app)))
        .invoke_handler(tauri::generate_handler![call])
        .setup(move |app| {
            let handle = app.handle().clone();
            let _ = APP.set(handle.clone());
            let b = Backend::new(Arc::new(TauriUi(handle.clone())), vault_file());
            let _ = BACKEND.set(b);
            let version = handle.package_info().version.to_string();
            let w = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title(format!("SkyStash {version}"))
                .inner_size(420.0, 540.0)
                .resizable(false)
                .maximizable(false)
                .center()
                .background_color(tauri::window::Color(0x12, 0x12, 0x16, 0xff))
                .disable_drag_drop_handler() // the page handles drag and drop itself
                .initialization_script(include_str!("shim.js"))
                .build()?;
            watch_drops(&w);
            if check_updates {
                let h3 = handle.clone();
                update::check(Arc::new(TauriUi(handle.clone())), move || quit(&h3));
            }
            // Closing the window keeps SkyStash running next to the clock.
            let h2 = handle.clone();
            w.on_window_event(move |e| {
                if let WindowEvent::CloseRequested { api, .. } = e {
                    if QUITTING.get().is_none() {
                        api.prevent_close();
                        if let Some(w) = main_window(&h2) {
                            let _ = w.hide();
                        }
                    }
                }
            });
            let open = MenuItem::with_id(app, "open", "Open SkyStash", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit SkyStash", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &quit_item])?;
            TrayIconBuilder::with_id("tray")
                .icon(app.default_window_icon().cloned().unwrap())
                .tooltip("SkyStash")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "open" => show(app),
                    "quit" => quit(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        show(tray.app_handle());
                    }
                })
                .build(app)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("SkyStash could not start")
        .run(|app, e| {
            if let tauri::RunEvent::ExitRequested { .. } = e {
                if let Some(b) = BACKEND.get() {
                    if UNINSTALLED.get().is_none() {
                        b.save_progress();
                    }
                }
                let _ = app;
            }
        });
}
