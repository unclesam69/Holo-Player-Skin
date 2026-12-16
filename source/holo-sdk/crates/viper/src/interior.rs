//! Interiors and their entity sets.
//!
//! An interior (a shop, a flat, a hangar) is a handle the game gives out; it may or may not be
//! loaded. Entity sets are named groups of an interior's props (furniture, decorations) that can be
//! switched on and off; the game keeps the switch.
//!
//! ```ignore
//! if let Some(shop) = g.interior_by_name(SHOP) {
//!     let (at, _) = shop.location()?;
//!     shop.set_entity_set(DECOR, true);
//!     viper::log!("shop at {at:?}, loaded: {}", shop.is_ready());
//! }
//! ```

use viper_rt::command::{self as raw, Args};
use viper_rt::layout::game as cmd;
use viper_rt::math::Vec3;

use crate::{Error, Game, Result};

/// An interior. A plain handle: fine to keep across actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Interior(u32);

impl Interior {
    /// The game's handle for the interior.
    pub fn id(self) -> u32 {
        self.0
    }

    /// Where the interior is and its name hash (`Error::EntityGone` if the handle names none).
    pub fn location(self) -> Result<(Vec3, u64)> {
        let mut out = [0u64; 3];
        let p = out.as_mut_ptr();
        let mut a = Args::new();
        // SAFETY: inside `out`: a 16-byte vector and a u64.
        a.u32(self.0).ptr(p).ptr(unsafe { p.add(2) });
        // SAFETY: (i32, *mut Vec3, *mut u64).
        unsafe { raw::call(&cmd::GET_INTERIOR_LOCATION_AND_NAME, &a, 0) };
        if out[2] == 0 {
            return Err(Error::EntityGone);
        }
        let f = |v: u64| f32::from_bits(v as u32);
        Ok((Vec3::new(f(out[0]), f(out[0] >> 32), f(out[1])), out[2]))
    }

    /// Whether the interior is loaded.
    pub fn is_ready(self) -> bool {
        let mut a = Args::new();
        a.u32(self.0);
        // SAFETY: (i32) -> bool.
        unsafe { raw::call(&cmd::IS_INTERIOR_READY, &a, 1) }.bool()
    }

    fn set_call(self, c: &viper_rt::layout::Command, set: u32, slots: u32) -> raw::Results {
        let mut a = Args::new();
        a.u32(self.0).u32(set);
        // SAFETY: (i32 interior, u32 set).
        unsafe { raw::call(c, &a, slots) }
    }

    /// Switches an entity set (by name hash) on or off. Held by the game.
    pub fn set_entity_set(self, set: u32, on: bool) {
        let c = if on { &cmd::ACTIVATE_INTERIOR_ENTITY_SET } else { &cmd::DEACTIVATE_INTERIOR_ENTITY_SET };
        self.set_call(c, set, 0);
    }

    /// Whether an entity set is on.
    pub fn is_entity_set_on(self, set: u32) -> bool {
        self.set_call(&cmd::IS_INTERIOR_ENTITY_SET_ACTIVE, set, 1).bool()
    }
}

impl Game<'_> {
    /// The first interior with this name hash (as [`Interior::location`] gives it).
    pub fn interior_by_name(&self, name: u64) -> Option<Interior> {
        let mut a = Args::new();
        a.u64(name);
        // SAFETY: (u64) -> i32.
        let h = unsafe { raw::call(&cmd::GET_INTERIOR_FROM_NAME, &a, 1) }.u32();
        (h != 0).then_some(Interior(h))
    }
}
