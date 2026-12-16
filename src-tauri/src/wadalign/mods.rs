//! Kostüm kurallarının yerleştiremediği paketler için genel kurallar.
//!
//! Kütüphane kostümlerinin çoğu kendi iskeletini (.skl), dokularını ya da
//! modellerini taşır. Her dosya, hiçbir arşivin içindekiler tablosu değişmeden
//! sığdığı yere gider:
//!
//! 1. kendi slotuna (slotun boyutuna dolgulanarak: BIN dolgu nesneleriyle, Wwise
//!    bankı başlığının içinde, diğerleri sonuna sıfırlarla);
//! 2. sığmayan BIN kendi yolunda kalır: nesnelerinin bir kısmı ödünç slotlara
//!    gider, kendi slotu ötekileri tutar ve onlara bağlanır;
//! 3. sığmayan diğer dosyalar bir kez, onu tutan bir slota gider; onu adlandıran
//!    BIN'ler (paketin ve oyunun) oraya çevrilir. Hiçbir şeyin adlandırmadığı
//!    dosya dışarıda kalır: onu kimse yükleyemez.
//!
//! Ödünç slotlar: Global.wad.client'ın TFT ve Küçük Efsane dosyaları
//! (host_slots.json), istemcinin dilinin hiç yüklemediği yazı tipleri ve
//! paketin değiştirdiği kostümlerin artık kullanmadığı slotlar.
//!
//! Taşınmayan: GameData düzenlemeleri (paket eski yola döner) ve
//! yerleşim önbelleği.

use super::bintree::{decode_object, encode_object, fnv1a, rewrite_paths, Data, Value, FILE, LIST, LIST2, MAP, STRING};
use super::build::{aligned_bnk, layer_order, map_bank_donor_groups, wkey, zip_read, BResult, BuildError, Check, MapBin, PatchBuilder};
use super::propbin::{from_latin1, pad_bnk_exact, pad_prop_exact, retarget_play_actions, split_prop, wwise_hash, PropBin};
use super::textures::{bgra_tex_as_dxt5, smaller_textures, tex_as_dds, tex_info, TEX_BGRA8, TEX_DXT5, TEX_HEADER};
use super::wad::{
    cached_toc, decompress, file_name, holds_patch, make_frame_hint, path_hash, prefix_budget, read_at, toc_id, wad_toc_data, xx3, Entry, Toc,
    SKIP_MAGIC,
};
use super::xxh3::{choose_construction, solve_at_block, solve_suffix};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const HOST_SLOTS_JSON: &str = include_str!("host_slots.json");
/// Bu boyuttan büyük BIN'lerde adlandırdığı yollar aranmaz.
const MAX_SCANNED_BIN: usize = 16 * 1024 * 1024;
/// Bu boyuttan büyük dosya kendi slotu için yalnız hızlı seviyeleri dener.
const FAST_ONLY_ABOVE: usize = 256 * 1024;
/// Okuyucusu ardından geleni okuyabilen dosyalar: sıkıştırılmamış slota girmez.
const RAW_UNSAFE: [&[u8]; 5] = [b"PROP", b"PTCH", b"BKHD", b"TEX\0", b"DDS "];
/// Sıkıştırılmamış slotun dosyadan sonra ayırdığı yer.
const RAW_ROOM: usize = 2048;
const BANK_KINDS: [&str; 2] = ["_events.bnk", "_audio.bnk"];
const FONTS_BIN: &str = "ux/fonts";
const FONT_WADS: [&str; 2] = ["UI.wad.client", "Bootstrap.windows.wad.client"];

/// (yol, yol özeti, slot, WAD)
pub type Row = (String, u64, Entry, PathBuf);
type Twins = HashMap<(String, u64), Vec<(PathBuf, Entry)>>;

/// Bir paketin hangi oyun verisi düzenlemeleri uygulanır (ModPlacer::apply_gamedata).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Which {
    All,
    /// paketin kendi dosyalarınınkiler
    Own,
    /// taşımadığı oyun BIN'lerininkiler
    Game,
}

#[derive(Clone)]
pub struct ModFile {
    pub wad: String,
    pub ph: u64,
    pub data: Arc<Vec<u8>>,
}

fn misfit(e: &BuildError) -> bool {
    matches!(e, BuildError::Other(_) | BuildError::Unsupported(_))
}

fn checker(c: Option<Check>) -> impl Fn() -> BResult<()> + Send + Sync + Clone {
    let c = c.clone();
    move || match &c {
        Some(c) if c() => Err(BuildError::Cancelled),
        _ => Ok(()),
    }
}

fn workers() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).saturating_sub(1).clamp(2, 8)
}

/// *items* üzerinde *f*, paralel; sonuçlar aynı sırada.
fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..workers().min(items.len().max(1)) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= items.len() {
                    break;
                }
                let r = f(&items[i]);
                results.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(r);
            });
        }
    });
    results.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().map(|r| r.unwrap()).collect()
}

fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).into()
}

fn head4(d: &[u8]) -> &[u8] {
    &d[..d.len().min(4)]
}

/// Bir yönlendirmenin gösterdiği özet: yolunki, ya da yalnız özetiyle bilinen
/// bir adın ("#<16 onaltılık>.<uzantı>") yazdığı.
fn target_hash(path: &str) -> u64 {
    if let Some(h) = path.strip_prefix('#') {
        if let Ok(v) = u64::from_str_radix(&h[..16.min(h.len())], 16) {
            return v;
        }
    }
    path_hash(path)
}

fn ext_of_magic(data: &[u8]) -> &'static str {
    match head4(data) {
        b"TEX\0" => "tex",
        b"DDS " => "dds",
        b"r3d2" | b"r3d3" => "anm",
        b"PROP" => "bin",
        b"BKHD" => "bnk",
        b"[Obj" => "sco",
        _ => "bin",
    }
}

fn keep_in_place() -> &'static HashSet<u32> {
    static K: OnceLock<HashSet<u32>> = OnceLock::new();
    K.get_or_init(|| [fnv1a("MapSkin"), fnv1a("GameModeMapData")].into())
}

fn map_bins() -> &'static HashSet<u64> {
    static M: OnceLock<HashSet<u64>> = OnceLock::new();
    M.get_or_init(|| (0..100).map(|n| path_hash(&format!("data/maps/shipping/map{n}/map{n}.bin"))).collect())
}

/// `Ad.xx_YY.wad.client` → (Ad, xx_YY).
fn locale_match(name: &str) -> Option<(String, String)> {
    let low = name.to_lowercase();
    let stem = low.strip_suffix(".wad.client")?;
    if stem.len() < 7 {
        return None;
    }
    let (base, loc) = stem.split_at(stem.len() - 6);
    let lb = loc.as_bytes();
    let ok = lb[0] == b'.' && lb[1].is_ascii_lowercase() && lb[2].is_ascii_lowercase() && lb[3] == b'_' && lb[4].is_ascii_lowercase() && lb[5].is_ascii_lowercase();
    ok.then(|| (name[..base.len()].to_string(), name[base.len() + 1..base.len() + 6].to_string()))
}

/// `MapN.` ile başlayan WAD: yalnız o haritada yüklenir.
fn map_wad_match(name: &str) -> Option<i64> {
    let low = name.to_lowercase();
    let rest = low.strip_prefix("map")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || !rest[digits.len()..].starts_with('.') {
        return None;
    }
    digits.parse().ok()
}

fn in_champions(p: &Path) -> bool {
    p.components().any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("champions"))
}

fn stem_lower(p: &Path) -> String {
    file_name(p).split('.').next().unwrap_or("").to_lowercase()
}

/// Bir zstd parçasının ilk *n* baytı, hepsini açmadan.
pub fn starts_with(chunk: &[u8], n: usize) -> Vec<u8> {
    let Ok(mut dec) = zstd::stream::read::Decoder::with_buffer(chunk) else { return Vec::new() };
    let mut out = vec![0u8; n];
    let mut got = 0;
    while got < n {
        match dec.read(&mut out[got..]) {
            Ok(0) => break,
            Ok(k) => got += k,
            Err(_) => return Vec::new(),
        }
    }
    out.truncate(got);
    out
}

// ------------------------------------------------------------ paketin dosyaları

fn folder_file_hash(inner: &str) -> u64 {
    let last = inner.rsplit('/').next().unwrap_or(inner);
    let stem = if last.contains('.') { inner.rsplit_once('.').map(|(a, _)| a).unwrap_or(inner) } else { inner };
    if !inner.contains('/') && stem.len() == 16 && stem.chars().all(|c| c.is_ascii_hexdigit()) {
        return u64::from_str_radix(stem, 16).unwrap_or_else(|_| path_hash(inner));
    }
    path_hash(inner)
}

/// Bir modun her katmanının dosyaları: önce temel katman (WAD/ ya da kök), sonra
/// katman sırasıyla WAD_<katman>/; sonraki katmanın dosyası aynı yoldakinin
/// yerini alır. WAD bir arşiv ya da o adda açılmış bir klasör.
pub fn read_mod_files(path: &Path, check: &dyn Fn() -> BResult<()>) -> BResult<Vec<ModFile>> {
    let bad = |e: String| BuildError::Unsupported(format!("{}: {e}", file_name(path)));
    let f = std::fs::File::open(path).map_err(|e| bad(e.to_string()))?;
    let mut zf = zip::ZipArchive::new(f).map_err(|e| bad(format!("not a readable package ({e})")))?;
    let rank = layer_order(&mut zf);
    let mut archives: HashMap<String, Vec<(String, Vec<u8>)>> = HashMap::new();
    let mut folders: HashMap<String, Vec<(String, Vec<(u64, Vec<u8>)>)>> = HashMap::new();
    let names: Vec<String> = (0..zf.len()).filter_map(|i| zf.by_index_raw(i).ok().map(|f| f.name().to_string())).collect();
    for raw_name in names {
        check()?;
        let name = raw_name.replace('\\', "/");
        if name.ends_with('/') {
            continue;
        }
        let parts: Vec<&str> = name.split('/').collect();
        let Some(at) = parts.iter().position(|p| p.to_lowercase().ends_with(".wad.client")) else { continue };
        if at > 1 {
            continue;
        }
        let folder = if at == 1 { parts[0].to_lowercase() } else { "wad".into() };
        let layer = if folder == "wad" {
            "base".to_string()
        } else if let Some(l) = folder.strip_prefix("wad_") {
            l.to_string()
        } else {
            continue;
        };
        let data = zip_read(&mut zf, &raw_name).map_err(bad)?;
        if at == parts.len() - 1 {
            archives.entry(layer).or_default().push((parts[at].to_string(), data));
        } else {
            let inner = parts[at + 1..].join("/");
            let wads = folders.entry(layer).or_default();
            let i = match wads.iter().position(|(w, _)| w == parts[at]) {
                Some(i) => i,
                None => {
                    wads.push((parts[at].to_string(), Vec::new()));
                    wads.len() - 1
                }
            };
            let h = folder_file_hash(&inner);
            let entries = &mut wads[i].1;
            match entries.iter().position(|(p, _)| *p == h) {
                Some(j) => entries[j].1 = data,
                None => entries.push((h, data)),
            }
        }
    }
    let mut order: Vec<(String, u64)> = Vec::new();
    let mut files: HashMap<(String, u64), ModFile> = HashMap::new();
    let mut put = |f: ModFile| {
        let k = (f.wad.to_lowercase(), f.ph);
        if !files.contains_key(&k) {
            order.push(k.clone());
        }
        files.insert(k, f);
    };
    let mut layers: Vec<String> = archives.keys().chain(folders.keys()).cloned().collect::<BTreeSet<_>>().into_iter().collect();
    layers.sort_by_key(|n| (rank.get(n).copied().unwrap_or(if n == "base" { 0 } else { rank.len() + 1 }), n.clone()));
    for layer in &layers {
        for (wad_name, raw) in archives.get(layer).into_iter().flatten() {
            let toc = wad_toc_data(raw).map_err(bad)?;
            let mut ents: Vec<(&u64, &Entry)> = toc.iter().collect();
            ents.sort_by_key(|(_, e)| e.idx);
            let mut seen: HashMap<[u8; 32], Arc<Vec<u8>>> = HashMap::new();
            for (ph, e) in ents {
                let chunk = raw.get(e.off as usize..e.off as usize + e.csz).ok_or_else(|| bad("entry out of the archive".into()))?;
                let data = if matches!(e.kind, 3 | 4) {
                    let k = sha256(chunk);
                    match seen.get(&k) {
                        Some(d) => d.clone(),
                        None => {
                            check()?;
                            let d = Arc::new(decompress(chunk).map_err(bad)?);
                            seen.insert(k, d.clone());
                            d
                        }
                    }
                } else {
                    Arc::new(chunk.to_vec())
                };
                put(ModFile { wad: wad_name.clone(), ph: *ph, data });
            }
        }
        for (wad_name, entries) in folders.get(layer).into_iter().flatten() {
            for (ph, data) in entries {
                put(ModFile { wad: wad_name.clone(), ph: *ph, data: Arc::new(data.clone()) });
            }
        }
    }
    Ok(order.into_iter().filter_map(|k| files.remove(&k)).collect())
}

// ------------------------------------------------------------ BIN'lerdeki yollar

fn pathlike(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'/' | b'.' | b'-' | b' ')
}

/// `[A-Za-z0-9_/.\- ]{4,512}\.[A-Za-z0-9]{2,8}` eşleşmeleri (Python finditer gibi).
fn pathlike_matches(raw: &[u8]) -> Vec<(usize, usize)> {
    let n = raw.len();
    let mut run_end = vec![n; n + 1];
    let mut alnum = vec![0usize; n + 1];
    for i in (0..n).rev() {
        run_end[i] = if pathlike(raw[i]) { run_end[i + 1] } else { i };
        alnum[i] = if raw[i].is_ascii_alphanumeric() { alnum[i + 1] + 1 } else { 0 };
    }
    // her konuma kadar, ardında en az iki harf/rakam olan en son nokta
    let mut last_dot: Vec<Option<usize>> = vec![None; n];
    let mut cur = None;
    for j in 0..n {
        if raw[j] == b'.' && alnum[j + 1] >= 2 {
            cur = Some(j);
        }
        last_dot[j] = cur;
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if !pathlike(raw[i]) || run_end[i] < i + 7 {
            i += 1;
            continue;
        }
        let hi = (i + 512).min(run_end[i] - 1);
        match last_dot[hi] {
            Some(j) if j >= i + 4 => {
                let end = j + 1 + alnum[j + 1].min(8);
                out.push((i, end));
                i = end;
            }
            _ => i += 1,
        }
    }
    out
}

/// `[A-Za-z0-9_/.\- ]{1,512}\.[A-Za-z0-9]{2,8}` tam eşleşmesi.
fn pathlike_whole(s: &[u8]) -> bool {
    if !s.iter().all(|&c| pathlike(c)) {
        return false;
    }
    let Some(dot) = s.iter().rposition(|&c| c == b'.') else { return false };
    let ext = &s[dot + 1..];
    (1..=512).contains(&dot) && (2..=8).contains(&ext.len()) && ext.iter().all(|c| c.is_ascii_alphanumeric())
}

static PATH_STRINGS: Mutex<Option<HashMap<(usize, u64), Arc<Vec<(usize, String)>>>>> = Mutex::new(None);

/// Bir PROP BIN'in tuttuğu her yol benzeri dizginin (konum, metin): her biri u16
/// uzunluğundan sonra saklanır; eşleşmeyi metin gibi görünen bayttan ayıran bu.
pub fn path_strings(raw: &[u8]) -> Arc<Vec<(usize, String)>> {
    let key = (raw.len(), xx3(raw));
    if let Some(hit) = PATH_STRINGS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key)) {
        return hit.clone();
    }
    let mut out = Vec::new();
    for (ms, me) in pathlike_matches(raw) {
        for start in ms..(me - 4).min(ms + 64) {
            if start < 2 {
                continue;
            }
            let n = u16::from_le_bytes([raw[start - 2], raw[start - 1]]) as usize;
            if n >= 4 && start + n <= me && pathlike_whole(&raw[start..start + n]) {
                out.push((start, from_latin1(&raw[start..start + n])));
                break;
            }
        }
    }
    let out = Arc::new(out);
    let mut g = PATH_STRINGS.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > 1024 {
        m.clear();
    }
    m.insert(key, out.clone());
    out
}

/// {yol özeti: dizgi}, sırasıyla (aynı özetin son dizgisi, ilk yerinde).
pub fn prop_strings(raw: &[u8]) -> Vec<(u64, String)> {
    let mut at: HashMap<u64, usize> = HashMap::new();
    let mut out: Vec<(u64, String)> = Vec::new();
    for (_, s) in path_strings(raw).iter() {
        let h = path_hash(s);
        match at.get(&h) {
            Some(&i) => out[i].1 = s.clone(),
            None => {
                at.insert(h, out.len());
                out.push((h, s.clone()));
            }
        }
    }
    out
}

fn fixed_size(kind: u8) -> Option<usize> {
    Some(match kind {
        1..=3 | 135 => 1,
        4 | 5 => 2,
        6 | 7 | 10 | 15 | 132 => 4,
        8 | 9 | 11 | 18 => 8,
        12 => 12,
        13 => 16,
        14 => 64,
        _ => return None,
    })
}

/// *raw*'ın (bir BIN) *hashes*'ten biri olan her dosya değerinin (konum, özet):
/// dosya değeri tür baytından (0x12) sonra gelir, tek başına ya da bir dosya
/// listesinin, seçeneğinin ya da sözlüğünün öğesi olarak.
pub fn hash_offsets(raw: &[u8], wanted: &HashSet<u64>) -> Vec<(usize, u64)> {
    let n = raw.len();
    if wanted.is_empty() || n < 9 {
        return Vec::new();
    }
    let u32_at = |o: usize| u32::from_le_bytes(raw[o..o + 4].try_into().unwrap()) as usize;
    let mut pos: Vec<usize> = Vec::new();
    for m in 0..n - 8 {
        if raw[m] != 0x12 {
            continue;
        }
        pos.push(m + 1);
        if m > 0 && raw[m - 1] & 0xFE == 0x80 && m + 9 <= n {
            let count = u32_at(m + 5);
            if count > 0 && m + 9 + 8 * count <= n {
                pos.extend((0..count).map(|k| m + 9 + 8 * k));
            }
        }
        if m > 0 && raw[m - 1] == 0x85 && raw[m + 1] == 1 {
            pos.push(m + 2);
        }
    }
    if n > 12 {
        for m in 0..n - 12 {
            if raw[m] != 0x86 {
                continue;
            }
            let (kk, vk) = (raw[m + 1], raw[m + 2]);
            if kk != 0x12 && vk != 0x12 {
                continue;
            }
            let (Some(ks), Some(vs)) = (fixed_size(kk), fixed_size(vk)) else { continue };
            if m + 11 > n {
                continue;
            }
            let (size, count) = (u32_at(m + 3), u32_at(m + 7));
            if count == 0 || size != 4 + count * (ks + vs) || m + 11 + count * (ks + vs) > n {
                continue;
            }
            let first = m + 11 + if kk == 0x12 { 0 } else { ks };
            pos.extend((0..count).map(|k| first + (ks + vs) * k));
            if kk == 0x12 && vk == 0x12 {
                pos.extend((0..count).map(|k| first + 8 + (ks + vs) * k));
            }
        }
    }
    pos.sort_unstable();
    pos.dedup();
    pos.into_iter()
        .filter(|&p| p + 8 <= n)
        .filter_map(|p| {
            let v = u64::from_le_bytes(raw[p..p + 8].try_into().unwrap());
            wanted.contains(&v).then_some((p, v))
        })
        .collect()
}

static BIN_INDEX: Mutex<Option<HashMap<(String, String), Arc<HashMap<u64, Vec<(u64, String)>>>>>> = Mutex::new(None);

/// {yol özeti: [(BIN yol özeti, onu adlandıran dizgi)]}, bir oyun WAD'ının
/// BIN'leri için; tablosu değişmedikçe saklanır.
fn bin_index(b: &mut PatchBuilder, wad: &Path) -> BResult<Arc<HashMap<u64, Vec<(u64, String)>>>> {
    let key = (wkey(wad), toc_id(wad)?);
    if let Some(hit) = BIN_INDEX.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key)) {
        return Ok(hit.clone());
    }
    let ordered = b.ordered(wad)?;
    let mut index: HashMap<u64, Vec<(u64, String)>> = HashMap::new();
    let mut f = std::fs::File::open(wad).map_err(|e| e.to_string())?;
    for (bin_ph, e) in ordered.iter() {
        if e.kind != 3 || e.usz > MAX_SCANNED_BIN {
            continue;
        }
        let chunk = read_chunk(&mut f, e)?;
        if chunk.len() < 4 || starts_with(&chunk, 4) != b"PROP" {
            continue;
        }
        b.check()?;
        let Ok(data) = decompress(&chunk) else { continue };
        for (h, s) in prop_strings(&data) {
            index.entry(h).or_default().push((*bin_ph, s));
        }
    }
    let index = Arc::new(index);
    BIN_INDEX.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key, index.clone());
    Ok(index)
}

fn read_chunk(f: &mut std::fs::File, e: &Entry) -> BResult<Vec<u8>> {
    f.seek(SeekFrom::Start(e.off)).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; e.csz];
    f.read_exact(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf)
}

// ------------------------------------------------------------ dosyaları slotlara uydurmak

/// *data*, *usz* bayta okuyucusunun görmezden geldiği biçimde getirilmiş.
fn pad_payload(data: &[u8], usz: usize, dummy_index: u32) -> Result<Vec<u8>, String> {
    if data.len() == usz {
        return Ok(data.to_vec());
    }
    match head4(data) {
        b"PROP" => pad_prop_exact(data, usz, dummy_index),
        b"BKHD" => pad_bnk_exact(data, usz),
        _ if data.len() < usz => {
            let mut v = data.to_vec();
            v.resize(usz, 0);
            Ok(v)
        }
        _ => Err(format!("{} B exceed the slot's {usz} B", data.len())),
    }
}

pub fn raw_slot_takes(data: &[u8], usz: usize) -> bool {
    !RAW_UNSAFE.contains(&head4(data)) && data.len() + RAW_ROOM <= usz
}

/// İkisi de yalnız başlığı olan (BKHD), aynı sürüm ve kimlikte Wwise bankı mı.
fn same_empty_bank(mine: &[u8], game: &[u8]) -> bool {
    if head4(mine) != b"BKHD" || head4(game) != b"BKHD" || mine.len() != game.len() || !(16..=64).contains(&mine.len()) {
        return false;
    }
    u32::from_le_bytes(mine[4..8].try_into().unwrap()) as usize == mine.len() - 8 && mine[4..16] == game[4..16]
}

fn bank_kind(name: &str) -> &'static str {
    let low = name.to_lowercase();
    BANK_KINDS.iter().find(|k| low.ends_with(*k)).copied().unwrap_or(".bnk")
}

fn fills_its_slot(f: &ModFile, slot: &Entry) -> bool {
    head4(&f.data) == b"TEX\0" && slot.kind == 3 && f.data.len() == slot.usz
}

fn as_dds(f: ModFile) -> ModFile {
    if head4(&f.data) == b"TEX\0" {
        if let Some(d) = tex_as_dds(&f.data) {
            return ModFile { data: Arc::new(d), ..f };
        }
    }
    f
}

fn is_sound_pack(data: &[u8]) -> bool {
    head4(data) == b"r3d2" && !(data.len() >= 8 && data[4..8].iter().all(|c| c.is_ascii_alphabetic()))
}

/// Ödünç slot verilme sırası: banklar, sonra modelin gösterdikleri, sonra ses
/// paketleri; her birinde büyükten küçüğe.
fn host_order(data: &[u8]) -> (u8, i64) {
    let kind = if head4(data) == b"BKHD" {
        0
    } else if is_sound_pack(data) {
        2
    } else {
        1
    };
    (kind, -(data.len() as i64))
}

static ZERO_CACHE: Mutex<Option<HashMap<[u8; 32], Result<Arc<Vec<u8>>, String>>>> = Mutex::new(None);

/// *payload*, slotun tam boyutunda ve özetinde: zstd çerçevesi, sıfır dolgulu
/// atlanabilir çerçeve, çözülen 32 bayt. Seviyeler *min_level*'den
/// *max_level*'e bir merdivenle denenir.
fn aligned_zero(payload: &[u8], slot: &Entry, key: &str, min_level: i32, max_level: i32, size_hint: usize, check: &dyn Fn() -> BResult<()>) -> BResult<Arc<Vec<u8>>> {
    let mk = sha256(&[key.as_bytes(), format!("|{min_level}|{max_level}|{size_hint}|{}:{}:{:x}|", slot.csz, slot.usz, slot.ck).as_bytes(), &sha256(payload)].concat());
    if let Some(hit) = ZERO_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&mk)) {
        return hit.clone().map_err(BuildError::Other);
    }
    let result = (|| -> BResult<Arc<Vec<u8>>> {
        let budget = prefix_budget(slot.csz);
        let mut levels: BTreeSet<i32> = [min_level].into();
        levels.extend([6, 9, 14, 19, 22].into_iter().filter(|l| *l > min_level && *l <= max_level));
        let (mut frame, mut cand_len) = (None, 0);
        for lv in levels {
            check()?;
            let cand = make_frame_hint(payload, lv, size_hint)?;
            cand_len = cand.len();
            if cand.len() + 8 <= budget {
                frame = Some(cand);
                break;
            }
        }
        let frame = frame.ok_or_else(|| {
            BuildError::Other(format!("{key}: compressed payload ({} B at lv{max_level}) exceeds slot budget {budget} B (csz {})", cand_len + 8, slot.csz))
        })?;
        let mut prefix = frame;
        let skip = (slot.csz - prefix.len() - 8) as u32;
        prefix.extend_from_slice(&SKIP_MAGIC.to_le_bytes());
        prefix.extend_from_slice(&skip.to_le_bytes());
        if choose_construction(prefix.len(), slot.csz).is_none() {
            return Err(BuildError::Other(format!("{key}: no closed-form window for csz {}", slot.csz)));
        }
        let filler = vec![0u8; slot.csz - prefix.len()];
        let out = solve_suffix(&prefix, slot.csz, slot.ck, &filler)?;
        if xx3(&out) != slot.ck || decompress(&out)? != payload {
            return Err(BuildError::Other(format!("{key}: aligned chunk mismatch")));
        }
        Ok(Arc::new(out))
    })();
    if let Err(BuildError::Cancelled) = result {
        return result;
    }
    let mut g = ZERO_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > 2048 {
        m.clear();
    }
    m.insert(mk, result.as_ref().map(|a| a.clone()).map_err(|e| e.to_string()));
    result
}

/// *data*, sıkıştırılmamış (tür 0) bir slotun tam baytları: dosya, sıfırlar ve
/// slotun özetini koruyan 32 bayt.
fn aligned_raw(data: &[u8], slot: &Entry, key: &str) -> BResult<Arc<Vec<u8>>> {
    let size = slot.csz;
    if slot.kind != 0 || slot.usz != size {
        return Err(BuildError::Other(format!("{key}: not an uncompressed slot")));
    }
    if data.len() + 2048 > size {
        return Err(BuildError::Other(format!("{key}: {} B leave no room in an uncompressed slot of {size} B", data.len())));
    }
    let out = solve_suffix(data, size, slot.ck, &vec![0u8; size - data.len()])?;
    if xx3(&out) != slot.ck || out[..data.len()] != *data {
        return Err(BuildError::Other(format!("{key}: uncompressed slot alignment mismatch")));
    }
    Ok(Arc::new(out))
}

/// Bir Wwise bankı sıkıştırılmamış slotun tam baytları olarak: başlığı slot
/// boyutuna dolgulanır, özeti koruyan 32 bayt o dolgunun içinde çözülür.
/// *target_path*: başka adda bir slot (banka o ad verilir); None kendi slotu.
fn aligned_raw_bnk(raw: &[u8], slot: &Entry, target_path: Option<&str>, key: &str) -> BResult<Arc<Vec<u8>>> {
    let size = slot.csz;
    if slot.kind != 0 || slot.usz != size {
        return Err(BuildError::Other(format!("{key}: not an uncompressed slot")));
    }
    let mut bnk = raw.to_vec();
    if bnk.len() < 16 || &bnk[..4] != b"BKHD" {
        return Err(BuildError::Other(format!("{key}: invalid Wwise .bnk header")));
    }
    let bkhd_end = 8 + u32::from_le_bytes(bnk[4..8].try_into().unwrap()) as usize;
    if bkhd_end > bnk.len() {
        return Err(BuildError::Other(format!("{key}: truncated BKHD chunk")));
    }
    if let Some(t) = target_path {
        let base = t.rsplit('/').next().unwrap_or(t);
        let stem = base.rsplit_once('.').map(|(a, _)| a).unwrap_or(base);
        let new_id = wwise_hash(stem);
        let old_id = u32::from_le_bytes(bnk[12..16].try_into().unwrap());
        if new_id != old_id {
            bnk[12..16].copy_from_slice(&new_id.to_le_bytes());
            retarget_play_actions(&mut bnk, bkhd_end, old_id, new_id)?;
        }
    }
    if bnk.len() > size {
        return Err(BuildError::Other(format!("{key}: bank larger than its slot")));
    }
    let need = size - bnk.len();
    let block = bkhd_end.div_ceil(1024);
    if (block + 1) * 1024 > bkhd_end + need || block >= (size - 1) / 1024 {
        return Err(BuildError::Other(format!("{key}: {} B leave no room in an uncompressed slot of {size} B", bnk.len())));
    }
    let padded = pad_bnk_exact(&bnk, size)?;
    let out = solve_at_block(&padded, slot.ck, block)?;
    let at = block * 1024;
    if xx3(&out) != slot.ck || out[..at] != padded[..at] || out[at + 128..] != padded[at + 128..] {
        return Err(BuildError::Other(format!("{key}: uncompressed bank alignment mismatch")));
    }
    Ok(Arc::new(out))
}

/// *payload*'ın *slot* için baytları: sıkıştırılmamış slotta olduğu gibi, yoksa
/// slota hizalanmış dolgulu bir zstd çerçevesi. *thorough*: büyük dosya yavaş
/// seviyeleri de dener (bu slottan başka yeri yok).
fn made(slot: &Entry, payload: &[u8], key: &str, dummy_index: u32, thorough: bool, check: &dyn Fn() -> BResult<()>) -> BResult<Arc<Vec<u8>>> {
    if slot.kind == 0 {
        if head4(payload) == b"BKHD" {
            return aligned_raw_bnk(payload, slot, None, key);
        }
        if !raw_slot_takes(payload, slot.usz) {
            return Err(BuildError::Other(format!("{key}: an uncompressed slot does not take this file")));
        }
        return aligned_raw(payload, slot, key);
    }
    let big = payload.len() >= FAST_ONLY_ABOVE;
    let max_level = if thorough || !big { 22 } else { 9 };
    let min_level = if thorough && big { 19 } else { 3 };
    let padded = pad_payload(payload, slot.usz, dummy_index)?;
    aligned_zero(&padded, slot, key, min_level, max_level, payload.len(), check)
}

// ------------------------------------------------------------ ödünç slotlar

/// Bir modun dosyalarının ödünç alabileceği slotlar: Global'inkiler
/// (host_slots.json, oyunun tablosuyla denetlenmiş), artı bir paket için eklenenler.
pub struct HostPool {
    pub slots: Vec<Row>,
    shared: HashSet<(String, u64)>,
    pub twins: Twins,
    by_ext: HashMap<String, (Vec<usize>, Vec<(Row, usize)>)>,
}

impl HostPool {
    fn new(global_toc: &Toc, shared_offsets: &HashSet<u64>, wad: &Path) -> HostPool {
        let paths: Vec<String> = serde_json::from_str::<serde_json::Value>(HOST_SLOTS_JSON)
            .ok()
            .and_then(|v| v.get("slots").and_then(|s| s.as_array()).map(|a| a.iter().filter_map(|p| p.as_str().map(str::to_string)).collect()))
            .unwrap_or_default();
        let slots: Vec<Row> = paths
            .into_iter()
            .filter_map(|p| {
                let ph = path_hash(&p);
                global_toc.get(&ph).filter(|e| e.kind == 3 && e.dup == 0 && !shared_offsets.contains(&e.off)).map(|e| (p, ph, *e, wad.to_path_buf()))
            })
            .collect();
        let shared = slots.iter().map(|r| (wkey(&r.3), r.1)).collect();
        let mut pool = HostPool { slots, shared, twins: HashMap::new(), by_ext: HashMap::new() };
        pool.index();
        pool
    }

    /// Bu havuz ve *extra* slotlar, ikizleriyle. *shared*: her paket alabilir.
    pub fn with_slots(&self, extra: Vec<Row>, twins: Option<Twins>, shared: bool) -> HostPool {
        let known: HashSet<(String, u64)> = self.slots.iter().map(|r| (wkey(&r.3), r.1)).collect();
        let added: Vec<Row> = extra.into_iter().filter(|r| !known.contains(&(wkey(&r.3), r.1))).collect();
        let mut sh = self.shared.clone();
        if shared {
            sh.extend(added.iter().map(|r| (wkey(&r.3), r.1)));
        }
        let mut tw = self.twins.clone();
        tw.extend(twins.unwrap_or_default());
        let mut slots = self.slots.clone();
        slots.extend(added);
        let mut pool = HostPool { slots, shared: sh, twins: tw, by_ext: HashMap::new() };
        pool.index();
        pool
    }

    fn on_side(&self, wad: &Path, ph: u64, side: u8) -> bool {
        !self.shared.contains(&(wkey(wad), ph)) || ((ph >> 3) & 1) as u8 == side
    }

    fn index(&mut self) {
        self.slots.sort_by_key(|r| (r.2.usz, r.2.csz));
        let mut groups: HashMap<String, Vec<(Row, usize)>> = HashMap::new();
        groups.insert(String::new(), Vec::new());
        for r in &self.slots {
            let budget = if r.2.kind == 3 { prefix_budget(r.2.csz) } else { 0 };
            groups.get_mut("").unwrap().push((r.clone(), budget));
            let ext = r.0.rsplit('.').next().unwrap_or("").to_lowercase();
            groups.entry(ext).or_default().push((r.clone(), budget));
        }
        self.by_ext = groups.into_iter().map(|(k, rows)| (k, (rows.iter().map(|r| r.0 .2.usz).collect(), rows))).collect();
    }

    /// *size* baytı (çerçevesi *frame_len*) tutan boş slotlar, küçükten büyüğe:
    /// önce *ext* uzantılılar, sonra herhangi biri; *side* verilirse önce o
    /// tarafınkiler.
    fn candidates(&self, size: usize, frame_len: usize, free: &dyn Fn(&Path, u64) -> bool, ext: Option<&str>, head: &[u8], side: Option<u8>) -> Vec<Row> {
        let need = frame_len + 8;
        let mut order: Vec<&str> = Vec::new();
        if let Some(e) = ext.filter(|e| !e.is_empty() && self.by_ext.contains_key(*e)) {
            order.push(e);
        }
        order.push("");
        let owns: Vec<Option<bool>> = if side.is_some() { vec![Some(true), Some(false)] } else { vec![None] };
        let mut out = Vec::new();
        for own in owns {
            for (n, key) in order.iter().enumerate() {
                let (sizes, rows) = &self.by_ext[*key];
                let from = sizes.partition_point(|&u| u < size);
                for ((p, ph, e, wad), budget) in &rows[from..] {
                    if n > 0 {
                        if let Some(x) = ext.filter(|x| !x.is_empty()) {
                            if p.to_lowercase().ends_with(&format!(".{x}")) {
                                continue;
                            }
                        }
                    }
                    if let (Some(o), Some(s)) = (own, side) {
                        if self.on_side(wad, *ph, s) != o {
                            continue;
                        }
                    }
                    if e.kind == 0 {
                        if RAW_UNSAFE.contains(&head4(head)) || size + RAW_ROOM > e.usz {
                            continue;
                        }
                    } else if *budget < need {
                        continue;
                    }
                    if free(wad, *ph) {
                        out.push((p.clone(), *ph, *e, wad.clone()));
                    }
                }
            }
        }
        out
    }
}

fn font_strings(v: &Value, out: &mut BTreeSet<String>) {
    match &v.data {
        Data::Raw(raw) if v.kind == STRING => {
            let t = from_latin1(raw);
            let l = t.to_lowercase();
            if l.ends_with(".ttf") || l.ends_with(".otf") || l.ends_with(".ttc") {
                out.insert(t);
            }
        }
        Data::Struct(Some(s)) => s.fields.iter().for_each(|f| font_strings(&f.value, out)),
        Data::Items(_, items) => items.iter().for_each(|i| font_strings(i, out)),
        Data::Pairs(_, _, pairs) => pairs.iter().for_each(|(k, i)| {
            font_strings(k, out);
            font_strings(i, out);
        }),
        _ => {}
    }
}

/// Yalnız *locales* dışındaki dillerin kullandığı yazı tipi dosyaları.
fn other_language_fonts(fonts_bin: &[u8], locales: &HashSet<String>) -> Result<Vec<String>, String> {
    let pb = PropBin::parse(fonts_bin)?;
    let (locale_types, locale_name) = (fnv1a("localeTypes"), fnv1a("localeName"));
    let mut used = BTreeSet::new();
    let mut others = BTreeSet::new();
    for (i, blob) in pb.objects.iter().enumerate() {
        let low = blob.to_ascii_lowercase();
        if ![&b".ttf"[..], b".otf", b".ttc"].iter().any(|x| low.windows(4).any(|w| w == *x)) {
            continue;
        }
        let obj = decode_object(pb.classes[i], blob)?;
        for field in &obj.fields {
            let entries = match (&field.value.data, field.name == locale_types && matches!(field.value.kind, LIST | LIST2)) {
                (Data::Items(_, items), true) => items,
                _ => {
                    font_strings(&field.value, &mut used);
                    continue;
                }
            };
            for entry in entries {
                let mut named = BTreeSet::new();
                font_strings(entry, &mut named);
                let fields = match &entry.data {
                    Data::Struct(Some(s)) => s.fields.clone(),
                    Data::Struct(None) => Vec::new(),
                    _ => return Err("a locale entry is not a struct".into()),
                };
                let language = fields.iter().find(|f| f.name == locale_name).and_then(|f| match (&f.value.data, f.value.kind) {
                    (Data::Raw(r), STRING) => Some(from_latin1(r).to_lowercase()),
                    _ => None,
                });
                match language {
                    Some(l) if !locales.contains(&l) => others.extend(named),
                    _ => used.extend(named),
                }
            }
        }
    }
    let in_use: HashSet<String> = used.iter().map(|n| n.to_lowercase()).collect();
    Ok(others.into_iter().filter(|n| !in_use.contains(&n.to_lowercase())).collect())
}

/// İstemcinin dilinin hiç yüklemediği yazı tiplerinin slotları (her biri birkaç
/// MB), yazı tiplerini taşıyan öteki WAD'daki ikizleriyle.
fn font_hosts(b: &mut PatchBuilder) -> (Vec<Row>, Twins) {
    let wads: Vec<PathBuf> = FONT_WADS.iter().filter_map(|n| b.game_wad(n)).collect();
    let locales = b.client_locales();
    if wads.is_empty() || locales.is_empty() {
        return (Vec::new(), HashMap::new());
    }
    let Ok((toc, shared)) = b.slots(&wads[0]) else { return (Vec::new(), HashMap::new()) };
    let Some(e) = toc.get(&path_hash(FONTS_BIN)).filter(|e| e.kind == 3).copied() else { return (Vec::new(), HashMap::new()) };
    let names = match read_at(&wads[0], e.off, e.csz).and_then(|chunk| {
        if holds_patch(&chunk) {
            return Err("patched".to_string());
        }
        other_language_fonts(&decompress(&chunk)?, &locales)
    }) {
        Ok(n) => n,
        Err(err) => {
            eprintln!("[WADALIGN] Oyunun yazı tipleri okunamadı ({err}): yazı tipi slotu ödünç alınmaz");
            return (Vec::new(), HashMap::new());
        }
    };
    let mut rows = Vec::new();
    let mut twins: Twins = HashMap::new();
    for name in names {
        let ph = path_hash(&name);
        let Some(slot) = toc.get(&ph).copied() else { continue };
        if slot.kind != 3 || slot.dup != 0 || shared.contains(&slot.off) {
            continue;
        }
        let mut same = Some(Vec::new());
        for other in &wads[1..] {
            let Ok((ot, os)) = b.slots(other) else { continue };
            let Some(twin) = ot.get(&ph).copied() else { continue };
            if (twin.csz, twin.usz, twin.ck, twin.kind, twin.dup) != (slot.csz, slot.usz, slot.ck, 3, 0) || os.contains(&twin.off) {
                same = None;
                break;
            }
            same.as_mut().unwrap().push((other.clone(), twin));
        }
        let Some(same) = same else { continue };
        rows.push((name, ph, slot, wads[0].clone()));
        if !same.is_empty() {
            twins.insert((wkey(&wads[0]), ph), same);
        }
    }
    (rows, twins)
}

// ------------------------------------------------------------ oyunun arşivleri

impl PatchBuilder {
    fn list_wads(&mut self) -> &(Vec<PathBuf>, BTreeMap<String, PathBuf>) {
        if self.game_wads.is_none() {
            fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
                let Ok(rd) = std::fs::read_dir(dir) else { return };
                let mut files = Vec::new();
                let mut dirs = Vec::new();
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        dirs.push(p);
                    } else if file_name(&p).to_lowercase().ends_with(".wad.client") {
                        files.push(p);
                    }
                }
                files.sort();
                dirs.sort();
                out.extend(files);
                for d in dirs {
                    walk(&d, out);
                }
            }
            let mut all = Vec::new();
            walk(&self.final_dir, &mut all);
            let mut by_name = BTreeMap::new();
            for p in &all {
                by_name.entry(file_name(p).to_lowercase()).or_insert_with(|| p.clone());
            }
            self.game_wads = Some((all, by_name));
        }
        self.game_wads.as_ref().unwrap()
    }

    /// Bir modun *name* adlı WAD'ının dosyalarını değiştirdiği oyun WAD'ı.
    /// İstemcide olmayan bir dilinki (Map11.ja_JP) istemcinin dilininki.
    pub(super) fn game_wad(&mut self, name: &str) -> Option<PathBuf> {
        let by_name = &self.list_wads().1;
        if let Some(p) = by_name.get(&name.to_lowercase()) {
            return Some(p.clone());
        }
        let (base, _) = locale_match(name)?;
        let same: Vec<&PathBuf> = by_name
            .iter()
            .filter(|(n, _)| locale_match(n).is_some_and(|(b, _)| b.to_lowercase() == base.to_lowercase()))
            .map(|(_, p)| p)
            .collect();
        (same.len() == 1).then(|| same[0].clone())
    }

    fn sibling_wads(&mut self, wad: &Path) -> Vec<PathBuf> {
        let base = stem_lower(wad);
        let folder = wad.parent().map(wkey).unwrap_or_default();
        let me = wkey(wad);
        self.list_wads()
            .1
            .iter()
            .filter(|(n, p)| n.split('.').next() == Some(base.as_str()) && p.parent().map(wkey).unwrap_or_default() == folder && wkey(p) != me)
            .map(|(_, p)| p.clone())
            .collect()
    }

    fn base_wad(&self, wad: &Path) -> Option<PathBuf> {
        let (base, _) = locale_match(&file_name(wad))?;
        let p = wad.parent()?.join(format!("{base}.wad.client"));
        p.exists().then_some(p)
    }

    fn client_locales(&mut self) -> HashSet<String> {
        self.list_wads().1.keys().filter_map(|n| locale_match(n).map(|(_, l)| l.to_lowercase())).collect()
    }

    fn champion_wads(&mut self, champions: &BTreeSet<String>) -> BTreeMap<String, Vec<PathBuf>> {
        let mut out: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        for (name, path) in &self.list_wads().1 {
            let champion = name.split('.').next().unwrap_or("").to_string();
            let parent_is = path.parent().and_then(|p| p.file_name()).is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("champions"));
            if champions.contains(&champion) && parent_is {
                out.entry(champion).or_default().push(path.clone());
            }
        }
        out
    }

    pub(super) fn host_pool(&mut self) -> BResult<Arc<HostPool>> {
        if let Some(p) = &self.host_pool {
            return Ok(p.clone());
        }
        let g = self.global_wad.clone();
        let (toc, shared) = self.slots(&g)?;
        let (rows, twins) = font_hosts(self);
        let pool = Arc::new(HostPool::new(&toc, &shared, &g).with_slots(rows, Some(twins), true));
        self.host_pool = Some(pool.clone());
        Ok(pool)
    }

    /// WAD'ın kayıtları, tablodaki sırasıyla.
    pub(super) fn ordered(&mut self, wad: &Path) -> BResult<Arc<Vec<(u64, Entry)>>> {
        let k = wkey(wad);
        let (toc, _) = self.slots(wad)?;
        if let Some(v) = self.ordered.get(&k) {
            if v.len() == toc.len() {
                return Ok(v.clone());
            }
        }
        let mut v: Vec<(u64, Entry)> = toc.iter().map(|(p, e)| (*p, *e)).collect();
        v.sort_by_key(|(_, e)| e.idx);
        let v = Arc::new(v);
        self.ordered.insert(k, v.clone());
        Ok(v)
    }

    fn is_global(&self, wad: &Path) -> bool {
        wkey(wad) == wkey(&self.global_wad)
    }
}

// ------------------------------------------------------------ yerleştirici

type Moved = (String, ModFile, PathBuf, Entry, Vec<(PathBuf, u64, String)>);
type Chunk = (PathBuf, Entry, Arc<Vec<u8>>);

struct Deferred {
    wad: PathBuf,
    slot: Entry,
    data: Arc<Vec<u8>>,
    key: String,
    dummy_index: u32,
    ph: u64,
}

/// Bir PatchBuilder için tek bir modu yerleştirir: yazacakları ve aldığı
/// slotlar (kurucu yalnız modun tamamı yerleşince onları tutar).
pub struct ModPlacer<'a> {
    b: &'a mut PatchBuilder,
    defer: bool,
    pub used_pool: HashSet<u64>,
    pub used_slots: HashSet<(String, u64)>,
    held_by_others: HashSet<(String, u64)>,
    label: String,
    pub chunks: Vec<Chunk>,
    deferred: Vec<Deferred>,
    frames: HashMap<[u8; 32], usize>,
    pub(super) map_bin: Option<MapBin>,
    pub map_rebuilt: bool,
    pool: Option<Arc<HostPool>>,
    side: u8,
    lent_banks: Vec<Row>,
}

impl<'a> ModPlacer<'a> {
    pub fn new(b: &'a mut PatchBuilder, used_pool: HashSet<u64>, used_slots: HashSet<(String, u64)>, label: &str, defer: bool) -> ModPlacer<'a> {
        let map_bin = b.map_bin.clone();
        ModPlacer {
            b,
            defer,
            used_pool,
            used_slots,
            held_by_others: HashSet::new(),
            label: label.to_string(),
            chunks: Vec::new(),
            deferred: Vec::new(),
            frames: HashMap::new(),
            map_bin,
            map_rebuilt: false,
            pool: None,
            side: 1,
            lent_banks: Vec::new(),
        }
    }

    fn check(&self) -> BResult<()> {
        self.b.check()
    }

    fn hosts(&mut self) -> BResult<Arc<HostPool>> {
        match &self.pool {
            Some(p) => Ok(p.clone()),
            None => self.b.host_pool(),
        }
    }

    fn free_in(&self, hosts: &HostPool, wad: &Path, ph: u64) -> bool {
        if self.b.is_global(wad) {
            return !self.used_pool.contains(&ph);
        }
        let k = (wkey(wad), ph);
        if self.used_slots.contains(&k) {
            return false;
        }
        hosts.twins.get(&k).map_or(true, |tw| tw.iter().all(|(w, _)| !self.used_slots.contains(&(wkey(w), ph))))
    }

    fn claim(&mut self, hosts: &HostPool, wad: &Path, ph: u64) {
        if self.b.is_global(wad) {
            self.used_pool.insert(ph);
            return;
        }
        let k = (wkey(wad), ph);
        if let Some(tw) = hosts.twins.get(&k) {
            for (w, _) in tw {
                self.used_slots.insert((wkey(w), ph));
            }
        }
        self.used_slots.insert(k);
    }

    fn write_twins(&mut self, hosts: &HostPool, wad: &Path, ph: u64, aligned: Arc<Vec<u8>>) {
        if let Some(tw) = hosts.twins.get(&(wkey(wad), ph)) {
            for (w, s) in tw {
                self.chunks.push((w.clone(), *s, aligned.clone()));
            }
        }
    }

    fn take(&mut self, wad: &Path, ph: u64) -> bool {
        let k = (wkey(wad), ph);
        if self.used_slots.contains(&k) {
            self.held_by_others.insert(k);
            return false;
        }
        self.used_slots.insert(k);
        true
    }

    fn write(&mut self, wad: &Path, slot: &Entry, payload: &[u8], key: &str, dummy_index: u32, thorough: bool) -> BResult<()> {
        let check = checker(self.b.cancelled.clone());
        let data = made(slot, payload, key, dummy_index, thorough, &check)?;
        self.chunks.push((wad.to_path_buf(), *slot, data));
        Ok(())
    }

    fn fits(slot: &Entry, data: &[u8]) -> bool {
        slot.kind == 3 && data.len() <= slot.usz
    }

    fn frame_len(&mut self, data: &[u8]) -> BResult<usize> {
        let d = sha256(data);
        if let Some(n) = self.frames.get(&d) {
            return Ok(*n);
        }
        let n = make_frame_hint(data, 3, data.len())?.len();
        self.frames.insert(d, n);
        Ok(n)
    }

    /// Birçok dosyanın çerçeve uzunluğu bir arada (zstd paralel çalışır).
    fn measure(&mut self, datas: Vec<Arc<Vec<u8>>>) {
        let mut todo: Vec<([u8; 32], Arc<Vec<u8>>)> = Vec::new();
        let mut seen = HashSet::new();
        for d in datas {
            let k = sha256(&d);
            if !self.frames.contains_key(&k) && seen.insert(k) {
                todo.push((k, d));
            }
        }
        if todo.len() < 4 {
            return;
        }
        let lens = par_map(&todo, |(_, d)| make_frame_hint(d, 3, d.len()).map(|f| f.len()));
        for ((k, _), n) in todo.iter().zip(lens) {
            if let Ok(n) = n {
                self.frames.insert(*k, n);
            }
        }
    }

    /// *data* için ödünç bir slot, baytları sonra (finish) yapılır.
    fn host_later(&mut self, data: &Arc<Vec<u8>>, key: &str, ext: Option<&str>) -> BResult<Option<String>> {
        if !self.defer {
            return self.host(data, key, ext);
        }
        let frame_len = self.frame_len(data)?;
        let dummy_index = 1000 * (self.chunks.len() + self.deferred.len() + 1) as u32;
        let hosts = self.hosts()?;
        let cands = hosts.candidates(data.len(), frame_len, &|w, p| self.free_in(&hosts, w, p), ext, head4(data), Some(self.side));
        for (path, ph, slot, wad) in cands {
            let margin = 512 + 8 * ((slot.usz - data.len()) / (128 * 1024) + 1);
            if slot.kind == 3 && prefix_budget(slot.csz) < frame_len + 8 + margin {
                continue;
            }
            self.claim(&hosts, &wad, ph);
            self.deferred.push(Deferred { wad, slot, data: data.clone(), key: format!("{key}|{ph}"), dummy_index, ph });
            return Ok(Some(path));
        }
        Ok(None)
    }

    /// Ertelenen dosyaların baytlarını paralel yapar.
    fn finish(&mut self) -> BResult<()> {
        let jobs = std::mem::take(&mut self.deferred);
        if jobs.is_empty() {
            return Ok(());
        }
        let check = checker(self.b.cancelled.clone());
        let made_all = par_map(&jobs, |j| made(&j.slot, &j.data, &j.key, j.dummy_index, false, &check));
        let hosts = self.hosts()?;
        let mut out = Vec::new();
        for r in made_all {
            match r {
                Ok(a) => out.push(a),
                Err(BuildError::Cancelled) => return Err(BuildError::Cancelled),
                Err(e) => return Err(BuildError::DeferredMisfit(e.to_string())),
            }
        }
        for (j, a) in jobs.into_iter().zip(out) {
            self.chunks.push((j.wad.clone(), j.slot, a.clone()));
            self.write_twins(&hosts, &j.wad, j.ph, a);
        }
        Ok(())
    }

    /// *data*'yı ödünç bir slota yazar; yolunu ya da hiçbiri tutmazsa None.
    fn host(&mut self, data: &[u8], key: &str, ext: Option<&str>) -> BResult<Option<String>> {
        let frame_len = self.frame_len(data)?;
        let dummy_index = 1000 * (self.chunks.len() + 1) as u32;
        let hosts = self.hosts()?;
        let cands = hosts.candidates(data.len(), frame_len, &|w, p| self.free_in(&hosts, w, p), ext, head4(data), Some(self.side));
        for (path, ph, slot, wad) in cands {
            match self.write(&wad, &slot, data, &format!("{key}|{ph}"), dummy_index, false) {
                Ok(()) => {}
                Err(e) if misfit(&e) => continue,
                Err(e) => return Err(e),
            }
            self.claim(&hosts, &wad, ph);
            let last = self.chunks.last().unwrap().2.clone();
            self.write_twins(&hosts, &wad, ph, last);
            return Ok(Some(path));
        }
        Ok(None)
    }

    fn host_smaller(&mut self, data: &[u8], key: &str, name: &str, ext: Option<&str>) -> BResult<Option<String>> {
        for (smaller, w, h) in smaller_textures(data) {
            if let Some(host) = self.host_file(&Arc::new(smaller), key, name, ext)? {
                eprintln!("[WADALIGN] {}: {name} hiçbir slota sığmadı: {w}x{h} yazıldı", self.label);
                return Ok(Some(host));
            }
        }
        Ok(None)
    }

    fn host_file(&mut self, data: &Arc<Vec<u8>>, key: &str, name: &str, ext: Option<&str>) -> BResult<Option<String>> {
        if head4(data) == b"BKHD" {
            return self.host_bank(data, name, "mod|bank");
        }
        self.host_later(data, key, ext)
    }

    /// Bir Wwise bankı, kendi türünde (_events / _audio) ödünç bir slotta.
    fn host_bank(&mut self, data: &[u8], name: &str, key: &str) -> BResult<Option<String>> {
        let kind = bank_kind(name);
        let base = name.to_lowercase().rsplit('/').next().unwrap_or("").to_string();
        let hosts = self.hosts()?;
        let mut tiers: Vec<(u8, String, u64, Vec<(PathBuf, Entry)>)> = Vec::new();
        tiers.extend(hosts.slots.iter().filter(|r| r.0.to_lowercase().ends_with(kind)).map(|r| (0, r.0.clone(), r.1, vec![(r.3.clone(), r.2)])));
        tiers.extend(self.lent_banks.iter().filter(|r| r.0.to_lowercase().ends_with(kind)).map(|r| (1, r.0.clone(), r.1, vec![(r.3.clone(), r.2)])));
        if BANK_KINDS.contains(&kind) {
            for (donor_path, rels) in map_bank_donor_groups(self.b.map_id) {
                let path = format!("{}{kind}", &donor_path[..donor_path.len() - "_events.bnk".len()]);
                let ph = path_hash(&path);
                let existing: Vec<PathBuf> = rels.into_iter().map(|rel| self.b.final_dir.join(rel)).filter(|w| w.exists()).collect();
                if existing.is_empty() {
                    continue;
                }
                let mut targets = Vec::with_capacity(existing.len());
                for wad in existing {
                    let (toc, shared) = self.b.slots(&wad)?;
                    if let Some(e) = toc.get(&ph).filter(|e| e.dup == 0 && !shared.contains(&e.off)) {
                        targets.push((wad, *e));
                    } else {
                        targets.clear();
                        break;
                    }
                }
                if !targets.is_empty() {
                    tiers.push((2, path, ph, targets));
                }
            }
        }
        tiers.retain(|(_, _, _, ts)| !ts.is_empty() && ts.iter().all(|(_, e)| matches!(e.kind, 0 | 3) && e.usz >= data.len()));
        tiers.sort_by_key(|(t, path, _, ts)| {
            (path.to_lowercase().rsplit('/').next().unwrap_or("") != base, *t, ts.iter().map(|(_, e)| e.usz).max().unwrap_or(0))
        });
        let check = checker(self.b.cancelled.clone());
        for (_, path, ph, targets) in tiers {
            if !targets.iter().all(|(wad, _)| self.free_in(&hosts, wad, ph)) {
                continue;
            }
            let k = format!("{key}|{ph}");
            let mut built: Vec<(PathBuf, Entry, Arc<Vec<u8>>)> = Vec::with_capacity(targets.len());
            let mut ok = true;
            for (wad, slot) in targets {
                if let Some((_, _, prev)) = built.iter().find(|(_, s, _)| (s.csz, s.usz, s.ck, s.kind) == (slot.csz, slot.usz, slot.ck, slot.kind)) {
                    built.push((wad, slot, prev.clone()));
                    continue;
                }
                let r = if slot.kind == 0 {
                    aligned_raw_bnk(data, &slot, Some(&path), &k)
                } else {
                    aligned_bnk(data, &slot, &path, &k, &check)
                };
                match r {
                    Ok(a) => built.push((wad, slot, a)),
                    Err(e) if misfit(&e) => {
                        ok = false;
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
            if !ok || built.is_empty() {
                continue;
            }
            for (wad, slot, aligned) in built {
                self.claim(&hosts, &wad, ph);
                self.chunks.push((wad.clone(), slot, aligned.clone()));
                self.write_twins(&hosts, &wad, ph, aligned);
            }
            return Ok(Some(path));
        }
        Ok(None)
    }

    fn place_bin(&mut self, wad: &Path, ph: u64, slot: &Entry, data: &[u8]) -> BResult<bool> {
        if !self.take(wad, ph) {
            eprintln!("[WADALIGN] {}: başka bir mod {ph:#018x} dosyasını zaten değiştiriyor", self.label);
            return Ok(false);
        }
        if self.place_hosted(wad, ph, slot, data)? {
            return Ok(true);
        }
        eprintln!("[WADALIGN] {}: BIN {ph:#018x} ({} B) dışarıda kaldı: hiçbir slot tutmuyor", self.label, data.len());
        Ok(false)
    }

    /// Bir BIN'i kendi slotuna yazar; sığmazsa nesnelerinin bir kısmını
    /// Global'e taşıyıp bağlar (önce parçacık tanımları, sonra en büyükler,
    /// harita BIN'i değilse hepsi).
    pub fn place_hosted(&mut self, wad: &Path, ph: u64, slot: &Entry, data: &[u8]) -> BResult<bool> {
        match self.write(wad, slot, data, &format!("mod|bin|{ph}"), 100, false) {
            Ok(()) => return Ok(true),
            Err(e) if misfit(&e) => {}
            Err(e) => return Err(e),
        }
        let pb = PropBin::parse(data)?;
        let n = pb.objects.len();
        let movable: Vec<usize> = (0..n).filter(|&i| !keep_in_place().contains(&pb.classes[i])).collect();
        let vfx_class = fnv1a("VfxSystemDefinitionData");
        let mut plans: Vec<Vec<usize>> = Vec::new();
        let vfx: Vec<usize> = movable.iter().copied().filter(|&i| pb.classes[i] == vfx_class).collect();
        if !vfx.is_empty() {
            plans.push(vfx.clone());
        }
        let mut by_size = movable.clone();
        by_size.sort_by_key(|&i| std::cmp::Reverse(pb.objects[i].len()));
        let (mut moved, mut size) = (Vec::new(), 0usize);
        let rest: usize = pb.objects.iter().map(|o| o.len() + 8).sum();
        for i in by_size {
            if (rest - size) as f64 <= slot.usz as f64 * 0.8 && !moved.is_empty() {
                break;
            }
            moved.push(i);
            size += pb.objects[i].len() + 8;
        }
        let mut sm = moved.clone();
        sm.sort();
        if !moved.is_empty() && sm != vfx {
            plans.push(moved);
        }
        if !map_bins().contains(&ph) {
            plans.push((0..n).collect());
        }
        for plan in plans {
            self.check()?;
            if self.host_objects(wad, ph, slot, &pb, plan.into_iter().collect())? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn host_objects(&mut self, wad: &Path, ph: u64, slot: &Entry, pb: &PropBin, hosted: BTreeSet<usize>) -> BResult<bool> {
        let part_bin = PropBin {
            version: pb.version,
            dependencies: pb.dependencies.clone(),
            classes: hosted.iter().map(|&i| pb.classes[i]).collect(),
            objects: hosted.iter().map(|&i| pb.objects[i].clone()).collect(),
        }
        .to_bytes();
        let keep: Vec<usize> = (0..pb.objects.len()).filter(|i| !hosted.contains(i)).collect();
        for parts in 1..=hosted.len().min(8) {
            let taken = (self.used_pool.clone(), self.used_slots.clone());
            let written = self.chunks.len();
            let mut links = Vec::new();
            let mut all = true;
            for part in split_prop(&part_bin, parts)? {
                match self.host(&part, &format!("mod|binpart|{ph}"), None)? {
                    Some(h) => links.push(h),
                    None => {
                        all = false;
                        break;
                    }
                }
            }
            if all {
                let stub = PropBin {
                    version: pb.version,
                    dependencies: links.iter().map(|h| super::propbin::latin1(h)).collect(),
                    classes: keep.iter().map(|&i| pb.classes[i]).collect(),
                    objects: keep.iter().map(|&i| pb.objects[i].clone()).collect(),
                }
                .to_bytes();
                match self.write(wad, slot, &stub, &format!("mod|stub|{ph}"), 100, false) {
                    Ok(()) => return Ok(true),
                    Err(e) if misfit(&e) => {
                        (self.used_pool, self.used_slots) = taken;
                        self.chunks.truncate(written);
                        return Ok(false);
                    }
                    Err(e) => return Err(e),
                }
            }
            (self.used_pool, self.used_slots) = taken;
            self.chunks.truncate(written);
        }
        Ok(false)
    }

    /// Paketin BIN'lerinin adlandırdığı, ne paketin ne gittiği WAD'ların sahip
    /// olduğu ama başka bir oyun WAD'ının sahip olduğu dosyalar: yanında getirilir.
    fn borrowed_from_game(&mut self, mod_names: &HashMap<u64, String>, files: &[ModFile], targets: &[PathBuf]) -> BResult<Vec<ModFile>> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let mut have: HashSet<u64> = files.iter().map(|f| f.ph).collect();
        let g = self.b.global_wad.clone();
        for w in targets.iter().chain(std::iter::once(&g)) {
            have.extend(self.b.slots(w)?.0.keys());
        }
        let missing: HashSet<u64> =
            mod_names.iter().filter(|(h, s)| !have.contains(h) && s.rsplit('/').next().unwrap_or("").contains('.')).map(|(h, _)| *h).collect();
        if missing.is_empty() {
            return Ok(Vec::new());
        }
        let champ = |w: &Path| in_champions(w).then(|| stem_lower(w));
        let mine: HashSet<String> = targets.iter().filter_map(|w| champ(w)).collect();
        let others: Vec<PathBuf> = self.b.list_wads().0.iter().filter(|w| champ(w).is_some_and(|c| !mine.contains(&c))).cloned().collect();
        let mut left = missing;
        let mut found: Vec<(u64, PathBuf)> = Vec::new();
        for w in others {
            if left.is_empty() {
                break;
            }
            let Ok(ordered) = self.b.ordered(&w) else { continue };
            for (ph, _) in ordered.iter() {
                if left.remove(ph) {
                    found.push((*ph, w.clone()));
                }
            }
        }
        let home = file_name(&targets[0]);
        let mut out = Vec::new();
        for (h, w) in found {
            if let Some(data) = read_file(&w, h) {
                out.push(ModFile { wad: home.clone(), ph: h, data: Arc::new(data) });
            }
        }
        if !out.is_empty() {
            eprintln!("[WADALIGN] {}: adlandırdığı {} dosya başka oyun WAD'larından getirildi", self.label, out.len());
        }
        Ok(out)
    }

    /// Baytları oyunun o yoldaki kendi dosyası olanlar: (WAD, yol özeti).
    fn same_as_own(&self, located: &[(ModFile, PathBuf, Entry)]) -> BResult<HashSet<(String, u64)>> {
        let mut out = HashSet::new();
        let mut by_wad: BTreeMap<String, (PathBuf, Vec<(&ModFile, Entry)>)> = BTreeMap::new();
        for (f, wad, slot) in located {
            if slot.usz == f.data.len() && matches!(slot.kind, 0 | 3) {
                by_wad.entry(wkey(wad)).or_insert_with(|| (wad.clone(), Vec::new())).1.push((f, *slot));
            }
        }
        for (k, (wad, mut items)) in by_wad {
            items.sort_by_key(|(_, s)| s.off);
            let mut fh = std::fs::File::open(&wad).map_err(|e| e.to_string())?;
            for (f, slot) in items {
                let chunk = read_chunk(&mut fh, &slot)?;
                let same = if slot.kind == 0 {
                    chunk == **f.data || same_empty_bank(&f.data, &chunk)
                } else {
                    !holds_patch(&chunk) && starts_with(&chunk, 64) == f.data[..f.data.len().min(64)] && decompress(&chunk).is_ok_and(|d| d == **f.data)
                };
                if same {
                    out.insert((k.clone(), f.ph));
                }
            }
        }
        Ok(out)
    }

    fn copy_wads(&mut self, targets: &[PathBuf], champions: &BTreeSet<String>) -> Vec<PathBuf> {
        let mut wads: Vec<PathBuf> = targets.to_vec();
        for w in targets {
            if let Some(b) = self.b.base_wad(w) {
                wads.push(b);
            }
        }
        for (_, cw) in self.b.champion_wads(champions) {
            wads.extend(cw);
        }
        wads.push(self.b.global_wad.clone());
        let mut seen = HashSet::new();
        wads.into_iter().filter(|w| seen.insert(wkey(w))).collect()
    }

    /// Başka bir yoldaki oyun dosyasıyla bayt bayt aynı olan *files*:
    /// {yol özeti: (oyun WAD'ı, yol özeti)}.
    fn game_copies(&mut self, files: &[ModFile], wads: &[PathBuf], mine: &HashSet<(String, u64)>) -> BResult<HashMap<u64, (PathBuf, u64)>> {
        let mut by_size: HashMap<usize, Vec<&ModFile>> = HashMap::new();
        for f in files {
            by_size.entry(f.data.len()).or_default().push(f);
        }
        let mut found: HashMap<u64, (PathBuf, u64)> = HashMap::new();
        if by_size.is_empty() {
            return Ok(found);
        }
        for wad in wads {
            let ordered = self.b.ordered(wad)?;
            let k = wkey(wad);
            let is_global = self.b.is_global(wad);
            let mut wanted: Vec<(u64, Entry)> = ordered
                .iter()
                .filter(|(ph, e)| {
                    by_size.contains_key(&e.usz)
                        && matches!(e.kind, 0 | 3 | 4)
                        && !self.used_slots.contains(&(k.clone(), *ph))
                        && !mine.contains(&(k.clone(), *ph))
                        && !(is_global && self.used_pool.contains(ph))
                })
                .copied()
                .collect();
            if wanted.is_empty() {
                continue;
            }
            wanted.sort_by_key(|(_, e)| e.off);
            let mut fh = std::fs::File::open(wad).map_err(|e| e.to_string())?;
            for (n, (ph, e)) in wanted.iter().enumerate() {
                if n % 256 == 0 {
                    self.check()?;
                }
                let cands: Vec<&&ModFile> = by_size[&e.usz].iter().filter(|f| !found.contains_key(&f.ph) && f.ph != *ph).collect();
                if cands.is_empty() {
                    continue;
                }
                let chunk = read_chunk(&mut fh, e)?;
                if e.kind == 3 && holds_patch(&chunk) {
                    continue;
                }
                let head = if e.kind == 0 { chunk[..chunk.len().min(64)].to_vec() } else { starts_with(&chunk, 64) };
                for f in &cands {
                    if same_empty_bank(&f.data, &head) {
                        found.insert(f.ph, (wad.clone(), *ph));
                    }
                }
                let cands: Vec<&&ModFile> = cands.into_iter().filter(|f| f.data[..f.data.len().min(64)] == head[..] && !found.contains_key(&f.ph)).collect();
                if cands.is_empty() {
                    continue;
                }
                let data = if e.kind == 0 {
                    chunk
                } else {
                    match decompress(&chunk) {
                        Ok(d) => d,
                        Err(_) => continue,
                    }
                };
                for f in cands {
                    if **f.data == data {
                        found.insert(f.ph, (wad.clone(), *ph));
                    }
                }
            }
        }
        Ok(found)
    }

    fn reserve(&mut self, wad: &Path, ph: u64) {
        if self.b.is_global(wad) {
            self.used_pool.insert(ph);
        } else {
            self.used_slots.insert((wkey(wad), ph));
        }
    }

    fn lendable(&mut self) -> BResult<HashSet<(String, u64)>> {
        let hosts = self.hosts()?;
        let mut out: HashSet<(String, u64)> = hosts.slots.iter().map(|r| (wkey(&r.3), r.1)).collect();
        for ((_, ph), tw) in &hosts.twins {
            out.extend(tw.iter().map(|(w, _)| (wkey(w), *ph)));
        }
        Ok(out)
    }

    /// *wad*'ın ya da dil temel WAD'ının bir BIN'inin *ph* dosyasına verdiği ad.
    fn game_name(&mut self, wad: &Path, ph: u64) -> BResult<Option<String>> {
        if self.b.is_global(wad) {
            return Ok(None);
        }
        for w in [Some(wad.to_path_buf()), self.b.base_wad(wad)].into_iter().flatten() {
            if let Some(refs) = bin_index(self.b, &w)?.get(&ph) {
                if let Some(r) = refs.first() {
                    return Ok(Some(r.1.clone()));
                }
            }
        }
        Ok(None)
    }

    /// Paketin değiştirdiği kostüm BIN'lerinin oyundaki sürümlerinin
    /// adlandırdığı, kendi sürümlerinin adlandırmadığı slotlar: kostümü
    /// oynanırken onları hiçbir şey yüklemez. Yanında, sürümlerinin ulaşmadığı
    /// ses bankı slotları (öteki kostümlerin bankları), yalnız bankları için.
    fn freed_slots(&mut self, modm: &HashMap<u64, Arc<Vec<u8>>>, follow: &HashMap<u64, u64>, champions: &BTreeSet<String>) -> BResult<(Vec<Row>, Vec<Row>)> {
        let mut out: Vec<Row> = Vec::new();
        let mut lent: Vec<Row> = Vec::new();
        let check = checker(self.b.cancelled.clone());
        for (champion, wads) in self.b.champion_wads(champions) {
            let roots: Vec<u64> = (0..256).map(|n| path_hash(&format!("data/characters/{champion}/skins/skin{n}.bin"))).filter(|h| modm.contains_key(h)).collect();
            if roots.is_empty() {
                if !modm.values().any(|d| head4(d) == b"BKHD") {
                    continue;
                }
                let mut named: HashMap<u64, String> = HashMap::new();
                let mut ref_bins: HashMap<u64, HashSet<u64>> = HashMap::new();
                for w in &wads {
                    let idx = bin_index(self.b, w)?;
                    for (ph, refs) in idx.iter() {
                        if let Some(r) = refs.first() {
                            named.entry(*ph).or_insert_with(|| r.1.clone());
                        }
                        ref_bins.entry(*ph).or_default().extend(refs.iter().map(|(b, _)| *b));
                    }
                }
                let mut keep_bins: HashSet<u64> = [
                    path_hash(&format!("data/characters/{champion}/skins/skin0.bin")),
                    path_hash(&format!("data/characters/{champion}/{champion}.bin")),
                ]
                .into();
                let mut mod_refs: HashSet<u64> = HashSet::new();
                for d in modm.values() {
                    if head4(d) != b"PROP" {
                        continue;
                    }
                    mod_refs.extend(prop_strings(d).into_iter().map(|(h, _)| h));
                    if let Ok(pb) = PropBin::parse(d) {
                        mod_refs.extend(pb.dependencies.iter().map(|dep| path_hash(&from_latin1(dep))));
                    }
                }
                for (ph, d) in modm {
                    if head4(d) == b"BKHD" {
                        if let Some(bins) = ref_bins.get(ph) {
                            keep_bins.extend(bins.iter().copied());
                        }
                    }
                }
                for w in &wads {
                    let (_, shared) = self.b.slots(w)?;
                    let ordered = self.b.ordered(w)?;
                    let known: HashSet<u64> = ordered.iter().map(|(ph, _)| *ph).collect();
                    let mut u64_mod_refs: HashSet<u64> = HashSet::new();
                    for d in modm.values() {
                        if head4(d) == b"PROP" {
                            u64_mod_refs.extend(hash_offsets(d, &known).into_iter().map(|(_, h)| h));
                        }
                    }
                    for (ph, e) in ordered.iter() {
                        let Some(name) = named.get(ph) else { continue };
                        let low = name.to_lowercase();
                        if !BANK_KINDS.iter().any(|k| low.ends_with(k))
                            || ref_bins.get(ph).is_some_and(|bins| bins.iter().any(|b| keep_bins.contains(b)))
                            || mod_refs.contains(ph)
                            || u64_mod_refs.contains(ph)
                            || modm.contains_key(ph)
                            || e.dup != 0
                            || shared.contains(&e.off)
                            || !matches!(e.kind, 0 | 3)
                            || self.used_slots.contains(&(wkey(w), *ph))
                        {
                            continue;
                        }
                        lent.push((name.clone(), *ph, *e, w.clone()));
                    }
                }
                continue;
            }
            let mut scan = wads.clone();
            scan.push(self.b.global_wad.clone());
            let mut tocs: Vec<(PathBuf, Arc<Toc>)> = Vec::new();
            for w in &scan {
                tocs.push((w.clone(), self.b.slots(w)?.0));
            }
            let mut known: HashSet<u64> = modm.keys().copied().collect();
            for (_, t) in &tocs {
                known.extend(t.keys());
            }
            let mut game_bins: HashMap<u64, Option<Arc<Vec<u8>>>> = HashMap::new();
            let mut game_bin = |ph: u64| -> BResult<Option<Arc<Vec<u8>>>> {
                if let Some(v) = game_bins.get(&ph) {
                    return Ok(v.clone());
                }
                let mut v = None;
                for (w, toc) in &tocs {
                    let Some(e) = toc.get(&ph) else { continue };
                    if e.kind == 3 && e.usz <= MAX_SCANNED_BIN {
                        let chunk = read_at(w, e.off, e.csz)?;
                        if starts_with(&chunk, 4) == b"PROP" && !holds_patch(&chunk) {
                            v = decompress(&chunk).ok().map(Arc::new);
                        }
                    }
                    break;
                }
                game_bins.insert(ph, v.clone());
                Ok(v)
            };
            let (before, names) = reach(&roots, &mut game_bin, &known, &HashMap::new(), &check)?;
            let mut mod_bin = |ph: u64| -> BResult<Option<Arc<Vec<u8>>>> {
                match modm.get(&ph) {
                    Some(d) => Ok((head4(d) == b"PROP").then(|| d.clone())),
                    None => game_bin(ph),
                }
            };
            let (after, _) = reach(&roots, &mut mod_bin, &known, follow, &check)?;
            let mut gone: Vec<u64> = before.difference(&after).copied().collect();
            gone.sort_unstable();
            for w in &wads {
                let (toc, shared) = self.b.slots(w)?;
                for ph in &gone {
                    let (Some(e), Some(name)) = (toc.get(ph), names.get(ph)) else { continue };
                    if name.to_lowercase().ends_with(".bin")
                        || modm.contains_key(ph)
                        || e.dup != 0
                        || shared.contains(&e.off)
                        || !matches!(e.kind, 0 | 3)
                        || self.used_slots.contains(&(wkey(w), *ph))
                    {
                        continue;
                    }
                    out.push((name.clone(), *ph, *e, w.clone()));
                }
            }
            // Öteki kostümlerin bankları: şampiyonun BIN'lerinin adlandırdığı, sürümlerinin hiçbirinin ulaşmadığı
            let mut named: HashMap<u64, String> = HashMap::new();
            for w in &wads {
                let idx = bin_index(self.b, w)?;
                for (ph, refs) in idx.iter() {
                    if let Some(r) = refs.first() {
                        named.entry(*ph).or_insert_with(|| r.1.clone());
                    }
                }
            }
            let freed_here: HashSet<(String, u64)> = out.iter().map(|r| (wkey(&r.3), r.1)).collect();
            for w in &wads {
                let (_, shared) = self.b.slots(w)?;
                let ordered = self.b.ordered(w)?;
                for (ph, e) in ordered.iter() {
                    let Some(name) = named.get(ph) else { continue };
                    let low = name.to_lowercase();
                    if !BANK_KINDS.iter().any(|k| low.ends_with(k))
                        || after.contains(ph)
                        || modm.contains_key(ph)
                        || freed_here.contains(&(wkey(w), *ph))
                        || e.dup != 0
                        || shared.contains(&e.off)
                        || !matches!(e.kind, 0 | 3)
                        || self.used_slots.contains(&(wkey(w), *ph))
                    {
                        continue;
                    }
                    lent.push((name.clone(), *ph, *e, w.clone()));
                }
            }
        }
        Ok((out, lent))
    }

    fn shared_by_all(&self, located: &[(ModFile, PathBuf, Entry)], targets: &HashMap<String, (Arc<Toc>, Arc<HashSet<u64>>)>, blocked: &HashSet<(String, u64)>) -> HashSet<(String, u64)> {
        let mine: HashMap<(String, u64), &Arc<Vec<u8>>> = located.iter().map(|(f, w, _)| ((wkey(w), f.ph), &f.data)).collect();
        let mut sharers: HashMap<(String, u64), Vec<u64>> = HashMap::new();
        let mut free = HashSet::new();
        for (f, wad, slot) in located {
            let key = (wkey(wad), f.ph);
            if !blocked.contains(&key) || slot.kind != 3 {
                continue;
            }
            let (toc, shared) = &targets[&key.0];
            if !shared.contains(&slot.off) {
                continue;
            }
            let at = (key.0.clone(), slot.off);
            let s = sharers.entry(at.clone()).or_insert_with(|| toc.iter().filter(|(_, e)| e.off == slot.off).map(|(p, _)| *p).collect());
            if s.iter().all(|ph| mine.get(&(at.0.clone(), *ph)).is_some_and(|d| ***d == **f.data)) {
                free.insert(key);
            }
        }
        free
    }

    /// Sıkıştırılmamış saklanan her doku, oyunun o yoldaki kendisini sakladığı
    /// gibi (DXT5) yazılır: kendi slotunu tam doldurur.
    fn in_the_games_format(&self, located: Vec<(ModFile, PathBuf, Entry)>) -> BResult<Vec<(ModFile, PathBuf, Entry)>> {
        let mut out = Vec::with_capacity(located.len());
        for (f, wad, slot) in located {
            let info = if f.data.len() > slot.usz && slot.kind == 3 { tex_info(&f.data) } else { None };
            if let Some((w, h, TEX_BGRA8, false)) = info {
                self.check()?;
                let own = read_at(&wad, slot.off, slot.csz).map(|c| starts_with(&c, TEX_HEADER)).unwrap_or_default();
                if tex_info(&own) == Some((w, h, TEX_DXT5, false)) {
                    if let Some(smaller) = bgra_tex_as_dxt5(&f.data, Some(&own)) {
                        if smaller.len() == slot.usz {
                            out.push((ModFile { data: Arc::new(smaller), ..f }, wad, slot));
                            continue;
                        }
                    }
                }
            }
            out.push((f, wad, slot));
        }
        Ok(out)
    }

    /// *files*, paketin oyun verisi düzenlemelerinin değiştirdiği BIN'lerle: paketin
    /// kendi kopyası varsa o, yoksa oyununki. Haritanın ana BIN'i kurucununkine
    /// gider (map_bin): kostümler de onu düzenler. *which*: yalnız paketin kendi
    /// dosyaları (Own) ya da yalnız taşımadığı oyun BIN'leri (Game).
    pub(super) fn apply_gamedata(&mut self, path: &Path, files: Vec<ModFile>, which: Which) -> BResult<Vec<ModFile>> {
        use super::gamedata::{apply_edits, entry_hash, read_declarations, Lit};
        let modules = match read_declarations(path) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("[WADALIGN] {}: oyun verisi okunamadı ({e}): uygulanmadı", self.label);
                return Ok(files);
            }
        };
        if modules.is_empty() {
            return Ok(files);
        }
        let own: HashSet<(String, u64)> = files.iter().map(|f| (f.wad.to_lowercase(), f.ph)).collect();
        let mut mod_wads: Vec<PathBuf> = Vec::new();
        for f in &files {
            if let Some(w) = self.b.game_wad(&f.wad) {
                if !mod_wads.contains(&w) {
                    mod_wads.push(w);
                }
            }
        }
        let index = self.b.game_index();
        let reader = self.b.game_reader();
        // Her BIN'in düzenlemeleri, sırasıyla: (oyun WAD'ı, parça) -> [(nerede, düzenleme)]
        let mut jobs: Vec<((PathBuf, u64), Vec<(String, Lit)>)> = Vec::new();
        fn push(jobs: &mut Vec<((PathBuf, u64), Vec<(String, Lit)>)>, key: (PathBuf, u64), items: Vec<(String, Lit)>) {
            match jobs.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => v.extend(items),
                None => jobs.push((key, items)),
            }
        }
        for m in &modules {
            self.b.check()?;
            if m.target.is_some() {
                let ph = m.target_hash();
                let mut holders = Vec::new();
                for w in &mod_wads {
                    if self.b.slots(w).is_ok_and(|s| s.0.contains_key(&ph)) {
                        holders.push(w.clone());
                    }
                }
                if holders.is_empty() {
                    // Onu tutan ilk oyun WAD'ı
                    for w in index.wads() {
                        if self.b.slots(&w).is_ok_and(|s| s.0.contains_key(&ph)) {
                            holders.push(w);
                            break;
                        }
                    }
                }
                if holders.is_empty() {
                    eprintln!("[WADALIGN] {}: oyun verisi {}: oyunda {} yok", self.label, m.label(), m.target.as_deref().unwrap_or(""));
                    continue;
                }
                for w in holders {
                    push(&mut jobs, (w, ph), m.edits.iter().map(|b| (m.label(), b.clone())).collect());
                }
            } else {
                for (name, body) in m.entries.iter().flatten() {
                    let declaring = index.declaring(entry_hash(name), &mod_wads);
                    if declaring.is_empty() {
                        eprintln!("[WADALIGN] {}: oyun verisi {}: {name} nesnesini bildiren BIN yok", self.label, m.label());
                    }
                    for key in declaring {
                        push(&mut jobs, key, vec![(m.label(), Lit::Map(vec![(name.clone(), body.clone())]))]);
                    }
                }
            }
        }
        let mut out = files;
        for ((wad, ph), bodies) in jobs {
            self.b.check()?;
            let wname = file_name(&wad);
            let mine = own.contains(&(wname.to_lowercase(), ph));
            if (which == Which::Own && !mine) || (which == Which::Game && mine) {
                continue;
            }
            let at = out.iter().position(|f| f.wad.to_lowercase() == wname.to_lowercase() && f.ph == ph);
            let active = self.is_map_bin(&wad, ph);
            let base: Vec<u8> = if let Some(i) = at.filter(|_| mine) {
                out[i].data.to_vec()
            } else if active && self.map_bin.is_some() {
                self.map_bin.as_ref().unwrap().current.clone()
            } else {
                match reader.lock().unwrap_or_else(|e| e.into_inner()).read_bin(&wad, ph) {
                    Some(b) => b,
                    None => {
                        eprintln!("[WADALIGN] {}: oyun verisi: {wname} {ph:#018x} okunamadı ya da yama taşıyor: uygulanmadı", self.label);
                        continue;
                    }
                }
            };
            let first: Vec<PathBuf> = std::iter::once(wad.clone()).chain(mod_wads.iter().cloned()).collect();
            let r = reader.clone();
            let mut read_entry = |h: u32| r.lock().unwrap_or_else(|e| e.into_inner()).entry(h, &first);
            let (edited, report) = match apply_edits(&base, &bodies, &mut read_entry) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[WADALIGN] {}: oyun verisi: {wname} {ph:#018x} okunamadı ({e}): uygulanmadı", self.label);
                    continue;
                }
            };
            for s in report.skipped.iter().take(20) {
                eprintln!("[WADALIGN] {}: oyun verisi {s}", self.label);
            }
            if report.skipped.len() > 20 {
                eprintln!("[WADALIGN] {}: oyun verisi: {} düzenleme daha atlandı", self.label, report.skipped.len() - 20);
            }
            if edited == base {
                continue;
            }
            eprintln!(
                "[WADALIGN] {}: oyun verisi {wname} {ph:#018x} düzenledi: {} özellik, {} bağ, {} nesne",
                self.label, report.properties, report.links, report.objects
            );
            if active && !mine {
                self.set_map_bin(&wad, ph, edited)?;
            } else {
                if let Some(i) = at.filter(|_| mine) {
                    out.remove(i);
                }
                out.push(ModFile { wad: wname, ph, data: Arc::new(edited) });
            }
        }
        Ok(out)
    }

    fn is_map_bin(&self, wad: &Path, ph: u64) -> bool {
        let Some(m) = self.b.map_id else { return false };
        ph == path_hash(&format!("data/maps/shipping/map{m}/map{m}.bin")) && file_name(wad).to_lowercase() == format!("map{m}.wad.client")
    }

    fn set_map_bin(&mut self, wad: &Path, ph: u64, data: Vec<u8>) -> BResult<()> {
        if self.map_bin.is_none() {
            let slot = self.b.slots(wad)?.0[&ph];
            let game = decompress(&read_at(wad, slot.off, slot.csz)?)?;
            self.map_bin = Some(MapBin { wad: wad.to_path_buf(), slot, game: game.clone(), current: game });
        }
        self.map_bin.as_mut().unwrap().current = data;
        self.map_rebuilt = true;
        Ok(())
    }

    // -- mod

    pub fn place(&mut self, files: Vec<ModFile>) -> BResult<()> {
        let mut targets: HashMap<String, (Arc<Toc>, Arc<HashSet<u64>>)> = HashMap::new();
        let mut target_order: Vec<PathBuf> = Vec::new();
        let mut located: Vec<(ModFile, PathBuf, Entry)> = Vec::new();
        let mut new: Vec<ModFile> = Vec::new();
        let mut blocked: HashSet<(String, u64)> = HashSet::new();
        let mut champions: BTreeSet<String> = BTreeSet::new();
        let mut other_maps = 0;
        for f in &files {
            let Some(mut wad) = self.b.game_wad(&f.wad) else {
                eprintln!("[WADALIGN] {}: oyunda {} yok: dosyaları dışarıda", self.label, f.wad);
                continue;
            };
            if let Some(m) = map_wad_match(&file_name(&wad)) {
                if self.b.map_id.is_some_and(|id| id != m) {
                    other_maps += 1;
                    continue;
                }
            }
            if in_champions(&wad) {
                champions.insert(stem_lower(&wad));
            }
            if !targets.contains_key(&wkey(&wad)) {
                targets.insert(wkey(&wad), self.b.slots(&wad)?);
                target_order.push(wad.clone());
            }
            let mut slot = targets[&wkey(&wad)].0.get(&f.ph).copied();
            if slot.is_none() {
                // Oyun bu yolu şampiyonun (ya da haritanın) başka bir WAD'ında tutuyor olabilir
                for other in self.b.sibling_wads(&wad) {
                    let s = self.b.slots(&other)?;
                    if let Some(e) = s.0.get(&f.ph).copied() {
                        if !targets.contains_key(&wkey(&other)) {
                            targets.insert(wkey(&other), s);
                            target_order.push(other.clone());
                        }
                        wad = other;
                        slot = Some(e);
                        break;
                    }
                }
            }
            let Some(slot) = slot else {
                new.push(f.clone());
                continue;
            };
            let shared = &targets[&wkey(&wad)].1;
            if slot.dup != 0 || shared.contains(&slot.off) || slot.kind != 3 {
                if head4(&f.data) == b"PROP" {
                    new.push(f.clone());
                    continue;
                }
                blocked.insert((wkey(&wad), f.ph));
            }
            located.push((f.clone(), wad, slot));
        }
        let by_all = self.shared_by_all(&located, &targets, &blocked);
        blocked.retain(|k| !by_all.contains(k));
        let located = self.in_the_games_format(located)?;
        let same = self.same_as_own(&located)?;
        let located: Vec<(ModFile, PathBuf, Entry)> = located.into_iter().filter(|(f, w, _)| !same.contains(&(wkey(w), f.ph))).collect();
        self.side = if champions.is_empty() { 1 } else { 0 };
        if located.is_empty() && new.is_empty() {
            if self.map_rebuilt || other_maps > 0 {
                return Ok(());
            }
            return Err(BuildError::Other("none of its files can be placed in this game".into()));
        }

        let bins: Vec<(ModFile, PathBuf, Entry)> = located.iter().filter(|(f, _, _)| head4(&f.data) == b"PROP").cloned().collect();
        let others: Vec<(ModFile, PathBuf, Entry)> = located.iter().filter(|(f, _, _)| head4(&f.data) != b"PROP").cloned().collect();

        let mut redirects: HashMap<u64, String> = HashMap::new();
        let mut mod_names: HashMap<u64, String> = HashMap::new();
        let mod_bins: Vec<Arc<Vec<u8>>> =
            bins.iter().map(|(f, _, _)| f.data.clone()).chain(new.iter().filter(|f| head4(&f.data) == b"PROP").map(|f| f.data.clone())).collect();
        for data in &mod_bins {
            self.check()?;
            mod_names.extend(prop_strings(data));
        }
        let borrowed = self.borrowed_from_game(&mod_names, &files, &target_order)?;
        new.extend(borrowed);

        // Yeni bir yoldaki, bir oyun dosyasının kopyası olan dosya: onu
        // adlandıran BIN'ler oyunun kendi kopyasına çevrilir, slot almaz
        let mut follow: HashMap<u64, u64> = HashMap::new();
        let copy_wads = self.copy_wads(&target_order, &champions);
        let mine: HashSet<(String, u64)> = located.iter().map(|(f, w, _)| (wkey(w), f.ph)).collect();
        let copies = self.game_copies(&new, &copy_wads, &mine)?;
        let mut kept_new = Vec::new();
        for f in new {
            let Some((wad, game_ph)) = copies.get(&f.ph).cloned() else {
                kept_new.push(f);
                continue;
            };
            let name = match self.game_name(&wad, game_ph)? {
                Some(n) => n,
                None if mod_names.contains_key(&f.ph) => {
                    kept_new.push(f);
                    continue;
                }
                None => format!("#{game_ph:016x}.{}", ext_of_magic(&f.data)),
            };
            self.reserve(&wad, game_ph);
            redirects.insert(f.ph, name);
            follow.insert(f.ph, game_ph);
        }
        let new: Vec<ModFile> = kept_new.into_iter().map(as_dds).collect();
        if !follow.is_empty() {
            eprintln!("[WADALIGN] {}: {} dosyası oyununkilerin kopyası: oyunun kendisine çevrildi", self.label, follow.len());
        }
        let others: Vec<(ModFile, PathBuf, Entry)> =
            others.into_iter().map(|(f, w, s)| (if fills_its_slot(&f, &s) { f } else { as_dds(f) }, w, s)).collect();

        // Değiştirdiği kostümlerin artık adlandırmadığı dosyaların slotları
        let modm: HashMap<u64, Arc<Vec<u8>>> = new.iter().map(|f| (f.ph, f.data.clone())).chain(located.iter().map(|(f, _, _)| (f.ph, f.data.clone()))).collect();
        let (freed, lent) = self.freed_slots(&modm, &follow, &champions)?;
        self.lent_banks = lent;
        if !freed.is_empty() {
            let mb: f64 = freed.iter().map(|r| r.2.usz as f64).sum::<f64>() / 1e6;
            eprintln!("[WADALIGN] {}: kostümlerinin artık kullanmadığı {} slot ({mb:.1} MB) önce onun dosyalarını alır", self.label, freed.len());
            self.pool = Some(Arc::new(self.b.host_pool()?.with_slots(freed, None, false)));
        }

        // Bir BIN'in metinle değil özetle (dosya değeri) adlandırdığı dosyalar
        let unnamed: HashMap<u64, &ModFile> =
            new.iter().chain(others.iter().map(|(f, _, _)| f)).filter(|f| !mod_names.contains_key(&f.ph)).map(|f| (f.ph, f)).collect();
        let unnamed_hashes: HashSet<u64> = unnamed.keys().copied().collect();
        for data in &mod_bins {
            for (_, h) in hash_offsets(data, &unnamed_hashes) {
                mod_names.insert(h, format!("#{h:016x}.{}", ext_of_magic(&unnamed[&h].data)));
            }
        }

        // Diğer dosyalar: aynı baytlar bir kez yazılır
        let mut group_at: HashMap<[u8; 32], usize> = HashMap::new();
        let mut groups: Vec<Vec<(ModFile, PathBuf, Entry)>> = Vec::new();
        for item in others {
            let k = sha256(&item.0.data);
            match group_at.get(&k) {
                Some(&i) => groups[i].push(item),
                None => {
                    group_at.insert(k, groups.len());
                    groups.push(vec![item]);
                }
            }
        }
        let mut game_refs: BTreeSet<(String, u64)> = BTreeSet::new();
        let mut to_host: Vec<(Arc<Vec<u8>>, Vec<Moved>)> = Vec::new();
        let mut written_at: HashMap<(String, u64), Arc<Vec<u8>>> = HashMap::new();
        let mut unplaced = 0usize;
        let firsts: Vec<ModFile> = groups.iter().map(|g| g[0].0.clone()).collect();
        let replaced_copies = self.game_copies(&firsts, &copy_wads, &mine)?;
        let lendable = self.lendable()?;
        for group in groups {
            self.check()?;
            let data = group[0].0.data.clone();
            let mut named: Vec<(Option<String>, ModFile, PathBuf, Entry, Vec<(PathBuf, u64, String)>)> = Vec::new();
            for (f, wad, slot) in group {
                let refs = self.names_of(&wad, f.ph)?;
                let name = refs.first().map(|r| r.2.clone()).or_else(|| mod_names.get(&f.ph).cloned());
                named.push((name, f, wad, slot, refs));
            }
            // Hiçbir şeyin adlandırmadığı dosya kendi yolunda kalır ya da dışarıda
            for (name, f, wad, slot, _) in &named {
                if name.is_some() {
                    continue;
                }
                if self.in_place(f, wad, slot, false, None, &blocked, &targets, &mut written_at)?
                    || self.in_place(f, wad, slot, true, None, &blocked, &targets, &mut written_at)?
                {
                    continue;
                }
                let mut done = false;
                for (t, w, h) in smaller_textures(&data) {
                    if self.in_place(f, wad, slot, false, Some(&t), &blocked, &targets, &mut written_at)? {
                        eprintln!("[WADALIGN] {}: doku {:#018x} slotuna sığmadı: {w}x{h} yazıldı", self.label, f.ph);
                        done = true;
                        break;
                    }
                }
                if !done {
                    unplaced += 1;
                }
            }
            let moved: Vec<Moved> = named.into_iter().filter_map(|(n, f, w, s, r)| n.map(|n| (n, f, w, s, r))).collect();
            if moved.is_empty() {
                continue;
            }
            if let Some((cw, cph)) = replaced_copies.get(&moved[0].1.ph).cloned() {
                if let Some(copy_name) = self.game_name(&cw, cph)? {
                    if !self.used_slots.contains(&(wkey(&cw), cph)) {
                        self.reserve(&cw, cph);
                        for (_, f, _, _, refs) in &moved {
                            redirects.insert(f.ph, copy_name.clone());
                            game_refs.extend(refs.iter().map(|r| (r.0.to_string_lossy().to_string(), r.1)));
                        }
                        eprintln!("[WADALIGN] {}: {} dosyası oyunun {copy_name} dosyası: oraya çevrildi", self.label, moved.len());
                        continue;
                    }
                }
            }
            // Baytları bir kez, kendi slotlarından tutan en küçüğüne; yoksa ödünç bir slota
            let mut order: Vec<usize> = (0..moved.len()).collect();
            order.sort_by_key(|&i| (lendable.contains(&(wkey(&moved[i].2), moved[i].1.ph)), moved[i].3.csz, moved[i].0.len()));
            let mut home: Option<(String, u64)> = None;
            for i in order {
                let (name, f, wad, slot, _) = &moved[i];
                if self.in_place(f, wad, slot, false, None, &blocked, &targets, &mut written_at)? {
                    home = Some((name.clone(), f.ph));
                    break;
                }
            }
            let Some(home) = home else {
                let d = if head4(&data) == b"TEX\0" { tex_as_dds(&data).map(Arc::new).unwrap_or(data) } else { data };
                to_host.push((d, moved));
                continue;
            };
            for (_, f, _, _, refs) in &moved {
                if f.ph != home.1 {
                    redirects.insert(f.ph, home.0.clone());
                    game_refs.extend(refs.iter().map(|r| (r.0.to_string_lossy().to_string(), r.1)));
                }
            }
        }
        if unplaced > 0 {
            eprintln!("[WADALIGN] {}: hiçbir şeyin adlandırmadığı, slotuna sığmayan {unplaced} dosya dışarıda", self.label);
        }

        // Oyunun sahip olmadığı yollardaki dosyalar: ödünç slotlara, BIN'leri oraya çevrilir
        let mut ng_at: HashMap<[u8; 32], usize> = HashMap::new();
        let mut new_groups: Vec<Vec<ModFile>> = Vec::new();
        for f in &new {
            let k = sha256(&f.data);
            match ng_at.get(&k) {
                Some(&i) => new_groups[i].push(f.clone()),
                None => {
                    ng_at.insert(k, new_groups.len());
                    new_groups.push(vec![f.clone()]);
                }
            }
        }
        let new_bins: Vec<Vec<ModFile>> = new_groups.iter().filter(|g| head4(&g[0].data) == b"PROP").cloned().collect();
        self.measure(
            new_groups
                .iter()
                .filter(|g| head4(&g[0].data) != b"PROP" && g.iter().any(|f| mod_names.contains_key(&f.ph)))
                .map(|g| g[0].data.clone())
                .collect(),
        );
        let mut unnamed_count = 0usize;
        let mut hosting: Vec<(Arc<Vec<u8>>, Option<Vec<ModFile>>, Option<Vec<Moved>>)> = new_groups
            .into_iter()
            .filter(|g| head4(&g[0].data) != b"PROP")
            .map(|g| (g[0].data.clone(), Some(g), None))
            .chain(to_host.into_iter().map(|(d, m)| (d, None, Some(m))))
            .collect();
        hosting.sort_by_key(|h| host_order(&h.0));
        for (data, group, moved) in hosting {
            self.check()?;
            if let Some(moved) = moved {
                let first = moved[0].0.clone();
                let mut host = self.host_file(&data, "mod|file", &first, None)?;
                if host.is_none() {
                    host = self.host_smaller(&data, "mod|file", &first, None)?;
                }
                let Some(host) = host else {
                    eprintln!("[WADALIGN] {}: {first} ({} B) dışarıda kaldı: hiçbir slot tutmuyor", self.label, data.len());
                    continue;
                };
                for (_, f, _, _, refs) in &moved {
                    redirects.insert(f.ph, host.clone());
                    game_refs.extend(refs.iter().map(|r| (r.0.to_string_lossy().to_string(), r.1)));
                }
                continue;
            }
            let group = group.unwrap();
            let names: Vec<Option<String>> = group.iter().map(|f| mod_names.get(&f.ph).cloned()).collect();
            let Some(first) = names.iter().flatten().next().cloned() else {
                unnamed_count += group.len();
                continue;
            };
            let ext = first.rsplit('.').next().unwrap_or("").to_lowercase();
            let mut host = self.host_file(&data, "mod|new", &first, Some(&ext))?;
            if host.is_none() {
                host = self.host_smaller(&data, "mod|new", &first, Some(&ext))?;
            }
            let Some(host) = host else {
                eprintln!("[WADALIGN] {}: {first} ({} B) dışarıda kaldı: hiçbir slot tutmuyor", self.label, data.len());
                continue;
            };
            for (f, n) in group.iter().zip(&names) {
                if n.is_some() {
                    redirects.insert(f.ph, host.clone());
                }
            }
        }
        for group in new_bins {
            self.check()?;
            let names: Vec<Option<String>> = group.iter().map(|f| mod_names.get(&f.ph).cloned()).collect();
            let Some(first) = names.iter().flatten().next().cloned() else {
                unnamed_count += group.len();
                continue;
            };
            let data = Arc::new(repointed(&group[0].data, &redirects)?);
            let ext = first.rsplit('.').next().unwrap_or("").to_lowercase();
            let Some(host) = self.host_file(&data, "mod|new", &first, Some(&ext))? else {
                eprintln!("[WADALIGN] {}: {first} ({} B) dışarıda kaldı: hiçbir slot tutmuyor", self.label, data.len());
                continue;
            };
            for (f, n) in group.iter().zip(&names) {
                if n.is_some() {
                    redirects.insert(f.ph, host.clone());
                }
            }
        }
        if unnamed_count > 0 {
            eprintln!("[WADALIGN] {}: hiçbir şeyin adlandırmadığı {unnamed_count} yeni dosya dışarıda", self.label);
        }

        // Paketin BIN'leri, taşınan dosyalara çevrilmiş
        let mut replaced: HashSet<(String, u64)> = HashSet::new();
        for (f, wad, slot) in &bins {
            let data = repointed(&f.data, &redirects)?;
            self.place_bin(wad, f.ph, slot, &data)?;
            replaced.insert((wkey(wad), f.ph));
        }
        // Taşınan bir dosyayı adlandıran oyun BIN'leri
        if !redirects.is_empty() {
            for (wad_s, bin_ph) in game_refs {
                let wad = PathBuf::from(&wad_s);
                if replaced.contains(&(wkey(&wad), bin_ph)) {
                    continue;
                }
                let slot = self.b.slots(&wad)?.0[&bin_ph];
                let original = match (&self.map_bin, self.is_map_bin(&wad, bin_ph)) {
                    (Some(mb), true) => mb.current.clone(),
                    _ => decompress(&read_at(&wad, slot.off, slot.csz)?)?,
                };
                let data = repointed(&original, &redirects)?;
                if data == original {
                    continue;
                }
                if self.is_map_bin(&wad, bin_ph) {
                    self.set_map_bin(&wad, bin_ph, data)?;
                } else {
                    self.place_bin(&wad, bin_ph, &slot, &data)?;
                }
                replaced.insert((wkey(&wad), bin_ph));
            }
        }
        self.finish()?;
        if self.chunks.is_empty() && !self.map_rebuilt {
            let own: HashSet<(String, u64)> = located.iter().map(|(f, w, _)| (wkey(w), f.ph)).collect();
            if !own.is_empty() && new.is_empty() && own.is_subset(&self.held_by_others) {
                return Err(BuildError::Other("the packages placed before it change all of its files".into()));
            }
            return Err(BuildError::Other("none of its files could be placed".into()));
        }
        eprintln!("[WADALIGN] {} yerleşti: {} slot, {} dosya taşındı", self.label, self.chunks.len(), redirects.len());
        Ok(())
    }

    /// *wad*'ın ve dil temel WAD'ının *ph*'yi adlandıran oyun BIN'leri.
    fn names_of(&mut self, wad: &Path, ph: u64) -> BResult<Vec<(PathBuf, u64, String)>> {
        let mut refs: Vec<(PathBuf, u64, String)> =
            bin_index(self.b, wad)?.get(&ph).into_iter().flatten().map(|(b, s)| (wad.to_path_buf(), *b, s.clone())).collect();
        if let Some(base) = self.b.base_wad(wad) {
            if wkey(&base) != wkey(wad) {
                refs.extend(bin_index(self.b, &base)?.get(&ph).into_iter().flatten().map(|(b, s)| (base.clone(), *b, s.clone())));
            }
        }
        Ok(refs)
    }

    #[allow(clippy::too_many_arguments)]
    fn in_place(
        &mut self,
        f: &ModFile,
        wad: &Path,
        slot: &Entry,
        thorough: bool,
        payload: Option<&[u8]>,
        blocked: &HashSet<(String, u64)>,
        targets: &HashMap<String, (Arc<Toc>, Arc<HashSet<u64>>)>,
        written_at: &mut HashMap<(String, u64), Arc<Vec<u8>>>,
    ) -> BResult<bool> {
        let data_here: &[u8] = payload.unwrap_or(&f.data);
        let k = (wkey(wad), f.ph);
        if blocked.contains(&k) {
            // Sıkıştırılmamış saklanan (ses paketi, ses bankı), başkasıyla paylaşılmayan: olduğu gibi
            if slot.kind != 0 || slot.dup != 0 || targets.get(&k.0).is_some_and(|t| t.1.contains(&slot.off)) {
                return Ok(false);
            }
            if !self.take(wad, f.ph) {
                return Ok(false);
            }
            return match self.write(wad, slot, data_here, &format!("mod|file|{}", f.ph), 100, false) {
                Ok(()) => Ok(true),
                Err(e) if misfit(&e) => {
                    self.used_slots.remove(&k);
                    Ok(false)
                }
                Err(e) => Err(e),
            };
        }
        let at = (k.0.clone(), slot.off);
        if written_at.get(&at).is_some_and(|d| **d == *data_here) {
            return Ok(self.take(wad, f.ph));
        }
        if Self::fits(slot, data_here) && self.take(wad, f.ph) {
            match self.write(wad, slot, data_here, &format!("mod|file|{}", f.ph), 100, thorough) {
                Ok(()) => {
                    written_at.insert(at, Arc::new(data_here.to_vec()));
                    return Ok(true);
                }
                Err(e) if misfit(&e) => {
                    self.used_slots.remove(&k);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    }
}

fn read_file(wad: &Path, ph: u64) -> Option<Vec<u8>> {
    let e = *cached_toc(wad).ok()?.get(&ph)?;
    let raw = read_at(wad, e.off, e.csz).ok()?;
    match e.kind {
        3 | 4 => (!holds_patch(&raw)).then(|| decompress(&raw).ok()).flatten(),
        0 => Some(raw),
        _ => None,
    }
}

/// *roots*'tan bir BIN grafiğinin ulaştığı yol özetleri (bağlar, yol dizgileri,
/// *known*'daki dosya özetleri), her biri önce *follow*'dan; dizgilerin verdiği adlarla.
fn reach(
    roots: &[u64],
    read: &mut dyn FnMut(u64) -> BResult<Option<Arc<Vec<u8>>>>,
    known: &HashSet<u64>,
    follow: &HashMap<u64, u64>,
    check: &dyn Fn() -> BResult<()>,
) -> BResult<(HashSet<u64>, HashMap<u64, String>)> {
    let mut seen = HashSet::new();
    let mut names: HashMap<u64, String> = HashMap::new();
    let mut todo: Vec<u64> = roots.to_vec();
    while let Some(ph) = todo.pop() {
        let ph = *follow.get(&ph).unwrap_or(&ph);
        if !seen.insert(ph) {
            continue;
        }
        let Some(data) = read(ph)? else { continue };
        check()?;
        let links: Vec<String> = PropBin::parse(&data).map(|p| p.dependencies.iter().map(|d| from_latin1(d)).collect()).unwrap_or_default();
        for text in links.into_iter().chain(path_strings(&data).iter().map(|(_, t)| t.clone())) {
            let h = path_hash(&text);
            names.entry(h).or_insert(text);
            todo.push(h);
        }
        todo.extend(hash_offsets(&data, known).into_iter().map(|(_, h)| h));
    }
    Ok((seen, names))
}

fn repoint_value(v: &mut Value, strings: &HashMap<String, String>, files: &HashMap<u64, u64>) -> bool {
    match (&mut v.data, v.kind) {
        (Data::Raw(raw), STRING) => match strings.get(&from_latin1(raw).to_lowercase()) {
            Some(n) if !n.is_empty() => {
                *raw = super::propbin::latin1(n);
                true
            }
            _ => false,
        },
        (Data::Raw(raw), FILE) => match files.get(&u64::from_le_bytes(raw[..8].try_into().unwrap())) {
            Some(n) => {
                *raw = n.to_le_bytes().to_vec();
                true
            }
            None => false,
        },
        (Data::Items(_, items), _) => items.iter_mut().fold(false, |a, i| repoint_value(i, strings, files) | a),
        (Data::Pairs(_, _, pairs), MAP) => pairs.iter_mut().fold(false, |a, (k, i)| (repoint_value(k, strings, files) | repoint_value(i, strings, files)) | a),
        (Data::Struct(Some(s)), _) => s.fields.iter_mut().fold(false, |a, f| repoint_value(&mut f.value, strings, files) | a),
        _ => false,
    }
}

/// Taşınan dosyalara yaptığı göndermeleri yeni yerlerine çevrilmiş bir BIN:
/// yol dizgileri (her harf büyüklüğünde), dosya özetleri ve bağlar. Yalnız
/// birini tutan nesneler yeniden yazılır.
pub fn repointed(data: &[u8], redirects: &HashMap<u64, String>) -> BResult<Vec<u8>> {
    if redirects.is_empty() || head4(data) != b"PROP" {
        return Ok(data.to_vec());
    }
    let mut pb = PropBin::parse(data)?;
    let found = path_strings(data);
    let keys: HashSet<u64> = redirects.keys().copied().collect();
    let file_values = hash_offsets(data, &keys);
    let mut moved: HashSet<u64> = found.iter().map(|(_, t)| path_hash(t)).collect();
    moved.extend(file_values.iter().map(|(_, h)| *h));
    moved.extend(pb.dependencies.iter().map(|d| path_hash(&from_latin1(d))));
    if !moved.iter().any(|h| redirects.contains_key(h)) {
        return Ok(data.to_vec());
    }
    // Her nesnenin BIN'deki yeri
    let total: usize = pb.objects.iter().map(|o| o.len() + 4).sum();
    let mut starts = Vec::with_capacity(pb.objects.len());
    let mut pos = data.len() - total;
    for o in &pb.objects {
        starts.push(pos + 4);
        pos += 4 + o.len();
    }
    let object_of = |at: usize| -> Option<usize> { starts.partition_point(|&s| s <= at).checked_sub(1) };
    let mut hit: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut strings: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
    for (at, text) in found.iter() {
        let h = path_hash(text);
        if let Some(r) = redirects.get(&h).filter(|r| !r.starts_with('#')) {
            strings.insert(super::propbin::latin1(text).to_ascii_lowercase(), super::propbin::latin1(r));
            if let Some(i) = object_of(*at) {
                hit.entry(i).or_default().push(at - 2 - starts[i]);
            }
        }
    }
    let mut files: HashMap<u64, u64> = HashMap::new();
    for (at, h) in &file_values {
        files.insert(*h, target_hash(&redirects[h]));
        if let Some(i) = object_of(*at) {
            hit.entry(i).or_default().push(at - starts[i]);
        }
    }
    let mut changed = false;
    let deps: Vec<Vec<u8>> = pb
        .dependencies
        .iter()
        .map(|d| {
            let new = strings.get(&d.to_ascii_lowercase()).cloned().or_else(|| redirects.get(&path_hash(&from_latin1(d))).map(|r| super::propbin::latin1(r)));
            changed |= new.is_some();
            new.unwrap_or_else(|| d.clone())
        })
        .collect();
    pb.dependencies = deps;
    let str_text: HashMap<String, String> = strings.iter().map(|(k, v)| (from_latin1(k), from_latin1(v))).collect();
    for (i, mut targets) in hit {
        targets.sort_unstable();
        let blob = &pb.objects[i];
        let mut out = rewrite_paths(blob, &strings, &files, Some(&targets));
        if out.is_none() {
            // 8 baytlık özetler: tam okuma
            if let Ok(mut obj) = decode_object(pb.classes[i], blob) {
                let hits: Vec<bool> = obj.fields.iter_mut().map(|f| repoint_value(&mut f.value, &str_text, &files)).collect();
                if hits.iter().any(|h| *h) {
                    out = Some(encode_object(&obj)?);
                }
            }
        }
        if let Some(o) = out {
            if o != *blob {
                pb.objects[i] = o;
                changed = true;
            }
        }
    }
    Ok(if changed { pb.to_bytes() } else { data.to_vec() })
}

/// Özel bir modu (iskeletli kostüm, harita, yazı tipi...) yerleştirir.
pub(super) fn place_mod(b: &mut PatchBuilder, path: &Path) -> BResult<(Vec<Chunk>, HashSet<u64>, HashSet<(String, u64)>, Option<MapBin>, bool)> {
    let check = checker(b.cancelled.clone());
    let files = read_mod_files(path, &check)?;
    let label = file_name(path);
    for defer in [true, false] {
        let (pool, slots) = (b.used_pool.clone(), b.used_slots.clone());
        let mut placer = ModPlacer::new(b, pool, slots, &label, defer);
        let files = placer.apply_gamedata(path, files.clone(), Which::All)?;
        match placer.place(files) {
            Ok(()) => return Ok((placer.chunks, placer.used_pool, placer.used_slots, placer.map_bin, placer.map_rebuilt)),
            Err(BuildError::DeferredMisfit(e)) if defer => eprintln!("[WADALIGN] {label}: dosya dosya yeniden yerleşiyor ({e})"),
            Err(e) => return Err(e),
        }
    }
    Err(BuildError::Other("unreachable".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pathlike_like_python() {
        let raw = b"\x09\x00ab/cd.tex\x00\x00\x10\x00assets/x y/z.dds!!\x08\x00no/ext";
        let got: Vec<String> = path_strings(raw).iter().map(|(_, s)| s.clone()).collect();
        assert_eq!(got, vec!["ab/cd.tex", "assets/x y/z.dds"]);
    }

    #[test]
    fn locales() {
        assert_eq!(locale_match("Map11.fr_FR.wad.client"), Some(("Map11".into(), "fr_FR".into())));
        assert_eq!(locale_match("Annie.wad.client"), None);
        assert_eq!(map_wad_match("Map11.fr_FR.wad.client"), Some(11));
        assert_eq!(map_wad_match("Mapx.wad.client"), None);
    }

    #[test]
    fn file_hashes() {
        let mut raw = vec![0u8; 3];
        raw.push(0x12);
        raw.extend_from_slice(&42u64.to_le_bytes());
        raw.extend_from_slice(&[0; 4]);
        let w: HashSet<u64> = [42].into();
        assert_eq!(hash_offsets(&raw, &w), vec![(4, 42)]);
    }

    fn write_test_wad(path: &Path, files: &[(u64, Vec<u8>, u8, usize)]) {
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
    }

    fn write_test_global(dir: &Path) {
        let global_slot_path = serde_json::from_str::<serde_json::Value>(HOST_SLOTS_JSON)
            .unwrap()["slots"][0]
            .as_str()
            .unwrap()
            .to_string();
        let global_dummy: Vec<u8> = (0u32..16_384).map(|i| ((i.wrapping_mul(2654435761)) >> 24) as u8).collect();
        let global_dummy_z = super::super::wad::make_frame(&global_dummy, 1).unwrap();
        write_test_wad(&dir.join("Global.wad.client"), &[(path_hash(&global_slot_path), global_dummy_z, 3, global_dummy.len())]);
    }

    fn dummy_bnk(bank_id: u32, payload_len: usize, fill: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(32 + 8 + payload_len);
        out.extend_from_slice(b"BKHD");
        out.extend_from_slice(&24u32.to_le_bytes());
        out.extend_from_slice(&145u32.to_le_bytes());
        out.extend_from_slice(&bank_id.to_le_bytes());
        out.extend_from_slice(&[0u8; 16]);
        out.extend_from_slice(b"DATA");
        out.extend_from_slice(&(payload_len as u32).to_le_bytes());
        out.resize(out.len() + payload_len, fill);
        out
    }

    fn prop_bin_with_strings(paths: &[&str]) -> Vec<u8> {
        use super::super::bintree::{BinObject, Field};
        let fields: Vec<Field> = paths
            .iter()
            .enumerate()
            .map(|(i, s)| Field { name: (i + 1) as u32, value: Value { kind: STRING, data: Data::Raw(s.as_bytes().to_vec()) } })
            .collect();
        let obj = BinObject { path_hash: 1, class_hash: 2, fields };
        PropBin { version: 3, dependencies: Vec::new(), classes: vec![2], objects: vec![encode_object(&obj).unwrap()] }.to_bytes()
    }

    #[test]
    fn host_bank_twin_writes_shared_map_donors_when_map_id_none() {
        let dir = std::env::temp_dir().join(format!("wadalign-shared-bank-same-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shipping = dir.join("Maps").join("Shipping");
        std::fs::create_dir_all(&shipping).unwrap();
        write_test_global(&dir);

        let donor = "assets/sounds/wwise2016/sfx/shared/env_map11_bloom2025_audio.bnk";
        let donor_ph = path_hash(donor);
        let slot_bytes = dummy_bnk(wwise_hash("env_map11_bloom2025_audio"), 40_000, 0x11);
        let m11 = shipping.join("Map11.wad.client");
        let m12 = shipping.join("Map12.wad.client");
        write_test_wad(&m11, &[(donor_ph, slot_bytes.clone(), 0, slot_bytes.len())]);
        write_test_wad(&m12, &[(donor_ph, slot_bytes.clone(), 0, slot_bytes.len())]);

        let mut b = PatchBuilder::new(&dir, None, None).unwrap();
        let mut placer = ModPlacer::new(&mut b, HashSet::new(), HashSet::new(), "test", false);
        let mod_bnk = dummy_bnk(wwise_hash("warwick_base_sfx_audio"), 20_000, 0x5A);
        let got = placer.host_bank(&mod_bnk, "assets/sounds/wwise2016/sfx/characters/warwick/skins/base/warwick_base_sfx_audio.bnk", "mod|bank").unwrap();
        assert_eq!(got.as_deref(), Some(donor));
        assert_eq!(placer.chunks.len(), 2, "must write both Map11 and Map12");
        let wads: HashSet<String> = placer.chunks.iter().map(|(w, _, _)| wkey(w)).collect();
        assert_eq!(wads, [wkey(&m11), wkey(&m12)].into());
        assert!(Arc::ptr_eq(&placer.chunks[0].2, &placer.chunks[1].2), "identical slots must reuse aligned bytes");
        for (_, slot, bytes) in &placer.chunks {
            assert_eq!(bytes.len(), slot.csz);
            assert_eq!(xx3(bytes), slot.ck);
            assert_eq!(u32::from_le_bytes(bytes[12..16].try_into().unwrap()), wwise_hash("env_map11_bloom2025_audio"));
        }
        assert!(placer.used_slots.contains(&(wkey(&m11), donor_ph)));
        assert!(placer.used_slots.contains(&(wkey(&m12), donor_ph)));
        // Second large bank cannot reuse the already claimed donor pair.
        assert_eq!(placer.host_bank(&mod_bnk, "assets/sounds/wwise2016/sfx/characters/other/other_audio.bnk", "mod|bank").unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_bank_solves_separately_when_shared_map_donors_differ() {
        let dir = std::env::temp_dir().join(format!("wadalign-shared-bank-diff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shipping = dir.join("Maps").join("Shipping");
        std::fs::create_dir_all(&shipping).unwrap();
        write_test_global(&dir);

        let donor = "assets/sounds/wwise2016/sfx/shared/env_map11_bloom2025_audio.bnk";
        let donor_ph = path_hash(donor);
        let b11 = dummy_bnk(wwise_hash("env_map11_bloom2025_audio"), 40_000, 0x11);
        let b12 = dummy_bnk(wwise_hash("env_map11_bloom2025_audio"), 48_000, 0x22);
        let m11 = shipping.join("Map11.wad.client");
        let m12 = shipping.join("Map12.wad.client");
        write_test_wad(&m11, &[(donor_ph, b11.clone(), 0, b11.len())]);
        write_test_wad(&m12, &[(donor_ph, b12.clone(), 0, b12.len())]);

        let mut b = PatchBuilder::new(&dir, None, None).unwrap();
        let mut placer = ModPlacer::new(&mut b, HashSet::new(), HashSet::new(), "test", false);
        let mod_bnk = dummy_bnk(wwise_hash("warwick_base_sfx_audio"), 20_000, 0x5A);
        let got = placer.host_bank(&mod_bnk, "warwick_base_sfx_audio.bnk", "mod|bank").unwrap();
        assert_eq!(got.as_deref(), Some(donor));
        assert_eq!(placer.chunks.len(), 2);
        assert_ne!(placer.chunks[0].2.len(), placer.chunks[1].2.len());
        for (_, slot, bytes) in &placer.chunks {
            assert_eq!(bytes.len(), slot.csz);
            assert_eq!(xx3(bytes), slot.ck);
            assert_eq!(u32::from_le_bytes(bytes[12..16].try_into().unwrap()), wwise_hash("env_map11_bloom2025_audio"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_bank_skips_shared_donor_if_installed_map_misses_slot() {
        let dir = std::env::temp_dir().join(format!("wadalign-shared-bank-miss-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shipping = dir.join("Maps").join("Shipping");
        std::fs::create_dir_all(&shipping).unwrap();
        write_test_global(&dir);

        let donor = "assets/sounds/wwise2016/sfx/shared/env_map11_bloom2025_audio.bnk";
        let donor_ph = path_hash(donor);
        let b11 = dummy_bnk(wwise_hash("env_map11_bloom2025_audio"), 40_000, 0x11);
        let m11 = shipping.join("Map11.wad.client");
        let m12 = shipping.join("Map12.wad.client");
        write_test_wad(&m11, &[(donor_ph, b11.clone(), 0, b11.len())]);
        // Map12 exists on disk but Riot removed the seasonal donor slot from it.
        write_test_wad(&m12, &[]);

        let mut b = PatchBuilder::new(&dir, None, None).unwrap();
        let mut placer = ModPlacer::new(&mut b, HashSet::new(), HashSet::new(), "test", false);
        let mod_bnk = dummy_bnk(wwise_hash("warwick_base_sfx_audio"), 20_000, 0x5A);
        let got = placer.host_bank(&mod_bnk, "warwick_base_sfx_audio.bnk", "mod|bank").unwrap();
        assert_eq!(got, None, "must not half-write Map11 when Map12 lacks the donor slot");
        assert!(placer.chunks.is_empty());
        assert!(placer.used_slots.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_bank_keeps_single_map_when_map_id_is_explicit() {
        let dir = std::env::temp_dir().join(format!("wadalign-explicit-map-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shipping = dir.join("Maps").join("Shipping");
        std::fs::create_dir_all(&shipping).unwrap();
        write_test_global(&dir);

        let donor = "assets/sounds/wwise2016/sfx/shared/env_map11_bloom2025_audio.bnk";
        let donor_ph = path_hash(donor);
        let slot_bytes = dummy_bnk(wwise_hash("env_map11_bloom2025_audio"), 40_000, 0x11);
        let m11 = shipping.join("Map11.wad.client");
        let m12 = shipping.join("Map12.wad.client");
        write_test_wad(&m11, &[(donor_ph, slot_bytes.clone(), 0, slot_bytes.len())]);
        write_test_wad(&m12, &[(donor_ph, slot_bytes.clone(), 0, slot_bytes.len())]);

        let mut b = PatchBuilder::new(&dir, Some(11), None).unwrap();
        let mut placer = ModPlacer::new(&mut b, HashSet::new(), HashSet::new(), "test", false);
        let mod_bnk = dummy_bnk(wwise_hash("warwick_base_sfx_audio"), 20_000, 0x5A);
        let got = placer.host_bank(&mod_bnk, "warwick_base_sfx_audio.bnk", "mod|bank").unwrap();
        assert_eq!(got.as_deref(), Some(donor));
        assert_eq!(placer.chunks.len(), 1, "explicit map_id=Some(11) must only write Map11");
        assert_eq!(wkey(&placer.chunks[0].0), wkey(&m11));
        assert!(!placer.used_slots.contains(&(wkey(&m12), donor_ph)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_only_mod_unlocks_other_skin_banks_and_protects_touched_skins() {
        let dir = std::env::temp_dir().join(format!("wadalign-audio-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let champs = dir.join("Champions");
        std::fs::create_dir_all(&champs).unwrap();
        write_test_global(&dir);

        let base_audio = "assets/sounds/wwise2016/sfx/characters/warwick/skins/base/warwick_base_sfx_audio.bnk";
        let base_events = "assets/sounds/wwise2016/sfx/characters/warwick/skins/base/warwick_base_sfx_events.bnk";
        let root_audio = "assets/sounds/wwise2016/sfx/characters/warwick/skins/base/warwick_root_sfx_audio.bnk";
        let skin3_extra = "assets/sounds/wwise2016/sfx/characters/warwick/skins/s3/warwick_s3_extra_audio.bnk";
        let skin4_mod_ref = "assets/sounds/wwise2016/sfx/characters/warwick/skins/s4/warwick_s4_sfx_audio.bnk";
        let skin5_audio = "assets/sounds/wwise2016/sfx/warwick_s5_audio.bnk";
        let skin0_ph = path_hash("data/characters/warwick/skins/skin0.bin");
        let skin3_ph = path_hash("data/characters/warwick/skins/skin3.bin");
        let skin4_ph = path_hash("data/characters/warwick/skins/skin4.bin");
        let skin5_ph = path_hash("data/characters/warwick/skins/skin5.bin");
        let root_ph = path_hash("data/characters/warwick/warwick.bin");

        // skin3 also references base_audio plus its own skin3_extra bank, so skin3_extra must be protected too.
        let skin3_bin = prop_bin_with_strings(&[base_audio, skin3_extra]);
        let skin4_bin = prop_bin_with_strings(&[skin4_mod_ref]);
        let skin5_bin = prop_bin_with_strings(&[skin5_audio]);
        let root_bin = prop_bin_with_strings(&[root_audio]);
        // Give skin0.bin enough high-entropy strings so its compressed slot easily holds a skip frame after repointing.
        let mut skin0_padded_strings = vec![base_audio, base_events];
        let extra: Vec<String> = (0u32..120).map(|i| format!("assets/characters/warwick/pad_{i:03}_{:08x}.tex", i.wrapping_mul(2654435761u32))).collect();
        skin0_padded_strings.extend(extra.iter().map(String::as_str));
        let skin0_big = prop_bin_with_strings(&skin0_padded_strings);

        let wad = champs.join("Warwick.wad.client");
        let b_base_a = dummy_bnk(wwise_hash("warwick_base_sfx_audio"), 4_000, 0x10);
        let b_base_e = dummy_bnk(wwise_hash("warwick_base_sfx_events"), 40_000, 0x20);
        let b_root_a = dummy_bnk(wwise_hash("warwick_root_sfx_audio"), 40_000, 0x30);
        let b_skin3_e = dummy_bnk(wwise_hash("warwick_s3_extra_audio"), 40_000, 0x35);
        let b_skin4_a = dummy_bnk(wwise_hash("warwick_s4_sfx_audio"), 48_000, 0x38);
        let b_skin5_a = dummy_bnk(wwise_hash("warwick_s5_audio"), 40_000, 0x40);
        write_test_wad(
            &wad,
            &[
                (skin0_ph, super::super::wad::make_frame(&skin0_big, -5).unwrap(), 3, skin0_big.len()),
                (skin3_ph, make_frame_hint(&skin3_bin, 3, skin3_bin.len()).unwrap(), 3, skin3_bin.len()),
                (skin4_ph, make_frame_hint(&skin4_bin, 3, skin4_bin.len()).unwrap(), 3, skin4_bin.len()),
                (skin5_ph, make_frame_hint(&skin5_bin, 3, skin5_bin.len()).unwrap(), 3, skin5_bin.len()),
                (root_ph, make_frame_hint(&root_bin, 3, root_bin.len()).unwrap(), 3, root_bin.len()),
                (path_hash(base_audio), b_base_a.clone(), 0, b_base_a.len()),
                (path_hash(base_events), b_base_e.clone(), 0, b_base_e.len()),
                (path_hash(root_audio), b_root_a.clone(), 0, b_root_a.len()),
                (path_hash(skin3_extra), b_skin3_e.clone(), 0, b_skin3_e.len()),
                (path_hash(skin4_mod_ref), b_skin4_a.clone(), 0, b_skin4_a.len()),
                (path_hash(skin5_audio), b_skin5_a.clone(), 0, b_skin5_a.len()),
            ],
        );

        let mut b = PatchBuilder::new(&dir, None, None).unwrap();
        let mut placer = ModPlacer::new(&mut b, HashSet::new(), HashSet::new(), "sigma", false);
        let mod_audio = Arc::new(dummy_bnk(wwise_hash("warwick_base_sfx_audio"), 16_000, 0x77));
        // A mod shipping a non-skin PROP BIN (e.g. warwick.bin) that references skin4_mod_ref must also protect skin4_mod_ref.
        let mod_root_bin = Arc::new(prop_bin_with_strings(&[skin4_mod_ref]));
        let modm: HashMap<u64, Arc<Vec<u8>>> = [(path_hash(base_audio), mod_audio.clone()), (root_ph, mod_root_bin)].into();
        let champs_set: BTreeSet<String> = ["warwick".to_string()].into();
        let (freed, lent) = placer.freed_slots(&modm, &HashMap::new(), &champs_set).unwrap();
        assert!(freed.is_empty());
        let lent_names: Vec<&str> = lent.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(
            lent_names,
            vec![skin5_audio],
            "must lend skin5 audio while protecting base_events, root_audio, skin3_extra, and mod-referenced skin4_mod_ref"
        );

        // End-to-end place() with audio-only mod (no skin*.bin) must host in skin5 and repoint skin0.bin.
        placer.place(vec![ModFile { wad: "Warwick.wad.client".into(), ph: path_hash(base_audio), data: mod_audio }]).unwrap();
        assert!(placer.used_slots.contains(&(wkey(&wad), path_hash(skin5_audio))));
        assert!(placer.used_slots.contains(&(wkey(&wad), skin0_ph)));
        let skin0_chunk = placer.chunks.iter().find(|(_, s, _)| s.off == cached_toc(&wad).unwrap()[&skin0_ph].off).unwrap();
        let dec = decompress(&skin0_chunk.2).unwrap();
        let strs: Vec<String> = path_strings(&dec).iter().map(|(_, s)| s.clone()).collect();
        assert!(strs.iter().any(|s| s.eq_ignore_ascii_case(skin5_audio)), "skin0.bin must be repointed to lent skin5 bank");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_map_bank_donor_apply_and_restore_round_trip() {
        use super::super::patch::PatchStore;
        use std::io::Write;
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("wadalign-shared-roundtrip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shipping = dir.join("Maps").join("Shipping");
        let champs = dir.join("Champions");
        std::fs::create_dir_all(&shipping).unwrap();
        std::fs::create_dir_all(&champs).unwrap();
        write_test_global(&dir);

        let base_audio = "assets/sounds/wwise2016/sfx/characters/warwick/skins/base/warwick_base_sfx_audio.bnk";
        let donor = "assets/sounds/wwise2016/sfx/shared/env_map11_bloom2025_audio.bnk";
        let skin0_ph = path_hash("data/characters/warwick/skins/skin0.bin");
        let mut skin0_strings = vec![base_audio];
        let extra: Vec<String> = (0u32..120).map(|i| format!("assets/characters/warwick/rt_{i:03}_{:08x}.tex", i.wrapping_mul(2654435761u32))).collect();
        skin0_strings.extend(extra.iter().map(String::as_str));
        let skin0_bin = prop_bin_with_strings(&skin0_strings);

        let ww_wad = champs.join("Warwick.wad.client");
        let small_orig = dummy_bnk(wwise_hash("warwick_base_sfx_audio"), 4_000, 0x10);
        write_test_wad(
            &ww_wad,
            &[
                (skin0_ph, super::super::wad::make_frame(&skin0_bin, -5).unwrap(), 3, skin0_bin.len()),
                (path_hash(base_audio), small_orig.clone(), 0, small_orig.len()),
            ],
        );

        let donor_bytes = dummy_bnk(wwise_hash("env_map11_bloom2025_audio"), 40_000, 0x22);
        let m11 = shipping.join("Map11.wad.client");
        let m12 = shipping.join("Map12.wad.client");
        write_test_wad(&m11, &[(path_hash(donor), donor_bytes.clone(), 0, donor_bytes.len())]);
        write_test_wad(&m12, &[(path_hash(donor), donor_bytes.clone(), 0, donor_bytes.len())]);
        let before_global = std::fs::read(dir.join("Global.wad.client")).unwrap();
        let before_ww = std::fs::read(&ww_wad).unwrap();
        let before_m11 = std::fs::read(&m11).unwrap();
        let before_m12 = std::fs::read(&m12).unwrap();

        // Build a .fantome containing only the oversized warwick_base_sfx_audio.bnk (no skin0.bin).
        let mod_bnk = dummy_bnk(wwise_hash("warwick_base_sfx_audio"), 16_000, 0x77);
        let mod_wad_path = dir.join("tmp_warwick.wad.client");
        write_test_wad(&mod_wad_path, &[(path_hash(base_audio), mod_bnk, 0, 16_000 + 40)]);
        let pkg = dir.join("sigma_warwick.fantome");
        {
            let f = std::fs::File::create(&pkg).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            z.start_file("WAD/Warwick.wad.client", opts).unwrap();
            z.write_all(&std::fs::read(&mod_wad_path).unwrap()).unwrap();
            z.finish().unwrap();
        }

        let mut b = PatchBuilder::new(&dir, None, None).unwrap();
        b.add(&pkg).unwrap();
        let mut patch = b.patch().unwrap();
        let patched_wads: HashSet<String> = patch.wads.iter().map(|w| wkey(&w.game)).collect();
        assert!(patched_wads.contains(&wkey(&ww_wad)), "Warwick.wad.client must be patched (skin0.bin repointed)");
        assert!(patched_wads.contains(&wkey(&m11)), "Map11.wad.client must be patched");
        assert!(patched_wads.contains(&wkey(&m12)), "Map12.wad.client must be patched");

        let store = PatchStore::new(&dir.join("state"));
        store.keep_originals(&mut patch);
        store.apply(&mut patch, Duration::from_secs(2), &|| false).unwrap();
        assert_ne!(std::fs::read(&m11).unwrap(), before_m11);
        assert_ne!(std::fs::read(&m12).unwrap(), before_m12);
        assert_ne!(std::fs::read(&ww_wad).unwrap(), before_ww);
        assert!(store.restore(Duration::from_secs(2), &|| false, Some(&dir)).unwrap());
        assert_eq!(std::fs::read(dir.join("Global.wad.client")).unwrap(), before_global);
        assert_eq!(std::fs::read(&m11).unwrap(), before_m11);
        assert_eq!(std::fs::read(&m12).unwrap(), before_m12);
        assert_eq!(std::fs::read(&ww_wad).unwrap(), before_ww);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Gerçek oyun dosyalarıyla, yalnız okuyarak: WADALIGN_FINAL ve
    /// WADALIGN_PKGS (satır başına bir paket) verilince çalışır.
    #[test]
    #[ignore]
    fn real_game_slots() {
        let (Ok(final_dir), Ok(list)) = (std::env::var("WADALIGN_FINAL"), std::env::var("WADALIGN_PKGS")) else { return };
        for pkg in std::fs::read_to_string(list).unwrap().lines().filter(|l| !l.trim().is_empty()) {
            let t = std::time::Instant::now();
            let path = Path::new(pkg.trim());
            let name = file_name(path);
            let mut b = PatchBuilder::new(Path::new(&final_dir), Some(11), None).unwrap();
            b.set_index_dir(std::env::var("WADALIGN_INDEX").ok().map(PathBuf::from));
            if let Err(e) = b.add(path) {
                println!("{name} ERR {e}");
                continue;
            }
            match b.patch() {
                Ok(p) => {
                    let mut slots: Vec<String> = p.wads.iter().flat_map(|w| w.slots.iter().map(move |s| format!("{}@{}", file_name(&w.game), s.off))).collect();
                    slots.sort();
                    println!("{name} {} {:.1}s {}", slots.len(), t.elapsed().as_secs_f64(), slots.join(" "));
                }
                Err(e) => println!("{name} ERR {e}"),
            }
        }
    }

    /// Hepsi tek kurulumda (gerçek maçtaki gibi): WADALIGN_FINAL, WADALIGN_PKGS.
    #[test]
    #[ignore]
    fn real_game_together() {
        let (Ok(final_dir), Ok(list)) = (std::env::var("WADALIGN_FINAL"), std::env::var("WADALIGN_PKGS")) else { return };
        let t = std::time::Instant::now();
        let mut b = PatchBuilder::new(Path::new(&final_dir), Some(11), None).unwrap();
        b.set_index_dir(std::env::var("WADALIGN_INDEX").ok().map(PathBuf::from));
        b.set_plan_dir(std::env::var("WADALIGN_PLANS").ok().map(PathBuf::from));
        let pkgs: Vec<PathBuf> = std::fs::read_to_string(list).unwrap().lines().filter(|l| !l.trim().is_empty()).map(|l| PathBuf::from(l.trim())).collect();
        let (placed, left_out) = b.add_all(&pkgs).unwrap();
        println!("placed {} / {}", placed.len(), pkgs.len());
        for l in left_out {
            println!("LEFT OUT {l}");
        }
        let p = b.patch().unwrap();
        println!("together: {} WAD, {} slots, {} B, {:.1}s", p.wads.len(), p.wads.iter().map(|w| w.slots.len()).sum::<usize>(), p.size(), t.elapsed().as_secs_f64());
    }
}
