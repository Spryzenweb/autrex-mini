//! WadAlign ile kostüm yaması (Windows), LTK'sız.
//!
//! Seçim ekranında yama önceden kurulur (`prepare`), oyunun asıl baytları diske
//! saklanır. Eşikte (`apply`) yalnızca yazılır: birkaç milisaniye. Oyun açılınca
//! süreci izlenir (`watch_game`), kapanır kapanmaz (maç sonu, çökme, Alt+F4)
//! dosyalar geri alınır. Autrex çökerse bir sonraki açılış geri alır
//! (`recover_at_startup`).
//!
//! Oyunun dosyalarına tek kilit altında dokunulur: kurulum, yazma ve geri alma
//! hiçbir zaman aynı anda olmaz.

#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

use super::build::{BuildError, Check, Patch, PatchBuilder};
use super::patch::{PatchError, PatchStore};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// Oyunun dosyalarına dokunan her iş (kurulum, yazma, geri alma) bunu tutar.
static FILES_LOCK: Mutex<()> = Mutex::new(());
/// Her yeni istek bir artırır: eski bir önceden kurulum kendiliğinden durur.
static PREPARE_GEN: AtomicU64 = AtomicU64::new(0);
static CLOSING: AtomicBool = AtomicBool::new(false);
static PREPARED: Mutex<Option<Prepared>> = Mutex::new(None);
/// Şu an önceden kurulan seçim.
static PREPARING: Mutex<Option<Key>> = Mutex::new(None);
/// Çıkışı izlenen oyun süreçleri (pid).
static WATCHED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

type Key = (Option<i64>, Vec<(String, u64, u128)>);

enum Built {
    Ready(Patch),
    Unsupported(String),
}

struct Prepared {
    key: Key,
    built: Built,
}

#[derive(Debug)]
pub enum ApplyError {
    /// Bu seçimden hiçbir paket yerleşemiyor.
    Unsupported(String),
    /// Oyun zaten açık: dosyaları şimdi değiştirilemez.
    GameRunning,
    /// Bir oyun dosyasını başka bir program tutuyor (antivirüs, arkada kalan oyun).
    Locked(String),
    Failed(String),
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApplyError::Unsupported(e) => write!(f, "WadAlign bu modu yazamıyor: {e}"),
            ApplyError::GameRunning => write!(f, "Game already started: the skin will be applied next match"),
            ApplyError::Locked(e) => write!(f, "A League file is in use by another program ({e}). Close League of Legends.exe in Task Manager, or add League's folder to your antivirus exclusions."),
            ApplyError::Failed(e) => write!(f, "{e}"),
        }
    }
}

fn lock_files() -> std::sync::MutexGuard<'static, ()> {
    FILES_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn state_dir() -> Option<PathBuf> {
    crate::platform::app_data_root().map(|r| r.join("autrex-mini").join("wadalign"))
}

fn store() -> Option<&'static PatchStore> {
    static STORE: OnceLock<Option<PatchStore>> = OnceLock::new();
    STORE.get_or_init(|| state_dir().map(|d| PatchStore::new(&d))).as_ref()
}

/// League'in `Game/DATA/FINAL` klasörü (oyun yolu kurulum kökü ya da Game klasörü olabilir).
pub fn final_dir(game: &Path) -> Option<PathBuf> {
    [game.join("DATA").join("FINAL"), game.join("Game").join("DATA").join("FINAL")]
        .into_iter()
        .find(|p| p.join("Global.wad.client").is_file())
}

fn key_of(packages: &[PathBuf], map_id: Option<i64>) -> Option<Key> {
    let mut ids = Vec::new();
    for p in packages {
        let m = std::fs::metadata(p).ok()?;
        let t = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
        ids.push((p.to_string_lossy().to_lowercase(), m.len(), t));
    }
    Some((map_id, ids))
}

// -------------------------------------------------------------- oyun süreci

/// Açık oyun süreçleri (pid, açılış ms), bu seçimden önce açılıp arkada kalanlar hariç.
fn game_pids() -> Vec<u32> {
    crate::platform::game_pids()
}

fn game_runs() -> bool {
    !game_pids().is_empty()
}

/// *pids*'teki her süreç kapanana kadar bekler (işletim sistemi beklemesi, yoklama yok).
/// false: biri beklenemiyor (Windows tutamaç vermedi).
fn wait_for_exit(pids: &[u32]) -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, WAIT_FAILED};
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE};
        for &pid in pids {
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                let err = unsafe { GetLastError() };
                if err == ERROR_INVALID_PARAMETER {
                    continue; // zaten kapanmış
                }
                eprintln!("[WADALIGN] Oyunun (pid {pid}) kapanması beklenemiyor: Windows hatası {err}");
                return false;
            }
            let r = unsafe { WaitForSingleObject(handle, INFINITE) };
            unsafe { CloseHandle(handle) };
            if r == WAIT_FAILED {
                eprintln!("[WADALIGN] Oyunun (pid {pid}) kapanması beklenemedi");
                return false;
            }
        }
        true
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = pids;
        false
    }
}

// ------------------------------------------------------------------ kurulum

fn build(final_dir: &Path, packages: &[PathBuf], map_id: Option<i64>, cancelled: Check) -> Result<Built, BuildError> {
    let mut b = PatchBuilder::new(final_dir, map_id, Some(cancelled))?;
    b.set_index_dir(state_dir().map(|d| d.join("index")));
    b.set_plan_dir(state_dir().map(|d| d.join("plans")));
    let (placed, left_out) = b.add_all(packages)?;
    if placed.is_empty() && !packages.is_empty() {
        return Ok(Built::Unsupported(left_out.join("; ")));
    }
    Ok(Built::Ready(b.patch()?))
}

/// Dosyalar oyunun kendi baytları olmalı (kurulum onları okur): kalan bir yama geri alınır.
fn restore_before_build(store: &PatchStore, final_dir: &Path, stop: &dyn Fn() -> bool) -> Result<(), ApplyError> {
    if !store.applied() {
        return Ok(());
    }
    match store.restore(LOCK_TIMEOUT, stop, Some(final_dir)) {
        Ok(true) => Ok(()),
        Ok(false) => Err(ApplyError::Failed("A patch from an earlier game could not be taken out yet".into())),
        Err(PatchError::RecordLost(e)) => {
            // Kurulum hâlâ yama taşıyan her oyun dosyasını reddeder (GameFilesPatched)
            report_repair(&e);
            Ok(())
        }
        Err(PatchError::WadLocked(e)) => Err(ApplyError::Locked(e)),
        Err(PatchError::Failed(e)) => Err(ApplyError::Failed(e)),
    }
}

fn report_repair(e: &str) {
    eprintln!("[WADALIGN] HATA oyunun dosyaları geri alınamadı ({e}): League onarılmalı (Riot Client > League of Legends > Ayarlar > Onar)");
    eprintln!("[WADALIGN] record lost");
}

/// Seçim ekranında: *packages* için yamayı önceden kurar ve oyunun baytlarını
/// saklar. Eşik geldiğinde `apply` bunu yalnızca yazar. Yeni bir istek (başka
/// seçim ya da eşik) bunu durdurur. true: bu modlar WadAlign ile yazılabiliyor.
pub fn prepare(final_dir: &Path, packages: &[PathBuf], map_id: Option<i64>) -> Result<bool, String> {
    let Some(store) = store() else { return Err("no state folder".into()) };
    let Some(key) = key_of(packages, map_id) else { return Err("a mod file is missing".into()) };
    let ticket = PREPARE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(p) = PREPARED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if p.key == key {
            return Ok(matches!(p.built, Built::Ready(_)));
        }
    }
    let _g = lock_files();
    let superseded = move || PREPARE_GEN.load(Ordering::SeqCst) != ticket || CLOSING.load(Ordering::SeqCst);
    if superseded() {
        return Err("superseded".into());
    }
    // Oyun açıkken dosyalara dokunulmaz (önceki maçın yaması hâlâ yazılı olabilir)
    if game_runs() {
        return Err("the game runs".into());
    }
    restore_before_build(store, final_dir, &superseded).map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let cancelled: Check = Arc::new(move || superseded() || game_runs());
    *PREPARING.lock().unwrap_or_else(|e| e.into_inner()) = Some(key.clone());
    let built = build(final_dir, packages, map_id, cancelled);
    *PREPARING.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let built = built.map_err(|e| e.to_string())?;
    let ok = match built {
        Built::Ready(mut patch) => {
            store.keep_originals(&mut patch);
            eprintln!(
                "[WADALIGN] Önceden kuruldu: {} ({} B, {} WAD, {:.1} sn)",
                patch.skins.join(", "),
                patch.size(),
                patch.wads.len(),
                t0.elapsed().as_secs_f32()
            );
            *PREPARED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Prepared { key, built: Built::Ready(patch) });
            true
        }
        Built::Unsupported(e) => {
            eprintln!("[WADALIGN] WadAlign bu seçimden hiçbir paketi yerleştiremedi ({e})");
            *PREPARED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Prepared { key, built: Built::Unsupported(e) });
            false
        }
    };
    Ok(ok)
}

/// Eşik: *packages*'ı oyunun dosyalarına yazar (önceden kurulduysa yalnızca yazar).
/// *stop*: yama durduruldu mu. Döner: yazılan kostümlerin adları.
pub fn apply(final_dir: &Path, packages: &[PathBuf], map_id: Option<i64>, stop: &(dyn Fn() -> bool + Sync)) -> Result<Vec<String>, ApplyError> {
    let Some(store) = store() else { return Err(ApplyError::Failed("no state folder".into())) };
    let t0 = Instant::now();
    let key = key_of(packages, map_id);
    // Başka bir seçimin önceden kurulumu şimdi durur; bu seçiminki sürer (daha ileride)
    let same = key.is_some() && *PREPARING.lock().unwrap_or_else(|e| e.into_inner()) == key;
    if !same {
        PREPARE_GEN.fetch_add(1, Ordering::SeqCst);
    }
    let _g = lock_files();
    if CLOSING.load(Ordering::SeqCst) {
        return Err(ApplyError::Failed("Autrex is closing".into()));
    }
    let cancelled = || stop() || game_runs();
    if game_runs() {
        return Err(ApplyError::GameRunning);
    }
    restore_before_build(store, final_dir, stop)?;
    let taken = PREPARED.lock().unwrap_or_else(|e| e.into_inner()).take();
    let (mut patch, mut prepared) = match taken {
        Some(p) if Some(&p.key) == key.as_ref() => match p.built {
            Built::Ready(patch) => (patch, true),
            Built::Unsupported(e) => return Err(ApplyError::Unsupported(e)),
        },
        _ => (build_now(final_dir, packages, map_id, stop)?, false),
    };
    let t_apply = Instant::now();
    loop {
        if cancelled() {
            return Err(if stop() { ApplyError::Failed("stopped".into()) } else { ApplyError::GameRunning });
        }
        match store.apply(&mut patch, LOCK_TIMEOUT, &cancelled) {
            Ok(()) => break,
            Err(PatchError::WadLocked(e)) => return Err(ApplyError::Locked(e)),
            Err(e) if prepared && !cancelled() => {
                // Önceden kurulduktan sonra oyunun dosyaları değişti: hiçbir şey yazılmadı
                eprintln!("[WADALIGN] Önceden kurulan yama artık uymuyor ({e}): yeniden kuruluyor");
                patch = build_now(final_dir, packages, map_id, stop)?;
                prepared = false;
            }
            Err(PatchError::RecordLost(e)) => {
                report_repair(&e);
                return Err(ApplyError::Failed(e));
            }
            Err(e) => {
                if cancelled() && !stop() {
                    return Err(ApplyError::GameRunning);
                }
                return Err(ApplyError::Failed(e.to_string()));
            }
        }
    }
    eprintln!(
        "[WADALIGN] Yazıldı: {} — {} B, {} WAD ({}, yazma {} ms, toplam {} ms)",
        patch.skins.join(", "),
        patch.size(),
        patch.wads.len(),
        if prepared { "önceden kuruldu".to_string() } else { format!("kurulum {:.2} sn", (t_apply - t0).as_secs_f32()) },
        t_apply.elapsed().as_millis(),
        t0.elapsed().as_millis()
    );
    Ok(patch.skins.clone())
}

fn build_now(final_dir: &Path, packages: &[PathBuf], map_id: Option<i64>, stop: &(dyn Fn() -> bool + Sync)) -> Result<Patch, ApplyError> {
    // Kurulum başka bir iş parçacığında da çalışabilir: durdurma bayrakla taşınır
    let halt = Arc::new(AtomicBool::new(false));
    let h = halt.clone();
    let cancelled: Check = Arc::new(move || h.load(Ordering::SeqCst) || CLOSING.load(Ordering::SeqCst) || game_runs());
    let r = std::thread::scope(|s| {
        let job = s.spawn(|| build(final_dir, packages, map_id, cancelled));
        while !job.is_finished() {
            if stop() {
                halt.store(true, Ordering::SeqCst);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        job.join().unwrap_or_else(|_| Err(BuildError::Other("the build panicked".into())))
    });
    match r {
        Ok(Built::Ready(p)) => Ok(p),
        Ok(Built::Unsupported(e)) => Err(ApplyError::Unsupported(e)),
        Err(BuildError::Unsupported(e)) => Err(ApplyError::Unsupported(e)),
        Err(BuildError::Cancelled) => Err(if stop() { ApplyError::Failed("stopped".into()) } else { ApplyError::GameRunning }),
        Err(BuildError::GameFilesPatched(e)) => {
            report_repair(&e);
            Err(ApplyError::Failed(format!("League's files hold an old patch: repair the game ({e})")))
        }
        Err(e) => Err(ApplyError::Failed(e.to_string())),
    }
}

// --------------------------------------------------------------- geri alma

/// Dosya kilidi altında geri alır; hiç hata vermez. true: yamadan bir şey kalmadı.
fn restore_locked(store: &PatchStore, final_dir: Option<&Path>) -> bool {
    match store.restore(LOCK_TIMEOUT, &|| false, final_dir) {
        Ok(true) => true,
        Ok(false) => {
            eprintln!("[WADALIGN] Bazı oyun dosyaları henüz geri alınamadı: bir sonraki geri almada denenir");
            false
        }
        Err(PatchError::RecordLost(e)) => {
            report_repair(&e);
            true
        }
        Err(e) => {
            eprintln!("[WADALIGN] Oyunun dosyaları geri alınamadı: {e}");
            false
        }
    }
}

/// The game closed soon after it opened with a patch in it (most often a
/// custom mod made for an older game patch): seconds and the packages written.
static CRASH_HINT: Mutex<Option<(u64, Vec<String>)>> = Mutex::new(None);

/// Taken once: the window says it a single time.
pub fn take_crash_hint() -> Option<(u64, Vec<String>)> {
    CRASH_HINT.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// A game that closes this soon after it opened did not end normally.
const CRASH_SECS: u64 = 90;

fn restore_after_exit(mut pids: Vec<u32>, final_dir: Option<PathBuf>) {
    let Some(store) = store() else { return };
    let started = Instant::now();
    let written = store.applied_skins();
    let mut first = true;
    while !pids.is_empty() {
        if !wait_for_exit(&pids) {
            eprintln!("[WADALIGN] Kostüm bir sonraki lobide, maçta ya da Autrex açılışında çıkarılacak");
            WATCHED.lock().unwrap_or_else(|e| e.into_inner()).clear();
            return;
        }
        let secs = started.elapsed().as_secs();
        if first && secs < CRASH_SECS && !written.is_empty() {
            eprintln!("[WADALIGN] Oyun açıldıktan {secs} sn sonra kapandı (çökme olabilir): {}", written.join(", "));
            *CRASH_HINT.lock().unwrap_or_else(|e| e.into_inner()) = Some((secs, written.clone()));
        }
        first = false;
        // Bu arada yeniden açılan oyun (yeniden bağlanma) da beklenir
        pids = game_pids();
    }
    WATCHED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let _g = lock_files();
    if restore_locked(store, final_dir.as_deref()) {
        eprintln!("[WADALIGN] Oyunun dosyaları kendi hâline döndü");
    }
}

fn spawn_exit_watch(pids: Vec<u32>, final_dir: Option<PathBuf>) {
    {
        let mut w = WATCHED.lock().unwrap_or_else(|e| e.into_inner());
        if !w.is_empty() && w.iter().any(|p| pids.contains(p)) {
            return; // bu oyun zaten izleniyor
        }
        *w = pids.clone();
    }
    let spawned = std::thread::Builder::new().name("autrex-wadalign-restore".into()).spawn(move || restore_after_exit(pids, final_dir));
    if spawned.is_err() {
        WATCHED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// Oyun açıldı: yama, oyunun süreci kapandığı an geri alınır. Henüz süreç
/// yoksa hiçbir şey yapılmaz (yamayı daha yükleyecek bir oyundan önce asla geri alınmaz).
pub fn watch_game(final_dir: Option<&Path>) {
    let Some(store) = store() else { return };
    let _g = lock_files();
    if !store.applied() {
        return;
    }
    let pids = game_pids();
    if pids.is_empty() {
        return;
    }
    eprintln!("[WADALIGN] Oyun açık: kapanınca dosyaları geri alınacak");
    spawn_exit_watch(pids, final_dir.map(Path::to_path_buf));
}

/// Yama bitti (durduruldu ya da maç bitti): şimdi ya da oyun kapanınca geri al.
pub fn restore(final_dir: Option<&Path>) {
    PREPARE_GEN.fetch_add(1, Ordering::SeqCst);
    let Some(store) = store() else { return };
    let _g = lock_files();
    if !store.applied() {
        return;
    }
    let pids = game_pids();
    if pids.is_empty() {
        if restore_locked(store, final_dir) {
            eprintln!("[WADALIGN] Oyunun dosyaları kendi hâline döndü");
        }
        return;
    }
    eprintln!("[WADALIGN] Oyun hâlâ açık: kostüm oyun kapanınca çıkarılacak");
    spawn_exit_watch(pids, final_dir.map(Path::to_path_buf));
}

/// In the background: makes and keeps the placements (plans) of *packages*,
/// writing nothing, so a later apply finds them ready. A new apply, the game
/// starting or the app closing stops it (it goes on another time).
/// The number of packages placed.
pub fn warm_plans(final_dir: &Path, packages: &[PathBuf]) -> usize {
    if CLOSING.load(Ordering::SeqCst) || applied() || game_runs() {
        return 0;
    }
    let ticket = PREPARE_GEN.load(Ordering::SeqCst);
    let _g = lock_files();
    let stale = move || PREPARE_GEN.load(Ordering::SeqCst) != ticket || CLOSING.load(Ordering::SeqCst);
    if stale() || applied() || game_runs() {
        return 0;
    }
    let cancelled: Check = Arc::new(move || stale() || game_runs());
    let t0 = Instant::now();
    let mut done = 0;
    for p in packages {
        // Each package alone: its own placement is the one kept and used first
        let r = PatchBuilder::new(final_dir, None, Some(cancelled.clone())).and_then(|mut b| {
            b.set_index_dir(state_dir().map(|d| d.join("index")));
            b.set_plan_dir(state_dir().map(|d| d.join("plans")));
            b.add(p)
        });
        match r {
            Ok(()) => done += 1,
            Err(BuildError::Cancelled) => {
                eprintln!("[WADALIGN] Background placement stopped after {done} packages");
                return done;
            }
            Err(e) => eprintln!("[WADALIGN] {}: {e}", p.display()),
        }
    }
    eprintln!("[WADALIGN] Placed ahead: {done} packages ({:.1} s)", t0.elapsed().as_secs_f32());
    done
}

pub fn applied() -> bool {
    store().is_some_and(|s| s.applied())
}

/// Autrex kapanıyor: artık yazılmaz; oyun dosyaları tutmuyorsa yama şimdi geri alınır
/// (tutuyorsa bir sonraki açılış alır).
pub fn shutdown() {
    CLOSING.store(true, Ordering::SeqCst);
    PREPARE_GEN.fetch_add(1, Ordering::SeqCst);
    let Some(store) = store() else { return };
    let _g = lock_files();
    if store.applied() && !game_runs() && restore_locked(store, None) {
        eprintln!("[WADALIGN] Oyunun dosyaları kendi hâline döndü");
    }
}

/// Öldürülen ya da çöken bir Autrex'in oyun dosyalarında bıraktığını geri alır
/// (oyun açıksa o kapanınca). Hiç hata vermez.
/// Oyunun nesne dizinini (oyun verisi düzenlemeleri için) arka planda hazırlar:
/// yama yazılıyken ya da oyun açıkken değil (dosyalar oyununki değil).
pub fn warm_index(game: &Path) {
    let (Some(final_dir), Some(dir)) = (final_dir(game), state_dir()) else { return };
    if applied() || game_runs() {
        return;
    }
    let index = super::objindex::shared_game_index(&final_dir, Some(&dir.join("index")));
    index.warm(&|| CLOSING.load(Ordering::SeqCst) || game_runs() || applied());
}

pub fn recover_at_startup() {
    let Some(store) = store() else { return };
    if !store.applied() {
        return;
    }
    let skins = store.applied_skins().join(", ");
    let pids = game_pids();
    if !pids.is_empty() {
        eprintln!("[WADALIGN] Önceki oturumun yaması ({skins}) hâlâ yazılı ve oyun açık: oyun kapanınca geri alınacak");
        spawn_exit_watch(pids, None);
        return;
    }
    eprintln!("[WADALIGN] Önceki oturumun yamalı bıraktığı oyun dosyaları geri alınıyor ({skins})");
    let _g = lock_files();
    if restore_locked(store, None) {
        eprintln!("[WADALIGN] Oyunun dosyaları kendi hâline döndü");
    }
}

/// Yama yazıldı: oyunun süreci görünür görünmez (en fazla 15 dk) çıkışı izlenir.
/// Faz olayları da `watch_game` çağırır; bu, olay oyun süreci açılmadan gelirse diye.
pub fn arm_watch(final_dir: Option<PathBuf>) {
    let _ = std::thread::Builder::new().name("autrex-wadalign-arm".into()).spawn(move || {
        let until = Instant::now() + Duration::from_secs(4 * 60 * 60);
        while Instant::now() < until && applied() && !CLOSING.load(Ordering::SeqCst) {
            if !WATCHED.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                return;
            }
            if game_runs() {
                watch_game(final_dir.as_deref());
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

/// Yazılı yamanın paketleri (yoksa boş).
pub fn applied_names() -> Vec<String> {
    match store() {
        Some(s) if s.applied() => s.applied_skins(),
        _ => Vec::new(),
    }
}
