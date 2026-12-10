//! Bir yamayı oyunun WAD'larına yerinde yazar ve geri alır.
//!
//! Yama uygulanırken slotlarının asıl baytları saklanır, applied.json nereye
//! döneceklerini söyler (json'un varlığı yamanın uygulandığını gösterir). Asıl
//! baytlar <durum klasörü>/originals.pack'te (önceden kurulan yama onları
//! eşikten önce oraya koyar) ya da applied.bin'de. Hepsi, bir oyun dosyasının
//! ilk baytı değişmeden önce diske yazılıp boşaltılır: çöken bir Autrex bir
//! sonraki açılışta geri yükler.
//!
//! Her WAD yazılmak için açılamıyorsa, yamanın kurulduğu sürüm değilse (boyut,
//! başlık, tablo) ya da bir slot oyunun baytlarını tutmuyorsa hiçbir şey
//! yazılmaz. Ev sahipleri (Global, haritalar) önce, şampiyonlar en son yazılır;
//! ters sırada geri alınır, geri alınamayan ilk WAD'da durulur.

use super::build::Patch;
use super::wad::{content_digest, file_name, head_and_toc_of, read_head_and_toc, sha256_hex};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STATE_VERSION: u64 = 2;
const PACK_LIMIT: u64 = 512 * 1024 * 1024;
const LOCK_RETRY: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub enum PatchError {
    /// Yazılamıyor ya da geri alınamıyor (hiçbir şey yazılmadı ya da hepsi geri alındı).
    Failed(String),
    /// Bir oyun WAD'ını başka bir program tutuyor (League, bir antivirüs).
    WadLocked(String),
    /// Uygulanan yamanın kaydı kullanılamıyor: oyunun onarılması gerekir.
    RecordLost(String),
}

impl std::fmt::Display for PatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PatchError::Failed(e) => write!(f, "{e}"),
            PatchError::WadLocked(e) => write!(f, "dosya kullanımda: {e}"),
            PatchError::RecordLost(e) => write!(f, "yama kaydı kayıp: {e}"),
        }
    }
}

type PResult<T> = Result<T, PatchError>;

fn failed(e: impl std::fmt::Display) -> PatchError {
    PatchError::Failed(e.to_string())
}

/// Başka bir programın tuttuğu dosya: Windows'ta paylaşım/kilit ihlali.
fn is_locked(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(32) | Some(33))
}

fn write_durably(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_file_name(format!("{}.tmp", file_name(path)));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

fn open_rw(path: &Path, timeout: Duration, cancelled: &dyn Fn() -> bool) -> PResult<File> {
    let deadline = Instant::now() + timeout;
    loop {
        match OpenOptions::new().read(true).write(true).open(path) {
            Ok(f) => return Ok(f),
            Err(e) if is_locked(&e) => {
                if Instant::now() >= deadline || cancelled() {
                    return Err(PatchError::WadLocked(format!("{} is in use by another program", file_name(path))));
                }
                std::thread::sleep(LOCK_RETRY);
            }
            Err(e) => return Err(failed(format!("cannot open {}: {e}", file_name(path)))),
        }
    }
}

fn ns(t: std::io::Result<SystemTime>) -> u64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos() as u64).unwrap_or(0)
}

/// Dosyaya erişim ve değişiklik zamanlarını geri verir (elden geldiğince).
fn keep_times(path: &Path, times: Option<&Value>) {
    let Some(t) = times.and_then(|v| v.as_array()) else { return };
    let (Some(a), Some(m)) = (t.first().and_then(|v| v.as_u64()), t.get(1).and_then(|v| v.as_u64())) else { return };
    if a == 0 || m == 0 {
        return;
    }
    let Ok(f) = OpenOptions::new().write(true).open(path) else { return };
    let times = std::fs::FileTimes::new().set_accessed(UNIX_EPOCH + Duration::from_nanos(a)).set_modified(UNIX_EPOCH + Duration::from_nanos(m));
    let _ = f.set_times(times);
}

fn read_exact_at(f: &mut File, off: u64, n: usize) -> std::io::Result<Vec<u8>> {
    f.seek(SeekFrom::Start(off))?;
    let mut buf = vec![0u8; n];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

/// Slotların asıl baytları, özetleriyle: tek dosya, sonuna eklenir. Kayıt:
/// [RWO1][özet 16 bayt][boyut u64][baytlar].
struct OriginalsPack {
    path: PathBuf,
    index: Option<HashMap<String, (u64, usize)>>,
    end: u64,
    size: u64,
    checked: HashSet<String>,
}

const PACK_MAGIC: &[u8; 4] = b"RWO1";
const PACK_HEAD: u64 = 4 + 16 + 8;

impl OriginalsPack {
    fn new(path: PathBuf) -> Self {
        OriginalsPack { path, index: None, end: 0, size: 0, checked: HashSet::new() }
    }

    fn file_size(&self) -> u64 {
        std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
    }

    fn scan(&mut self) {
        let mut index = HashMap::new();
        let mut end = 0u64;
        let size = self.file_size();
        if let Ok(mut f) = File::open(&self.path) {
            while end + PACK_HEAD <= size {
                let Ok(head) = read_exact_at(&mut f, end, PACK_HEAD as usize) else { break };
                let n = u64::from_le_bytes(head[20..28].try_into().unwrap());
                if &head[..4] != PACK_MAGIC || end + PACK_HEAD + n > size {
                    break;
                }
                index.insert(super::wad::hex(&head[4..20]), (end + PACK_HEAD, n as usize));
                end += PACK_HEAD + n;
            }
        }
        self.index = Some(index);
        self.end = end;
        self.size = size;
        self.checked.clear();
    }

    fn refresh(&mut self) {
        if self.index.is_none() || self.file_size() != self.size {
            self.scan();
        }
    }

    fn has(&self, digest: &str) -> bool {
        self.checked.contains(digest)
    }

    fn read_raw(&self, digest: &str) -> Option<Vec<u8>> {
        let (at, n) = *self.index.as_ref()?.get(digest)?;
        let mut f = File::open(&self.path).ok()?;
        let data = read_exact_at(&mut f, at, n).ok()?;
        (content_digest(&data) == digest).then_some(data)
    }

    fn add(&mut self, items: &[(String, &[u8])]) -> std::io::Result<()> {
        self.refresh();
        let mut new: Vec<(String, &[u8])> = Vec::new();
        for (digest, data) in items {
            if self.checked.contains(digest) || new.iter().any(|(d, _)| d == digest) || content_digest(data) != *digest {
                continue;
            }
            if self.index.as_ref().is_some_and(|i| i.contains_key(digest)) && self.read_raw(digest).is_some() {
                self.checked.insert(digest.clone());
                continue;
            }
            new.push((digest.clone(), data));
        }
        if new.is_empty() {
            return Ok(());
        }
        if let Some(p) = self.path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&self.path)?;
        let mut at = self.end;
        f.set_len(at)?;
        f.seek(SeekFrom::Start(at))?;
        let mut added = Vec::new();
        for (digest, data) in new {
            let raw = (0..16).map(|i| u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).unwrap_or(0)).collect::<Vec<u8>>();
            f.write_all(PACK_MAGIC)?;
            f.write_all(&raw)?;
            f.write_all(&(data.len() as u64).to_le_bytes())?;
            f.write_all(data)?;
            added.push((digest, (at + PACK_HEAD, data.len())));
            at += PACK_HEAD + data.len() as u64;
        }
        f.sync_all()?;
        let index = self.index.get_or_insert_with(HashMap::new);
        for (d, w) in added {
            index.insert(d.clone(), w);
            self.checked.insert(d);
        }
        self.end = at;
        self.size = at;
        Ok(())
    }

    fn read(&mut self, digest: &str) -> Option<Vec<u8>> {
        self.refresh();
        let mut data = self.read_raw(digest);
        if data.is_none() {
            self.scan();
            data = self.read_raw(digest);
        }
        if data.is_some() {
            self.checked.insert(digest.to_string());
        }
        data
    }

    fn start_over(&mut self) {
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return,
        }
        self.index = Some(HashMap::new());
        self.end = 0;
        self.size = 0;
        self.checked.clear();
    }
}

/// Oyunun WAD'larına uygulanan yama (varsa) ve asıl baytları.
pub struct PatchStore {
    state_dir: PathBuf,
    json: PathBuf,
    bin: PathBuf,
    pack: Mutex<OriginalsPack>,
    lock: Mutex<()>,
}

impl PatchStore {
    pub fn new(state_dir: &Path) -> PatchStore {
        PatchStore {
            state_dir: state_dir.to_path_buf(),
            json: state_dir.join("applied.json"),
            bin: state_dir.join("applied.bin"),
            pack: Mutex::new(OriginalsPack::new(state_dir.join("originals.pack"))),
            lock: Mutex::new(()),
        }
    }

    pub fn applied(&self) -> bool {
        self.json.exists()
    }

    pub fn applied_skins(&self) -> Vec<String> {
        std::fs::read_to_string(&self.json)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.get("skins").and_then(|s| s.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()))
            .unwrap_or_default()
    }

    /// Önceden kurulan bir yamanın değiştirdiği slotların oyundaki baytları,
    /// eşikten önce diske: uygulamak o zaman hiçbir şey kopyalamaz.
    pub fn keep_originals(&self, patch: &mut Patch) {
        {
            let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut pack = self.pack.lock().unwrap_or_else(|e| e.into_inner());
            if !self.applied() && pack.file_size() > PACK_LIMIT {
                pack.start_over();
            }
            let items: Vec<(String, &[u8])> =
                patch.wads.iter().flat_map(|w| w.slots.iter()).filter_map(|s| s.orig.as_deref().map(|o| (s.orig_digest.clone(), o))).collect();
            if let Err(e) = pack.add(&items) {
                eprintln!("[WADALIGN] Oyunun baytları önceden saklanamadı: {e} (eşikte saklanır)");
            }
        }
        for w in &mut patch.wads {
            for s in &mut w.slots {
                s.orig = None;
            }
        }
    }

    /// *patch*'i oyunun WAD'larına yazar; slotların asıl baytları önce saklanır.
    /// *cancelled* her WAD'dan önce sorulur: derse yama geri alınır.
    pub fn apply(&self, patch: &mut Patch, lock_timeout: Duration, cancelled: &dyn Fn() -> bool) -> PResult<()> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.applied() {
            return Err(failed("a patch is already applied: restore it first"));
        }
        let (files, state_wads, originals) = self.checked(patch, lock_timeout, cancelled)?;
        let record = || -> std::io::Result<()> {
            std::fs::create_dir_all(&self.state_dir)?;
            write_durably(&self.bin, &originals)?;
            let applied_at = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            let state = json!({
                "version": STATE_VERSION,
                "bin_digest": content_digest(&originals),
                "skins": patch.skins,
                "final_dir": patch.final_dir.to_string_lossy(),
                "applied_at": applied_at,
                "wads": state_wads,
            });
            write_durably(&self.json, serde_json::to_string_pretty(&state).unwrap_or_default().as_bytes())
        };
        if let Err(e) = record() {
            self.discard();
            return Err(failed(format!("cannot save the game's original bytes: {e}")));
        }
        let result = (|| -> PResult<()> {
            for ((w, sw), mut f) in patch.wads.iter().zip(&state_wads).zip(files) {
                if cancelled() {
                    return Err(failed("cancelled: the game started, or the injection was stopped"));
                }
                for s in &w.slots {
                    f.seek(SeekFrom::Start(s.off)).map_err(failed)?;
                    f.write_all(&s.data).map_err(|e| if is_locked(&e) { PatchError::WadLocked(e.to_string()) } else { failed(e) })?;
                }
                drop(f);
                keep_times(&w.game, sw.get("times_ns"));
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                for w in &mut patch.wads {
                    for s in &mut w.slots {
                        s.orig = None;
                    }
                }
                Ok(())
            }
            Err(e) => {
                eprintln!("[WADALIGN] Yama yazılamadı ({e}): geri alınıyor");
                drop(_g);
                if let Err(re) = self.restore(lock_timeout.max(Duration::from_secs(10)), &|| false, None) {
                    eprintln!("[WADALIGN] Yama henüz geri alınamadı: {re}");
                }
                Err(e)
            }
        }
    }

    /// Yamanın WAD'ları yazmak için açık; her biri yamanın kurulduğu sürüm ve her
    /// slot oyunun baytlarını tutuyorsa. Kaydın satırları ve önceden saklanmamış asıllar.
    fn checked(&self, patch: &Patch, lock_timeout: Duration, cancelled: &dyn Fn() -> bool) -> PResult<(Vec<File>, Vec<Value>, Vec<u8>)> {
        let mut files = Vec::new();
        let mut state_wads = Vec::new();
        let mut originals: Vec<u8> = Vec::new();
        let mut pack = self.pack.lock().unwrap_or_else(|e| e.into_inner());
        pack.refresh();
        for w in &patch.wads {
            let name = file_name(&w.game);
            let mut f = open_rw(&w.game, lock_timeout, cancelled)?;
            let meta = f.metadata().map_err(failed)?;
            let (head, toc) = head_and_toc_of(&mut f, &name).map_err(failed)?;
            if meta.len() != w.size || sha256_hex(&[head, toc].concat()) != w.toc_sha256 {
                return Err(failed(format!("{name} is not the version the patch was built for (did the game update?)")));
            }
            let mut rows = Vec::new();
            for s in &w.slots {
                if s.data.len() != s.csz || content_digest(&s.data) != s.new_digest {
                    return Err(failed(format!("{name}: the patch's slot at {} is damaged", s.off)));
                }
                let cur = read_exact_at(&mut f, s.off, s.csz).map_err(|e| failed(format!("cannot read {name}: {e}")))?;
                if content_digest(&cur) != s.orig_digest {
                    return Err(failed(format!("{name}: the slot at {} no longer holds the game's own bytes", s.off)));
                }
                let mut row = json!({"off": s.off, "csz": s.csz, "orig_digest": s.orig_digest, "new_digest": s.new_digest});
                if pack.has(&s.orig_digest) {
                    row["packed"] = json!(true);
                } else {
                    row["orig_at"] = json!(originals.len());
                    originals.extend_from_slice(&cur);
                }
                rows.push(row);
            }
            let mut row = json!({
                "game": w.game.to_string_lossy(),
                "size": w.size,
                "toc_sha256": w.toc_sha256,
                "times_ns": [ns(meta.accessed()), ns(meta.modified())],
                "slots": rows,
            });
            if let Ok(rel) = w.game.strip_prefix(&patch.final_dir) {
                row["rel"] = json!(rel.to_string_lossy().replace('\\', "/"));
            }
            files.push(f);
            state_wads.push(row);
        }
        Ok((files, state_wads, originals))
    }

    fn locate(&self, w: &Value, state: &Value, final_dir: Option<&Path>) -> Option<PathBuf> {
        let game = PathBuf::from(w.get("game")?.as_str()?);
        if game.is_file() {
            return Some(game);
        }
        if let (Some(fd), Some(rel)) = (final_dir, w.get("rel").and_then(|r| r.as_str())) {
            let recorded = state.get("final_dir").and_then(|v| v.as_str()).unwrap_or("");
            if fd.to_string_lossy().to_lowercase() != recorded.to_lowercase() {
                let moved = rel.split('/').fold(fd.to_path_buf(), |p, part| p.join(part));
                if moved.is_file() {
                    eprintln!("[WADALIGN] {}: oyun {} konumuna taşınmış", file_name(&game), fd.display());
                    return Some(moved);
                }
            }
        }
        game.parent().is_some_and(|p| p.is_dir()).then_some(game)
    }

    /// Uygulanan yamanın slotlarının asıl baytlarını geri koyar. true: oyunun
    /// WAD'larında yamadan bir şey kalmadı. false: bir WAD henüz geri alınamadı
    /// (kayıtta kalır). RecordLost: kayıt hiç kullanılamıyor (düşürülür).
    pub fn restore(&self, lock_timeout: Duration, cancelled: &dyn Fn() -> bool, final_dir: Option<&Path>) -> PResult<bool> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.applied() {
            return Ok(true);
        }
        let text = match std::fs::read_to_string(&self.json) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(e) => {
                eprintln!("[WADALIGN] Yama kaydı şu an okunamıyor: {e}");
                return Ok(false);
            }
        };
        let originals = match std::fs::read(&self.bin) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.discard();
                return Err(PatchError::RecordLost(format!("the saved original bytes are gone ({e})")));
            }
            Err(e) => {
                eprintln!("[WADALIGN] Saklanan asıl baytlar şu an okunamıyor: {e}");
                return Ok(false);
            }
        };
        let mut state: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                self.discard();
                return Err(PatchError::RecordLost(format!("the record of the applied patch cannot be read ({e})")));
            }
        };
        let Some(wads) = state.get("wads").and_then(|w| w.as_array()).cloned() else {
            self.discard();
            return Err(PatchError::RecordLost("the record of the applied patch is not one this version knows".into()));
        };
        if state.get("bin_digest").and_then(|d| d.as_str()) != Some(&content_digest(&originals)) {
            self.discard();
            return Err(PatchError::RecordLost("the saved original bytes are damaged".into()));
        }
        let mut packed: HashMap<String, Vec<u8>> = HashMap::new();
        {
            let mut pack = self.pack.lock().unwrap_or_else(|e| e.into_inner());
            for w in &wads {
                for row in w.get("slots").and_then(|s| s.as_array()).into_iter().flatten() {
                    if row.get("packed").and_then(|p| p.as_bool()) == Some(true) {
                        let d = row.get("orig_digest").and_then(|d| d.as_str()).unwrap_or("").to_string();
                        if packed.contains_key(&d) {
                            continue;
                        }
                        match pack.read(&d) {
                            Some(b) => {
                                packed.insert(d, b);
                            }
                            None => {
                                drop(pack);
                                self.discard();
                                return Err(PatchError::RecordLost("the original bytes kept ahead are gone or damaged".into()));
                            }
                        }
                    }
                }
            }
        }
        let original = |row: &Value| -> Option<Vec<u8>> {
            if row.get("packed").and_then(|p| p.as_bool()) == Some(true) {
                return packed.get(row.get("orig_digest")?.as_str()?).cloned();
            }
            let at = row.get("orig_at")?.as_u64()? as usize;
            let n = row.get("csz")?.as_u64()? as usize;
            originals.get(at..at + n).map(|s| s.to_vec())
        };
        let same = |row: &Value, data: &[u8]| row.get("orig_digest").and_then(|d| d.as_str()) == Some(&content_digest(data));
        // Önce şampiyonlar, en son ev sahipleri
        for i in (0..wads.len()).rev() {
            let w = &wads[i];
            let name = w.get("game").and_then(|g| g.as_str()).map(|g| file_name(Path::new(g))).unwrap_or_else(|| "?".into());
            let r = (|| -> Result<(), String> {
                let game = self.locate(w, &state, final_dir).ok_or_else(|| "its folder is not there".to_string())?;
                if !game.exists() {
                    eprintln!("[WADALIGN] {name} yok (oyun güncellemesi ya da onarımı): geri alınacak bir şey yok");
                    return Ok(());
                }
                let size = std::fs::metadata(&game).map_err(|e| e.to_string())?.len();
                let (head, toc) = read_head_and_toc(&game)?;
                if Some(size) != w.get("size").and_then(|s| s.as_u64()) || w.get("toc_sha256").and_then(|t| t.as_str()) != Some(&sha256_hex(&[head, toc].concat())) {
                    eprintln!("[WADALIGN] {name} artık başka bir sürüm (oyun güncellemesi ya da onarımı): geri alınacak bir şey yok");
                    return Ok(());
                }
                let slots = w.get("slots").and_then(|s| s.as_array()).ok_or("no slots")?;
                let slot_at = |s: &Value| -> Result<(u64, usize), String> {
                    Ok((s.get("off").and_then(|o| o.as_u64()).ok_or("off")?, s.get("csz").and_then(|o| o.as_u64()).ok_or("csz")? as usize))
                };
                let mut changed = false;
                {
                    let mut f = File::open(&game).map_err(|e| e.to_string())?;
                    for s in slots {
                        let (off, csz) = slot_at(s)?;
                        if !same(s, &read_exact_at(&mut f, off, csz).map_err(|e| e.to_string())?) {
                            changed = true;
                            break;
                        }
                    }
                }
                if changed {
                    let mut f = open_rw(&game, lock_timeout, cancelled).map_err(|e| e.to_string())?;
                    for s in slots {
                        let (off, csz) = slot_at(s)?;
                        if same(s, &read_exact_at(&mut f, off, csz).map_err(|e| e.to_string())?) {
                            continue;
                        }
                        let orig = original(s).ok_or("the original bytes of a slot are missing")?;
                        f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
                        f.write_all(&orig).map_err(|e| e.to_string())?;
                    }
                    f.sync_all().map_err(|e| e.to_string())?;
                    for s in slots {
                        let (off, csz) = slot_at(s)?;
                        if !same(s, &read_exact_at(&mut f, off, csz).map_err(|e| e.to_string())?) {
                            return Err(format!("the slot at {off} did not take its original bytes"));
                        }
                    }
                }
                keep_times(&game, w.get("times_ns"));
                Ok(())
            })();
            if let Err(e) = r {
                eprintln!("[WADALIGN] {name} henüz geri alınamadı: {e}");
                state["wads"] = Value::Array(wads[..=i].to_vec());
                if let Err(we) = write_durably(&self.json, serde_json::to_string_pretty(&state).unwrap_or_default().as_bytes()) {
                    eprintln!("[WADALIGN] Kayıt güncellenemedi: {we}");
                }
                return Ok(false);
            }
        }
        self.discard();
        Ok(true)
    }

    /// Uygulanan yamayı unutur (oyunun dosyalarında ondan bir şey kalmayınca).
    pub fn discard(&self) {
        for p in [&self.json, &self.bin] {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::build::{SlotPatch, WadPatch};
    use super::*;
    use std::sync::Arc;

    fn fake_wad(dir: &Path) -> PathBuf {
        let mut data = vec![0u8; 272];
        data[0] = b'R';
        data[1] = b'W';
        data.extend(std::iter::repeat(7u8).take(4096));
        let p = dir.join("Test.wad.client");
        std::fs::write(&p, &data).unwrap();
        p
    }

    #[test]
    fn apply_then_restore() {
        let dir = std::env::temp_dir().join(format!("wadalign-patch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let game = fake_wad(&dir);
        let before = std::fs::read(&game).unwrap();
        let (head, toc) = read_head_and_toc(&game).unwrap();
        let orig = before[1000..1100].to_vec();
        let new = vec![9u8; 100];
        let mut patch = Patch {
            wads: vec![WadPatch {
                game: game.clone(),
                size: before.len() as u64,
                toc_sha256: sha256_hex(&[head, toc].concat()),
                slots: vec![SlotPatch {
                    off: 1000,
                    csz: 100,
                    orig_digest: content_digest(&orig),
                    new_digest: content_digest(&new),
                    data: Arc::new(new.clone()),
                    orig: Some(orig.clone()),
                }],
            }],
            skins: vec!["x".into()],
            final_dir: dir.clone(),
        };
        let store = PatchStore::new(&dir.join("state"));
        store.keep_originals(&mut patch);
        store.apply(&mut patch, Duration::from_secs(1), &|| false).unwrap();
        assert!(store.applied());
        assert_eq!(&std::fs::read(&game).unwrap()[1000..1100], &new[..]);
        assert!(store.apply(&mut patch, Duration::from_secs(1), &|| false).is_err());
        assert!(store.restore(Duration::from_secs(1), &|| false, None).unwrap());
        assert!(!store.applied());
        assert_eq!(std::fs::read(&game).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
