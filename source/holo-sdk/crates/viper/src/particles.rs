//! Particle effects: one-shot and looping effects at a world point or attached to an entity.
//!
//! Effects belong to particle assets (request more with [`Game::request_asset`] and
//! [`Asset::particle_asset`](crate::Asset::particle_asset)). [`Game::particle_effects`] lists
//! every effect in the lists currently loaded in memory.

use alloc::vec::Vec;

use viper_rt::engine;
use viper_rt::hash::joaat;
use viper_rt::math::Vec3;

use crate::{Entity, Error, Game, Result};

/// A particle effect, by its name hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ParticleEffect(u32);

impl ParticleEffect {
    pub const fn from_hash(hash: u32) -> Self {
        Self(hash)
    }
    /// By name (hashed like the game's names).
    pub const fn from_name(name: &str) -> Self {
        Self(joaat(name))
    }
    pub const fn hash(self) -> u32 {
        self.0
    }
}

/// A running looping particle effect.
///
/// Keep this handle across actions; check it with [`Game::is_looped_effect_active`] and stop it
/// with [`Game::stop_looped_effect`] or [`Game::remove_looped_effect`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LoopedEffect(u32);

impl LoopedEffect {
    pub const fn id(self) -> u32 {
        self.0
    }
    pub const fn from_id(id: u32) -> Option<Self> {
        if id == 0 {
            None
        } else {
            Some(Self(id))
        }
    }
}

/// How to play or start a particle effect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectOptions {
    /// Rotation in radians (x, y, z).
    pub rotation: Vec3,
    /// Size multiplier (the game caps it at 50).
    pub scale: f32,
    /// Tint (red, green, blue, alpha in 0..1); `None` for the effect's own colours.
    pub colour: Option<[f32; 4]>,
}

impl Default for EffectOptions {
    fn default() -> Self {
        Self {
            rotation: Vec3::new(0.0, 0.0, 0.0),
            scale: 1.0,
            colour: None,
        }
    }
}

fn validate_options(pos: Vec3, options: EffectOptions) -> Result<()> {
    if !pos.is_finite() || !options.rotation.is_finite() || !options.scale.is_finite() {
        return Err(Error::InvalidArgument("position, rotation and scale must be finite"));
    }
    if options.scale < 0.0 {
        return Err(Error::InvalidArgument("scale must be non-negative"));
    }
    if let Some(c) = options.colour {
        if !c.iter().all(|v| v.is_finite()) {
            return Err(Error::InvalidArgument("colour channels must be finite"));
        }
    }
    Ok(())
}

impl Game<'_> {
    /// Every particle effect in the effect lists loaded now (from the particle assets in memory;
    /// request more with [`Asset::particle_asset`](crate::Asset)).
    pub fn particle_effects(&self) -> Vec<ParticleEffect> {
        let mut v: Vec<ParticleEffect> = engine::particle_effects().into_iter().map(|(_, h)| ParticleEffect(h)).collect();
        v.sort_by_key(|e| e.0);
        v.dedup();
        v
    }

    /// Whether an effect is in a loaded effect list (so it can play now).
    pub fn is_particle_effect_loaded(&self, effect: ParticleEffect) -> bool {
        engine::particle_effects().iter().any(|&(_, h)| h == effect.0)
    }

    /// Plays an effect once at `at`. [`Error::NotFound`] if no loaded effect list has it.
    pub fn play_particle_effect(&self, effect: ParticleEffect, at: Vec3, options: EffectOptions) -> Result<()> {
        validate_options(at, options)?;
        if !self.is_particle_effect_loaded(effect) {
            return Err(Error::NotFound);
        }
        // SAFETY: no entity.
        unsafe { engine::trigger_particle_effect(effect.0, 0, -1, at, options.rotation, options.scale, options.colour) };
        Ok(())
    }

    /// Plays an effect once on an entity (a ped, vehicle or object), `offset` from its origin.
    pub fn play_particle_effect_on(&self, effect: ParticleEffect, entity: &Entity<'_>, offset: Vec3, options: EffectOptions) -> Result<()> {
        validate_options(offset, options)?;
        if !self.is_particle_effect_loaded(effect) {
            return Err(Error::NotFound);
        }
        let ptr = entity.live()?;
        // SAFETY: `entity.live()` verified the entity; `trigger_particle_effect` checks attachment readiness.
        if !unsafe { engine::trigger_particle_effect(effect.0, ptr, -1, offset, options.rotation, options.scale, options.colour) } {
            return Err(Error::Refused("entity is not ready for particle effects"));
        }
        Ok(())
    }

    /// Starts a looping particle effect at `at`. Stop it later with [`Game::stop_looped_effect`]
    /// or [`Game::remove_looped_effect`].
    pub fn start_looped_effect(&self, effect: ParticleEffect, at: Vec3, options: EffectOptions) -> Result<LoopedEffect> {
        validate_options(at, options)?;
        if !self.is_particle_effect_loaded(effect) {
            return Err(Error::NotFound);
        }
        // SAFETY: no entity.
        let id = unsafe { engine::start_looped_particle_effect(effect.0, 0, -1, at, options.rotation, options.scale) };
        let Some(handle) = LoopedEffect::from_id(id) else {
            return Err(Error::Refused("looped particle effect"));
        };
        if let Some([r, g, b, a]) = options.colour {
            engine::set_looped_particle_colour(id, [r, g, b]);
            engine::set_looped_particle_alpha(id, a);
        }
        Ok(handle)
    }

    /// Starts a looping particle effect attached to `entity`, `offset` from its origin.
    pub fn start_looped_effect_on(
        &self,
        effect: ParticleEffect,
        entity: &Entity<'_>,
        offset: Vec3,
        options: EffectOptions,
    ) -> Result<LoopedEffect> {
        validate_options(offset, options)?;
        if !self.is_particle_effect_loaded(effect) {
            return Err(Error::NotFound);
        }
        let ptr = entity.live()?;
        // SAFETY: `entity.live()` verified the entity; `start_looped_particle_effect` checks attachment readiness.
        let id = unsafe { engine::start_looped_particle_effect(effect.0, ptr, -1, offset, options.rotation, options.scale) };
        let Some(handle) = LoopedEffect::from_id(id) else {
            return Err(Error::Refused("looped particle effect"));
        };
        if let Some([r, g, b, a]) = options.colour {
            engine::set_looped_particle_colour(id, [r, g, b]);
            engine::set_looped_particle_alpha(id, a);
        }
        Ok(handle)
    }

    /// Whether a looping particle effect handle is still active.
    pub fn is_looped_effect_active(&self, handle: LoopedEffect) -> bool {
        engine::is_looped_particle_active(handle.0)
    }

    /// Sets the RGB colour (`0.0..=1.0`) of an active looping particle effect.
    pub fn set_looped_effect_colour(&self, handle: LoopedEffect, r: f32, g: f32, b: f32) -> Result<()> {
        if !r.is_finite() || !g.is_finite() || !b.is_finite() {
            return Err(Error::InvalidArgument("colour channels must be finite"));
        }
        if !self.is_looped_effect_active(handle) {
            return Err(Error::NotFound);
        }
        engine::set_looped_particle_colour(handle.0, [r, g, b]);
        Ok(())
    }

    /// Sets the alpha (`0.0..=1.0`) of an active looping particle effect.
    pub fn set_looped_effect_alpha(&self, handle: LoopedEffect, alpha: f32) -> Result<()> {
        if !alpha.is_finite() {
            return Err(Error::InvalidArgument("alpha must be finite"));
        }
        if !self.is_looped_effect_active(handle) {
            return Err(Error::NotFound);
        }
        engine::set_looped_particle_alpha(handle.0, alpha);
        Ok(())
    }

    /// Sets the size multiplier of an active looping particle effect (capped at 50 by the game).
    pub fn set_looped_effect_scale(&self, handle: LoopedEffect, scale: f32) -> Result<()> {
        if !scale.is_finite() || scale < 0.0 {
            return Err(Error::InvalidArgument("scale must be finite and non-negative"));
        }
        if !self.is_looped_effect_active(handle) {
            return Err(Error::NotFound);
        }
        engine::set_looped_particle_scale(handle.0, scale);
        Ok(())
    }

    /// Updates the position (or entity offset) and rotation (radians) of an active looping particle
    /// effect.
    pub fn set_looped_effect_offsets(&self, handle: LoopedEffect, offset: Vec3, rotation: Vec3) -> Result<()> {
        if !offset.is_finite() || !rotation.is_finite() {
            return Err(Error::InvalidArgument("offset and rotation must be finite"));
        }
        if !self.is_looped_effect_active(handle) {
            return Err(Error::NotFound);
        }
        engine::set_looped_particle_offsets(handle.0, offset, rotation);
        Ok(())
    }

    /// Sets an evolution parameter (by name) on an active looping particle effect.
    pub fn set_looped_effect_evolution(&self, handle: LoopedEffect, name: &str, value: f32) -> Result<()> {
        if !value.is_finite() {
            return Err(Error::InvalidArgument("evolution value must be finite"));
        }
        if !self.is_looped_effect_active(handle) {
            return Err(Error::NotFound);
        }
        engine::set_looped_particle_evolution(handle.0, joaat(name), value);
        Ok(())
    }

    /// Stops a looping particle effect gracefully (stops emitting; existing particles fade out).
    /// Returns `true` if the handle was active.
    pub fn stop_looped_effect(&self, handle: LoopedEffect) -> bool {
        engine::stop_looped_particle_effect(handle.0)
    }

    /// Immediately removes a looping particle effect. Returns `true` if the handle was active.
    pub fn remove_looped_effect(&self, handle: LoopedEffect) -> bool {
        engine::remove_looped_particle_effect(handle.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn particle_effect_name_and_hash() {
        let e = ParticleEffect::from_name("exp_grd_bzgas_smoke");
        assert_eq!(e.hash(), joaat("exp_grd_bzgas_smoke"));
        assert_eq!(ParticleEffect::from_hash(e.hash()), e);
    }

    #[test]
    fn looped_effect_zero_rejected() {
        assert_eq!(LoopedEffect::from_id(0), None);
        let h = LoopedEffect::from_id(42).unwrap();
        assert_eq!(h.id(), 42);
    }

    #[test]
    fn options_validation() {
        let ok = EffectOptions::default();
        assert!(validate_options(Vec3::new(1.0, 2.0, 3.0), ok).is_ok());

        assert!(validate_options(Vec3::new(f32::NAN, 0.0, 0.0), ok).is_err());
        assert!(validate_options(Vec3::ZERO, EffectOptions { rotation: Vec3::new(0.0, f32::INFINITY, 0.0), ..ok }).is_err());
        assert!(validate_options(Vec3::ZERO, EffectOptions { scale: -1.0, ..ok }).is_err());
        assert!(validate_options(Vec3::ZERO, EffectOptions { scale: f32::NAN, ..ok }).is_err());
        assert!(validate_options(Vec3::ZERO, EffectOptions { colour: Some([1.0, f32::NAN, 0.0, 1.0]), ..ok }).is_err());
        assert!(validate_options(Vec3::ZERO, EffectOptions { colour: Some([1.0, 0.5, 0.0, 0.8]), ..ok }).is_ok());
    }
}
