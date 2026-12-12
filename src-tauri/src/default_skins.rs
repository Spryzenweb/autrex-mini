//! "Everyone else on default skins": every other champion is shown in its
//! base skin, whatever skin its player picked.
//!
//! The game loads a player's skin from `data/characters/<champion>/skins/skinN.bin`
//! (N = the skin's number). For each champion, a package is built whose
//! `skinN.bin` files are small stubs: they link the game's own `skin0.bin` and
//! hold one object, a copy of the base skin's main object under the name
//! `Characters/<Champion>/Skins/SkinN`. The game then finds skin N, and what it
//! finds is the base skin. A stub is much smaller than the file it replaces,
//! so it goes in that file's own slot, like any other mod file.
//!
//! The packages are made once per game version, from the game's own files,
//! and placed after the player's skins and mods: a champion the player has a
//! skin for is left out, and a file another package already changed keeps it.

use crate::wadalign::bintree::fnv1a;
use crate::wadalign::propbin::{latin1, PropBin};
use crate::wadalign::wad::{cached_toc, decompress, file_name, path_hash, read_at};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Skin numbers looked for in a champion's WAD.
const MAX_SKIN: u32 = 200;

/// Champion WADs of the game (`Champions/<Name>.wad.client`, no language
/// WADs): the champion's name in lower case and the WAD.
pub fn champion_wads(final_dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(final_dir.join("Champions")) else { return Vec::new() };
    let mut out: Vec<(String, PathBuf)> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter_map(|p| {
            let name = file_name(&p);
            let stem = name.strip_suffix(".wad.client").or_else(|| name.strip_suffix(".WAD.CLIENT"))?;
            (!stem.contains('.') && !stem.is_empty()).then(|| (stem.to_lowercase(), p.clone()))
        })
        .collect();
    out.sort();
    out
}

/// The champions a skin package changes: the names of its champion WADs.
pub fn package_champions(package: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(f) = std::fs::File::open(package) else { return out };
    let Ok(zf) = zip::ZipArchive::new(f) else { return out };
    for name in zf.file_names() {
        for part in name.replace('\\', "/").split('/') {
            let low = part.to_lowercase();
            if let Some(stem) = low.strip_suffix(".wad.client") {
                if !stem.contains('.') {
                    out.insert(stem.to_string());
                }
            }
        }
    }
    out
}

/// The stubs for one champion: (path in its WAD, bytes), one per skin the
/// WAD has besides the base skin.
pub fn stubs_for(wad: &Path, lc: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
    let toc = cached_toc(wad)?;
    let skin0_path = format!("data/characters/{lc}/skins/skin0.bin");
    let e = toc.get(&path_hash(&skin0_path)).ok_or("no skin0.bin")?;
    let raw = read_at(wad, e.off, e.csz)?;
    let skin0 = if matches!(e.kind, 3 | 4) { decompress(&raw)? } else { raw };
    let bin = PropBin::parse(&skin0)?;
    let main_key = fnv1a(&format!("characters/{lc}/skins/skin0"));
    let i = (0..bin.objects.len())
        .find(|&i| bin.objects[i].get(..4) == Some(&main_key.to_le_bytes()[..]))
        .ok_or("the base skin's main object was not found")?;
    let mut dependencies = bin.dependencies.clone();
    let own = latin1(&format!("DATA/Characters/{lc}/Skins/Skin0.bin"));
    if !dependencies.iter().any(|d| d.eq_ignore_ascii_case(&own)) {
        dependencies.insert(0, own);
    }
    let mut out = Vec::new();
    for n in 1..=MAX_SKIN {
        let path = format!("data/characters/{lc}/skins/skin{n}.bin");
        if !toc.contains_key(&path_hash(&path)) {
            continue;
        }
        let mut object = bin.objects[i].clone();
        object[..4].copy_from_slice(&fnv1a(&format!("characters/{lc}/skins/skin{n}")).to_le_bytes());
        let stub = PropBin { version: 3, dependencies: dependencies.clone(), classes: vec![bin.classes[i]], objects: vec![object] };
        out.push((path, stub.to_bytes()));
    }
    Ok(out)
}

fn write_package(path: &Path, wad_name: &str, stubs: &[(String, Vec<u8>)]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let mut z = zip::ZipWriter::new(f);
    let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let info = serde_json::json!({ "Name": format!("Default skins: {wad_name}"), "Author": "Autrex Mini", "Version": "1", "Description": "" });
    z.start_file("META/info.json", opts).map_err(|e| e.to_string())?;
    z.write_all(info.to_string().as_bytes()).map_err(|e| e.to_string())?;
    for (inner, data) in stubs {
        z.start_file(format!("WAD/{wad_name}/{inner}"), opts).map_err(|e| e.to_string())?;
        z.write_all(data).map_err(|e| e.to_string())?;
    }
    z.finish().map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// The packages for every champion but those in *skip*, made under *root*
/// (one folder per game version; an older version's folder is removed).
pub fn packages(final_dir: &Path, root: &Path, skip: &HashSet<String>) -> Result<Vec<PathBuf>, String> {
    let version = crate::wadalign::plans::game_version(final_dir);
    let tag: String = if version.is_empty() { "unknown".into() } else { version.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '.').collect() };
    let dir = root.join(&tag);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            if e.path() != dir && e.path().is_dir() {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    let mut out = Vec::new();
    for (lc, wad) in champion_wads(final_dir) {
        if skip.contains(&lc) {
            continue;
        }
        let pkg = dir.join(format!("{lc}.fantome"));
        let none = dir.join(format!("{lc}.none"));
        if none.exists() {
            continue;
        }
        if !pkg.exists() {
            match stubs_for(&wad, &lc) {
                Ok(stubs) if !stubs.is_empty() => write_package(&pkg, &file_name(&wad), &stubs)?,
                Ok(_) => {
                    let _ = std::fs::write(&none, "no other skins");
                    continue;
                }
                Err(e) => {
                    eprintln!("[DEFAULT-SKINS] {lc}: {e}");
                    let _ = std::fs::write(&none, e);
                    continue;
                }
            }
        }
        out.push(pkg);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With a real game: DEFAULT_SKINS_FINAL=<Game/DATA/FINAL> DEFAULT_SKINS_OUT=<dir>
    /// WADALIGN_PLANS=<dir>, builds the packages and places them all (nothing is
    /// written to the game).
    #[test]
    #[ignore]
    fn real_game_default_skins() {
        let final_dir = PathBuf::from(std::env::var("DEFAULT_SKINS_FINAL").expect("DEFAULT_SKINS_FINAL"));
        let out = PathBuf::from(std::env::var("DEFAULT_SKINS_OUT").expect("DEFAULT_SKINS_OUT"));
        let t0 = std::time::Instant::now();
        let pkgs = packages(&final_dir, &out, &HashSet::new()).unwrap();
        let made = t0.elapsed();
        let stubs: usize = pkgs.iter().map(|p| zip::ZipArchive::new(std::fs::File::open(p).unwrap()).unwrap().len() - 1).sum();
        println!("DEFAULT {} packages, {stubs} stubs, made in {:.1}s", pkgs.len(), made.as_secs_f32());
        let plans = std::env::var("WADALIGN_PLANS").ok().map(PathBuf::from);
        if std::env::var("DEFAULT_SKINS_ALONE").is_ok() {
            // As the background warm-up does: each package on its own
            let t = std::time::Instant::now();
            for p in &pkgs {
                let mut b = crate::wadalign::build::PatchBuilder::new(&final_dir, None, None).unwrap();
                b.set_plan_dir(plans.clone());
                b.add(p).unwrap();
            }
            println!("DEFAULT one by one in {:.1}s", t.elapsed().as_secs_f32());
        }
        let t1 = std::time::Instant::now();
        let mut b = crate::wadalign::build::PatchBuilder::new(&final_dir, None, None).unwrap();
        b.set_plan_dir(std::env::var("WADALIGN_PLANS").ok().map(PathBuf::from));
        let (placed, left) = b.add_all(&pkgs).unwrap();
        let patch = b.patch().unwrap();
        println!(
            "DEFAULT placed {}/{} in {:.1}s, {} WAD, {} B; left out: {}",
            placed.len(),
            pkgs.len(),
            t1.elapsed().as_secs_f32(),
            patch.wads.len(),
            patch.size(),
            left.join(" | ")
        );
    }
}

