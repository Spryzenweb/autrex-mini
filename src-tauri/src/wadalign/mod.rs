//! Kostümü LTK olmadan, oyunun kendi WAD'larına diskte yazarak uygular.
//!
//! Bir kostüm paketi
//! oyunun WAD'larının bir yamasına çevrilir: değişen her slot, slotun tam
//! sıkışık boyutu, açık boyutu ve XXH3_64 özetiyle yeni baytlar alır; böylece
//! her arşivin başlığı ve içindekiler tablosu bayt bayt oyununki kalır. Yama
//! maçtan hemen önce yerinde yazılır, oyun kapanınca geri alınır.

pub mod wad;
pub mod xxh3;
pub mod build;
pub mod propbin;
pub mod bintree;
pub mod textures;
pub mod mods;
pub mod patch;
pub mod backend;
pub mod objindex;
pub mod gamedata;
pub mod plans;
