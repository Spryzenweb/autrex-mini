//! Hangi oyun BIN'inin hangi nesneyi bildirdiği: oyun verisi düzenlemelerinin
//! (gamedata.rs) başvuruları ve `entries` modülleri bunun üzerinden okur.
//!
//! WAD başına bir dizin, WAD tablosunun özetiyle diske kaydedilir: oyun
//! güncellemesi tabloyu değiştirir, her dizin güncelleme başına bir kez
//! (arka planda, `warm`) yeniden kurulur. Yalnız her parçası oyunun kendi
//! baytı olan (yama taşımayan) dizin kaydedilir.

use super::bintree::{decode_object, BinObject};
use super::propbin::PropBin;
use super::wad::{cached_toc, decompress, holds_patch, read_at, read_head_and_toc, Toc};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const MAGIC: &[u8; 5] = b"RWOI1";

#[derive(Debug)]
pub struct Cancelled;

fn starts_prop(chunk: &[u8]) -> bool {
    super::mods::starts_with(chunk, 4) == b"PROP"
}

/// Bir WAD'ın BIN'lerinin nesneleri: nesne özeti -> onu bildiren parçalar.
pub struct WadIndex {
    toc_id: String,
    objects: HashMap<u32, Vec<u64>>,
}

impl WadIndex {
    fn toc_id_of(wad: &Path) -> Result<String, String> {
        use sha1::{Digest, Sha1};
        let (head, toc) = read_head_and_toc(wad)?;
        let mut h = Sha1::new();
        h.update(&head);
        h.update(&toc);
        Ok(super::wad::hex(&h.finalize())[..20].to_string())
    }

    /// (dizin, yalnız oyunun kendi baytlarını mı okudu).
    fn build(wad: &Path, toc_id: String, cancelled: &dyn Fn() -> bool) -> Result<(WadIndex, bool), Cancelled> {
        let toc = cached_toc(wad).map_err(|_| Cancelled)?;
        let mut rows: Vec<(u64, super::wad::Entry)> = toc.iter().map(|(k, v)| (*k, *v)).collect();
        rows.sort_by_key(|(_, e)| e.off);
        let mut objects: HashMap<u32, Vec<u64>> = HashMap::new();
        let mut clean = true;
        let Ok(mut f) = std::fs::File::open(wad) else { return Ok((WadIndex { toc_id, objects }, false)) };
        for (n, (ph, e)) in rows.iter().enumerate() {
            if n % 200 == 0 && cancelled() {
                return Err(Cancelled);
            }
            if e.kind != 3 || e.csz < 8 {
                continue;
            }
            use std::io::{Read, Seek, SeekFrom};
            let mut chunk = vec![0u8; e.csz];
            if f.seek(SeekFrom::Start(e.off)).is_err() || f.read_exact(&mut chunk).is_err() {
                continue;
            }
            if !starts_prop(&chunk) {
                continue;
            }
            if holds_patch(&chunk) {
                clean = false;
                continue;
            }
            let Ok(raw) = decompress(&chunk) else { continue };
            let Ok(pb) = PropBin::parse(&raw) else { continue };
            for o in &pb.objects {
                let path = u32::from_le_bytes(o[..4].try_into().unwrap());
                objects.entry(path).or_default().push(*ph);
            }
        }
        Ok((WadIndex { toc_id, objects }, clean))
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut chunks: Vec<u64> = self.objects.values().flatten().copied().collect();
        chunks.sort_unstable();
        chunks.dedup();
        let at: HashMap<u64, u32> = chunks.iter().enumerate().map(|(i, c)| (*c, i as u32)).collect();
        let at = &at;
        let rows: Vec<(u32, u32)> = self.objects.iter().flat_map(|(o, cs)| cs.iter().map(move |c| (*o, at[c]))).collect();
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
        out.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        for c in &chunks {
            out.extend_from_slice(&c.to_le_bytes());
        }
        for (o, c) in rows {
            out.extend_from_slice(&o.to_le_bytes());
            out.extend_from_slice(&c.to_le_bytes());
        }
        out
    }

    fn from_bytes(toc_id: String, data: &[u8]) -> Option<WadIndex> {
        if data.get(..5)? != MAGIC {
            return None;
        }
        let n_chunks = u32::from_le_bytes(data.get(5..9)?.try_into().ok()?) as usize;
        let n_rows = u32::from_le_bytes(data.get(9..13)?.try_into().ok()?) as usize;
        let mut chunks = Vec::with_capacity(n_chunks);
        for i in 0..n_chunks {
            chunks.push(u64::from_le_bytes(data.get(13 + 8 * i..21 + 8 * i)?.try_into().ok()?));
        }
        let base = 13 + 8 * n_chunks;
        let mut objects: HashMap<u32, Vec<u64>> = HashMap::new();
        for i in 0..n_rows {
            let at = base + 8 * i;
            let o = u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?);
            let c = u32::from_le_bytes(data.get(at + 4..at + 8)?.try_into().ok()?) as usize;
            objects.entry(o).or_default().push(*chunks.get(c)?);
        }
        Some(WadIndex { toc_id, objects })
    }
}

/// Bir oyun klasörünün (DATA/FINAL) bütün WAD dizinleri.
pub struct GameIndex {
    final_dir: PathBuf,
    cache_dir: Option<PathBuf>,
    wads: Mutex<HashMap<PathBuf, Arc<WadIndex>>>,
    /// WAD'ın tablo özeti, boyutu ve zamanıyla: bir oyun güncellemesi ikisini de değiştirir
    stats: Mutex<HashMap<String, (u64, u128, String)>>,
    warming: Mutex<()>,
}

fn mtime_ns(m: &std::fs::Metadata) -> u128 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0)
}

impl GameIndex {
    fn new(final_dir: &Path, cache_dir: Option<&Path>) -> GameIndex {
        let mut stats = HashMap::new();
        if let Some(c) = cache_dir {
            if let Ok(t) = std::fs::read_to_string(c.join("tables.json")) {
                if let Ok(v) = serde_json::from_str::<HashMap<String, (u64, u128, String)>>(&t) {
                    stats = v;
                }
            }
        }
        GameIndex {
            final_dir: final_dir.to_path_buf(),
            cache_dir: cache_dir.map(Path::to_path_buf),
            wads: Mutex::new(HashMap::new()),
            stats: Mutex::new(stats),
            warming: Mutex::new(()),
        }
    }

    fn rel(&self, wad: &Path) -> String {
        wad.strip_prefix(&self.final_dir).unwrap_or(wad).to_string_lossy().replace('\\', "/")
    }

    pub fn toc_id(&self, wad: &Path) -> Result<String, String> {
        let m = std::fs::metadata(wad).map_err(|e| e.to_string())?;
        let rel = self.rel(wad);
        let (size, t) = (m.len(), mtime_ns(&m));
        if let Some((s, tt, id)) = self.stats.lock().unwrap_or_else(|e| e.into_inner()).get(&rel) {
            if *s == size && *tt == t {
                return Ok(id.clone());
            }
        }
        let id = WadIndex::toc_id_of(wad)?;
        self.stats.lock().unwrap_or_else(|e| e.into_inner()).insert(rel, (size, t, id.clone()));
        Ok(id)
    }

    fn save_stats(&self) {
        let Some(c) = &self.cache_dir else { return };
        let stats = self.stats.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let _ = std::fs::create_dir_all(c);
        let tmp = c.join("tables.json.tmp");
        if std::fs::write(&tmp, serde_json::to_string(&stats).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, c.join("tables.json"));
        }
    }

    /// Oyunun bütün WAD'ları, sabit sırada.
    pub fn wads(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            let mut dirs = Vec::new();
            let mut files = Vec::new();
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().ends_with(".wad.client")) {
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
        let mut out = Vec::new();
        walk(&self.final_dir, &mut out);
        out
    }

    fn cache_file(&self, wad: &Path, toc_id: &str) -> Option<PathBuf> {
        let c = self.cache_dir.as_ref()?;
        Some(c.join(format!("{}.{toc_id}.idx", self.rel(wad).replace('/', "_"))))
    }

    /// *wad*'ın dizini: bellekte, yoksa diskten, yoksa kurulur (ve kaydedilir).
    pub fn of(&self, wad: &Path, cancelled: &dyn Fn() -> bool) -> Result<Arc<WadIndex>, Cancelled> {
        let toc_id = self.toc_id(wad).map_err(|_| Cancelled)?;
        if let Some(hit) = self.wads.lock().unwrap_or_else(|e| e.into_inner()).get(wad) {
            if hit.toc_id == toc_id {
                return Ok(hit.clone());
            }
        }
        let cache = self.cache_file(wad, &toc_id);
        let mut index = cache.as_ref().and_then(|c| std::fs::read(c).ok()).and_then(|d| WadIndex::from_bytes(toc_id.clone(), &d));
        if index.is_none() {
            let (built, clean) = WadIndex::build(wad, toc_id.clone(), cancelled)?;
            if clean {
                if let Some(c) = &cache {
                    if let Some(dir) = c.parent() {
                        let _ = std::fs::create_dir_all(dir);
                        // Önceki oyun sürümünün dizini silinir
                        let stem = format!("{}.", self.rel(wad).replace('/', "_"));
                        if let Ok(rd) = std::fs::read_dir(dir) {
                            for e in rd.flatten() {
                                let n = e.file_name().to_string_lossy().to_string();
                                if n.starts_with(&stem) && n.ends_with(".idx") {
                                    let _ = std::fs::remove_file(e.path());
                                }
                            }
                        }
                        let tmp = c.with_extension("tmp");
                        if std::fs::write(&tmp, built.to_bytes()).is_ok() {
                            let _ = std::fs::rename(&tmp, c);
                        }
                    }
                }
            }
            index = Some(built);
        }
        let index = Arc::new(index.unwrap());
        self.wads.lock().unwrap_or_else(|e| e.into_inner()).insert(wad.to_path_buf(), index.clone());
        Ok(index)
    }

    /// Nesneyi bildiren her BIN'in (WAD, parça): önce *first*'teki WAD'lar, sonra kalanlar.
    pub fn declaring(&self, object_hash: u32, first: &[PathBuf]) -> Vec<(PathBuf, u64)> {
        let mut order: Vec<PathBuf> = first.to_vec();
        for w in self.wads() {
            if !order.contains(&w) {
                order.push(w);
            }
        }
        let mut out = Vec::new();
        for wad in order {
            let Ok(idx) = self.of(&wad, &|| false) else { continue };
            if let Some(cs) = idx.objects.get(&object_hash) {
                out.extend(cs.iter().map(|c| (wad.clone(), *c)));
            }
        }
        out
    }

    /// Bu oyun sürümü için dizini olmayan her WAD'ı dizinler. *cancelled* derse
    /// durur; true: hepsi hazır.
    pub fn warm(&self, cancelled: &dyn Fn() -> bool) -> bool {
        let Ok(_g) = self.warming.try_lock() else { return false };
        let t0 = std::time::Instant::now();
        let wads = self.wads();
        let missing: Vec<PathBuf> = wads
            .iter()
            .filter(|w| self.toc_id(w).ok().and_then(|id| self.cache_file(w, &id)).is_none_or(|c| !c.is_file()))
            .cloned()
            .collect();
        if missing.is_empty() {
            self.save_stats();
            return true;
        }
        eprintln!("[WADALIGN] Nesne dizini: {} / {} oyun WAD'ı arka planda dizinleniyor (oyun sürümü başına bir kez)", missing.len(), wads.len());
        let mut built = 0;
        for w in &missing {
            if cancelled() || self.of(w, cancelled).is_err() {
                eprintln!("[WADALIGN] Nesne dizini duraklatıldı ({built} / {} WAD): sonra sürecek", missing.len());
                self.save_stats();
                return false;
            }
            built += 1;
        }
        eprintln!("[WADALIGN] Nesne dizini hazır: {built} WAD, {:.0} sn", t0.elapsed().as_secs_f32());
        self.save_stats();
        true
    }
}

static INDEXES: OnceLock<Mutex<HashMap<(PathBuf, Option<PathBuf>), Arc<GameIndex>>>> = OnceLock::new();

/// Bir oyun klasörünün nesne dizini: oturum boyunca her kurulum paylaşır.
pub fn shared_game_index(final_dir: &Path, cache_dir: Option<&Path>) -> Arc<GameIndex> {
    let map = INDEXES.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (final_dir.to_path_buf(), cache_dir.map(Path::to_path_buf));
    map.lock().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert_with(|| Arc::new(GameIndex::new(final_dir, cache_dir))).clone()
}

/// Oyunun nesnelerinin kendi kopyaları, özetle (oyun verisi başvuruları için).
pub struct GameReader {
    index: Arc<GameIndex>,
    bins: HashMap<(PathBuf, u64), Option<Arc<PropBin>>>,
    tocs: HashMap<PathBuf, Arc<Toc>>,
}

impl GameReader {
    pub fn new(index: Arc<GameIndex>) -> GameReader {
        GameReader { index, bins: HashMap::new(), tocs: HashMap::new() }
    }

    fn bin(&mut self, wad: &Path, chunk: u64) -> Option<Arc<PropBin>> {
        let key = (wad.to_path_buf(), chunk);
        if !self.bins.contains_key(&key) {
            if !self.tocs.contains_key(wad) {
                let toc = cached_toc(wad).ok()?;
                self.tocs.insert(wad.to_path_buf(), toc);
            }
            let pb = self.tocs[wad].get(&chunk).and_then(|e| {
                let raw = read_at(wad, e.off, e.csz).ok()?;
                if holds_patch(&raw) {
                    return None;
                }
                PropBin::parse(&decompress(&raw).ok()?).ok().map(Arc::new)
            });
            self.bins.insert(key.clone(), pb);
        }
        self.bins[&key].clone()
    }

    /// Bir oyun BIN'inin baytları (yama taşıyorsa None).
    pub fn read_bin(&mut self, wad: &Path, chunk: u64) -> Option<Vec<u8>> {
        self.bin(wad, chunk).map(|pb| pb.to_bytes())
    }

    /// Oyunun nesneden ilk kopyası (*first*'teki WAD'lara önce bakılır).
    pub fn entry(&mut self, object_hash: u32, first: &[PathBuf]) -> Option<BinObject> {
        for (wad, chunk) in self.index.declaring(object_hash, first) {
            let Some(pb) = self.bin(&wad, chunk) else { continue };
            for (i, o) in pb.objects.iter().enumerate() {
                if u32::from_le_bytes(o[..4].try_into().unwrap()) == object_hash {
                    return decode_object(pb.classes[i], o).ok();
                }
            }
        }
        None
    }
}
