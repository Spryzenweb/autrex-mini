//! WAD v3 arşiv yardımcıları.
//!
//! Bir arşiv 272 baytlık başlık, ardından içindekiler tablosu: kayıt başına
//! 32 bayt (yol özeti u64, veri konumu u32, sıkışık boyut u32, açık boyut u32,
//! tür ve bayraklar, sonra saklanan baytların XXH3_64 özeti).

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const HEADER_SIZE: usize = 272;
pub const ENTRY_SIZE: usize = 32;
pub const SKIP_MAGIC: u32 = 0x184D_2A50;

/// İçindekiler tablosunun bir kaydı (bir "slot").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    pub idx: u32,
    pub off: u64,
    pub csz: usize,
    pub usz: usize,
    pub ck: u64,
    pub kind: u8,
    pub dup: u8,
}

pub type Toc = HashMap<u64, Entry>;

pub fn xx3(b: &[u8]) -> u64 {
    xxhash_rust::xxh3::xxh3_64(b)
}

/// content_digest'in tohumu: kayıtlar baytları bununla adlandırır.
const DIGEST_SEED: u64 = 0x526F_7365;

/// Bir slotun baytlarını başkalarından ayıran: tohumlu XXH3_128 (onaltılık).
/// Yamalı ve asıl baytların XXH3_64'ü kasıtlı olarak aynı; bu farklı.
pub fn content_digest(data: &[u8]) -> String {
    format!("{:032x}", xxhash_rust::xxh3::xxh3_128_with_seed(data, DIGEST_SEED))
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex(&h.finalize())
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Bir oyun yolunun arşivdeki anahtarı: küçük harfli yolun XXH64'ü.
pub fn path_hash(path: &str) -> u64 {
    xxhash_rust::xxh64::xxh64(path.to_lowercase().as_bytes(), 0)
}

/// zstd baytlarını açar (birden çok çerçeve ve atlanabilir çerçeveler dahil).
pub fn decompress(buf: &[u8]) -> Result<Vec<u8>, String> {
    zstd::stream::decode_all(buf).map_err(|e| format!("zstd: {e}"))
}

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

/// *chunk*'ın başındaki zstd çerçevesinin bittiği yer; başında tam bir çerçeve
/// yoksa None. Hiçbir şey açılmaz: çerçeve ve blok başlıkları okunur (RFC 8878).
pub fn zstd_frame_end(chunk: &[u8]) -> Option<usize> {
    let n = chunk.len();
    if n < 6 || chunk[..4] != ZSTD_MAGIC {
        return None;
    }
    let descriptor = chunk[4];
    if descriptor & 0x08 != 0 {
        return None;
    }
    let single_segment = descriptor & 0x20 != 0;
    let mut at = 5 + usize::from(!single_segment) + [0, 1, 2, 4][(descriptor & 3) as usize];
    at += [usize::from(single_segment), 2, 4, 8][(descriptor >> 6) as usize];
    loop {
        if at + 3 > n {
            return None;
        }
        let header = chunk[at] as usize | (chunk[at + 1] as usize) << 8 | (chunk[at + 2] as usize) << 16;
        let kind = header >> 1 & 3;
        if kind == 3 {
            return None;
        }
        at += 3 + if kind == 1 { 1 } else { header >> 3 };
        if header & 1 != 0 {
            break;
        }
    }
    if descriptor & 0x04 != 0 {
        at += 4;
    }
    (at <= n).then_some(at)
}

/// Saklanan bir zstd parçasını bir yama mı yazdı: bir zstd çerçevesi ve ardından
/// hizalamayı taşıyan atlanabilir çerçeve. Oyunun kendi parçaları tek çerçeve.
pub fn holds_patch(chunk: &[u8]) -> bool {
    let Some(end) = zstd_frame_end(chunk) else { return false };
    if chunk.len() - end < 8 {
        return false;
    }
    let magic = u32::from_le_bytes(chunk[end..end + 4].try_into().unwrap());
    (0x184D_2A50..=0x184D_2A5F).contains(&magic)
}

/// *data*'yı bir zstd çerçevesi olarak (içerik boyutu yazılı, özetsiz).
pub fn make_frame(data: &[u8], level: i32) -> Result<Vec<u8>, String> {
    zstd::bulk::compress(data, level).map_err(|e| format!("zstd: {e}"))
}

/// *data* bir zstd çerçevesi olarak, sıkıştırma ayarları *size_hint* bayt için
/// seçilmiş (en az 128 KiB pencere): sıfırlarla doldurulmuş bir dosya, yalnız
/// dosyanın sıkıştığı gibi sıkışır, sıfır blokları başına birkaç bayt fazlasıyla.
pub fn make_frame_hint(data: &[u8], level: i32, size_hint: usize) -> Result<Vec<u8>, String> {
    use zstd::zstd_safe::{zstd_sys, CCtx, CParameter};
    let cp = unsafe { zstd_sys::ZSTD_getCParams(level, size_hint.max(128 * 1024) as u64, 0) };
    let mut cctx = CCtx::create();
    let err = |e: usize| format!("zstd: {}", zstd::zstd_safe::get_error_name(e));
    for p in [
        CParameter::WindowLog(cp.windowLog),
        CParameter::ChainLog(cp.chainLog),
        CParameter::HashLog(cp.hashLog),
        CParameter::SearchLog(cp.searchLog),
        CParameter::MinMatch(cp.minMatch),
        CParameter::TargetLength(cp.targetLength),
        CParameter::Strategy(cp.strategy),
        CParameter::ContentSizeFlag(true),
        CParameter::ChecksumFlag(false),
    ] {
        cctx.set_parameter(p).map_err(err)?;
    }
    let mut out = Vec::with_capacity(zstd::zstd_safe::compress_bound(data.len()));
    cctx.compress2(&mut out, data).map_err(err)?;
    Ok(out)
}

/// Yeniden üretilebilir dolgu: SHA-256 sayaç akışı (kurulumlar bayt bayt aynı).
pub fn det_filler(key: &str, n: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(n + 32);
    let mut i = 0u64;
    while out.len() < n {
        let mut h = Sha256::new();
        h.update(format!("{key}|{i}").as_bytes());
        out.extend_from_slice(&h.finalize());
        i += 1;
    }
    out.truncate(n);
    out
}

/// Çözücünün penceresini hâlâ arkasına koyabileceği en uzun önek (çerçeve +
/// atlanabilir başlık). `csz - 8`'den sıkı: çözülen 32 bayt önekten sonra,
/// son yarım blokta (tail) ya da son tam blokta (block) olmalı.
pub fn prefix_budget(csz: usize) -> usize {
    use super::xxh3::tail_plan;
    if csz <= 240 {
        return 0;
    }
    let nb_blocks = (csz - 1) / 1024;
    let last_start = nb_blocks * 1024;
    let mut tail = 0;
    if tail_plan(csz, last_start, 1).is_some() {
        let (mut lo, mut hi) = (1usize, csz);
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            if tail_plan(csz, last_start, mid).is_some() {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        tail = lo;
    }
    let mut block = 0;
    if nb_blocks >= 1 {
        let base = (nb_blocks - 1) * 1024;
        // Python: (csz - base - 80) // 64 - 1, negatif olabilir
        let s0 = ((csz as i64 - base as i64 - 80).div_euclid(64) - 1).min(14);
        let s0 = s0 - s0.rem_euclid(2);
        if s0 >= 0 {
            block = base + s0 as usize * 64;
        }
    }
    let last32 = if (csz - 1) % 64 >= 31 { csz - 32 } else { 0 };
    tail.max(block).max(last32)
}

fn parse_toc(toc: &[u8], count: usize) -> Toc {
    let mut entries = Toc::with_capacity(count);
    for i in 0..count {
        let o = i * ENTRY_SIZE;
        let r = |a: usize| u32::from_le_bytes(toc[o + a..o + a + 4].try_into().unwrap());
        let ph = u64::from_le_bytes(toc[o..o + 8].try_into().unwrap());
        entries.insert(
            ph,
            Entry {
                idx: i as u32,
                off: r(8) as u64,
                csz: r(12) as usize,
                usz: r(16) as usize,
                ck: u64::from_le_bytes(toc[o + 24..o + 32].try_into().unwrap()),
                kind: toc[o + 20] & 0xF,
                dup: toc[o + 21],
            },
        );
    }
    entries
}

fn entry_count(head: &[u8]) -> usize {
    u32::from_le_bytes(head[268..272].try_into().unwrap()) as usize
}

/// Bellekteki bir arşivin içindekiler tablosu.
pub fn wad_toc_data(data: &[u8]) -> Result<Toc, String> {
    if data.len() < HEADER_SIZE || &data[..2] != b"RW" {
        return Err("not a RW archive".into());
    }
    let n = entry_count(data);
    let end = HEADER_SIZE + n * ENTRY_SIZE;
    if end > data.len() {
        return Err("truncated table of contents".into());
    }
    Ok(parse_toc(&data[HEADER_SIZE..end], n))
}

/// Açık bir arşivin başlığı ve ham içindekiler tablosu.
pub fn head_and_toc_of(f: &mut File, name: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut head = vec![0u8; HEADER_SIZE];
    f.read_exact(&mut head).map_err(|e| format!("{name}: {e}"))?;
    if &head[..2] != b"RW" {
        return Err(format!("{name}: not a RW archive"));
    }
    let mut toc = vec![0u8; entry_count(&head) * ENTRY_SIZE];
    f.read_exact(&mut toc).map_err(|_| format!("{name}: truncated table of contents"))?;
    Ok((head, toc))
}

pub fn read_head_and_toc(path: &Path) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    head_and_toc_of(&mut f, &file_name(path))
}

/// Bir WAD'ın hangi sürümü: başlık ve tablonun SHA-256'sı.
pub fn toc_id(path: &Path) -> Result<String, String> {
    let (head, toc) = read_head_and_toc(path)?;
    let mut h = Sha256::new();
    h.update(&head);
    h.update(&toc);
    Ok(hex(&h.finalize()))
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

static TOC_CACHE: Mutex<Option<HashMap<PathBuf, ([u8; 32], Arc<Toc>)>>> = Mutex::new(None);

/// Arşivin tablosu; yalnız baytları değişince yeniden ayrıştırılır. Global'in
/// tablosu ~68.000 kayıt: ayrıştırmak bir kurulumun çoğu. Yama tabloyu hiç
/// değiştirmez, anahtar tablonun kendisi.
pub fn cached_toc(path: &Path) -> Result<Arc<Toc>, String> {
    let (head, raw) = read_head_and_toc(path)?;
    let mut h = Sha256::new();
    h.update(&head);
    h.update(&raw);
    let stamp: [u8; 32] = h.finalize().into();
    let key = path.to_path_buf();
    {
        let cache = TOC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((s, toc)) = cache.as_ref().and_then(|c| c.get(&key)) {
            if *s == stamp {
                return Ok(toc.clone());
            }
        }
    }
    let toc = Arc::new(parse_toc(&raw, entry_count(&head)));
    TOC_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(key, (stamp, toc.clone()));
    Ok(toc)
}

/// Bir WAD'daki bir slotun saklanan baytları.
pub fn read_at(path: &Path, off: u64, len: usize) -> Result<Vec<u8>, String> {
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf).map_err(|e| format!("{}: {e}", file_name(path)))?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_end_and_patch_shape() {
        let data = vec![7u8; 5000];
        let frame = make_frame(&data, 3).unwrap();
        assert_eq!(zstd_frame_end(&frame), Some(frame.len()));
        assert!(!holds_patch(&frame));
        let mut patched = frame.clone();
        patched.extend_from_slice(&SKIP_MAGIC.to_le_bytes());
        patched.extend_from_slice(&4u32.to_le_bytes());
        patched.extend_from_slice(&[0, 0, 0, 0]);
        assert!(holds_patch(&patched));
        assert_eq!(decompress(&patched).unwrap(), data);
    }

    #[test]
    fn path_hash_is_lowercase_xxh64() {
        assert_eq!(path_hash("DATA/Characters/Annie/Skins/Skin0.bin"), path_hash("data/characters/annie/skins/skin0.bin"));
    }
}
