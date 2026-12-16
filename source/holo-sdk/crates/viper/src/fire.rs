//! World and ped fires.
//!
//! The game keeps active fires in a fixed 32-slot pool. Starting a fire uses the game's own script
//! commands (no script context needed); querying and extinguishing read and expire slots in that
//! pool directly. Extinguishing sets a fire's duration to zero so the game's fire update
//! clears it through its normal exit path on the next frame.

use alloc::vec::Vec;

use viper_rt::engine::{fire as raw, Pool};
use viper_rt::math::Vec3;

use crate::{Entity, EntityKind, Error, Game, Ped, Result};

/// A snapshot of an active fire in the world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fire {
    slot: u8,
    position: Vec3,
    duration: f32,
    elapsed: f32,
    attached: bool,
}

impl Fire {
    /// World position of the fire.
    pub fn position(&self) -> Vec3 {
        self.position
    }

    /// Total duration of the fire in seconds.
    pub fn duration(&self) -> f32 {
        self.duration
    }

    /// Seconds the fire has been burning.
    pub fn elapsed(&self) -> f32 {
        self.elapsed
    }

    /// Remaining seconds before the fire goes out on its own (clamped to `>= 0.0`).
    pub fn remaining(&self) -> f32 {
        (self.duration - self.elapsed).max(0.0)
    }

    /// Whether the fire is attached to an entity rather than burning on the world.
    pub fn is_attached(&self) -> bool {
        self.attached
    }

    /// The slot index in the game's 32-slot fire pool.
    pub fn slot(&self) -> u8 {
        self.slot
    }
}

fn check_pos(p: Vec3) -> Result<()> {
    if !p.is_finite() {
        Err(Error::InvalidArgument("the position must be finite"))
    } else {
        Ok(())
    }
}

fn check_radius(radius: f32) -> Result<()> {
    if !radius.is_finite() || radius < 0.0 {
        Err(Error::InvalidArgument("the radius must be finite and >= 0"))
    } else {
        Ok(())
    }
}

impl Game<'_> {
    /// Starts a world fire at `at` with the game's default randomised size and duration.
    /// If all 32 fire slots are in use, the game silently drops the request.
    pub fn start_fire(&self, at: Vec3) -> Result<()> {
        check_pos(at)?;
        // SAFETY: inside the hook, in a verified game.
        unsafe { raw::start_world(at) };
        Ok(())
    }

    /// Every active fire in the world.
    pub fn fires(&self) -> Vec<Fire> {
        // SAFETY: inside the hook, in a verified game.
        unsafe { raw::active_slots() }
            .into_iter()
            .map(|s| Fire {
                slot: s.index,
                position: s.position,
                duration: s.duration,
                elapsed: s.elapsed,
                attached: s.attached,
            })
            .collect()
    }

    /// How many active fires are within `radius` metres of `center`.
    pub fn fire_count_in_range(&self, center: Vec3, radius: f32) -> Result<usize> {
        check_pos(center)?;
        check_radius(radius)?;
        // SAFETY: inside the hook, in a verified game.
        Ok(unsafe { raw::count_in_range(center, radius) })
    }

    /// Position of the closest active fire within `radius` metres of `center`, if any.
    pub fn closest_fire(&self, center: Vec3, radius: f32) -> Result<Option<Vec3>> {
        check_pos(center)?;
        check_radius(radius)?;
        // SAFETY: inside the hook, in a verified game.
        Ok(unsafe { raw::closest(center, radius) })
    }

    /// Extinguishes every active fire within `radius` metres of `center`. Returns how many fires
    /// were marked to go out on the next frame.
    pub fn extinguish_fires_in_range(&self, center: Vec3, radius: f32) -> Result<usize> {
        check_pos(center)?;
        check_radius(radius)?;
        // SAFETY: inside the hook, in a verified game.
        Ok(unsafe { raw::extinguish_in_range(center, radius) })
    }

    /// Extinguishes a single fire returned by [`Game::fires`]. Returns whether its slot was active.
    pub fn extinguish_fire(&self, fire: Fire) -> bool {
        // SAFETY: inside the hook, in a verified game.
        unsafe { raw::extinguish_slot(fire.slot as usize) }
    }

    /// Extinguishes every active fire in the world. Returns how many fires were marked.
    pub fn extinguish_all_fires(&self) -> usize {
        // SAFETY: inside the hook, in a verified game.
        unsafe { raw::extinguish_all() }
    }
}

impl Ped<'_> {
    /// Sets this ped on fire (forced, using the game's default tuning).
    pub fn start_fire(&self) -> Result<()> {
        let h = self.handle()?;
        // SAFETY: inside the hook, in a verified game; `h` is a live ped's handle.
        unsafe { raw::start_ped(h) };
        Ok(())
    }
}

impl Entity<'_> {
    /// Whether this entity currently has an active fire in the fire pool.
    pub fn is_on_fire(&self) -> Result<bool> {
        let ptr = self.live()?;
        if self.kind() != EntityKind::Ped {
            return Ok(false);
        }
        let Some(h) = Pool::Peds.raw_handle_of(ptr) else {
            return Err(Error::EntityGone);
        };
        // SAFETY: inside the hook, in a verified game.
        Ok(unsafe { raw::is_handle_on_fire(h) })
    }

    /// Extinguishes any active fire on this entity. Returns whether it was on fire.
    pub fn extinguish(&self) -> Result<bool> {
        let ptr = self.live()?;
        if self.kind() != EntityKind::Ped {
            return Ok(false);
        }
        let Some(h) = Pool::Peds.raw_handle_of(ptr) else {
            return Err(Error::EntityGone);
        };
        // SAFETY: inside the hook, in a verified game.
        Ok(unsafe { raw::extinguish_handle(h) } > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fire_remaining_clamps_at_zero() {
        let f = Fire {
            slot: 0,
            position: Vec3::ZERO,
            duration: 10.0,
            elapsed: 12.5,
            attached: false,
        };
        assert_eq!(f.remaining(), 0.0);
    }

    #[test]
    fn validation_rejects_bad_inputs() {
        assert!(check_pos(Vec3::new(f32::NAN, 0.0, 0.0)).is_err());
        assert!(check_pos(Vec3::new(0.0, f32::INFINITY, 0.0)).is_err());
        assert!(check_radius(-1.0).is_err());
        assert!(check_radius(f32::NAN).is_err());
        assert!(check_radius(0.0).is_ok());
    }
}
