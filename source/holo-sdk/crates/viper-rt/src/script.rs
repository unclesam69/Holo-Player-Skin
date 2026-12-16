//! The game's running scripts and their statics ("globals").
//!
//! Each script thread owns one block of statics; every module the script links has its statics as
//! a section of that block. A script thread runs as a job on any worker thread, so a value can
//! change between two reads; 4-byte aligned reads and writes are atomic. The block is freed when
//! the thread is killed, so every access re-checks the thread (same slot, same id, still running,
//! same block) before and after touching it.

use alloc::vec::Vec;

use viper_layout::game::{self as g, script_thread as st};

use crate::engine::{plausible, rd};
use crate::link::game_addr;

/// The most slots looked at.
const MAX_THREADS: usize = 1024;

/// A running script thread, as found by [`threads`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thread {
    /// Slot index in the thread table.
    pub slot: u16,
    pub id: u32,
    pub name_hash: u32,
    ptr: usize,
}

/// A thread's statics block, if it is still the thread `t` and running.
fn statics(t: &Thread) -> Option<(usize, usize)> {
    // SAFETY: the table global is pinned by a verified site; each pointer is checked before use.
    unsafe {
        let n = rd::<u16>(game_addr(g::SCRIPT_THREAD_COUNT)) as usize;
        let table = rd::<usize>(game_addr(g::SCRIPT_THREADS));
        if (t.slot as usize) >= n.min(MAX_THREADS) || !plausible(table) {
            return None;
        }
        let p = rd::<usize>(table + 8 * t.slot as usize);
        if p != t.ptr || !plausible(p) || rd::<u32>(p + st::ID) != t.id || !st::STATE_LIVE.contains(&rd::<u8>(p + st::STATE)) {
            return None;
        }
        let base = rd::<usize>(p + st::STATICS);
        let prog = rd::<usize>(p + st::PROGRAM);
        if !plausible(base) || !plausible(prog) {
            return None;
        }
        let len = rd::<u32>(prog + st::PROGRAM_STATICS_SIZE) as usize;
        (len > 0 && len < 64 << 20).then_some((base, len))
    }
}

/// Every running script thread.
pub fn threads() -> Vec<Thread> {
    let mut out = Vec::new();
    // SAFETY: as in `statics`.
    unsafe {
        let n = rd::<u16>(game_addr(g::SCRIPT_THREAD_COUNT)) as usize;
        let table = rd::<usize>(game_addr(g::SCRIPT_THREADS));
        if !plausible(table) {
            return out;
        }
        for i in 0..n.min(MAX_THREADS) {
            let p = rd::<usize>(table + 8 * i);
            if !plausible(p) {
                continue;
            }
            let id = rd::<u32>(p + st::ID);
            if id == 0 || !st::STATE_LIVE.contains(&rd::<u8>(p + st::STATE)) {
                continue;
            }
            out.push(Thread {
                slot: i as u16,
                id,
                name_hash: rd::<u32>(p + st::NAME_HASH),
                ptr: p,
            });
        }
    }
    out
}

/// The size of a thread's statics block in bytes (`None` if it is gone).
pub fn statics_len(t: &Thread) -> Option<usize> {
    statics(t).map(|(_, l)| l)
}

/// Bounds and alignment check for an access of `size` bytes at `offset` in a block of `len`.
pub fn in_bounds(offset: usize, size: usize, len: usize) -> bool {
    offset.checked_add(size).is_some_and(|e| e <= len) && offset % size.min(8) == 0
}

/// Reads a `T` (4 or 8 bytes, aligned) at `offset` in the thread's statics. `None` if the thread
/// is gone (before or after the read) or the offset is out of the block.
pub fn read<T: Copy>(t: &Thread, offset: usize) -> Option<T> {
    let size = core::mem::size_of::<T>();
    let (base, len) = statics(t)?;
    if !in_bounds(offset, size, len) {
        return None;
    }
    // SAFETY: inside the live block (checked just above).
    let v = unsafe { rd::<T>(base + offset) };
    // The thread may have been killed during the read: then the value is stale, drop it.
    (statics(t) == Some((base, len))).then_some(v)
}

/// Writes a `T` at `offset` in the thread's statics. Returns whether it was written.
pub fn write<T: Copy>(t: &Thread, offset: usize, v: T) -> bool {
    let size = core::mem::size_of::<T>();
    let Some((base, len)) = statics(t) else { return false };
    if !in_bounds(offset, size, len) {
        return false;
    }
    // SAFETY: inside the live block.
    unsafe { core::ptr::write_volatile((base + offset) as *mut T, v) };
    true
}

/// Result of applying or removing the mission fail-screen skip-checkpoint bytecode patch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipPatchStatus {
    /// Bytes were updated in memory.
    Applied,
    /// Bytes were already in the requested state.
    AlreadySet,
    /// One or more target script modules are not currently loaded (e.g. not in a mission).
    NotLoaded,
    /// Surrounding bytecode did not match this build; nothing was written.
    Mismatch,
}

/// Mission-flow controller module (builds the fail screen's settings).
const MOD_CONTROLLER: u32 = 0xB63F_E7D7;
/// Shared fail-screen UI module (builds the fail screen's buttons from those settings).
const MOD_FAIL_UI: u32 = 0xBAB1_B2FB;

struct BytePatch {
    module: u32,
    off: usize,
    ctx: &'static [u8],
    at: usize,
    new: &'static [u8],
}

const SKIP_PATCHES: &[BytePatch] = &[
    // Controller 0x18CA3: JZ8 +0x11 over `flags |= 2` (offer Skip) -> JZ8 +1 (always fall through).
    BytePatch {
        module: MOD_CONTROLLER,
        off: 0x18CA3,
        ctx: &[0x57, 0x14, 0x47, 0xFE, 0xDD, 0x0B, 0xE5, 0xD3, 0x20, 0xA6, 0x30, 0x9F, 0xAE, 0xE0, 0x35],
        at: 8,
        new: &[0x20, 0xA6, 0xE0],
    },
    // Fail UI 0x2CB4: Skip button flag mask PUSH_2 -> PUSH_0 (always show Skip Checkpoint (X),
    // leaving Retry/Restart/Quit intact).
    BytePatch {
        module: MOD_FAIL_UI,
        off: 0x2CB4,
        ctx: &[0xAB, 0x9D, 0x4F, 0xBC, 0x59, 0xC6, 0xAD, 0x00, 0x57, 0x14, 0xA0, 0x87, 0x39, 0xA0],
        at: 8,
        new: &[0xDD, 0x0B],
    },
];

/// Every program reachable from the running script threads (their own and imported modules).
fn programs() -> Vec<usize> {
    let mut progs = Vec::new();
    // SAFETY: pointers are validated with `plausible` before dereferencing.
    unsafe {
        for t in threads() {
            let p = rd::<usize>(t.ptr + st::PROGRAM);
            if plausible(p) && !progs.contains(&p) {
                progs.push(p);
            }
        }
        let mut i = 0;
        while i < progs.len() && progs.len() < 400 {
            let p = progs[i];
            i += 1;
            let ni = rd::<u32>(p + st::PROGRAM_IMPORT_COUNT) as usize;
            let it = rd::<usize>(p + st::PROGRAM_IMPORTS);
            if ni == 0 || ni > 1000 || !plausible(it) {
                continue;
            }
            for k in 0..ni {
                let m = rd::<usize>(it + st::PROGRAM_IMPORT_STRIDE * k);
                if plausible(m) && !progs.contains(&m) {
                    progs.push(m);
                }
            }
        }
    }
    progs
}

/// The bytecode buffer and length of the loaded script module with `hash`.
fn module_code(hash: u32) -> Option<(usize, usize)> {
    for p in programs() {
        // SAFETY: `p` came from `programs()` after `plausible` checks.
        unsafe {
            if rd::<u32>(p + st::PROGRAM_HASH) != hash {
                continue;
            }
            let code = rd::<usize>(p + st::PROGRAM_CODE);
            let len = rd::<u32>(p + st::PROGRAM_CODE_LEN) as usize;
            if plausible(code) && len > 0 && len < 32 << 20 {
                return Some((code, len));
            }
        }
    }
    None
}

/// Checks a patch window against `buf`: `Some(false)` = original, `Some(true)` = patched,
/// `None` = unknown bytes or out of bounds.
fn check_patch(buf: &[u8], p: &BytePatch) -> Option<bool> {
    let start = p.off.checked_sub(p.at)?;
    let end = start.checked_add(p.ctx.len())?;
    let cur = buf.get(start..end)?;
    let n = p.new.len();
    if cur[..p.at] != p.ctx[..p.at] || cur[p.at + n..] != p.ctx[p.at + n..] {
        return None;
    }
    if cur[p.at..p.at + n] == p.ctx[p.at..p.at + n] {
        Some(false)
    } else if &cur[p.at..p.at + n] == p.new {
        Some(true)
    } else {
        None
    }
}

/// Enables or disables the in-memory script patch that always offers "Skip Checkpoint (X)" on the
/// mission fail screen. Script modules reload when a checkpoint restarts, so callers that want the
/// toggle to stay active should re-apply periodically.
pub fn set_always_offer_skip_checkpoint(on: bool) -> SkipPatchStatus {
    let mut plan: Vec<(usize, &BytePatch, bool)> = Vec::new();
    for p in SKIP_PATCHES {
        let Some((code, len)) = module_code(p.module) else {
            return SkipPatchStatus::NotLoaded;
        };
        // SAFETY: `code..code+len` is the live module's bytecode buffer validated by `module_code`.
        let buf = unsafe { core::slice::from_raw_parts(code as *const u8, len) };
        let Some(is_patched) = check_patch(buf, p) else {
            return SkipPatchStatus::Mismatch;
        };
        plan.push((code, p, is_patched));
    }
    if plan.iter().all(|&(_, _, is_patched)| is_patched == on) {
        return SkipPatchStatus::AlreadySet;
    }
    for (code, p, is_patched) in plan {
        if is_patched == on {
            continue;
        }
        let bytes: &[u8] = if on { p.new } else { &p.ctx[p.at..p.at + p.new.len()] };
        for (i, &b) in bytes.iter().enumerate() {
            // SAFETY: checked in bounds and verified against `ctx` above; script bytecode is writable.
            unsafe { core::ptr::write_volatile((code + p.off + i) as *mut u8, b) };
        }
    }
    SkipPatchStatus::Applied
}

/// Result of arming the one-shot mission-skip patch in `ctl` (`0xB63F_E7D7`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipMissionStatus {
    /// Armed at the given bytecode base address; caller must disarm & restore after a short delay.
    Armed(usize),
    /// Already armed on the current controller module.
    AlreadyArmed,
    /// The mission-flow controller module is not currently loaded.
    NotInMission,
    /// Bytecode at `ctl+0x1FF47` did not match this build; nothing was written.
    Mismatch,
}

/// In `MOD_CONTROLLER` (`0xB63F_E7D7`), `0x1FF30` is the mission controller's per-frame tick
/// (returning `-2` / RUNNING). At `0x1FF47`, `JCC8_163 -> 0x1FF86` jumps over the cold fail-screen
/// branch (`0x1FF4A..0x1FF85`) during normal gameplay. We write a 22-byte payload into the cold
/// region `0x1FF4A` that invokes `ctl+0x20055(local0, 1, 0, 0xFD05B310)` (the game's own
/// mission-pass & cleanup routine, which calls `MissionManager::PassMission` via `slot 0x0D`) and
/// jumps to `0x1FFBF`, then atomically flip the single displacement byte at `0x1FF49` (`0x94` ->
/// `0xE0`, i.e. `-> 0x1FF4A`).
const SKIP_MISSION_JCC_OFF: usize = 0x1FF47;
const SKIP_MISSION_PAYLOAD_OFF: usize = 0x1FF4A;
const SKIP_MISSION_ORIG_25: [u8; 25] = [
    0xD7, 0x32, 0x94,
    0x19, 0xB7, 0xB2, 0xC9, 0xC5, 0xF1, 0xB1, 0xB3, 0x11, 0x46, 0xB9, 0xD3, 0xC1, 0x20, 0xA6, 0x44,
    0x1F, 0xCD, 0x45, 0xFC, 0x46, 0x99,
];
const SKIP_MISSION_JCC_ARM: u8 = 0xE0;
const SKIP_MISSION_PAYLOAD: [u8; 22] = [
    0x19, 0xB7, 0x1A, 0x90, 0xDD, 0x0B, 0xF6, 0xC2, 0xD5, 0x0B, 0x5E, 0x67,
    0xB1, 0xB3, 0x85, 0x1D, 0xA7, 0x7C, 0xC1, 0x69, 0x19, 0x65,
];

/// Checks whether `buf` at `SKIP_MISSION_JCC_OFF` is original (`Some(false)`), armed (`Some(true)`),
/// or unknown/out-of-bounds (`None`).
fn check_skip_mission(buf: &[u8]) -> Option<bool> {
    let cur = buf.get(SKIP_MISSION_JCC_OFF..SKIP_MISSION_JCC_OFF + SKIP_MISSION_ORIG_25.len())?;
    if cur == SKIP_MISSION_ORIG_25 {
        Some(false)
    } else if cur[..2] == SKIP_MISSION_ORIG_25[..2]
        && (cur[2] == SKIP_MISSION_JCC_ARM || cur[2] == SKIP_MISSION_ORIG_25[2])
        && cur[3..] == SKIP_MISSION_PAYLOAD
    {
        Some(true)
    } else {
        None
    }
}

/// Arms the one-shot mission-pass patch on the currently loaded mission controller.
pub fn arm_skip_mission() -> SkipMissionStatus {
    let Some((code, len)) = module_code(MOD_CONTROLLER) else {
        return SkipMissionStatus::NotInMission;
    };
    // SAFETY: `code..code+len` is the live controller module's bytecode buffer.
    let buf = unsafe { core::slice::from_raw_parts(code as *const u8, len) };
    match check_skip_mission(buf) {
        None => return SkipMissionStatus::Mismatch,
        Some(true) => return SkipMissionStatus::AlreadyArmed,
        Some(false) => {}
    }
    // 1. Write the 22-byte payload into the cold region (0x1FF4A) while 0x1FF47 still jumps over it.
    for (i, &b) in SKIP_MISSION_PAYLOAD.iter().enumerate() {
        // SAFETY: in bounds and verified against `SKIP_MISSION_ORIG_25`; script bytecode is writable.
        unsafe { core::ptr::write_volatile((code + SKIP_MISSION_PAYLOAD_OFF + i) as *mut u8, b) };
    }
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    // 2. Atomically arm the 1-byte JCC8_163 displacement at 0x1FF49 -> 0x1FF4A.
    // SAFETY: single-byte volatile write into verified live bytecode.
    unsafe { core::ptr::write_volatile((code + SKIP_MISSION_JCC_OFF + 2) as *mut u8, SKIP_MISSION_JCC_ARM) };
    SkipMissionStatus::Armed(code)
}

/// Atomically disarms the `0x1FF49` jump back to `0x1FF86`, if the same controller buffer is still
/// loaded. Safe no-op if the mission already ended and unloaded `code`.
pub fn disarm_skip_mission(expected_code: usize) -> bool {
    let Some((code, len)) = module_code(MOD_CONTROLLER) else {
        return false;
    };
    if code != expected_code || len < SKIP_MISSION_JCC_OFF + SKIP_MISSION_ORIG_25.len() {
        return false;
    }
    // SAFETY: same live module buffer, single-byte atomic restore.
    unsafe { core::ptr::write_volatile((code + SKIP_MISSION_JCC_OFF + 2) as *mut u8, SKIP_MISSION_ORIG_25[2]) };
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    true
}

/// Restores the 22-byte cold payload at `0x1FF4A` after [`disarm_skip_mission`], if the same
/// controller buffer is still loaded.
pub fn restore_skip_mission(expected_code: usize) {
    let Some((code, len)) = module_code(MOD_CONTROLLER) else {
        return;
    };
    if code != expected_code || len < SKIP_MISSION_JCC_OFF + SKIP_MISSION_ORIG_25.len() {
        return;
    }
    for (i, &b) in SKIP_MISSION_ORIG_25[3..].iter().enumerate() {
        // SAFETY: same live module buffer, already disarmed so 0x1FF47 jumps over 0x1FF4A.
        unsafe { core::ptr::write_volatile((code + SKIP_MISSION_PAYLOAD_OFF + i) as *mut u8, b) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds() {
        assert!(in_bounds(0, 4, 4));
        assert!(in_bounds(8, 8, 16));
        assert!(!in_bounds(4, 8, 8), "past the end");
        assert!(!in_bounds(2, 4, 16), "unaligned");
        assert!(!in_bounds(usize::MAX - 1, 4, 16), "overflow");
    }

    #[test]
    fn check_skip_patch_windows() {
        let p = &SKIP_PATCHES[0];
        let mut buf = alloc::vec![0u8; p.off + 16];
        buf[p.off - p.at..p.off - p.at + p.ctx.len()].copy_from_slice(p.ctx);
        assert_eq!(check_patch(&buf, p), Some(false));
        buf[p.off..p.off + p.new.len()].copy_from_slice(p.new);
        assert_eq!(check_patch(&buf, p), Some(true));
        buf[p.off - 1] ^= 0xFF;
        assert_eq!(check_patch(&buf, p), None);
        assert_eq!(check_patch(&buf[..p.off], p), None);
    }

    #[test]
    fn check_skip_mission_window() {
        let mut buf = alloc::vec![0u8; SKIP_MISSION_JCC_OFF + SKIP_MISSION_ORIG_25.len() + 8];
        buf[SKIP_MISSION_JCC_OFF..SKIP_MISSION_JCC_OFF + SKIP_MISSION_ORIG_25.len()]
            .copy_from_slice(&SKIP_MISSION_ORIG_25);
        assert_eq!(check_skip_mission(&buf), Some(false));
        buf[SKIP_MISSION_PAYLOAD_OFF..SKIP_MISSION_PAYLOAD_OFF + SKIP_MISSION_PAYLOAD.len()]
            .copy_from_slice(&SKIP_MISSION_PAYLOAD);
        buf[SKIP_MISSION_JCC_OFF + 2] = SKIP_MISSION_JCC_ARM;
        assert_eq!(check_skip_mission(&buf), Some(true));
        buf[SKIP_MISSION_JCC_OFF] ^= 0xFF;
        assert_eq!(check_skip_mission(&buf), None);
        assert_eq!(check_skip_mission(&buf[..SKIP_MISSION_JCC_OFF]), None);
    }
}

// --- Running as a script -----------------------------------------------------------------------

/// The id of the script the calling thread runs as now (0: none), as the game reads it
/// ([`viper_layout::game::CURRENT_SCRIPT_READ`]).
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn current() -> Option<u32> {
    let f: extern "C" fn(*mut u32) -> u32 = core::mem::transmute(game_addr(g::CURRENT_SCRIPT_READ.rva));
    let mut id = 0u32;
    f(&mut id);
    (id != 0).then_some(id)
}

/// Runs `f` as script `t`: the game's commands called inside see `t` as the running script (what
/// they create or register belongs to it), exactly as when the game runs one script's command on
/// behalf of another: [`viper_layout::game::PUSH_SCRIPT_CONTEXT`] binds the calling OS thread's
/// own pooled script context to `t`, [`viper_layout::game::POP_SCRIPT_CONTEXT`] undoes it. The
/// script's own state is not touched. Runs in the game's script job channel
/// ([`viper_layout::game::JOB_CHANNEL_ENTER`]) and holds the script commands' lock meanwhile, so none of the
/// script's own commands runs at the same time. `None` (and `f` not run) if `t` no longer runs.
///
/// # Safety
/// Inside the hook, in a verified game; `f` must not keep the lock long (no waiting inside).
pub unsafe fn run_as<R>(t: &Thread, f: impl FnOnce() -> R) -> Option<R> {
    use viper_layout::game::script_context as sc;
    let lock = game_addr(g::SCRIPT_LOCK);
    let enter: extern "C" fn(usize) = core::mem::transmute(game_addr(g::LOCK_ENTER.rva));
    let leave: extern "C" fn(usize) = core::mem::transmute(game_addr(g::LOCK_LEAVE.rva));
    let push: extern "C" fn(usize, usize, *mut u8, bool, u32) = core::mem::transmute(game_addr(g::PUSH_SCRIPT_CONTEXT.rva));
    let pop: extern "C" fn(*mut u8) = core::mem::transmute(game_addr(g::POP_SCRIPT_CONTEXT.rva));
    let channel_enter: extern "C" fn(*mut u32, u32) -> *mut u32 = core::mem::transmute(game_addr(g::JOB_CHANNEL_ENTER.rva));
    let channel_leave: extern "C" fn(*mut u32) = core::mem::transmute(game_addr(g::JOB_CHANNEL_LEAVE.rva));
    // As the game does: the script job channel first (script code needs its object), then the
    // commands' lock, then the context.
    let mut guard = [0u32; 4];
    channel_enter(guard.as_mut_ptr(), g::SCRIPT_JOB_CHANNEL);
    enter(lock);
    // Re-check under the lock: the same live thread in the same slot.
    if statics(t).is_none() {
        leave(lock);
        channel_leave(guard.as_mut_ptr());
        return None;
    }
    #[repr(C, align(16))]
    struct Saved([u8; sc::SAVED_SIZE]);
    let mut saved = Saved([0; sc::SAVED_SIZE]);
    saved.0[sc::SAVED_ACTIVE] = 1;
    push(t.ptr, 0, saved.0.as_mut_ptr(), true, 0);
    let r = f();
    pop(saved.0.as_mut_ptr());
    leave(lock);
    channel_leave(guard.as_mut_ptr());
    Some(r)
}
