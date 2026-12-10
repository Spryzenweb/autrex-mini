//! The user's own mods (.fantome / .zip): copied into the app's folder, listed
//! with a switch each. Enabled ones are written with the picked skins.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone)]
pub struct CustomMod {
    /// its file in the mods folder
    pub file: String,
    pub name: String,
    pub enabled: bool,
}

fn mods_dir() -> Result<PathBuf, String> {
    let d = crate::platform::mini_dir().ok_or("no data folder")?.join("mods");
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    Ok(d)
}

fn list_path() -> Result<PathBuf, String> {
    Ok(mods_dir()?.join("mods.json"))
}

pub fn list() -> Vec<CustomMod> {
    let Ok(p) = list_path() else { return Vec::new() };
    let mods: Vec<CustomMod> = std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let dir = mods_dir().unwrap_or_default();
    mods.into_iter().filter(|m| dir.join(&m.file).is_file()).collect()
}

fn save(mods: &[CustomMod]) -> Result<(), String> {
    let text = serde_json::to_string_pretty(mods).map_err(|e| e.to_string())?;
    std::fs::write(list_path()?, text).map_err(|e| e.to_string())
}

/// The mod's name in its META/info.json, else its file name.
fn mod_name(path: &Path) -> String {
    let from_meta = (|| {
        use std::io::Read;
        let mut zf = zip::ZipArchive::new(std::fs::File::open(path).ok()?).ok()?;
        let name = zf.file_names().find(|n| n.replace('\\', "/").eq_ignore_ascii_case("META/info.json"))?.to_string();
        let mut text = String::new();
        zf.by_name(&name).ok()?.read_to_string(&mut text).ok()?;
        let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        Some(v.get("Name")?.as_str()?.trim().to_string()).filter(|s| !s.is_empty())
    })();
    from_meta.unwrap_or_else(|| path.file_stem().unwrap_or_default().to_string_lossy().to_string())
}

pub fn add(paths: &[String]) -> Result<Vec<CustomMod>, String> {
    let dir = mods_dir()?;
    let mut mods = list();
    for p in paths {
        let src = Path::new(p);
        let ext = src.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if ext != "fantome" && ext != "zip" {
            return Err(format!("{}: only .fantome and .zip mods can be added", src.display()));
        }
        // A readable package: its table of contents opens
        zip::ZipArchive::new(std::fs::File::open(src).map_err(|e| e.to_string())?)
            .map_err(|_| format!("{}: not a readable mod package", src.display()))?;
        let stem = src.file_stem().unwrap_or_default().to_string_lossy().to_string();
        let mut file = format!("{stem}.{ext}");
        let mut n = 2;
        while dir.join(&file).exists() {
            file = format!("{stem} ({n}).{ext}");
            n += 1;
        }
        std::fs::copy(src, dir.join(&file)).map_err(|e| e.to_string())?;
        mods.push(CustomMod { name: mod_name(&dir.join(&file)), file, enabled: true });
    }
    save(&mods)?;
    Ok(mods)
}

pub fn set_enabled(file: &str, enabled: bool) -> Result<Vec<CustomMod>, String> {
    let mut mods = list();
    for m in mods.iter_mut().filter(|m| m.file == file) {
        m.enabled = enabled;
    }
    save(&mods)?;
    Ok(mods)
}

pub fn remove(file: &str) -> Result<Vec<CustomMod>, String> {
    let mut mods = list();
    mods.retain(|m| m.file != file);
    let _ = std::fs::remove_file(mods_dir()?.join(file));
    save(&mods)?;
    Ok(mods)
}

/// The enabled mods' files, with their names.
pub fn enabled() -> Vec<(PathBuf, String)> {
    let dir = mods_dir().unwrap_or_default();
    list().into_iter().filter(|m| m.enabled).map(|m| (dir.join(&m.file), m.name)).collect()
}
