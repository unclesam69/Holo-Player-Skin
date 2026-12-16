//! Frontend sounds, the way the game's HUD plays them.
//!
//! The scripts' sound commands hand sounds out as slots that only play while a running script's
//! audio update drives them, so they stay silent when called from VIper. The HUD instead plays
//! a sound of a sound set straight on the frontend audio entity, fire and forget: VIper does the
//! same ([`viper_layout::game::FRONTEND_SOUND_PLAY`]).

use viper_layout::game as g;

use crate::link::game_addr;

/// Whether the game has sound set `set` with a sound `sound` (name hashes). Only looks them up.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn sound_exists(set: u32, sound: u32) -> bool {
    // {meta*, name, index, generation, 0}: zeroed, index -1, as the game starts one.
    let mut s: [u32; 6] = [0, 0, 0, u32::MAX, 0, 0];
    let init: extern "C" fn(*mut u32, u32) -> bool = core::mem::transmute(game_addr(g::SOUNDSET_INIT.rva));
    if !init(s.as_mut_ptr(), set) {
        return false;
    }
    let meta = s[0] as usize | (s[1] as usize) << 32;
    if meta == 0 {
        return false;
    }
    let mut r: u64 = u64::MAX;
    let find: extern "C" fn(usize, u32, *mut u64, u32) = core::mem::transmute(game_addr(g::SOUNDSET_FIND.rva));
    find(meta, s[3], &mut r, sound);
    r != u64::MAX
}

/// Plays `sound` of `set` on the frontend audio entity, as the HUD does.
///
/// # Safety
/// Inside the hook, in a verified game; check [`sound_exists`] first.
pub unsafe fn play_frontend(set: u32, sound: u32) {
    let f: extern "C" fn(usize, u32, u32, bool, bool, u32) = core::mem::transmute(game_addr(g::FRONTEND_SOUND_PLAY.rva));
    f(game_addr(g::FRONTEND_AUDIO), sound, set, false, false, g::FRONTEND_SOUND_LAST_ARG);
}
