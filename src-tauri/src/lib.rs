//! Autrex Mini: pick League of Legends skins and apply them.
//!
//! Skins come from the LeagueSkins library and are written straight into the
//! game's own WAD files by WadAlign (wadalign/): no overlay, no LTK. The game's original bytes are kept and put back when
//! the game closes, when "Restore" is pressed, or at the next start.

mod custom_mods;
mod default_skins;
mod platform;
mod skins;
#[allow(dead_code)]
mod wadalign;

use serde_json::{json, Value};
use skins::SkinPick;
use std::path::{Path, PathBuf};
use tauri::{Emitter, LogicalSize, Manager, RunEvent, WebviewWindow};
use wadalign::backend::{self, ApplyError};

/// Platforms skins are applied on.
const SUPPORTED: bool = cfg!(target_os = "windows");

fn config_path() -> Option<PathBuf> {
    platform::mini_dir().map(|d| d.join("config.json"))
}

fn read_config() -> serde_json::Map<String, Value> {
    config_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// Writes one setting, keeping the others.
fn save_setting(key: &str, value: Value) -> Result<(), String> {
    let cfg = config_path().ok_or("no data folder")?;
    if let Some(d) = cfg.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let mut c = read_config();
    c.insert(key.into(), value);
    std::fs::write(&cfg, Value::Object(c).to_string()).map_err(|e| e.to_string())
}

fn saved_game_dir() -> Option<PathBuf> {
    platform::resolve_game_dir(read_config().get("gamePath")?.as_str()?)
}

/// Window sizes offered in Settings (the window itself is not resizable).
const SIZES: [(&str, f64, f64); 4] = [("compact", 1100.0, 700.0), ("standard", 1280.0, 800.0), ("large", 1440.0, 900.0), ("huge", 1640.0, 1020.0)];

fn window_size_name() -> String {
    let name = read_config().get("windowSize").and_then(Value::as_str).unwrap_or("standard").to_string();
    if SIZES.iter().any(|(n, _, _)| *n == name) { name } else { "standard".into() }
}

/// The chosen size, made smaller if the screen cannot hold it.
fn size_window(win: &WebviewWindow) {
    let name = window_size_name();
    let (_, mut w, mut h) = SIZES.iter().find(|(n, _, _)| *n == name).copied().unwrap_or(SIZES[1]);
    if let Ok(Some(mon)) = win.current_monitor() {
        let scale = mon.scale_factor();
        let area = mon.work_area().size;
        let (max_w, max_h) = (area.width as f64 / scale * 0.96, area.height as f64 / scale * 0.94);
        if w > max_w || h > max_h {
            let k = (max_w / w).min(max_h / h);
            w = (w * k).floor();
            h = (h * k).floor();
        }
    }
    let _ = win.set_size(LogicalSize::new(w, h));
    let _ = win.center();
}

/// Frameless window with Windows 11's rounded corners and shadow
/// (on Windows 10 the call does nothing and the corners stay square).
#[cfg(target_os = "windows")]
fn round_corners(win: &WebviewWindow) {
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
    let _ = win.set_shadow(true);
    let Ok(hwnd) = win.hwnd() else { return };
    let pref = DWMWCP_ROUND;
    // SAFETY: the live window's handle; the value is a 4-byte DWM_WINDOW_CORNER_PREFERENCE
    unsafe {
        DwmSetWindowAttribute(
            hwnd.0 as _,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &pref as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&pref) as u32,
        );
    }
}

/// Bytes a folder holds, its subfolders included.
fn folder_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => folder_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

fn game_dir() -> Option<PathBuf> {
    saved_game_dir().or_else(platform::detect_game_dir)
}

/// "Everyone else on default skins" (default_skins.rs).
fn others_default() -> bool {
    read_config().get("othersDefault").and_then(Value::as_bool).unwrap_or(false)
}

fn default_skins_root() -> Option<PathBuf> {
    platform::mini_dir().map(|d| d.join("default-skins"))
}

/// The default-skin packages, placed ahead in the background (once per game
/// version: about a minute), so Apply only writes them.
fn warm_default_skins() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static BUSY: AtomicBool = AtomicBool::new(false);
    if !others_default() || BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let run = || -> Option<()> {
            let final_dir = backend::final_dir(&game_dir()?)?;
            let pkgs = default_skins::packages(&final_dir, &default_skins_root()?, &Default::default()).ok()?;
            backend::warm_plans(&final_dir, &pkgs);
            Some(())
        };
        run();
        BUSY.store(false, Ordering::SeqCst);
    });
}

#[tauri::command]
fn set_others_default(on: bool) -> Result<(), String> {
    save_setting("othersDefault", json!(on))?;
    if on {
        warm_default_skins();
    }
    Ok(())
}

#[tauri::command]
fn state() -> Value {
    let game = game_dir();
    json!({
        "windows": SUPPORTED,
        "gamePath": game.as_ref().map(|p| p.to_string_lossy().to_string()),
        "applied": backend::applied_names(),
        "mods": custom_mods::list(),
        "gameRunning": !platform::game_pids().is_empty(),
        "othersDefault": others_default(),
        "crashed": backend::take_crash_hint().map(|(secs, names)| json!({ "secs": secs, "names": names })),
    })
}

#[tauri::command]
fn set_game_path(path: String) -> Result<String, String> {
    let dir = platform::resolve_game_dir(&path).ok_or("League of Legends was not found in this folder (it needs Game\\DATA\\FINAL)")?;
    save_setting("gamePath", json!(dir.to_string_lossy()))?;
    Ok(dir.to_string_lossy().to_string())
}

/// Settings and the disk space the app's files take.
#[tauri::command]
async fn settings() -> Value {
    let disk = tauri::async_runtime::spawn_blocking(|| {
        let root = platform::mini_dir();
        let size = |sub: &str| root.as_ref().map(|r| folder_size(&r.join(sub))).unwrap_or(0);
        let state = backend::state_dir();
        let build = state.as_ref().map(|d| folder_size(&d.join("index")) + folder_size(&d.join("plans"))).unwrap_or(0) + size("default-skins");
        let wadalign = state.as_ref().map(|d| folder_size(d)).unwrap_or(0);
        json!({
            "skins": size("cache"),
            "mods": size("mods"),
            "build": build,
            "backup": wadalign.saturating_sub(build),
            "total": root.as_ref().map(|r| folder_size(r)).unwrap_or(0),
            "folder": root.map(|r| r.to_string_lossy().to_string()),
        })
    })
    .await
    .unwrap_or(Value::Null);
    json!({
        "windowSize": window_size_name(),
        "sizes": SIZES.iter().map(|(n, w, h)| json!({ "id": n, "width": w, "height": h })).collect::<Vec<_>>(),
        "disk": disk,
        "applied": backend::applied(),
        "gameRunning": !platform::game_pids().is_empty(),
    })
}

#[tauri::command]
fn set_window_size(size: String) -> Result<(), String> {
    if !SIZES.iter().any(|(n, _, _)| *n == size) {
        return Err("unknown size".into());
    }
    save_setting("windowSize", json!(size))
}

/// Deletes downloaded skins ("skins") or WadAlign's placement cache ("build").
/// Both are made again when needed; nothing is touched while a patch is in the game.
#[tauri::command]
async fn clear_storage(kind: String) -> Result<(), String> {
    if backend::applied() {
        return Err("Skins are in the game right now: restore the game files first".into());
    }
    let dirs: Vec<PathBuf> = match kind.as_str() {
        "skins" => platform::mini_dir().map(|r| r.join("cache")).into_iter().collect(),
        "build" => backend::state_dir()
            .map(|d| vec![d.join("index"), d.join("plans")])
            .unwrap_or_default()
            .into_iter()
            .chain(default_skins_root())
            .collect(),
        _ => return Err("unknown folder".into()),
    };
    tauri::async_runtime::spawn_blocking(move || {
        for d in dirs {
            if d.exists() {
                std::fs::remove_dir_all(&d).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Starts the app again (a new window size). Not while the game is running:
/// the skins would come out of a match.
#[tauri::command]
fn restart(app: tauri::AppHandle) -> Result<(), String> {
    if !platform::game_pids().is_empty() {
        return Err("The game is running: restart Autrex Mini after your match".into());
    }
    backend::shutdown();
    app.restart()
}

#[tauri::command]
async fn apply(app: tauri::AppHandle, picks: Vec<SkinPick>) -> Result<Value, String> {
    if !SUPPORTED {
        return Err("Autrex Mini applies skins on Windows only".into());
    }
    let mods = custom_mods::enabled();
    let others = others_default();
    if picks.is_empty() && mods.is_empty() && !others {
        return Err("Pick a skin or enable a custom mod".into());
    }
    let game = game_dir().ok_or("League of Legends was not found: set its folder first")?;
    let final_dir = backend::final_dir(&game).ok_or("The game's DATA\\FINAL folder was not found")?;
    // Custom mods first: on WadAlign the first package placed takes a file two
    // of them change (a custom skin before the skin it goes over)
    let mut packages: Vec<PathBuf> = mods.iter().map(|m| m.0.clone()).collect();
    let mut names: Vec<(String, String)> =
        mods.iter().map(|(p, n)| (p.file_name().unwrap_or_default().to_string_lossy().to_string(), n.clone())).collect();
    let mut failed = Vec::new();
    for p in &picks {
        match skins::download(p).await {
            Ok(path) => {
                names.push((path.file_name().unwrap_or_default().to_string_lossy().to_string(), p.name.clone()));
                packages.push(path);
            }
            Err(e) => failed.push(format!("{}: {e}", p.name)),
        }
    }
    if packages.is_empty() && !others {
        return Err(format!("No skin could be downloaded. {}", failed.join("; ")));
    }
    // The skins are on disk: the window shows the writing step from here on
    let _ = app.emit("apply-stage", "writing");
    // Everyone else on default skins: after the player's own skins and mods,
    // every champion but the ones they picked a skin for
    let mut defaults: Vec<PathBuf> = Vec::new();
    if others {
        let skip: std::collections::HashSet<String> = packages.iter().flat_map(|p| default_skins::package_champions(p)).collect();
        let (f, root) = (final_dir.clone(), default_skins_root().ok_or("no data folder")?);
        defaults = tauri::async_runtime::spawn_blocking(move || default_skins::packages(&f, &root, &skip))
            .await
            .map_err(|e| e.to_string())??;
        packages.extend(defaults.iter().cloned());
    }
    let default_names: std::collections::HashSet<String> =
        defaults.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string()).collect();
    let f = final_dir.clone();
    let written = tauri::async_runtime::spawn_blocking(move || backend::apply(&f, &packages, None, &|| false))
        .await
        .map_err(|e| e.to_string())?;
    match written {
        Ok(files) => {
            backend::arm_watch(Some(final_dir));
            let label = |file: &String| names.iter().find(|(n, _)| n == file).map(|(_, l)| l.clone()).unwrap_or_else(|| file.clone());
            let applied: Vec<String> = files.iter().filter(|f| !default_names.contains(*f)).map(label).collect();
            for (file, name) in &names {
                if !files.contains(file) {
                    failed.push(format!("{name}: it could not be placed in the game files"));
                }
            }
            let defaults_in = files.iter().filter(|f| default_names.contains(*f)).count();
            Ok(json!({ "applied": applied, "failed": failed,
                "othersDefault": others.then(|| json!({ "placed": defaults_in, "total": default_names.len() })) }))
        }
        Err(ApplyError::GameRunning) => Err("The game is already running: apply before the match starts".into()),
        Err(ApplyError::Locked(_)) => Err("The game files are in use by another program: close the game and try again".into()),
        Err(ApplyError::Unsupported(e)) => Err(format!("These skins could not be placed: {e}")),
        Err(ApplyError::Failed(e)) => Err(e),
    }
}

#[tauri::command]
fn add_mods(paths: Vec<String>) -> Result<Vec<custom_mods::CustomMod>, String> {
    custom_mods::add(&paths)
}

#[tauri::command]
fn set_mod_enabled(file: String, enabled: bool) -> Result<Vec<custom_mods::CustomMod>, String> {
    custom_mods::set_enabled(&file, enabled)
}

#[tauri::command]
fn remove_mod(file: String) -> Result<Vec<custom_mods::CustomMod>, String> {
    custom_mods::remove(&file)
}

#[tauri::command]
async fn restore() -> Result<bool, String> {
    let final_dir = game_dir().and_then(|g| backend::final_dir(&g));
    tauri::async_runtime::spawn_blocking(move || {
        backend::restore(final_dir.as_deref());
        backend::applied()
    })
    .await
    .map_err(|e| e.to_string())
}

pub fn run() {
    // A patch an earlier session left in the game's files is taken out
    std::thread::spawn(backend::recover_at_startup);
    // Default skins placed ahead, after the start's own work
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(15));
        warm_default_skins();
    });
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            if let Some(win) = app.get_webview_window("main") {
                size_window(&win);
                #[cfg(target_os = "windows")]
                round_corners(&win);
                let _ = win.show();
                let _ = win.set_focus();
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            state,
            set_game_path,
            apply,
            restore,
            add_mods,
            set_mod_enabled,
            remove_mod,
            settings,
            set_window_size,
            set_others_default,
            clear_storage,
            restart
        ])
        .build(tauri::generate_context!())
        .expect("error while starting Autrex Mini")
        .run(|_, event| {
            if let RunEvent::Exit = event {
                backend::shutdown();
            }
        });
}
