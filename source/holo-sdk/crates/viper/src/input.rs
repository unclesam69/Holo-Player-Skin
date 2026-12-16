//! Keys held for another mod's hotkey.
//!
//! When a mod's hotkey chord fires (say `Ctrl+F9`), VIper marks the chord's key and modifiers on
//! the mods' shared bus until each one is released. A mod that turns keys into game input (like
//! Keyboard & Mouse) can skip those keys meanwhile, so holding Ctrl for a hotkey doesn't also
//! dive:
//!
//! ```ignore
//! let mask = viper::input::chord_held_mask();
//! for (w, m) in my_keys.iter_mut().zip(mask) {
//!     *w &= !m; // drop keys a fired chord is holding
//! }
//! ```
//!
//! Modifiers are marked under the generic code and both sides (`VK_CONTROL`, `VK_LCONTROL`,
//! `VK_RCONTROL`). Only mods built on this SDK version or later mark their chords; older ones
//! leave nothing in the mask, and without a bus nothing is ever marked. The mask only covers what
//! is held after the chord fired: a modifier's own first press has already reached the game.

use viper_rt::{bus, sys};

/// Whether the Win32 virtual key `vk` is held as part of a hotkey chord that fired in any mod.
pub fn chord_held(vk: u8) -> bool {
    bus::chord_held(vk, sys::now_ms())
}

/// Every key held for a fired hotkey chord, as a 256-bit set of Win32 virtual keys: bit `vk & 63`
/// of word `vk >> 6`. Read it once per input sample rather than calling [`chord_held`] per key.
pub fn chord_held_mask() -> [u64; 4] {
    bus::chord_held_mask(sys::now_ms())
}
