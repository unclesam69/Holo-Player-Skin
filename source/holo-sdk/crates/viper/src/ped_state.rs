//! Health, death, damage and behaviour flags of any ped, through the game's own script commands.
//!
//! Everything here works on any live [`Ped`] (the player included) and is a one-shot call: the
//! game keeps the value until something in the game changes it again. Each method re-checks that
//! the ped still exists first.
//!
//! ```ignore
//! let me = g.player()?;
//! me.set_max_health(400)?;
//! me.set_health(400)?;
//! me.set_proof(viper::DamageType::from_index(3), true)?; // immune to that kind of damage
//! ```

use viper_rt::command::{self as raw, Args, Handle};
use viper_rt::engine;
use viper_rt::layout::game::{self as g, damage};
use viper_rt::layout::Command;

use crate::{Error, Ped, Result};

/// Where a ped is between alive and dead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeathState {
    Alive,
    /// Down but not out: a heal gets the ped up again.
    Downed,
    Dying,
    Dead,
    /// A state VIper has no name for (the game's raw value).
    Other(u8),
}

impl DeathState {
    pub fn from_raw(v: u32) -> Self {
        match v {
            0 => Self::Alive,
            4 => Self::Downed,
            5 => Self::Dying,
            6 => Self::Dead,
            v => Self::Other(v as u8),
        }
    }

    /// Dying or dead: only [`Ped::resurrect`] brings the ped back.
    pub fn is_dead(self) -> bool {
        matches!(self, Self::Dying | Self::Dead)
    }
}

/// One of the game's kinds of damage (bullets, fire, explosions, ...), as the index the game uses.
/// A weapon's kind is part of its data; [`Ped::set_proof`] makes a ped immune to one kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DamageType(u8);

impl DamageType {
    /// How many kinds there are.
    pub const COUNT: usize = damage::TYPES;

    // The kinds the game's weapons use, read from their data in this build.
    /// Bleeding.
    pub const BLEEDING: Self = Self(0);
    /// Thrown objects (balls, discs) and health set as damage.
    pub const OBJECT: Self = Self(1);
    /// Melee weapons and fists.
    pub const MELEE: Self = Self(2);
    /// Guns.
    pub const BULLET: Self = Self(4);
    /// Grenades, launchers, explosions.
    pub const EXPLOSION: Self = Self(7);
    /// Fire, molotovs, flares.
    pub const FIRE: Self = Self(8);
    /// Falls (also the damage scripts deal without a weapon).
    pub const FALL: Self = Self(10);
    /// Drowning.
    pub const DROWNING: Self = Self(11);
    /// Electric fences and stun weapons.
    pub const ELECTRIC: Self = Self(12);
    /// Being run over or rammed by a vehicle.
    pub const VEHICLE: Self = Self(17);

    /// `None` past [`Self::COUNT`].
    pub const fn new(index: u8) -> Option<Self> {
        if (index as usize) < damage::TYPES {
            Some(Self(index))
        } else {
            None
        }
    }

    /// Panics past [`Self::COUNT`] (for constants).
    pub const fn from_index(index: u8) -> Self {
        match Self::new(index) {
            Some(t) => t,
            None => panic!("damage type out of range"),
        }
    }

    pub const fn index(self) -> u8 {
        self.0
    }

    /// Every kind.
    pub fn all() -> impl Iterator<Item = DamageType> {
        (0..damage::TYPES as u8).map(DamageType)
    }
}

/// Highest max health [`Ped::set_max_health`] takes.
pub const MAX_HEALTH_LIMIT: i32 = 100_000;
/// Highest config flag index.
pub const CONFIG_FLAG_MAX: u32 = 0x45B;
/// Highest combat attribute index.
pub const COMBAT_ATTRIBUTE_MAX: u32 = 0xA2;

fn call(c: &Command, a: &Args, slots: u32) -> raw::Results {
    // SAFETY: every caller passes exactly the arguments the table entry documents.
    unsafe { raw::call(c, a, slots) }
}

impl Ped<'_> {
    fn h(&self) -> Result<Handle> {
        self.handle()
    }

    /// Current health as the game's script commands count it, rounded down (1 while it is between
    /// 0 and 1). [`Entity::health`](crate::Entity::health) (through `ped.entity()`) gives the exact
    /// health and maximum of any entity.
    pub fn health(&self) -> Result<i32> {
        let mut a = Args::new();
        a.handle(self.h()?);
        Ok(call(&g::GET_ENTITY_HEALTH, &a, 1).i32())
    }

    /// Max health.
    pub fn max_health(&self) -> Result<i32> {
        let mut a = Args::new();
        a.handle(self.h()?);
        Ok(call(&g::GET_PED_MAX_HEALTH, &a, 1).i32())
    }

    /// Sets health directly (no damage, no reaction). Above max health raises max health for most
    /// peds; the player is capped at max. 0 does not kill: use [`Ped::kill`].
    pub fn set_health(&self, health: i32) -> Result<()> {
        if health < 0 {
            return Err(Error::InvalidArgument("health can't be negative"));
        }
        let mut a = Args::new();
        a.handle(self.h()?).i32(health).handle(Handle::NONE).bool(false).bool(false);
        call(&g::SET_ENTITY_HEALTH, &a, 0);
        Ok(())
    }

    /// Sets max health and returns the max health the ped ends up with (lower than `max` if the
    /// game caps it: the player's max is capped, at 200 in a fresh game). Current health is kept,
    /// lowered if it was above the new max.
    ///
    /// The game derives max health from a base value with the ped's own multipliers and caps
    /// applied; this sets the base that gives `max`.
    pub fn set_max_health(&self, max: i32) -> Result<i32> {
        if !(1..=MAX_HEALTH_LIMIT).contains(&max) {
            return Err(Error::InvalidArgument("max health is 1 to 100000"));
        }
        let ped = self.live()?;
        let health = self.health()?;
        let target = max as f32;
        // SAFETY: `live` checked the ped; every base passed is finite and positive.
        unsafe {
            // base / max is the ped's own multiplier (while no cap applies).
            let ratio = engine::health_values(ped)
                .filter(|v| v.max > 0.0 && v.base_max > 0.0)
                .map_or(1.0, |v| v.base_max / v.max);
            let base = target * ratio;
            if base.is_finite() && base > 0.0 {
                engine::set_base_max_health(ped, base);
            }
            // Corrections: a cap applying to the old max makes the first guess too high, and the
            // game's float layers round. A max more than 1 below the target is the game's cap,
            // which is left as it is.
            for _ in 0..8 {
                let Some(v) = engine::health_values(ped) else { break };
                let off = v.max - target;
                if v.max <= 0.0 || v.base_max <= 0.0 || off.abs() < 0.001 || off <= -1.0 {
                    break;
                }
                engine::set_base_max_health(ped, v.base_max * target / v.max);
            }
        }
        let got = self.max_health()?;
        if self.health()? != health.min(got) {
            self.set_health(health.min(got))?;
        }
        Ok(got)
    }

    /// Whether the ped is alive, downed, dying or dead.
    pub fn death_state(&self) -> Result<DeathState> {
        let mut a = Args::new();
        a.handle(self.h()?);
        Ok(DeathState::from_raw(call(&g::GET_PED_DEATH_STATE, &a, 1).u32()))
    }

    /// Deals `amount` damage the way the game does (hit reaction, downed, death). Proofs and
    /// damage multipliers apply.
    pub fn damage(&self, amount: i32) -> Result<()> {
        if amount <= 0 {
            return Err(Error::InvalidArgument("damage must be positive"));
        }
        let mut a = Args::new();
        a.handle(self.h()?).i32(amount).i32(-1).handle(Handle::NONE).bool(false).u32(0);
        call(&g::APPLY_DAMAGE_TO_PED, &a, 0);
        Ok(())
    }

    /// Kills the ped through the damage path (so it reacts and falls like any death). A ped with
    /// proofs against that damage survives: [`Error::Refused`].
    pub fn kill(&self) -> Result<()> {
        let mut a = Args::new();
        a.handle(self.h()?).i32(0).handle(Handle::NONE).bool(false).bool(true);
        call(&g::SET_ENTITY_HEALTH, &a, 0);
        if self.death_state()? == DeathState::Alive && self.health()? > 0 {
            return Err(Error::Refused("the ped is protected against damage"));
        }
        Ok(())
    }

    /// Brings a dying or dead ped back where it is, at full health. [`Error::Refused`] if it
    /// isn't dying or dead (a downed ped gets up with a heal instead).
    pub fn resurrect(&self) -> Result<()> {
        if !self.death_state()?.is_dead() {
            return Err(Error::Refused("the ped isn't dead"));
        }
        let mut a = Args::new();
        a.handle(self.h()?);
        call(&g::RESURRECT_PED, &a, 0);
        Ok(())
    }

    /// One of the ped's config flags (0 to [`CONFIG_FLAG_MAX`]): switches the game keeps per ped
    /// (e.g. 540, stamina never drains). Their meanings are mostly unnamed in this build.
    pub fn config_flag(&self, flag: u32) -> Result<bool> {
        if flag > CONFIG_FLAG_MAX {
            return Err(Error::InvalidArgument("config flag out of range"));
        }
        let mut a = Args::new();
        a.handle(self.h()?).u32(flag);
        Ok(call(&g::GET_PED_CONFIG_FLAG, &a, 1).bool())
    }

    /// Sets a config flag. Returns whether it now has that value: the game refuses some flags for
    /// some peds.
    pub fn set_config_flag(&self, flag: u32, on: bool) -> Result<bool> {
        if flag > CONFIG_FLAG_MAX {
            return Err(Error::InvalidArgument("config flag out of range"));
        }
        let mut a = Args::new();
        a.handle(self.h()?).u32(flag).bool(on);
        call(&g::SET_PED_CONFIG_FLAG, &a, 0);
        Ok(self.config_flag(flag)? == on)
    }

    /// Sets one of the ped's combat attributes (0 to [`COMBAT_ATTRIBUTE_MAX`]), how it fights.
    pub fn set_combat_attribute(&self, attribute: u32, on: bool) -> Result<()> {
        if attribute > COMBAT_ATTRIBUTE_MAX {
            return Err(Error::InvalidArgument("combat attribute out of range"));
        }
        let mut a = Args::new();
        a.handle(self.h()?).u32(attribute).bool(on);
        call(&g::SET_PED_COMBAT_ATTRIBUTES, &a, 0);
        Ok(())
    }

    /// Whether a combat attribute is set.
    pub fn combat_attribute(&self, attribute: u32) -> Result<bool> {
        if attribute > COMBAT_ATTRIBUTE_MAX {
            return Err(Error::InvalidArgument("combat attribute out of range"));
        }
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        Ok(unsafe { engine::combat_attributes(ped) }.is_some_and(|w| w[(attribute >> 5) as usize] & (1 << (attribute & 31)) != 0))
    }

    /// Shooting accuracy in percent (0 to 100).
    pub fn set_accuracy(&self, percent: u32) -> Result<()> {
        if percent > 100 {
            return Err(Error::InvalidArgument("accuracy is 0 to 100"));
        }
        let mut a = Args::new();
        a.handle(self.h()?).u32(percent);
        call(&g::SET_PED_ACCURACY, &a, 0);
        Ok(())
    }

    /// Lets the ped ragdoll (go limp from hits, falls and impacts) or stops it from ragdolling.
    pub fn set_can_ragdoll(&self, can: bool) -> Result<()> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        unsafe { engine::set_ragdoll_blocked(ped, !can) };
        Ok(())
    }

    /// Whether the ped can ragdoll (`true` for a ped the game gave no ragdoll state yet).
    pub fn can_ragdoll(&self) -> Result<bool> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        Ok(!unsafe { engine::ragdoll_blocked(ped) }.unwrap_or(false))
    }

    /// How much of one kind of damage the ped takes (1.0 normal, 0.0 immune).
    pub fn damage_multiplier(&self, kind: DamageType) -> Result<f32> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        Ok(unsafe { engine::damage_multipliers(ped) }.map_or(1.0, |m| m[kind.0 as usize]))
    }

    /// Sets how much of one kind of damage the ped takes (0.0 immune, 1.0 normal, more is more).
    /// The game keeps it until the ped is replaced (a new player ped after a death or a character
    /// change starts at 1.0).
    pub fn set_damage_multiplier(&self, kind: DamageType, multiplier: f32) -> Result<()> {
        if !multiplier.is_finite() || multiplier < 0.0 {
            return Err(Error::InvalidArgument("multiplier must be finite and not negative"));
        }
        let mut a = Args::new();
        a.handle(self.h()?).u32(kind.0 as u32).f32(multiplier);
        call(&g::SET_PED_DAMAGE_TYPE_MULTIPLIER, &a, 0);
        Ok(())
    }

    /// Makes the ped immune to one kind of damage (`true`) or take it normally again.
    pub fn set_proof(&self, kind: DamageType, on: bool) -> Result<()> {
        self.set_damage_multiplier(kind, if on { 0.0 } else { 1.0 })
    }

    /// Whether the ped is immune to one kind of damage.
    pub fn is_proof(&self, kind: DamageType) -> Result<bool> {
        Ok(self.damage_multiplier(kind)?.abs() < 1e-6)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn death_states() {
        assert_eq!(DeathState::from_raw(0), DeathState::Alive);
        assert_eq!(DeathState::from_raw(4), DeathState::Downed);
        assert!(DeathState::from_raw(5).is_dead() && DeathState::from_raw(6).is_dead());
        assert!(!DeathState::Downed.is_dead());
        assert_eq!(DeathState::from_raw(3), DeathState::Other(3));
    }

    #[test]
    fn damage_types() {
        assert_eq!(DamageType::new(18).map(DamageType::index), Some(18));
        assert_eq!(DamageType::new(19), None);
        assert_eq!(DamageType::all().count(), DamageType::COUNT);
        for k in [DamageType::MELEE, DamageType::BULLET, DamageType::EXPLOSION, DamageType::FIRE, DamageType::FALL, DamageType::VEHICLE] {
            assert!((k.index() as usize) < DamageType::COUNT);
        }
    }
}
