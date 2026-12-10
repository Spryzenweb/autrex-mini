//! Bir modun oyun verisi (GameData): oyunun BIN'lerinin bildirilmiş düzenlemeleri
//! (LeagueToolkit biçimi).
//!
//! Bir mod katmanı dosyaların yanında oyunun BIN'lerine düzenleme taşıyabilir:
//! "bu BIN'de, bu nesnenin bu özelliğini şu değere çek". .fantome'da META/info.json
//! katmanının GameData alanında ya da META/game_data/<katman>/game_data.yaml olarak.
//!
//! Uygulananlar (LTK Manager'ın şemasız uyguladığı gibi):
//! - target modülleri (tek BIN, oyun yolu ya da parça özeti) ve entries modülleri
//!   (adı verilen her nesne, onu bildiren her BIN'de);
//! - özellik düzenlemeleri: [indeks] ve {anahtar} alt simgeli noktalı yollar, özet
//!   biçimli adlar, yapılara inen bloklar, listelerde ve haritalarda set / + / -;
//! - BIN'in tuttuğu türe çevrilen değerler, tür iğneleri, yapı iğneleri ve oyunun
//!   kendi nesne kopyasındaki bir değere başvurular;
//! - bağlar (+links, -links: BIN'in bağımlılık listesi);
//! - nesne düzenlemeleri (objects): BIN'deki bir nesneden kopya ya da BIN'in tuttuğu
//!   bir sınıftan yeni nesne, sonra set'i; giriş düzenlemelerinden sonra silme.
//!
//! .ptch geçersiz kılma dosyaları henüz uygulanmaz (raporlanır, gerisi uygulanır).

use super::bintree::{decode_object, encode_object, fnv1a, BinObject, Data, Field, Struct, Value};
use super::bintree::{FILE, HASH, LIST, LIST2, MAP, OPTION, POINTER, EMBED, STRING};
use super::propbin::PropBin;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

pub const BOOL: u8 = 1;
pub const F32: u8 = 10;
pub const RGBA: u8 = 15;
pub const LINK: u8 = 132;
pub const FLAG: u8 = 135;

fn is_container(k: u8) -> bool {
    k == LIST || k == LIST2
}
fn is_struct(k: u8) -> bool {
    k == POINTER || k == EMBED
}
/// (bayt sayısı, işaretli)
fn int_format(k: u8) -> Option<(usize, bool)> {
    Some(match k {
        2 => (1, true),
        3 => (1, false),
        4 => (2, true),
        5 => (2, false),
        6 => (4, true),
        7 => (4, false),
        8 => (8, true),
        9 => (8, false),
        _ => return None,
    })
}
fn float_count(k: u8) -> Option<usize> {
    Some(match k {
        10 => 1,
        11 => 2,
        12 => 3,
        13 => 4,
        14 => 16,
        _ => return None,
    })
}
pub fn kind_named(name: &str) -> Option<u8> {
    Some(match name {
        "none" => 0,
        "bool" => 1,
        "i8" => 2,
        "u8" => 3,
        "i16" => 4,
        "u16" => 5,
        "i32" => 6,
        "u32" => 7,
        "i64" => 8,
        "u64" => 9,
        "f32" => 10,
        "vec2" => 11,
        "vec3" => 12,
        "vec4" => 13,
        "mtx44" => 14,
        "rgba" => 15,
        "string" => 16,
        "hash" => 17,
        "file" => 18,
        "list" => 128,
        "list2" => 129,
        "pointer" => 130,
        "embed" => 131,
        "link" => 132,
        "option" => 133,
        "map" => 134,
        "flag" => 135,
        _ => return None,
    })
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn hash8(s: &str) -> bool {
    s.len() == 10 && s.starts_with("0x") && is_hex(&s[2..])
}
fn hash16(s: &str) -> bool {
    s.len() == 18 && s.starts_with("0x") && is_hex(&s[2..])
}
fn chunk_hex(s: &str) -> bool {
    s.len() == 16 && is_hex(s)
}

/// Uygulanamayan tek düzenleme ve nedeni (LTK'nın neden kodları).
#[derive(Debug, Clone)]
pub struct Skip(pub String);

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

fn skip<T>(reason: &str, detail: impl std::fmt::Display) -> Result<T, Skip> {
    let d = detail.to_string();
    Err(Skip(if d.is_empty() { reason.to_string() } else { format!("{reason}: {d}") }))
}

type SR<T> = Result<T, Skip>;

// ------------------------------------------------------------------ değişmezler

/// Bildirimdeki bir değer (YAML ya da JSON), LTK etiketleri sözlüğe çevrilmiş.
#[derive(Clone, Debug, PartialEq)]
pub enum Lit {
    Null,
    Bool(bool),
    Int(i128),
    Float(f64),
    Str(String),
    List(Vec<Lit>),
    Map(Vec<(String, Lit)>),
}

impl Lit {
    fn get(&self, key: &str) -> Option<&Lit> {
        match self {
            Lit::Map(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    fn map(&self) -> Option<&Vec<(String, Lit)>> {
        match self {
            Lit::Map(m) => Some(m),
            _ => None,
        }
    }
    /// Python'daki doğruluk: boş ya da yok değilse.
    fn truthy(&self) -> bool {
        match self {
            Lit::Null => false,
            Lit::Bool(b) => *b,
            Lit::Int(n) => *n != 0,
            Lit::Float(f) => *f != 0.0,
            Lit::Str(s) => !s.is_empty(),
            Lit::List(l) => !l.is_empty(),
            Lit::Map(m) => !m.is_empty(),
        }
    }
}

fn py_float(f: f64) -> String {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e16 {
        format!("{f:.1}")
    } else {
        format!("{f}")
    }
}

/// Python'daki str(değer).
fn text(l: &Lit) -> String {
    match l {
        Lit::Null => "None".into(),
        Lit::Bool(b) => (if *b { "True" } else { "False" }).into(),
        Lit::Int(n) => n.to_string(),
        Lit::Float(f) => py_float(*f),
        Lit::Str(s) => s.clone(),
        Lit::List(_) | Lit::Map(_) => format!("{l:?}"),
    }
}

fn from_yaml(v: serde_yaml::Value) -> Lit {
    use serde_yaml::Value as Y;
    match v {
        Y::Null => Lit::Null,
        Y::Bool(b) => Lit::Bool(b),
        Y::Number(n) => {
            if let Some(i) = n.as_i64() {
                Lit::Int(i as i128)
            } else if let Some(u) = n.as_u64() {
                Lit::Int(u as i128)
            } else {
                Lit::Float(n.as_f64().unwrap_or(0.0))
            }
        }
        Y::String(s) => Lit::Str(s),
        Y::Sequence(s) => Lit::List(s.into_iter().map(from_yaml).collect()),
        Y::Mapping(m) => Lit::Map(m.into_iter().map(|(k, v)| (text(&from_yaml(k)), from_yaml(v))).collect()),
        Y::Tagged(t) => {
            let full = t.tag.to_string();
            let suffix = full.trim_start_matches('!').to_string();
            let inner = from_yaml(t.value);
            tagged(&suffix, inner)
        }
    }
}

/// LTK'nın yerel etiketleri: !ref, tür iğnesi (!f32), yapı etiketi
/// (!pointer(C), !embed) ve nesne sınıfı etiketi (!C).
fn tagged(suffix: &str, value: Lit) -> Lit {
    let (tag, klass) = match (suffix.find('('), suffix.ends_with(')')) {
        (Some(i), true) => (&suffix[..i], Some(suffix[i + 1..suffix.len() - 1].to_string())),
        _ => (suffix, None),
    };
    let value = match (&value, tag) {
        // !ref ve !string'in skaleri metin kalır
        (Lit::Int(_) | Lit::Float(_) | Lit::Bool(_), "ref" | "string") => Lit::Str(text(&value)),
        _ => value,
    };
    if tag == "ref" {
        return Lit::Map(vec![("ref".into(), value)]);
    }
    if tag == "pointer" || tag == "embed" {
        let mut body = Vec::new();
        if let Some(k) = klass {
            body.push(("class".into(), Lit::Str(k)));
        }
        if value != Lit::Null {
            body.push(("set".into(), value));
        }
        return Lit::Map(vec![(tag.into(), if body.is_empty() { Lit::Null } else { Lit::Map(body) })]);
    }
    if kind_named(tag).is_some() {
        return Lit::Map(vec![(tag.into(), value)]);
    }
    let mut m = vec![("class".to_string(), Lit::Str(tag.to_string()))];
    if value != Lit::Null {
        m.push(("set".into(), value));
    }
    Lit::Map(m)
}

pub fn parse_text(text: &str) -> Result<Lit, String> {
    let text = text.trim_start_matches('\u{feff}');
    match serde_yaml::from_str::<serde_yaml::Value>(text) {
        Ok(v) => Ok(from_yaml(v)),
        Err(e) => {
            // JSON (info.json) YAML olarak okunamazsa: sırasız da olsa JSON
            let j: serde_json::Value = serde_json::from_str(text).map_err(|_| e.to_string())?;
            Ok(from_yaml(serde_yaml::to_value(j).map_err(|e| e.to_string())?))
        }
    }
}

// ------------------------------------------------------------------ bildirimler

/// Bir katmanın bir modülü: neyi düzenlediği ve düzenleme toplulukları, sırasıyla.
#[derive(Clone, Debug)]
pub struct Module {
    pub layer: String,
    pub name: String,
    /// oyun yolu ya da 16 onaltılık basamaklı parça özeti
    pub target: Option<String>,
    pub entries: Option<Vec<(String, Lit)>>,
    pub edits: Vec<Lit>,
}

impl Module {
    pub fn label(&self) -> String {
        if self.name.is_empty() {
            self.layer.clone()
        } else {
            format!("{}: {}", self.layer, self.name)
        }
    }

    pub fn target_hash(&self) -> u64 {
        let t = self.target.as_deref().unwrap_or("");
        if chunk_hex(t) {
            return u64::from_str_radix(t, 16).unwrap_or(0);
        }
        super::wad::path_hash(t)
    }
}

/// Bir girişin nesne özeti: yazılmış özet ya da küçük harfli yolunun FNV-1a'sı.
pub fn entry_hash(name: &str) -> u32 {
    if hash8(name) {
        u32::from_str_radix(&name[2..], 16).unwrap_or(0)
    } else {
        fnv1a(name)
    }
}

fn modules_of(layer: &str, document: &Lit) -> Result<Vec<Module>, String> {
    let Some(doc) = document.map() else { return Ok(Vec::new()) };
    if doc.is_empty() {
        return Ok(Vec::new());
    }
    match document.get("version") {
        None | Some(Lit::Int(1)) => {}
        Some(v) => return Err(format!("declarations version {v:?} is not supported")),
    }
    let mut out = Vec::new();
    let raws = match document.get("modules") {
        Some(Lit::List(l)) => l.clone(),
        _ => Vec::new(),
    };
    for raw in raws {
        let Some(m) = raw.map() else { return Err("a module is not a mapping".into()) };
        let name = match raw.get("name") {
            Some(n) if n.truthy() => text(n),
            _ => String::new(),
        };
        if raw.has("entries") {
            let entries = raw.get("entries").and_then(|e| e.map().cloned()).unwrap_or_default();
            out.push(Module { layer: layer.into(), name, target: None, entries: Some(entries), edits: Vec::new() });
            continue;
        }
        let Some(target) = raw.get("target") else {
            return Err(format!("module {name:?} has neither a target nor entries"));
        };
        let edits = if raw.has("edits") {
            match raw.get("edits") {
                Some(Lit::List(l)) => l.clone(),
                Some(Lit::Null) | None => Vec::new(),
                Some(other) => vec![other.clone()],
            }
        } else {
            vec![Lit::Map(m.iter().filter(|(k, _)| !matches!(k.as_str(), "target" | "name" | "origin")).cloned().collect())]
        };
        out.push(Module { layer: layer.into(), name, target: Some(text(target)), entries: None, edits });
    }
    Ok(out)
}

/// Her katmanın modülleri, uygulanma sırasıyla: temel katman, sonra öncelik
/// (sonra ad) sırasıyla diğerleri. Bir .fantome'un (zip).
pub fn read_declarations(path: &Path) -> Result<Vec<Module>, String> {
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut zf = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
    let names: HashMap<String, String> =
        (0..zf.len()).filter_map(|i| zf.by_index_raw(i).ok().map(|e| e.name().to_string())).map(|n| (n.replace('\\', "/").to_lowercase(), n)).collect();
    let mut read = |name: &str| -> Option<String> {
        use std::io::Read;
        let orig = names.get(name)?;
        let mut e = zf.by_name(orig).ok()?;
        let mut s = Vec::new();
        e.read_to_end(&mut s).ok()?;
        Some(String::from_utf8_lossy(&s).into_owned())
    };
    let info = read("meta/info.json").and_then(|t| parse_text(&t).ok()).unwrap_or(Lit::Map(Vec::new()));
    let layers: Vec<(String, Lit)> = info.get("Layers").and_then(|l| l.map().cloned()).unwrap_or_default();
    let priority = |meta: &Lit| -> i128 {
        match meta.get("Priority") {
            Some(Lit::Int(n)) => *n,
            Some(Lit::Float(f)) => *f as i128,
            _ => 0,
        }
    };
    let mut order: Vec<(String, Lit)> = layers.clone();
    order.sort_by(|a, b| ((a.0 != "base") as u8, priority(&a.1), &a.0).cmp(&((b.0 != "base") as u8, priority(&b.1), &b.0)));
    let known: HashSet<String> = layers.iter().map(|(k, _)| k.to_lowercase()).collect();
    let seen: BTreeSet<String> = names
        .keys()
        .filter(|n| n.starts_with("meta/game_data/") && n.matches('/').count() >= 3)
        .filter_map(|n| n.split('/').nth(2).map(str::to_string))
        .collect();
    for extra in seen {
        if !known.contains(&extra) {
            order.push((extra, Lit::Map(Vec::new())));
        }
    }
    let mut modules = Vec::new();
    for (layer, meta) in order {
        let base = format!("meta/game_data/{}/game_data", layer.to_lowercase());
        let yaml = read(&format!("{base}.yaml")).or_else(|| read(&format!("{base}.yml")));
        let document = match yaml {
            Some(t) => parse_text(&t)?,
            None => meta.get("GameData").cloned().unwrap_or(Lit::Null),
        };
        modules.extend(modules_of(&layer, &document)?);
    }
    Ok(modules)
}

// ------------------------------------------------------------------ yollar

/// (alan özeti, alt simgeler)
pub type Segment = (u32, Vec<Sub>);

#[derive(Clone, Debug)]
pub enum Sub {
    Index(usize),
    Key(String),
}

/// Riot'un özellik yolu: noktayla ayrılmış adlar, her birinde [indeks] ya da {anahtar}.
pub fn parse_path(t: &str) -> SR<Vec<Segment>> {
    let b: Vec<char> = t.chars().collect();
    let n = b.len();
    let mut segments = Vec::new();
    let mut i = 0;
    loop {
        let start = i;
        while i < n && !matches!(b[i], '.' | '[' | '{') {
            i += 1;
        }
        let name: String = b[start..i].iter().collect();
        if name.is_empty() {
            return skip("InvalidPath", t);
        }
        let mut subs = Vec::new();
        while i < n && (b[i] == '[' || b[i] == '{') {
            let close = if b[i] == '[' { ']' } else { '}' };
            let Some(j) = (i + 1..n).find(|&j| b[j] == close) else { return skip("InvalidPath", t) };
            let inner: String = b[i + 1..j].iter().collect();
            if close == ']' {
                if inner.is_empty() || !inner.chars().all(|c| c.is_ascii_digit()) {
                    return skip("InvalidPath", t);
                }
                subs.push(Sub::Index(inner.parse().map_err(|_| Skip("InvalidPath".into()))?));
            } else {
                subs.push(Sub::Key(inner));
            }
            i = j + 1;
        }
        segments.push((entry_hash(&name), subs));
        if i == n {
            return Ok(segments);
        }
        if b[i] != '.' {
            return skip("InvalidPath", t);
        }
        i += 1;
    }
}

fn fields_of(v: &Value) -> SR<&Vec<Field>> {
    if is_struct(v.kind) {
        return match &v.data {
            Data::Struct(Some(s)) => Ok(&s.fields),
            _ => skip("NullPointer", ""),
        };
    }
    skip("CannotDescend", "")
}

fn fields_of_mut(v: &mut Value) -> SR<&mut Vec<Field>> {
    if is_struct(v.kind) {
        return match &mut v.data {
            Data::Struct(Some(s)) => Ok(&mut s.fields),
            _ => skip("NullPointer", ""),
        };
    }
    skip("CannotDescend", "")
}

fn raw(v: &Value) -> &[u8] {
    match &v.data {
        Data::Raw(r) => r,
        _ => &[],
    }
}

fn mk(kind: u8, bytes: Vec<u8>) -> Value {
    Value { kind, data: Data::Raw(bytes) }
}

/// Python int(text, 0): 0x / 0o / 0b önekleri ya da onluk.
fn parse_int0(t: &str) -> Option<i128> {
    let s = t.trim().replace('_', "");
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r.to_string()),
        None => (false, s.strip_prefix('+').unwrap_or(&s).to_string()),
    };
    let lower = s.to_lowercase();
    let v = if let Some(h) = lower.strip_prefix("0x") {
        i128::from_str_radix(h, 16).ok()?
    } else if let Some(o) = lower.strip_prefix("0o") {
        i128::from_str_radix(o, 8).ok()?
    } else if let Some(b) = lower.strip_prefix("0b") {
        i128::from_str_radix(b, 2).ok()?
    } else {
        if lower.len() > 1 && lower.starts_with('0') && lower.chars().any(|c| c != '0') {
            return None;
        }
        lower.parse::<i128>().ok()?
    };
    Some(if neg { -v } else { v })
}

/// Bir {anahtar} alt simgesindeki ya da sözlük anahtarındaki yazımdan harita anahtarı.
fn key_value(t: &str, kind: u8, width: usize) -> SR<Value> {
    if int_format(kind).is_some() {
        return match parse_int0(t) {
            Some(n) => int_value(n, kind),
            None => skip("InvalidKey", t),
        };
    }
    if (kind == HASH || kind == LINK || kind == FILE) && !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
        let n: u128 = t.parse().map_err(|_| Skip(format!("InvalidKey: {t}")))?;
        let w = if kind == FILE || width == 8 { 8 } else { 4 };
        if w == 4 && n > u32::MAX as u128 || n > u64::MAX as u128 {
            return skip("OutOfRange", t);
        }
        return Ok(mk(kind, (n as u64).to_le_bytes()[..w].to_vec()));
    }
    if kind == BOOL {
        return Ok(mk(kind, vec![(t.to_lowercase() == "true") as u8]));
    }
    if kind == F32 {
        let f: f64 = t.trim().parse().map_err(|_| Skip(format!("InvalidKey: {t}")))?;
        return Ok(mk(kind, (f as f32).to_le_bytes().to_vec()));
    }
    from_string(t, kind, width)
}

fn key_width(pairs: &[(Value, Value)], kk: u8) -> usize {
    if kk == HASH {
        pairs.first().map(|(k, _)| raw(k).len()).unwrap_or(4)
    } else {
        4
    }
}

fn subscript<'a>(container: &'a Value, sub: &Sub) -> SR<&'a Value> {
    match sub {
        Sub::Index(i) => {
            if !is_container(container.kind) && container.kind != OPTION {
                return skip("NotIndexable", "");
            }
            let Data::Items(_, items) = &container.data else { return skip("NotIndexable", "") };
            items.get(*i).ok_or_else(|| Skip(format!("IndexOutOfRange: {i}")))
        }
        Sub::Key(k) => {
            let Data::Pairs(kk, _, pairs) = &container.data else { return skip("NotIndexable", "") };
            if container.kind != MAP {
                return skip("NotIndexable", "");
            }
            let key = key_value(k, *kk, key_width(pairs, *kk))?;
            pairs.iter().find(|(pk, _)| pk.kind == key.kind && pk.data == key.data).map(|(_, v)| v).ok_or_else(|| Skip(format!("KeyNotFound: {k}")))
        }
    }
}

fn subscript_mut<'a>(container: &'a mut Value, sub: &Sub) -> SR<&'a mut Value> {
    let kind = container.kind;
    match sub {
        Sub::Index(i) => {
            if !is_container(kind) && kind != OPTION {
                return skip("NotIndexable", "");
            }
            let Data::Items(_, items) = &mut container.data else { return skip("NotIndexable", "") };
            let n = items.len();
            items.get_mut(*i).ok_or_else(|| Skip(format!("IndexOutOfRange: {i} of {n}")))
        }
        Sub::Key(k) => {
            if kind != MAP {
                return skip("NotIndexable", "");
            }
            let Data::Pairs(kk, _, pairs) = &mut container.data else { return skip("NotIndexable", "") };
            let key = key_value(k, *kk, key_width(pairs, *kk))?;
            pairs.iter_mut().find(|(pk, _)| pk.kind == key.kind && pk.data == key.data).map(|(_, v)| v).ok_or_else(|| Skip(format!("KeyNotFound: {k}")))
        }
    }
}

/// *segs*'teki değer (bir nesnenin ya da yapının alanlarından).
pub fn resolve<'a>(fields: &'a [Field], segs: &[Segment]) -> SR<&'a Value> {
    let (name, subs) = &segs[0];
    let Some(f) = fields.iter().find(|f| f.name == *name) else { return skip("MissingProperty", "") };
    let mut v = &f.value;
    for s in subs {
        v = subscript(v, s)?;
    }
    if segs.len() == 1 {
        return Ok(v);
    }
    resolve(fields_of(v)?, &segs[1..])
}

enum Loc<'a> {
    At(&'a mut Value),
    /// Yalnız son alan eksik: buraya eklenir
    Missing(&'a mut Vec<Field>, u32),
}

fn locate_mut<'a>(fields: &'a mut Vec<Field>, segs: &[Segment]) -> SR<Loc<'a>> {
    let (name, subs) = &segs[0];
    let Some(pos) = fields.iter().position(|f| f.name == *name) else {
        if segs.len() == 1 && subs.is_empty() {
            return Ok(Loc::Missing(fields, *name));
        }
        return skip("MissingProperty", "");
    };
    let mut v = &mut fields[pos].value;
    for s in subs {
        v = subscript_mut(v, s)?;
    }
    if segs.len() == 1 {
        return Ok(Loc::At(v));
    }
    locate_mut(fields_of_mut(v)?, &segs[1..])
}

/// (*segs*'teki değerin kopyası ya da yalnız son alanı eksikse None).
fn locate(fields: &[Field], segs: &[Segment]) -> SR<Option<Value>> {
    let (name, subs) = &segs[0];
    let Some(f) = fields.iter().find(|f| f.name == *name) else {
        if segs.len() == 1 && subs.is_empty() {
            return Ok(None);
        }
        return skip("MissingProperty", "");
    };
    let mut v = &f.value;
    for s in subs {
        v = subscript(v, s)?;
    }
    if segs.len() == 1 {
        return Ok(Some(v.clone()));
    }
    locate(fields_of(v)?, &segs[1..])
}

fn put(fields: &mut Vec<Field>, segs: &[Segment], value: Value) -> SR<()> {
    match locate_mut(fields, segs)? {
        Loc::At(v) => *v = value,
        Loc::Missing(fs, name) => fs.push(Field { name, value }),
    }
    Ok(())
}

// ------------------------------------------------------------------ değerler

#[derive(Clone, Debug)]
struct Shape {
    kind: u8,
    /// liste, list2, option: öğeler; harita: değerler
    item: Option<u8>,
    /// harita: anahtarlar
    key: Option<u8>,
    /// özet: 4 ya da 8 bayt (harita: değerlerinin)
    width: usize,
    key_width: usize,
    /// BIN'in orada tuttuğu değer, varsa
    template: Option<Value>,
}

impl Shape {
    fn bare(kind: u8) -> Shape {
        Shape { kind, item: None, key: None, width: 4, key_width: 4, template: None }
    }

    fn of(v: &Value) -> Shape {
        match &v.data {
            Data::Items(item, items) if is_container(v.kind) || v.kind == OPTION => {
                let width = if *item == HASH { items.first().map(|i| raw(i).len()).unwrap_or(4) } else { 4 };
                Shape { kind: v.kind, item: Some(*item), key: None, width, key_width: 4, template: Some(v.clone()) }
            }
            Data::Pairs(kk, vk, pairs) => Shape {
                kind: v.kind,
                item: Some(*vk),
                key: Some(*kk),
                width: if *vk == HASH { pairs.first().map(|(_, pv)| raw(pv).len()).unwrap_or(4) } else { 4 },
                key_width: key_width(pairs, *kk),
                template: Some(v.clone()),
            },
            _ => Shape {
                kind: v.kind,
                item: None,
                key: None,
                width: if v.kind == HASH { raw(v).len() } else { 4 },
                key_width: 4,
                template: Some(v.clone()),
            },
        }
    }

    /// Bir öğenin biçimi (listenin, option'ın, haritanın değerinin).
    fn item_shape(&self) -> SR<Shape> {
        let template = self.template.as_ref().and_then(|t| match &t.data {
            Data::Pairs(_, _, p) => p.first().map(|(_, v)| v.clone()),
            Data::Items(_, i) => i.first().cloned(),
            _ => None,
        });
        if let Some(t) = &template {
            return Ok(Shape::of(t));
        }
        let Some(item) = self.item else { return skip("Untypable", "the items' kind is not known") };
        Ok(Shape { kind: item, item: None, key: None, width: self.width, key_width: 4, template: None })
    }
}

fn is_pin(l: &Lit) -> Option<&str> {
    match l {
        Lit::Map(m) if m.len() == 1 && kind_named(&m[0].0).is_some() => Some(&m[0].0),
        _ => None,
    }
}

fn ref_of(l: &Lit) -> Option<&str> {
    match l {
        Lit::Map(m) if m.len() == 1 && m[0].0 == "ref" => match &m[0].1 {
            Lit::Str(s) => Some(s),
            _ => None,
        },
        _ => None,
    }
}

fn int_value(n: i128, kind: u8) -> SR<Value> {
    let (size, signed) = int_format(kind).ok_or_else(|| Skip("KindMismatch".into()))?;
    let bits = 8 * size as u32;
    let (lo, hi) = if signed { (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1) } else { (0, (1i128 << bits) - 1) };
    if n < lo || n > hi {
        return skip("OutOfRange", n);
    }
    Ok(mk(kind, n.to_le_bytes()[..size].to_vec()))
}

fn f32_of(l: &Lit) -> SR<f32> {
    match l {
        Lit::Int(n) => {
            let f = *n as f32;
            if f as i128 != *n || !f.is_finite() {
                return skip("PrecisionLoss", n);
            }
            Ok(f)
        }
        Lit::Float(f) => {
            if f.is_finite() && f.abs() > f32::MAX as f64 {
                return skip("Unknown", "float too large");
            }
            Ok(*f as f32)
        }
        other => skip("KindMismatch", format!("{other:?}")),
    }
}

fn from_string(t: &str, kind: u8, width: usize) -> SR<Value> {
    use xxhash_rust::{xxh3::xxh3_64, xxh64::xxh64};
    let low = t.to_lowercase();
    match kind {
        STRING => Ok(mk(kind, t.as_bytes().to_vec())),
        HASH if width == 8 => {
            if hash8(t) {
                return skip("KindMismatch", t);
            }
            let n = if hash16(t) { u64::from_str_radix(&t[2..], 16).unwrap_or(0) } else if t.is_empty() { 0 } else { xxh3_64(low.as_bytes()) };
            Ok(mk(kind, n.to_le_bytes().to_vec()))
        }
        HASH => {
            if hash16(t) {
                return Ok(mk(kind, u64::from_str_radix(&t[2..], 16).unwrap_or(0).to_le_bytes().to_vec()));
            }
            let n = if hash8(t) { u32::from_str_radix(&t[2..], 16).unwrap_or(0) } else if t.is_empty() { 0 } else { fnv1a(t) };
            Ok(mk(kind, n.to_le_bytes().to_vec()))
        }
        LINK => {
            let n = if hash8(t) { u32::from_str_radix(&t[2..], 16).unwrap_or(0) } else if t.is_empty() { 0 } else { fnv1a(t) };
            Ok(mk(kind, n.to_le_bytes().to_vec()))
        }
        FILE => {
            let n = if hash16(t) { u64::from_str_radix(&t[2..], 16).unwrap_or(0) } else if t.is_empty() { 0 } else { xxh64(low.as_bytes(), 0) };
            Ok(mk(kind, n.to_le_bytes().to_vec()))
        }
        _ => skip("KindMismatch", format!("a string for kind {kind}")),
    }
}

/// Oyunun nesnelerinin kendi kopyaları (başvurular için), önbellekli.
struct Refs<'a> {
    read_entry: &'a mut dyn FnMut(u32) -> Option<BinObject>,
    cache: HashMap<u32, Option<BinObject>>,
}

impl Refs<'_> {
    fn read(&mut self, t: &str) -> SR<Value> {
        let Some((entry, path)) = t.split_once(':') else { return skip("InvalidPath", format!("reference {t:?}")) };
        if entry.is_empty() || path.is_empty() {
            return skip("InvalidPath", format!("reference {t:?}"));
        }
        let h = entry_hash(entry);
        if !self.cache.contains_key(&h) {
            let o = (self.read_entry)(h);
            self.cache.insert(h, o);
        }
        let Some(obj) = &self.cache[&h] else { return skip("ReferenceMissingEntry", entry) };
        let segs = parse_path(path)?;
        resolve(&obj.fields, &segs).cloned().map_err(|e| Skip(format!("ReferenceUnresolved: {t} ({e})")))
    }

    /// Değişmez değerleri özelliklerinin biçimiyle okur (LTK'nın çevirme tablosu).
    fn value(&mut self, lit: &Lit, shape: &Shape) -> SR<Value> {
        if let Some(r) = ref_of(lit) {
            let v = self.read(r)?;
            let item_differs = shape.item.is_some()
                && (is_container(v.kind) || v.kind == OPTION)
                && matches!(&v.data, Data::Items(i, _) if Some(*i) != shape.item);
            if v.kind != shape.kind || item_differs {
                return skip("KindMismatch", format!("{r} holds kind {}, kind {} goes here", v.kind, shape.kind));
            }
            return Ok(v);
        }
        if let Some(pin) = is_pin(lit) {
            let inner = lit.get(pin).unwrap();
            if pin == "pointer" || pin == "embed" {
                return self.struct_pin(pin, inner, shape);
            }
            let pinned = kind_named(pin).unwrap();
            if ref_of(inner).is_some() {
                return skip("PinMismatch", "a type pin over a reference");
            }
            if is_container(shape.kind) || shape.kind == OPTION || shape.kind == MAP {
                if Some(pinned) != shape.item {
                    return skip("PinMismatch", pin);
                }
                return self.value(inner, shape);
            }
            if pinned != shape.kind {
                return skip("PinMismatch", pin);
            }
            return self.value(inner, shape);
        }
        let kind = shape.kind;
        let wrap_option = |s: &mut Self, l: &Lit| -> SR<Value> {
            let item = shape.item.ok_or_else(|| Skip("Untypable".into()))?;
            Ok(Value { kind, data: Data::Items(item, vec![s.value(l, &shape.item_shape()?)?]) })
        };
        match lit {
            Lit::Null => {
                if kind == HASH || kind == LINK || kind == FILE {
                    let n = if kind == FILE || (kind == HASH && shape.width == 8) { 8 } else { 4 };
                    return Ok(mk(kind, vec![0; n]));
                }
                if kind == POINTER {
                    return Ok(Value { kind, data: Data::Struct(None) });
                }
                if kind == OPTION {
                    return Ok(Value { kind, data: Data::Items(shape.item.unwrap_or(0), Vec::new()) });
                }
                skip("KindMismatch", "null")
            }
            Lit::Bool(b) => {
                if kind == BOOL || kind == FLAG {
                    return Ok(mk(kind, vec![*b as u8]));
                }
                skip("KindMismatch", b)
            }
            Lit::Int(n) => {
                if int_format(kind).is_some() {
                    return int_value(*n, kind);
                }
                if kind == FLAG {
                    if *n != 0 && *n != 1 {
                        return skip("OutOfRange", n);
                    }
                    return Ok(mk(kind, vec![*n as u8]));
                }
                if kind == F32 {
                    return Ok(mk(kind, f32_of(lit)?.to_le_bytes().to_vec()));
                }
                if kind == OPTION {
                    return wrap_option(self, lit);
                }
                skip("KindMismatch", n)
            }
            Lit::Float(f) => {
                if kind == F32 {
                    return Ok(mk(kind, f32_of(lit)?.to_le_bytes().to_vec()));
                }
                if kind == OPTION {
                    return wrap_option(self, lit);
                }
                skip("KindMismatch", f)
            }
            Lit::Str(s) => {
                if kind == OPTION {
                    return wrap_option(self, lit);
                }
                from_string(s, kind, shape.width)
            }
            Lit::List(l) => {
                if is_container(kind) {
                    let item = shape.item.ok_or_else(|| Skip("Untypable".into()))?;
                    return Ok(Value { kind, data: Data::Items(item, self.items(l, shape)?) });
                }
                if kind == OPTION {
                    if l.len() > 1 {
                        return skip("ArityMismatch", "an option holds at most one value");
                    }
                    let item = shape.item.ok_or_else(|| Skip("Untypable".into()))?;
                    return Ok(Value { kind, data: Data::Items(item, self.items(l, shape)?) });
                }
                if let Some(c) = float_count(kind).filter(|_| kind != F32) {
                    if l.len() != c {
                        return skip("ArityMismatch", format!("{} numbers", l.len()));
                    }
                    let mut out = Vec::new();
                    for x in l {
                        if matches!(x, Lit::Bool(_)) {
                            return skip("KindMismatch", format!("{x:?}"));
                        }
                        out.extend_from_slice(&f32_of(x)?.to_le_bytes());
                    }
                    return Ok(mk(kind, out));
                }
                if kind == RGBA {
                    if l.len() != 4 {
                        return skip("ArityMismatch", format!("{} numbers", l.len()));
                    }
                    let mut out = Vec::new();
                    for x in l {
                        match x {
                            Lit::Int(n) if (0..=255).contains(n) => out.push(*n as u8),
                            _ => return skip("OutOfRange", format!("{l:?}")),
                        }
                    }
                    return Ok(mk(kind, out));
                }
                skip("KindMismatch", "a list")
            }
            Lit::Map(m) => {
                if kind == MAP {
                    let (kk, vk) = (shape.key.ok_or_else(|| Skip("Untypable".into()))?, shape.item.ok_or_else(|| Skip("Untypable".into()))?);
                    return Ok(Value { kind, data: Data::Pairs(kk, vk, self.pairs(m, shape)?) });
                }
                if is_struct(kind) {
                    // BIN'in tuttuğu bir yapıya sözlük: alanları tek tek
                    let Some(t) = shape.template.as_ref().filter(|t| matches!(t.data, Data::Struct(Some(_)))) else {
                        return skip("Untypable", "a struct the BIN does not hold");
                    };
                    let mut v = t.clone();
                    for (key, sub) in m {
                        let segs = parse_path(key)?;
                        if segs.len() != 1 || !segs[0].1.is_empty() {
                            return skip("InvalidPath", key);
                        }
                        let fields = fields_of_mut(&mut v)?;
                        let current = locate(fields, &segs)?;
                        let shape = self.shape_for(current.as_ref(), sub)?;
                        let nv = self.value(sub, &shape)?;
                        put(fields_of_mut(&mut v)?, &segs, nv)?;
                    }
                    return Ok(v);
                }
                if kind == OPTION {
                    return wrap_option(self, lit);
                }
                skip("KindMismatch", "a mapping")
            }
        }
    }

    fn items(&mut self, lits: &[Lit], shape: &Shape) -> SR<Vec<Value>> {
        let s = shape.item_shape()?;
        lits.iter().map(|x| self.value(x, &s)).collect()
    }

    fn pairs(&mut self, lit: &[(String, Lit)], shape: &Shape) -> SR<Vec<(Value, Value)>> {
        let s = shape.item_shape()?;
        let kk = shape.key.ok_or_else(|| Skip("Untypable".into()))?;
        lit.iter().map(|(k, v)| Ok((key_value(k, kk, shape.key_width)?, self.value(v, &s)?))).collect()
    }

    fn struct_pin(&mut self, which: &str, body: &Lit, shape: &Shape) -> SR<Value> {
        let kind = kind_named(which).unwrap();
        if (is_container(shape.kind) || shape.kind == OPTION) && shape.item == Some(kind) {
            let inner = self.struct_pin(which, body, &shape.item_shape()?)?;
            return Ok(Value { kind: shape.kind, data: Data::Items(kind, vec![inner]) });
        }
        if shape.kind != kind {
            return skip("PinMismatch", which);
        }
        let empty = match body {
            Lit::Null => true,
            Lit::Map(m) => m.is_empty(),
            _ => false,
        };
        if empty {
            if kind != POINTER {
                return skip("KindMismatch", "a null embed");
            }
            return Ok(Value { kind, data: Data::Struct(None) });
        }
        if body.map().is_none() {
            return skip("KindMismatch", "a struct pin's body is a mapping");
        }
        let template: Option<&Struct> = shape.template.as_ref().and_then(|t| match &t.data {
            Data::Struct(Some(s)) => Some(s),
            _ => None,
        });
        let class_hash = match body.get("class") {
            Some(Lit::Str(k)) => entry_hash(k),
            _ => match template {
                Some(t) => t.class_hash,
                None => return skip("UnknownClass", "a struct pin with no class, where the BIN holds none"),
            },
        };
        let same = template.is_some_and(|t| t.class_hash == class_hash);
        let mut s = Value { kind, data: Data::Struct(Some(Struct { class_hash, fields: if same { template.unwrap().fields.clone() } else { Vec::new() } })) };
        if let Some(set) = body.get("set").and_then(|v| v.map()) {
            for (key, sub) in set {
                let segs = parse_path(key)?;
                if segs.len() != 1 || !segs[0].1.is_empty() {
                    return skip("InvalidPath", key);
                }
                let current = locate(fields_of(&s)?, &segs)?;
                let shape = self.shape_for(current.as_ref(), sub)?;
                let nv = self.value(sub, &shape)?;
                put(fields_of_mut(&mut s)?, &segs, nv)?;
            }
        }
        Ok(s)
    }

    /// Bir özelliğin biçimi: BIN'in tuttuğu değer, yoksa iğnenin ya da başvurunun dediği.
    fn shape_for(&mut self, current: Option<&Value>, lit: &Lit) -> SR<Shape> {
        if let Some(c) = current {
            return Ok(Shape::of(c));
        }
        if let Some(r) = ref_of(lit) {
            return Ok(Shape::of(&self.read(r)?));
        }
        if let Some(pin) = is_pin(lit) {
            let kind = kind_named(pin).unwrap();
            if is_struct(kind) {
                return Ok(Shape::bare(kind));
            }
            if is_container(kind) || kind == OPTION || kind == MAP {
                return skip("Untypable", "a pin on a container names its items, not the container");
            }
            return Ok(Shape::bare(kind));
        }
        skip("Untypable", "the BIN does not hold this property")
    }
}

// ------------------------------------------------------------------ uygulama

#[derive(Default, Debug)]
pub struct Report {
    pub properties: usize,
    pub links: usize,
    /// oluşturulan ve silinen
    pub objects: usize,
    pub skipped: Vec<String>,
}

impl Report {
    fn skip(&mut self, where_: &str, why: impl std::fmt::Display) {
        self.skipped.push(format!("{where_}: {why}"));
    }
}

fn sign_of(key: &str) -> (&str, &str) {
    match key.chars().next() {
        Some('+') => ("+", &key[1..]),
        Some('-') => ("-", &key[1..]),
        _ => ("", key),
    }
}

struct Editor<'a> {
    pb: PropBin,
    index: HashMap<u32, usize>,
    decoded: HashMap<u32, BinObject>,
    dropped: HashSet<usize>,
    refs: Refs<'a>,
    report: Report,
}

fn object_path(o: &[u8]) -> u32 {
    u32::from_le_bytes(o[..4].try_into().unwrap())
}

impl Editor<'_> {
    fn object(&mut self, h: u32) -> Option<BinObject> {
        if let Some(o) = self.decoded.get(&h) {
            return Some(o.clone());
        }
        let i = *self.index.get(&h)?;
        let o = decode_object(self.pb.classes[i], &self.pb.objects[i]).ok()?;
        self.decoded.insert(h, o.clone());
        Some(o)
    }

    fn apply(&mut self, body: &Lit, where_: &str) {
        let Some(m) = body.map() else {
            self.report.skip(where_, "an edit is a mapping");
            return;
        };
        let removals = match body.get("objects") {
            Some(objects) => self.create(objects, where_),
            None => Vec::new(),
        };
        for (key, value) in m {
            match key.as_str() {
                "links" | "+links" => self.links(value, true, where_),
                "-links" => self.links(value, false, where_),
                "overrides" => self.report.skip(&format!("{where_} {key}"), "not supported yet"),
                "objects" => {}
                _ => self.entry(key, value, where_),
            }
        }
        for name in removals {
            self.remove_object(&name, where_);
        }
    }

    fn create(&mut self, objects: &Lit, where_: &str) -> Vec<String> {
        let Some(objects) = objects.map() else {
            self.report.skip(&format!("{where_} objects"), "ObjectBodyShape");
            return Vec::new();
        };
        let held: HashSet<u32> = self.index.keys().copied().collect();
        let classes: HashSet<u32> = self.pb.classes.iter().copied().collect();
        let mut made: Vec<(String, Option<Lit>)> = Vec::new();
        let mut removals = Vec::new();
        for (name, body) in objects {
            let label = format!("{where_} objects {name}");
            let Some(bm) = body.map() else {
                self.report.skip(&label, "ObjectBodyShape");
                continue;
            };
            let keys: HashSet<&str> = bm.iter().map(|(k, _)| k.as_str()).collect();
            if keys.len() == 1 && keys.contains("remove") && body.get("remove") == Some(&Lit::Bool(true)) {
                removals.push(name.clone());
                continue;
            }
            if keys.iter().any(|k| !matches!(*k, "clone" | "class" | "set")) || keys.contains("clone") == keys.contains("class") {
                self.report.skip(&label, "ObjectBodyShape");
                continue;
            }
            let h = entry_hash(name);
            if self.index.contains_key(&h) {
                self.report.skip(&label, "ObjectExists");
                continue;
            }
            let obj = if let Some(src) = body.get("clone") {
                let source = text(src);
                let sh = entry_hash(&source);
                if !held.contains(&sh) {
                    self.report.skip(&label, format!("SourceMissing: {source}"));
                    continue;
                }
                let Some(mut obj) = self.object(sh) else {
                    self.report.skip(&label, format!("SourceMissing: {source}"));
                    continue;
                };
                obj.path_hash = h;
                rewrite_own_path(&mut obj, &source, sh, name, h);
                obj
            } else {
                let class = text(body.get("class").unwrap());
                let ch = entry_hash(&class);
                if !classes.contains(&ch) {
                    self.report.skip(&label, format!("UnknownClass: {class}"));
                    continue;
                }
                BinObject { path_hash: h, class_hash: ch, fields: Vec::new() }
            };
            let Ok(enc) = encode_object(&obj) else {
                self.report.skip(&label, "Unknown: cannot encode");
                continue;
            };
            self.pb.classes.push(obj.class_hash);
            self.pb.objects.push(enc);
            self.index.insert(h, self.pb.objects.len() - 1);
            self.decoded.insert(h, obj);
            self.report.objects += 1;
            made.push((name.clone(), body.get("set").cloned()));
        }
        for (name, set) in made {
            if let Some(set) = set.filter(|s| s.truthy()) {
                self.entry(&name, &set, &format!("{where_} objects"));
            }
        }
        removals
    }

    fn remove_object(&mut self, name: &str, where_: &str) {
        let h = entry_hash(name);
        let Some(i) = self.index.remove(&h) else {
            self.report.skip(&format!("{where_} objects {name}"), "RemovalUnmatched");
            return;
        };
        self.decoded.remove(&h);
        self.dropped.insert(i);
        self.report.objects += 1;
    }

    fn links(&mut self, paths: &Lit, add: bool, where_: &str) {
        let list: Vec<Lit> = match paths {
            Lit::List(l) => l.clone(),
            other => vec![other.clone()],
        };
        for p in list {
            let t = text(&p);
            let low = t.to_lowercase().into_bytes();
            let present: Vec<Vec<u8>> = self.pb.dependencies.iter().filter(|d| d.to_ascii_lowercase() == low).cloned().collect();
            if add && present.is_empty() {
                self.pb.dependencies.push(t.into_bytes());
                self.report.links += 1;
            } else if !add {
                if present.is_empty() {
                    self.report.skip(&format!("{where_} -links {t}"), "RemovalUnmatched");
                }
                for d in present {
                    if let Some(i) = self.pb.dependencies.iter().position(|x| *x == d) {
                        self.pb.dependencies.remove(i);
                        self.report.links += 1;
                    }
                }
            }
        }
    }

    fn entry(&mut self, name: &str, body: &Lit, where_: &str) {
        let h = entry_hash(name);
        let Some(mut obj) = self.object(h) else {
            self.report.skip(&format!("{where_} {name}"), "MissingObject");
            return;
        };
        let Some(m) = body.map() else {
            self.report.skip(&format!("{where_} {name}"), "an entry body is a mapping");
            return;
        };
        for k in ["links", "+links", "-links"] {
            if let Some(v) = body.get(k) {
                self.links(v, k != "-links", where_);
            }
        }
        let body: Vec<(String, Lit)> = m.iter().filter(|(k, _)| !matches!(k.as_str(), "links" | "+links" | "-links")).cloned().collect();
        // Yaprak düzenlemeleri yola göre, ilk görülme sırasıyla: set, sonra silmeler, sonra eklemeler
        let mut leaves: Vec<(String, Vec<(String, Vec<Segment>, Lit)>)> = Vec::new();
        let mut lowered = Vec::new();
        self.lower(&obj.fields, &[], "", &body, where_, name, &mut lowered);
        for (display, sign, segs, value) in lowered {
            match leaves.iter_mut().find(|(d, _)| *d == display) {
                Some((_, ops)) => ops.push((sign, segs, value)),
                None => leaves.push((display, vec![(sign, segs, value)])),
            }
        }
        for (display, mut ops) in leaves {
            ops.sort_by_key(|(s, _, _)| match s.as_str() {
                "" => 0,
                "-" => 1,
                _ => 2,
            });
            match self.apply_path(&mut obj.fields, &ops) {
                Ok(()) => self.report.properties += 1,
                Err(e) => self.report.skip(&format!("{where_} {name}.{display}"), e),
            }
        }
        self.decoded.insert(h, obj);
    }

    #[allow(clippy::too_many_arguments)]
    fn lower(&mut self, fields: &[Field], prefix: &[Segment], prefix_text: &str, body: &[(String, Lit)], where_: &str, name: &str, out: &mut Vec<(String, String, Vec<Segment>, Lit)>) {
        for (key, value) in body {
            let (sign, path) = sign_of(key);
            let t = if prefix_text.is_empty() { path.to_string() } else { format!("{prefix_text}.{path}") };
            let segs = match parse_path(path) {
                Ok(s) => prefix.iter().cloned().chain(s).collect::<Vec<_>>(),
                Err(e) => {
                    self.report.skip(&format!("{where_} {name}.{t}"), e);
                    continue;
                }
            };
            if sign.is_empty() {
                if let Some(m) = value.map().filter(|_| is_pin(value).is_none() && ref_of(value).is_none()) {
                    if let Ok(current) = resolve(fields, &segs) {
                        if is_struct(current.kind) {
                            if matches!(current.data, Data::Struct(None)) {
                                self.report.skip(&format!("{where_} {name}.{t}"), "NullPointer");
                                continue;
                            }
                            let m = m.clone();
                            self.lower(fields, &segs, &t, &m, where_, name, out);
                            continue;
                        }
                    }
                }
            }
            out.push((t, sign.to_string(), segs, value.clone()));
        }
    }

    fn apply_path(&mut self, fields: &mut Vec<Field>, ops: &[(String, Vec<Segment>, Lit)]) -> SR<()> {
        let segs = &ops[0].1;
        let mut result = locate(fields, segs)?;
        for (sign, _, lit) in ops {
            result = Some(match sign.as_str() {
                "" => {
                    let shape = self.refs.shape_for(result.as_ref(), lit)?;
                    self.refs.value(lit, &shape)?
                }
                "-" => match &result {
                    None => return skip("ContainerAbsent", ""),
                    Some(c) => self.remove(c, lit)?,
                },
                _ => self.add(result.as_ref(), lit)?,
            });
        }
        if let Some(v) = result {
            put(fields, segs, v)?;
        }
        Ok(())
    }

    fn remove(&mut self, container: &Value, lit: &Lit) -> SR<Value> {
        let lits: Vec<Lit> = match lit {
            Lit::List(l) => l.clone(),
            other => vec![other.clone()],
        };
        let shape = Shape::of(container);
        match &container.data {
            Data::Items(item, items) if is_container(container.kind) => {
                let mut out = items.clone();
                if is_struct(*item) {
                    let mut drop = HashSet::new();
                    for i in &lits {
                        match i {
                            Lit::Int(n) if *n >= 0 && (*n as usize) < items.len() => {
                                drop.insert(*n as usize);
                            }
                            other => return skip("RemovalUnmatched", format!("{other:?}")),
                        }
                    }
                    out = items.iter().enumerate().filter(|(n, _)| !drop.contains(n)).map(|(_, v)| v.clone()).collect();
                } else {
                    let s = shape.item_shape()?;
                    for x in &lits {
                        let v = self.refs.value(x, &s)?;
                        if !items.contains(&v) {
                            return skip("RemovalUnmatched", format!("{x:?}"));
                        }
                        out.retain(|i| *i != v);
                    }
                }
                Ok(Value { kind: container.kind, data: Data::Items(*item, out) })
            }
            Data::Pairs(kk, vk, pairs) if container.kind == MAP => {
                let mut pairs = pairs.clone();
                for x in &lits {
                    let k = key_value(&text(x), *kk, shape.key_width)?;
                    if !pairs.iter().any(|(pk, _)| *pk == k) {
                        return skip("RemovalUnmatched", format!("{x:?}"));
                    }
                    pairs.retain(|(pk, _)| *pk != k);
                }
                Ok(Value { kind: MAP, data: Data::Pairs(*kk, *vk, pairs) })
            }
            _ => skip("SignOnScalar", ""),
        }
    }

    fn add(&mut self, container: Option<&Value>, lit: &Lit) -> SR<Value> {
        let Some(container) = container else { return skip("Untypable", "an addition to a container the BIN does not hold") };
        let shape = Shape::of(container);
        match &container.data {
            Data::Items(item, items) if is_container(container.kind) => {
                let new = if let Lit::List(l) = lit {
                    self.refs.items(l, &shape)?
                } else if ref_of(lit).is_some() {
                    match self.refs.value(lit, &shape)?.data {
                        Data::Items(_, i) => i,
                        _ => return skip("KindMismatch", "a reference to a list"),
                    }
                } else {
                    vec![self.refs.value(lit, &shape.item_shape()?)?]
                };
                let mut out = items.clone();
                out.extend(new);
                Ok(Value { kind: container.kind, data: Data::Items(*item, out) })
            }
            Data::Pairs(kk, vk, pairs) if container.kind == MAP => {
                let new = if ref_of(lit).is_some() {
                    match self.refs.value(lit, &shape)?.data {
                        Data::Pairs(_, _, p) => p,
                        _ => return skip("KindMismatch", "a reference to a map"),
                    }
                } else if let Some(m) = lit.map() {
                    self.refs.pairs(m, &shape)?
                } else {
                    return skip("KindMismatch", "an addition to a map is a mapping");
                };
                let mut pairs = pairs.clone();
                for (k, v) in new {
                    match pairs.iter().position(|(pk, _)| pk.kind == k.kind && pk.data == k.data) {
                        Some(i) => pairs[i] = (k, v),
                        None => pairs.push((k, v)),
                    }
                }
                Ok(Value { kind: MAP, data: Data::Pairs(*kk, *vk, pairs) })
            }
            _ => skip("SignOnScalar", ""),
        }
    }

    fn to_bytes(mut self) -> Result<Vec<u8>, String> {
        for (h, obj) in &self.decoded {
            if let Some(&i) = self.index.get(h) {
                self.pb.objects[i] = encode_object(obj)?;
            }
        }
        if !self.dropped.is_empty() {
            let keep: Vec<usize> = (0..self.pb.objects.len()).filter(|i| !self.dropped.contains(i)).collect();
            self.pb.classes = keep.iter().map(|&i| self.pb.classes[i]).collect();
            self.pb.objects = keep.iter().map(|&i| self.pb.objects[i].clone()).collect();
        }
        Ok(self.pb.to_bytes())
    }
}

/// Bir kopyanın, kaynağını adlandıran üst düzey değerleri kopyayı adlandırır:
/// kaynağın nesne özetinin 4 baytlık özeti ve, iki ad da yol olarak yazılmışsa,
/// kaynağın yolunun XXH3'ünün 8 baytlık özeti ve yolunun kendisi (harf farkı yok).
fn rewrite_own_path(obj: &mut BinObject, source: &str, source_hash: u32, name: &str, h: u32) {
    use xxhash_rust::xxh3::xxh3_64;
    let as_paths = !hash8(source) && !hash8(name);
    let source_xxh3 = xxh3_64(source.to_lowercase().as_bytes());
    for f in &mut obj.fields {
        let v = &f.value;
        let r = raw(v);
        if v.kind == HASH && r.len() == 4 && u32::from_le_bytes(r.try_into().unwrap()) == source_hash {
            f.value = mk(HASH, h.to_le_bytes().to_vec());
        } else if as_paths && v.kind == HASH && r.len() == 8 && u64::from_le_bytes(r.try_into().unwrap()) == source_xxh3 {
            f.value = mk(HASH, xxh3_64(name.to_lowercase().as_bytes()).to_le_bytes().to_vec());
        } else if as_paths && v.kind == STRING && r.to_ascii_lowercase() == source.to_lowercase().into_bytes() {
            f.value = mk(STRING, name.as_bytes().to_vec());
        }
    }
}

/// *data* (bir BIN), her düzenleme sırasıyla uygulanmış, ve uygulananlar.
/// *bodies*: (nerede, düzenleme). *read_entry*: oyunun bir nesneden kendi kopyası
/// (başvurular için; oyunda yoksa None).
pub fn apply_edits(data: &[u8], bodies: &[(String, Lit)], read_entry: &mut dyn FnMut(u32) -> Option<BinObject>) -> Result<(Vec<u8>, Report), String> {
    let pb = PropBin::parse(data)?;
    let index: HashMap<u32, usize> = pb.objects.iter().enumerate().map(|(i, o)| (object_path(o), i)).collect();
    let mut ed = Editor { pb, index, decoded: HashMap::new(), dropped: HashSet::new(), refs: Refs { read_entry, cache: HashMap::new() }, report: Report::default() };
    for (where_, body) in bodies {
        ed.apply(body, where_);
    }
    if ed.report.properties == 0 && ed.report.links == 0 && ed.report.objects == 0 {
        return Ok((data.to_vec(), ed.report));
    }
    let report = std::mem::take(&mut ed.report);
    Ok((ed.to_bytes()?, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        let p = parse_path("a.b[2].c{0x10}").unwrap();
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].0, fnv1a("a"));
        assert!(matches!(p[1].1[0], Sub::Index(2)));
        assert!(matches!(&p[2].1[0], Sub::Key(k) if k == "0x10"));
        assert!(parse_path("a..b").is_err());
        assert_eq!(parse_path("0x0000002a").unwrap()[0].0, 42);
    }

    #[test]
    fn yaml_tags() {
        let l = parse_text("a: !f32 1\nb: !ref X:y\nc: !pointer(Foo) {x: 1}\nd: !Bar\ne: !string 12").unwrap();
        assert_eq!(l.get("a"), Some(&Lit::Map(vec![("f32".into(), Lit::Int(1))])));
        assert_eq!(l.get("b"), Some(&Lit::Map(vec![("ref".into(), Lit::Str("X:y".into()))])));
        assert_eq!(
            l.get("c"),
            Some(&Lit::Map(vec![("pointer".into(), Lit::Map(vec![("class".into(), Lit::Str("Foo".into())), ("set".into(), Lit::Map(vec![("x".into(), Lit::Int(1))]))]))]))
        );
        assert_eq!(l.get("d"), Some(&Lit::Map(vec![("class".into(), Lit::Str("Bar".into()))])));
        assert_eq!(l.get("e"), Some(&Lit::Map(vec![("string".into(), Lit::Str("12".into()))])));
    }

    fn one_object_bin(fields: Vec<Field>) -> Vec<u8> {
        let obj = BinObject { path_hash: fnv1a("Obj"), class_hash: fnv1a("C"), fields };
        let pb = PropBin { version: 3, dependencies: vec![], classes: vec![obj.class_hash], objects: vec![encode_object(&obj).unwrap()] };
        pb.to_bytes()
    }

    #[test]
    fn edits_a_float_and_a_list() {
        let data = one_object_bin(vec![
            Field { name: fnv1a("speed"), value: mk(F32, 1.0f32.to_le_bytes().to_vec()) },
            Field { name: fnv1a("ids"), value: Value { kind: LIST, data: Data::Items(7, vec![mk(7, 1u32.to_le_bytes().to_vec())]) } },
        ]);
        let body = parse_text("Obj:\n  speed: 2.5\n  +ids: [5]\n").unwrap();
        let (out, rep) = apply_edits(&data, &[("t".into(), body)], &mut |_| None).unwrap();
        assert_eq!(rep.properties, 2, "{:?}", rep.skipped);
        let pb = PropBin::parse(&out).unwrap();
        let o = decode_object(pb.classes[0], &pb.objects[0]).unwrap();
        assert_eq!(raw(&o.fields[0].value), 2.5f32.to_le_bytes());
        assert!(matches!(&o.fields[1].value.data, Data::Items(7, v) if v.len() == 2));
    }

    #[test]
    fn clones_an_object() {
        let data = one_object_bin(vec![Field { name: fnv1a("x"), value: mk(6, 3i32.to_le_bytes().to_vec()) }]);
        let body = parse_text("objects:\n  New:\n    clone: Obj\n    set:\n      x: 9\n").unwrap();
        let (out, rep) = apply_edits(&data, &[("t".into(), body)], &mut |_| None).unwrap();
        assert_eq!(rep.objects, 1, "{:?}", rep.skipped);
        let pb = PropBin::parse(&out).unwrap();
        assert_eq!(pb.objects.len(), 2);
        let o = decode_object(pb.classes[1], &pb.objects[1]).unwrap();
        assert_eq!(o.path_hash, fnv1a("New"));
        assert_eq!(raw(&o.fields[0].value), 9i32.to_le_bytes());
    }
}
