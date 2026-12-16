//! The game's script commands, called directly.
//!
//! The game's scripts drive it through several thousand commands. VIper can call a command's
//! handler itself, the way the script VM does. Two levels:
//!
//! * **Typed wrappers** (this module's functions, e.g. [`game_timer`], [`entity_coords`]): commands
//!   whose handlers the patcher verified for this build, with their argument and result types.
//!   Safe to call from any action or timer.
//! * **Raw calls** ([`Game::call`]): any command from the verified table
//!   ([`viper_rt::layout::game::COMMANDS`]) with arguments built by hand. `unsafe`: a wrong
//!   argument list is undefined behaviour.
//!
//! Entities are passed to commands as 16-byte [`ScriptHandle`]s; [`Entity::handle`] (on any
//! entity, ped or vehicle), [`Game::entity_from_handle`], [`Game::ped_from_handle`] and
//! [`Game::vehicle_from_handle`] convert.
//!
//! ```ignore
//! let me = g.player()?;
//! let p = viper::commands::entity_coords(g, me.handle()?);
//! viper::log!("game time {} ms, at {p:?}", viper::commands::game_timer(g));
//! ```

use viper_rt::command as raw;
use viper_rt::layout::game as cmd;
use viper_rt::layout::Command;
use viper_rt::math::Vec3;

pub use viper_rt::command::{Args, Results};

use crate::{Error, Game, Model, Ped, Result, ScriptHandle, Vehicle};
#[cfg(doc)]
use crate::Entity;

impl Game<'_> {
    /// Calls a verified command with hand-built arguments; `result_slots` is how many 8-byte
    /// result slots it writes (a vector or handle is 2).
    ///
    /// # Safety
    /// `args` must be exactly what the command reads: wrong types or too few slots make the game
    /// read garbage, which can crash it.
    pub unsafe fn call(&self, c: &Command, args: &Args, result_slots: u32) -> Results {
        raw::call(c, args, result_slots)
    }

    /// The handler address of any command, by hash, found by reading the game's code (never by
    /// calling it). `None` if the game has no handler for that hash. The first use indexes the
    /// game's handlers (about 50 ms in the game).
    pub fn command_handler(&self, hash: u64) -> Option<usize> {
        let mut s = self.state().borrow_mut();
        // SAFETY: inside the hook, in a verified game.
        let idx = s.command_index.get_or_insert_with(|| unsafe { raw::index_running_game() });
        let i = idx.binary_search_by_key(&hash, |e| e.0).ok()?;
        Some(viper_rt::link::game_addr(idx[i].1))
    }

    /// How many command handlers the game has (indexing them on first use).
    pub fn command_count(&self) -> usize {
        self.command_handler(0);
        self.state().borrow().command_index.as_ref().map_or(0, |v| v.len())
    }

    /// Calls any command by hash, whether or not VIper's table has it. Returns `None` if the
    /// game has no handler for `hash`.
    ///
    /// # Safety
    /// Nothing checks the arguments: they must be exactly what that command reads, and the command
    /// must be one that works outside a script (many that create, delete or own things on behalf of
    /// a script do nothing or misbehave without one).
    pub unsafe fn call_by_hash(&self, hash: u64, args: &Args, result_slots: u32) -> Option<Results> {
        let h = self.command_handler(hash)?;
        Some(raw::invoke(h, args, result_slots))
    }

    /// The ped behind a script handle, if it is one and still exists.
    pub fn ped_from_handle(&self, h: ScriptHandle) -> Option<Ped<'_>> {
        // SAFETY: inside the hook (we hold a `Game`).
        Ped::from_ptr(unsafe { raw::entity_from_handle(h) })
    }

    /// The vehicle behind a script handle, if it is one and still exists.
    pub fn vehicle_from_handle(&self, h: ScriptHandle) -> Option<Vehicle<'_>> {
        Vehicle::from_ptr(unsafe { raw::entity_from_handle(h) })
    }
}

fn call0(c: &Command, slots: u32) -> Results {
    // SAFETY: the command takes no arguments (table entry's documented signature).
    unsafe { raw::call(c, &Args::new(), slots) }
}

/// Milliseconds of game time: what the game's own timers count (it stops while the game is
/// paused).
pub fn game_timer(_: &Game<'_>) -> u32 {
    call0(&cmd::GET_GAME_TIMER, 1).u32()
}

/// How long the last frame took, in seconds.
pub fn frame_time(_: &Game<'_>) -> f32 {
    call0(&cmd::GET_FRAME_TIME, 1).f32()
}

/// The local player's ped as a script handle ([`ScriptHandle::NONE`] while there is none).
pub fn player_ped(_: &Game<'_>) -> ScriptHandle {
    call0(&cmd::PLAYER_PED_ID, 2).handle()
}

/// The vehicle the player is in, else the one they last drove ([`ScriptHandle::NONE`] for none).
pub fn player_vehicle(_: &Game<'_>) -> ScriptHandle {
    call0(&cmd::GET_PLAYER_VEHICLE, 2).handle()
}

/// An entity's world position ([`Vec3::ZERO`] if the handle names no entity).
pub fn entity_coords(_: &Game<'_>, e: ScriptHandle) -> Vec3 {
    let mut a = Args::new();
    a.handle(e).bool(false);
    // SAFETY: (ScriptHandle, bool) -> Vec3.
    unsafe { raw::call(&cmd::GET_ENTITY_COORDS, &a, 2) }.vec3()
}

/// An entity's health (0 if the handle names no entity).
pub fn entity_health(_: &Game<'_>, e: ScriptHandle) -> i32 {
    let mut a = Args::new();
    a.handle(e);
    // SAFETY: (ScriptHandle) -> i32.
    unsafe { raw::call(&cmd::GET_ENTITY_HEALTH, &a, 1) }.i32()
}

/// The game clock as the scripts see it: (hour, minute).
pub fn clock(_: &Game<'_>) -> (u32, u32) {
    let h = call0(&cmd::GET_CLOCK_HOURS, 1).u32();
    let m = call0(&cmd::GET_CLOCK_MINUTES, 1).u32();
    (h, m)
}

/// Sets the game clock, as a script does.
pub fn set_clock(_: &Game<'_>, hour: u32, minute: u32, second: u32) -> Result<()> {
    if hour >= 24 || minute >= 60 || second >= 60 {
        return Err(Error::InvalidArgument("the time is 0:00:00 to 23:59:59"));
    }
    let mut a = Args::new();
    a.u32(hour).u32(minute).u32(second).bool(false);
    // SAFETY: (i32, i32, i32, bool).
    unsafe { raw::call(&cmd::SET_CLOCK_TIME, &a, 0) };
    Ok(())
}

fn model_query(c: &Command, m: Model) -> bool {
    let mut a = Args::new();
    a.u64(m.hash());
    // SAFETY: (u64 model) -> bool.
    unsafe { raw::call(c, &a, 1) }.bool()
}

/// Whether the game defines this model.
pub fn is_model_valid(_: &Game<'_>, m: Model) -> bool {
    model_query(&cmd::IS_MODEL_VALID, m)
}

/// Whether the model is a vehicle model.
pub fn is_model_a_vehicle(_: &Game<'_>, m: Model) -> bool {
    model_query(&cmd::IS_MODEL_A_VEHICLE, m)
}

/// Whether the model is a ped model.
pub fn is_model_a_ped(_: &Game<'_>, m: Model) -> bool {
    model_query(&cmd::IS_MODEL_A_PED, m)
}

/// The distance between two points, computed by the game.
pub fn distance(_: &Game<'_>, a: Vec3, b: Vec3) -> f32 {
    let mut args = Args::new();
    args.vec3(a).vec3(b);
    // SAFETY: (Vec3, Vec3) -> f32.
    unsafe { raw::call(&cmd::VDIST, &args, 1) }.f32()
}

/// Every command in the verified table, for [`Game::call`].
pub fn table() -> &'static [Command] {
    cmd::COMMANDS
}
