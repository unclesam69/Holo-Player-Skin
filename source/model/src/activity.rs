//! What a character is doing, read from its task tree, and the same thing given to another one.
//!
//! A ped's primary task tree has six priority slots. Slot 3 holds what a script told it to do (a
//! club script's dance is a clip task there, type 1), slot 5 its default behaviour (an activity
//! spot's chain 123 -> 116 -> 113 -> 114 -> 1 for someone dancing, smoking or sitting at a scenario
//! point, a do-nothing task 33 for someone a script parked, the wander task for a passer-by). Slots
//! 0-2 are short reactions to events and are left alone.
//!
//! Every game task can copy itself (its vtable's `+0x20`, the same clone the game uses: a new task
//! from the task pool with the same clip, point, flags and target), so the new character gets a
//! copy of each of the original's slot 3-5 tasks at the same priority, set the way the game's own
//! "give task" path sets them (at an activity spot: the clip the spot plays, see [`copy`]). Checked in the IDB for the gun parent (18), the clip task (1), the
//! activity-spot task (123) and do-nothing (33).
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use viper::Ped;
use viper_rt::engine::{entity_id, gun, plausible, rd};
use viper_rt::layout::game::{self as g, task_tree as tt};
use viper_rt::link::game_addr;

/// The slots copied: script (3), the one between, default (5).
const COPIED_SLOTS: core::ops::RangeInclusive<usize> = 3..=5;
/// A task's vtable slot of `Clone() -> task` (0 when the pool is full).
const VT_CLONE: usize = 0x20;
/// Subtasks: count (`i32`) and pointers.
const CHILD_COUNT: usize = 0x68;
const CHILDREN: usize = 0x20;
/// Task types: a clip a script plays, the activity-spot chain, a ped held at a spot.
pub const TYPE_CLIP: u32 = 1;
pub const TYPE_AT_SPOT: u32 = 114;
pub const TYPE_USE_SPOT: u32 = 123;
pub const TYPE_SPOT_ROOT: u32 = 119;

fn task_type(t: usize) -> u32 {
    // SAFETY: callers pass a plausible task pointer from a live tree.
    unsafe { rd::<u32>(t + tt::TASK_WORD) & 0x7FF }
}

/// The ped's primary task tree (0 if none), when the game's code is the build this knows.
fn tree(ped: &Ped<'_>) -> usize {
    if !gun::supported() {
        return 0;
    }
    let p = ped.entity().address();
    if !plausible(p) {
        return 0;
    }
    // SAFETY: a live ped (from a handle this frame); the intelligence lookup is the game's own,
    // its bytes checked by `gun::supported`.
    unsafe {
        let intel_of: extern "C" fn(u32) -> usize = core::mem::transmute(game_addr(g::PED_INTELLIGENCE.rva));
        let intel = intel_of(entity_id(p));
        if !plausible(intel) {
            return 0;
        }
        let t = rd::<usize>(intel + tt::INTEL_TREE);
        if plausible(t) {
            t
        } else {
            0
        }
    }
}

fn intelligence(ped: &Ped<'_>) -> usize {
    // SAFETY: as in `tree`.
    unsafe {
        let intel_of: extern "C" fn(u32) -> usize = core::mem::transmute(game_addr(g::PED_INTELLIGENCE.rva));
        intel_of(entity_id(ped.entity().address()))
    }
}

/// The root task of each slot (0: empty).
pub fn roots(ped: &Ped<'_>) -> [usize; tt::SLOT_COUNT] {
    let mut out = [0; tt::SLOT_COUNT];
    let t = tree(ped);
    if t == 0 {
        return out;
    }
    for (s, o) in out.iter_mut().enumerate() {
        // SAFETY: the slot array of a live tree.
        let task = unsafe { rd::<usize>(t + tt::SLOTS + 8 * s) };
        if plausible(task) {
            *o = task;
        }
    }
    out
}

/// The active slot (-1: none).
pub fn active_slot(ped: &Ped<'_>) -> i32 {
    let t = tree(ped);
    if t == 0 {
        return -1;
    }
    // SAFETY: a live tree.
    unsafe { rd::<i32>(t + tt::ACTIVE_SLOT) }
}

/// A task and its first subtasks, as type ids (`123>116>113>114>1`).
fn chain(t: usize, out: &mut Vec<u32>) {
    let mut t = t;
    for _ in 0..8 {
        out.push(task_type(t));
        // SAFETY: a live task's subtask array.
        let n = unsafe { rd::<i32>(t + CHILD_COUNT) };
        if n <= 0 {
            break;
        }
        let c = unsafe { rd::<usize>(t + CHILDREN) };
        if !plausible(c) || c == t {
            break;
        }
        t = c;
    }
}

/// What a character is doing: per slot 3-5 its task chain.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Activity {
    /// `(slot, task types root first)`.
    pub slots: Vec<(usize, Vec<u32>)>,
    pub active: i32,
}

impl Activity {
    pub fn of(ped: &Ped<'_>) -> Self {
        let r = roots(ped);
        let mut slots = Vec::new();
        for s in COPIED_SLOTS {
            if r[s] != 0 {
                let mut c = Vec::new();
                chain(r[s], &mut c);
                slots.push((s, c));
            }
        }
        Activity { slots, active: active_slot(ped) }
    }

    /// The root types per slot, what a copy has to match.
    pub fn root_types(&self) -> Vec<(usize, u32)> {
        self.slots.iter().filter_map(|(s, c)| c.first().map(|t| (*s, *t))).collect()
    }

    /// Something to keep doing in place: a script's task (a dance, a pose, a wait), or an
    /// activity spot (scenario point) in the default slot.
    pub fn is_activity(&self) -> bool {
        self.slots.iter().any(|(s, c)| {
            *s == tt::PRIORITY_SCRIPT as usize
                || c.iter().any(|&t| matches!(t, TYPE_AT_SPOT | TYPE_USE_SPOT | TYPE_SPOT_ROOT))
        })
    }

    /// Script-held: the original has a script task (a club script's dancer): the script keeps it.
    pub fn has_script_task(&self) -> bool {
        self.slots.iter().any(|(s, _)| *s == tt::PRIORITY_SCRIPT as usize)
    }

    pub fn describe(&self) -> String {
        let mut s = String::new();
        for (slot, c) in &self.slots {
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(&format!("[{slot}]"));
            for (i, t) in c.iter().enumerate() {
                if i > 0 {
                    s.push('>');
                }
                s.push_str(&format!("{t}"));
            }
        }
        if s.is_empty() {
            s.push_str("none");
        }
        s
    }
}

/// The clip a clip task (type 1) plays: its reference-counted clip handle (`+0x4C0`), which a
/// copy shares. Two characters with the same one play the same clip.
pub fn clip_ref(ped: &Ped<'_>) -> usize {
    let r = roots(ped);
    let mut found = 0;
    for s in COPIED_SLOTS {
        if r[s] == 0 {
            continue;
        }
        let mut t = r[s];
        for _ in 0..8 {
            if task_type(t) == TYPE_CLIP {
                // SAFETY: a live clip task.
                found = unsafe { rd::<usize>(t + 0x4C0) };
                break;
            }
            let n = unsafe { rd::<i32>(t + CHILD_COUNT) };
            let c = if n > 0 { unsafe { rd::<usize>(t + CHILDREN) } } else { 0 };
            if !plausible(c) || c == t {
                break;
            }
            t = c;
        }
        if found != 0 {
            break;
        }
    }
    found
}

/// Gives `to` a copy of each of `from`'s slot 3-5 tasks, at the same priority. Returns the
/// `(slot, type)` pairs given; an error when nothing could be (unknown game build, no tree, the
/// task pool full).
///
/// At an activity spot (the default slot's chain reaches 114) the copy is the clip the spot plays
/// (the chain's clip task, type 1), not the spot's own task: a copy of that one starts over and
/// looks for a spot again (measured: the new character milled about), and a spot refuses many
/// models (Jason, Lucia). The clip plays on any of them, from where the original stood.
pub fn copy(from: &Ped<'_>, to: &Ped<'_>) -> Result<Vec<(usize, u32)>, &'static str> {
    let r = roots(from);
    let mut c = Vec::new();
    if r[5] != 0 {
        chain(r[5], &mut c);
    }
    let prefer = (c.contains(&TYPE_AT_SPOT) && c.contains(&TYPE_CLIP)).then_some(TYPE_CLIP);
    copy_as(from, to, prefer)
}

/// The task of `prefer` type in `t`'s chain (the first subtask of each level), else `t`.
fn pick_in_chain(t: usize, prefer: Option<u32>) -> usize {
    let Some(want) = prefer else { return t };
    let mut c = t;
    for _ in 0..8 {
        if task_type(c) == want {
            return c;
        }
        // SAFETY: a live task's subtask array.
        let n = unsafe { rd::<i32>(c + CHILD_COUNT) };
        let k = if n > 0 { unsafe { rd::<usize>(c + CHILDREN) } } else { 0 };
        if !plausible(k) || k == c {
            break;
        }
        c = k;
    }
    t
}

/// As [`copy`], with the default slot's task taken from its chain at type `prefer` when it has one.
pub fn copy_as(from: &Ped<'_>, to: &Ped<'_>, prefer: Option<u32>) -> Result<Vec<(usize, u32)>, &'static str> {
    let (src, dst) = (tree(from), tree(to));
    if src == 0 || dst == 0 {
        return Err("no task tree (or an unknown game build)");
    }
    // Only the two SetTask implementations the gun task path knows (`gun::supported` checked
    // their bytes).
    // SAFETY: a live tree's vtable.
    let set = unsafe { rd::<usize>(rd::<usize>(dst) + tt::VT_SET_TASK) };
    if set != game_addr(g::TASK_TREE_SET_TASK.rva) && set != game_addr(g::PED_TASK_TREE_SET_TASK.rva) {
        return Err("unknown task tree");
    }
    if gun::world_busy() {
        return Err("busy");
    }
    let intel = intelligence(to);
    let r = roots(from);
    let mut given = Vec::new();
    // Lowest priority first, so the one that ends up active is set last.
    for s in COPIED_SLOTS.rev() {
        let t = if s == 5 { pick_in_chain(r[s], prefer) } else { r[s] };
        if t == 0 {
            continue;
        }
        let ty = task_type(t);
        // SAFETY: the task's own clone (vtable +0x20); it allocates from the task pool and
        // copy-constructs, as the game does when it hands a task on.
        let copy = unsafe {
            let vt = rd::<usize>(t);
            if !plausible(vt) {
                continue;
            }
            let f: extern "C" fn(usize) -> usize = core::mem::transmute(rd::<usize>(vt + VT_CLONE));
            f(t)
        };
        if !plausible(copy) {
            continue;
        }
        if task_type(copy) != ty {
            // Not the clone we expected: leave it (never give an unknown object as a task).
            viper::log!("model-replacement: task {ty} copied as {} ; not given", task_type(copy));
            continue;
        }
        // SAFETY: SetTask(tree, task, priority) of a known implementation; the tree owns the task.
        unsafe {
            let f: extern "C" fn(usize, usize, u32) = core::mem::transmute(set);
            f(dst, copy, s as u32);
        }
        given.push((s, ty));
    }
    if given.is_empty() {
        return Err("no task to copy");
    }
    // Kick the intelligence so the change is picked up this frame, as CLEAR_PED_TASKS does.
    if plausible(intel) {
        // SAFETY: the intelligence's sub-object and its vtable slot, as the gun task path does.
        unsafe {
            let obj = intel + tt::INTEL_KICK;
            let vt = rd::<usize>(obj);
            if plausible(vt) {
                let f: extern "C" fn(usize) = core::mem::transmute(rd::<usize>(vt + tt::VT_KICK));
                f(obj);
            }
        }
    }
    Ok(given)
}

/// Takes the script slot's task off `ped` (the walk-off this mod gave a hidden original), as the
/// game's tree does when a slot is cleared.
pub fn clear_script_task(ped: &Ped<'_>) -> bool {
    let t = tree(ped);
    if t == 0 || gun::world_busy() {
        return false;
    }
    // SAFETY: TaskTree_ClearSlot(tree, slot) of a live tree (its bytes checked by `gun::supported`).
    unsafe {
        let f: extern "C" fn(usize, i32) = core::mem::transmute(game_addr(g::TASK_TREE_CLEAR_SLOT.rva));
        f(t, tt::PRIORITY_SCRIPT as i32);
    }
    true
}
