//! Weapons on any ped, through the game's own script commands: what it holds, drawing and putting
//! weapons away, removing them, ammo and clips.
//!
//! Weapons are inventory items. Commands that act on one weapon find the ped's item for it first,
//! so they return [`Error::NotFound`] when the ped doesn't have that weapon.
//!
//! ```ignore
//! let me = g.player()?;
//! if let Some(w) = me.weapon_in_hand()? {
//!     me.set_ammo(w, me.max_ammo(w)?)?;
//!     me.fill_clip(w)?;
//! }
//! ```

use viper_rt::command::{self as raw, Args};
use viper_rt::engine;
use viper_rt::layout::game::{self as cmd, inventory as inv};

use crate::{Error, Ped, Result, Weapon};

/// `joaat("WEAPON_UNARMED")`: what a ped with empty hands holds.
pub const UNARMED: Weapon = Weapon::from_hash(0xA271_9263);

/// The ped's built-in unarmed item (empty hands), which every player ped carries.
pub const HANDS: Weapon = Weapon::from_hash(0x5595_784F);

/// The inventory reason VIper removes weapons with.
const REMOVE_REASON: u32 = cmd::AMMO_SET_REASONS[0];

/// The ped's inventory item for `w`.
fn item(ped: usize, w: Weapon) -> Result<usize> {
    // SAFETY: `ped` is a live ped (callers got it from `live`); the inventory walk validates its
    // pointers.
    unsafe {
        let inventory = engine::inventory(ped);
        if inventory == 0 {
            return Err(Error::NoInventory);
        }
        match engine::find_item(inventory, w.hash()) {
            0 => Err(Error::NotFound),
            item => Ok(item),
        }
    }
}

/// The 16-byte inventory key of the ped's item for `w`, in the four-`u32` form commands take.
fn item_ref(ped: usize, w: Weapon) -> Result<[u32; 4]> {
    let item = item(ped, w)?;
    // SAFETY: an item the inventory walk returned.
    unsafe {
        let k0 = engine::rd::<u64>(item + inv::ITEM_KEY);
        let k1 = engine::rd::<u64>(item + inv::ITEM_KEY + 8);
        Ok([(k0 >> 32) as u32, k0 as u32, (k1 >> 32) as u32, k1 as u32])
    }
}

impl Ped<'_> {
    /// The weapon in the ped's right hand (`None` for empty hands).
    pub fn weapon_in_hand(&self) -> Result<Option<Weapon>> {
        let h = self.handle()?;
        let mut out = 0u32;
        let mut a = Args::new();
        a.handle(h).ptr(&mut out).i32(0).bool(false);
        // SAFETY: (Handle, u32*, i32 slot, bool) -> bool; `out` outlives the call.
        let ok = unsafe { raw::call(&cmd::GET_CURRENT_PED_WEAPON, &a, 1) }.bool();
        // Empty hands report the ped's built-in unarmed item, which doesn't count as armed.
        Ok((ok && out != 0 && out != UNARMED.hash() && out != HANDS.hash() && self.is_armed()?).then(|| Weapon::from_hash(out)))
    }

    /// Whether the ped holds a weapon (anything but empty hands).
    pub fn is_armed(&self) -> Result<bool> {
        let mut a = Args::new();
        a.handle(self.handle()?).u32(7);
        // SAFETY: (Handle, i32 kinds) -> bool; 7 = every kind.
        Ok(unsafe { raw::call(&cmd::IS_PED_ARMED, &a, 1) }.bool())
    }

    /// Whether the ped has `weapon` in its inventory.
    pub fn has_weapon(&self, weapon: Weapon) -> Result<bool> {
        match item(self.live()?, weapon) {
            Ok(_) => Ok(true),
            Err(Error::NotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Draws a weapon the ped has into its right hand (it appears there a moment later).
    pub fn select_weapon(&self, weapon: Weapon) -> Result<()> {
        let ped = self.live()?;
        let item = item(ped, weapon)?;
        // SAFETY: `live` checked the ped and `item` is one of its inventory items.
        unsafe {
            if engine::weapons_enabled(ped) == Some(false) {
                engine::enable_weapons(ped);
            }
            engine::draw_item(ped, item);
        }
        Ok(())
    }

    /// Puts the held weapon away (empty hands); it stays in the inventory. Draws the ped's unarmed
    /// item, so [`Error::NotFound`] for a ped without one.
    pub fn holster_weapon(&self) -> Result<()> {
        self.select_weapon(HANDS)
    }

    /// The ped drops the weapon in its hands: it leaves the inventory.
    pub fn drop_weapon(&self) -> Result<()> {
        let mut a = Args::new();
        a.handle(self.handle()?).bool(false).bool(false);
        // SAFETY: (Handle, bool, bool).
        unsafe { raw::call(&cmd::DROP_PED_WEAPON, &a, 0) };
        Ok(())
    }

    /// Takes `weapon` out of the ped's inventory (and hands). The game handles it as a request: it is
    /// gone a moment later. [`Error::NotFound`] if the ped doesn't have it.
    pub fn remove_weapon(&self, weapon: Weapon) -> Result<()> {
        let ped = self.live()?;
        item(ped, weapon)?;
        // SAFETY: `live` checked the ped and `item` found its inventory. A ped can carry the same
        // weapon more than once (giving a weapon it has adds another); every copy goes.
        unsafe {
            let inventory = engine::inventory(ped);
            for item in engine::find_items(inventory, weapon.hash()) {
                if !engine::remove_item(inventory, item, REMOVE_REASON) {
                    return Err(Error::Refused("the inventory did not take the removal"));
                }
            }
        }
        Ok(())
    }

    /// Takes every weapon out of the ped's inventory; returns how many removals were requested.
    pub fn remove_all_weapons(&self) -> Result<u32> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        let inventory = unsafe { engine::inventory(ped) };
        if inventory == 0 {
            return Err(Error::NoInventory);
        }
        let mut n = 0;
        for w in engine::weapon_items() {
            // SAFETY: a live inventory.
            if w.hash == HANDS.hash() {
                continue;
            }
            // SAFETY: a live inventory and its own items.
            let items = unsafe { engine::find_items(inventory, w.hash) };
            if !items.is_empty() {
                for item in items {
                    unsafe { engine::remove_item(inventory, item, REMOVE_REASON) };
                }
                n += 1;
            }
        }
        Ok(n)
    }

    /// Rounds the ped carries for `weapon`'s ammo type (clip included).
    pub fn ammo(&self, weapon: Weapon) -> Result<u32> {
        let key = item_ref(self.live()?, weapon)?;
        let mut a = Args::new();
        a.handle(self.handle()?).ptr(key.as_ptr());
        // SAFETY: (Handle, WeaponRef*) -> i32; `key` outlives the call.
        Ok(unsafe { raw::call(&cmd::GET_AMMO_IN_PED_WEAPON, &a, 1) }.i32().max(0) as u32)
    }

    /// The most rounds the ped can carry for `weapon`'s ammo type.
    pub fn max_ammo(&self, weapon: Weapon) -> Result<u32> {
        let mut out = 0i32;
        let mut a = Args::new();
        a.handle(self.handle()?).ptr(&mut out).u32(weapon.hash());
        // SAFETY: (Handle, i32*, u32) -> bool.
        if !unsafe { raw::call(&cmd::GET_MAX_AMMO, &a, 1) }.bool() {
            return Err(Error::UnknownWeapon);
        }
        Ok(out.max(0) as u32)
    }

    /// The hash of the ammo item `weapon` uses (`None` for weapons without ammo).
    pub fn ammo_type(&self, weapon: Weapon) -> Result<Option<u32>> {
        let key = item_ref(self.live()?, weapon)?;
        let mut a = Args::new();
        a.handle(self.handle()?).ptr(key.as_ptr());
        // SAFETY: (Handle, WeaponRef*) -> u32.
        let t = unsafe { raw::call(&cmd::GET_PED_AMMO_TYPE_FROM_WEAPON, &a, 1) }.u32();
        Ok((t != 0).then_some(t))
    }

    /// Sets the rounds the ped carries for `weapon`'s ammo type (capped by the game at
    /// [`Ped::max_ammo`]). The inventory applies it a moment later.
    pub fn set_ammo(&self, weapon: Weapon, rounds: u32) -> Result<()> {
        let have = self.ammo(weapon)?;
        let t = self.ammo_type(weapon)?.ok_or(Error::Refused("the weapon uses no ammo"))?;
        if rounds > have {
            let ped = self.live()?;
            // SAFETY: `live` checked the ped; `ammo` found its inventory.
            if !unsafe { engine::add_items(engine::inventory(ped), t, rounds - have, inv::REASON_PICKUP) } {
                return Err(Error::Refused("the inventory did not take the ammo"));
            }
            return Ok(());
        }
        let mut a = Args::new();
        a.handle(self.handle()?).u32(t).i32(rounds as i32).u32(cmd::AMMO_SET_REASONS[0]);
        // SAFETY: (Handle, u32 ammo type, i32, u32 reason).
        unsafe { raw::call(&cmd::SET_PED_AMMO_BY_TYPE, &a, 0) };
        Ok(())
    }

    /// Rounds in `weapon`'s clip.
    pub fn clip(&self, weapon: Weapon) -> Result<u32> {
        let key = item_ref(self.live()?, weapon)?;
        self.clip_of(key.as_ptr())
    }

    /// Rounds in the clip of the weapon in hand (0 for empty hands).
    pub fn clip_in_hand(&self) -> Result<u32> {
        self.clip_of(core::ptr::null())
    }

    fn clip_of(&self, key: *const u32) -> Result<u32> {
        let mut out = 0i32;
        let mut a = Args::new();
        a.handle(self.handle()?).ptr(&mut out).ptr(key);
        // SAFETY: (Handle, i32*, WeaponRef* or null) -> bool.
        let ok = unsafe { raw::call(&cmd::GET_AMMO_IN_CLIP, &a, 1) }.bool();
        Ok(if ok { out.max(0) as u32 } else { 0 })
    }

    /// Sets the rounds in `weapon`'s clip, capped by the game at the clip size and the rounds
    /// carried.
    pub fn set_clip(&self, weapon: Weapon, rounds: u32) -> Result<()> {
        let key = item_ref(self.live()?, weapon)?;
        let mut a = Args::new();
        a.handle(self.handle()?).ptr(key.as_ptr()).i32(rounds.min(i32::MAX as u32) as i32);
        // SAFETY: (Handle, WeaponRef*, i32) -> bool.
        unsafe { raw::call(&cmd::SET_AMMO_IN_CLIP, &a, 1) };
        Ok(())
    }

    /// Fills `weapon`'s clip from the rounds carried.
    pub fn fill_clip(&self, weapon: Weapon) -> Result<()> {
        let key = item_ref(self.live()?, weapon)?;
        let mut a = Args::new();
        a.handle(self.handle()?).ptr(key.as_ptr());
        // SAFETY: (Handle, WeaponRef*) -> bool.
        unsafe { raw::call(&cmd::FILL_CLIP, &a, 1) };
        Ok(())
    }

    /// Game clock timestamp (ms) of the last shot fired by this ped (`0` if never fired).
    /// Backed by `PedWeaponMgr_OnWeaponFired` (`0x141FDB910`), so it detects every shot even with
    /// infinite ammo or infinite clip enabled.
    pub fn last_fired_ms(&self) -> Result<u32> {
        let ptr = self.live()?;
        // SAFETY: `live` verified the ped pointer.
        Ok(unsafe { viper_rt::engine::ped_last_fired_ms(ptr) }.unwrap_or(0))
    }
}
