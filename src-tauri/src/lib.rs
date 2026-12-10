//! Autrex Mini: pick League of Legends skins and apply them.
//!
//! Skins come from the LeagueSkins library and are written straight into the
//! game's own WAD files by WadAlign (wadalign/): no overlay, no LTK. The game's original bytes are kept and put back when
//! the game closes, when "Restore" is pressed, or at the next start.

mod custom_mods;
mod platform;
mod skins;
#[allow(dead_code)]
mod wadalign;

use serde_json::{json, Value};
use skins::SkinPick;
use std::path::PathBuf;
use tauri::RunEvent;
use wadalign::backend::{self, ApplyError};

fn config_path() -> Option<PathBuf> {
    platform::mini_dir().map(|d| d.join("config.json"))
}

fn saved_game_dir() -> Option<PathBuf> {
    let text = std::fs::read_to_string(config_path()?).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    platform::resolve_game_dir(v.get("gamePath")?.as_str()?)
}

fn game_dir() -> Option<PathBuf> {
    saved_game_dir().or_else(platform::detect_game_dir)
}

#[tauri::command]
fn state() -> Value {
    let game = game_dir();
    json!({
        "windows": cfg!(target_os = "windows"),
        "gamePath": game.as_ref().map(|p| p.to_string_lossy().to_string()),
        "applied": backend::applied_names(),
        "mods": custom_mods::list(),
        "gameRunning": !platform::game_pids().is_empty(),
    })
}

#[tauri::command]
fn set_game_path(path: String) -> Result<String, String> {
    let dir = platform::resolve_game_dir(&path).ok_or("League of Legends was not found in this folder (it needs Game\\DATA\\FINAL)")?;
    let cfg = config_path().ok_or("no data folder")?;
    if let Some(d) = cfg.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(&cfg, json!({ "gamePath": dir.to_string_lossy() }).to_string()).map_err(|e| e.to_string())?;
    Ok(dir.to_string_lossy().to_string())
}

#[tauri::command]
async fn apply(picks: Vec<SkinPick>) -> Result<Value, String> {
    if !cfg!(target_os = "windows") {
        return Err("Autrex Mini applies skins on Windows only".into());
    }
    let mods = custom_mods::enabled();
    if picks.is_empty() && mods.is_empty() {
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
    if packages.is_empty() {
        return Err(format!("No skin could be downloaded. {}", failed.join("; ")));
    }
    let f = final_dir.clone();
    let written = tauri::async_runtime::spawn_blocking(move || backend::apply(&f, &packages, None, &|| false))
        .await
        .map_err(|e| e.to_string())?;
    match written {
        Ok(files) => {
            backend::arm_watch(Some(final_dir));
            let label = |file: &String| names.iter().find(|(n, _)| n == file).map(|(_, l)| l.clone()).unwrap_or_else(|| file.clone());
            let applied: Vec<String> = files.iter().map(label).collect();
            for (file, name) in &names {
                if !files.contains(file) {
                    failed.push(format!("{name}: it could not be placed in the game files"));
                }
            }
            Ok(json!({ "applied": applied, "failed": failed }))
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
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![state, set_game_path, apply, restore, add_mods, set_mod_enabled, remove_mod])
        .build(tauri::generate_context!())
        .expect("error while starting Autrex Mini")
        .run(|_, event| {
            if let RunEvent::Exit = event {
                backend::shutdown();
            }
        });
}
