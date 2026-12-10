//! XXH3_64 (tohumsuz, 240 bayttan uzun) için kapalı biçimli sonek çözücü
//!.
//!
//! Bir önek, hedef uzunluk ve hedef 64 bit özet verilince, önek + sonek'in
//! xxh3_64'ü hedefe eşit olacak biçimde 32 bayt çözülür:
//!
//! * tail: son yarım bloğun başındaki dört şerit kelimesi doğrudan çözülür.
//! * block: aynı dört kelime son tam bloğa konur, o bloğun karıştırması tersine
//!   çevrilerek çözüm geçirilir (son 64 baytlık şerit pencereyle çakışırsa).
//! * last32: son 32 bayt (son şeridin 4..7. şeritleri) çözülür.
//!
//! Her biri tam 32 bayt yazar ve çağıranın önekine dokunmaz.

const M32: u64 = 0xFFFF_FFFF;
const PRIME32_1: u64 = 0x9E37_79B1;
const PRIME32_2: u64 = 0x85EB_CA77;
const PRIME32_3: u64 = 0xC2B2_AE3D;
const PRIME64_1: u64 = 0x9E37_79B1_85EB_CA87;
const PRIME64_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const PRIME64_3: u64 = 0x1656_67B1_9E37_79F9;
const PRIME64_4: u64 = 0x85EB_CA77_C2B2_AE63;
const PRIME64_5: u64 = 0x27D4_EB2F_1656_67C5;

const AVALANCHE_PRIME: u64 = 0x1656_6791_9E37_79F9;

const fn inv64(a: u64) -> u64 {
    // Newton: a tek sayı
    let mut x = a;
    let mut i = 0;
    while i < 6 {
        x = x.wrapping_mul(2u64.wrapping_sub(a.wrapping_mul(x)));
        i += 1;
    }
    x
}
const INV_AVALANCHE_PRIME: u64 = inv64(AVALANCHE_PRIME);
const INV_PRIME32_1: u64 = inv64(PRIME32_1);

const SECRET: [u8; 192] = [
    0xB8, 0xFE, 0x6C, 0x39, 0x23, 0xA4, 0x4B, 0xBE, 0x7C, 0x01, 0x81, 0x2C, 0xF7, 0x21, 0xAD, 0x1C,
    0xDE, 0xD4, 0x6D, 0xE9, 0x83, 0x90, 0x97, 0xDB, 0x72, 0x40, 0xA4, 0xA4, 0xB7, 0xB3, 0x67, 0x1F,
    0xCB, 0x79, 0xE6, 0x4E, 0xCC, 0xC0, 0xE5, 0x78, 0x82, 0x5A, 0xD0, 0x7D, 0xCC, 0xFF, 0x72, 0x21,
    0xB8, 0x08, 0x46, 0x74, 0xF7, 0x43, 0x24, 0x8E, 0xE0, 0x35, 0x90, 0xE6, 0x81, 0x3A, 0x26, 0x4C,
    0x3C, 0x28, 0x52, 0xBB, 0x91, 0xC3, 0x00, 0xCB, 0x88, 0xD0, 0x65, 0x8B, 0x1B, 0x53, 0x2E, 0xA3,
    0x71, 0x64, 0x48, 0x97, 0xA2, 0x0D, 0xF9, 0x4E, 0x38, 0x19, 0xEF, 0x46, 0xA9, 0xDE, 0xAC, 0xD8,
    0xA8, 0xFA, 0x76, 0x3F, 0xE3, 0x9C, 0x34, 0x3F, 0xF9, 0xDC, 0xBB, 0xC7, 0xC7, 0x0B, 0x4F, 0x1D,
    0x8A, 0x51, 0xE0, 0x4B, 0xCD, 0xB4, 0x59, 0x31, 0xC8, 0x9F, 0x7E, 0xC9, 0xD9, 0x78, 0x73, 0x64,
    0xEA, 0xC5, 0xAC, 0x83, 0x34, 0xD3, 0xEB, 0xC3, 0xC5, 0x81, 0xA0, 0xFF, 0xFA, 0x13, 0x63, 0xEB,
    0x17, 0x0D, 0xDD, 0x51, 0xB7, 0xF0, 0xDA, 0x49, 0xD3, 0x16, 0x55, 0x26, 0x29, 0xD4, 0x68, 0x9E,
    0x2B, 0x16, 0xBE, 0x58, 0x7D, 0x47, 0xA1, 0xFC, 0x8F, 0xF8, 0xB8, 0xD1, 0x7A, 0xD0, 0x31, 0xCE,
    0x45, 0xCB, 0x3A, 0x8F, 0x95, 0x16, 0x04, 0x28, 0xAF, 0xD7, 0xFB, 0xCA, 0xBB, 0x4B, 0x40, 0x7E,
];

#[inline]
fn rd(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

#[inline]
fn wr(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn acc_512(acc: &mut [u64; 8], data: &[u8], sec: &[u8], start_lane: usize) {
    for i in start_lane..8 {
        let dv = rd(data, i * 8);
        let dk = dv ^ rd(sec, i * 8);
        acc[i ^ 1] = acc[i ^ 1].wrapping_add(dv);
        acc[i] = acc[i].wrapping_add((dk & M32) * (dk >> 32));
    }
}

/// Tam blokların [first, last) şeritlerini toplu ekleyen değerler (karıştırmadan önce).
fn block_sums(buf: &[u8], first: usize, last: usize) -> Vec<[u64; 8]> {
    let mut out = Vec::with_capacity(last.saturating_sub(first));
    for b in first..last {
        let mut sums = [0u64; 8];
        let base = b * 1024;
        for s in 0..16 {
            acc_512(&mut sums, &buf[base + s * 64..base + s * 64 + 64], &SECRET[s * 8..s * 8 + 64], 0);
        }
        out.push(sums);
    }
    out
}

fn accumulate_blocks(acc: &mut [u64; 8], buf: &[u8], first: usize, last: usize) {
    for sums in block_sums(buf, first, last) {
        for i in 0..8 {
            let mut x = acc[i].wrapping_add(sums[i]);
            x ^= x >> 47;
            acc[i] = (x ^ rd(&SECRET, 128 + i * 8)).wrapping_mul(PRIME32_1);
        }
    }
}

fn scramble(acc: &mut [u64; 8]) {
    for i in 0..8 {
        acc[i] = scramble_lane(acc[i], rd(&SECRET, 128 + i * 8));
    }
}

fn scramble_lane(mut x: u64, sk: u64) -> u64 {
    x ^= x >> 47;
    x ^= sk;
    x.wrapping_mul(PRIME32_1)
}

fn inv_scramble_lane(mut x: u64, sk: u64) -> u64 {
    x = x.wrapping_mul(INV_PRIME32_1);
    x ^= sk;
    x ^ (x >> 47)
}

fn inv_avalanche(out: u64) -> u64 {
    let h2 = out ^ (out >> 32);
    let h1 = h2.wrapping_mul(INV_AVALANCHE_PRIME);
    h1 ^ (h1 >> 37)
}

fn acc_init() -> [u64; 8] {
    [PRIME32_3, PRIME64_1, PRIME64_2, PRIME64_3, PRIME64_4, PRIME32_2, PRIME64_5, PRIME32_1]
}

fn mul128_fold64(a: u64, b: u64) -> u64 {
    let p = (a as u128) * (b as u128);
    (p as u64) ^ ((p >> 64) as u64)
}

/// (acc[0], acc[1]) birleşim teriminin üretmesi gereken değer.
fn target_mix(target: u64, total_len: usize, acc: &[u64; 8]) -> u64 {
    let target_res = inv_avalanche(target);
    let mut other = (total_len as u64).wrapping_mul(PRIME64_1);
    for i in 1..4 {
        let s0 = rd(&SECRET, 11 + i * 16);
        let s1 = rd(&SECRET, 11 + i * 16 + 8);
        other = other.wrapping_add(mul128_fold64(acc[2 * i] ^ s0, acc[2 * i + 1] ^ s1));
    }
    target_res.wrapping_sub(other)
}

/// acc[0]'a delta0, acc[1]'e delta1 ekleyen dört kelimeyi yazar.
#[allow(clippy::too_many_arguments)]
fn write_window(buf: &mut [u8], off_a: usize, off_b: usize, delta0: u64, delta1: u64, k0_a: u64, k1_a: u64, k0_b: u64, k1_b: u64) {
    let t0 = delta0.wrapping_sub(k1_a & M32).wrapping_sub((k1_b >> 32) << 32);
    let d1_a = ((t0 >> 32) << 32) | (k1_a & M32);
    let d1_b = (k1_b & 0xFFFF_FFFF_0000_0000) | (t0 & M32);
    let t1 = delta1.wrapping_sub(k0_a & M32).wrapping_sub((k0_b >> 32) << 32);
    let d0_a = ((t1 >> 32) << 32) | (k0_a & M32);
    let d0_b = (k0_b & 0xFFFF_FFFF_0000_0000) | (t1 & M32);
    wr(buf, off_a, d0_a);
    wr(buf, off_a + 8, d1_a);
    wr(buf, off_b, d0_b);
    wr(buf, off_b + 8, d1_b);
}

/// Son yarım blokta, önekten sonra ardışık iki şerit.
pub fn tail_plan(total_len: usize, last_start: usize, prefix_len: usize) -> Option<(usize, usize)> {
    let nb_stripes = ((total_len - 1) - last_start) / 64;
    let s0 = ((prefix_len as i64 - last_start as i64 + 63).div_euclid(64)).max(0) as usize;
    let s1 = s0 + 1;
    if s1 >= nb_stripes || last_start + s1 * 64 + 16 > total_len - 64 {
        return None;
    }
    Some((s0, s1))
}

fn add_tail(acc: &mut [u64; 8], buf: &[u8], total_len: usize, last_start: usize, skip: Option<(usize, usize)>) {
    let nb_stripes = ((total_len - 1) - last_start) / 64;
    for s in 0..nb_stripes {
        let start_lane = match skip {
            Some((a, b)) if s == a || s == b => 2,
            _ => 0,
        };
        let o = last_start + s * 64;
        acc_512(acc, &buf[o..o + 64], &SECRET[s * 8..s * 8 + 64], start_lane);
    }
}

fn solve_tail(buf: &mut [u8], total_len: usize, target: u64, nb_blocks: usize, last_start: usize, plan: (usize, usize)) {
    let mut acc = acc_init();
    let (s0, s1) = plan;
    accumulate_blocks(&mut acc, buf, 0, nb_blocks);
    add_tail(&mut acc, buf, total_len, last_start, Some(plan));
    acc_512(&mut acc, &buf[total_len - 64..total_len], &SECRET[121..185], 0);
    let mix0 = target_mix(target, total_len, &acc);
    let want0 = mix0 ^ rd(&SECRET, 11);
    let want1 = 1 ^ rd(&SECRET, 19);
    let d0 = want0.wrapping_sub(acc[0]);
    let d1 = want1.wrapping_sub(acc[1]);
    let (k0_a, k1_a) = (rd(&SECRET, 8 * s0), rd(&SECRET, 8 * s0 + 8));
    let (k0_b, k1_b) = (rd(&SECRET, 8 * s1), rd(&SECRET, 8 * s1 + 8));
    write_window(buf, last_start + s0 * 64, last_start + s1 * 64, d0, d1, k0_a, k1_a, k0_b, k1_b);
}

fn block_s0(nb_blocks: usize, prefix_len: usize) -> usize {
    let base = (nb_blocks - 1) * 1024;
    let mut s0 = 0;
    while base + s0 * 64 < prefix_len {
        s0 += 2;
    }
    s0
}

fn solve_block(buf: &mut [u8], total_len: usize, target: u64, nb_blocks: usize, last_start: usize, prefix_len: usize) -> Result<(), String> {
    let mut acc = acc_init();
    let base = (nb_blocks - 1) * 1024;
    let s0 = block_s0(nb_blocks, prefix_len);
    if s0 + 1 >= 16 {
        return Err("prefix reaches too far into the last full block to solve".into());
    }
    let s1 = s0 + 1;
    accumulate_blocks(&mut acc, buf, 0, nb_blocks - 1);
    for s in 0..16 {
        let o = base + s * 64;
        acc_512(&mut acc, &buf[o..o + 64], &SECRET[s * 8..s * 8 + 64], if s == s0 || s == s1 { 2 } else { 0 });
    }
    let pre = acc;
    scramble(&mut acc);
    add_tail(&mut acc, buf, total_len, last_start, None);
    acc_512(&mut acc, &buf[total_len - 64..total_len], &SECRET[121..185], 0);
    let mix0 = target_mix(target, total_len, &acc);
    let want0 = mix0 ^ rd(&SECRET, 11);
    let want1 = 1 ^ rd(&SECRET, 19);
    let (sk0, sk1) = (rd(&SECRET, 128), rd(&SECRET, 136));
    let d0 = want0.wrapping_sub(acc[0]);
    let d1 = want1.wrapping_sub(acc[1]);
    let pre0 = inv_scramble_lane(scramble_lane(pre[0], sk0).wrapping_add(d0), sk0);
    let pre1 = inv_scramble_lane(scramble_lane(pre[1], sk1).wrapping_add(d1), sk1);
    let delta0 = pre0.wrapping_sub(pre[0]);
    let delta1 = pre1.wrapping_sub(pre[1]);
    let (k0_a, k1_a) = (rd(&SECRET, 8 * s0), rd(&SECRET, 8 * s0 + 8));
    let (k0_b, k1_b) = (rd(&SECRET, 8 * s1), rd(&SECRET, 8 * s1 + 8));
    write_window(buf, base + s0 * 64, base + s1 * 64, delta0, delta1, k0_a, k1_a, k0_b, k1_b);
    Ok(())
}

fn last32_ok(total_len: usize, prefix_len: usize) -> bool {
    (total_len - 1) % 64 >= 31 && prefix_len <= total_len - 32
}

fn block_ok(total_len: usize, nb_blocks: usize, prefix_len: usize) -> bool {
    if nb_blocks < 1 {
        return false;
    }
    let base = (nb_blocks - 1) * 1024;
    let s0 = block_s0(nb_blocks, prefix_len);
    s0 + 1 < 16 && base + (s0 + 1) * 64 + 16 <= total_len - 64
}

fn solve_last32(buf: &mut [u8], total_len: usize, target: u64, nb_blocks: usize, last_start: usize) {
    let mut acc = acc_init();
    accumulate_blocks(&mut acc, buf, 0, nb_blocks);
    add_tail(&mut acc, buf, total_len, last_start, None);
    let off = total_len - 64;
    let sec = &SECRET[121..185];
    for i in 0..4 {
        let dv = rd(buf, off + i * 8);
        let dk = dv ^ rd(sec, i * 8);
        acc[i ^ 1] = acc[i ^ 1].wrapping_add(dv);
        acc[i] = acc[i].wrapping_add((dk & M32) * (dk >> 32));
    }
    let k: Vec<u64> = (0..8).map(|i| rd(&SECRET, 11 + i * 8)).collect();
    let head_mix = mul128_fold64(acc[0] ^ k[0], acc[1] ^ k[1]).wrapping_add(mul128_fold64(acc[2] ^ k[2], acc[3] ^ k[3]));
    let want_sum = inv_avalanche(target).wrapping_sub((total_len as u64).wrapping_mul(PRIME64_1));
    let want_45_67 = want_sum.wrapping_sub(head_mix);
    let (sk4, sk5, sk6, sk7) = (rd(sec, 32), rd(sec, 40), rd(sec, 48), rd(sec, 56));
    let dv4 = (1 ^ k[5]).wrapping_sub(acc[5]);
    let dv6 = ((1u64 << 32) ^ k[7]).wrapping_sub(acc[7]);
    let d4 = dv4 ^ sk4;
    let d6 = dv6 ^ sk6;
    let sk5_lo = sk5 & M32;
    let sk7_lo = sk7 & M32;
    let acc4_base = acc[4].wrapping_add(sk5_lo).wrapping_add((d4 & M32) * (d4 >> 32));
    let acc6_base = acc[6].wrapping_add(sk7_lo).wrapping_add((d6 & M32) * (d6 >> 32));
    let x6_lo = (acc6_base ^ k[6]) & M32;
    let m45_lo = (acc4_base ^ k[4]) & M32;
    let want_m67_lo = want_45_67.wrapping_sub(m45_lo) & M32;
    let dv7_hi = (want_m67_lo ^ (k[6] >> 32)).wrapping_sub(acc6_base >> 32) & M32;
    let mix67 = (x6_lo << 32) | want_m67_lo;
    let want_m45 = want_45_67.wrapping_sub(mix67);
    let want_acc4_hi = (want_m45 ^ k[4]) >> 32;
    let dv5_hi = want_acc4_hi.wrapping_sub(acc4_base >> 32) & M32;
    let dv5 = (dv5_hi << 32) | sk5_lo;
    let dv7 = (dv7_hi << 32) | sk7_lo;
    wr(buf, off + 32, dv4);
    wr(buf, off + 40, dv5);
    wr(buf, off + 48, dv6);
    wr(buf, off + 56, dv7);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Construction {
    Tail,
    Block,
    Last32,
}

impl Construction {
    pub fn label(self) -> &'static str {
        match self {
            Construction::Tail => "tail",
            Construction::Block => "block",
            Construction::Last32 => "last32",
        }
    }
}

pub fn choose_construction(prefix_len: usize, total_len: usize) -> Option<Construction> {
    if total_len <= 240 {
        return None;
    }
    let nb_blocks = (total_len - 1) / 1024;
    let last_start = nb_blocks * 1024;
    if tail_plan(total_len, last_start, prefix_len).is_some() {
        Some(Construction::Tail)
    } else if block_ok(total_len, nb_blocks, prefix_len) {
        Some(Construction::Block)
    } else if last32_ok(total_len, prefix_len) {
        Some(Construction::Last32)
    } else {
        None
    }
}

/// Herhangi bir tam 1024 baytlık bloğun (solve_block) 0. ve 1. şeritlerinde 32
/// bayt çözer; sonraki blokların karıştırması geriye doğru çevrilir. Böylece
/// çözülen baytlar dosyanın içindeki bir dolgu bölgesinde (Wwise BKHD) durur.
pub fn solve_at_block(buf: &[u8], target: u64, solve_block: usize) -> Result<Vec<u8>, String> {
    let mut out = buf.to_vec();
    let total_len = out.len();
    let nb_blocks = (total_len - 1) / 1024;
    let last_start = nb_blocks * 1024;
    if solve_block >= nb_blocks {
        return Err(format!("solve_block {solve_block} out of range (nb_blocks={nb_blocks})"));
    }
    let mut acc = acc_init();
    accumulate_blocks(&mut acc, &out, 0, solve_block);
    let base = solve_block * 1024;
    for s in 0..16 {
        let o = base + s * 64;
        acc_512(&mut acc, &out[o..o + 64], &SECRET[s * 8..s * 8 + 64], if s < 2 { 2 } else { 0 });
    }
    let pre = acc;
    scramble(&mut acc);
    let mut deltas = Vec::new();
    for d in block_sums(&out, solve_block + 1, nb_blocks) {
        for i in 0..8 {
            acc[i] = acc[i].wrapping_add(d[i]);
        }
        deltas.push((d[0], d[1]));
        scramble(&mut acc);
    }
    let mut tail_d = [0u64; 8];
    add_tail(&mut tail_d, &out, total_len, last_start, None);
    acc_512(&mut tail_d, &out[total_len - 64..total_len], &SECRET[121..185], 0);
    for i in 0..8 {
        acc[i] = acc[i].wrapping_add(tail_d[i]);
    }
    let mix0 = target_mix(target, total_len, &acc);
    let mut w0 = (mix0 ^ rd(&SECRET, 11)).wrapping_sub(tail_d[0]);
    let mut w1 = (1 ^ rd(&SECRET, 19)).wrapping_sub(tail_d[1]);
    let (sk0, sk1) = (rd(&SECRET, 128), rd(&SECRET, 136));
    for (d0, d1) in deltas.into_iter().rev() {
        w0 = inv_scramble_lane(w0, sk0).wrapping_sub(d0);
        w1 = inv_scramble_lane(w1, sk1).wrapping_sub(d1);
    }
    w0 = inv_scramble_lane(w0, sk0);
    w1 = inv_scramble_lane(w1, sk1);
    let delta0 = w0.wrapping_sub(pre[0]);
    let delta1 = w1.wrapping_sub(pre[1]);
    let (k0_a, k1_a, k0_b, k1_b) = (rd(&SECRET, 0), rd(&SECRET, 8), rd(&SECRET, 8), rd(&SECRET, 16));
    write_window(&mut out, base, base + 64, delta0, delta1, k0_a, k1_a, k0_b, k1_b);
    Ok(out)
}

/// `prefix` ile başlayan, xxh3_64'ü `target` olan `total_len` baytlık tampon.
/// `filler`: önekten sonraki baytlar (len(prefix) + len(filler) == total_len).
pub fn solve_suffix(prefix: &[u8], total_len: usize, target: u64, filler: &[u8]) -> Result<Vec<u8>, String> {
    if total_len <= 240 {
        return Err("total_len must be > 240 bytes".into());
    }
    if prefix.len() + filler.len() != total_len {
        return Err("len(prefix) + len(filler) must equal total_len".into());
    }
    let nb_blocks = (total_len - 1) / 1024;
    let last_start = nb_blocks * 1024;
    let mut buf = Vec::with_capacity(total_len);
    buf.extend_from_slice(prefix);
    buf.extend_from_slice(filler);
    match choose_construction(prefix.len(), total_len) {
        Some(Construction::Tail) => {
            let plan = tail_plan(total_len, last_start, prefix.len()).unwrap();
            solve_tail(&mut buf, total_len, target, nb_blocks, last_start, plan);
        }
        Some(Construction::Block) => solve_block(&mut buf, total_len, target, nb_blocks, last_start, prefix.len())?,
        Some(Construction::Last32) => solve_last32(&mut buf, total_len, target, nb_blocks, last_start),
        None => {
            return Err(format!(
                "No closed-form window fits a {total_len}-byte chunk with a {}-byte prefix",
                prefix.len()
            ))
        }
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xxhash_rust::xxh3::xxh3_64;

    fn bytes(n: usize, seed: u64) -> Vec<u8> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (x >> 33) as u8
            })
            .collect()
    }

    #[test]
    fn inverses() {
        assert_eq!(AVALANCHE_PRIME.wrapping_mul(INV_AVALANCHE_PRIME), 1);
        assert_eq!(PRIME32_1.wrapping_mul(INV_PRIME32_1), 1);
    }

    #[test]
    fn every_construction_hits_the_target() {
        let mut seen = std::collections::HashSet::new();
        for (i, total) in [241usize, 300, 1023, 1024, 1025, 1100, 2047, 2048, 3000, 4095, 70_000, 123_457].iter().enumerate() {
            for prefix_len in [0usize, 1, 50, 200, total / 2, total.saturating_sub(40)] {
                let Some(mode) = choose_construction(prefix_len, *total) else { continue };
                seen.insert(mode);
                let target = xxh3_64(&bytes(*total, i as u64 + 99));
                let prefix = bytes(prefix_len, i as u64);
                let filler = bytes(total - prefix_len, 7);
                let out = solve_suffix(&prefix, *total, target, &filler).unwrap();
                assert_eq!(xxh3_64(&out), target, "{mode:?} total {total} prefix {prefix_len}");
                assert_eq!(&out[..prefix_len], &prefix[..]);
            }
        }
        assert_eq!(seen.len(), 3, "{seen:?}");
    }

    #[test]
    fn at_block_hits_the_target() {
        for total in [3000usize, 10_000, 50_001] {
            let buf = bytes(total, 3);
            let target = xxh3_64(&bytes(total, 4));
            for block in [0, 1, (total - 1) / 1024 - 1] {
                let out = solve_at_block(&buf, target, block).unwrap();
                assert_eq!(xxh3_64(&out), target);
                assert_eq!(&out[..block * 1024], &buf[..block * 1024]);
                assert_eq!(&out[block * 1024 + 128..], &buf[block * 1024 + 128..]);
            }
        }
    }
}

/// Bilinen çıktıyla bayt bayt karşılaştırma.
#[cfg(test)]
mod parity {
    use super::*;
    use crate::wadalign::wad::{content_digest, det_filler, prefix_budget};
    use sha2::{Digest, Sha256};

    fn short(h: Sha256) -> String {
        crate::wadalign::wad::hex(&h.finalize())[..16].to_string()
    }

    #[test]
    fn known_output() {
        let mut h = Sha256::new();
        for csz in (200..9000).step_by(3).chain([70000, 123457, 1048577]) {
            h.update((prefix_budget(csz) as u64).to_le_bytes());
        }
        assert_eq!(short(h), "f8c5c1f29d837ed1");
        assert_eq!(content_digest(b"hello world"), "fc3131b30a4ffcfc31616ba03bbf06f1");
        let mut h = Sha256::new();
        h.update(det_filler("Annie|stub|1", 5000));
        assert_eq!(short(h), "6310936f4ee4c647");
        let mut h = Sha256::new();
        for total in [241usize, 300, 1025, 2048, 3000, 70000] {
            for pl in [0, 1, 50, 200, total / 2, total - 40] {
                if choose_construction(pl, total).is_none() {
                    continue;
                }
                let prefix: Vec<u8> = (0..pl).map(|i| (i * 7) as u8).collect();
                let filler: Vec<u8> = (0..total - pl).map(|i| (i * 13) as u8).collect();
                h.update(solve_suffix(&prefix, total, 0x123456789abcdef0 ^ total as u64, &filler).unwrap());
            }
        }
        for total in [3000usize, 10000] {
            let buf: Vec<u8> = (0..total).map(|i| (i * 31) as u8).collect();
            for b in [0, 1] {
                h.update(solve_at_block(&buf, 0xfedcba9876543210, b).unwrap());
            }
        }
        assert_eq!(short(h), "69f139451f027549");
    }
}
