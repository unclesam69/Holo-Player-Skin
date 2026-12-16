//! Model and weapon identifiers.

use core::fmt;

use viper_rt::hash::joaat;

/// A model, by the game's 64-bit archetype hash.
///
/// The game's name-to-hash function for models is not known, so models can't be named in source;
/// use the hash (from the config, or read from an entity with `.model()`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Model(u64);

impl Model {
    pub const fn from_hash(hash: u64) -> Self {
        Self(hash)
    }
    pub const fn hash(self) -> u64 {
        self.0
    }
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "model {:#018x}", self.0)
    }
}

/// Vehicle models known to exist in the supported build.
pub mod vehicle {
    use super::Model;

    /// The eight vehicle models the game's built-in vehicle cheats spawn. Their names are not known
    /// (the game has no strings for them); the hashes are what the game's cheat table holds.
    pub const CHEAT_TABLE: [Model; 8] = {
        let h = viper_rt::layout::game::CHEAT_VEHICLES;
        [
            Model::from_hash(h[0]),
            Model::from_hash(h[1]),
            Model::from_hash(h[2]),
            Model::from_hash(h[3]),
            Model::from_hash(h[4]),
            Model::from_hash(h[5]),
            Model::from_hash(h[6]),
            Model::from_hash(h[7]),
        ]
    };
}

/// A weapon, by its 32-bit item hash. [`Game::weapons`](crate::Game::weapons) lists the game's weapons
/// with their names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Weapon(u32);

impl Weapon {
    /// Hashes a weapon name (case-insensitive). `const`, so [`weapon!`](crate::weapon) does it at
    /// compile time.
    pub const fn from_name(name: &str) -> Self {
        Self(joaat(name))
    }
    pub const fn from_hash(hash: u32) -> Self {
        Self(hash)
    }
    pub const fn hash(self) -> u32 {
        self.0
    }
}

impl fmt::Display for Weapon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "weapon {:#010x}", self.0)
    }
}

/// A weapon by its internal item name, hashed at compile time. The names aren't known for this game
/// (those of earlier games don't exist in it), so prefer [`Game::weapons`](crate::Game::weapons).
#[macro_export]
macro_rules! weapon {
    ($name:literal) => {{
        const W: $crate::Weapon = $crate::Weapon::from_name($name);
        W
    }};
}

/// A vehicle model by its 64-bit hash: `vehicle!(0x0123_4567_89AB_CDEF)`.
///
/// Names aren't accepted because the game's model-name hash is not known.
#[macro_export]
macro_rules! vehicle {
    ($hash:literal) => {{
        const M: $crate::Model = $crate::Model::from_hash($hash);
        M
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weapon_names_hash_at_compile_time() {
        assert_eq!(crate::weapon!("WEAPON_PISTOL"), Weapon::from_hash(0x1B06_D571));
        assert_eq!(Weapon::from_name("weapon_pistol").hash(), 0x1B06_D571);
        assert_eq!(crate::vehicle!(0xABCD_u64).hash(), 0xABCD);
        assert_eq!(Model::from_hash(1).to_string(), "model 0x0000000000000001");
        assert_eq!(vehicle::CHEAT_TABLE[0].hash(), 0x1D27_91CE_E56C_976B);
        assert_eq!(vehicle::CHEAT_TABLE[7].hash(), 0x10D3_23D5_55AC_74DB);
    }
}
