//! Platform helpers: the app's data folder, the game's folder and its process.

#[allow(unused_imports)]
use std::path::{Path, PathBuf};

/// %APPDATA% on Windows (Application Support on macOS, ~/.config elsewhere).
pub fn app_data_root() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA").map(PathBuf::from)
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))
    }
}

pub fn mini_dir() -> Option<PathBuf> {
    app_data_root().map(|r| r.join("autrex-mini"))
}

/// Running game processes (League of Legends.exe).
pub fn game_pids() -> Vec<u32> {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
        };
        const GAME_EXES: [&str; 2] = ["League of Legends.exe", "League of Legends (TM) Client.exe"];
        let mut pids = Vec::new();
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
            return pids;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if GAME_EXES.iter().any(|exe| exe.eq_ignore_ascii_case(&name)) {
                pids.push(entry.th32ProcessID);
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        pids
    }
    #[cfg(not(target_os = "windows"))]
    {
        Vec::new()
    }
}

/// The game folder (the one holding League of Legends.exe and DATA) for a
/// folder the user gave: the install root, the Game folder or the exe.
pub fn resolve_game_dir(p: &str) -> Option<PathBuf> {
    let mut dir = PathBuf::from(p.trim().trim_end_matches(['\\', '/']));
    if dir.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("League of Legends.exe")) {
        dir = dir.parent()?.to_path_buf();
    }
    [dir.clone(), dir.join("Game")].into_iter().find(|d| d.join("DATA").join("FINAL").join("Global.wad.client").is_file())
}

/// Riot's install records, then the usual folders on every drive.
pub fn detect_game_dir() -> Option<PathBuf> {
    let mut candidates: Vec<String> = Vec::new();
    #[cfg(target_os = "windows")]
    {
        let base = PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into())).join("Riot Games");
        let yaml = base.join("Metadata").join("league_of_legends.live").join("league_of_legends.live.product_settings.yaml");
        if let Ok(text) = std::fs::read_to_string(&yaml) {
            for line in text.lines() {
                if let Some(rest) = line.trim().strip_prefix("product_install_full_path:") {
                    let v = rest.trim().trim_matches(['"', '\'']);
                    if !v.is_empty() {
                        candidates.push(v.to_string());
                    }
                }
            }
        }
        if let Ok(text) = std::fs::read_to_string(base.join("RiotClientInstalls.json")) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(obj) = v.get("associated_client").and_then(|a| a.as_object()) {
                    candidates.extend(obj.keys().filter(|k| k.to_lowercase().contains("league of legends")).cloned());
                }
            }
        }
        let rel = [
            "Riot Games\\League of Legends",
            "Games\\Riot Games\\League of Legends",
            "Games\\League of Legends",
            "Program Files\\Riot Games\\League of Legends",
            "Program Files (x86)\\Riot Games\\League of Legends",
            "League of Legends",
        ];
        for d in b'C'..=b'Z' {
            let drive = format!("{}:\\", d as char);
            if Path::new(&drive).exists() {
                candidates.extend(rel.iter().map(|r| format!("{drive}{r}")));
            }
        }
    }
    #[cfg(target_os = "macos")]
    candidates.push("/Applications/League of Legends.app/Contents/LoL/Game".into());
    candidates.iter().find_map(|c| resolve_game_dir(c))
}
