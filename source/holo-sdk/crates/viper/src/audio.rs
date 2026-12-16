//! Sounds and the radio, through the game's own audio commands.
//!
//! Names (sounds, sound sets, stations) are the game's name hashes ([`crate::hash::joaat`]);
//! [`SoundName`] and [`RadioStation`] take either the text or the hash.
//!
//! ```ignore
//! // A menu sound (the game's HUD set and one of its sounds, by hash).
//! viper::audio::play_frontend(g, 0xC39B_8368u32, 0x2290_93E8u32)?;
//! // The radio.
//! for st in viper::audio::radio_stations(g) { viper::log!("{st:?}"); }
//! ```
//!
//! Sounds placed in the world or on an entity aren't supported yet: the game's script sound
//! commands only play sounds for a running script.

use alloc::vec::Vec;

use viper_rt::command::{self as raw, Args};
use viper_rt::hash::joaat;
use viper_rt::layout::game as cmd;

use crate::{Error, Game, Result};

/// A name the game hashes: give the text (`"HUD_Toast_Soundset"`) or the hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SoundName(pub u32);

impl From<&str> for SoundName {
    fn from(s: &str) -> Self {
        SoundName(joaat(s))
    }
}

impl From<u32> for SoundName {
    fn from(h: u32) -> Self {
        SoundName(h)
    }
}

// ---------------------------------------------------------------------------------------------
// Radio
// ---------------------------------------------------------------------------------------------

/// A radio station, by name hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RadioStation(pub u32);

impl RadioStation {
    /// The station with this name (e.g. the hash [`radio_stations`] lists).
    pub fn named(name: &str) -> Self {
        RadioStation(joaat(name))
    }

    /// Its name hash.
    pub fn hash(self) -> u32 {
        self.0
    }

    /// Hides the station from the radio wheel, or (`false`) puts it back. The list is re-sorted,
    /// so indexes into [`radio_stations`] change.
    pub fn set_locked(self, _: &Game<'_>, locked: bool) {
        let mut a = Args::new();
        a.u32(self.0);
        let c = if locked { &cmd::LOCK_RADIO_STATION } else { &cmd::UNLOCK_RADIO_STATION };
        // SAFETY: (u32 name hash).
        unsafe { raw::call(c, &a, 0) };
    }
}

/// The stations the player can tune to (unlocked ones), in the radio wheel's order.
pub fn radio_stations(_: &Game<'_>) -> Vec<RadioStation> {
    // SAFETY: () -> i32.
    let n = unsafe { raw::call(&cmd::UNLOCKED_RADIO_STATION_COUNT, &Args::new(), 1) }.i32();
    (0..n.clamp(0, 255))
        .map(|i| {
            let mut a = Args::new();
            a.i32(i);
            // SAFETY: (i32 index) -> u32 name hash.
            RadioStation(unsafe { raw::call(&cmd::RADIO_STATION_NAME, &a, 1) }.u32())
        })
        .collect()
}

/// The station the player listens to (`None` on foot or with the radio off).
pub fn player_radio_station(_: &Game<'_>) -> Option<RadioStation> {
    // SAFETY: () -> u32.
    let h = unsafe { raw::call(&cmd::PLAYER_RADIO_STATION_NAME, &Args::new(), 1) }.u32();
    (h != 0).then_some(RadioStation(h))
}

/// The index of the player's station in [`radio_stations`] (`None` for none).
pub fn player_radio_station_index(_: &Game<'_>) -> Option<u32> {
    // SAFETY: () -> i32.
    let i = unsafe { raw::call(&cmd::PLAYER_RADIO_STATION_INDEX, &Args::new(), 1) }.i32();
    (0..255).contains(&i).then_some(i as u32)
}

// ---------------------------------------------------------------------------------------------
// Sounds
// ---------------------------------------------------------------------------------------------

/// Whether the game has this sound in this sound set.
pub fn sound_exists(_: &Game<'_>, set: impl Into<SoundName>, sound: impl Into<SoundName>) -> bool {
    // SAFETY: inside the hook (we hold a `Game`); only looks the names up.
    unsafe { viper_rt::audio::sound_exists(set.into().0, sound.into().0) }
}

/// Plays a sound of a sound set the way the game's menus and HUD do: not in the world, the same
/// everywhere, fire and forget (nothing to stop or release). The same sound asked for twice in one
/// frame plays once.
pub fn play_frontend(g: &Game<'_>, set: impl Into<SoundName>, sound: impl Into<SoundName>) -> Result<()> {
    let (set, sound) = (set.into(), sound.into());
    if !sound_exists(g, set, sound) {
        return Err(Error::NotFound);
    }
    // SAFETY: inside the hook; the set and sound exist.
    unsafe { viper_rt::audio::play_frontend(set.0, sound.0) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_hash_like_the_game() {
        assert_eq!(SoundName::from("HUD_Toast_Soundset").0, 0xA738_9CF6);
        assert_eq!(SoundName::from("horse_breaking_start").0, 0x6A31_0DBF);
        assert_eq!(RadioStation::named("OFF").0, 0x077E_9145);
    }
}
