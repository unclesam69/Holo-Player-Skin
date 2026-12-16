//! The player's control actions below the script commands: disabling all of them at once, with a
//! deadline the game keeps, and listing them.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, Ordering};

use viper_layout::game::{self as g, control_map as cm};
use viper_layout::Site;

use crate::engine::{plausible, rd};
use crate::link::game_addr;

const SITES: [Site; 2] = [g::PLAYER_CONTROLS, g::CONTROLS_DISABLE_ALL_FOR];

/// 0 = not checked yet, 1 = all match, 2 = one differs.
static CHECKED: AtomicU8 = AtomicU8::new(0);

/// Whether the game's bytes match every site this module calls (checked once).
pub fn supported() -> bool {
    if !crate::link::is_linked() {
        return false;
    }
    match CHECKED.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let ok = SITES.iter().all(|s| {
                // SAFETY: inside the game image (RVAs of the supported build, a few bytes each).
                let have = unsafe { core::slice::from_raw_parts(game_addr(s.rva) as *const u8, s.bytes.len()) };
                have == s.bytes
            });
            CHECKED.store(if ok { 1 } else { 2 }, Ordering::Relaxed);
            ok
        }
    }
}

/// The player's control object (pad 0), 0 if none.
fn player_controls() -> usize {
    if !supported() {
        return 0;
    }
    let c = game_fn!(g::PLAYER_CONTROLS, fn(u32) -> usize)(0);
    if plausible(c) {
        c
    } else {
        0
    }
}

/// Disables every control action of the player's pad now and keeps them disabled for `ms` more
/// (the game holds the deadline, whatever thread or rate calls this). Returns `false` when this
/// game build doesn't have the function. The game's own per-action disable, so each action reads
/// as up and does nothing, whether a pad, a keyboard or a mouse drives it.
pub fn disable_all_for(ms: u32) -> bool {
    let c = player_controls();
    if c == 0 {
        return false;
    }
    // SAFETY: a u32 global of the supported build (checked by the sites above).
    let sources = unsafe { rd::<u32>(game_addr(g::CONTROL_DISABLE_SOURCES)) };
    game_fn!(g::CONTROLS_DISABLE_ALL_FOR, fn(usize, u32, u32))(c, ms, sources);
    true
}

/// Every control action of the player's pad, by name hash (unordered). Empty when this game build
/// doesn't have the map or it isn't built yet.
pub fn action_hashes() -> Vec<u32> {
    let mut out = Vec::new();
    let c = player_controls();
    if c == 0 {
        return out;
    }
    let map = c + cm::OF_CONTROLS;
    // SAFETY: the control object's map (static or the player's component, checked plausible);
    // the group count and pointer are checked before the groups are read.
    unsafe {
        let groups = rd::<u32>(map + cm::GROUPS) as usize;
        let ptr = rd::<usize>(map + cm::GROUP_PTR);
        if groups == 0 || groups > 4096 || !plausible(ptr) {
            return out;
        }
        for gi in 0..groups {
            let grp = ptr + gi * cm::GROUP_STRIDE;
            for s in 0..cm::SLOTS {
                if rd::<u8>(grp + s) & 0x80 != 0 {
                    continue;
                }
                out.push(rd::<u32>(grp + cm::SLOT_START + s * cm::SLOT_LEN + cm::SLOT_HASH));
            }
        }
    }
    out
}
