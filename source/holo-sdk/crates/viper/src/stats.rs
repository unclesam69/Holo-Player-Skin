//! The game's stats (the numbers its progress, records and save screen show), saving, and ped
//! config flags, through the game's own commands.
//!
//! A stat is named by up to three name hashes: a base name, an item and a scope (e.g. the story
//! scope); [`Stat::named`] hashes text, [`Stat::new`] takes hashes.
//!
//! ```ignore
//! use viper::stats::Stat;
//! let completion = Stat::new(0xD352_6971, 0xAE6E_9C22, 0x5B5E_EFFE).float(g);
//! ```
//!
//! Stats are read-only here: the game ties some of them to platform achievements, and its script
//! write path doesn't apply writes made outside a script.

use viper_rt::command::{self as raw, Args};
use viper_rt::hash::joaat;
use viper_rt::layout::game as cmd;
use viper_rt::layout::Command;

use crate::{Error, Game, Result};

/// A stat, by its name hashes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(C)]
pub struct Stat {
    pub base: u32,
    pub item: u32,
    pub scope: u32,
}

impl Stat {
    /// The stat with these name hashes (0 where it has none).
    pub const fn new(base: u32, item: u32, scope: u32) -> Self {
        Stat { base, item, scope }
    }

    /// The stat with these names (`""` where it has none).
    pub fn named(base: &str, item: &str, scope: &str) -> Self {
        let h = |s: &str| if s.is_empty() { 0 } else { joaat(s) };
        Stat { base: h(base), item: h(item), scope: h(scope) }
    }

    /// Calls a `(StatId*, ..)` command; `out` is the getter's result slot, if any.
    fn call(&self, c: &Command, extra: impl FnOnce(&mut Args)) -> bool {
        // The commands read 12 bytes (base, item, scope) through the pointer; the game's own ids
        // carry a fourth word, -1.
        let id: [u32; 4] = [self.base, self.item, self.scope, u32::MAX];
        let mut a = Args::new();
        a.ptr(id.as_ptr());
        extra(&mut a);
        // SAFETY: (ptr StatId, ...) as the table entry documents; `id` and any out value live
        // until the call returns.
        unsafe { raw::call(c, &a, 1) }.bool()
    }

    /// Whether the game has this stat.
    pub fn exists(&self, _: &Game<'_>) -> bool {
        self.call(&cmd::STAT_IS_VALID, |_| {})
    }

    /// The stat as a whole number (`None` if there is no such stat).
    pub fn int(&self, _: &Game<'_>) -> Option<i32> {
        let mut v = 0i32;
        let p = &mut v as *mut i32;
        self.call(&cmd::STAT_GET_INT, |a| {
            a.ptr(p);
        })
        .then_some(v)
    }

    /// The stat as a decimal number.
    pub fn float(&self, _: &Game<'_>) -> Option<f32> {
        let mut v = 0f32;
        let p = &mut v as *mut f32;
        self.call(&cmd::STAT_GET_FLOAT, |a| {
            a.ptr(p);
        })
        .then_some(v)
    }

    /// The stat as a yes/no.
    pub fn bool(&self, _: &Game<'_>) -> Option<bool> {
        let mut v = 0u8;
        let p = &mut v as *mut u8;
        self.call(&cmd::STAT_GET_BOOL, |a| {
            a.ptr(p);
        })
        .then_some(v != 0)
    }
}

/// Asks the game to autosave now, as it does at its own checkpoints. Refused while a save is
/// running or saving is off (e.g. during a mission that disables it).
pub fn autosave(_: &Game<'_>) -> Result<()> {
    // SAFETY: () -> bool.
    if unsafe { raw::call(&cmd::DO_AUTOSAVE, &Args::new(), 1) }.bool() {
        Ok(())
    } else {
        Err(Error::Refused("the game can't save right now"))
    }
}

/// Whether an autosave is running.
pub fn is_saving(_: &Game<'_>) -> bool {
    // SAFETY: () -> bool.
    unsafe { raw::call(&cmd::IS_AUTOSAVE_IN_PROGRESS, &Args::new(), 1) }.bool()
}

/// The highest ped config flag number (see `Ped::config_flag` and `Ped::set_config_flag`).
pub const MAX_CONFIG_FLAG: u32 = 1115;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_ids_are_twelve_bytes_of_hashes() {
        assert_eq!(core::mem::size_of::<Stat>(), 12);
        assert_eq!(Stat::named("", "", ""), Stat::new(0, 0, 0));
        assert_eq!(Stat::named("OFF", "", "").base, 0x077E_9145);
    }
}
