//! PROP v3 (özellik BIN'i) için küçük okuyucu/yazıcı ve kostüm yüklerini
//! slotlara sığdıran yardımcılar. Nesne blokları bayt bayt korunur; yalnız bağımlılık
//! listesi, dizgi değerleri ve dolgu nesneleri değişir.

use std::collections::HashMap;

pub const DUMMY_CLASS_HASH: u32 = 0x45CD_899F;
pub const DUMMY_FIELD_HASH: u32 = 0xECF1_C6BC;
pub const DUMMY_PATH_BASE: u32 = 0x7F9A_0001;
pub const DUMMY_STRING_MAX: usize = 65_500;
const STRING_TYPE: u8 = 16;

fn u16_at(b: &[u8], o: usize) -> Result<usize, String> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]) as usize).ok_or_else(|| "truncated".into())
}

fn u32_at(b: &[u8], o: usize) -> Result<u32, String> {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or_else(|| "truncated".into())
}

#[derive(Clone, Debug)]
pub struct PropBin {
    pub version: u32,
    pub dependencies: Vec<Vec<u8>>,
    pub classes: Vec<u32>,
    /// yol özeti + u16 özellik sayısı + ham özellik baytları
    pub objects: Vec<Vec<u8>>,
}

impl PropBin {
    pub fn parse(data: &[u8]) -> Result<PropBin, String> {
        if data.len() < 12 || &data[..4] != b"PROP" {
            return Err("not a PROP file".into());
        }
        let version = u32_at(data, 4)?;
        if version != 3 {
            return Err(format!("unsupported PROP version {version}"));
        }
        let dep_count = u32_at(data, 8)? as usize;
        let mut pos = 12;
        let mut dependencies = Vec::new();
        for _ in 0..dep_count {
            let n = u16_at(data, pos).map_err(|_| "truncated dependency length")?;
            pos += 2;
            let d = data.get(pos..pos + n).ok_or("truncated dependency string")?;
            dependencies.push(d.to_vec());
            pos += n;
        }
        let count = u32_at(data, pos).map_err(|_| "truncated object count")? as usize;
        pos += 4;
        if count > 100_000 {
            return Err(format!("implausible object count {count}"));
        }
        if pos + 4 * count > data.len() {
            return Err("truncated class hash table".into());
        }
        let classes: Vec<u32> = (0..count).map(|i| u32_at(data, pos + 4 * i).unwrap()).collect();
        pos += 4 * count;
        let mut objects = Vec::with_capacity(count);
        for index in 0..count {
            let size = u32_at(data, pos).map_err(|_| format!("truncated object {index} size"))? as usize;
            pos += 4;
            if size < 6 || pos + size > data.len() {
                return Err(format!("object {index} size {size} does not fit"));
            }
            let blob = &data[pos..pos + size];
            if u16_at(blob, 4)? > 10_000 {
                return Err(format!("object {index} has implausible prop count"));
            }
            objects.push(blob.to_vec());
            pos += size;
        }
        if pos != data.len() {
            return Err(format!("{} trailing bytes after last object", data.len() - pos));
        }
        Ok(PropBin { version, dependencies, classes, objects })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = b"PROP".to_vec();
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&(self.dependencies.len() as u32).to_le_bytes());
        for d in &self.dependencies {
            out.extend_from_slice(&(d.len() as u16).to_le_bytes());
            out.extend_from_slice(d);
        }
        out.extend_from_slice(&(self.classes.len() as u32).to_le_bytes());
        for c in &self.classes {
            out.extend_from_slice(&c.to_le_bytes());
        }
        for o in &self.objects {
            out.extend_from_slice(&(o.len() as u32).to_le_bytes());
            out.extend_from_slice(o);
        }
        out
    }

    pub fn object_count(&self) -> usize {
        self.objects.len()
    }

    fn object_path(&self, i: usize) -> u32 {
        u32::from_le_bytes(self.objects[i][..4].try_into().unwrap())
    }

    pub fn append_dummy(&mut self, string_len: usize, path_index: u32) -> Result<(), String> {
        if string_len > DUMMY_STRING_MAX {
            return Err(format!("dummy string length {string_len} out of range"));
        }
        let path = DUMMY_PATH_BASE + path_index;
        if (0..self.objects.len()).any(|i| self.object_path(i) == path) {
            return Err(format!("dummy path hash {path:#010x} already exists"));
        }
        let mut blob = Vec::with_capacity(13 + string_len);
        blob.extend_from_slice(&path.to_le_bytes());
        blob.extend_from_slice(&1u16.to_le_bytes());
        blob.extend_from_slice(&DUMMY_FIELD_HASH.to_le_bytes());
        blob.push(STRING_TYPE);
        blob.extend_from_slice(&(string_len as u16).to_le_bytes());
        blob.extend(std::iter::repeat(b'a').take(string_len));
        self.objects.push(blob);
        self.classes.push(DUMMY_CLASS_HASH);
        Ok(())
    }
}

/// Dolgu nesnesi başına eklenen bayt (sınıf özeti dahil).
pub fn dummy_entry_cost(string_len: usize) -> usize {
    4 + 4 + 4 + 2 + 5 + 2 + string_len
}

/// Bir PROP v3'ü geçerli dolgu nesneleriyle tam *target* bayta getirir. Dolgu
/// yolları *dummy_index*'ten başlar.
pub fn pad_prop_exact(raw: &[u8], target: usize, dummy_index: u32) -> Result<Vec<u8>, String> {
    if raw.len() == target {
        return Ok(raw.to_vec());
    }
    if raw.len() > target {
        return Err(format!("PROP bin ({} B) exceeds slot usz ({target} B)", raw.len()));
    }
    let mut pb = PropBin::parse(raw)?;
    let need = target - pb.to_bytes().len();
    let overhead = dummy_entry_cost(0);
    if need < overhead {
        return Err(format!("PROP bin needs {need} B pad (min dummy is {overhead} B)"));
    }
    let max_per = overhead + DUMMY_STRING_MAX;
    let k = need.div_ceil(max_per);
    let mut rem = need - overhead * k;
    for i in 0..k {
        let slen = DUMMY_STRING_MAX.min(rem);
        rem -= slen;
        pb.append_dummy(slen, dummy_index + i as u32)?;
    }
    let out = pb.to_bytes();
    if out.len() != target {
        return Err(format!("padded PROP is {} B, expected {target} B", out.len()));
    }
    PropBin::parse(&out)?;
    Ok(out)
}

/// `raw`'ı nesnelerini sırayla tutan `parts` PROP dosyasına böler (boyutça dengeli).
/// İlki bağımlılıkları tutar; parçaları sırayla bağlayan bir taslak aynı nesneleri
/// aynı sırada yükler.
pub fn split_prop(raw: &[u8], parts: usize) -> Result<Vec<Vec<u8>>, String> {
    if parts == 1 {
        return Ok(vec![raw.to_vec()]);
    }
    let pb = PropBin::parse(raw)?;
    let n = pb.object_count();
    if n < parts {
        return Err(format!("{n} objects cannot make {parts} parts"));
    }
    let sizes: Vec<usize> = pb.objects.iter().map(|o| o.len() + 8).collect();
    let total: usize = sizes.iter().sum();
    let mut cuts = vec![0usize];
    let (mut run, mut k) = (0usize, 1usize);
    for (i, s) in sizes.iter().enumerate() {
        // Python: run >= total * k / parts (gerçek bölme)
        if k < parts && (run as f64) >= total as f64 * k as f64 / parts as f64 && i > *cuts.last().unwrap() {
            cuts.push(i);
            k += 1;
        }
        run += s;
    }
    while cuts.len() < parts {
        let next = (cuts.last().unwrap() + 1).max(n - (parts - cuts.len()));
        cuts.push(next);
    }
    cuts.push(n);
    let mut out = Vec::new();
    for (i, w) in cuts.windows(2).enumerate() {
        let (a, b) = (w[0], w[1]);
        let part = PropBin {
            version: pb.version,
            dependencies: if i == 0 { pb.dependencies.clone() } else { Vec::new() },
            classes: pb.classes[a..b].to_vec(),
            objects: pb.objects[a..b].to_vec(),
        };
        out.push(part.to_bytes());
    }
    let mut merged = PropBin::parse(&out[0])?;
    for extra in &out[1..] {
        let p = PropBin::parse(extra)?;
        merged.classes.extend(p.classes);
        merged.objects.extend(p.objects);
    }
    if merged.to_bytes() != raw {
        return Err("split parts do not add back up to the BIN".into());
    }
    Ok(out)
}

/// Parçaları sırayla bağlayan küçük PROP taslağı (bağımlılık listesi, nesnesiz).
pub fn link_stub(links: &[String]) -> Vec<u8> {
    let mut stub = b"PROP".to_vec();
    stub.extend_from_slice(&3u32.to_le_bytes());
    stub.extend_from_slice(&(links.len() as u32).to_le_bytes());
    for l in links {
        let b = latin1(l);
        stub.extend_from_slice(&(b.len() as u16).to_le_bytes());
        stub.extend_from_slice(&b);
    }
    stub.extend_from_slice(&0u32.to_le_bytes());
    stub
}

pub fn latin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

pub fn from_latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

/// Bir Wwise .bnk'yi BKHD bölümünü sıfırlarla uzatarak tam *target* bayta getirir
/// (Wwise BKHD içindeki fazlalığı atlar).
pub fn pad_bnk_exact(raw: &[u8], target: usize) -> Result<Vec<u8>, String> {
    if raw.len() == target {
        return Ok(raw.to_vec());
    }
    if raw.len() > target {
        return Err(format!("BNK ({} B) exceeds slot usz ({target} B)", raw.len()));
    }
    let need = target - raw.len();
    if raw.len() < 8 || &raw[..4] != b"BKHD" {
        return Err("invalid Wwise .bnk header (expected BKHD)".into());
    }
    let bkhd = u32_at(raw, 4)? as usize;
    let end = 8 + bkhd;
    if end > raw.len() {
        return Err(format!("truncated BKHD chunk ({end} > {})", raw.len()));
    }
    let mut out = Vec::with_capacity(target);
    out.extend_from_slice(b"BKHD");
    out.extend_from_slice(&((bkhd + need) as u32).to_le_bytes());
    out.extend_from_slice(&raw[8..end]);
    out.extend(std::iter::repeat(0u8).take(need));
    out.extend_from_slice(&raw[end..]);
    Ok(out)
}

/// SKN v4.x: sığması için son geometri alt ağını boşaltır, sonra sıfırla doldurur.
pub fn trim_skn_to_fit(skn: &[u8], target: usize) -> Result<Vec<u8>, String> {
    if skn.len() <= target {
        let mut out = skn.to_vec();
        out.resize(target, 0);
        return Ok(out);
    }
    let magic = u32_at(skn, 0)?;
    let major = u16_at(skn, 4)?;
    let minor = u16_at(skn, 6)?;
    if magic != 0x0011_2233 || major < 4 {
        return Err(format!("unsupported SKN version {major}.{minor} ({magic:#x})"));
    }
    let nsub = u32_at(skn, 8)? as usize;
    let mut subs: Vec<(Vec<u8>, [u32; 4])> = Vec::new();
    let mut pos = 12;
    for _ in 0..nsub {
        let name = skn.get(pos..pos + 64).ok_or("truncated SKN")?.to_vec();
        let v = [u32_at(skn, pos + 64)?, u32_at(skn, pos + 68)?, u32_at(skn, pos + 72)?, u32_at(skn, pos + 76)?];
        subs.push((name, v));
        pos += 80;
    }
    let flags = u32_at(skn, pos)?;
    let nidx = u32_at(skn, pos + 4)? as usize;
    let nvert = u32_at(skn, pos + 8)? as usize;
    let vtx_size = u32_at(skn, pos + 12)? as usize;
    let vtx_type = u32_at(skn, pos + 16)?;
    let bbox = skn.get(pos + 20..pos + 60).ok_or("truncated SKN")?;
    let data_off = pos + 60;
    let (idx_bytes, vtx_bytes) = (nidx * 2, nvert * vtx_size);
    if data_off + idx_bytes + vtx_bytes > skn.len() {
        return Err("SKN buffer layout mismatch".into());
    }
    let tail = &skn[data_off + idx_bytes + vtx_bytes..];
    let last_geo = (0..nsub).rev().find(|&i| subs[i].1[1] > 0).ok_or("SKN has no geometry submesh to trim")?;
    let [sv, nv, si, ni] = subs[last_geo].1;
    if (sv + nv) as usize != nvert || (si + ni) as usize != nidx {
        return Err(format!("last geometry submesh {last_geo} is not at buffer end"));
    }
    subs[last_geo].1 = [0, 0, 0, 0];
    let (new_nidx, new_nvert) = (si as usize, sv as usize);
    let mut out = Vec::with_capacity(target);
    out.extend_from_slice(&magic.to_le_bytes());
    out.extend_from_slice(&(major as u16).to_le_bytes());
    out.extend_from_slice(&(minor as u16).to_le_bytes());
    out.extend_from_slice(&(nsub as u32).to_le_bytes());
    for (name, v) in &subs {
        out.extend_from_slice(name);
        for x in v {
            out.extend_from_slice(&x.to_le_bytes());
        }
    }
    for x in [flags, new_nidx as u32, new_nvert as u32, vtx_size as u32, vtx_type] {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.extend_from_slice(bbox);
    out.extend_from_slice(&skn[data_off..data_off + new_nidx * 2]);
    out.extend_from_slice(&skn[data_off + idx_bytes..data_off + idx_bytes + new_nvert * vtx_size]);
    out.extend_from_slice(tail);
    if out.len() > target {
        return Err(format!("SKN still {} B after trimming submesh {last_geo} (target {target} B)", out.len()));
    }
    out.resize(target, 0);
    Ok(out)
}

/// Bağımlılıklarda ve dizgi alanlarında tam eşleşen dizgi değerlerini (büyük/küçük
/// harf duyarsız) değiştirir; çevreleyen u32 boyutları güncellenir.
pub fn replace_prop_string_values(raw: &[u8], replacements: &HashMap<String, String>) -> Result<Vec<u8>, String> {
    let mut pb = PropBin::parse(raw)?;
    let low: HashMap<String, String> = replacements.iter().map(|(k, v)| (k.to_lowercase(), v.clone())).collect();
    for d in pb.dependencies.iter_mut() {
        let ds = from_latin1(d);
        if let Some(r) = low.get(&ds.to_lowercase()) {
            *d = latin1(r);
        }
    }
    let keys: Vec<Vec<u8>> = low.keys().map(|k| latin1(k)).collect();
    for idx in 0..pb.objects.len() {
        let low_blob = pb.objects[idx].to_ascii_lowercase();
        if keys.iter().any(|k| contains(&low_blob, k)) {
            pb.objects[idx] = patch_blob_strings(&pb.objects[idx], pb.classes[idx], &low)?;
        }
    }
    let out = pb.to_bytes();
    PropBin::parse(&out)?;
    Ok(out)
}

pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

fn patch_blob_strings(blob: &[u8], cls: u32, low: &HashMap<String, String>) -> Result<Vec<u8>, String> {
    let mut out = blob[..6].to_vec();
    let count = u16_at(blob, 4)?;
    let mut pos = 6;
    for _ in 0..count {
        let nh = u32_at(blob, pos)?;
        let tid = *blob.get(pos + 4).ok_or("truncated")?;
        let nh_bytes = blob[pos..pos + 4].to_vec();
        pos += 5;
        let eff = if tid == 17 && cls == 0xFF9D_3409 && nh == 0x8D39_BDE6 { 18 } else { tid };
        let (v, p) = patch_value(blob, pos, eff, low)?;
        pos = p;
        out.extend_from_slice(&nh_bytes);
        out.push(tid);
        out.extend_from_slice(&v);
    }
    if pos != blob.len() {
        return Err(format!("string walker ended at {pos}, expected {}", blob.len()));
    }
    Ok(out)
}

fn fixed_size(tid: u8) -> Option<usize> {
    Some(match tid {
        0 => 0,
        1..=3 => 1,
        4 | 5 => 2,
        6 | 7 | 10 | 15 | 17 | 0x84 => 4,
        8 | 9 | 11 | 18 => 8,
        12 => 12,
        13 => 16,
        14 => 64,
        0x87 => 1,
        _ => return None,
    })
}

fn slice(b: &[u8], a: usize, z: usize) -> Result<&[u8], String> {
    b.get(a..z).ok_or_else(|| format!("PROP value overruns its object at {a}"))
}

fn patch_value(blob: &[u8], pos: usize, tid: u8, low: &HashMap<String, String>) -> Result<(Vec<u8>, usize), String> {
    if let Some(n) = fixed_size(tid) {
        return Ok((slice(blob, pos, pos + n)?.to_vec(), pos + n));
    }
    match tid {
        0x10 => {
            let ln = u16_at(blob, pos)?;
            let s = from_latin1(slice(blob, pos + 2, pos + 2 + ln)?);
            if let Some(rep) = low.get(&s.to_lowercase()) {
                let rb = latin1(rep);
                let mut v = (rb.len() as u16).to_le_bytes().to_vec();
                v.extend_from_slice(&rb);
                return Ok((v, pos + 2 + ln));
            }
            Ok((blob[pos..pos + 2 + ln].to_vec(), pos + 2 + ln))
        }
        0x80 | 0x81 => {
            let elem = *blob.get(pos).ok_or("truncated")?;
            let sz = u32_at(blob, pos + 1)? as usize;
            let cnt = u32_at(blob, pos + 5)?;
            let end = pos + 5 + sz;
            let mut cur = pos + 9;
            let mut body = cnt.to_le_bytes().to_vec();
            for _ in 0..cnt {
                let (e, c) = patch_value(blob, cur, elem, low)?;
                body.extend_from_slice(&e);
                cur = c;
            }
            if cur != end {
                return Err(format!("list walk mismatch {cur} != {end}"));
            }
            let mut v = vec![elem];
            v.extend_from_slice(&(body.len() as u32).to_le_bytes());
            v.extend_from_slice(&body);
            Ok((v, end))
        }
        0x82 | 0x83 => {
            let cls = u32_at(blob, pos)?;
            if tid == 0x82 && cls == 0 {
                return Ok((blob[pos..pos + 4].to_vec(), pos + 4));
            }
            let sz = u32_at(blob, pos + 4)? as usize;
            let fcnt = u16_at(blob, pos + 8)?;
            let end = pos + 8 + sz;
            let mut cur = pos + 10;
            let mut body = (fcnt as u16).to_le_bytes().to_vec();
            for _ in 0..fcnt {
                let nh = slice(blob, cur, cur + 4)?.to_vec();
                let ft = *blob.get(cur + 4).ok_or("truncated")?;
                cur += 5;
                let (v, c) = patch_value(blob, cur, ft, low)?;
                cur = c;
                body.extend_from_slice(&nh);
                body.push(ft);
                body.extend_from_slice(&v);
            }
            if cur != end {
                return Err(format!("struct walk mismatch {cur} != {end}"));
            }
            let mut v = cls.to_le_bytes().to_vec();
            v.extend_from_slice(&(body.len() as u32).to_le_bytes());
            v.extend_from_slice(&body);
            Ok((v, end))
        }
        0x85 => {
            let elem = *blob.get(pos).ok_or("truncated")?;
            let present = *blob.get(pos + 1).ok_or("truncated")?;
            if present == 0 {
                return Ok((blob[pos..pos + 2].to_vec(), pos + 2));
            }
            let (v, end) = patch_value(blob, pos + 2, elem, low)?;
            let mut out = vec![elem, present];
            out.extend_from_slice(&v);
            Ok((out, end))
        }
        0x86 => {
            let (kt, vt) = (*blob.get(pos).ok_or("truncated")?, *blob.get(pos + 1).ok_or("truncated")?);
            let sz = u32_at(blob, pos + 2)? as usize;
            let cnt = u32_at(blob, pos + 6)?;
            let end = pos + 6 + sz;
            let mut cur = pos + 10;
            let mut body = cnt.to_le_bytes().to_vec();
            for _ in 0..cnt {
                let (k, c) = patch_value(blob, cur, kt, low)?;
                let (v, c) = patch_value(blob, c, vt, low)?;
                cur = c;
                body.extend_from_slice(&k);
                body.extend_from_slice(&v);
            }
            if cur != end {
                return Err(format!("map walk mismatch {cur} != {end}"));
            }
            let mut v = vec![kt, vt];
            v.extend_from_slice(&(body.len() as u32).to_le_bytes());
            v.extend_from_slice(&body);
            Ok((v, end))
        }
        _ => Err(format!("unsupported PROP type {tid:#x} at {pos}")),
    }
}

/// Wwise'ın küçük harfli bank adı için 32 bit FNV-1 özeti.
pub fn wwise_hash(name: &str) -> u32 {
    let mut h: u32 = 2_166_136_261;
    for b in name.to_lowercase().bytes() {
        h = h.wrapping_mul(16_777_619) ^ b as u32;
    }
    h
}

/// Bankın `old_id`'yi adlandıran Play eylemlerini `new_id`'ye çevirir; kaç tane
/// değiştiğini döner. `start`: BKHD'den sonraki bölümlerin başladığı yer.
pub fn retarget_play_actions(bnk: &mut [u8], start: usize, old_id: u32, new_id: u32) -> Result<usize, String> {
    let old = old_id.to_le_bytes();
    let mut renamed = 0;
    let mut q = start;
    while q + 8 <= bnk.len() {
        let size = u32_at(bnk, q + 4)? as usize;
        if &bnk[q..q + 4] == b"HIRC" {
            let end = q + 8 + size;
            let mut p = q + 12;
            for _ in 0..u32_at(bnk, q + 8)? {
                let obj_type = *bnk.get(p).ok_or("truncated HIRC")?;
                let body_size = u32_at(bnk, p + 1)? as usize;
                let body = p + 5;
                if obj_type == 3
                    && body_size >= 14
                    && bnk.get(body + 4..body + 6) == Some(&[3, 4][..])
                    && bnk.get(body + body_size - 8..body + body_size - 4) == Some(&old[..])
                {
                    bnk[body + body_size - 8..body + body_size - 4].copy_from_slice(&new_id.to_le_bytes());
                    renamed += 1;
                }
                p = body + body_size;
            }
            if p != end {
                return Err(format!("HIRC objects end at {p}, chunk at {end}"));
            }
        }
        q += 8 + size;
    }
    if q != bnk.len() {
        return Err(format!("bank sections end at {q}, file at {}", bnk.len()));
    }
    Ok(renamed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut pb = PropBin { version: 3, dependencies: vec![b"DATA/Foo.bin".to_vec()], classes: vec![], objects: vec![] };
        for i in 0..6 {
            // bir dizgi alanı taşıyan nesne
            let s = format!("ASSETS/Characters/Annie/Skins/Base/Thing{i}.tex");
            let mut blob = (0x1000u32 + i).to_le_bytes().to_vec();
            blob.extend_from_slice(&1u16.to_le_bytes());
            blob.extend_from_slice(&0x1234u32.to_le_bytes());
            blob.push(0x10);
            blob.extend_from_slice(&(s.len() as u16).to_le_bytes());
            blob.extend_from_slice(s.as_bytes());
            pb.objects.push(blob);
            pb.classes.push(0xAB);
        }
        pb.to_bytes()
    }

    #[test]
    fn round_trip_pad_split_replace() {
        let raw = sample();
        assert_eq!(PropBin::parse(&raw).unwrap().to_bytes(), raw);
        let padded = pad_prop_exact(&raw, raw.len() + 500, 100).unwrap();
        assert_eq!(padded.len(), raw.len() + 500);
        for parts in 1..=4 {
            assert_eq!(split_prop(&raw, parts).unwrap().len(), parts);
        }
        let mut rep = HashMap::new();
        rep.insert("assets/characters/annie/skins/base/thing2.tex".to_string(), "X/Y.tex".to_string());
        let out = replace_prop_string_values(&raw, &rep).unwrap();
        assert!(contains(&out, b"X/Y.tex"));
        assert!(!contains(&out, b"Thing2.tex"));
    }
}
