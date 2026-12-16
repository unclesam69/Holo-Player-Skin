//! The game's 32-slot fire pool and fire-starting script commands.
//!
//! The game has no script commands to query or remove fires; instead, fires live in a fixed
//! 32-slot static array at [`viper_layout::game::FIRE_POOL`]. Starting a fire goes through the
//! verified script command handlers; querying and extinguishing read/write the pool directly.
//! Extinguishing sets a slot's duration to `0.0` so the game's own fire update clears
//! `ACTIVE` through its normal exit path on the next tick.

use alloc::vec::Vec;

use viper_layout::game::{self as g, fire_slot as fs};

use crate::command::{self, Args, Handle};
use crate::engine::{rd, wr};
use crate::link::game_addr;
use crate::math::Vec3;

/// One slot of the 32-slot fire pool.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub index: u8,
    pub entity_handle: u32,
    pub position: Vec3,
    pub duration: f32,
    pub elapsed: f32,
    pub attached: bool,
    pub active: bool,
    pub grounded: bool,
    pub probe_done: bool,
}

fn slot_addr(index: usize) -> usize {
    game_addr(g::FIRE_POOL) + index * fs::STRIDE
}

/// Reads one slot from raw bytes of length `>= fs::STRIDE`.
#[cfg(test)]
fn decode_slot(index: usize, bytes: &[u8]) -> Slot {
    let rd_u32 = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
    let rd_f32 = |o: usize| f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
    Slot {
        index: index as u8,
        entity_handle: rd_u32(fs::ENTITY_HANDLE),
        position: Vec3::new(rd_f32(fs::POSITION), rd_f32(fs::POSITION + 4), rd_f32(fs::POSITION + 8)),
        duration: rd_f32(fs::DURATION),
        elapsed: rd_f32(fs::ELAPSED),
        attached: bytes[fs::ATTACHED] != 0,
        active: bytes[fs::ACTIVE] != 0,
        grounded: bytes[fs::GROUNDED] != 0,
        probe_done: bytes[fs::PROBE_DONE] != 0,
    }
}

/// Reads all 32 slots from the live fire pool.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn all_slots() -> [Slot; fs::COUNT] {
    let mut out = [Slot {
        index: 0,
        entity_handle: 0,
        position: Vec3::ZERO,
        duration: 0.0,
        elapsed: 0.0,
        attached: false,
        active: false,
        grounded: false,
        probe_done: false,
    }; fs::COUNT];
    for (i, slot) in out.iter_mut().enumerate() {
        let base = slot_addr(i);
        *slot = Slot {
            index: i as u8,
            entity_handle: rd::<u32>(base + fs::ENTITY_HANDLE),
            position: Vec3::new(
                rd::<f32>(base + fs::POSITION),
                rd::<f32>(base + fs::POSITION + 4),
                rd::<f32>(base + fs::POSITION + 8),
            ),
            duration: rd::<f32>(base + fs::DURATION),
            elapsed: rd::<f32>(base + fs::ELAPSED),
            attached: rd::<u8>(base + fs::ATTACHED) != 0,
            active: rd::<u8>(base + fs::ACTIVE) != 0,
            grounded: rd::<u8>(base + fs::GROUNDED) != 0,
            probe_done: rd::<u8>(base + fs::PROBE_DONE) != 0,
        };
    }
    out
}

/// Every currently active fire slot.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn active_slots() -> Vec<Slot> {
    all_slots().into_iter().filter(|s| s.active).collect()
}

/// Starts a world fire at `pos` with the game's default randomised tuning.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn start_world(pos: Vec3) {
    let mut a = Args::new();
    a.vec3(pos);
    command::call(&g::START_WORLD_FIRE, &a, 0);
}

/// Starts a 20 s world fire at `pos` with explicit size/intensity floats and flag.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn start_world_ex(pos: Vec3, a_val: f32, b_val: f32, c_val: f32, flag: bool) {
    let mut a = Args::new();
    // Slots 0-1: vec3; 2: a; 3: b; 4: c; 5-6: unused; 7: bool.
    a.vec3(pos).f32(a_val).f32(b_val).f32(c_val).u64(0).u64(0).bool(flag);
    command::call(&g::START_WORLD_FIRE_EX, &a, 0);
}

/// Starts a forced fire on the ped named by `handle`.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn start_ped(handle: Handle) {
    let mut a = Args::new();
    a.handle(handle);
    command::call(&g::START_PED_FIRE, &a, 0);
}

/// Starts a 20 s attached fire on the ped named by `handle`.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn start_ped_ex(handle: Handle, a_val: f32, b_val: f32, c_val: f32, bone_hash: u32) {
    let mut a = Args::new();
    a.handle(handle).f32(a_val).f32(b_val).f32(c_val).u32(bone_hash);
    command::call(&g::START_PED_FIRE_EX, &a, 0);
}

fn dist_sq(a: Vec3, b: Vec3) -> f32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    dx * dx + dy * dy + dz * dz
}

fn count_in_slots(slots: &[Slot], center: Vec3, radius: f32) -> usize {
    let r2 = radius * radius;
    slots.iter().filter(|s| s.active && dist_sq(s.position, center) <= r2).count()
}

fn closest_in_slots(slots: &[Slot], center: Vec3, radius: f32) -> Option<Vec3> {
    let r2 = radius * radius;
    let mut best: Option<(f32, Vec3)> = None;
    for s in slots.iter().filter(|s| s.active) {
        let d2 = dist_sq(s.position, center);
        if d2 <= r2 && best.is_none_or(|(b, _)| d2 < b) {
            best = Some((d2, s.position));
        }
    }
    best.map(|(_, p)| p)
}

fn handle_on_fire_in_slots(slots: &[Slot], entity_handle: u32) -> bool {
    entity_handle != fs::WORLD_ENTITY && slots.iter().any(|s| s.active && s.entity_handle == entity_handle)
}

/// Number of active fires within `radius` metres of `center`.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn count_in_range(center: Vec3, radius: f32) -> usize {
    count_in_slots(&all_slots(), center, radius)
}

/// Position of the closest active fire within `radius` metres of `center`.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn closest(center: Vec3, radius: f32) -> Option<Vec3> {
    closest_in_slots(&all_slots(), center, radius)
}

/// Whether any active fire slot is attached to `entity_handle` (as returned by `Pool::raw_handle_of`).
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn is_handle_on_fire(entity_handle: u32) -> bool {
    handle_on_fire_in_slots(&all_slots(), entity_handle)
}

/// Marks one active slot expired by setting its duration to `0.0` so the next update clears it.
unsafe fn expire_slot(index: usize) {
    wr::<f32>(slot_addr(index) + fs::DURATION, 0.0);
}

/// Extinguishes every active fire within `radius` metres of `center`. Returns how many were marked.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn extinguish_in_range(center: Vec3, radius: f32) -> usize {
    let r2 = radius * radius;
    let mut n = 0;
    for s in all_slots() {
        if s.active && dist_sq(s.position, center) <= r2 {
            expire_slot(s.index as usize);
            n += 1;
        }
    }
    n
}

/// Extinguishes every active fire on `entity_handle`. Returns how many were marked.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn extinguish_handle(entity_handle: u32) -> usize {
    if entity_handle == fs::WORLD_ENTITY {
        return 0;
    }
    let mut n = 0;
    for s in all_slots() {
        if s.active && s.entity_handle == entity_handle {
            expire_slot(s.index as usize);
            n += 1;
        }
    }
    n
}

/// Extinguishes one active slot by index. Returns whether it was active.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn extinguish_slot(index: usize) -> bool {
    if index >= fs::COUNT {
        return false;
    }
    let base = slot_addr(index);
    if rd::<u8>(base + fs::ACTIVE) == 0 {
        return false;
    }
    expire_slot(index);
    true
}

/// Extinguishes all active fires in the pool. Returns how many were marked.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn extinguish_all() -> usize {
    let mut n = 0;
    for s in all_slots() {
        if s.active {
            expire_slot(s.index as usize);
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_raw_slot(handle: u32, pos: Vec3, dur: f32, elapsed: f32, attached: bool, active: bool) -> [u8; fs::STRIDE] {
        let mut b = [0u8; fs::STRIDE];
        b[fs::ENTITY_HANDLE..fs::ENTITY_HANDLE + 4].copy_from_slice(&handle.to_le_bytes());
        b[fs::POSITION..fs::POSITION + 4].copy_from_slice(&pos.x.to_le_bytes());
        b[fs::POSITION + 4..fs::POSITION + 8].copy_from_slice(&pos.y.to_le_bytes());
        b[fs::POSITION + 8..fs::POSITION + 12].copy_from_slice(&pos.z.to_le_bytes());
        b[fs::DURATION..fs::DURATION + 4].copy_from_slice(&dur.to_le_bytes());
        b[fs::ELAPSED..fs::ELAPSED + 4].copy_from_slice(&elapsed.to_le_bytes());
        b[fs::ATTACHED] = attached as u8;
        b[fs::ACTIVE] = active as u8;
        b
    }

    #[test]
    fn decode_and_query_slots() {
        let s0 = decode_slot(0, &make_raw_slot(fs::WORLD_ENTITY, Vec3::new(10.0, 0.0, 0.0), 15.0, 1.0, false, true));
        let s1 = decode_slot(1, &make_raw_slot(0x8002_0005, Vec3::new(3.0, 4.0, 0.0), 20.0, 0.5, true, true));
        let s2 = decode_slot(2, &make_raw_slot(0x8002_0009, Vec3::new(1.0, 0.0, 0.0), 20.0, 25.0, true, false));
        let slots = [s0, s1, s2];

        assert_eq!(count_in_slots(&slots, Vec3::ZERO, 6.0), 1);
        assert_eq!(count_in_slots(&slots, Vec3::ZERO, 10.0), 2);
        assert_eq!(closest_in_slots(&slots, Vec3::ZERO, 20.0), Some(Vec3::new(3.0, 4.0, 0.0)));
        assert_eq!(closest_in_slots(&slots, Vec3::ZERO, 2.0), None);
        assert!(handle_on_fire_in_slots(&slots, 0x8002_0005));
        assert!(!handle_on_fire_in_slots(&slots, 0x8002_0009), "inactive slot");
        assert!(!handle_on_fire_in_slots(&slots, fs::WORLD_ENTITY), "world sentinel is not an entity");
    }
}
