//! Her paketin yerleşimi, saklanmış: yazdığı parçalar, aldığı slotlar.
//!
//! Büyük bir özel kostümü yerleştirmek saniyeler sürer (yüzlerce dosya barındırılır,
//! BIN'ler yeniden yönlendirilir); yeniden yerleştirmek aynı baytları verir. Bir plan
//! o sonuçtur: paketin yazdığı hizalı parçalar ve ödünç aldığı slotlar. Bir kurulum,
//! aynı kurulumun önceki bir paketi bu slotlardan hiçbirini almadıysa planı kullanır.
//! Plan yapıldığı oyun sürümünde, ve yazdığı her slot yapıldığı slot oldukça
//! geçerlidir: iki sürüm arasındaki küçük bir yama, yazmadığı dosyaları değiştirir
//! (PlanCache::fits). Planlar bellekte ve diskte (klasör verilince) durur.

use super::build::wkey;
use super::wad::{cached_toc, Entry};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const MAGIC: &[u8; 5] = b"RWPL1";
const MEMORY_LIMIT: usize = 512 * 1024 * 1024;
const DISK_LIMIT: u64 = 2 * 1024 * 1024 * 1024;
/// Yerleştirme kurallarının sürümü: kurallar değişince eski planlar kullanılmaz
/// 13: locale WADs follow the client's locale, voice files its locale's paths
pub const RULES: u32 = 13;
/// Kostüm kurallarının kendi sürümü, indirilen kostüm paketleri için (adı
/// kostüm/kroma kimliği olanlar): değişince yalnız onların yerleşimleri
/// yeniden yapılır. 2: 0.1–0.2 sürümleri bazılarını genel mod kurallarıyla
/// yerleştirmişti (Viego, Jinx...); o yerleşimler kullanılmaz
pub const SKIN_RULES: u32 = 2;
/// Bir paketin kendi yerleşiminden başka (başka paketlerin çevresinde, ya da
/// haritanın BIN'ini düzenleyerek) sakladığı yerleşim sayısı
pub const VARIANTS: usize = 4;

#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct Meta {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub game: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map_wad: Option<String>,
    #[serde(default)]
    pub map_rebuilt: bool,
    #[serde(default)]
    pub bin_before: String,
}

pub type PlanChunk = (PathBuf, Entry, Arc<Vec<u8>>);

#[derive(Clone)]
pub struct Plan {
    pub chunks: Vec<PlanChunk>,
    /// ödünç alınan Global slotları (yol özetleri)
    pub used_pool: HashSet<u64>,
    /// yerini aldığı oyun dosyaları: (WAD anahtarı, yol özeti)
    pub used_slots: HashSet<(String, u64)>,
    /// oyun WAD'ı -> yapıldığındaki tablo kimliği
    pub tables: HashMap<PathBuf, String>,
    pub meta: Meta,
    /// haritanın BIN'i, paketin bıraktığı gibi (düzenliyorsa)
    pub attachment: Arc<Vec<u8>>,
}

impl Plan {
    fn size(&self) -> usize {
        self.chunks.iter().map(|c| c.2.len()).sum::<usize>() + self.attachment.len()
    }
}

fn sha1_hex(text: &str, n: usize) -> String {
    let d = Sha1::digest(text.as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect::<String>()[..n].to_string()
}

fn mtime_ns(m: &std::fs::Metadata) -> u128 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0)
}

/// Bu dosyaların oyun sürümü ("16.24"), oyunun DATA klasörünün yanında yazdığı;
/// okunamazsa "". İki sürüm arasındaki küçük yamalar onu değiştirmez.
pub fn game_version(final_dir: &Path) -> String {
    static VERSIONS: OnceLock<Mutex<HashMap<PathBuf, (u128, String)>>> = OnceLock::new();
    let Some(path) = final_dir.parent().and_then(Path::parent).map(|g| g.join("content-metadata.json")) else {
        return String::new();
    };
    let Ok(m) = std::fs::metadata(&path) else { return String::new() };
    let stamp = mtime_ns(&m);
    let versions = VERSIONS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((s, v)) = versions.lock().unwrap_or_else(|e| e.into_inner()).get(&path) {
        if *s == stamp {
            return v.clone();
        }
    }
    let text = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|j| j.get("version").and_then(|v| v.as_str()).map(str::to_string))
        .unwrap_or_default();
    let version = if text.contains('.') {
        text.split('+').next().unwrap_or("").split('.').take(2).collect::<Vec<_>>().join(".")
    } else {
        String::new()
    };
    versions.lock().unwrap_or_else(|e| e.into_inner()).insert(path, (stamp, version.clone()));
    version
}

/// A package's plan key: the file (size and time), the map, the rules and the
/// client's *locale* (each locale writes to its own locale WADs).
pub fn package_key(path: &Path, map_id: Option<i64>, locale: Option<&str>) -> Option<String> {
    let m = std::fs::metadata(path).ok()?;
    let map = map_id.map(|m| m.to_string()).unwrap_or_else(|| "None".into());
    let mut text = format!("{}|{}|{map}|rules{RULES}", m.len(), mtime_ns(&m));
    if let Some(l) = locale {
        text.push_str(&format!("|{}", l.to_lowercase()));
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if !stem.is_empty() && stem.chars().all(|c| c.is_ascii_digit()) {
        text.push_str(&format!("|skin{SKIN_RULES}"));
    }
    Some(sha1_hex(&text, 24))
}

/// Paketin kendi yerleşiminden (*key*) başka yerleşimlerinin anahtarları, haritanın
/// BIN'inin *tag* durumundan yapılmış ("": oyununki).
pub fn variant_keys(key: &str, tag: &str) -> Vec<String> {
    (0..VARIANTS).map(|n| sha1_hex(&format!("{key}#{tag}#{n}"), 24)).collect()
}

#[derive(Serialize, Deserialize)]
struct SlotJ {
    idx: u32,
    off: u64,
    csz: usize,
    usz: usize,
    ck: u64,
    kind: u8,
    dup: u8,
}

impl From<&Entry> for SlotJ {
    fn from(e: &Entry) -> SlotJ {
        SlotJ { idx: e.idx, off: e.off, csz: e.csz, usz: e.usz, ck: e.ck, kind: e.kind, dup: e.dup }
    }
}

impl From<SlotJ> for Entry {
    fn from(s: SlotJ) -> Entry {
        Entry { idx: s.idx, off: s.off, csz: s.csz, usz: s.usz, ck: s.ck, kind: s.kind, dup: s.dup }
    }
}

#[derive(Serialize, Deserialize)]
struct Head {
    chunks: Vec<(String, SlotJ, usize)>,
    pool: Vec<u64>,
    slots: Vec<(String, u64)>,
    tables: HashMap<String, String>,
    #[serde(default)]
    meta: Meta,
    #[serde(default)]
    attachment: usize,
}

/// Tablo kimliği: WAD -> kimlik (okunamazsa None)
pub type TableId<'a> = &'a dyn Fn(&Path) -> Option<String>;

type SlotMaps = (HashMap<u64, Vec<Entry>>, HashMap<(u64, usize, usize, u8), Vec<Entry>>);

/// Paket anahtarına göre planlar, bellekte ve *folder*'da (None: yalnız bellek).
pub struct PlanCache {
    folder: Option<PathBuf>,
    final_dir: PathBuf,
    memory: Mutex<Vec<(String, Arc<Plan>)>>,
    slot_maps: Mutex<HashMap<(String, String), Arc<SlotMaps>>>,
}

impl PlanCache {
    pub fn new(folder: Option<&Path>, final_dir: &Path) -> PlanCache {
        PlanCache {
            folder: folder.map(Path::to_path_buf),
            final_dir: final_dir.to_path_buf(),
            memory: Mutex::new(Vec::new()),
            slot_maps: Mutex::new(HashMap::new()),
        }
    }

    fn rel(&self, wad: &Path) -> String {
        wad.strip_prefix(&self.final_dir).unwrap_or(wad).to_string_lossy().replace('\\', "/")
    }

    fn abs(&self, rel: &str) -> PathBuf {
        let mut p = self.final_dir.clone();
        for part in rel.split('/') {
            p.push(part);
        }
        p
    }

    fn plan_path(&self, key: &str, ext: &str) -> Option<PathBuf> {
        self.folder.as_ref().map(|f| f.join(format!("{key}.{ext}")))
    }

    /// *key*'in planı, oyunun dosyalarına hâlâ uyuyorsa (fits): küçük bir yamanın
    /// taşıdığı slotlarıyla.
    pub fn get(&self, key: &str, table_id: TableId) -> Option<Arc<Plan>> {
        let found = {
            let mut mem = self.memory.lock().unwrap_or_else(|e| e.into_inner());
            mem.iter().position(|(k, _)| k == key).map(|i| {
                let e = mem.remove(i);
                let p = e.1.clone();
                mem.push(e);
                p
            })
        };
        let plan = match found {
            Some(p) => p,
            None => Arc::new(self.load(key)?),
        };
        let slots: Vec<(PathBuf, Entry)> = plan.chunks.iter().map(|(w, s, _)| (w.clone(), *s)).collect();
        let Some(moved) = self.fits(&plan.tables, &slots, &plan.meta, table_id) else {
            self.drop_key(key);
            return None;
        };
        let plan = if plan.tables.iter().any(|(w, tid)| table_id(w).as_deref() != Some(tid)) {
            let mut p = (*plan).clone();
            for c in &mut p.chunks {
                if let Some(now) = moved.get(&(wkey(&c.0), c.1.off)) {
                    c.1 = *now;
                }
            }
            for (w, tid) in p.tables.iter_mut() {
                if let Some(t) = table_id(w) {
                    *tid = t;
                }
            }
            Arc::new(p)
        } else {
            plan
        };
        self.remember(key, plan.clone());
        Some(plan)
    }

    /// Plan oyunun dosyalarına uyuyor mu: uymuyorsa None, uyuyorsa bir yamanın
    /// taşıdığı slotlar ({(WAD, eski konum): şimdiki slot}).
    fn fits(&self, tables: &HashMap<PathBuf, String>, slots: &[(PathBuf, Entry)], meta: &Meta, table_id: TableId) -> Option<HashMap<(String, u64), Entry>> {
        let version = game_version(&self.final_dir);
        if !meta.game.is_empty() && !version.is_empty() && meta.game != version {
            return None;
        }
        let mut changed = HashSet::new();
        for (wad, tid) in tables {
            if table_id(wad)? != *tid {
                changed.insert(wkey(wad));
            }
        }
        if changed.is_empty() {
            return Some(HashMap::new());
        }
        if let Some(m) = &meta.map_wad {
            if changed.contains(&wkey(&self.abs(m))) {
                return None;
            }
        }
        let mut moved = HashMap::new();
        for (wad, slot) in slots {
            if !changed.contains(&wkey(wad)) {
                continue;
            }
            let now = self.slot_now(wad, &table_id(wad)?, slot)?;
            moved.insert((wkey(wad), slot.off), now);
        }
        Some(moved)
    }

    /// *wad*'ın şimdiki tablosunda planın yapıldığı slot: aynı baytlar, başka
    /// dosyanın paylaşmadığı.
    fn slot_now(&self, wad: &Path, table: &str, slot: &Entry) -> Option<Entry> {
        let key = (wkey(wad), table.to_string());
        let cached = self.slot_maps.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
        let maps = match cached {
            Some(m) => m,
            None => {
                let mut by_off: HashMap<u64, Vec<Entry>> = HashMap::new();
                let mut by_content: HashMap<(u64, usize, usize, u8), Vec<Entry>> = HashMap::new();
                for e in cached_toc(wad).ok()?.values() {
                    by_off.entry(e.off).or_default().push(*e);
                    by_content.entry((e.ck, e.csz, e.usz, e.kind)).or_default().push(*e);
                }
                let m = Arc::new((by_off, by_content));
                let mut sm = self.slot_maps.lock().unwrap_or_else(|e| e.into_inner());
                if sm.len() > 16 {
                    sm.clear();
                }
                sm.insert(key, m.clone());
                m
            }
        };
        let same = maps.1.get(&(slot.ck, slot.csz, slot.usz, slot.kind))?;
        if same.len() != 1 || (same[0].dup != 0) != (slot.dup != 0) {
            return None;
        }
        if maps.0.get(&same[0].off).map_or(0, Vec::len) != 1 {
            return None;
        }
        Some(same[0])
    }

    fn load(&self, key: &str) -> Option<Plan> {
        let path = self.plan_path(key, "plan")?;
        let data = std::fs::read(&path).ok()?;
        let parsed = (|| -> Option<Plan> {
            if data.get(..5)? != MAGIC {
                return None;
            }
            let n = u32::from_le_bytes(data.get(5..9)?.try_into().ok()?) as usize;
            let head: Head = serde_json::from_slice(data.get(9..9 + n)?).ok()?;
            let mut pos = 9 + n;
            let mut chunks = Vec::new();
            for (rel, slot, size) in head.chunks {
                chunks.push((self.abs(&rel), Entry::from(slot), Arc::new(data.get(pos..pos + size)?.to_vec())));
                pos += size;
            }
            let attachment = Arc::new(data.get(pos..pos + head.attachment)?.to_vec());
            Some(Plan {
                chunks,
                used_pool: head.pool.into_iter().collect(),
                used_slots: head.slots.into_iter().map(|(rel, ph)| (wkey(&self.abs(&rel)), ph)).collect(),
                tables: head.tables.into_iter().map(|(rel, tid)| (self.abs(&rel), tid)).collect(),
                meta: head.meta,
                attachment,
            })
        })();
        if parsed.is_none() {
            eprintln!("[WADALIGN] Okunamayan plan atlandı: {key}");
        }
        parsed
    }

    pub fn put(&self, key: &str, mut plan: Plan) {
        let version = game_version(&self.final_dir);
        if plan.meta.game.is_empty() {
            plan.meta.game = version;
        }
        let plan = Arc::new(plan);
        self.remember(key, plan.clone());
        let Some(path) = self.plan_path(key, "plan") else { return };
        let mut rel_of: HashMap<String, String> = HashMap::new();
        for w in plan.tables.keys().chain(plan.chunks.iter().map(|c| &c.0)) {
            rel_of.entry(wkey(w)).or_insert_with(|| self.rel(w));
        }
        let head = Head {
            chunks: plan.chunks.iter().map(|(w, s, c)| (self.rel(w), SlotJ::from(s), c.len())).collect(),
            pool: {
                let mut p: Vec<u64> = plan.used_pool.iter().copied().collect();
                p.sort();
                p
            },
            slots: plan.used_slots.iter().filter_map(|(wk, ph)| rel_of.get(wk).map(|r| (r.clone(), *ph))).collect(),
            tables: plan.tables.iter().map(|(w, t)| (self.rel(w), t.clone())).collect(),
            meta: plan.meta.clone(),
            attachment: plan.attachment.len(),
        };
        let write = || -> std::io::Result<()> {
            use std::io::Write;
            let raw = serde_json::to_vec(&head).map_err(std::io::Error::other)?;
            std::fs::create_dir_all(path.parent().unwrap())?;
            let tmp = path.with_extension("tmp");
            {
                let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
                f.write_all(MAGIC)?;
                f.write_all(&(raw.len() as u32).to_le_bytes())?;
                f.write_all(&raw)?;
                for c in &plan.chunks {
                    f.write_all(&c.2)?;
                }
                f.write_all(&plan.attachment)?;
                f.flush()?;
            }
            std::fs::rename(&tmp, &path)
        };
        if let Err(e) = write() {
            eprintln!("[WADALIGN] Plan kaydedilemedi: {e}");
            return;
        }
        self.trim_disk();
    }

    /// *keys*'ten yerleşimi en eski saklanmış olan (diskte yoksa ilki): yeni bir
    /// yerleşimin yerini aldığı.
    pub fn oldest(&self, keys: &[String]) -> String {
        let age = |k: &String| {
            self.plan_path(k, "plan")
                .and_then(|p| std::fs::metadata(p).ok())
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        };
        keys.iter().min_by_key(|k| age(k)).cloned().unwrap_or_default()
    }

    pub fn drop_key(&self, key: &str) {
        self.memory.lock().unwrap_or_else(|e| e.into_inner()).retain(|(k, _)| k != key);
        if let Some(p) = self.plan_path(key, "plan") {
            let _ = std::fs::remove_file(p);
        }
    }

    /// *key*'in oyunun dosyalarına hâlâ uyan bir planı var mı.
    pub fn is_current(&self, key: &str, table_id: TableId) -> bool {
        let mem = self.memory.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| k == key).map(|(_, p)| p.clone());
        let plan = match mem {
            Some(p) => p,
            None => match self.load(key) {
                Some(p) => Arc::new(p),
                None => return false,
            },
        };
        let slots: Vec<(PathBuf, Entry)> = plan.chunks.iter().map(|(w, s, _)| (w.clone(), *s)).collect();
        self.fits(&plan.tables, &slots, &plan.meta, table_id).is_some()
    }

    fn remember(&self, key: &str, plan: Arc<Plan>) {
        let mut mem = self.memory.lock().unwrap_or_else(|e| e.into_inner());
        mem.retain(|(k, _)| k != key);
        mem.push((key.to_string(), plan));
        let mut total: usize = mem.iter().map(|(_, p)| p.size()).sum();
        while total > MEMORY_LIMIT && mem.len() > 1 {
            let (_, old) = mem.remove(0);
            total -= old.size();
        }
    }

    fn trim_disk(&self) {
        let Some(folder) = &self.folder else { return };
        let Ok(rd) = std::fs::read_dir(folder) else { return };
        let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = rd
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "plan"))
            .filter_map(|e| {
                let m = e.metadata().ok()?;
                Some((m.modified().ok()?, m.len(), e.path()))
            })
            .collect();
        files.sort();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        let mut i = 0;
        while total > DISK_LIMIT && files.len() - i > 1 {
            total -= files[i].1;
            let _ = std::fs::remove_file(&files[i].2);
            i += 1;
        }
    }
}

/// Bir oyun klasörünün planları: oturum boyunca her kurulum paylaşır.
pub fn shared_plans(folder: Option<&Path>, final_dir: &Path) -> Arc<PlanCache> {
    static CACHES: OnceLock<Mutex<HashMap<(Option<PathBuf>, PathBuf), Arc<PlanCache>>>> = OnceLock::new();
    let map = CACHES.get_or_init(|| Mutex::new(HashMap::new()));
    map.lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry((folder.map(Path::to_path_buf), final_dir.to_path_buf()))
        .or_insert_with(|| Arc::new(PlanCache::new(folder, final_dir)))
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_stable() {
        let k = variant_keys("abc", "");
        assert_eq!(k.len(), VARIANTS);
        assert_eq!(k, variant_keys("abc", ""));
        assert_ne!(k, variant_keys("abc", "x"));
        assert_eq!(k[0].len(), 24);
    }

    #[test]
    fn put_then_get_from_disk() {
        let dir = std::env::temp_dir().join(format!("wa-plans-{}", std::process::id()));
        let fin = dir.join("FINAL");
        std::fs::create_dir_all(&fin).unwrap();
        let wad = fin.join("A.wad.client");
        let slot = Entry { idx: 1, off: 10, csz: 4, usz: 8, ck: 99, kind: 3, dup: 0 };
        let plan = Plan {
            chunks: vec![(wad.clone(), slot, Arc::new(vec![1, 2, 3, 4]))],
            used_pool: [5u64].into(),
            used_slots: [(wkey(&wad), 7u64)].into(),
            tables: [(wad.clone(), "t1".to_string())].into(),
            meta: Meta::default(),
            attachment: Arc::new(vec![9]),
        };
        PlanCache::new(Some(&dir.join("plans")), &fin).put("k", plan);
        let fresh = PlanCache::new(Some(&dir.join("plans")), &fin);
        let same = |_: &Path| Some("t1".to_string());
        let got = fresh.get("k", &same).unwrap();
        assert_eq!(*got.chunks[0].2, vec![1, 2, 3, 4]);
        assert_eq!(got.chunks[0].1, slot);
        assert!(got.used_slots.contains(&(wkey(&wad), 7)));
        assert_eq!(*got.attachment, vec![9]);
        // Tablo değişti, WAD okunamıyor: plan uymaz ve silinir
        let other = |_: &Path| Some("t2".to_string());
        assert!(fresh.get("k", &other).is_none());
        assert!(!fresh.is_current("k", &same));
        let _ = std::fs::remove_dir_all(dir);
    }
}
