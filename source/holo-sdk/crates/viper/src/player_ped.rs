//! Changing the player's ped: control another ped, or play as any ped model.
//!
//! The game moves the player (camera, controls, wanted level) from one ped to another with its own
//! player-switch command. [`Game::set_player_model`] uses it with a new ped of the chosen model;
//! the player's own ped is kept aside, and [`Game::restore_player_model`] switches back to it.
//!
//! ```ignore
//! g.set_player_model(Model::from_hash(0x9546_0BFD_B390_7738))?; // waits for the model to load
//! // ...
//! g.restore_player_model()?;
//! ```

use viper_rt::command::{self as raw, Args};
use viper_rt::engine::{self, Pool};
use viper_rt::layout::game as g;
use viper_rt::math;

use crate::{Error, Game, Model, Ped, Result};

/// The local player's index for player commands.
const LOCAL_PLAYER: u8 = 0;
/// How far to the side the new ped appears before the two swap places.
const SIDE: f32 = 1.5;

/// Peds involved in a model change, as `(ptr, slot)`.
#[derive(Default)]
pub(crate) struct Swap {
    /// The player's own ped, kept while they play as another model.
    original: Option<(usize, u32)>,
    /// The ped VIper made for the current model.
    current: Option<(usize, u32)>,
}

fn live(p: Option<(usize, u32)>) -> Option<(usize, u32)> {
    p.filter(|&(ptr, slot)| Pool::Peds.slot_of(ptr) == Some(slot))
}

impl Game<'_> {
    /// Makes `ped` the player's ped: the camera, controls and wanted level move to it, and the old
    /// player ped stays where it is as an ordinary ped. [`Error::Refused`] if the game declined.
    pub fn switch_player_to(&self, ped: &Ped<'_>) -> Result<()> {
        let h = ped.handle()?;
        let mut a = Args::new();
        a.u32(LOCAL_PLAYER as u32).handle(h).bool(false).bool(false).bool(false);
        // SAFETY: (u8 player, Handle ped, bool, bool, bool) -> bool.
        let ok = unsafe { raw::call(&g::CHANGE_PLAYER_PED, &a, 1) }.bool();
        if !ok || engine::local_ped() != ped.ptr {
            return Err(Error::Refused("the player switch"));
        }
        Ok(())
    }

    /// Plays as a ped of `model`: a new ped of it takes the player's place (position and heading),
    /// and the player's own ped is kept aside until [`Game::restore_player_model`]. Changing again
    /// replaces the previous model's ped. On foot only.
    ///
    /// If the model isn't in memory VIper requests it and returns [`Error::ModelStreaming`];
    /// returned from an action, that makes VIper retry the action until the model is in.
    pub fn set_player_model(&self, model: Model) -> Result<()> {
        let me = self.player()?;
        if me.vehicle()?.is_some() {
            return Err(Error::Refused("get out of the vehicle first"));
        }
        let (pos, heading) = (me.position()?, me.heading()?);
        let side = pos + math::forward(heading + core::f32::consts::FRAC_PI_2) * SIDE;
        let new = self.spawn_ped(model, side, heading)?;
        let old = (me.ptr, me.slot);
        if let Err(e) = self.switch_player_to(&new) {
            let _ = new.delete();
            return Err(e);
        }
        // Swap places, so the player stays where they were.
        let _ = new.teleport(pos);
        let _ = new.set_heading(heading);
        let mut s = self.state().borrow_mut();
        let sw = &mut s.player_swap;
        if live(sw.current) == Some(old) {
            // The previous model's ped: no longer needed.
            drop(s);
            if let Some(p) = Ped::from_ptr(old.0) {
                let _ = p.delete();
            }
            s = self.state().borrow_mut();
        } else {
            s.player_swap.original = Some(old);
            if let Some(p) = Ped::from_ptr(old.0) {
                let _ = p.teleport(side);
            }
        }
        s.player_swap.current = Some((new.ptr, new.slot));
        crate::log!("player model: now {model}");
        Ok(())
    }

    /// Switches back to the player's own ped after [`Game::set_player_model`], where the player is
    /// now, and removes the model's ped. [`Error::NotFound`] if there is nothing to restore (no
    /// model change, or the player's own ped is gone).
    pub fn restore_player_model(&self) -> Result<()> {
        let (original, current) = {
            let s = self.state().borrow();
            (live(s.player_swap.original), live(s.player_swap.current))
        };
        let orig = original.and_then(|o| Ped::from_ptr(o.0)).ok_or(Error::NotFound)?;
        let me = self.player()?;
        if me.vehicle()?.is_some() {
            return Err(Error::Refused("get out of the vehicle first"));
        }
        let (pos, heading) = (me.position()?, me.heading()?);
        self.switch_player_to(&orig)?;
        let _ = orig.teleport(pos);
        let _ = orig.set_heading(heading);
        if let Some(p) = current.and_then(|c| Ped::from_ptr(c.0)) {
            let _ = p.delete();
        }
        self.state().borrow_mut().player_swap = Swap::default();
        crate::log!("player model: back to the player's own ped");
        Ok(())
    }

    /// Whether the player is playing as another model (see [`Game::set_player_model`]).
    pub fn player_model_changed(&self) -> bool {
        live(self.state().borrow().player_swap.original).is_some()
    }
}
