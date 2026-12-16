//! A gun task for any ped, built and set the way the game's own command does it.
//!
//! `SET_PED_SHOOTS_AT_COORD` only steers a gun task the ped already has. The script command that
//! gives one goes through the event system, and on script-spawned peds the event is never
//! accepted, so the task never starts (and giving it again and again uses up a game pool). This
//! module builds the gun parent task (type 18, whose subtask is CTaskGun) and sets it straight into
//! the ped's task tree at the script priority, as the event system would on accepting it.
//!
//! These are raw calls: the `viper` SDK (`Ped::hold_gun_task`, `Ped::aim_at`, `Ped::fire_at`)
//! wraps them with liveness checks and a per-ped retry limit. Each function checks the bytes of
//! every game function it calls first, so a launcher whose patcher predates these sites still
//! can't call into a build they weren't checked against.

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};

use viper_layout::game::{self as g, task_tree as tt};
use viper_layout::Site;

use crate::engine::{entity_id, plausible, rd, Block};
use crate::link::game_addr;

/// Every game function this module calls.
///
/// Not [`g::WORLD_UPDATE_GRAPH_READ`]: other mods detour the function it sits in, so its bytes in
/// memory can differ on the right build. Its data address is this build's, which these sites
/// identify; the patcher checks that site in the file.
const SITES: [Site; 12] = [
    g::PED_INTELLIGENCE,
    g::TASK_FIND_ACTIVE_OF_TYPE,
    g::TASK18_PARAMS_DEFAULTS,
    g::TASK18_CTOR,
    g::TASK_POOL_READ,
    g::TASK_POOL_HOOK,
    g::TASK_TREE_SET_TASK,
    g::TASK_TREE_CLEAR_SLOT,
    g::GUN_SET_CONTROLLER_TYPE,
    g::CWEAPON_FIRE_FROM_ARGS,
    g::EQUIP_SLOTS_GET_CWEAPON,
    g::EQUIP_COMPONENT,
];

/// 0 = not checked yet, 1 = all match, 2 = one differs.
static CHECKED: AtomicU8 = AtomicU8::new(0);

/// Whether the game's bytes match every site this module calls (checked once).
pub fn supported() -> bool {
    match CHECKED.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let ok = SITES.iter().all(|s| {
                // SAFETY: inside the game image (RVAs of the supported build, a few bytes each).
                let have = unsafe { core::slice::from_raw_parts(game_addr(s.rva) as *const u8, s.bytes.len()) };
                have == s.bytes
            });
            CHECKED.store(if ok { 1 } else { 2 }, Ordering::Relaxed);
            ok
        }
    }
}

/// Why a gun task wasn't given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GiveError {
    /// The game's code differs from what this was written for.
    Unsupported,
    /// The ped has no intelligence component or task tree (dead, being deleted).
    NoTaskTree,
    /// The task tree isn't the kind this knows how to set a task into.
    UnknownTree,
    /// The shared task pool has no free slot.
    PoolFull,
}

/// The ped's intelligence component (0 if none).
///
/// # Safety
/// `ped` must be a live `CPed`; [`supported`] must be true.
unsafe fn intelligence(ped: usize) -> usize {
    game_fn!(g::PED_INTELLIGENCE, fn(u32) -> usize)(entity_id(ped))
}

/// The active task of type `ty` in the ped's primary task tree (0 if none).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn active_task(ped: usize, ty: u32) -> usize {
    if !supported() {
        return 0;
    }
    let intel = intelligence(ped);
    if intel == 0 {
        return 0;
    }
    let tree = rd::<usize>(intel + tt::INTEL_TREE);
    if !plausible(tree) {
        return 0;
    }
    game_fn!(g::TASK_FIND_ACTIVE_OF_TYPE, fn(usize, u32) -> usize)(tree, ty)
}

/// The ped's running CTaskGun (0 if none): what `SET_PED_SHOOTS_AT_COORD` steers.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn gun_task(ped: usize) -> usize {
    active_task(ped, tt::TYPE_GUN)
}

/// The ped's gun parent task (0 if none). It builds CTaskGun on its first update, so a just-given
/// one shows here before [`gun_task`] does.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn gun_parent(ped: usize) -> usize {
    active_task(ped, tt::TYPE_GUN_PARENT)
}

/// Kicks the intelligence so the tree change is picked up this frame, as `CLEAR_PED_TASKS` does.
unsafe fn kick(intel: usize) -> bool {
    let obj = intel + tt::INTEL_KICK;
    let vt = rd::<usize>(obj);
    if !plausible(vt) {
        return false;
    }
    let f: extern "C" fn(usize) = core::mem::transmute(rd::<usize>(vt + tt::VT_KICK));
    f(obj);
    true
}

/// Pops one slot from the shared task pool, as the game's inline allocator does (0 when full).
unsafe fn pool_alloc() -> usize {
    let pool = rd::<usize>(game_addr(g::TASK_POOL));
    if !plausible(pool) {
        return 0;
    }
    let head = &*((pool + tt::POOL_FREE_HEAD) as *const AtomicU64);
    let next = rd::<usize>(pool + tt::POOL_NEXT);
    if !plausible(next) {
        return 0;
    }
    let idx = loop {
        let h = head.load(Ordering::Acquire);
        let i = h as u32;
        if i == tt::POOL_FULL {
            return 0;
        }
        let n = rd::<u32>(next + 4 * i as usize) & 0x1FFFF;
        if head
            .compare_exchange(h, (h & 0xFFFF_FFFF_0000_0000) | n as u64, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            break i;
        }
    };
    (*((pool + tt::POOL_COUNT) as *const AtomicU32)).fetch_add(1, Ordering::AcqRel);
    let used = rd::<u32>(pool + tt::POOL_USED_BITS);
    (*((next + 4 * idx as usize) as *const AtomicU32)).fetch_or(used, Ordering::AcqRel);
    let mem = rd::<usize>(pool + tt::POOL_STORAGE) + idx as usize * rd::<u32>(pool + tt::POOL_STRIDE) as usize;
    if rd::<u64>(pool + tt::POOL_HOOK_FLAG) != 0 {
        game_fn!(g::TASK_POOL_HOOK, fn(usize, usize))(pool, mem);
    }
    mem
}

/// Gives the ped a gun parent task at the script priority and returns it. A gun parent already in
/// the secondary tree (the engine's "hold the gun" one) would make the new one quit at once, so it
/// is cleared first, with the primary tree's response slots 1-2, as the event path does.
///
/// Call it once and check [`gun_task`] on the next frames: each call takes a slot from a shared
/// game pool, so never call it in a loop for a task that doesn't start.
///
/// # Safety
/// `ped` must be a live `CPed` holding a gun; inside the hook, on the game thread.
pub unsafe fn give_gun_parent(ped: usize) -> Result<usize, GiveError> {
    if !supported() {
        return Err(GiveError::Unsupported);
    }
    let intel = intelligence(ped);
    if intel == 0 {
        return Err(GiveError::NoTaskTree);
    }
    let tree = rd::<usize>(intel + tt::INTEL_TREE);
    let tvt = if plausible(tree) { rd::<usize>(tree) } else { 0 };
    let set_task = if plausible(tvt) { rd::<usize>(tvt + tt::VT_SET_TASK) } else { 0 };
    if set_task == 0 {
        return Err(GiveError::NoTaskTree);
    }
    // Only the two known SetTask implementations (the ped tree's override checks the second's bytes too).
    let ped_set = g::PED_TASK_TREE_SET_TASK;
    let ped_set_ok =
        set_task == game_addr(ped_set.rva) && core::slice::from_raw_parts(set_task as *const u8, ped_set.bytes.len()) == ped_set.bytes;
    if set_task != game_addr(g::TASK_TREE_SET_TASK.rva) && !ped_set_ok {
        return Err(GiveError::UnknownTree);
    }
    if !plausible(rd::<usize>(intel + tt::INTEL_KICK)) {
        return Err(GiveError::NoTaskTree);
    }
    let find = game_fn!(g::TASK_FIND_ACTIVE_OF_TYPE, fn(usize, u32) -> usize);
    let clear = game_fn!(g::TASK_TREE_CLEAR_SLOT, fn(usize, i32));
    let sec = rd::<usize>(intel + tt::INTEL_TREE_2);
    if plausible(sec) && find(sec, tt::TYPE_GUN_PARENT) != 0 {
        let s = rd::<i32>(sec + tt::ACTIVE_SLOT);
        if (0..tt::SLOT_COUNT as i32).contains(&s) {
            clear(sec, s);
        }
    }
    clear(tree, 1);
    clear(tree, 2);
    let mut params = Block::<{ tt::GUN_PARAMS_SIZE }>::new();
    game_fn!(g::TASK18_PARAMS_DEFAULTS, fn(*mut u8))(params.ptr());
    let mem = pool_alloc();
    if mem == 0 {
        return Err(GiveError::PoolFull);
    }
    game_fn!(g::TASK18_CTOR, fn(usize, *const u8))(mem, params.ptr());
    let set: extern "C" fn(usize, usize, u32) = core::mem::transmute(set_task);
    set(tree, mem, tt::PRIORITY_SCRIPT);
    kick(intel);
    Ok(mem)
}

/// Ends the ped's aim: every task-tree slot whose task is the gun parent or CTaskGun is cleared
/// (`CLEAR_PED_TASKS` leaves a gun parent set straight into the tree). Returns the slots cleared.
///
/// # Safety
/// `ped` must be a live `CPed`; inside the hook, on the game thread.
pub unsafe fn end_gun_tasks(ped: usize) -> usize {
    if !supported() {
        return 0;
    }
    let intel = intelligence(ped);
    if intel == 0 {
        return 0;
    }
    let clear = game_fn!(g::TASK_TREE_CLEAR_SLOT, fn(usize, i32));
    let mut n = 0;
    for off in [tt::INTEL_TREE, tt::INTEL_TREE_2] {
        let tree = rd::<usize>(intel + off);
        if !plausible(tree) {
            continue;
        }
        for s in 0..tt::SLOT_COUNT {
            let t = rd::<usize>(tree + tt::SLOTS + 8 * s);
            if !plausible(t) {
                continue;
            }
            let ty = rd::<u32>(t + tt::TASK_WORD) & 0x7FF;
            if ty == tt::TYPE_GUN_PARENT || ty == tt::TYPE_GUN {
                clear(tree, s as i32);
                n += 1;
            }
        }
    }
    if n > 0 {
        kick(intel);
    }
    n
}

/// Switches a CTaskGun between aiming (`fire == false`) and firing.
///
/// # Safety
/// `gun` must be a live CTaskGun ([`gun_task`]).
pub unsafe fn set_trigger(gun: usize, fire: bool) {
    if supported() {
        game_fn!(g::GUN_SET_CONTROLLER_TYPE, fn(usize, u32))(gun, if fire { 2 } else { 1 });
    }
}

/// Whether the world-update graph has worker jobs in flight. World-mutating calls made from the
/// hook while it runs race those jobs (a shot fired then once crashed a physics probe job on a car
/// being destroyed), so [`fire_round`] waits for a call where it doesn't.
pub fn world_busy() -> bool {
    if !supported() {
        return true;
    }
    // SAFETY: the game's static pointer in the build `supported` identified.
    unsafe {
        let graph = rd::<usize>(game_addr(g::WORLD_UPDATE_GRAPH));
        plausible(graph) && rd::<u8>(graph + g::WORLD_UPDATE_GRAPH_RUNNING) != 0
    }
}

/// Why [`fire_round`] didn't fire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FireError {
    /// The game's code differs from what this was written for.
    Unsupported,
    /// The world-update graph is running ([`world_busy`]): try again on a later call.
    Busy,
    /// The ped has no weapon object in its right hand.
    NoWeapon,
    /// The weapon declined (empty, reloading, ...).
    Refused,
}

/// Fires one round from the ped's right-hand weapon at `target`, the way the player's gun task
/// does (args as captured from a player's shot): no AI decides whether to pull the trigger.
///
/// # Safety
/// `ped` must be a live `CPed`; inside the hook, on the game thread.
pub unsafe fn fire_round(ped: usize, target: crate::math::Vec3) -> Result<(), FireError> {
    #[repr(C, align(16))]
    struct Buf([u8; 0x200]);
    #[repr(C, align(16))]
    struct F4([f32; 4]);
    if !supported() {
        return Err(FireError::Unsupported);
    }
    if world_busy() {
        return Err(FireError::Busy);
    }
    let wm = crate::engine::weapon_manager(ped);
    let w = if wm != 0 {
        game_fn!(g::EQUIP_SLOTS_GET_CWEAPON, fn(usize, u32) -> usize)(wm + g::WEAPON_MGR_EQUIP_SLOTS, 0)
    } else {
        0
    };
    if !plausible(w) {
        return Err(FireError::NoWeapon);
    }
    let eq = game_fn!(g::EQUIP_COMPONENT, fn(u32) -> usize)(entity_id(ped));
    let rec = if eq != 0 { rd::<usize>(eq + g::EQUIP_CURRENT_RIGHT) } else { 0 };
    let obj_handle = if plausible(rec) { rd::<u32>(rec + 0x18) } else { 0x1FFFF };
    let tgt = F4([target.x, target.y, target.z, 0.0]);
    let mut a = Buf([0u8; 0x200]);
    let mut w32 = |off: usize, v: u32| a.0[off..off + 4].copy_from_slice(&v.to_le_bytes());
    w32(0x24, 1.0f32.to_bits());
    w32(0x28, (-1.0f32).to_bits());
    w32(0x30, 0xFFFF_FFFF);
    w32(0x34, 0x3C80_80EE);
    w32(0x38, 0xFFFF_FFFF);
    w32(0x3C, 0xFFFF_FFFF);
    w32(0x48, 0x4200_0002);
    w32(0x4C, 1);
    w32(0xA0, obj_handle);
    w32(0xA4, 0xFFFF_0013);
    w32(0xC4, 0xFFFF_FFFF);
    w32(0xC8, 0xFFFF_FFFF);
    w32(0xCC, 1);
    w32(0xD0, 0xFFFF_FFFF);
    w32(0xD4, 0x003F_FFFF);
    w32(0xD8, 4);
    w32(0xDC, 0xC200_0001);
    w32(0xE8, (-1.0f32).to_bits());
    w32(0xEC, 250.5f32.to_bits());
    w32(0xF0, 0xFF7F_FFFF);
    w32(0xF8, 1.0f32.to_bits());
    w32(0xFC, (-1.0f32).to_bits());
    a.0[0x50..0x58].copy_from_slice(&(ped as u64).to_le_bytes());
    a.0[0x78..0x80].copy_from_slice(&(&tgt as *const F4 as u64).to_le_bytes());
    let mut out = Buf([0u8; 0x200]);
    let r = game_fn!(g::CWEAPON_FIRE_FROM_ARGS, fn(usize, *mut Buf, *mut Buf, u32) -> u64)(w, &mut a, &mut out, 0);
    if r & 0xFF != 0 {
        Ok(())
    } else {
        Err(FireError::Refused)
    }
}
