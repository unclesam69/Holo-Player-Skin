//! The game's running scripts, and their statics (the values a script keeps between frames,
//! often called its globals).
//!
//! ```ignore
//! for s in g.scripts() {
//!     viper::log!("script {:#010x}: {} bytes of statics", s.name_hash(), s.statics_len().unwrap_or(0));
//! }
//! let s = g.script(viper::hash::joaat("some_script")).ok_or(viper::Error::NotFound)?;
//! let v = s.read_u32(0x40).ok_or(viper::Error::NotFound)?;
//! ```
//!
//! Offsets are byte offsets into the script's statics block (4-aligned for 32-bit values). A
//! script can end at any moment; every read and write checks it is still the same running script.

use alloc::vec::Vec;
use core::marker::PhantomData;

use viper_rt::script as raw;

use crate::Game;

/// A running script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Script<'g> {
    t: raw::Thread,
    _game: PhantomData<&'g ()>,
}

impl Script<'_> {
    /// The script's name hash (joaat of its name, as far as known).
    pub fn name_hash(&self) -> u32 {
        self.t.name_hash
    }

    /// The script thread's id (unique while the game runs).
    pub fn id(&self) -> u32 {
        self.t.id
    }

    /// Runs `f` as this script: the game's script commands called inside (through
    /// [`viper::commands`](crate::commands) or [`Game::call`]) act for it, as if the script had
    /// called them; what they create or register belongs to the script (and goes away with it).
    /// Commands that only work for a running script (world sounds, fires, mission entities) work
    /// this way. `None` (and `f` not run) once the script has ended.
    ///
    /// None of the script's own commands runs while `f` does: keep `f` short, never wait in it.
    pub fn run_as<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        // SAFETY: we hold a `Script`, so we are inside the hook in a verified game.
        unsafe { raw::run_as(&self.t, f) }
    }

    /// Whether the script still runs.
    pub fn is_running(&self) -> bool {
        raw::statics_len(&self.t).is_some()
    }

    /// The size of its statics block in bytes (`None` once it has ended).
    pub fn statics_len(&self) -> Option<usize> {
        raw::statics_len(&self.t)
    }

    pub fn read_u32(&self, offset: usize) -> Option<u32> {
        raw::read(&self.t, offset)
    }
    pub fn read_i32(&self, offset: usize) -> Option<i32> {
        raw::read(&self.t, offset)
    }
    pub fn read_f32(&self, offset: usize) -> Option<f32> {
        raw::read(&self.t, offset)
    }
    pub fn read_u64(&self, offset: usize) -> Option<u64> {
        raw::read(&self.t, offset)
    }

    /// Writes a 32-bit value. Returns whether it was written (`false`: the script ended or the
    /// offset is outside its statics). Changing a script's state can confuse the script: know what
    /// the value means.
    pub fn write_u32(&self, offset: usize, v: u32) -> bool {
        raw::write(&self.t, offset, v)
    }
    pub fn write_i32(&self, offset: usize, v: i32) -> bool {
        raw::write(&self.t, offset, v)
    }
    pub fn write_f32(&self, offset: usize, v: f32) -> bool {
        raw::write(&self.t, offset, v)
    }
}

impl Game<'_> {
    /// The id of the script VIper is running as now (inside [`Script::run_as`]), if any.
    pub fn current_script_id(&self) -> Option<u32> {
        // SAFETY: inside the hook.
        unsafe { raw::current() }
    }

    /// Every running script.
    pub fn scripts(&self) -> Vec<Script<'_>> {
        raw::threads()
            .into_iter()
            .map(|t| Script { t, _game: PhantomData })
            .collect()
    }

    /// The running script with this name hash, if any (the first, if several run).
    pub fn script(&self, name_hash: u32) -> Option<Script<'_>> {
        self.scripts().into_iter().find(|s| s.name_hash() == name_hash)
    }

    /// Patches (or restores) the mission fail-screen scripts in memory so "Skip Checkpoint (X)" is
    /// offered on every fail. Returns `Ok(true)` when applied (or already set), `Ok(false)` when
    /// the mission scripts are not currently loaded, and `Err(Unsupported)` if the bytecode does
    /// not match this build.
    pub fn set_always_offer_skip_checkpoint(&self, on: bool) -> crate::Result<bool> {
        match raw::set_always_offer_skip_checkpoint(on) {
            raw::SkipPatchStatus::Applied | raw::SkipPatchStatus::AlreadySet => Ok(true),
            raw::SkipPatchStatus::NotLoaded => Ok(false),
            raw::SkipPatchStatus::Mismatch => Err(crate::Error::Unsupported(
                "skip-checkpoint script bytes did not match this build",
            )),
        }
    }

    /// Passes and skips the currently active story mission by triggering the mission controller's
    /// own pass & cleanup handler on its next tick, then restores the controller bytecode. Returns
    /// `Ok(true)` when a mission controller was loaded and armed, `Ok(false)` when no mission is
    /// active, and `Err(Unsupported)` if the bytecode does not match this build.
    pub fn skip_mission(&self) -> crate::Result<bool> {
        match raw::arm_skip_mission() {
            raw::SkipMissionStatus::Armed(code) => {
                self.after(150, move |g| {
                    if raw::disarm_skip_mission(code) {
                        g.after(50, move |_| {
                            raw::restore_skip_mission(code);
                            Ok(())
                        });
                    }
                    Ok(())
                });
                Ok(true)
            }
            raw::SkipMissionStatus::AlreadyArmed => Ok(true),
            raw::SkipMissionStatus::NotInMission => Ok(false),
            raw::SkipMissionStatus::Mismatch => Err(crate::Error::Unsupported(
                "skip-mission script bytes did not match this build",
            )),
        }
    }
}
