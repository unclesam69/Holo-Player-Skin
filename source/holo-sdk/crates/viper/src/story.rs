//! Story state: Jason & Lucia's relationship level and each protagonist's criminal profile
//! (temperament), driven through the game's own script commands.
//!
//! ```ignore
//! use viper::story::{CriminalStatus, RelationshipLevel};
//!
//! g.set_relationship_level(RelationshipLevel::HotTogether)?;
//! g.set_criminal_status(CriminalStatus::Professional)?;
//! ```

use viper_rt::command::Args;

use crate::{Error, Game, Result};

/// Native command hashes for relationship and criminal profile (temperament).
mod native {
    /// `() -> i32`: current relationship tier (`0`..=`3`).
    pub const GET_RELATIONSHIP_TIER: u64 = 0x079C_C8AC_D422_F8FD;
    /// `(i32 tier) -> ()`: sets relationship tier (`0`..=`3`) unless locked or broken.
    pub const SET_RELATIONSHIP_TIER: u64 = 0x3F29_BC09_7139_E9E0;
    /// `() -> bool`: whether the relationship is broken (`+0x190`).
    pub const IS_RELATIONSHIP_BROKEN: u64 = 0xD91F_18C8_268D_CF73;
    /// `() -> bool`: whether the relationship is locked (`+0x191`).
    pub const IS_RELATIONSHIP_LOCKED: u64 = 0x7FDE_211B_F54D_8DD8;

    /// `(u32 char_hash) -> u32`: temperament tier (`2`=Psycho, `4`=Violent, `5`=Hardened,
    /// `7`=Professional; `6` if `char_hash` is not in the table).
    pub const GET_TEMPERAMENT_TIER: u64 = 0x6FD0_83FF_CF8D_1155;
    /// `(u32 char_hash) -> f32`: raw temperament score (`+0x144`).
    pub const GET_TEMPERAMENT_SCORE: u64 = 0xDBC5_FD94_E329_B1B7;
    /// `(u32 char_hash, f32 score) -> ()`: writes raw temperament score (`+0x144`).
    pub const SET_TEMPERAMENT_SCORE: u64 = 0x4FA3_A918_D3A6_2600;
    /// `(u32 char_hash, i32 state) -> ()`: writes irredeemable/crack state (`+0x148`).
    pub const SET_IRREDEEMABLE_STATE: u64 = 0xB99B_A0E3_611E_FFBB;
}

/// Protagonist key hashes (`joaat("player_jason")`, `joaat("player_lucia")`, plus short-name
/// fallbacks in case a table entry uses `joaat("jason")` / `joaat("lucia")`).
const PROTAGONIST_CANDIDATES: [[u32; 2]; 2] = [
    [0x072B_3FF4, 0x257E_5BAC], // Jason: player_jason, jason
    [0xD058_819F, 0x2FE5_AF54], // Lucia: player_lucia, lucia
];

/// Sentinel returned by `GET_TEMPERAMENT_TIER` when a character hash is absent from the map.
const TIER_NOT_FOUND: u32 = 6;

/// Jason & Lucia's relationship level (1/4 to 4/4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RelationshipLevel {
    /// 1/4 — Running on Empty.
    RunningOnEmpty = 1,
    /// 2/4 — Not So Hot / Partners in Crime.
    NotSoHot = 2,
    /// 3/4 — Crazy in Love.
    CrazyInLove = 3,
    /// 4/4 — Hot Together.
    HotTogether = 4,
}

impl RelationshipLevel {
    /// All four levels in ascending order (1/4 to 4/4).
    pub const ALL: [Self; 4] = [
        Self::RunningOnEmpty,
        Self::NotSoHot,
        Self::CrazyInLove,
        Self::HotTogether,
    ];

    /// Converts a 1-based level (`1`..=`4`) into a [`RelationshipLevel`].
    pub const fn from_level(level: u32) -> Option<Self> {
        match level {
            1 => Some(Self::RunningOnEmpty),
            2 => Some(Self::NotSoHot),
            3 => Some(Self::CrazyInLove),
            4 => Some(Self::HotTogether),
            _ => None,
        }
    }

    /// Converts the engine's 0-based tier (`0`..=`3`) into a [`RelationshipLevel`].
    const fn from_engine(tier: i32) -> Option<Self> {
        match tier {
            0 => Some(Self::RunningOnEmpty),
            1 => Some(Self::NotSoHot),
            2 => Some(Self::CrazyInLove),
            3 => Some(Self::HotTogether),
            _ => None,
        }
    }

    /// The engine's 0-based tier (`0`..=`3`).
    const fn to_engine(self) -> i32 {
        (self as i32) - 1
    }

    /// 1-based level number (`1`..=`4`).
    pub const fn level(self) -> u32 {
        self as u32
    }

    /// Display label matching the game's UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::RunningOnEmpty => "1/4 - Running on Empty",
            Self::NotSoHot => "2/4 - Not So Hot",
            Self::CrazyInLove => "3/4 - Crazy in Love",
            Self::HotTogether => "4/4 - Hot Together",
        }
    }
}

/// A protagonist's Criminal Profile (temperament) level (1/4 to 4/4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CriminalStatus {
    /// 1/4 — Psycho.
    Psycho = 1,
    /// 2/4 — Violent.
    Violent = 2,
    /// 3/4 — Hardened.
    Hardened = 3,
    /// 4/4 — Professional.
    Professional = 4,
}

impl CriminalStatus {
    /// All four tiers in ascending order (1/4 Psycho to 4/4 Professional).
    pub const ALL: [Self; 4] = [
        Self::Psycho,
        Self::Violent,
        Self::Hardened,
        Self::Professional,
    ];

    /// Converts a 1-based level (`1`..=`4`) into a [`CriminalStatus`].
    pub const fn from_level(level: u32) -> Option<Self> {
        match level {
            1 => Some(Self::Psycho),
            2 => Some(Self::Violent),
            3 => Some(Self::Hardened),
            4 => Some(Self::Professional),
            _ => None,
        }
    }

    /// Converts the engine's temperament tier enum (`2`, `4`, `5`, `7`) into a [`CriminalStatus`].
    const fn from_engine(tier: u32) -> Option<Self> {
        match tier {
            2 => Some(Self::Psycho),
            4 => Some(Self::Violent),
            5 => Some(Self::Hardened),
            7 => Some(Self::Professional),
            _ => None,
        }
    }

    /// The engine's temperament tier enum (`2`, `4`, `5`, `7`).
    const fn to_engine(self) -> u32 {
        match self {
            Self::Psycho => 2,
            Self::Violent => 4,
            Self::Hardened => 5,
            Self::Professional => 7,
        }
    }

    /// 1-based level number (`1`..=`4`).
    pub const fn level(self) -> u32 {
        self as u32
    }

    /// Display label matching the game's UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Psycho => "1/4 - Psycho",
            Self::Violent => "2/4 - Violent",
            Self::Hardened => "3/4 - Hardened",
            Self::Professional => "4/4 - Professional",
        }
    }
}

/// Calls a 1-arg `(u32) -> u32` temperament getter.
fn get_tier(g: &Game<'_>, char_hash: u32) -> Result<u32> {
    let mut a = Args::new();
    a.u32(char_hash);
    // SAFETY: `GET_TEMPERAMENT_TIER` takes `(u32 char_hash)` and returns `u32`.
    let r = unsafe { g.call_by_hash(native::GET_TEMPERAMENT_TIER, &a, 1) }
        .ok_or(Error::NotFound)?;
    Ok(r.u32())
}

/// Calls `(u32 char_hash) -> f32` temperament score getter.
fn get_score(g: &Game<'_>, char_hash: u32) -> Result<f32> {
    let mut a = Args::new();
    a.u32(char_hash);
    // SAFETY: `GET_TEMPERAMENT_SCORE` takes `(u32 char_hash)` and returns `f32`.
    let r = unsafe { g.call_by_hash(native::GET_TEMPERAMENT_SCORE, &a, 1) }
        .ok_or(Error::NotFound)?;
    Ok(r.f32())
}

/// Calls `(u32 char_hash, f32 score) -> ()` temperament score setter.
fn set_score(g: &Game<'_>, char_hash: u32, score: f32) -> Result<()> {
    let mut a = Args::new();
    a.u32(char_hash).f32(score);
    // SAFETY: `SET_TEMPERAMENT_SCORE` takes `(u32 char_hash, f32 score)` and writes `+0x144`.
    unsafe { g.call_by_hash(native::SET_TEMPERAMENT_SCORE, &a, 0) }
        .ok_or(Error::NotFound)?;
    Ok(())
}

/// Calls `(u32 char_hash, i32 state) -> ()` irredeemable state setter.
fn set_irredeemable(g: &Game<'_>, char_hash: u32, state: i32) -> Result<()> {
    let mut a = Args::new();
    a.u32(char_hash).i32(state);
    // SAFETY: `SET_IRREDEEMABLE_STATE` takes `(u32 char_hash, i32 state)` and writes `+0x148`.
    unsafe { g.call_by_hash(native::SET_IRREDEEMABLE_STATE, &a, 0) }
        .ok_or(Error::NotFound)?;
    Ok(())
}

/// Finds a score in `[-1000.0, 1000.0]` that maps cleanly into `target` using the game's own
/// monotonic tier classifier, without relying on hardcoded tuning thresholds.
fn apply_criminal_status_to(g: &Game<'_>, char_hash: u32, target: CriminalStatus) -> Result<bool> {
    let current = get_tier(g, char_hash)?;
    if current == TIER_NOT_FOUND {
        return Ok(false);
    }
    let want = target.to_engine();
    // Always clear irredeemable crack state so the chosen tier displays cleanly.
    set_irredeemable(g, char_hash, 0)?;
    if current == want {
        return Ok(true);
    }

    let original = get_score(g, char_hash)?;
    let chosen = match target {
        CriminalStatus::Psycho => {
            set_score(g, char_hash, -100.0)?;
            if get_tier(g, char_hash)? == want {
                Some(-100.0)
            } else {
                set_score(g, char_hash, -1000.0)?;
                (get_tier(g, char_hash)? == want).then_some(-1000.0)
            }
        }
        CriminalStatus::Professional => {
            set_score(g, char_hash, 100.0)?;
            if get_tier(g, char_hash)? == want {
                Some(100.0)
            } else {
                set_score(g, char_hash, 1000.0)?;
                (get_tier(g, char_hash)? == want).then_some(1000.0)
            }
        }
        CriminalStatus::Violent | CriminalStatus::Hardened => {
            // Binary-search lower bound (first score with tier >= want) and upper bound
            // (last score with tier <= want), then land at the midpoint of the band.
            let mut lo = -1000.0f32;
            let mut hi = 1000.0f32;
            for _ in 0..14 {
                let mid = 0.5 * (lo + hi);
                set_score(g, char_hash, mid)?;
                if get_tier(g, char_hash)? < want {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            let band_lo = hi;

            let mut lo = band_lo;
            let mut hi = 1000.0f32;
            for _ in 0..14 {
                let mid = 0.5 * (lo + hi);
                set_score(g, char_hash, mid)?;
                if get_tier(g, char_hash)? <= want {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            let band_hi = lo;
            let mid = 0.5 * (band_lo + band_hi);
            set_score(g, char_hash, mid)?;
            (get_tier(g, char_hash)? == want).then_some(mid)
        }
    };

    if chosen.is_none() {
        let _ = set_score(g, char_hash, original);
        return Err(Error::Refused("could not match criminal status tier"));
    }
    Ok(true)
}

impl Game<'_> {
    /// Jason & Lucia's current relationship level (1/4 to 4/4).
    pub fn relationship_level(&self) -> Result<RelationshipLevel> {
        // SAFETY: `GET_RELATIONSHIP_TIER` takes no arguments and returns `i32` (`0`..=`3`).
        let r = unsafe { self.call_by_hash(native::GET_RELATIONSHIP_TIER, &Args::new(), 1) }
            .ok_or(Error::NotFound)?;
        RelationshipLevel::from_engine(r.i32())
            .ok_or(Error::Refused("unexpected relationship tier"))
    }

    /// Whether the story has locked Jason & Lucia's relationship level.
    pub fn is_relationship_locked(&self) -> Result<bool> {
        // SAFETY: `IS_RELATIONSHIP_LOCKED` takes no arguments and returns `bool`.
        let r = unsafe { self.call_by_hash(native::IS_RELATIONSHIP_LOCKED, &Args::new(), 1) }
            .ok_or(Error::NotFound)?;
        Ok(r.bool())
    }

    /// Whether Jason & Lucia's relationship is currently in the broken state.
    pub fn is_relationship_broken(&self) -> Result<bool> {
        // SAFETY: `IS_RELATIONSHIP_BROKEN` takes no arguments and returns `bool`.
        let r = unsafe { self.call_by_hash(native::IS_RELATIONSHIP_BROKEN, &Args::new(), 1) }
            .ok_or(Error::NotFound)?;
        Ok(r.bool())
    }

    /// Sets Jason & Lucia's relationship level (1/4 to 4/4).
    pub fn set_relationship_level(&self, level: RelationshipLevel) -> Result<()> {
        let mut a = Args::new();
        a.i32(level.to_engine());
        // SAFETY: `SET_RELATIONSHIP_TIER` takes `(i32 tier)` (`0`..=`3`).
        unsafe { self.call_by_hash(native::SET_RELATIONSHIP_TIER, &a, 0) }
            .ok_or(Error::NotFound)?;
        if self.relationship_level()? != level {
            if self.is_relationship_locked().unwrap_or(false)
                || self.is_relationship_broken().unwrap_or(false)
            {
                return Err(Error::Refused("relationship is locked by the story"));
            }
        }
        Ok(())
    }

    /// Reads the current criminal profile (temperament) tier from the first available protagonist.
    pub fn criminal_status(&self) -> Result<CriminalStatus> {
        for candidates in PROTAGONIST_CANDIDATES {
            for hash in candidates {
                let tier = get_tier(self, hash)?;
                if tier != TIER_NOT_FOUND {
                    return CriminalStatus::from_engine(tier)
                        .ok_or(Error::Refused("unexpected criminal status tier"));
                }
            }
        }
        Err(Error::NotFound)
    }

    /// Sets Jason & Lucia's criminal profile (temperament) tier (1/4 Psycho to 4/4 Professional)
    /// and clears any irredeemable warning/crack state.
    pub fn set_criminal_status(&self, status: CriminalStatus) -> Result<()> {
        let mut updated = 0usize;
        for candidates in PROTAGONIST_CANDIDATES {
            for hash in candidates {
                if apply_criminal_status_to(self, hash, status)? {
                    updated += 1;
                    break;
                }
            }
        }
        if updated == 0 {
            return Err(Error::NotFound);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relationship_level_round_trip() {
        for (idx, level) in RelationshipLevel::ALL.iter().enumerate() {
            assert_eq!(level.level(), (idx + 1) as u32);
            assert_eq!(RelationshipLevel::from_level(level.level()), Some(*level));
            assert_eq!(RelationshipLevel::from_engine(level.to_engine()), Some(*level));
        }
        assert_eq!(RelationshipLevel::from_level(0), None);
        assert_eq!(RelationshipLevel::from_level(5), None);
        assert_eq!(RelationshipLevel::from_engine(-1), None);
        assert_eq!(RelationshipLevel::from_engine(4), None);
    }

    #[test]
    fn criminal_status_round_trip() {
        for (idx, status) in CriminalStatus::ALL.iter().enumerate() {
            assert_eq!(status.level(), (idx + 1) as u32);
            assert_eq!(CriminalStatus::from_level(status.level()), Some(*status));
            assert_eq!(CriminalStatus::from_engine(status.to_engine()), Some(*status));
        }
        assert_eq!(CriminalStatus::from_level(0), None);
        assert_eq!(CriminalStatus::from_level(5), None);
        assert_eq!(CriminalStatus::from_engine(TIER_NOT_FOUND), None);
    }
}
