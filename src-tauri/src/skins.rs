//! Skin files: downloaded from the LeagueSkins library (github.com/Alban1911/LeagueSkins)
//! and kept in a local cache, checked against the library's manifest so a skin
//! rebuilt for a new game patch is downloaded again.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SKINS_BASE: &str = "https://raw.githubusercontent.com/Alban1911/LeagueSkins/main/skins";
const MIRROR_BASE: &str = "https://cdn.jsdelivr.net/gh/Alban1911/LeagueSkins@main/skins";
const MANIFEST_URL: &str = "https://raw.githubusercontent.com/Alban1911/LeagueSkins/manifest/manifest.json";

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SkinPick {
    pub champion_id: i64,
    pub skin_id: i64,
    #[serde(default)]
    pub chroma_id: Option<i64>,
    #[serde(default)]
    pub name: String,
}

impl SkinPick {
    /// The file's path in the library: skins/<champion>/<skin>/<skin>.fantome,
    /// a chroma's under its skin.
    pub fn repo_path(&self) -> String {
        let champ = if self.skin_id >= 1000 { self.skin_id / 1000 } else { self.champion_id };
        match self.chroma_id.filter(|c| *c > 0) {
            Some(c) => format!("skins/{champ}/{}/{c}/{c}.fantome", self.skin_id),
            None => format!("skins/{champ}/{}/{}.fantome", self.skin_id, self.skin_id),
        }
    }
}

type Manifest = HashMap<String, (String, u64)>;

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("autrex-mini")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()
        .unwrap_or_default()
}

async fn manifest() -> Option<Arc<Manifest>> {
    static CACHE: tokio::sync::Mutex<Option<(Instant, Arc<Manifest>)>> = tokio::sync::Mutex::const_new(None);
    let mut c = CACHE.lock().await;
    if let Some((at, m)) = c.as_ref() {
        if at.elapsed() < Duration::from_secs(20 * 60) {
            return Some(m.clone());
        }
    }
    let v: serde_json::Value = http().get(MANIFEST_URL).send().await.ok()?.json().await.ok()?;
    if v.get("version").and_then(|x| x.as_u64()) != Some(1) {
        return None;
    }
    let mut m = Manifest::new();
    for f in v.get("files")?.as_array()? {
        if let (Some(p), Some(sha), Some(size)) = (f.get(0).and_then(|x| x.as_str()), f.get(1).and_then(|x| x.as_str()), f.get(2).and_then(|x| x.as_u64())) {
            m.insert(p.to_string(), (sha.to_lowercase(), size));
        }
    }
    let m = Arc::new(m);
    *c = Some((Instant::now(), m.clone()));
    Some(m)
}

fn git_blob_sha1(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(format!("blob {}\0", bytes.len()).as_bytes());
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

async fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let r = http().get(url).send().await.map_err(|e| e.to_string())?;
    if r.status().as_u16() == 404 {
        return Err("this skin is not in the library".into());
    }
    if !r.status().is_success() {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    r.bytes().await.map(|b| b.to_vec()).map_err(|e| e.to_string())
}

/// The skin's file on disk: from the cache when it is the library's current one, else downloaded.
pub async fn download(pick: &SkinPick) -> Result<PathBuf, String> {
    let rel = pick.repo_path();
    let path = crate::platform::mini_dir().ok_or("no data folder")?.join("cache").join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    let want = manifest().await.and_then(|m| m.get(&rel).cloned());
    if let Ok(bytes) = std::fs::read(&path) {
        let current = match &want {
            Some((sha, _)) => git_blob_sha1(&bytes) == *sha,
            None => !bytes.is_empty(), // offline: use what we have
        };
        if current {
            return Ok(path);
        }
    }
    let url = format!("{SKINS_BASE}/{}", rel.trim_start_matches("skins/"));
    let bytes = match fetch(&url).await {
        Ok(b) => b,
        Err(e) if e.contains("not in the library") => return Err(e),
        Err(_) => fetch(&format!("{MIRROR_BASE}/{}", rel.trim_start_matches("skins/"))).await?,
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, &bytes).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| e.to_string())?;
    Ok(path)
}
