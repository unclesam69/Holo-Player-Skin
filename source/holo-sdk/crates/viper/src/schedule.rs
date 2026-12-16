//! Timers and multi-step tasks inside actions.
//!
//! Mod code runs only when the game calls its cheat-input handler, a few times
//! to a few dozen times a second. So a timer set for `ms` runs on the first such call at or after
//! that time: expect up to a few hundred milliseconds of lateness, never earliness. Everything a
//! timer does runs on VIper's home thread, like an action, with its own [`Game`].
//!
//! * [`Game::after`]: run once, later.
//! * [`Game::every`]: run repeatedly until it returns [`Flow::Stop`] or is cancelled.
//! * [`Game::when`]: wait for a condition, with a timeout.
//! * [`Game::sequence`]: a list of steps (do, wait, wait-until) run one after the other.
//! * [`Game::cancel`]: stops a pending one.
//!
//! A step that returns [`Error::ModelStreaming`](crate::Error) is run again on the next call
//! (until `viper.model_wait_ms`); any other error is logged and ends the task.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::game::State;
use crate::{Error, Game, Result};

/// The log, except in host tests (which have no game to log through).
macro_rules! slog {
    ($($t:tt)*) => {{
        #[cfg(not(test))]
        crate::log!($($t)*);
        #[cfg(test)]
        let _ = ::core::format_args!($($t)*);
    }};
}

/// Identifies a scheduled task, for [`Game::cancel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(u64);

/// What a repeating task wants next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// Run again after the period.
    Continue,
    /// Done.
    Stop,
}

/// What a job wants after one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    Done,
    /// Run again at this time (ms).
    At(u64),
}

pub(crate) trait Job {
    fn run(&mut self, g: &Game<'_>, now: u64) -> Next;
}

struct Task {
    id: TaskId,
    due: u64,
    job: Box<dyn Job>,
}

/// The pending tasks. Lives in the runtime's `State`.
#[derive(Default)]
pub(crate) struct Scheduler {
    next_id: u64,
    tasks: Vec<Task>,
    /// Tasks taken out to run: ids cancelled meanwhile.
    cancelled: Vec<TaskId>,
    running: Vec<TaskId>,
    /// Model-streaming retries give up after this long (ms); 0 = default.
    pub(crate) model_wait_ms: u64,
}

/// How long a step waiting for a model is retried, when the runtime didn't set it.
const DEFAULT_MODEL_WAIT_MS: u64 = 8000;

impl Scheduler {
    pub(crate) fn add(&mut self, due: u64, job: Box<dyn Job>) -> TaskId {
        self.next_id += 1;
        let id = TaskId(self.next_id);
        self.tasks.push(Task { id, due, job });
        id
    }

    pub(crate) fn cancel(&mut self, id: TaskId) -> bool {
        if let Some(i) = self.tasks.iter().position(|t| t.id == id) {
            self.tasks.swap_remove(i);
            return true;
        }
        if self.running.contains(&id) && !self.cancelled.contains(&id) {
            self.cancelled.push(id);
            return true;
        }
        false
    }

    pub(crate) fn len(&self) -> usize {
        self.tasks.len() + self.running.len()
    }

    fn model_wait(&self) -> u64 {
        if self.model_wait_ms == 0 {
            DEFAULT_MODEL_WAIT_MS
        } else {
            self.model_wait_ms
        }
    }

    /// Takes the tasks due at `now`, oldest due first.
    fn take_due(&mut self, now: u64) -> Vec<Task> {
        let mut due = Vec::new();
        let mut i = 0;
        while i < self.tasks.len() {
            if self.tasks[i].due <= now {
                due.push(self.tasks.swap_remove(i));
            } else {
                i += 1;
            }
        }
        due.sort_by_key(|t| (t.due, t.id));
        self.running = due.iter().map(|t| t.id).collect();
        due
    }

    fn put_back(&mut self, t: Task, next: Next) {
        self.running.retain(|&r| r != t.id);
        if let Some(i) = self.cancelled.iter().position(|&c| c == t.id) {
            self.cancelled.swap_remove(i);
            return;
        }
        if let Next::At(due) = next {
            self.tasks.push(Task { due, ..t });
        }
    }
}

/// Runs every task due at `now`, once each. Tasks added while running wait for the next call (so a
/// task that reschedules itself at once can't stall the game).
pub(crate) fn run_due(state: &RefCell<State>, now: u64) {
    let due = state.borrow_mut().scheduler.take_due(now);
    for mut t in due {
        if state.borrow().scheduler.cancelled.contains(&t.id) {
            state.borrow_mut().scheduler.put_back(t, Next::Done);
            continue;
        }
        let g = Game::new(state, now);
        let next = t.job.run(&g, now);
        state.borrow_mut().scheduler.put_back(t, next);
    }
}

/// Outcome of one step's attempt, shared by every task kind.
fn settle(r: Result<()>, now: u64, since: u64, wait: u64, what: &str) -> Option<bool> {
    match r {
        Ok(()) => Some(true),
        Err(Error::ModelStreaming) if now.saturating_sub(since) < wait => None,
        Err(Error::ModelStreaming) => {
            slog!("{what} failed: {}", Error::ModelNotLoaded);
            Some(false)
        }
        Err(e) => {
            slog!("{what} failed: {e}");
            Some(false)
        }
    }
}

/// How soon a step waiting for a model is tried again.
const RETRY_MS: u64 = 1;

struct Once<F> {
    f: Option<F>,
    since: Option<u64>,
    wait: u64,
}

impl<F: FnMut(&Game<'_>) -> Result<()>> Job for Once<F> {
    fn run(&mut self, g: &Game<'_>, now: u64) -> Next {
        let since = *self.since.get_or_insert(now);
        let Some(f) = &mut self.f else { return Next::Done };
        match settle(f(g), now, since, self.wait, "timer") {
            None => Next::At(now + RETRY_MS),
            Some(_) => Next::Done,
        }
    }
}

struct Every<F> {
    f: F,
    period: u64,
}

impl<F: FnMut(&Game<'_>) -> Result<Flow>> Job for Every<F> {
    fn run(&mut self, g: &Game<'_>, now: u64) -> Next {
        match (self.f)(g) {
            Ok(Flow::Continue) => {
                // Never more often than the period: the next run counts from this one.
                Next::At(now + self.period)
            }
            Ok(Flow::Stop) => Next::Done,
            Err(e) => {
                slog!("repeating timer stopped: {e}");
                Next::Done
            }
        }
    }
}

/// Polls a condition until it holds or the timeout passes, then runs `then(g, held)`.
struct When<C, T> {
    cond: C,
    then: Option<T>,
    deadline: u64,
    poll: u64,
}

impl<C, T> Job for When<C, T>
where
    C: FnMut(&Game<'_>) -> bool,
    T: FnOnce(&Game<'_>, bool) -> Result<()>,
{
    fn run(&mut self, g: &Game<'_>, now: u64) -> Next {
        let held = (self.cond)(g);
        if !held && now < self.deadline {
            return Next::At(now + self.poll);
        }
        if let Some(t) = self.then.take() {
            if let Err(e) = t(g, held) {
                slog!("wait-until step failed: {e}");
            }
        }
        Next::Done
    }
}

type StepFn = Box<dyn FnMut(&Game<'_>) -> Result<()>>;
type CondFn = Box<dyn FnMut(&Game<'_>) -> bool>;

enum Step {
    Do(StepFn),
    Wait(u64),
    Until { cond: CondFn, timeout: u64, fail: bool },
}

/// A list of steps run one after the other, from [`Game::sequence`]. Nothing runs until
/// [`Sequence::start`].
///
/// ```ignore
/// g.sequence("parade")
///     .then(|g| { g.notify("3")?; Ok(()) })
///     .wait(1000)
///     .then(|g| { g.notify("go")?; Ok(()) })
///     .until(5000, |g| g.player().map_or(false, |p| p.vehicle().ok().flatten().is_some()))
///     .then(|g| g.notify("in a car"))
///     .start();
/// ```
pub struct Sequence<'g, 'r> {
    game: &'g Game<'r>,
    name: &'static str,
    steps: VecDeque<Step>,
}

impl<'g, 'r> Sequence<'g, 'r> {
    pub(crate) fn new(game: &'g Game<'r>, name: &'static str) -> Self {
        Self {
            game,
            name,
            steps: VecDeque::new(),
        }
    }

    /// Runs `f`. An error ends the sequence (logged), except [`Error::ModelStreaming`], which
    /// runs the step again on the next call.
    pub fn then(mut self, f: impl FnMut(&Game<'_>) -> Result<()> + 'static) -> Self {
        self.steps.push_back(Step::Do(Box::new(f)));
        self
    }

    /// Waits `ms` milliseconds.
    pub fn wait(mut self, ms: u64) -> Self {
        self.steps.push_back(Step::Wait(ms));
        self
    }

    /// Waits until `cond` holds, at most `timeout_ms`; then the sequence goes on either way.
    pub fn until(mut self, timeout_ms: u64, cond: impl FnMut(&Game<'_>) -> bool + 'static) -> Self {
        self.steps.push_back(Step::Until {
            cond: Box::new(cond),
            timeout: timeout_ms,
            fail: false,
        });
        self
    }

    /// Like [`Sequence::until`], but a timeout ends the sequence (logged).
    pub fn require(mut self, timeout_ms: u64, cond: impl FnMut(&Game<'_>) -> bool + 'static) -> Self {
        self.steps.push_back(Step::Until {
            cond: Box::new(cond),
            timeout: timeout_ms,
            fail: true,
        });
        self
    }

    /// Schedules the sequence; its first step runs on the next call.
    pub fn start(self) -> TaskId {
        let mut s = self.game.state().borrow_mut();
        let wait = s.scheduler.model_wait();
        s.scheduler.add(
            self.game.now_ms(),
            Box::new(Running {
                name: self.name,
                steps: self.steps,
                step_since: None,
                wait,
            }),
        )
    }
}

struct Running {
    name: &'static str,
    steps: VecDeque<Step>,
    /// When the current step started.
    step_since: Option<u64>,
    wait: u64,
}

/// How often a wait-until condition is checked: every call.
const POLL_MS: u64 = 1;

impl Job for Running {
    fn run(&mut self, g: &Game<'_>, now: u64) -> Next {
        // Run as many steps as are ready now.
        loop {
            let Some(step) = self.steps.front_mut() else {
                return Next::Done;
            };
            let since = *self.step_since.get_or_insert(now);
            match step {
                Step::Do(f) => {
                    let what = alloc::format!("sequence `{}` step", self.name);
                    match settle(f(g), now, since, self.wait, &what) {
                        None => return Next::At(now + RETRY_MS),
                        Some(false) => return Next::Done,
                        Some(true) => {}
                    }
                }
                Step::Wait(ms) => {
                    if now < since + *ms {
                        return Next::At(since + *ms);
                    }
                }
                Step::Until { cond, timeout, fail } => {
                    if !cond(g) {
                        if now < since + *timeout {
                            return Next::At(now + POLL_MS);
                        }
                        if *fail {
                            slog!("sequence `{}`: a condition did not hold within {timeout} ms; stopped", self.name);
                            return Next::Done;
                        }
                    }
                }
            }
            self.steps.pop_front();
            self.step_since = None;
        }
    }
}

impl<'r> Game<'r> {
    /// Runs `f` once, `ms` milliseconds from now (on the first call at or after that time). If it
    /// returns [`Error::ModelStreaming`] it runs again on the next call, until the model is in or
    /// `viper.model_wait_ms` has passed; that is why it is `FnMut`.
    pub fn after(&self, ms: u64, f: impl FnMut(&Game<'_>) -> Result<()> + 'static) -> TaskId {
        let mut s = self.state().borrow_mut();
        let wait = s.scheduler.model_wait();
        s.scheduler.add(self.now_ms() + ms, Box::new(Once { f: Some(f), since: None, wait }))
    }

    /// Runs `f` about every `ms` milliseconds (first in `ms`), until it returns [`Flow::Stop`] or
    /// an error, or the task is cancelled. Best effort: runs are never closer than `ms`, but each
    /// waits for the next hook call, whose rate depends on the game (from a few to a few dozen a
    /// second, and irregular), so gaps of `ms` plus a few hundred milliseconds are normal.
    pub fn every(&self, ms: u64, f: impl FnMut(&Game<'_>) -> Result<Flow> + 'static) -> TaskId {
        let ms = ms.max(1);
        let due = self.now_ms() + ms;
        self.state().borrow_mut().scheduler.add(due, Box::new(Every { f, period: ms }))
    }

    /// Waits until `cond` holds (checked on every call), at most `timeout_ms`, then runs
    /// `then(g, held)`: `held` is false when it timed out.
    pub fn when(
        &self,
        timeout_ms: u64,
        cond: impl FnMut(&Game<'_>) -> bool + 'static,
        then: impl FnOnce(&Game<'_>, bool) -> Result<()> + 'static,
    ) -> TaskId {
        let now = self.now_ms();
        self.state().borrow_mut().scheduler.add(
            now,
            Box::new(When {
                cond,
                then: Some(then),
                deadline: now + timeout_ms,
                poll: POLL_MS,
            }),
        )
    }

    /// Starts building a sequence of steps; `name` labels it in the log.
    pub fn sequence(&self, name: &'static str) -> Sequence<'_, 'r> {
        Sequence::new(self, name)
    }

    /// Cancels a pending task. Returns whether it was still pending.
    pub fn cancel(&self, id: TaskId) -> bool {
        self.state().borrow_mut().scheduler.cancel(id)
    }

    /// How many tasks are pending.
    pub fn pending_tasks(&self) -> usize {
        self.state().borrow().scheduler.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::rc::Rc;
    use alloc::vec;
    use core::cell::Cell;

    /// Drives the scheduler like the runtime: one `run_due` per call at each time in `calls`.
    fn drive(state: &RefCell<State>, calls: impl IntoIterator<Item = u64>) {
        for now in calls {
            run_due(state, now);
        }
    }

    fn log() -> Rc<RefCell<Vec<(&'static str, u64)>>> {
        Rc::new(RefCell::new(Vec::new()))
    }

    #[test]
    fn after_fires_once_at_or_after_its_time() {
        let state = RefCell::new(State::default());
        let seen = log();
        let s = seen.clone();
        Game::new(&state, 1000).after(250, move |g| {
            s.borrow_mut().push(("a", g.now_ms()));
            Ok(())
        });
        drive(&state, [1000, 1100, 1249, 1300, 1400, 2000]);
        assert_eq!(*seen.borrow(), vec![("a", 1300)], "late, never early, once");
        assert_eq!(state.borrow().scheduler.len(), 0);
    }

    #[test]
    fn every_keeps_its_rhythm_and_stops() {
        let state = RefCell::new(State::default());
        let n = Rc::new(Cell::new(0));
        let at = log();
        let (n2, at2) = (n.clone(), at.clone());
        Game::new(&state, 0).every(100, move |g| {
            n2.set(n2.get() + 1);
            at2.borrow_mut().push(("e", g.now_ms()));
            Ok(if n2.get() == 4 { Flow::Stop } else { Flow::Continue })
        });
        // Calls every 30 ms, with a stall from 210 to 600.
        let calls = (0..=7).map(|i| i * 30).chain([600, 630, 660, 690, 720, 750, 1000, 2000]);
        drive(&state, calls);
        let times: Vec<u64> = at.borrow().iter().map(|&(_, t)| t).collect();
        // 100 -> 120, 220 -> 600 (the stall; no catch-up burst), 700 -> 720.
        assert_eq!(times, vec![120, 600, 720, 1000]);
        assert!(times.windows(2).all(|w| w[1] - w[0] >= 100), "never closer than the period");
        assert_eq!(n.get(), 4);
        assert_eq!(state.borrow().scheduler.len(), 0);
    }

    #[test]
    fn cancel_before_and_during_a_run() {
        let state = RefCell::new(State::default());
        let fired = Rc::new(Cell::new(0));
        let g = Game::new(&state, 0);
        let f = fired.clone();
        let a = g.after(10, move |_| {
            f.set(f.get() + 1);
            Ok(())
        });
        assert!(g.cancel(a));
        assert!(!g.cancel(a), "already gone");
        // A repeating task that cancels itself from inside.
        let id = Rc::new(Cell::new(None));
        let (f, id2) = (fired.clone(), id.clone());
        let e = g.every(10, move |g| {
            f.set(f.get() + 10);
            assert!(g.cancel(id2.get().unwrap()));
            Ok(Flow::Continue)
        });
        id.set(Some(e));
        drive(&state, [0, 10, 20, 30, 40]);
        assert_eq!(fired.get(), 10, "the cancelled one never ran; the other ran once");
        assert_eq!(state.borrow().scheduler.len(), 0);
    }

    #[test]
    fn tasks_added_while_running_wait_for_the_next_call() {
        let state = RefCell::new(State::default());
        let seen = log();
        let s = seen.clone();
        Game::new(&state, 0).after(0, move |g| {
            let s = s.clone();
            g.after(0, move |g| {
                s.borrow_mut().push(("inner", g.now_ms()));
                Ok(())
            });
            Ok(())
        });
        drive(&state, [5]);
        assert!(seen.borrow().is_empty());
        drive(&state, [6]);
        assert_eq!(*seen.borrow(), vec![("inner", 6)]);
    }

    #[test]
    fn model_streaming_is_retried_until_the_wait_runs_out() {
        let state = RefCell::new(State::with_model_wait(100));
        let tries = Rc::new(Cell::new(0));
        let t = tries.clone();
        Game::new(&state, 0).after(0, move |_| {
            t.set(t.get() + 1);
            if t.get() < 3 {
                Err(Error::ModelStreaming)
            } else {
                Ok(())
            }
        });
        drive(&state, [0, 10, 20, 30, 40]);
        assert_eq!(tries.get(), 3, "retried on each call until it worked");
        // One that never streams in gives up after the wait.
        let t = tries.clone();
        Game::new(&state, 1000).after(0, move |_| {
            t.set(t.get() + 1);
            Err(Error::ModelStreaming)
        });
        drive(&state, (0..30).map(|i| 1000 + i * 10));
        assert_eq!(state.borrow().scheduler.len(), 0, "gave up");
        assert!(tries.get() - 3 >= 10 && tries.get() - 3 <= 12, "{}", tries.get());
    }

    #[test]
    fn when_waits_for_a_condition_or_times_out() {
        let state = RefCell::new(State::default());
        let flag = Rc::new(Cell::new(false));
        let out = Rc::new(RefCell::new(Vec::new()));
        let g = Game::new(&state, 0);
        let (f, o) = (flag.clone(), out.clone());
        g.when(1000, move |_| f.get(), move |g, held| {
            o.borrow_mut().push((held, g.now_ms()));
            Ok(())
        });
        let o = out.clone();
        g.when(200, |_| false, move |g, held| {
            o.borrow_mut().push((held, g.now_ms()));
            Ok(())
        });
        drive(&state, [0, 100, 150]);
        flag.set(true);
        drive(&state, [160, 250, 300]);
        assert_eq!(*out.borrow(), vec![(true, 160), (false, 250)]);
    }

    #[test]
    fn a_sequence_runs_its_steps_in_order() {
        let state = RefCell::new(State::default());
        let seen = log();
        let ready = Rc::new(Cell::new(false));
        let (a, b, c, r) = (seen.clone(), seen.clone(), seen.clone(), ready.clone());
        Game::new(&state, 0)
            .sequence("test")
            .then(move |g| {
                a.borrow_mut().push(("one", g.now_ms()));
                Ok(())
            })
            .wait(500)
            .then(move |g| {
                b.borrow_mut().push(("two", g.now_ms()));
                Ok(())
            })
            .until(10_000, move |_| r.get())
            .then(move |g| {
                c.borrow_mut().push(("three", g.now_ms()));
                Ok(())
            })
            .start();
        drive(&state, [0, 100, 400, 520, 600]);
        ready.set(true);
        drive(&state, [700, 800]);
        assert_eq!(*seen.borrow(), vec![("one", 0), ("two", 520), ("three", 700)]);
        assert_eq!(state.borrow().scheduler.len(), 0);
    }

    #[test]
    fn a_failing_step_or_required_condition_ends_the_sequence() {
        let state = RefCell::new(State::default());
        let seen = log();
        let (a, b) = (seen.clone(), seen.clone());
        let g = Game::new(&state, 0);
        g.sequence("fails")
            .then(|_| Err(Error::NotFound))
            .then(move |g| {
                a.borrow_mut().push(("never", g.now_ms()));
                Ok(())
            })
            .start();
        g.sequence("times out")
            .require(100, |_| false)
            .then(move |g| {
                b.borrow_mut().push(("never", g.now_ms()));
                Ok(())
            })
            .start();
        drive(&state, [0, 50, 150, 200]);
        assert!(seen.borrow().is_empty());
        assert_eq!(state.borrow().scheduler.len(), 0);
    }

    #[test]
    fn a_sequence_can_be_cancelled_midway() {
        let state = RefCell::new(State::default());
        let seen = log();
        let s = seen.clone();
        let g = Game::new(&state, 0);
        let id = g
            .sequence("cancelled")
            .wait(100)
            .then(move |g| {
                s.borrow_mut().push(("late", g.now_ms()));
                Ok(())
            })
            .start();
        drive(&state, [0, 50]);
        assert!(Game::new(&state, 60).cancel(id));
        drive(&state, [100, 200]);
        assert!(seen.borrow().is_empty());
    }
}
