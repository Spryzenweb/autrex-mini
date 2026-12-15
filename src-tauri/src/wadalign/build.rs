//! Kostüm paketlerini oyunun WAD'larının bir yamasına çevirir (kostüm
//! kuralları).
//!
//! Paket, kostümü skin 0 olarak taşıyan şampiyon WAD'lı bir .fantome. İçindekiler
//! tablosunda hiçbir şey değişmez; her dosya var olan bir zstd slotuna, o slotun
//! boyutuna ve özetine hizalanarak girer:
//!
//! - skin0.bin yeniden yazılınca kendi slotuna sığmaz: Global.wad.client'ın
//!   kullanılmayan slotlarına (GLOBAL_BORROW_SLOTS) gider, şampiyonun skin0
//!   slotu onlara bağlanan küçük bir BIN alır;
//! - animasyon BIN'i de bir Global slotuna;
//! - model (.skn) kendi slotuna, gerekirse kırpılarak;
//! - olay bankı kendi slotuna, ya da şampiyon WAD'ının kostümün kullanmadığı bir
//!   _events.bnk slotuna, ya da haritanın MAP_EVENTS_DONORS'undan birine;
//! - ortak bank (Common.wad.client'ınki) kendi slotuna ya da haritanın
//!   SHARED_BANK_DONORS'una; harita BIN'i ona çevrilir.
//!
//! Bu kuralların yerleştiremediği paketler (kendi dokuları olan özel kostüm,
//! özel modlar, GameData düzenlemeleri) desteklenmiyor: çağıran eski yola döner.

use super::propbin::{
    contains, from_latin1, latin1, link_stub, pad_bnk_exact, pad_prop_exact, replace_prop_string_values,
    retarget_play_actions, split_prop, trim_skn_to_fit, wwise_hash, PropBin,
};
use super::wad::{
    cached_toc, content_digest, decompress, det_filler, file_name, holds_patch, make_frame, path_hash,
    prefix_budget, read_at, read_head_and_toc, sha256_hex, wad_toc_data, xx3, Entry, Toc, SKIP_MAGIC,
};
use super::xxh3::{choose_construction, solve_suffix};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Global.wad.client'ta yolu bilinen, kullanılmayan TFT / Loot zstd slotları.
pub(super) const GLOBAL_BORROW_SLOTS: [&str; 14] = [
    "ASSETS/UX/TFT/Mograph/Playbooks/Champions/Legend_FullScreen_AurelionSol_2048.tex",
    "ASSETS/UX/TFT/Mograph/Playbooks/Champions/Legend_FullScreen_TwistedFate_2048.tex",
    "ASSETS/UX/TFT/Mograph/Playbooks/Champions/Legend_FullScreen_TahmKench_2048.tex",
    "ASSETS/UX/TFT/Mograph/Playbooks/Champions/Legend_FullScreen_LeeSin_2048.tex",
    "ASSETS/UX/TFT/Mograph/Playbooks/Champions/Legend_FullScreen_Caitlyn_2048.tex",
    "ASSETS/Maps/Particles/TFT/Booms/UnboundLeblanc_Coven/PetStyleTwoLeblanc_Coven_Boom_AlterEgo.skn",
    "ASSETS/Maps/Particles/TFT/Booms/Chibi_Leesin_DragonFist/PetChibiLeeSin_DragonFist_Boom_ANM2.skn",
    "ASSETS/Maps/Particles/TFT/Zooms/Portal2_Worlds2025/TFT_Portal2_Worlds2025_Yunara_Ani_ZoomArrive.skn",
    "ASSETS/Loot/Companions/Ghosty/Loot_Ghosty_Sentinel_Sentinel1_Tier1.tex",
    "ASSETS/Loot/Companions/Buglet/Loot_Buglet_Sentinel_Sentinel1_Tier1.tex",
    "ASSETS/Loot/Companions/Gargoyle/Loot_Gargoyle_Sentinel_Sentinel1_Tier1.tex",
    "ASSETS/Loot/Companions/SGPig/Loot_SGPig_Lovestruck_Tier3.tex",
    "ASSETS/Loot/Companions/SGPig/Loot_SGPig_Firecracker_Tier3.tex",
    "ASSETS/Loot/Companions/SGPig/Loot_SGPig_Fuwa_Tier3.tex",
];

/// Haritaya göre, normal bir maçın çalmadığı _events.bnk slotları (DATA/FINAL'a göre).
pub(super) fn map_events_donors(map: Option<i64>) -> &'static [(&'static str, &'static str)] {
    match map {
        Some(11) => &[
            ("Maps/Shipping/Map11.wad.client", "assets/sounds/wwise2016/sfx/shared/mode_ruby_global_sfx_events.bnk"),
            ("Maps/Shipping/Map11.wad.client", "assets/sounds/wwise2016/sfx/shared/items_sightward_skin09_events.bnk"),
            ("Maps/Shipping/Map11.wad.client", "assets/sounds/wwise2016/sfx/shared/env_map11_bloom2025_events.bnk"),
        ],
        Some(12) => &[
            ("Maps/Shipping/Map12.wad.client", "assets/sounds/wwise2016/sfx/shared/mode_jade_sfx_events.bnk"),
            ("Maps/Shipping/Map12.wad.client", "assets/sounds/wwise2016/sfx/shared/mode_slime2018_sfx_events.bnk"),
            ("Maps/Shipping/Map12.wad.client", "assets/sounds/wwise2016/sfx/shared/items_sightward_skin09_events.bnk"),
            ("Maps/Shipping/Map12.wad.client", "assets/sounds/wwise2016/sfx/shared/env_map11_bloom2025_events.bnk"),
            ("Maps/Shipping/Map12.wad.client", "assets/sounds/wwise2016/sfx/shared/env_map14_sfx_events.bnk"),
        ],
        _ => &[],
    }
}

/// Map donor groups for hosted banks: explicit maps write only that map's WAD,
/// while `None` uses the intersection of Map11 and Map12 whitelists so a hosted
/// bank works in both Summoner's Rift / Practice Tool (Map11) and ARAM (Map12).
/// Note: modes whose map WAD does not carry these paths (e.g. Arena Map30) will
/// silently fail to load the relocated bank in Wwise without crashing.
pub(super) fn map_bank_donor_groups(map: Option<i64>) -> Vec<(&'static str, Vec<&'static str>)> {
    if map.is_some() {
        return map_events_donors(map).iter().map(|(rel, path)| (*path, vec![*rel])).collect();
    }
    let m11 = map_events_donors(Some(11));
    let m12 = map_events_donors(Some(12));
    let mut out = Vec::new();
    for (rel11, path) in m11 {
        if let Some((rel12, _)) = m12.iter().find(|(_, p)| *p == *path) {
            out.push((*path, vec![*rel11, *rel12]));
        }
    }
    out
}

/// Haritaya göre, paketin ortak bankları için boş slotlar. Ödünç yol bankın
/// kendi yolu kadar uzun olmalı: harita BIN'inde boyut değişmez.
fn shared_bank_donors(map: Option<i64>) -> &'static [(&'static str, &'static str)] {
    match map {
        Some(11) => &[("Maps/Shipping/Map11.wad.client", "assets/sounds/wwise2016/sfx/shared/mus_map11_seasonal_25s1_boba_events.bnk")],
        Some(12) => &[("Maps/Shipping/Map12.{locale}.wad.client", "assets/sounds/wwise2016/vo/en_us/shared/npc_map12_bilgewater_vo_events.bnk")],
        _ => &[],
    }
}

const VO_LOCALES: [&str; 11] = ["fr_FR", "de_DE", "es_ES", "it_IT", "ko_KR", "ja_JP", "zh_CN", "pt_BR", "ru_RU", "pl_PL", "tr_TR"];
const SKN_MAGIC: [u8; 4] = [0x33, 0x22, 0x11, 0x00];
/// Bir özel kostümün kendine ait getirdikleri: doku, statik model, iskelet, animasyon
const CUSTOM_SKIN_ASSETS: [&[u8]; 6] = [b"DDS ", b"TEX\x00", b"r3d2Mesh", b"r3d2sklt", b"r3d2anmd", b"r3d2canm"];

#[derive(Debug)]
pub enum BuildError {
    /// Bu kuralların yerleştiremediği paket: eski yol kullanılır.
    Unsupported(String),
    /// Kurulum durduruldu (son yama dosyaları şimdi istiyor).
    Cancelled,
    /// Bir oyun WAD'ı hâlâ kimsenin geri alamadığı bir yama taşıyor: oyun onarılmalı.
    GameFilesPatched(String),
    Other(String),
    /// Ertelenen bir dosya seçilen slota sığmadı: paket dosya dosya yeniden yerleşir.
    DeferredMisfit(String),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BuildError::Unsupported(e) => write!(f, "desteklenmiyor: {e}"),
            BuildError::Cancelled => write!(f, "durduruldu"),
            BuildError::GameFilesPatched(e) => write!(f, "oyun dosyaları hâlâ yamalı: {e}"),
            BuildError::Other(e) | BuildError::DeferredMisfit(e) => write!(f, "{e}"),
        }
    }
}

impl From<String> for BuildError {
    fn from(e: String) -> Self {
        BuildError::Other(e)
    }
}

pub(super) type BResult<T> = Result<T, BuildError>;

// ------------------------------------------------------------ hizalı parçalar

struct MemoryCache {
    map: HashMap<[u8; 32], (Arc<Vec<u8>>, u64)>,
    bytes: usize,
    tick: u64,
}

const MEMORY_LIMIT: usize = 256 * 1024 * 1024;
static MEMORY: Mutex<Option<MemoryCache>> = Mutex::new(None);

fn memory_key(payload: &[u8], slot: &Entry, key: &str, min_level: i32) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let inner: [u8; 32] = Sha256::digest(payload).into();
    for part in [key.as_bytes(), format!("{min_level}").as_bytes(), format!("{}:{}:{:x}", slot.csz, slot.usz, slot.ck).as_bytes(), &inner[..]] {
        h.update((part.len() as u32).to_le_bytes());
        h.update(part);
    }
    h.finalize().into()
}

fn memory_get(k: &[u8; 32]) -> Option<Arc<Vec<u8>>> {
    let mut g = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    let c = g.as_mut()?;
    c.tick += 1;
    let t = c.tick;
    c.map.get_mut(k).map(|v| {
        v.1 = t;
        v.0.clone()
    })
}

fn memory_put(k: [u8; 32], v: Arc<Vec<u8>>) {
    let mut g = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    let c = g.get_or_insert_with(|| MemoryCache { map: HashMap::new(), bytes: 0, tick: 0 });
    c.tick += 1;
    let t = c.tick;
    if c.map.insert(k, (v.clone(), t)).is_none() {
        c.bytes += v.len();
    }
    while c.bytes > MEMORY_LIMIT {
        let Some(oldest) = c.map.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| *k) else { break };
        if let Some((v, _)) = c.map.remove(&oldest) {
            c.bytes -= v.len();
        }
    }
}

/// *payload*'ı slotun tam boyutunda ve özetinde bir parça yapar: zstd çerçevesi,
/// ardından yalnız özetin okuduğu bir atlanabilir çerçeve (SHA-256 akışı dolgu).
/// *min_level*'den 22'ye seviyeler denenir.
pub fn aligned(payload: &[u8], slot: &Entry, key: &str, min_level: i32, check: &dyn Fn() -> BResult<()>) -> BResult<Arc<Vec<u8>>> {
    let mk = memory_key(payload, slot, key, min_level);
    if let Some(hit) = memory_get(&mk) {
        return Ok(hit);
    }
    let budget = prefix_budget(slot.csz);
    let mut frame = None;
    let mut cand_len = 0;
    for lv in min_level..=22 {
        check()?;
        let cand = make_frame(payload, lv)?;
        cand_len = cand.len();
        if cand.len() + 8 <= budget {
            frame = Some(cand);
            break;
        }
    }
    let Some(frame) = frame else {
        return Err(BuildError::Other(format!(
            "{key}: compressed payload ({} B at lv22) exceeds slot budget {budget} B (csz {})",
            cand_len + 8,
            slot.csz
        )));
    };
    let mut prefix = frame.clone();
    prefix.extend_from_slice(&SKIP_MAGIC.to_le_bytes());
    prefix.extend_from_slice(&((slot.csz - frame.len() - 8) as u32).to_le_bytes());
    if choose_construction(prefix.len(), slot.csz).is_none() {
        return Err(BuildError::Other(format!("{key}: no closed-form window for csz {}", slot.csz)));
    }
    let filler = det_filler(key, slot.csz - prefix.len());
    let out = solve_suffix(&prefix, slot.csz, slot.ck, &filler)?;
    if xx3(&out) != slot.ck {
        return Err(BuildError::Other(format!("{key}: aligned digest mismatch")));
    }
    if decompress(&out)? != payload {
        return Err(BuildError::Other(format!("{key}: aligned chunk decompression mismatch")));
    }
    let out = Arc::new(out);
    memory_put(mk, out.clone());
    Ok(out)
}

/// Bir Wwise bankını *target_path* adlı zstd .bnk slotuna koyar. Başka bir adla
/// girerse kimliği (BKHD'de ve Play eylemlerinde) yeni dosya adının özeti olur.
pub(super) fn aligned_bnk(raw: &[u8], slot: &Entry, target_path: &str, key: &str, check: &dyn Fn() -> BResult<()>) -> BResult<Arc<Vec<u8>>> {
    if slot.kind != 3 {
        return Err(BuildError::Other(format!("{key}: expected a zstd (type 3) slot")));
    }
    let mut bnk = raw.to_vec();
    if bnk.len() < 16 || &bnk[..4] != b"BKHD" {
        return Err(BuildError::Other(format!("{key}: invalid Wwise .bnk header")));
    }
    let bkhd_end = 8 + u32::from_le_bytes(bnk[4..8].try_into().unwrap()) as usize;
    if bkhd_end > bnk.len() {
        return Err(BuildError::Other(format!("{key}: truncated BKHD chunk")));
    }
    let stem = target_path.rsplit('/').next().unwrap_or(target_path);
    let stem = stem.rsplit_once('.').map(|(a, _)| a).unwrap_or(stem);
    let new_id = wwise_hash(stem);
    let old_id = u32::from_le_bytes(bnk[12..16].try_into().unwrap());
    if new_id != old_id {
        bnk[12..16].copy_from_slice(&new_id.to_le_bytes());
        retarget_play_actions(&mut bnk, bkhd_end, old_id, new_id)?;
    }
    let padded = pad_bnk_exact(&bnk, slot.usz)?;
    aligned(&padded, slot, key, 3, check)
}

// ------------------------------------------------------------ yama

#[derive(Clone)]
pub struct SlotPatch {
    pub off: u64,
    pub csz: usize,
    pub data: Arc<Vec<u8>>,
    pub orig_digest: String,
    pub new_digest: String,
    /// Önceden kurulan yamada oyunun kendi baytları: PatchStore saklar, sonra bırakılır.
    pub orig: Option<Vec<u8>>,
}

#[derive(Clone)]
pub struct WadPatch {
    pub game: PathBuf,
    pub size: u64,
    pub toc_sha256: String,
    pub slots: Vec<SlotPatch>,
}

/// Değişen her slotun yeni baytları, oyun WAD'ı başına. WAD'lar yazılış
/// sırasında: önce ev sahipleri (Global, haritalar), şampiyonlar en son.
#[derive(Clone)]
pub struct Patch {
    pub wads: Vec<WadPatch>,
    pub skins: Vec<String>,
    pub final_dir: PathBuf,
}

impl Patch {
    pub fn size(&self) -> usize {
        self.wads.iter().flat_map(|w| w.slots.iter()).map(|s| s.csz).sum()
    }
}

/// Bir oyun yolu anahtar olarak (Windows yolları büyük/küçük harf duyarsız).
fn sha1_hex(b: &[u8]) -> String {
    use sha1::Digest;
    sha1::Sha1::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

pub(super) fn wkey(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/").to_lowercase()
}

struct Package {
    /// Paketin WAD'ını adlandırdığı gibi (WAD/Annie.wad.client'ta Annie)
    champion: String,
    /// (yol özeti, WAD adı, açılmış baytlar), paketteki sırayla
    files: Vec<(u64, String, Vec<u8>)>,
}

pub(super) fn zip_read(zf: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Result<Vec<u8>, String> {
    let mut f = zf.by_name(name).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    f.read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// META/info.json'daki katmanların sırası: önce base, sonra önceliğe, sonra ada göre.
pub(super) fn layer_order(zf: &mut zip::ZipArchive<std::fs::File>) -> HashMap<String, usize> {
    let info = zip_read(zf, "META/info.json").unwrap_or_else(|_| b"{}".to_vec());
    let text = String::from_utf8_lossy(&info);
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_default();
    let mut layers: Vec<(String, i64)> = v
        .get("Layers")
        .and_then(|l| l.as_object())
        .map(|o| {
            o.iter()
                .map(|(k, m)| (k.clone(), m.get("Priority").and_then(|p| p.as_i64()).unwrap_or(0)))
                .collect()
        })
        .unwrap_or_default();
    layers.sort_by(|a, b| {
        let ka = (a.0.to_lowercase() != "base", a.1, a.0.clone());
        let kb = (b.0.to_lowercase() != "base", b.1, b.0.clone());
        ka.cmp(&kb)
    });
    layers.into_iter().enumerate().map(|(r, (n, _))| (n.to_lowercase(), r)).collect()
}

/// Paketin dosyaları ve skin 0'ı olan şampiyon. Kostüm değilse (özel mod) ya
/// da GameData düzenlemesi taşıyorsa Unsupported.
/// Paketin GameData düzenlemeleri var mı (taşınmadı: eski yola döner).
fn read_package(path: &Path) -> BResult<Package> {
    let unsupported = |e: String| BuildError::Unsupported(format!("{}: {e}", file_name(path)));
    let f = std::fs::File::open(path).map_err(|e| unsupported(e.to_string()))?;
    let mut zf = zip::ZipArchive::new(f).map_err(|e| unsupported(format!("not a readable skin package ({e})")))?;
    let names: Vec<String> = zf.file_names().map(str::to_string).collect();
    let rank = layer_order(&mut zf);
    let mut found: Vec<(usize, String, String)> = Vec::new();
    for name in &names {
        if name.to_lowercase().ends_with(".wad.client") {
            let parts: Vec<String> = name.replace('\\', "/").split('/').map(str::to_string).collect();
            let folder = if parts.len() > 1 { parts[0].to_lowercase() } else { "wad".into() };
            let layer = if folder == "wad" {
                "base".to_string()
            } else if let Some(rest) = folder.strip_prefix("wad_") {
                rest.to_string()
            } else {
                folder
            };
            let r = rank.get(&layer).copied().unwrap_or(if layer == "base" { 0 } else { rank.len() + 1 });
            found.push((r, layer, name.clone()));
        }
    }
    found.sort();
    let mut wads: Vec<(String, Vec<u8>, Toc)> = Vec::new();
    for (_, _, name) in found {
        let raw = zip_read(&mut zf, &name).map_err(unsupported)?;
        let toc = wad_toc_data(&raw).map_err(unsupported)?;
        let base = name.replace('\\', "/").rsplit('/').next().unwrap_or(&name).to_string();
        wads.push((base, raw, toc));
    }
    let hashes: HashSet<u64> = wads.iter().flat_map(|(_, _, t)| t.keys().copied()).collect();
    let champion = wads
        .iter()
        .map(|(w, _, _)| w.split('.').next().unwrap_or("").to_string())
        .find(|c| hashes.contains(&path_hash(&format!("data/characters/{c}/skins/skin0.bin"))))
        .ok_or_else(|| unsupported("no champion's skin0.bin in it (a custom mod)".into()))?;
    let mut files: Vec<(u64, String, Vec<u8>)> = Vec::new();
    let mut at: HashMap<u64, usize> = HashMap::new();
    for (wname, raw, toc) in &wads {
        let mut entries: Vec<(&u64, &Entry)> = toc.iter().collect();
        entries.sort_by_key(|(_, e)| e.idx);
        for (ph, e) in entries {
            let chunk = raw
                .get(e.off as usize..e.off as usize + e.csz)
                .ok_or_else(|| unsupported("entry out of the archive".into()))?;
            let data = if matches!(e.kind, 3 | 4) { decompress(chunk).map_err(unsupported)? } else { chunk.to_vec() };
            match at.get(ph) {
                Some(&i) => files[i] = (*ph, wname.clone(), data),
                None => {
                    at.insert(*ph, files.len());
                    files.push((*ph, wname.clone(), data));
                }
            }
        }
    }
    Ok(Package { champion, files })
}

/// `raw`'daki `[A-Za-z0-9_/.-]{min,max}\.(ext)` eşleşmeleri (Python re.finditer gibi:
/// soldan, açgözlü, çakışmasız; büyük/küçük harf duyarsız).
fn find_paths(raw: &[u8], min: usize, max: usize, exts: &[&str]) -> Vec<Vec<u8>> {
    let allowed = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'/' | b'.' | b'-');
    let n = raw.len();
    // Her konumdan başlayan izinli karakter dizisinin sonu
    let mut run_end = vec![0usize; n + 1];
    run_end[n] = n;
    for i in (0..n).rev() {
        run_end[i] = if allowed(raw[i]) { run_end[i + 1] } else { i };
    }
    let is_ext = |j: usize| {
        j + 4 <= n
            && raw[j] == b'.'
            && exts.iter().any(|e| raw[j + 1..j + 4].eq_ignore_ascii_case(e.as_bytes()))
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if !allowed(raw[i]) {
            i += 1;
            continue;
        }
        let hi = (i + max).min(run_end[i]);
        let mut hit = None;
        let mut j = hi;
        while j >= i + min {
            if is_ext(j) {
                hit = Some(j);
                break;
            }
            j -= 1;
        }
        match hit {
            Some(j) => {
                out.push(raw[i..j + 4].to_vec());
                i = j + 4;
            }
            None => i += 1,
        }
    }
    out
}

#[derive(Clone)]
pub(super) struct MapBin {
    pub(super) wad: PathBuf,
    pub(super) slot: Entry,
    pub(super) game: Vec<u8>,
    pub(super) current: Vec<u8>,
}

pub type Check = Arc<dyn Fn() -> bool + Send + Sync>;

/// Kostüm paketlerini oyunun WAD'larına, hepsi tek yamada yerleştirir.
pub struct PatchBuilder {
    pub(super) final_dir: PathBuf,
    pub(super) champions_dir: PathBuf,
    pub(super) map_id: Option<i64>,
    pub(super) cancelled: Option<Check>,
    pub(super) global_wad: PathBuf,
    pub(super) pool: Vec<(String, u64, Entry)>,
    pub(super) used_pool: HashSet<u64>,
    pub(super) used_slots: HashSet<(String, u64)>,
    pub(super) chunks_by_wad: Vec<(PathBuf, Vec<(Entry, Arc<Vec<u8>>)>)>,
    pub(super) map_bin: Option<MapBin>,
    pub(super) wad_slots: HashMap<String, (Arc<Toc>, Arc<HashSet<u64>>)>,
    pub skins: Vec<String>,
    pub(super) map_rebuilt: bool,
    pub(super) game_wads: Option<(Vec<PathBuf>, std::collections::BTreeMap<String, PathBuf>)>,
    pub(super) host_pool: Option<Arc<super::mods::HostPool>>,
    pub(super) ordered: HashMap<String, Arc<Vec<(u64, Entry)>>>,
    /// Nesne dizininin diskteki önbelleği (objindex.rs); None: yalnız bellekte
    pub(super) index_dir: Option<PathBuf>,
    game_index: Option<Arc<super::objindex::GameIndex>>,
    game_reader: Option<Arc<Mutex<super::objindex::GameReader>>>,
    /// Paketlerin saklanan yerleşimleri (plans.rs); None: her paket yeniden yerleşir
    plans: Option<Arc<super::plans::PlanCache>>,
    /// Haritanın BIN'ine ayrılmış slotlar (reserve_map_bin): (havuz, slotlar)
    map_bin_reserved: (HashSet<u64>, HashSet<(String, u64)>),
}

impl PatchBuilder {
    pub fn new(final_dir: &Path, map_id: Option<i64>, cancelled: Option<Check>) -> BResult<PatchBuilder> {
        let global_wad = final_dir.join("Global.wad.client");
        let ents = cached_toc(&global_wad)?;
        let pool = GLOBAL_BORROW_SLOTS
            .iter()
            .filter_map(|p| {
                let ph = path_hash(p);
                ents.get(&ph).filter(|e| e.kind == 3 && e.dup == 0).map(|e| (p.to_string(), ph, *e))
            })
            .collect();
        Ok(PatchBuilder {
            final_dir: final_dir.to_path_buf(),
            champions_dir: final_dir.join("Champions"),
            map_id: map_id.filter(|m| *m > 0),
            cancelled,
            global_wad,
            pool,
            used_pool: HashSet::new(),
            used_slots: HashSet::new(),
            chunks_by_wad: Vec::new(),
            map_bin: None,
            wad_slots: HashMap::new(),
            skins: Vec::new(),
            map_rebuilt: false,
            game_wads: None,
            host_pool: None,
            ordered: HashMap::new(),
            index_dir: None,
            game_index: None,
            game_reader: None,
            plans: None,
            map_bin_reserved: (HashSet::new(), HashSet::new()),
        })
    }

    /// Paketlerin yerleşimlerinin saklandığı klasör (plans.rs).
    pub fn set_plan_dir(&mut self, dir: Option<PathBuf>) {
        self.plans = dir.map(|d| super::plans::shared_plans(Some(&d), &self.final_dir));
    }

    /// Paketin bir şampiyonun WAD'larına dosyası var mı (kostüm, şampiyon sesi,
    /// efekti): yalnız içindekiler tablosundan.
    pub fn is_champion_package(&mut self, path: &Path) -> bool {
        let names: Vec<String> = std::fs::File::open(path)
            .ok()
            .and_then(|f| zip::ZipArchive::new(f).ok())
            .map(|zf| {
                let mut out: Vec<String> = Vec::new();
                for n in zf.file_names() {
                    if let Some(w) = n.replace('\\', "/").split('/').find(|c| c.to_lowercase().ends_with(".wad.client")) {
                        if !out.iter().any(|o| o.eq_ignore_ascii_case(w)) {
                            out.push(w.to_string());
                        }
                    }
                }
                out
            })
            .unwrap_or_default();
        names.iter().any(|n| self.game_wad(n).is_some_and(|w| wkey(&w).contains("/champions/")))
    }

    /// Paketleri yerleştirir: önce her oyunun paylaştıkları (harita, yazı tipi,
    /// arayüz modları), sonra haritanın BIN'ine yer ayrılır, sonra şampiyonunkiler
    /// (bulduğu her büyük slotu alan kostüm); her grupta verilen öncelik sırasıyla:
    /// önce gelen kazanır. Yerleşemeyen paket yalnız kendisini dışarıda bırakır.
    /// (yerleşenlerin indeksleri, dışarıda kalanlar ve nedenleri)
    pub fn add_all(&mut self, packages: &[PathBuf]) -> BResult<(Vec<usize>, Vec<String>)> {
        let champion: Vec<bool> = packages.iter().map(|p| self.is_champion_package(p)).collect();
        let mut placed = Vec::new();
        let mut left_out = Vec::new();
        for group in [false, true] {
            if group {
                self.reserve_map_bin()?;
            }
            for (i, p) in packages.iter().enumerate().filter(|(i, _)| champion[*i] == group) {
                match self.add(p) {
                    Ok(()) => placed.push(i),
                    Err(e @ (BuildError::Cancelled | BuildError::GameFilesPatched(_))) => return Err(e),
                    Err(e) => {
                        eprintln!("[WADALIGN] Dışarıda: {}: {e}", file_name(p));
                        left_out.push(format!("{}: {e}", file_name(p)));
                    }
                }
            }
        }
        placed.sort();
        Ok((placed, left_out))
    }

    /// Haritanın BIN'inin durumu: oyununkiyse boş, yoksa baytlarının özeti.
    fn map_bin_tag(&self) -> String {
        match &self.map_bin {
            Some(m) if m.current != m.game => sha1_hex(&m.current)[..16].to_string(),
            _ => String::new(),
        }
    }

    fn table_id(&mut self) -> impl Fn(&Path) -> Option<String> + use<> {
        let index = self.game_index();
        move |w: &Path| index.toc_id(w).ok()
    }

    /// Paketi *key* altında saklanan yerleşiminden yerleştirir: bu oyun sürümünde
    /// yapıldıysa, slotlarının hiçbiri bu kurulumda alınmadıysa ve haritanın
    /// BIN'ini düzenliyorsa BIN yapıldığı durumdaysa (*tag*).
    fn place_planned(&mut self, key: &str, label: &str, tag: &str) -> BResult<bool> {
        let Some(plans) = self.plans.clone() else { return Ok(false) };
        let tid = self.table_id();
        let Some(plan) = plans.get(key, &tid) else { return Ok(false) };
        if !plan.used_pool.is_disjoint(&self.used_pool) || !plan.used_slots.is_disjoint(&self.used_slots) {
            return Ok(false);
        }
        let mut map_bin = None;
        if !plan.attachment.is_empty() {
            let (Some(id), Some(rel)) = (self.map_id, plan.meta.map_wad.as_ref()) else { return Ok(false) };
            if plan.meta.bin_before != tag {
                return Ok(false);
            }
            map_bin = Some(match &self.map_bin {
                Some(m) => MapBin { wad: m.wad.clone(), slot: m.slot, game: m.game.clone(), current: plan.attachment.to_vec() },
                None => {
                    let mut map_wad = self.final_dir.clone();
                    for part in rel.split('/') {
                        map_wad.push(part);
                    }
                    let Some(slot) = self.slots(&map_wad)?.0.get(&path_hash(&format!("data/maps/shipping/map{id}/map{id}.bin"))).copied() else {
                        return Ok(false);
                    };
                    let raw = read_at(&map_wad, slot.off, slot.csz)?;
                    if holds_patch(&raw) {
                        return Ok(false);
                    }
                    MapBin { wad: map_wad, slot, game: decompress(&raw)?, current: plan.attachment.to_vec() }
                }
            });
        }
        for (wad, slot, data) in &plan.chunks {
            match self.chunks_by_wad.iter_mut().find(|(p, _)| wkey(p) == wkey(wad)) {
                Some((_, v)) => v.push((*slot, data.clone())),
                None => self.chunks_by_wad.push((wad.clone(), vec![(*slot, data.clone())])),
            }
        }
        self.used_pool.extend(plan.used_pool.iter().copied());
        self.used_slots.extend(plan.used_slots.iter().cloned());
        if let Some(mb) = map_bin {
            self.map_bin = Some(mb);
            self.map_rebuilt |= plan.meta.map_rebuilt;
        }
        self.skins.push(label.to_string());
        eprintln!("[WADALIGN] {label}: saklanan yerleşiminden: {} slot", plan.chunks.len());
        Ok(true)
    }

    /// Az önce yapılan yerleşimi sonraki kurulumlar için saklar: tek başına,
    /// oyunun kendi BIN'inde yapılıp onu düzenlemiyorsa paketin kendi anahtarıyla,
    /// yoksa çeşitlerinden biri olarak.
    #[allow(clippy::too_many_arguments)]
    fn keep_placement(&mut self, key: &str, tag: &str, chunks: Vec<(PathBuf, Entry, Arc<Vec<u8>>)>, used_pool: HashSet<u64>, used_slots: HashSet<(String, u64)>, alone: bool, edits_bin: bool) {
        use super::plans::{variant_keys, Meta, Plan};
        let Some(plans) = self.plans.clone() else { return };
        let tid = self.table_id();
        let mut tables: HashMap<PathBuf, String> = HashMap::new();
        let mut wads: Vec<PathBuf> = chunks.iter().map(|c| c.0.clone()).collect();
        let mut meta = Meta::default();
        let mut attachment = Vec::new();
        if edits_bin {
            if let Some(m) = &self.map_bin {
                attachment = m.current.clone();
                meta.map_wad = Some(m.wad.strip_prefix(&self.final_dir).unwrap_or(&m.wad).to_string_lossy().replace('\\', "/"));
                meta.map_rebuilt = self.map_rebuilt;
                meta.bin_before = tag.to_string();
                wads.push(m.wad.clone());
            }
        }
        wads.push(self.global_wad.clone());
        for w in wads {
            if tables.contains_key(&w) {
                continue;
            }
            let Some(t) = tid(&w) else { return };
            tables.insert(w, t);
        }
        let k = if alone && !edits_bin {
            key.to_string()
        } else {
            let variants = variant_keys(key, if edits_bin { tag } else { "" });
            variants.iter().find(|v| !plans.is_current(v, &tid)).cloned().unwrap_or_else(|| plans.oldest(&variants))
        };
        if self.check().is_err() {
            return;
        }
        plans.put(&k, Plan { chunks, used_pool, used_slots, tables, meta, attachment: Arc::new(attachment) });
    }

    /// Haritanın BIN'inin parçaları, şimdiye kadar yerleşen paketlerin bıraktığı
    /// gibi (bir modun BIN'i gibi barındırılır), ona ayrılan slotlarda ya da
    /// başkalarında; hiçbir slot tutmuyorsa None. Aldığı slotlar bundan sonra ona ayrılır.
    fn place_map_bin(&mut self) -> BResult<Option<Vec<(PathBuf, Entry, Arc<Vec<u8>>)>>> {
        let Some(mb) = self.map_bin.clone() else { return Ok(None) };
        let (rp, rs) = std::mem::take(&mut self.map_bin_reserved);
        self.used_pool.retain(|p| !rp.contains(p));
        self.used_slots.retain(|p| !rs.contains(p));
        let id = self.map_id.unwrap_or(0);
        let ph = path_hash(&format!("data/maps/shipping/map{id}/map{id}.bin"));
        // Aynı BIN daha önce yerleştiyse (her oyun aynı modlar düzenler): baytlarıyla saklanır
        let mut kept_key = None;
        if let Some(plans) = self.plans.clone() {
            let mut text = mb.current.clone();
            text.extend_from_slice(format!("|{id}|rules{}", super::plans::RULES).as_bytes());
            let k = format!("m{}", &sha1_hex(&text)[..23]);
            let tid = self.table_id();
            if let Some(kept) = plans.get(&k, &tid) {
                if kept.used_pool.is_disjoint(&self.used_pool) && kept.used_slots.is_disjoint(&self.used_slots) {
                    self.map_bin_reserved = (kept.used_pool.clone(), kept.used_slots.clone());
                    self.used_pool.extend(kept.used_pool.iter().copied());
                    self.used_slots.extend(kept.used_slots.iter().cloned());
                    return Ok(Some(kept.chunks.clone()));
                }
            }
            kept_key = Some(k);
        }
        let (pool, slots) = (self.used_pool.clone(), self.used_slots.clone());
        let mut placer = super::mods::ModPlacer::new(self, pool, slots, &format!("Map{id} BIN"), true);
        let ok = placer.place_hosted(&mb.wad, ph, &mb.slot, &mb.current)?;
        let (chunks, pool, slots) = (std::mem::take(&mut placer.chunks), placer.used_pool.clone(), placer.used_slots.clone());
        drop(placer);
        if !ok {
            return Ok(None);
        }
        let took: (HashSet<u64>, HashSet<(String, u64)>) =
            (pool.difference(&self.used_pool).copied().collect(), slots.difference(&self.used_slots).cloned().collect());
        if let (Some(k), Some(plans)) = (kept_key, self.plans.clone()) {
            let tid = self.table_id();
            let tables: Option<HashMap<PathBuf, String>> = chunks.iter().map(|c| tid(&c.0).map(|t| (c.0.clone(), t))).collect();
            if let Some(tables) = tables {
                plans.put(&k, super::plans::Plan {
                    chunks: chunks.clone(),
                    used_pool: took.0.clone(),
                    used_slots: took.1.clone(),
                    tables,
                    meta: Default::default(),
                    attachment: Arc::new(Vec::new()),
                });
            }
        }
        self.map_bin_reserved = took;
        self.used_pool = pool;
        self.used_slots = slots;
        Ok(Some(chunks))
    }

    /// Haritanın BIN'inin ihtiyaç duyduğu slotları şimdi ayırır: sonra yerleşen
    /// bir paket (bulduğu her büyük slotu alan bir kostüm) BIN'e yer bırakır.
    pub fn reserve_map_bin(&mut self) -> BResult<()> {
        if self.map_rebuilt && self.map_bin.as_ref().is_some_and(|m| m.current != m.game) {
            self.place_map_bin()?;
        }
        Ok(())
    }

    /// Nesne dizininin önbellek klasörü (oyun verisi düzenlemeleri için).
    pub fn set_index_dir(&mut self, dir: Option<PathBuf>) {
        self.index_dir = dir;
    }

    /// Her nesneyi hangi oyun BIN'inin bildirdiği (objindex::GameIndex).
    pub(super) fn game_index(&mut self) -> Arc<super::objindex::GameIndex> {
        if self.game_index.is_none() {
            self.game_index = Some(super::objindex::shared_game_index(&self.final_dir, self.index_dir.as_deref()));
        }
        self.game_index.clone().unwrap()
    }

    /// Oyunun nesnelerinin kendi kopyaları, oyun verisi başvuruları için.
    pub(super) fn game_reader(&mut self) -> Arc<Mutex<super::objindex::GameReader>> {
        if self.game_reader.is_none() {
            let index = self.game_index();
            self.game_reader = Some(Arc::new(Mutex::new(super::objindex::GameReader::new(index))));
        }
        self.game_reader.clone().unwrap()
    }

    pub(super) fn check(&self) -> BResult<()> {
        match &self.cancelled {
            Some(c) if c() => Err(BuildError::Cancelled),
            _ => Ok(()),
        }
    }

    /// WAD'ın tablosu ve birden çok kaydın paylaştığı veri konumları.
    pub(super) fn slots(&mut self, path: &Path) -> BResult<(Arc<Toc>, Arc<HashSet<u64>>)> {
        let key = wkey(path);
        if let Some(v) = self.wad_slots.get(&key) {
            return Ok(v.clone());
        }
        let ents = cached_toc(path)?;
        let mut seen: HashMap<u64, usize> = HashMap::new();
        for e in ents.values() {
            *seen.entry(e.off).or_default() += 1;
        }
        let shared: HashSet<u64> = seen.into_iter().filter(|(_, n)| *n > 1).map(|(o, _)| o).collect();
        let v = (ents, Arc::new(shared));
        self.wad_slots.insert(key, v.clone());
        Ok(v)
    }

    /// Bir paketi yerleştirir. Hata: paket bu kurallarla yerleşemedi (yama değişmedi).
    pub fn add(&mut self, package: &Path) -> BResult<()> {
        self.check()?;
        let label = file_name(package);
        // Saklanan bir yerleşimi: kendi, başka paketlerin çevresinde yapılanlar
        // (haritanın BIN'i ne olursa olsun), sonra BIN'i şimdiki durumundan düzenleyenler
        let tag = self.map_bin_tag();
        let key = if self.plans.is_some() { super::plans::package_key(package, self.map_id) } else { None };
        if let Some(k) = &key {
            let mut keys = vec![k.clone()];
            keys.extend(super::plans::variant_keys(k, ""));
            if !tag.is_empty() {
                keys.extend(super::plans::variant_keys(k, &tag));
            }
            for kk in keys {
                if self.place_planned(&kk, &label, &tag)? {
                    return Ok(());
                }
            }
        }
        let before_bin = self.map_bin.as_ref().map(|m| m.current.clone());
        let before_rebuilt = self.map_rebuilt;
        let alone = self.used_pool.is_empty() && self.used_slots.is_empty() && tag.is_empty();
        let (pool0, slots0) = (self.used_pool.clone(), self.used_slots.clone());
        // Önce kostüm kuralları; yerleştiremezlerse (kendi iskeleti, dokuları
        // olan kostüm, özel mod) genel kurallar
        let skin = match read_package(package) {
            Ok(pkg) => match self.place_skin(pkg, package, &label) {
                Ok(p) => Some(p),
                Err(e @ (BuildError::Cancelled | BuildError::GameFilesPatched(_))) => return Err(e),
                Err(e) => {
                    eprintln!("[WADALIGN] {label}: kostüm kurallarıyla yerleşmedi ({e}): mod olarak yerleşiyor");
                    None
                }
            },
            Err(BuildError::Cancelled) => return Err(BuildError::Cancelled),
            Err(_) => None,
        };
        let placed = match skin {
            Some(p) => p,
            None => {
                let (chunks, used_pool, used_slots, map_bin, rebuilt) = match super::mods::place_mod(self, package) {
                    Ok(v) => v,
                    Err(e @ (BuildError::Cancelled | BuildError::GameFilesPatched(_))) => return Err(e),
                    Err(e) => return Err(BuildError::Unsupported(format!("{label}: {e}"))),
                };
                self.map_rebuilt |= rebuilt;
                Placed { chunks, used_pool, used_slots, map_bin }
            }
        };
        let kept_chunks = if key.is_some() { placed.chunks.clone() } else { Vec::new() };
        for (wad, slot, data) in placed.chunks {
            match self.chunks_by_wad.iter_mut().find(|(p, _)| wkey(p) == wkey(&wad)) {
                Some((_, v)) => v.push((slot, data)),
                None => self.chunks_by_wad.push((wad, vec![(slot, data)])),
            }
        }
        self.used_pool = placed.used_pool;
        self.used_slots = placed.used_slots;
        self.map_bin = placed.map_bin;
        self.skins.push(label);
        if let Some(k) = key {
            let edits_bin = self.map_bin.as_ref().map(|m| &m.current) != before_bin.as_ref() || self.map_rebuilt != before_rebuilt;
            let pool: HashSet<u64> = self.used_pool.difference(&pool0).copied().collect();
            let slots: HashSet<(String, u64)> = self.used_slots.difference(&slots0).cloned().collect();
            self.keep_placement(&k, &tag, kept_chunks, pool, slots, alone, edits_bin);
        }
        Ok(())
    }

    /// Bir kostüm paketi, oyun verisi düzenlemeleriyle (varsa): kendi
    /// dosyalarınınkiler yerleşmeden önce, oyunun BIN'lerininkiler sonra.
    fn place_skin(&mut self, mut pkg: Package, path: &Path, label: &str) -> BResult<Placed> {
        use super::mods::{ModFile, ModPlacer, Which};
        let has = super::gamedata::read_declarations(path).map(|m| !m.is_empty()).unwrap_or(false);
        if !has {
            return self.place(&pkg, label);
        }
        let files: Vec<ModFile> = pkg.files.iter().map(|(ph, w, d)| ModFile { wad: w.clone(), ph: *ph, data: Arc::new(d.clone()) }).collect();
        let (pool, slots) = (self.used_pool.clone(), self.used_slots.clone());
        let own = ModPlacer::new(self, pool, slots, label, false).apply_gamedata(path, files.clone(), Which::Own)?;
        for f in own {
            match pkg.files.iter_mut().find(|(ph, _, _)| *ph == f.ph) {
                Some(e) => {
                    e.1 = f.wad;
                    e.2 = f.data.to_vec();
                }
                None => pkg.files.push((f.ph, f.wad, f.data.to_vec())),
            }
        }
        let placed = self.place(&pkg, label)?;
        let own_phs: HashSet<u64> = pkg.files.iter().map(|f| f.0).collect();
        let mut after = ModPlacer::new(self, placed.used_pool.clone(), placed.used_slots.clone(), label, false);
        after.map_bin = placed.map_bin.clone();
        let game_files: Vec<ModFile> = after.apply_gamedata(path, files, Which::Game)?.into_iter().filter(|f| !own_phs.contains(&f.ph)).collect();
        if !game_files.is_empty() {
            let saved = (after.chunks.len(), after.used_pool.clone(), after.used_slots.clone());
            match after.place(game_files) {
                Ok(()) => {}
                Err(e @ (BuildError::Cancelled | BuildError::GameFilesPatched(_))) => return Err(e),
                Err(e) => {
                    // Kostüm onlarsız yerleşir
                    after.chunks.truncate(saved.0);
                    after.used_pool = saved.1;
                    after.used_slots = saved.2;
                    eprintln!("[WADALIGN] {label}: oyunun BIN'lerine oyun verisi düzenlemeleri dışarıda: {e}");
                }
            }
        }
        let mut chunks = placed.chunks;
        chunks.extend(std::mem::take(&mut after.chunks));
        let (used_pool, used_slots, map_bin, rebuilt) = (after.used_pool.clone(), after.used_slots.clone(), after.map_bin.take(), after.map_rebuilt);
        drop(after);
        self.map_rebuilt |= rebuilt;
        Ok(Placed { chunks, used_pool, used_slots, map_bin })
    }

    fn place(&mut self, pkg: &Package, label: &str) -> BResult<Placed> {
        let champion = pkg.champion.clone();
        let mut used_pool = self.used_pool.clone();
        let mut used_slots = self.used_slots.clone();
        let mut map_bin = self.map_bin.as_ref().map(|m| MapBin { wad: m.wad.clone(), slot: m.slot, game: m.game.clone(), current: m.current.clone() });
        let mut chunks: Vec<(PathBuf, Entry, Arc<Vec<u8>>)> = Vec::new();
        let cancelled = self.cancelled.clone();
        let check = move || -> BResult<()> {
            match &cancelled {
                Some(c) if c() => Err(BuildError::Cancelled),
                _ => Ok(()),
            }
        };

        let champ_wad = self.champions_dir.join(format!("{champion}.wad.client"));
        if !champ_wad.exists() {
            return Err(BuildError::Unsupported(format!("the game has no {champion}.wad.client")));
        }
        let (champ_ents, _) = self.slots(&champ_wad)?;
        // Oyunun dili: şampiyonun tek dil WAD'ınınki
        let lc = champion.to_lowercase();
        let locales: Vec<String> = std::fs::read_dir(&self.champions_dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| {
                        let l = n.to_lowercase();
                        l.starts_with(&format!("{lc}.")) && l.ends_with(".wad.client") && l != format!("{lc}.wad.client")
                    })
                    .map(|n| n[champion.len() + 1..n.len() - ".wad.client".len()].to_string())
                    .collect()
            })
            .unwrap_or_default();
        let locale = (locales.len() == 1).then(|| locales[0].clone());

        let skin0_path = format!("data/characters/{lc}/skins/skin0.bin");
        let anim0_path = format!("data/characters/{lc}/animations/skin0.bin");
        let skin0_ph = path_hash(&skin0_path);
        let anim0_ph = path_hash(&anim0_path);
        let mut replacements: HashMap<String, String> = HashMap::new();

        // Bir özel kostümün şampiyon WAD'ındaki kendi dokuları, modelleri,
        // iskeletleri, animasyonları: bu kurallar yerleştirmez, genel mod
        // kuralları barındırıp BIN'leri onlara yönlendirir. İndirilen kostüm
        // paketlerinin hiçbirinde yok; arayüz BIN'leri ve ses paketleri ise bu
        // kuralların bilerek dışarıda bıraktığı dosyalar (genel kurallarla
        // yerleşince Viego, Jinx, Mordekaiser, Kai'Sa, Ahri, Morgana ve
        // kromalarının 19 paketi oyunda bozuluyordu)
        let foreign = pkg
            .files
            .iter()
            .filter(|(_ph, wname, dec)| {
                wname.to_lowercase().starts_with(&format!("{lc}.")) && CUSTOM_SKIN_ASSETS.iter().any(|m| dec.starts_with(m))
            })
            .count();
        if foreign > 0 {
            return Err(BuildError::Unsupported(format!(
                "{foreign} of its files are not a skin's (its own textures, meshes or effects)"
            )));
        }

        let skin0_raw = pkg
            .files
            .iter()
            .find(|(ph, _, _)| *ph == skin0_ph)
            .map(|(_, _, d)| d.clone())
            .ok_or_else(|| BuildError::Unsupported("no skin0.bin".into()))?;
        let mut hash_to_path: HashMap<u64, String> = HashMap::new();
        hash_to_path.insert(anim0_ph, format!("DATA/Characters/{champion}/Animations/Skin0.bin"));
        for m in find_paths(&skin0_raw, 8, 180, &["bin", "skn", "skl", "bnk", "wpk", "tex", "dds"]) {
            let s = from_latin1(&m);
            hash_to_path.insert(path_hash(&s), s.clone());
            let low = s.to_lowercase();
            if low.contains("/vo/en_us/") {
                for loc in VO_LOCALES {
                    let ls = low.replace("/vo/en_us/", &format!("/vo/{}/", loc.to_lowercase()));
                    hash_to_path.insert(path_hash(&ls), s.clone());
                }
            }
        }

        let pool = self.pool.clone();
        let alloc_global = |used_pool: &mut HashSet<u64>, min_usz: usize, min_csz: usize| -> BResult<(String, u64, Entry)> {
            let mut cands: Vec<&(String, u64, Entry)> = pool
                .iter()
                .filter(|(_, ph, e)| !used_pool.contains(ph) && e.usz >= min_usz && prefix_budget(e.csz) >= min_csz)
                .collect();
            if cands.is_empty() {
                return Err(BuildError::Other(format!(
                    "no unused Global.wad.client slot fits usz>={min_usz}, csz>={min_csz}"
                )));
            }
            cands.sort_by(|a, b| (a.2.usz, a.2.csz, &a.0).cmp(&(b.2.usz, b.2.csz, &b.0)));
            let (p, ph, e) = cands[0].clone();
            used_pool.insert(ph);
            Ok((p, ph, e))
        };
        let global_wad = self.global_wad.clone();

        let mut banks: Vec<(String, u64, Vec<u8>, Option<String>)> = Vec::new();
        let mut shared_banks: Vec<(String, u64, Vec<u8>)> = Vec::new();
        let mut own_bins: Vec<(u64, Vec<u8>)> = Vec::new();
        for (ph, wname, dec) in &pkg.files {
            if *ph == skin0_ph {
                continue;
            }
            let magic = dec.get(..4).unwrap_or(dec);
            let orig_path = hash_to_path.get(ph).cloned();
            if !wname.to_lowercase().starts_with(&format!("{lc}.")) {
                if magic == b"BKHD" {
                    shared_banks.push((wname.clone(), *ph, dec.clone()));
                }
                continue;
            }
            if magic == SKN_MAGIC {
                let slot = *champ_ents.get(ph).ok_or_else(|| {
                    BuildError::Unsupported(format!("mesh {} has no slot in {champion}.wad.client", orig_path.clone().unwrap_or_else(|| format!("{ph:#x}"))))
                })?;
                take(&mut used_slots, &champ_wad, *ph)?;
                let trimmed = trim_skn_to_fit(dec, slot.usz)?;
                let data = aligned(&trimmed, &slot, &format!("{champion}|skn|{ph}"), 19, &check)?;
                chunks.push((champ_wad.clone(), slot, data));
            } else if magic == b"PROP" && orig_path.is_none() && *ph != anim0_ph && champ_ents.contains_key(ph) {
                own_bins.push((*ph, dec.clone()));
            } else if magic == b"PROP" {
                let est = make_frame(dec, 3)?.len() + 64;
                let (gpath, gph, gslot) = alloc_global(&mut used_pool, dec.len() + 21, est)?;
                let padded = pad_prop_exact(dec, gslot.usz, 100)?;
                let data = aligned(&padded, &gslot, &format!("Global|prop|{gph}"), 3, &check)?;
                chunks.push((global_wad.clone(), gslot, data));
                if let Some(op) = &orig_path {
                    replacements.insert(op.clone(), gpath.clone());
                    replacements.insert(format!("DATA/Characters/{lc}/Animations/Skin0.bin"), gpath.clone());
                }
            } else if magic == b"BKHD" {
                banks.push((wname.clone(), *ph, dec.clone(), orig_path));
            }
        }

        // Kostümün olay bankları, büyükten küçüğe
        let mut moved_out: HashSet<String> = HashSet::new();
        let referenced = skin0_raw.to_ascii_lowercase();
        let mut champ_events: Vec<String> = Vec::new();
        for s in std::iter::once("Base".to_string()).chain((1..100).map(|n| format!("Skin{n}"))) {
            for kind in ["SFX", "MUS"] {
                champ_events.push(format!("ASSETS/Sounds/Wwise2016/SFX/Characters/{champion}/Skins/{s}/{champion}_{s}_{kind}_events.bnk"));
            }
        }
        banks.sort_by(|a, b| b.2.len().cmp(&a.2.len()));
        for (wname, ph, dec, orig_path) in &banks {
            let Some(orig_path) = orig_path else {
                return Err(BuildError::Unsupported(format!("bank {ph:#018x}: skin0.bin does not name it")));
            };
            // Adaylar: kendi slotu, şampiyonun başka _events slotları, haritanınkiler
            let own: Vec<(Vec<PathBuf>, String)> = if wname.to_lowercase() == file_name(&champ_wad).to_lowercase() {
                vec![(vec![champ_wad.clone()], orig_path.clone())]
            } else {
                vec![]
            };
            let lent: Vec<(Vec<PathBuf>, String)> = champ_events
                .iter()
                .filter(|p| {
                    p.to_lowercase() != orig_path.to_lowercase()
                        && (!contains(&referenced, &latin1(&p.to_lowercase())) || moved_out.contains(&p.to_lowercase()))
                })
                .map(|p| (vec![champ_wad.clone()], p.clone()))
                .collect();
            let on_map: Vec<(Vec<PathBuf>, String)> = map_bank_donor_groups(self.map_id)
                .into_iter()
                .filter_map(|(p, rels)| {
                    let wads: Vec<PathBuf> = rels.into_iter().map(|rel| self.final_dir.join(rel)).filter(|w| w.exists()).collect();
                    (!wads.is_empty()).then_some((wads, p.to_string()))
                })
                .collect();
            let mut candidates: Vec<(String, u64, Vec<(PathBuf, Entry)>)> = Vec::new();
            for tier in [own, lent, on_map] {
                let mut rows = Vec::new();
                for (wads, p) in tier {
                    let sph = path_hash(&p);
                    let mut targets = Vec::with_capacity(wads.len());
                    for wad_path in wads {
                        if let Some(e) = self.free_slot(&wad_path, sph, dec.len(), &used_slots)? {
                            targets.push((wad_path, e));
                        } else {
                            targets.clear();
                            break;
                        }
                    }
                    if !targets.is_empty() {
                        let max_usz = targets.iter().map(|(_, e)| e.usz).max().unwrap_or(0);
                        rows.push((max_usz, p, sph, targets));
                    }
                }
                rows.sort_by_key(|r| r.0);
                candidates.extend(rows.into_iter().map(|r| (r.1, r.2, r.3)));
            }
            let mut hosted = None;
            for (target, sph, targets) in candidates {
                let mut built: Vec<(PathBuf, Entry, Arc<Vec<u8>>)> = Vec::with_capacity(targets.len());
                let mut ok = true;
                for (wad_path, slot) in targets {
                    if let Some((_, _, prev)) = built.iter().find(|(_, s, _)| (s.csz, s.usz, s.ck, s.kind) == (slot.csz, slot.usz, slot.ck, slot.kind)) {
                        built.push((wad_path, slot, prev.clone()));
                        continue;
                    }
                    match aligned_bnk(dec, &slot, &target, &format!("{}|bnk|{sph}", file_name(&wad_path)), &check) {
                        Ok(data) => built.push((wad_path, slot, data)),
                        Err(BuildError::Cancelled) => return Err(BuildError::Cancelled),
                        Err(_) => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && !built.is_empty() {
                    hosted = Some((target, sph, built));
                    break;
                }
            }
            let Some((target, sph, built)) = hosted else {
                eprintln!("[WADALIGN] {label}: {orig_path} bankı sığmadı, oyunun kendi sesi çalar");
                continue;
            };
            for (wad_path, slot, data) in built {
                used_slots.insert((wkey(&wad_path), sph));
                chunks.push((wad_path, slot, data));
            }
            if target.to_lowercase() != orig_path.to_lowercase() {
                replacements.insert(orig_path.clone(), target);
                moved_out.insert(orig_path.to_lowercase());
            }
        }

        // Paketin ortak bankları (Common.wad.client'ınki)
        if !shared_banks.is_empty() && self.map_id.is_none() {
            eprintln!("[WADALIGN] {label}: harita bilinmediği için ortak bankları atlandı");
            shared_banks.clear();
        }
        if let (false, Some(map_id)) = (shared_banks.is_empty(), self.map_id) {
            let map_wad = self.final_dir.join("Maps").join("Shipping").join(format!("Map{map_id}.wad.client"));
            let map_bin_name = format!("data/maps/shipping/map{map_id}/map{map_id}.bin");
            if map_bin.is_none() {
                let (ents, _) = self.slots(&map_wad)?;
                let slot = *ents.get(&path_hash(&map_bin_name)).ok_or_else(|| BuildError::Other("map BIN not found".into()))?;
                let game = decompress(&read_at(&map_wad, slot.off, slot.csz)?)?;
                map_bin = Some(MapBin { wad: map_wad.clone(), slot, game: game.clone(), current: game });
            }
            let mb = map_bin.as_mut().unwrap();
            let current = mb.current.clone();
            let low_bin = current.to_ascii_lowercase();
            let bin_paths: HashMap<u64, Vec<u8>> = find_paths(&mb.game, 8, 200, &["bnk"])
                .into_iter()
                .map(|m| (path_hash(&from_latin1(&m)), m))
                .collect();
            let as_written = |path: &str| -> Vec<u8> {
                let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
                let needle = [folder.to_lowercase().as_bytes(), b"/"].concat();
                match low_bin.windows(needle.len()).position(|w| w == &needle[..]) {
                    Some(at) => [&current[at..at + folder.len() + 1], name.as_bytes()].concat(),
                    None => [folder.as_bytes(), b"/", name.as_bytes()].concat(),
                }
            };
            let mut new_bin = current.clone();
            for (wname, ph, dec) in &shared_banks {
                let Some(orig) = bin_paths.get(ph).cloned() else {
                    return Err(BuildError::Unsupported(format!("{wname} bank {ph:#018x}: {map_bin_name} does not name it")));
                };
                let mut hosted = None;
                for folder in [self.final_dir.join("Maps").join("Shipping"), self.final_dir.clone(), self.champions_dir.clone()] {
                    let own_wad = folder.join(wname);
                    if let Some(own) = self.free_slot(&own_wad, *ph, dec.len(), &used_slots)? {
                        match aligned_bnk(dec, &own, &from_latin1(&orig), &format!("{wname}|bnk|{ph}"), &check) {
                            Ok(data) => hosted = Some((own_wad, *ph, own, orig.clone(), data)),
                            Err(BuildError::Cancelled) => return Err(BuildError::Cancelled),
                            Err(_) => {}
                        }
                        break;
                    }
                }
                if hosted.is_none() {
                    for (rel, p) in shared_bank_donors(self.map_id) {
                        let rel = if rel.contains("{locale}") {
                            match &locale {
                                Some(l) => rel.replace("{locale}", l),
                                None => continue,
                            }
                        } else {
                            rel.to_string()
                        };
                        let target = as_written(p);
                        let wad_path = self.final_dir.join(&rel);
                        let sph = path_hash(p);
                        if target.len() != orig.len() {
                            continue;
                        }
                        let Some(slot) = self.free_slot(&wad_path, sph, dec.len(), &used_slots)? else { continue };
                        match aligned_bnk(dec, &slot, p, &format!("{}|bnk|{sph}", file_name(&wad_path)), &check) {
                            Ok(data) => {
                                hosted = Some((wad_path, sph, slot, target, data));
                                break;
                            }
                            Err(BuildError::Cancelled) => return Err(BuildError::Cancelled),
                            Err(_) => continue,
                        }
                    }
                }
                let Some((wad_path, sph, slot, target, data)) = hosted else {
                    eprintln!("[WADALIGN] {label}: ortak bank {} sığmadı, oyunun kendi sesi çalar", from_latin1(&orig));
                    continue;
                };
                used_slots.insert((wkey(&wad_path), sph));
                chunks.push((wad_path, slot, data));
                if target != orig {
                    new_bin = replace_all(&new_bin, &orig, &target);
                }
            }
            mb.current = new_bin;
        }

        // skin0.bin'i yeniden yaz ve Global'e koy: tek parça sığmazsa en az parçaya böl
        let rewritten = replace_prop_string_values(&skin0_raw, &replacements)?;
        let mut hosts = None;
        for n_parts in 1..5 {
            let parts = match split_prop(&rewritten, n_parts) {
                Ok(p) => p,
                Err(_) => continue,
            };
            let taken = used_pool.clone();
            let mut got = Vec::new();
            let mut ok = true;
            for part in parts {
                let est = make_frame(&part, 3)?.len() + 64;
                match alloc_global(&mut used_pool, part.len() + 21, est) {
                    Ok(slot) => got.push((part, slot)),
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                hosts = Some(got);
                break;
            }
            used_pool = taken;
        }
        let hosts = hosts.ok_or_else(|| {
            BuildError::Unsupported(format!("{skin0_path} ({} B) does not fit Global's slots, even in 4 parts", rewritten.len()))
        })?;
        let mut links = Vec::new();
        for (part, (gpath, gph, gslot)) in hosts {
            let padded = pad_prop_exact(&part, gslot.usz, 100)?;
            let data = aligned(&padded, &gslot, &format!("Global|skin0|{gph}"), 3, &check)?;
            chunks.push((global_wad.clone(), gslot, data));
            links.push(gpath);
        }

        // Şampiyon WAD'ının skin0.bin'ine Global parçalarını sırayla bağlayan taslak
        let s0_slot = *champ_ents.get(&skin0_ph).ok_or_else(|| BuildError::Unsupported("no skin0 slot".into()))?;
        take(&mut used_slots, &champ_wad, skin0_ph)?;
        let stub = pad_prop_exact(&link_stub(&links), s0_slot.usz, 100)?;
        let data = aligned(&stub, &s0_slot, &format!("{champion}|stub|{skin0_ph}"), 3, &check)?;
        chunks.push((champ_wad.clone(), s0_slot, data));

        // Başka karakterlerin BIN'leri, kendi yollarında
        for (ph, dec) in own_bins {
            let before = (used_pool.clone(), used_slots.clone(), chunks.len());
            let slot = champ_ents[&ph];
            let r = place_own_bin(ph, &dec, &champion, &champ_wad, slot, &global_wad, &mut used_slots, &mut used_pool, &mut chunks, &alloc_global, &check);
            match r {
                Ok(()) => {}
                Err(BuildError::Cancelled) => return Err(BuildError::Cancelled),
                Err(e) => {
                    used_pool = before.0;
                    used_slots = before.1;
                    chunks.truncate(before.2);
                    eprintln!("[WADALIGN] {label}: başka karakterin BIN'i {ph:#018x} atlandı: {e}");
                }
            }
        }
        eprintln!(
            "[WADALIGN] {label} ({champion}) yerleşti: skin0.bin {} Global slotunda, toplam {} slot",
            links.len(),
            chunks.len()
        );
        Ok(Placed { chunks, used_pool, used_slots, map_bin })
    }

    /// `path` WAD'ının `ph` zstd slotu, boşsa ve `size` bayt alıyorsa.
    fn free_slot(&mut self, path: &Path, ph: u64, size: usize, used: &HashSet<(String, u64)>) -> BResult<Option<Entry>> {
        if !path.exists() {
            return Ok(None);
        }
        let (ents, shared) = self.slots(path)?;
        Ok(ents.get(&ph).copied().filter(|e| {
            e.kind == 3 && e.dup == 0 && !shared.contains(&e.off) && !used.contains(&(wkey(path), ph)) && e.usz >= size
        }))
    }

    /// Yerleşen her şeyin yaması, oyunun WAD'larına karşı denetlenmiş.
    pub fn patch(&mut self) -> BResult<Patch> {
        let mut by_wad = self.chunks_by_wad.clone();
        if self.map_rebuilt && self.map_bin.as_ref().is_some_and(|m| m.current != m.game) {
            // Genel kuralların yeniden kurduğu harita BIN'i: bir modun BIN'i gibi barındırılır
            if let Some(chunks) = self.place_map_bin()? {
                for (wad, slot, data) in chunks {
                    match by_wad.iter_mut().find(|(p, _)| wkey(p) == wkey(&wad)) {
                        Some((_, v)) => v.push((slot, data)),
                        None => by_wad.push((wad, vec![(slot, data)])),
                    }
                }
            } else {
                eprintln!("[WADALIGN] Harita BIN'inin düzenlemeleri atlandı: hiçbir slot tutmuyor");
            }
        } else if let Some(mb) = &self.map_bin {
            if mb.current != mb.game {
                let check = || self.check();
                match aligned(&mb.current, &mb.slot, &format!("Map{}|bin", self.map_id.unwrap_or(0)), 19, &check) {
                    Ok(data) => match by_wad.iter_mut().find(|(p, _)| wkey(p) == wkey(&mb.wad)) {
                        Some((_, v)) => v.push((mb.slot, data)),
                        None => by_wad.push((mb.wad.clone(), vec![(mb.slot, data)])),
                    },
                    Err(BuildError::Cancelled) => return Err(BuildError::Cancelled),
                    Err(e) => eprintln!("[WADALIGN] Harita BIN'inin bank yolları atlandı: {e}"),
                }
            }
        }
        let champions = format!("{}/", wkey(&self.champions_dir));
        let global = wkey(&self.global_wad);
        by_wad.sort_by_key(|(p, _)| {
            let k = wkey(p);
            (if k == global { 0 } else if k.starts_with(&champions) { 2 } else { 1 }, k)
        });
        let mut wads = Vec::new();
        for (src, mut rows) in by_wad {
            self.check()?;
            let (head, toc) = read_head_and_toc(&src)?;
            let size = std::fs::metadata(&src).map_err(|e| e.to_string())?.len();
            let toc_sha256 = sha256_hex(&[head, toc].concat());
            rows.sort_by_key(|(s, _)| s.off);
            for w in rows.windows(2) {
                if w[0].0.off + w[0].0.csz as u64 > w[1].0.off {
                    return Err(BuildError::Other(format!("{}: two chunks overlap at {}", src.display(), w[1].0.off)));
                }
            }
            let mut f = std::fs::File::open(&src).map_err(|e| e.to_string())?;
            let mut slots = Vec::new();
            for (slot, data) in rows {
                use std::io::{Seek, SeekFrom};
                f.seek(SeekFrom::Start(slot.off)).map_err(|e| e.to_string())?;
                let mut orig = vec![0u8; slot.csz];
                f.read_exact(&mut orig).map_err(|e| e.to_string())?;
                if data.len() != slot.csz || xx3(&data) != slot.ck {
                    return Err(BuildError::Other(format!("{}: chunk at {} does not match its slot", src.display(), slot.off)));
                }
                if xx3(&orig) != slot.ck {
                    return Err(BuildError::Other(format!("{}: the slot at {} does not hold the game's data", file_name(&src), slot.off)));
                }
                if orig == *data || holds_patch(&orig) {
                    return Err(BuildError::GameFilesPatched(format!("{} still holds a patch (slot at {})", file_name(&src), slot.off)));
                }
                slots.push(SlotPatch {
                    off: slot.off,
                    csz: slot.csz,
                    orig_digest: content_digest(&orig),
                    new_digest: content_digest(&data),
                    data,
                    orig: Some(orig),
                });
            }
            wads.push(WadPatch { game: src, size, toc_sha256, slots });
        }
        Ok(Patch { wads, skins: self.skins.clone(), final_dir: self.final_dir.clone() })
    }
}

pub(super) struct Placed {
    chunks: Vec<(PathBuf, Entry, Arc<Vec<u8>>)>,
    used_pool: HashSet<u64>,
    used_slots: HashSet<(String, u64)>,
    map_bin: Option<MapBin>,
}

fn take(used: &mut HashSet<(String, u64)>, path: &Path, ph: u64) -> BResult<()> {
    if !used.insert((wkey(path), ph)) {
        return Err(BuildError::Other(format!(
            "another skin in this game already uses {}'s slot {ph:#018x}",
            file_name(path)
        )));
    }
    Ok(())
}

fn replace_all(hay: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

/// Başka bir karakterin BIN'i kendi yolunda: sığarsa kendi slotunda, yoksa
/// kendi slotunun bağladığı Global slotlarında.
#[allow(clippy::too_many_arguments)]
fn place_own_bin(
    ph: u64,
    dec: &[u8],
    champion: &str,
    champ_wad: &Path,
    slot: Entry,
    global_wad: &Path,
    used_slots: &mut HashSet<(String, u64)>,
    used_pool: &mut HashSet<u64>,
    chunks: &mut Vec<(PathBuf, Entry, Arc<Vec<u8>>)>,
    alloc_global: &dyn Fn(&mut HashSet<u64>, usize, usize) -> BResult<(String, u64, Entry)>,
    check: &dyn Fn() -> BResult<()>,
) -> BResult<()> {
    take(used_slots, champ_wad, ph)?;
    let own = pad_prop_exact(dec, slot.usz, 100)
        .map_err(BuildError::Other)
        .and_then(|padded| aligned(&padded, &slot, &format!("{champion}|bin|{ph}"), 3, check));
    match own {
        Ok(data) => {
            chunks.push((champ_wad.to_path_buf(), slot, data));
            return Ok(());
        }
        Err(BuildError::Cancelled) => return Err(BuildError::Cancelled),
        Err(_) => {}
    }
    let count = PropBin::parse(dec)?.object_count();
    let mut hosts = None;
    for n_parts in 1..=count.min(4) {
        let parts = split_prop(dec, n_parts)?;
        let taken = used_pool.clone();
        let mut got = Vec::new();
        let mut ok = true;
        for part in parts {
            let est = make_frame(&part, 3)?.len() + 64;
            match alloc_global(used_pool, part.len() + 21, est) {
                Ok(s) => got.push((part, s)),
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            hosts = Some(got);
            break;
        }
        *used_pool = taken;
    }
    let hosts = hosts.ok_or_else(|| BuildError::Other(format!("{} B fit neither its slot nor Global's", dec.len())))?;
    let mut links = Vec::new();
    for (part, (gpath, gph, gslot)) in hosts {
        let data = aligned(&pad_prop_exact(&part, gslot.usz, 100)?, &gslot, &format!("Global|bin|{gph}"), 3, check)?;
        chunks.push((global_wad.to_path_buf(), gslot, data));
        links.push(gpath);
    }
    let data = aligned(&pad_prop_exact(&link_stub(&links), slot.usz, 100)?, &slot, &format!("{champion}|stub|{ph}"), 3, check)?;
    chunks.push((champ_wad.to_path_buf(), slot, data));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_paths_like_python() {
        let raw = b"\x10\x00DATA/Characters/Annie/Skins/Skin0.bin\x00\x05ASSETS/x.tex.bin.dds junk/ab.cd/ef.bnk";
        let found: Vec<String> = find_paths(raw, 8, 180, &["bin", "dds", "bnk"]).iter().map(|m| from_latin1(m)).collect();
        assert_eq!(found, vec!["DATA/Characters/Annie/Skins/Skin0.bin", "ASSETS/x.tex.bin.dds", "junk/ab.cd/ef.bnk"]);
    }

    #[test]
    fn map_bank_donor_groups_cover_explicit_and_shared_maps() {
        let m11 = map_bank_donor_groups(Some(11));
        assert_eq!(m11.len(), 3);
        assert!(m11.iter().all(|(_, wads)| wads == &vec!["Maps/Shipping/Map11.wad.client"]));

        let m12 = map_bank_donor_groups(Some(12));
        assert_eq!(m12.len(), 5);
        assert!(m12.iter().all(|(_, wads)| wads == &vec!["Maps/Shipping/Map12.wad.client"]));

        assert!(map_bank_donor_groups(Some(30)).is_empty());

        let shared = map_bank_donor_groups(None);
        let paths: Vec<&str> = shared.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            paths,
            vec![
                "assets/sounds/wwise2016/sfx/shared/items_sightward_skin09_events.bnk",
                "assets/sounds/wwise2016/sfx/shared/env_map11_bloom2025_events.bnk",
            ]
        );
        for (_, wads) in &shared {
            assert_eq!(wads, &vec!["Maps/Shipping/Map11.wad.client", "Maps/Shipping/Map12.wad.client"]);
        }
    }

    #[test]
    fn place_skin_twin_writes_events_bank_across_shared_maps_when_map_id_none() {
        use super::super::bintree::{encode_object, BinObject, Data, Field, Value, STRING};
        use super::super::wad::make_frame;

        let write_wad = |path: &Path, files: &[(u64, Vec<u8>, u8, usize)]| {
            let mut head = vec![0u8; 272];
            head[..3].copy_from_slice(b"RW\x03");
            head[268..].copy_from_slice(&(files.len() as u32).to_le_bytes());
            let (mut toc, mut body) = (Vec::new(), Vec::new());
            let mut off = head.len() + 32 * files.len();
            for (ph, data, kind, usz) in files {
                toc.extend(ph.to_le_bytes());
                toc.extend((off as u32).to_le_bytes());
                toc.extend((data.len() as u32).to_le_bytes());
                toc.extend((*usz as u32).to_le_bytes());
                toc.extend([*kind, 0, 0, 0]);
                toc.extend(xx3(data).to_le_bytes());
                body.extend_from_slice(data);
                off += data.len();
            }
            std::fs::write(path, [head, toc, body].concat()).unwrap();
        };
        let bnk = |id: u32, payload_len: usize, fill: u8| {
            let mut out = Vec::with_capacity(40 + payload_len);
            out.extend_from_slice(b"BKHD");
            out.extend_from_slice(&24u32.to_le_bytes());
            out.extend_from_slice(&145u32.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
            out.extend_from_slice(&[0u8; 16]);
            out.extend_from_slice(b"DATA");
            out.extend_from_slice(&(payload_len as u32).to_le_bytes());
            out.resize(out.len() + payload_len, fill);
            out
        };

        let dir = std::env::temp_dir().join(format!("wadalign-skin-shared-events-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let champs = dir.join("Champions");
        let shipping = dir.join("Maps").join("Shipping");
        std::fs::create_dir_all(&champs).unwrap();
        std::fs::create_dir_all(&shipping).unwrap();

        let g_dummy: Vec<u8> = (0u32..32_768).map(|i| ((i.wrapping_mul(2654435761)) >> 24) as u8).collect();
        let g_z = make_frame(&g_dummy, 1).unwrap();
        write_wad(&dir.join("Global.wad.client"), &[(path_hash(GLOBAL_BORROW_SLOTS[0]), g_z, 3, g_dummy.len())]);

        let orig_ev = "ASSETS/Sounds/Wwise2016/SFX/Characters/Annie/Skins/Base/Annie_Base_SFX_events.bnk";
        let donor_ev = "assets/sounds/wwise2016/sfx/shared/env_map11_bloom2025_events.bnk";
        let skin0_ph = path_hash("data/characters/annie/skins/skin0.bin");
        let mut fields = vec![Field { name: 1, value: Value { kind: STRING, data: Data::Raw(orig_ev.as_bytes().to_vec()) } }];
        for i in 0u32..80 {
            let s = format!("assets/characters/annie/pad_{i:03}_{:08x}.tex", i.wrapping_mul(2654435761));
            fields.push(Field { name: i + 2, value: Value { kind: STRING, data: Data::Raw(s.into_bytes()) } });
        }
        let obj = BinObject { path_hash: 1, class_hash: 2, fields };
        let skin0_bytes = PropBin { version: 3, dependencies: Vec::new(), classes: vec![2], objects: vec![encode_object(&obj).unwrap()] }.to_bytes();
        let skin0_z = make_frame(&skin0_bytes, -5).unwrap();
        let small_ev = bnk(wwise_hash("Annie_Base_SFX_events"), 100, 0x11);
        let small_ev_z = make_frame(&small_ev, 3).unwrap();
        write_wad(
            &champs.join("Annie.wad.client"),
            &[
                (skin0_ph, skin0_z, 3, skin0_bytes.len()),
                (path_hash(orig_ev), small_ev_z, 3, small_ev.len()),
            ],
        );

        let big_donor: Vec<u8> = (0u32..24_000).map(|i| ((i.wrapping_mul(1664525).wrapping_add(1013904223)) >> 24) as u8).collect();
        let big_donor_z = make_frame(&big_donor, 1).unwrap();
        let m11 = shipping.join("Map11.wad.client");
        let m12 = shipping.join("Map12.wad.client");
        write_wad(&m11, &[(path_hash(donor_ev), big_donor_z.clone(), 3, big_donor.len())]);
        write_wad(&m12, &[(path_hash(donor_ev), big_donor_z, 3, big_donor.len())]);

        let mod_ev = bnk(wwise_hash("Annie_Base_SFX_events"), 4_000, 0x55);
        let pkg = Package {
            champion: "Annie".into(),
            files: vec![
                (skin0_ph, "Annie.wad.client".into(), skin0_bytes),
                (path_hash(orig_ev), "Annie.wad.client".into(), mod_ev),
            ],
        };

        let mut b = PatchBuilder::new(&dir, None, None).unwrap();
        let placed = b.place(&pkg, "annie-skin").unwrap();
        let wads: HashSet<String> = placed.chunks.iter().map(|(w, _, _)| wkey(w)).collect();
        assert!(wads.contains(&wkey(&m11)), "place_skin must write Map11 donor");
        assert!(wads.contains(&wkey(&m12)), "place_skin must write Map12 donor");
        assert!(placed.used_slots.contains(&(wkey(&m11), path_hash(donor_ev))));
        assert!(placed.used_slots.contains(&(wkey(&m12), path_hash(donor_ev))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
