//! Takes the original character's hair pieces off before the native mesh swap.
//!
//! Head hair, beards, brows and lashes are strand "grooms" the game finds from the worn piece,
//! not from the outfit mesh: they keep drawing on the head bones after the mesh is replaced
//! (Jason's beard over the new face, his hair floating beside the new head). Taking the pieces
//! off removes their grooms. The kinds come from the game's clothing catalogue (layout from the
//! appearance_menu mod's `catalog.rs`).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use viper::appearance::Outfit;
use viper::{Game, Ped};
use viper_rt::engine::rd;
use viper_rt::link::game_addr;
use viper_rt::sys;

#[allow(dead_code)]
#[path = "../../holo-sdk/mods/appearance_menu/src/kinds.rs"]
mod kinds;

const PIECES: u32 = 0x0AB5_66C0;
const SITES: [(u32, [u8; 7]); 2] = [
    (0x03E4_6589, [0x48, 0x8b, 0x35, 0x30, 0x01, 0xd1, 0x06]),
    (0x03E4_65F9, [0x48, 0x8b, 0x35, 0x30, 0x01, 0xd1, 0x06]),
];
const PIECE_SIZE: usize = 0x58;
const PIECE_KIND: usize = 0x18;
const PARENT: usize = 0x04;

/// Hair kinds whose pieces carry grooms: style kinds only (colours stay, they draw nothing).
const HAIR_KINDS: [(u32, &str); 11] = [
    (0x129C_4311, "stubble"),
    (0x1A19_EE85, "mustache"),
    (0x37FF_DDAF, "legacyhair"),
    (0x44D2_709F, "beard"),
    (0x5438_003C, "hairaccs"),
    (0x5A0F_0F72, "chin"),
    (0x7C50_AD43, "brows"),
    (0x83A6_64E7, "lashes"),
    (0x864B_03AE, "hair"),
    (0xBF71_443E, "hairpresets"),
    (0xF693_CF81, "chops"),
];

/// When pieces were last taken off (ms): the swap waits for the game to redo the character.
pub static STRIPPED_AT: AtomicU64 = AtomicU64::new(0);

fn readable(at: usize, len: usize) -> bool {
    if !(0x1_0000..0x7FFF_FFFE_0000).contains(&at) {
        return false;
    }
    let mut p = at;
    while p < at + len {
        match sys::query(p) {
            Some(r) if r.readable() && r.base + r.size > p => p = r.base + r.size,
            _ => return false,
        }
    }
    true
}

fn get<T: Copy>(at: usize) -> Option<T> {
    // SAFETY: checked readable right before.
    readable(at, core::mem::size_of::<T>()).then(|| unsafe { rd::<T>(at) })
}

/// The catalogue record of a piece (hash table of 0xD0-byte groups, 16 slots of 12 bytes).
fn record(hash: u32) -> Option<usize> {
    let t: usize = get(game_addr(PIECES))?;
    if get::<u8>(t + 0x28)? != 1 {
        return None;
    }
    let records: usize = get(t + 0x10)?;
    let n = (get::<u32>(t + 0x18)? & 0x0FFF_FFFF) as usize;
    let groups: usize = get(t + 0x20)?;
    if !n.is_power_of_two() || n > 0x1_0000 {
        return None;
    }
    for g in 0..n {
        let base = groups + g * 0xD0;
        let ctrl: [u8; 16] = get(base)?;
        let keys: [[u8; 12]; 16] = get(base + 0x10)?;
        for (c, k) in ctrl.iter().zip(&keys) {
            if *c < 0x80 && k[..4] == hash.to_le_bytes() {
                let index = u32::from_le_bytes([k[4], k[5], k[6], k[7]]) as usize;
                let rec = records + index * PIECE_SIZE;
                return (index < n * 16 && get::<u32>(rec)? == hash).then_some(rec);
            }
        }
    }
    None
}

/// A piece's kind: its own, or the one it inherits.
fn kind_of(hash: u32) -> u32 {
    let mut at = record(hash);
    for _ in 0..8 {
        let Some(r) = at else { break };
        match get::<u32>(r + PIECE_KIND) {
            Some(k) if k != 0 => return k,
            _ => {}
        }
        at = get::<u32>(r + PARENT).filter(|h| *h != 0).and_then(record);
    }
    0
}

/// Takes the ped's hair pieces off. Returns how many were taken off.
pub fn strip(g: &Game<'_>, ped: &Ped<'_>) -> usize {
    if !SITES.iter().all(|(rva, want)| get::<[u8; 7]>(game_addr(*rva)) == Some(*want)) {
        viper::log!("model-replacement: hair: the clothing catalogue isn't where expected; hair stays");
        return 0;
    }
    let Ok(o) = Outfit::of(g, ped) else { return 0 };
    let items = o.items(g);
    o.release(g);
    let mut off: Vec<(u32, &str)> = Vec::new();
    for it in &items {
        let k = kind_of(it.hash);
        // Skin layers the game paints in the head/body texture space (tan, sunburn, oil, dirt,
        // marks) and body-hair grooms land on the new mesh's UVs as dark patches: off too.
        let layer = kinds::find(k).and_then(|(n, w)| {
            // Hair colours tint the head part's shader (Holo's hair came out Jason's brown).
            let body_hair = matches!(
                n,
                "chesthair" | "leghair" | "armpithair" | "bodyhair" | "genitalhair" | "haircolor" | "beardcolor" | "browscolor" | "lashescolor" | "chesthaircolor" | "leghaircolor"
            );
            (body_hair
                || w.starts_with("Skin / Tan")
                || w.starts_with("Skin / Wet")
                || w.starts_with("Skin / Other marks")
                || w.starts_with("Special / Dirt"))
                .then_some(if n.is_empty() { w } else { n })
        });
        if let Some(name) = HAIR_KINDS.iter().find(|(h, _)| *h == k).map(|(_, n)| *n).or(layer) {
            if ped.take_off(it.hash).is_ok() {
                off.push((it.hash, name));
            }
        }
    }
    if !off.is_empty() {
        STRIPPED_AT.store(viper_rt::sys::now_ms(), Ordering::Relaxed);
        viper::log!(
            "model-replacement: took off {} hair and skin-layer pieces of {} worn so they don't draw on the new model: {:x?}",
            off.len(),
            items.len(),
            off
        );
    }
    off.len()
}
