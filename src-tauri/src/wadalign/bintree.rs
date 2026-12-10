//! Bir PROP dosyasının nesnelerini türleriyle okuma ve yazma. Yalnız bir düzenlemenin dokunduğu
//! nesneler açılır; sabit boyutlu değerler ham baytlarını korur.
//!
//! Dosya bir özetin genişliğini saklamaz (4 ya da 8 bayt): her boyutlu bölge
//! kendininkini çözer; alanlar dosya sırasıyla önce 4 sonra 8 bayt denenip
//! bölgenin boyutunda bitene kadar geri izlenir.

use std::collections::HashMap;

pub const STRING: u8 = 16;
pub const HASH: u8 = 17;
pub const FILE: u8 = 18;
pub const LIST: u8 = 128;
pub const LIST2: u8 = 129;
pub const POINTER: u8 = 130;
pub const EMBED: u8 = 131;
pub const OPTION: u8 = 133;
pub const MAP: u8 = 134;

fn fixed_size(kind: u8) -> Option<usize> {
    Some(match kind {
        0 => 0,
        1..=3 => 1,
        4 | 5 => 2,
        6 | 7 | 10 | 15 | 132 => 4,
        8 | 9 | 11 | FILE => 8,
        12 => 12,
        13 => 16,
        14 => 64,
        135 => 1,
        _ => return None,
    })
}

/// Bir adın, sınıfın ya da nesne yolunun 32 bit özeti (ASCII küçük harf).
pub fn fnv1a(text: &str) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for c in text.to_lowercase().bytes() {
        h = (h ^ c as u32).wrapping_mul(0x0100_0193);
    }
    h
}

#[derive(Clone, Debug, PartialEq)]
pub struct Struct {
    pub class_hash: u32,
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: u32,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    Raw(Vec<u8>),
    Items(u8, Vec<Value>),
    Pairs(u8, u8, Vec<(Value, Value)>),
    Struct(Option<Struct>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Value {
    pub kind: u8,
    pub data: Data,
}

#[derive(Clone, Debug)]
pub struct BinObject {
    pub path_hash: u32,
    pub class_hash: u32,
    pub fields: Vec<Field>,
}

type R<T> = Result<T, String>;

fn u32_at(b: &[u8], o: usize) -> R<u32> {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or_else(|| format!("truncated at {o}"))
}
fn u16_at(b: &[u8], o: usize) -> R<usize> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]) as usize).ok_or_else(|| format!("truncated at {o}"))
}
fn u8_at(b: &[u8], o: usize) -> R<u8> {
    b.get(o).copied().ok_or_else(|| format!("truncated at {o}"))
}

fn read_value(buf: &[u8], off: usize, kind: u8, hash_width: usize, steps: &mut i64) -> R<(Value, usize)> {
    if let Some(size) = fixed_size(kind) {
        let end = off + size;
        let raw = buf.get(off..end).ok_or_else(|| format!("truncated value of kind {kind} at {off}"))?;
        return Ok((Value { kind, data: Data::Raw(raw.to_vec()) }, end));
    }
    match kind {
        HASH => {
            let end = off + hash_width;
            let raw = buf.get(off..end).ok_or_else(|| format!("truncated hash at {off}"))?;
            Ok((Value { kind, data: Data::Raw(raw.to_vec()) }, end))
        }
        STRING => {
            let n = u16_at(buf, off)?;
            let raw = buf.get(off + 2..off + 2 + n).ok_or_else(|| format!("truncated string at {off}"))?;
            Ok((Value { kind, data: Data::Raw(raw.to_vec()) }, off + 2 + n))
        }
        LIST | LIST2 => {
            let item = u8_at(buf, off)?;
            let size = u32_at(buf, off + 1)? as usize;
            let count = u32_at(buf, off + 5)? as usize;
            let (mut pos, end) = (off + 9, off + 5 + size);
            let mut width = 4;
            if item == HASH && count > 0 {
                width = (size.saturating_sub(4)) / count;
                if !(width == 4 || width == 8) || width * count != size - 4 {
                    return Err(format!("list of hashes at {off}"));
                }
            }
            let mut items = Vec::with_capacity(count.min(1 << 16));
            for _ in 0..count {
                let (v, p) = read_value(buf, pos, item, width, steps)?;
                items.push(v);
                pos = p;
            }
            if pos != end {
                return Err(format!("list at {off}: off its size"));
            }
            Ok((Value { kind, data: Data::Items(item, items) }, end))
        }
        POINTER | EMBED => {
            let class_hash = u32_at(buf, off)?;
            if class_hash == 0 {
                return Ok((Value { kind, data: Data::Struct(None) }, off + 4));
            }
            let size = u32_at(buf, off + 4)? as usize;
            let count = u16_at(buf, off + 8)?;
            let end = off + 8 + size;
            if end > buf.len() {
                return Err(format!("struct at {off} runs past its container"));
            }
            let fields = read_fields(buf, off + 10, end, count, steps)?;
            Ok((Value { kind, data: Data::Struct(Some(Struct { class_hash, fields })) }, end))
        }
        OPTION => {
            let item = u8_at(buf, off)?;
            let count = u8_at(buf, off + 1)?;
            let mut pos = off + 2;
            let mut items = Vec::new();
            for _ in 0..count {
                let (v, p) = read_value(buf, pos, item, hash_width, steps)?;
                items.push(v);
                pos = p;
            }
            Ok((Value { kind, data: Data::Items(item, items) }, pos))
        }
        MAP => {
            let kk = u8_at(buf, off)?;
            let vk = u8_at(buf, off + 1)?;
            let size = u32_at(buf, off + 2)? as usize;
            let count = u32_at(buf, off + 6)? as usize;
            let end = off + 6 + size;
            let kws: &[usize] = if kk == HASH { &[4, 8] } else { &[4] };
            let vws: &[usize] = if vk == HASH { &[4, 8] } else { &[4] };
            let mut found = Vec::new();
            'combo: for &kw in kws {
                for &vw in vws {
                    let mut pos = off + 10;
                    let mut pairs = Vec::new();
                    let mut ok = true;
                    for _ in 0..count {
                        match read_value(buf, pos, kk, kw, steps).and_then(|(k, p)| read_value(buf, p, vk, vw, steps).map(|(v, p)| (k, v, p))) {
                            Ok((k, v, p)) => {
                                pairs.push((k, v));
                                pos = p;
                            }
                            Err(_) => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok && pos == end {
                        found.push(pairs);
                        if (kw, vw) == (4, 4) {
                            break 'combo;
                        }
                    }
                }
            }
            if found.len() != 1 {
                return Err(format!("map at {off}: no single reading ends at its size"));
            }
            Ok((Value { kind, data: Data::Pairs(kk, vk, found.pop().unwrap()) }, end))
        }
        _ => Err(format!("unknown value kind {kind} at {off}")),
    }
}

fn holds_hash(buf: &[u8], start: usize) -> bool {
    match (buf.get(start + 4), buf.get(start + 5), buf.get(start + 6)) {
        (Some(&HASH), _, _) => true,
        (Some(&OPTION), Some(&HASH), Some(&1)) => true,
        _ => false,
    }
}

fn read_fields(buf: &[u8], pos: usize, end: usize, count: usize, steps: &mut i64) -> R<Vec<Field>> {
    fn walk(buf: &[u8], start: usize, end: usize, count: usize, fields: &mut Vec<Field>, steps: &mut i64) -> R<bool> {
        if fields.len() == count {
            return Ok(start == end);
        }
        *steps -= 1;
        if *steps < 0 {
            return Err("too many hash width combinations".into());
        }
        let (Ok(name), Ok(kind)) = (u32_at(buf, start), u8_at(buf, start + 4)) else { return Ok(false) };
        let widths: &[usize] = if holds_hash(buf, start) { &[4, 8] } else { &[4] };
        for &w in widths {
            let Ok((value, after)) = read_value(buf, start + 5, kind, w, steps) else { continue };
            if after > end {
                continue;
            }
            fields.push(Field { name, value });
            if walk(buf, after, end, count, fields, steps)? {
                return Ok(true);
            }
            fields.pop();
        }
        Ok(false)
    }
    let mut fields = Vec::new();
    let mut local = 1024 + 16 * end.saturating_sub(pos) as i64;
    let _ = steps;
    if !walk(buf, pos, end, count, &mut fields, &mut local)? {
        return Err(format!("fields at {pos}: no reading ends at offset {end}"));
    }
    Ok(fields)
}

pub fn decode_object(class_hash: u32, blob: &[u8]) -> R<BinObject> {
    let path_hash = u32_at(blob, 0)?;
    let count = u16_at(blob, 4)?;
    let mut steps = 0;
    Ok(BinObject { path_hash, class_hash, fields: read_fields(blob, 6, blob.len(), count, &mut steps)? })
}

fn write_value(out: &mut Vec<u8>, v: &Value) -> R<()> {
    match (&v.data, v.kind) {
        (Data::Raw(raw), STRING) => {
            if raw.len() > 0xFFFF {
                return Err("string longer than 65,535 bytes".into());
            }
            out.extend_from_slice(&(raw.len() as u16).to_le_bytes());
            out.extend_from_slice(raw);
        }
        (Data::Raw(raw), _) => out.extend_from_slice(raw),
        (Data::Items(item, items), OPTION) => {
            out.push(*item);
            out.push(items.len() as u8);
            for i in items {
                write_value(out, i)?;
            }
        }
        (Data::Items(item, items), _) => {
            let start = out.len();
            out.push(*item);
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(items.len() as u32).to_le_bytes());
            for i in items {
                write_value(out, i)?;
            }
            let size = (out.len() - start - 5) as u32;
            out[start + 1..start + 5].copy_from_slice(&size.to_le_bytes());
        }
        (Data::Pairs(kk, vk, pairs), _) => {
            let start = out.len();
            out.push(*kk);
            out.push(*vk);
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
            for (k, v) in pairs {
                write_value(out, k)?;
                write_value(out, v)?;
            }
            let size = (out.len() - start - 6) as u32;
            out[start + 2..start + 6].copy_from_slice(&size.to_le_bytes());
        }
        (Data::Struct(None), _) => out.extend_from_slice(&[0, 0, 0, 0]),
        (Data::Struct(Some(s)), _) => {
            let start = out.len();
            out.extend_from_slice(&s.class_hash.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(s.fields.len() as u16).to_le_bytes());
            for f in &s.fields {
                write_field(out, f)?;
            }
            let size = (out.len() - start - 8) as u32;
            out[start + 4..start + 8].copy_from_slice(&size.to_le_bytes());
        }
    }
    Ok(())
}

fn write_field(out: &mut Vec<u8>, f: &Field) -> R<()> {
    out.extend_from_slice(&f.name.to_le_bytes());
    out.push(f.value.kind);
    write_value(out, &f.value)
}

pub fn encode_object(obj: &BinObject) -> R<Vec<u8>> {
    let mut out = obj.path_hash.to_le_bytes().to_vec();
    out.extend_from_slice(&(obj.fields.len() as u16).to_le_bytes());
    for f in &obj.fields {
        write_field(&mut out, f)?;
    }
    Ok(out)
}

/// *blob*'da (bir nesne) küçük harfli metni *strings*'te olan her dizgiyi ve
/// *files*'taki her dosya değerini değiştirir, çevresindeki boyutları düzeltir.
/// Özetler 4 bayt okunur: nesne öyle okunmuyorsa None (o zaman decode_object).
/// *targets*: değiştirilecek değerlerin sıralı konumları; hiçbirini taşımayan
/// liste, sözlük ya da yapı okunmadan kopyalanır.
pub fn rewrite_paths(blob: &[u8], strings: &HashMap<Vec<u8>, Vec<u8>>, files: &HashMap<u64, u64>, targets: Option<&[usize]>) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(blob.len() + 64);
    let count = u16_at(blob, 4).ok()?;
    out.extend_from_slice(blob.get(..6)?);
    let mut pos = 6;
    let ctx = Rw { strings, files, targets };
    for _ in 0..count {
        out.extend_from_slice(blob.get(pos..pos + 5)?);
        pos = ctx.rw(blob, pos + 5, *blob.get(pos + 4)?, &mut out)?;
    }
    (pos == blob.len()).then_some(out)
}

struct Rw<'a> {
    strings: &'a HashMap<Vec<u8>, Vec<u8>>,
    files: &'a HashMap<u64, u64>,
    targets: Option<&'a [usize]>,
}

impl Rw<'_> {
    fn untouched(&self, start: usize, end: usize) -> bool {
        let Some(t) = self.targets else { return false };
        let i = t.partition_point(|&x| x < start);
        i == t.len() || t[i] >= end
    }

    fn rw(&self, buf: &[u8], off: usize, kind: u8, out: &mut Vec<u8>) -> Option<usize> {
        if let Some(size) = fixed_size(kind) {
            let raw = buf.get(off..off + size)?;
            if kind == FILE {
                let v = u64::from_le_bytes(raw.try_into().ok()?);
                match self.files.get(&v) {
                    Some(n) => out.extend_from_slice(&n.to_le_bytes()),
                    None => out.extend_from_slice(raw),
                }
            } else {
                out.extend_from_slice(raw);
            }
            return Some(off + size);
        }
        match kind {
            HASH => {
                out.extend_from_slice(buf.get(off..off + 4)?);
                Some(off + 4)
            }
            STRING => {
                let n = u16_at(buf, off).ok()?;
                let end = off + 2 + n;
                let text = buf.get(off + 2..end)?;
                match (!self.strings.is_empty()).then(|| self.strings.get(&text.to_ascii_lowercase())).flatten() {
                    Some(new) => {
                        out.extend_from_slice(&(new.len() as u16).to_le_bytes());
                        out.extend_from_slice(new);
                    }
                    None => out.extend_from_slice(&buf[off..end]),
                }
                Some(end)
            }
            LIST | LIST2 => {
                let item = *buf.get(off)?;
                let size = u32_at(buf, off + 1).ok()? as usize;
                let count = u32_at(buf, off + 5).ok()?;
                let end = off + 5 + size;
                if self.untouched(off, end) {
                    out.extend_from_slice(buf.get(off..end)?);
                    return Some(end);
                }
                let start = out.len();
                out.extend_from_slice(buf.get(off..off + 9)?);
                let mut pos = off + 9;
                for _ in 0..count {
                    pos = self.rw(buf, pos, item, out)?;
                }
                if pos != end {
                    return None;
                }
                let s = (out.len() - start - 5) as u32;
                out[start + 1..start + 5].copy_from_slice(&s.to_le_bytes());
                Some(end)
            }
            POINTER | EMBED => {
                let class_hash = u32_at(buf, off).ok()?;
                if class_hash == 0 {
                    out.extend_from_slice(&buf[off..off + 4]);
                    return Some(off + 4);
                }
                let size = u32_at(buf, off + 4).ok()? as usize;
                let count = u16_at(buf, off + 8).ok()?;
                let end = off + 8 + size;
                if self.untouched(off, end) {
                    out.extend_from_slice(buf.get(off..end)?);
                    return Some(end);
                }
                let start = out.len();
                out.extend_from_slice(buf.get(off..off + 10)?);
                let mut pos = off + 10;
                for _ in 0..count {
                    out.extend_from_slice(buf.get(pos..pos + 5)?);
                    pos = self.rw(buf, pos + 5, *buf.get(pos + 4)?, out)?;
                }
                if pos != end {
                    return None;
                }
                let s = (out.len() - start - 8) as u32;
                out[start + 4..start + 8].copy_from_slice(&s.to_le_bytes());
                Some(end)
            }
            OPTION => {
                let item = *buf.get(off)?;
                let count = *buf.get(off + 1)?;
                out.extend_from_slice(&buf[off..off + 2]);
                let mut pos = off + 2;
                for _ in 0..count {
                    pos = self.rw(buf, pos, item, out)?;
                }
                Some(pos)
            }
            MAP => {
                let kk = *buf.get(off)?;
                let vk = *buf.get(off + 1)?;
                let size = u32_at(buf, off + 2).ok()? as usize;
                let count = u32_at(buf, off + 6).ok()?;
                let end = off + 6 + size;
                if self.untouched(off, end) {
                    out.extend_from_slice(buf.get(off..end)?);
                    return Some(end);
                }
                let start = out.len();
                out.extend_from_slice(buf.get(off..off + 10)?);
                let mut pos = off + 10;
                for _ in 0..count {
                    pos = self.rw(buf, pos, kk, out)?;
                    pos = self.rw(buf, pos, vk, out)?;
                }
                if pos != end {
                    return None;
                }
                let s = (out.len() - start - 6) as u32;
                out[start + 2..start + 6].copy_from_slice(&s.to_le_bytes());
                Some(end)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_encode_rewrite() {
        // nesne: yol, 2 alan: dizgi + dosya
        let mut blob = 0x1234u32.to_le_bytes().to_vec();
        blob.extend_from_slice(&2u16.to_le_bytes());
        blob.extend_from_slice(&1u32.to_le_bytes());
        blob.push(STRING);
        blob.extend_from_slice(&5u16.to_le_bytes());
        blob.extend_from_slice(b"A.TEX");
        blob.extend_from_slice(&2u32.to_le_bytes());
        blob.push(FILE);
        blob.extend_from_slice(&77u64.to_le_bytes());
        let obj = decode_object(9, &blob).unwrap();
        assert_eq!(encode_object(&obj).unwrap(), blob);
        let strings: HashMap<Vec<u8>, Vec<u8>> = [(b"a.tex".to_vec(), b"bb/c.dds".to_vec())].into();
        let files: HashMap<u64, u64> = [(77u64, 88u64)].into();
        let out = rewrite_paths(&blob, &strings, &files, None).unwrap();
        let o = decode_object(9, &out).unwrap();
        assert_eq!(o.fields[0].value.data, Data::Raw(b"bb/c.dds".to_vec()));
        assert_eq!(o.fields[1].value.data, Data::Raw(88u64.to_le_bytes().to_vec()));
    }
}
