//! Dokular.
//!
//! - Sıkıştırılmamış (BGRA8) bir TEX, oyunun kendi arayüz dokuları gibi DXT5
//!   yazılır: dörtte bir boyutta, kendi slotuna sığar.
//! - Bir TEX, DDS olarak yazılır: dolgulu bir TEX'i oyun yanlış okur, DDS'in
//!   başlığı ise her mipmap'in yerini söyler.
//! - Hiçbir slota sığmayan doku, en büyük boyutları atılarak küçültülür.

pub const TEX_HEADER: usize = 12;
pub const TEX_DXT5: u8 = 12;
pub const TEX_BGRA8: u8 = 20;

/// (genişlik, yükseklik, biçim, mipmap var mı); TEX değilse None.
pub fn tex_info(tex: &[u8]) -> Option<(u16, u16, u8, bool)> {
    if tex.len() < TEX_HEADER || &tex[..4] != b"TEX\0" {
        return None;
    }
    let w = u16::from_le_bytes([tex[4], tex[5]]);
    let h = u16::from_le_bytes([tex[6], tex[7]]);
    Some((w, h, tex[9], tex[11] & 1 != 0))
}

fn to_565(c: [i32; 3]) -> u32 {
    let r = (c[0] * 31 + 127) / 255;
    let g = (c[1] * 63 + 127) / 255;
    let b = (c[2] * 31 + 127) / 255;
    ((r << 11) | (g << 5) | b) as u32
}

fn from_565(v: u32) -> [i32; 3] {
    let (r, g, b) = ((v >> 11 & 31) as i32, (v >> 5 & 63) as i32, (v & 31) as i32);
    [(r * 255 + 15) / 31, (g * 255 + 31) / 63, (b * 255 + 15) / 31]
}

/// Bir görüntünün DXT5 (BC3) blokları: B, G, R, A sırasıyla (yükseklik, genişlik)
/// piksel; iki boyut da 4'ün katı.
pub fn encode_dxt5(bgra: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(width * height);
    for by in 0..height / 4 {
        for bx in 0..width / 4 {
            let mut rgb = [[0i32; 3]; 16];
            let mut alpha = [0i32; 16];
            for y in 0..4 {
                for x in 0..4 {
                    let p = ((by * 4 + y) * width + bx * 4 + x) * 4;
                    let i = y * 4 + x;
                    rgb[i] = [bgra[p + 2] as i32, bgra[p + 1] as i32, bgra[p] as i32];
                    alpha[i] = bgra[p + 3] as i32;
                }
            }
            // Alfa: bloğun en yükseği ve en düşüğü, aralarında altı adım
            let a0 = *alpha.iter().max().unwrap();
            let a1 = *alpha.iter().min().unwrap();
            let span = (a0 - a1).max(1);
            let mut a_bits: u64 = 0;
            for (i, &a) in alpha.iter().enumerate() {
                let level = ((a0 - a) * 14 + span) / (2 * span);
                let idx = if a0 == a1 {
                    0
                } else if level == 0 {
                    0
                } else if level == 7 {
                    1
                } else {
                    level + 1
                } as u64;
                a_bits |= idx << (3 * i);
            }
            // Renk: görünen piksellerin kutusu, uçları köşeleri
            let shown: Vec<usize> = (0..16).filter(|&i| alpha[i] > 0).collect();
            let (mut high, mut low) = ([0i32; 3], [0i32; 3]);
            if !shown.is_empty() {
                for k in 0..3 {
                    high[k] = shown.iter().map(|&i| rgb[i][k]).max().unwrap();
                    low[k] = shown.iter().map(|&i| rgb[i][k]).min().unwrap();
                }
            }
            let (mut c0, mut c1) = (to_565(high), to_565(low));
            if c0 < c1 {
                std::mem::swap(&mut c0, &mut c1);
            }
            let (e0, e1) = (from_565(c0), from_565(c1));
            let axis = [e0[0] - e1[0], e0[1] - e1[1], e0[2] - e1[2]];
            let length = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).max(1);
            let mut c_bits: u32 = 0;
            for (i, px) in rgb.iter().enumerate() {
                let along: i32 = (0..3).map(|k| (px[k] - e1[k]) * axis[k]).sum();
                let step = (along * 6 + length).div_euclid(2 * length).clamp(0, 3);
                let idx = if c0 == c1 { 0 } else { [1u32, 3, 2, 0][step as usize] };
                c_bits |= idx << (2 * i);
            }
            out.push(a0 as u8);
            out.push(a1 as u8);
            out.extend_from_slice(&a_bits.to_le_bytes()[..6]);
            out.extend_from_slice(&(c0 as u16).to_le_bytes());
            out.extend_from_slice(&(c1 as u16).to_le_bytes());
            out.extend_from_slice(&c_bits.to_le_bytes());
        }
    }
    out
}

/// Mipmap'siz sıkıştırılmamış (BGRA8) bir TEX, aynı görüntü DXT5 olarak:
/// *header* (oyunun o yoldaki kendi dosyasının 12 baytı) altında, yoksa kendi
/// başlığı biçimi değişmiş olarak; çevrilmeyen dosya için None.
pub fn bgra_tex_as_dxt5(tex: &[u8], header: Option<&[u8]>) -> Option<Vec<u8>> {
    let (w, h, fmt, mips) = tex_info(tex)?;
    let (w, h) = (w as usize, h as usize);
    if fmt != TEX_BGRA8 || mips || w % 4 != 0 || h % 4 != 0 || w == 0 || h == 0 || tex.len() != TEX_HEADER + w * h * 4 {
        return None;
    }
    let mut out = match header {
        Some(hd) if hd.len() >= TEX_HEADER => hd[..TEX_HEADER].to_vec(),
        _ => {
            let mut hd = tex[..TEX_HEADER].to_vec();
            hd[9] = TEX_DXT5;
            hd
        }
    };
    out.extend_from_slice(&encode_dxt5(&tex[TEX_HEADER..], w, h));
    Some(out)
}

/// Bir TEX dokusu (DXT1, DXT5 ya da BGRA8; mipmap'li ya da değil) aynı görüntü
/// bir DDS dosyası olarak; çevrilmeyen için None.
pub fn tex_as_dds(tex: &[u8]) -> Option<Vec<u8>> {
    let (w, h, fmt, _) = tex_info(tex)?;
    let flags = tex[11];
    if w == 0 || h == 0 || flags & !1 != 0 {
        return None;
    }
    let (four, block): (Option<&[u8; 4]>, usize) = match fmt {
        10 => (Some(b"DXT1"), 8),
        12 => (Some(b"DXT5"), 16),
        20 => (None, 0),
        _ => return None,
    };
    let level = |mw: usize, mh: usize| -> usize {
        if four.is_some() {
            ((mw + 3) / 4).max(1) * ((mh + 3) / 4).max(1) * block
        } else {
            mw * mh * 4
        }
    };
    let (mut sizes, mut mw, mut mh) = (Vec::new(), w as usize, h as usize);
    loop {
        sizes.push(level(mw, mh));
        if flags & 1 == 0 || (mw == 1 && mh == 1) {
            break;
        }
        mw = (mw / 2).max(1);
        mh = (mh / 2).max(1);
    }
    let body = &tex[12..];
    if sizes.iter().sum::<usize>() > body.len() {
        return None;
    }
    // TEX mipmap'lerini küçükten büyüğe, DDS büyükten küçüğe tutar
    let mut mips: Vec<&[u8]> = Vec::new();
    let mut pos = 0;
    for &n in sizes.iter().rev() {
        mips.push(&body[pos..pos + n]);
        pos += n;
    }
    mips.reverse();
    let count = mips.len() as u32;
    let dds_flags: u32 = 0x1 | 0x2 | 0x4 | 0x1000 | if count > 1 { 0x20000 } else { 0 } | if four.is_some() { 0x80000 } else { 0x8 };
    let caps: u32 = 0x1000 | if count > 1 { 0x400008 } else { 0 };
    let mut out = Vec::with_capacity(128 + pos);
    out.extend_from_slice(b"DDS ");
    for v in [124u32, dds_flags, h as u32, w as u32, mips[0].len() as u32, 0, count] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&[0u8; 44]);
    match four {
        Some(f) => {
            for v in [32u32, 0x4] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(f);
            out.extend_from_slice(&[0u8; 20]);
        }
        None => {
            for v in [32u32, 0x41] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&[0u8; 4]);
            for v in [32u32, 0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    for v in [caps, 0, 0, 0, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for m in mips {
        out.extend_from_slice(m);
    }
    Some(out)
}

fn dds_block(four: &[u8]) -> Option<usize> {
    match four {
        b"DXT1" | b"ATI1" | b"BC4U" => Some(8),
        b"DXT3" | b"DXT5" | b"ATI2" | b"BC5U" => Some(16),
        _ => None,
    }
}

fn dds_level_size(four: &[u8], bits: usize, w: usize, h: usize) -> usize {
    match dds_block(four) {
        Some(b) => ((w + 3) / 4).max(1) * ((h + 3) / 4).max(1) * b,
        None => w * h * bits / 8,
    }
}

fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// Aynı doku en büyük boyutları atılmış olarak, her seferinde daha küçük:
/// mipmap'leri bir alt boyuttan başlayan bir DDS. (baytlar, genişlik, yükseklik)
pub fn smaller_textures(data: &[u8]) -> Vec<(Vec<u8>, usize, usize)> {
    let mut out = Vec::new();
    let dds = if data.starts_with(b"TEX\0") {
        match tex_as_dds(data) {
            Some(d) => d,
            None => return out,
        }
    } else {
        data.to_vec()
    };
    if !dds.starts_with(b"DDS ") || dds.len() < 128 {
        return out;
    }
    let (mut h, mut w) = (rd32(&dds, 12) as usize, rd32(&dds, 16) as usize);
    let mut mips = rd32(&dds, 28);
    let fourcc = dds[84..88].to_vec();
    let pf_flags = rd32(&dds, 80);
    let bits = rd32(&dds, 88) as usize;
    let compressed = pf_flags & 0x4 != 0;
    if fourcc == b"DX10" || (compressed && dds_block(&fourcc).is_none()) || (!compressed && bits == 0) {
        return out;
    }
    let mut header = dds[..128].to_vec();
    let mut body: &[u8] = &dds[128..];
    let four_eff: &[u8] = if compressed { &fourcc } else { b"" };
    while mips > 1 && w > 1 && h > 1 {
        let top = dds_level_size(four_eff, bits, w, h);
        if top > body.len() {
            return out;
        }
        body = &body[top..];
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        mips -= 1;
        header[12..16].copy_from_slice(&(h as u32).to_le_bytes());
        header[16..20].copy_from_slice(&(w as u32).to_le_bytes());
        let pitch = if compressed { dds_level_size(&fourcc, bits, w, h) } else { w * bits / 8 };
        header[20..24].copy_from_slice(&(pitch as u32).to_le_bytes());
        header[28..32].copy_from_slice(&mips.to_le_bytes());
        if mips == 1 {
            let f = rd32(&header, 8) & !0x20000;
            header[8..12].copy_from_slice(&f.to_le_bytes());
        }
        out.push(([&header[..], body].concat(), w, h));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dds_and_smaller() {
        // 8x8 DXT5, mipmap'li: 8x8 (64 B), 4x4 (16), 2x2 (16), 1x1 (16)
        let mut tex = b"TEX\0".to_vec();
        tex.extend_from_slice(&8u16.to_le_bytes());
        tex.extend_from_slice(&8u16.to_le_bytes());
        tex.extend_from_slice(&[1, TEX_DXT5, 0, 1]);
        tex.extend(std::iter::repeat(7u8).take(16 * 3 + 64));
        let dds = tex_as_dds(&tex).unwrap();
        assert_eq!(dds.len(), 128 + 112);
        let smaller = smaller_textures(&tex);
        assert_eq!(smaller.iter().map(|s| (s.1, s.2)).collect::<Vec<_>>(), vec![(4, 4), (2, 2), (1, 1)]);
        assert_eq!(smaller[0].0.len(), 128 + 48);
    }

    #[test]
    fn flat_block_is_exact() {
        let px = [10u8, 20, 30, 255].repeat(16);
        let b = encode_dxt5(&px, 4, 4);
        assert_eq!(b.len(), 16);
        assert_eq!((b[0], b[1]), (255, 255));
    }
}
