//! Aiming and firing for any ped, not just the player: a companion, a spawned guard, a second
//! player's ped.
//!
//! [`Ped::shoot_at_coord`] only steers a gun task the ped already has, and the game's command that
//! gives one never starts on script-spawned peds. [`Ped::hold_gun_task`] gives the ped a gun task
//! directly; [`Ped::aim_at`] and [`Ped::fire_at`] hold one and point it, and [`Ped::fire_round_at`]
//! fires a round straight through the ped's weapon (for peds whose AI aims but holds fire).
//!
//! ```ignore
//! // Every frame while Player 2 holds LT / RT:
//! let p2 = g.ped(p2_handle)?;
//! let state = if rt_held { p2.fire_at(target, 250, 0)? } else { p2.aim_at(target)? };
//! // `GunTask::Starting` / `GunTask::Waiting`: keep calling; it aims once `Ready`.
//! // On release:
//! p2.stop_aiming()?;
//! ```
//!
//! **Pool safety.** Each give takes a slot from a game pool shared by every ped's tasks. A give that
//! doesn't start is not repeated at once: VIper waits [`GIVE_SETTLE_MS`] for it to start, then
//! backs off (3 s, 6 s, 12 s), and after [`MAX_TRIES`] gives that never started it refuses for
//! [`GIVE_BLOCK_MS`]. Calling these every frame is fine.

use alloc::vec::Vec;

use viper_rt::engine::{self, gun as raw};
use viper_rt::math::Vec3;
use viper_rt::sys;

use crate::{Error, Ped, Result};

/// How long a given gun task has to show up as a running CTaskGun before the give counts as failed.
pub const GIVE_SETTLE_MS: u64 = 1_500;
/// Back-off after the first give that didn't start; doubled for each one after it.
pub const GIVE_BACKOFF_MS: u64 = 3_000;
/// Gives in a row that may fail to start before VIper refuses for [`GIVE_BLOCK_MS`].
pub const MAX_TRIES: u8 = 3;
/// How long VIper refuses to give a ped a gun task after [`MAX_TRIES`] failed gives.
pub const GIVE_BLOCK_MS: u64 = 60_000;
/// Gives to one ped are at least this far apart, even when each one started (a task that starts
/// and quits at once is not given again every frame).
pub const MIN_GIVE_GAP_MS: u64 = 500;
/// The longest firing order [`Ped::fire_at`] gives (ms).
pub const MAX_FIRE_MS: u32 = 10_000;

/// Where a ped's gun task is, from [`Ped::hold_gun_task`], [`Ped::aim_at`] or [`Ped::fire_at`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GunTask {
    /// The ped has a running gun task: aim and fire orders reach it.
    Ready,
    /// A gun task was just given; it should be running within a frame or two.
    Starting,
    /// The last give didn't start; VIper gives again once its back-off has passed.
    Waiting,
}

/// One ped's give history.
struct Give {
    ped: usize,
    id: u32,
    /// Gives since the gun task last ran.
    tries: u8,
    /// When the last give was made (0: none pending).
    given_ms: u64,
    /// No give before this.
    next_ms: u64,
    /// When the last give was made.
    last_give_ms: u64,
    /// Last time anything asked about this ped (old entries are dropped).
    seen_ms: u64,
}

static GIVES: sys::Mutex<Vec<Give>> = sys::Mutex::new(Vec::new());

/// Entries untouched this long are forgotten.
const FORGET_MS: u64 = 5 * 60_000;

/// What to do for a ped without a running gun task: the retry rule, as a pure function so it can be
/// tested. Returns the new state, and whether to give now.
fn step(e: &mut Give, now: u64, running: bool) -> core::result::Result<(GunTask, bool), Error> {
    if running {
        e.tries = 0;
        e.given_ms = 0;
        e.next_ms = e.last_give_ms + MIN_GIVE_GAP_MS;
        return Ok((GunTask::Ready, false));
    }
    if e.given_ms != 0 {
        if now < e.given_ms + GIVE_SETTLE_MS {
            return Ok((GunTask::Starting, false));
        }
        // The last give never started.
        e.given_ms = 0;
        e.next_ms = if e.tries >= MAX_TRIES {
            now + GIVE_BLOCK_MS
        } else {
            now + (GIVE_BACKOFF_MS << (e.tries.saturating_sub(1)).min(4))
        };
    }
    if now < e.next_ms {
        return if e.tries >= MAX_TRIES {
            Err(Error::Refused("the ped's gun task doesn't start (retrying later)"))
        } else {
            Ok((GunTask::Waiting, false))
        };
    }
    if e.tries >= MAX_TRIES {
        // The block has passed: a fresh round of tries.
        e.tries = 0;
    }
    e.tries += 1;
    e.given_ms = now.max(1);
    e.last_give_ms = now;
    Ok((GunTask::Starting, true))
}

impl Ped<'_> {
    /// Whether the ped has a running gun task (CTaskGun) that aim and fire orders reach.
    pub fn has_gun_task(&self) -> Result<bool> {
        let ped = self.live()?;
        if !raw::supported() {
            return Err(Error::Unsupported("gun tasks"));
        }
        // SAFETY: a live ped.
        Ok(unsafe { raw::gun_task(ped) } != 0)
    }

    /// Makes sure the ped has a gun task, giving it one if not. Call it each frame the ped should
    /// aim; it never gives faster than the retry rule in the [module docs](crate::gun) allows.
    ///
    /// The ped must hold a gun ([`Game::give_weapon`](crate::Game::give_weapon), [`Ped::select_weapon`]): with empty hands this
    /// returns [`Error::Refused`] without giving anything. Also [`Error::Refused`] while VIper
    /// waits out [`GIVE_BLOCK_MS`] after gives that never started.
    pub fn hold_gun_task(&self) -> Result<GunTask> {
        let ped = self.live()?;
        if !raw::supported() {
            return Err(Error::Unsupported("gun tasks"));
        }
        // SAFETY: a live ped.
        let (running, id) = unsafe { (raw::gun_task(ped) != 0, engine::entity_id(ped)) };
        let now = sys::now_ms();
        let mut gives = GIVES.lock();
        gives.retain(|e| now.saturating_sub(e.seen_ms) < FORGET_MS);
        let i = match gives.iter().position(|e| e.ped == ped && e.id == id) {
            Some(i) => i,
            None if running => return Ok(GunTask::Ready),
            None => {
                gives.push(Give {
                    ped,
                    id,
                    tries: 0,
                    given_ms: 0,
                    next_ms: 0,
                    last_give_ms: 0,
                    seen_ms: now,
                });
                gives.len() - 1
            }
        };
        let e = &mut gives[i];
        e.seen_ms = now;
        if !running && !self.is_armed()? {
            return Err(Error::Refused("the ped holds no gun"));
        }
        let (state, give) = step(e, now, running)?;
        if give {
            // SAFETY: a live, armed ped, in the hook.
            match unsafe { raw::give_gun_parent(ped) } {
                Ok(_) => {}
                Err(raw::GiveError::Unsupported) => return Err(Error::Unsupported("gun tasks")),
                Err(raw::GiveError::PoolFull) => {
                    // Nothing was taken: don't count it, but don't hammer a full pool either.
                    e.tries -= 1;
                    e.given_ms = 0;
                    e.next_ms = now + GIVE_BACKOFF_MS;
                    return Err(Error::Refused("the game's task pool is full"));
                }
                Err(_) => {
                    e.tries -= 1;
                    e.given_ms = 0;
                    e.next_ms = now + GIVE_BACKOFF_MS;
                    return Err(Error::Refused("the ped has no task tree"));
                }
            }
            // SAFETY: a live ped. The gun parent builds CTaskGun on its first update, often at once.
            if unsafe { raw::gun_task(ped) } != 0 {
                return Ok(GunTask::Ready);
            }
        }
        Ok(state)
    }

    /// Aims the ped's gun at `at` without firing, holding a gun task as [`Ped::hold_gun_task`] does.
    /// Call it each frame (or whenever the target moves) while the ped should aim; the aim only
    /// lands once this returns [`GunTask::Ready`].
    pub fn aim_at(&self, at: Vec3) -> Result<GunTask> {
        let state = self.hold_gun_task()?;
        if state == GunTask::Ready {
            self.shoot_at_coord(at, None, 0, false)?;
            // SAFETY: a live ped; `gun` is its running CTaskGun.
            unsafe {
                let gun = raw::gun_task(self.live()?);
                if gun != 0 {
                    raw::set_trigger(gun, false);
                }
            }
        }
        Ok(state)
    }

    /// Fires the ped's gun at `at` for `duration_ms` (1 to [`MAX_FIRE_MS`]) with `firing_pattern`
    /// (0: the weapon's default, `0xC6EE6B4C`: full auto), holding a gun task as
    /// [`Ped::hold_gun_task`] does. Call it again before the order runs out to keep firing (each
    /// frame is fine; a mod whose hook runs a few times a second wants a few hundred ms). The ped
    /// fires as the game's own AI does: rate, reloads and accuracy are the weapon's and the ped's.
    /// [`Ped::last_fired_ms`] tells whether it fired.
    pub fn fire_at(&self, at: Vec3, duration_ms: u32, firing_pattern: u32) -> Result<GunTask> {
        if !(1..=MAX_FIRE_MS).contains(&duration_ms) {
            return Err(Error::InvalidArgument("fire duration"));
        }
        let state = self.hold_gun_task()?;
        if state == GunTask::Ready {
            self.shoot_at_coord(at, Some(duration_ms), firing_pattern, true)?;
        }
        Ok(state)
    }

    /// Fires one round from the ped's gun at `at`, straight through its weapon, the way the
    /// player's own gun task does: unlike [`Ped::fire_at`], no AI decides whether (or when) to pull
    /// the trigger, so this fires for peds whose AI holds fire. Pair it with [`Ped::aim_at`] so the
    /// ped is seen aiming.
    ///
    /// `Ok(true)`: fired. `Ok(false)`: not on this call, because the game's world update was
    /// running on its worker threads (firing then can race them); call again on a later frame.
    /// [`Error::Refused`] when the ped's hand holds no weapon object or the weapon declined.
    ///
    /// One call is one round: call it at the rate the weapon should fire (a few times a second for
    /// a pistol). Damage and impacts are the game's own.
    pub fn fire_round_at(&self, at: Vec3) -> Result<bool> {
        let ped = self.live()?;
        if !(at.x.is_finite() && at.y.is_finite() && at.z.is_finite()) {
            return Err(Error::InvalidArgument("non-finite target"));
        }
        // SAFETY: a live ped, in the hook.
        match unsafe { raw::fire_round(ped, at) } {
            Ok(()) => Ok(true),
            Err(raw::FireError::Busy) => Ok(false),
            Err(raw::FireError::Unsupported) => Err(Error::Unsupported("gun tasks")),
            Err(raw::FireError::NoWeapon) => Err(Error::Refused("no weapon in the ped's hand")),
            Err(raw::FireError::Refused) => Err(Error::Refused("the weapon didn't fire")),
        }
    }

    /// Ends the ped's aim: its gun tasks are removed from its task trees. Use this rather than
    /// [`Ped::clear_tasks`], which leaves a directly given gun task in place.
    pub fn stop_aiming(&self) -> Result<()> {
        let ped = self.live()?;
        GIVES.lock().retain(|e| e.ped != ped);
        if raw::supported() {
            // SAFETY: a live ped, in the hook.
            unsafe { raw::end_gun_tasks(ped) };
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> Give {
        Give {
            ped: 1,
            id: 1,
            tries: 0,
            given_ms: 0,
            next_ms: 0,
            last_give_ms: 0,
            seen_ms: 0,
        }
    }

    #[test]
    fn a_running_task_is_ready_and_never_given() {
        let mut e = fresh();
        assert_eq!(step(&mut e, 100, true).unwrap(), (GunTask::Ready, false));
    }

    #[test]
    fn a_give_that_never_starts_backs_off_then_blocks() {
        let mut e = fresh();
        let mut gives = Vec::new();
        let mut refused_at = None;
        // Ask every 16 ms for two minutes; the task never starts.
        for t in (1_000..121_000u64).step_by(16) {
            match step(&mut e, t, false) {
                Ok((_, true)) => gives.push(t),
                Ok(_) => {}
                Err(_) => {
                    refused_at.get_or_insert(t);
                }
            }
        }
        // 3 gives, then refused for a minute, then 3 more.
        assert_eq!(gives.len(), 6, "{gives:?}");
        assert!(gives[1] - gives[0] >= GIVE_SETTLE_MS + GIVE_BACKOFF_MS);
        assert!(gives[2] - gives[1] >= GIVE_SETTLE_MS + 2 * GIVE_BACKOFF_MS);
        assert!(gives[3] - gives[2] >= GIVE_SETTLE_MS + GIVE_BLOCK_MS);
        assert!(refused_at.is_some());
    }

    #[test]
    fn a_task_that_starts_resets_the_tries() {
        let mut e = fresh();
        assert_eq!(step(&mut e, 1_000, false).unwrap(), (GunTask::Starting, true));
        assert_eq!(step(&mut e, 1_010, false).unwrap(), (GunTask::Starting, false));
        assert_eq!(step(&mut e, 1_020, true).unwrap(), (GunTask::Ready, false));
        assert_eq!(e.tries, 0);
        // Quits at once: no new give within MIN_GIVE_GAP_MS of the last one.
        assert_eq!(step(&mut e, 1_030, false).unwrap(), (GunTask::Waiting, false));
        // Displaced later (the ped ran): a fresh give at once.
        assert_eq!(step(&mut e, 9_000, false).unwrap(), (GunTask::Starting, true));
    }
}
