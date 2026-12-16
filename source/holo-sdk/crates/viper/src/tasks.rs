//! Telling peds what to do: the game's own AI tasks (walk somewhere, follow someone, drive, fight,
//! flee, ...), given the way the game's scripts give them.
//!
//! Every method on [`Ped`] here hands the ped one task through the game's task commands and
//! returns a [`Task`]: a small handle that says how the task is going ([`Task::status`]). A new
//! task replaces the ped's current scripted task. The game runs the task by itself from then on;
//! nothing has to be repeated. [`Task::cancel`] stops one task, [`Ped::clear_tasks`] everything.
//!
//! The game takes a task over on its next AI update, so right after the call the status is
//! [`TaskStatus::Waiting`]; it moves to [`TaskStatus::Running`] and, for tasks that end (arriving
//! somewhere, entering a vehicle), to [`TaskStatus::Done`]. A ped reacting to something urgent
//! (being shot at, a car coming at it) pauses the task meanwhile ([`TaskStatus::Paused`]).
//!
//! [`TaskSequence`] runs tasks one after another, each starting when the previous one is done.
//!
//! ```ignore
//! let me = g.player()?;
//! let ped = g.spawn_ped(model, me.ahead(3.0)?, 0.0)?;
//! let walk = ped.go_to(me.ahead(20.0)?, Gait::Run)?;
//! g.when(30_000, move |g| walk.status(g).is_done(), |g| { viper::log!("arrived"); Ok(()) });
//! ```
//!
//! Peds act on their own as well (ambient peds react to the world, and a ped given nothing to do
//! goes back to its default behaviour). Spawned peds keep a task until it ends or is cleared.

use alloc::boxed::Box;
use alloc::vec::Vec;

use viper_rt::command::{self as raw, Args, Handle};
use viper_rt::layout::game as g;
use viper_rt::layout::Command;
use viper_rt::math::Vec3;

use crate::schedule::Flow;
use crate::{Entity, Error, Game, Ped, Result, Seat, Vehicle};

fn call(c: &Command, a: &Args) {
    // SAFETY: every caller passes exactly the arguments the table entry documents.
    unsafe { raw::call(c, a, 0) };
}

/// How fast a ped moves on foot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gait {
    Walk,
    Run,
    Sprint,
    /// The game's move blend ratio directly: 0 (still) to 3 (sprint), 1 walk, 2 run.
    Blend(f32),
}

impl Gait {
    /// The move blend ratio the game's tasks take.
    pub fn blend_ratio(self) -> f32 {
        match self {
            Gait::Walk => 1.0,
            Gait::Run => 2.0,
            Gait::Sprint => 3.0,
            Gait::Blend(r) => r.clamp(0.0, 3.0),
        }
    }
}

/// Where a ped's task is, as the game reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    /// Given, not started yet (the game picks it up on the ped's next AI update).
    Waiting,
    /// Being carried out.
    Running,
    /// Paused while the ped reacts to something more urgent; it resumes afterwards.
    Paused,
    /// Finished, replaced, cleared, or the ped is gone.
    Done,
    /// A value VIper has no name for.
    Other(i32),
}

impl TaskStatus {
    pub fn from_raw(v: i32) -> Self {
        match v {
            0 => Self::Waiting,
            1 => Self::Running,
            2 => Self::Paused,
            7 => Self::Done,
            v => Self::Other(v),
        }
    }
    pub fn is_done(self) -> bool {
        self == Self::Done
    }
    /// Waiting, running or paused: the task still has the ped.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Waiting | Self::Running | Self::Paused)
    }
}

/// Which of the game's script tasks a [`Task`] is (the id the game keeps its status under).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TaskKind(pub u32);

impl TaskKind {
    pub const GO_TO: Self = Self(172);
    pub const GO_TO_ENTITY: Self = Self(173);
    pub const GO_STRAIGHT_TO: Self = Self(248);
    pub const FOLLOW: Self = Self(79);
    pub const WANDER: Self = Self(251);
    pub const STAND_STILL: Self = Self(180);
    pub const TURN_TO: Self = Self(2);
    pub const FACE: Self = Self(188);
    pub const FLEE: Self = Self(55);
    pub const FIGHT: Self = Self(21);
    pub const ENTER_VEHICLE: Self = Self(15);
    pub const LEAVE_VEHICLE: Self = Self(53);
    /// A driver's temporary order to its vehicle (`TASK_VEHICLE_TEMP_ACTION`); not a way out.
    pub const VEHICLE_TEMP_ACTION: Self = Self(219);
    pub const SHOOT: Self = Self(199);
}

/// A task given to a ped: ask it how it is going. Copy it freely; it holds no game memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Task {
    ped: Handle,
    kind: TaskKind,
}

impl Task {
    /// The task `kind` of the ped with this handle (for a task given by someone else).
    pub fn new(ped: Handle, kind: TaskKind) -> Self {
        Self { ped, kind }
    }
    pub fn kind(&self) -> TaskKind {
        self.kind
    }
    /// The ped's handle.
    pub fn ped_handle(&self) -> Handle {
        self.ped
    }

    /// How the task is going ([`TaskStatus::Done`] once the ped is gone).
    pub fn status(&self, _: &Game<'_>) -> TaskStatus {
        task_status(self.ped, self.kind)
    }

    /// Stops this task if the ped is still on it (other tasks are left alone).
    pub fn cancel(&self, _: &Game<'_>) {
        let mut a = Args::new();
        a.handle(self.ped).u32(self.kind.0).bool(false);
        call(&g::CLEAR_SCRIPT_TASK, &a);
    }
}

fn task_status(ped: Handle, kind: TaskKind) -> TaskStatus {
    let mut a = Args::new();
    a.handle(ped).u32(kind.0);
    // SAFETY: (Handle, i32) -> i32.
    TaskStatus::from_raw(unsafe { raw::call(&g::GET_SCRIPT_TASK_STATUS, &a, 1) }.i32())
}

/// Exit flag: out at once, without the exit animation.
const LEAVE_WARP: u32 = 0x8;

/// The longest a follow task is given for.
const FOLLOW_MAX_MS: i32 = 60_000;

fn finite(v: Vec3) -> Result<Vec3> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(Error::InvalidArgument("positions must be finite"))
    }
}

/// A duration in milliseconds as the task commands take it: `None` (no limit) is -1.
fn ms(d: Option<u32>) -> Result<i32> {
    match d {
        None => Ok(-1),
        Some(0) => Err(Error::InvalidArgument("a duration must be above 0 ms (None for no limit)")),
        Some(v) => Ok(v.min(i32::MAX as u32) as i32),
    }
}

/// How a ped drives ([`Ped::drive_to`], [`Ped::cruise`]): the game's driving-style flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrivingStyle(pub u32);

impl DrivingStyle {
    /// The game's default for scripted drivers (stops for traffic and lights, keeps to the road).
    pub const NORMAL: Self = Self(0x0010_4083);
}

impl Ped<'_> {
    fn task(&self, kind: TaskKind) -> Result<Task> {
        Ok(Task { ped: self.handle()?, kind })
    }

    /// The ped's task of `kind` (whoever gave it), for its status.
    pub fn task_of(&self, kind: TaskKind) -> Result<Task> {
        self.task(kind)
    }

    /// Walks (runs, sprints) to `at`, finding a way around obstacles on the navigation mesh, and
    /// stops there. The task holds the ped at the point afterwards, so its status stays
    /// [`TaskStatus::Running`]: check arrival by distance (or use [`TaskSequence::then_until`]).
    pub fn go_to(&self, at: Vec3, gait: Gait) -> Result<Task> {
        let mut a = Args::new();
        a.handle(self.handle()?).vec3(finite(at)?).f32(gait.blend_ratio());
        call(&g::TASK_NAV_TO_COORD, &a);
        self.task(TaskKind::GO_TO)
    }

    /// Goes to another entity (a ped, a vehicle), on the navigation mesh, and stops next to it.
    pub fn go_to_entity(&self, target: &Entity<'_>, gait: Gait) -> Result<Task> {
        let mut a = Args::new();
        a.handle(self.handle()?).handle(target.handle()?).f32(gait.blend_ratio()).i32(0);
        call(&g::TASK_NAV_TO_ENTITY, &a);
        self.task(TaskKind::GO_TO_ENTITY)
    }

    /// Keeps following `target`, staying at `offset` from it (metres, in the target's own frame:
    /// x right, y ahead, z up), for `duration` (at most a minute; `None`: a minute). Give it again
    /// to keep following longer ([`crate::Squad`] does).
    pub fn follow(&self, target: &Entity<'_>, offset: Vec3, gait: Gait, duration: Option<u32>) -> Result<Task> {
        let mut a = Args::new();
        a.handle(self.handle()?)
            .handle(target.handle()?)
            .vec3(finite(offset)?)
            .f32(gait.blend_ratio())
            // The command's "no limit" (-1) ends the task at once in this build, and very long
            // times are cut down by the game too: "no limit" is a minute here.
            .i32(duration.map_or(Ok(FOLLOW_MAX_MS), |d| ms(Some(d.min(FOLLOW_MAX_MS as u32))))?)
            .u32(1);
        call(&g::TASK_FOLLOW_OFFSET, &a);
        self.task(TaskKind::FOLLOW)
    }

    /// Walks around the area on its own, like the city's pedestrians.
    pub fn wander(&self) -> Result<Task> {
        let mut a = Args::new();
        // An out-of-range heading lets the game pick a direction.
        a.handle(self.handle()?).f32(-1000.0).u32(0);
        call(&g::TASK_WANDER, &a);
        self.task(TaskKind::WANDER)
    }

    /// Stands where it is for `duration` (at most 65535 ms; `None`: until told otherwise).
    ///
    /// The task's status can stay [`TaskStatus::Running`] after the time is up; in a
    /// [`TaskSequence`] use [`TaskSequence::then_for`] to move on after the time.
    pub fn stand_still(&self, duration: Option<u32>) -> Result<Task> {
        if duration.is_some_and(|d| d > u16::MAX as u32) {
            return Err(Error::InvalidArgument("stand_still lasts at most 65535 ms"));
        }
        let mut a = Args::new();
        a.handle(self.handle()?).i32(ms(duration)?);
        call(&g::TASK_STAND_STILL, &a);
        self.task(TaskKind::STAND_STILL)
    }

    /// Turns on the spot to face `heading` (radians, like [`Entity::heading`]), giving up after
    /// `timeout` (`None`: no limit).
    pub fn turn_to(&self, heading: f32, timeout: Option<u32>) -> Result<Task> {
        if !heading.is_finite() {
            return Err(Error::InvalidArgument("heading must be finite"));
        }
        let mut a = Args::new();
        a.handle(self.handle()?).f32(heading).i32(ms(timeout)?);
        call(&g::TASK_ACHIEVE_HEADING, &a);
        self.task(TaskKind::TURN_TO)
    }

    /// Turns to face `target` and keeps facing it for `duration` (`None`: until told otherwise).
    pub fn face(&self, target: &Entity<'_>, duration: Option<u32>) -> Result<Task> {
        let mut a = Args::new();
        a.handle(self.handle()?).handle(target.handle()?).i32(ms(duration)?).u32(0).f32(0.0);
        call(&g::TASK_TURN_TO_FACE_ENTITY, &a);
        self.task(TaskKind::FACE)
    }

    /// Runs away from `threat` (a ped or vehicle) and keeps away from it.
    pub fn flee_from(&self, threat: &Entity<'_>) -> Result<Task> {
        let mut a = Args::new();
        a.handle(self.handle()?).handle(threat.handle()?).i32(0).u64(0);
        call(&g::TASK_FLEE_ENTITY, &a);
        self.task(TaskKind::FLEE)
    }

    /// Runs away from a point.
    pub fn flee_from_point(&self, from: Vec3) -> Result<Task> {
        let mut a = Args::new();
        a.handle(self.handle()?).vec3(finite(from)?).i32(0).u64(0);
        call(&g::TASK_FLEE_COORD, &a);
        self.task(TaskKind::FLEE)
    }

    /// Attacks `target` with whatever it has (its weapon, else its fists) until one of them is
    /// down, using cover and moving as the game's combat AI does.
    pub fn fight(&self, target: &Ped<'_>) -> Result<Task> {
        let mut a = Args::new();
        a.handle(self.handle()?).handle(target.handle()?).u32(0).i32(0).i32(-1).i32(0);
        call(&g::TASK_COMBAT_PED, &a);
        self.task(TaskKind::FIGHT)
    }

    /// Makes the ped aim and fire its weapon at a world coordinate `at` for `duration` ms (`None`:
    /// continuous), using `firing_pattern` (e.g. `0xC6EE6B4C` for full-auto, `0` for default).
    pub fn shoot_at_coord(&self, at: Vec3, duration: Option<u32>, firing_pattern: u32, force: bool) -> Result<()> {
        let mut a = Args::new();
        a.handle(self.handle()?)
            .vec3(finite(at)?)
            .i32(ms(duration)?)
            .u32(firing_pattern)
            .bool(force);
        call(&g::SET_PED_SHOOTS_AT_COORD, &a);
        Ok(())
    }

    /// Fights whoever it is hostile to within `radius` metres of `center`.
    pub fn fight_nearby(&self, center: Vec3, radius: f32) -> Result<Task> {
        if !(radius > 0.0 && radius.is_finite()) {
            return Err(Error::InvalidArgument("radius must be above 0"));
        }
        let mut a = Args::new();
        a.handle(self.handle()?)
            .vec3(finite(center)?)
            .f32(radius)
            .i32(-1)
            .u32(0)
            .i32(0)
            .i32(0)
            .i32(0);
        call(&g::TASK_COMBAT_AREA, &a);
        self.task(TaskKind::FIGHT)
    }

    /// Walks (runs) to `vehicle` and gets into `seat`, opening the door as a person would; gives
    /// up after `timeout` (`None`: no limit).
    pub fn enter_vehicle(&self, vehicle: &Vehicle<'_>, seat: Seat, gait: Gait, timeout: Option<u32>) -> Result<Task> {
        let mut a = Args::new();
        a.handle(self.handle()?)
            .handle(vehicle.handle()?)
            .i32(ms(timeout)?)
            .i32(seat.script_index())
            .f32(gait.blend_ratio())
            .u32(0);
        call(&g::TASK_ENTER_VEHICLE, &a);
        self.task(TaskKind::ENTER_VEHICLE)
    }

    /// Gets out of `vehicle`: opens the door and climbs out, as a person would (the game's exit
    /// task; the player's own exit button runs the same task).
    pub fn leave_vehicle(&self, vehicle: &Vehicle<'_>) -> Result<Task> {
        self.leave_vehicle_with(vehicle, 0)
    }

    /// Out of `vehicle` at once, without the exit animation (exit flag `0x8`): the ped is put
    /// on foot next to its seat's door.
    pub fn leave_vehicle_warp(&self, vehicle: &Vehicle<'_>) -> Result<Task> {
        self.leave_vehicle_with(vehicle, LEAVE_WARP)
    }

    /// Gets out of whatever vehicle the ped is in, after `delay` ms; `warp`: at once, without the
    /// exit animation.
    pub fn leave_any_vehicle(&self, delay: u32, warp: bool) -> Result<Task> {
        let mut a = Args::new();
        a.handle(self.handle()?).i32(delay.min(i32::MAX as u32) as i32).u32(if warp { LEAVE_WARP } else { 0 });
        call(&g::TASK_LEAVE_ANY_VEHICLE, &a);
        self.task(TaskKind::LEAVE_VEHICLE)
    }

    /// Gets out of `vehicle` with the game's exit flags (`flags`, bit for bit; 0 is a plain exit).
    pub fn leave_vehicle_with(&self, vehicle: &Vehicle<'_>, flags: u32) -> Result<Task> {
        let mut a = Args::new();
        // ped, vehicle, flags, entity (none), f32 (0), delay ms (0).
        a.handle(self.handle()?).handle(vehicle.handle()?).u32(flags).handle(Handle::NONE).f32(0.0).i32(0);
        call(&g::TASK_LEAVE_VEHICLE, &a);
        self.task(TaskKind::LEAVE_VEHICLE)
    }

    /// Drives `vehicle` (the ped must be its driver) to `at` at up to `speed` metres a second,
    /// stopping within `stop_within` metres.
    pub fn drive_to(&self, vehicle: &Vehicle<'_>, at: Vec3, speed: f32, style: DrivingStyle, stop_within: f32) -> Result<()> {
        if !(speed > 0.0 && speed.is_finite() && stop_within >= 0.0 && stop_within.is_finite()) {
            return Err(Error::InvalidArgument("speed must be above 0 and stop_within at least 0"));
        }
        let mut a = Args::new();
        a.handle(self.handle()?)
            .handle(vehicle.handle()?)
            .vec3(finite(at)?)
            .f32(speed)
            .u32(style.0)
            .f32(stop_within);
        call(&g::TASK_DRIVE_TO_COORD, &a);
        Ok(())
    }

    /// Drives `vehicle` around the roads with no destination, at up to `speed` metres a second.
    pub fn cruise(&self, vehicle: &Vehicle<'_>, speed: f32, style: DrivingStyle) -> Result<()> {
        if !(speed > 0.0 && speed.is_finite()) {
            return Err(Error::InvalidArgument("speed must be above 0"));
        }
        let mut a = Args::new();
        a.handle(self.handle()?)
            .handle(vehicle.handle()?)
            .f32(speed)
            .u32(style.0)
            .bool(false);
        call(&g::TASK_CRUISE, &a);
        Ok(())
    }

    /// Stops everything the ped is doing, at once: every task it has (scripted or its own
    /// reactions) is dropped, mid-step, and it goes back to its default behaviour. To stop just
    /// one task a mod gave, use [`Task::cancel`].
    pub fn clear_tasks(&self) -> Result<()> {
        let mut a = Args::new();
        // (ped, bool, -, bool immediately, bool secondary tasks too, bool): the command's own
        // layout leaves the slot at 24 unused.
        a.handle(self.handle()?).bool(false).u64(0).bool(true).bool(true).bool(false);
        call(&g::CLEAR_PED_TASKS_EX, &a);
        Ok(())
    }
}

// --- Sequences -------------------------------------------------------------------------------------

type StepFn = Box<dyn FnMut(&Game<'_>, &Ped<'_>) -> Result<Option<Task>>>;
type DoneFn = Box<dyn FnMut(&Game<'_>, &Ped<'_>) -> bool>;

struct Step {
    start: StepFn,
    /// Done early when this holds.
    until: Option<DoneFn>,
    /// Done after this long.
    for_ms: Option<u64>,
}

/// Tasks for one ped, run one after another. A step starts a task (or runs plain code and
/// returns no task); it is done when its task is done, when its condition holds
/// ([`TaskSequence::then_until`]), after its time ([`TaskSequence::then_for`]), or after
/// [`TaskSequence::step_timeout`]. The sequence stops early when the ped is gone or a step returns
/// an error.
///
/// ```ignore
/// g.task_sequence(&ped)?
///     .then_until(move |_, p| p.go_to(a, Gait::Walk).map(Some), move |_, p| p.position().is_ok_and(|x| x.distance(a) < 1.5))
///     .then_for(3000, |_, p| p.stand_still(None).map(Some))
///     .then(|_, p| p.wander().map(Some))
///     .start();
/// ```
pub struct TaskSequence<'g, 'r> {
    game: &'g Game<'r>,
    ped: Handle,
    steps: Vec<Step>,
    repeat: bool,
    timeout_ms: u64,
}

impl<'g, 'r> TaskSequence<'g, 'r> {
    /// Adds a step that is done when its task is.
    pub fn then(mut self, f: impl FnMut(&Game<'_>, &Ped<'_>) -> Result<Option<Task>> + 'static) -> Self {
        self.steps.push(Step {
            start: Box::new(f),
            until: None,
            for_ms: None,
        });
        self
    }
    /// Adds a step that is done when its task is or when `done` holds (checked about every
    /// 250 ms), e.g. the ped is close enough to where it was sent.
    pub fn then_until(
        mut self,
        f: impl FnMut(&Game<'_>, &Ped<'_>) -> Result<Option<Task>> + 'static,
        done: impl FnMut(&Game<'_>, &Ped<'_>) -> bool + 'static,
    ) -> Self {
        self.steps.push(Step {
            start: Box::new(f),
            until: Some(Box::new(done)),
            for_ms: None,
        });
        self
    }
    /// Adds a step that is done after `ms` (or earlier, when its task is done).
    pub fn then_for(mut self, ms: u64, f: impl FnMut(&Game<'_>, &Ped<'_>) -> Result<Option<Task>> + 'static) -> Self {
        self.steps.push(Step {
            start: Box::new(f),
            until: None,
            for_ms: Some(ms),
        });
        self
    }
    /// Starts over from the first step after the last one (until the ped is gone or
    /// [`Game::cancel`] is called with the id [`TaskSequence::start`] returned).
    pub fn repeat(mut self, on: bool) -> Self {
        self.repeat = on;
        self
    }
    /// Gives up on a step that isn't done after `ms` and moves on (default: no limit).
    pub fn step_timeout(mut self, ms: u64) -> Self {
        self.timeout_ms = ms;
        self
    }

    /// Starts the sequence; it then runs from VIper's timers (checked about every 250 ms).
    pub fn start(self) -> crate::TaskId {
        let TaskSequence {
            game,
            ped,
            mut steps,
            repeat,
            timeout_ms,
        } = self;
        let mut i = 0usize;
        // (index of the running step, its task, when it started)
        let mut current: Option<(usize, Option<Task>, u64)> = None;
        game.every(250, move |g| {
            let Some(p) = g.ped_from_handle(ped) else {
                return Ok(Flow::Stop);
            };
            let now = g.now_ms();
            if let Some((k, task, since)) = current {
                let age = now.saturating_sub(since);
                let step = &mut steps[k];
                // A fresh task reads Done until the game takes it over on its next AI update;
                // give it a moment before believing that.
                let task_done = task.map_or(true, |t| age >= 500 && t.status(g).is_done());
                let cond = step.until.as_mut().is_some_and(|c| c(g, &p));
                let timed = step.for_ms.is_some_and(|ms| age >= ms) || (timeout_ms > 0 && age >= timeout_ms);
                if !(task_done || cond || timed) {
                    return Ok(Flow::Continue);
                }
                current = None;
            }
            if i >= steps.len() {
                if repeat && !steps.is_empty() {
                    i = 0;
                } else {
                    return Ok(Flow::Stop);
                }
            }
            let k = i;
            i += 1;
            let task = (steps[k].start)(g, &p)?;
            current = Some((k, task, now));
            Ok(Flow::Continue)
        })
    }
}

impl<'r> Game<'r> {
    /// A [`TaskSequence`] for `ped`.
    pub fn task_sequence<'g>(&'g self, ped: &Ped<'_>) -> Result<TaskSequence<'g, 'r>> {
        Ok(TaskSequence {
            game: self,
            ped: ped.handle()?,
            steps: Vec::new(),
            repeat: false,
            timeout_ms: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_values() {
        assert_eq!(TaskStatus::from_raw(0), TaskStatus::Waiting);
        assert_eq!(TaskStatus::from_raw(1), TaskStatus::Running);
        assert_eq!(TaskStatus::from_raw(2), TaskStatus::Paused);
        assert_eq!(TaskStatus::from_raw(7), TaskStatus::Done);
        assert_eq!(TaskStatus::from_raw(4), TaskStatus::Other(4));
        assert!(TaskStatus::Paused.is_active() && !TaskStatus::Done.is_active());
    }

    #[test]
    fn gaits_and_durations() {
        assert_eq!(Gait::Run.blend_ratio(), 2.0);
        assert_eq!(Gait::Blend(9.0).blend_ratio(), 3.0);
        assert_eq!(ms(None).unwrap(), -1);
        assert_eq!(ms(Some(1500)).unwrap(), 1500);
        assert!(ms(Some(0)).is_err());
        assert_eq!(ms(Some(u32::MAX)).unwrap(), i32::MAX);
    }
}
