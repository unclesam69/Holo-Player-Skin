//! Raw calls into the game, at the addresses in [`viper_layout::game`].
//!
//! Entities are plain addresses here (`usize`); the `viper` SDK wraps them in typed handles that
//! check liveness before every use. Everything in this module must run inside the hook, on the
//! runtime's home thread, of a patched, verified game, which is what makes the `unsafe` blocks sound:
//! the patcher checked the bytes at every address used.

use alloc::boxed::Box;
use alloc::vec::Vec;

use viper_layout::game::{self as g, archetype, entity, inventory as inv, pool, vehicle_params as vp};
use viper_layout::Site;

use crate::link::game_addr;
use crate::math::{self, Vec3};

/// Unaligned read from game memory.
///
/// # Safety
/// `a` must be readable for `size_of::<T>()` bytes.
#[inline]
pub unsafe fn rd<T: Copy>(a: usize) -> T {
    core::ptr::read_unaligned(a as *const T)
}

/// Unaligned write to game memory.
///
/// # Safety
/// `a` must be writable for `size_of::<T>()` bytes.
#[inline]
pub unsafe fn wr<T: Copy>(a: usize, v: T) {
    core::ptr::write_unaligned(a as *mut T, v)
}

/// A pointer that could be a live heap or image object (user space, 8-aligned).
pub fn plausible(p: usize) -> bool {
    (0x1_0000..0x7FFF_FFFF_0000).contains(&p) && p & 7 == 0
}

/// The game function at a verified site, as a typed pointer.
macro_rules! game_fn {
    ($site:expr, fn($($a:ty),*) $(-> $r:ty)?) => {{
        let s: Site = $site;
        debug_assert!(s.is_known());
        // SAFETY: the patcher verified the function's bytes for this build.
        // Also used inside unsafe blocks, where this inner block is redundant.
        #[allow(unused_unsafe)]
        let f = unsafe { core::mem::transmute::<usize, extern "C" fn($($a),*) $(-> $r)?>(game_addr(s.rva)) };
        f
    }};
}

/// A 16-aligned, zeroed scratch block for the game's request structs.
#[repr(C, align(16))]
struct Block<const N: usize>([u8; N]);

impl<const N: usize> Block<N> {
    fn new() -> Self {
        Self([0; N])
    }
    fn put<T: Copy>(&mut self, off: usize, v: T) {
        assert!(off + core::mem::size_of::<T>() <= N);
        unsafe { core::ptr::write_unaligned(self.0.as_mut_ptr().add(off) as *mut T, v) }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

// --- Entities ------------------------------------------------------------------------------------------

/// The local player's `CPed*`, or 0 while there is none (loading, menus).
pub fn local_ped() -> usize {
    unsafe { rd::<usize>(game_addr(g::LOCAL_PLAYER_PED)) }
}

/// An entity's ECS id.
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn entity_id(ent: usize) -> u32 {
    rd::<u32>(ent + entity::ID)
}

/// World position of an entity.
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn position(ent: usize) -> Vec3 {
    let b = ent + entity::POSITION;
    let (x, y, z) = (rd::<f32>(b), rd::<f32>(b + 4), rd::<f32>(b + 8));
    let (cx, cy) = (rd::<i16>(b + 12), rd::<i16>(b + 14));
    Vec3::new(x + entity::POSITION_CELL * cx as f32, y + entity::POSITION_CELL * cy as f32, z)
}

/// Heading of an entity (radians, see [`crate::math`]).
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn heading(ent: usize) -> f32 {
    let f = ent + entity::FORWARD;
    math::heading_of(Vec3::new(rd::<f32>(f), rd::<f32>(f + 4), 0.0))
}

/// The 64-bit model hash of an entity (0 if it has no archetype).
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn model_of(ent: usize) -> u64 {
    let arch = rd::<usize>(ent + entity::ARCHETYPE);
    if arch == 0 {
        0
    } else {
        rd::<u64>(arch + archetype::MODEL_HASH)
    }
}

#[repr(C, align(16))]
struct Float4([f32; 4]);

/// Moves a ped through its own `SetPosition` virtual. `warp` places it without a transition.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn set_ped_position(ped: usize, p: Vec3, warp: bool) {
    let vt = rd::<usize>(ped);
    let f: extern "C" fn(usize, *const Float4, u8, u8, u8) = core::mem::transmute(rd::<usize>(vt + g::VT_SET_POSITION as usize));
    let v = Float4([p.x, p.y, p.z, 0.0]);
    f(ped, &v, 1, 1, warp as u8);
}

/// Moves any entity through its own `SetPosition` virtual, if that virtual is one VIper knows
/// (the base entity's or the vehicles'). Returns `false` (nothing done) otherwise.
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn set_entity_position(ent: usize, p: Vec3, warp: bool) -> bool {
    let slot = rd::<usize>(rd::<usize>(ent) + g::VT_SET_POSITION as usize);
    if slot != game_addr(g::ENTITY_SET_POSITION.rva) && slot != game_addr(g::VEHICLE_SET_POSITION.rva) {
        return false;
    }
    let f: extern "C" fn(usize, *const Float4, u8, u8, u8) = core::mem::transmute(slot);
    let v = Float4([p.x, p.y, p.z, 0.0]);
    f(ent, &v, 1, 1, warp as u8);
    true
}

/// Turns any entity through its own `SetHeading` virtual, if that virtual is one VIper knows.
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn set_entity_heading(ent: usize, h: f32) -> bool {
    let slot = rd::<usize>(rd::<usize>(ent) + g::VT_SET_HEADING as usize);
    let known = [g::ENTITY_SET_HEADING.rva, g::CPED_SET_HEADING, g::CVEHICLE_SET_HEADING.rva];
    if !known.iter().any(|&r| slot == game_addr(r)) {
        return false;
    }
    let f: extern "C" fn(usize, f32) = core::mem::transmute(slot);
    f(ent, h);
    true
}

/// Turns a ped through its own `SetHeading` virtual.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn set_ped_heading(ped: usize, h: f32) {
    let vt = rd::<usize>(ped);
    let f: extern "C" fn(usize, f32) = core::mem::transmute(rd::<usize>(vt + g::VT_SET_HEADING as usize));
    f(ped, h);
}

/// Which entity pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pool {
    Peds,
    Vehicles,
    /// Props and other objects (pickups' objects included).
    Objects,
    /// Static map pieces.
    Buildings,
    /// Vehicle model infos (not entities: slots hold no generation that matters).
    VehicleModels,
}

/// The most slots a pool walk looks at (every pool the game makes is smaller).
const MAX_SLOTS: usize = 1 << 17;

impl Pool {
    fn global(self) -> u32 {
        match self {
            Pool::Peds => g::PED_POOL,
            Pool::Vehicles => g::VEHICLE_POOL,
            Pool::Objects => g::OBJECT_POOL,
            Pool::Buildings => g::BUILDING_POOL,
            Pool::VehicleModels => g::VEHICLE_MODEL_POOL,
        }
    }

    /// The pool holding entities of type `t` ([`g::entity_type`]), if VIper knows it.
    pub fn of_type(t: u8) -> Option<Pool> {
        use g::entity_type as et;
        match t {
            et::PED => Some(Pool::Peds),
            et::VEHICLE => Some(Pool::Vehicles),
            et::OBJECT => Some(Pool::Objects),
            et::BUILDING => Some(Pool::Buildings),
            _ => None,
        }
    }

    /// The pool object's address (0 while the pool doesn't exist).
    pub fn object(self) -> usize {
        // SAFETY: the global is pinned by a verified read site.
        unsafe { rd::<usize>(game_addr(self.global())) }
    }

    /// `(pool object, storage, stride, capacity)` if the pool exists.
    fn parts(self) -> Option<(usize, usize, usize, usize)> {
        unsafe {
            let p = self.object();
            if !plausible(p) {
                return None;
            }
            let storage = rd::<usize>(p + pool::STORAGE);
            let stride = rd::<u32>(p + pool::STRIDE) as usize;
            let cap = rd::<u32>(p + pool::CAPACITY) as usize;
            (plausible(storage) && stride != 0).then_some((p, storage, stride, cap.min(MAX_SLOTS)))
        }
    }

    /// How many slots the pool has (0 while it doesn't exist).
    pub fn capacity(self) -> usize {
        self.parts().map_or(0, |(_, _, _, cap)| cap)
    }

    /// The size of one slot in bytes (0 while the pool doesn't exist).
    pub fn stride(self) -> usize {
        self.parts().map_or(0, |(_, _, stride, _)| stride)
    }

    /// The slot index and generation of a live object, or `None` if `ptr` is not one. Comparing it
    /// with an earlier value tells whether the object is still the same one.
    pub fn slot_of(self, ptr: usize) -> Option<u32> {
        let (p, storage, stride, cap) = self.parts()?;
        if ptr < storage || !(ptr - storage).is_multiple_of(stride) {
            return None;
        }
        let idx = (ptr - storage) / stride;
        if idx >= cap {
            return None;
        }
        unsafe {
            let flags = rd::<usize>(p + pool::FLAGS);
            if flags == 0 {
                return None;
            }
            let f = rd::<u32>(flags + 4 * idx);
            let mask = rd::<u32>(p + pool::LIVE_MASK);
            ((mask & !f) == 0).then_some(idx as u32 | (f & pool::GENERATION_MASK))
        }
    }

    /// The pool handle (`idx | (flags[idx] & 0xFFFE_0000)`) of a live object, as stored in
    /// subsystems like the fire pool.
    pub fn raw_handle_of(self, ptr: usize) -> Option<u32> {
        let (p, storage, stride, cap) = self.parts()?;
        if ptr < storage || !(ptr - storage).is_multiple_of(stride) {
            return None;
        }
        let idx = (ptr - storage) / stride;
        if idx >= cap {
            return None;
        }
        unsafe {
            let flags = rd::<usize>(p + pool::FLAGS);
            if flags == 0 {
                return None;
            }
            let f = rd::<u32>(flags + 4 * idx);
            let mask = rd::<u32>(p + pool::LIVE_MASK);
            ((mask & !f) == 0).then_some((idx as u32 & g::fire_slot::HANDLE_INDEX_MASK) | (f & g::fire_slot::HANDLE_FLAGS_MASK))
        }
    }

    /// Every live object in the pool.
    pub fn live(self) -> Vec<usize> {
        let Some((p, storage, stride, cap)) = self.parts() else {
            return Vec::new();
        };
        unsafe {
            let flags = rd::<usize>(p + pool::FLAGS);
            if flags == 0 {
                return Vec::new();
            }
            let mask = rd::<u32>(p + pool::LIVE_MASK);
            (0..cap)
                .filter(|&i| mask & !rd::<u32>(flags + 4 * i) == 0)
                .map(|i| storage + stride * i)
                .collect()
        }
    }

    /// How many live objects the pool holds.
    pub fn count(self) -> usize {
        let Some((p, _, _, cap)) = self.parts() else { return 0 };
        unsafe {
            let flags = rd::<usize>(p + pool::FLAGS);
            if flags == 0 {
                return 0;
            }
            let mask = rd::<u32>(p + pool::LIVE_MASK);
            (0..cap).filter(|&i| mask & !rd::<u32>(flags + 4 * i) == 0).count()
        }
    }
}

/// The pool the game files an entity of type `t` under ([`g::ENTITY_TYPE_POOLS`]), or 0.
pub fn type_pool(t: u8) -> usize {
    if t as usize >= g::entity_type::COUNT {
        return 0;
    }
    // SAFETY: a fixed table pinned by a verified read site.
    unsafe { rd::<usize>(game_addr(g::ENTITY_TYPE_POOLS) + 8 * t as usize) }
}

/// Which pool a live entity is in and its slot (index | generation), from any entity pointer:
/// checks the pointer against the pool of its own type. `None` if `ptr` is not a live entity of a
/// type VIper knows.
pub fn entity_slot(ptr: usize) -> Option<(Pool, u32)> {
    if !plausible(ptr) {
        return None;
    }
    // Try every pool first: only a pointer inside one is dereferenced.
    for pool in [Pool::Peds, Pool::Vehicles, Pool::Objects, Pool::Buildings] {
        if let Some(slot) = pool.slot_of(ptr) {
            return Some((pool, slot));
        }
    }
    None
}

/// An entity's type byte ([`g::entity_type`]).
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn entity_type(ent: usize) -> u8 {
    rd::<u8>(ent + entity::TYPE)
}

/// The entity behind a 16-byte script handle, as script commands resolve it (0 if stale).
pub fn entity_from_script_handle(h: [u64; 2]) -> usize {
    if h[0] == 0 {
        return 0;
    }
    game_fn!(g::SCRIPT_HANDLE_TO_ENTITY, fn(*const [u64; 2]) -> usize)(&h)
}

/// The entity's matrix rows: right, forward, up (unit vectors, world axes).
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn basis(ent: usize) -> [Vec3; 3] {
    let row = |off: usize| Vec3::new(rd::<f32>(ent + off), rd::<f32>(ent + off + 4), rd::<f32>(ent + off + 8));
    [row(entity::RIGHT), row(entity::FORWARD), row(entity::UP)]
}

/// The entity's health and maximum health, as the entity-health script command reads them.
///
/// # Safety
/// `ent` must be a live ped, vehicle or object.
pub unsafe fn health_and_max(ent: usize) -> (f32, f32) {
    let (mut h, mut m) = (0.0f32, 0.0f32);
    game_fn!(g::ENTITY_HEALTH_AND_MAX, fn(usize, *mut f32, *mut f32))(ent, &mut h, &mut m);
    (h, m)
}

/// The entity's velocity (m/s, world axes), or `None` if it has no physics.
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn velocity(ent: usize) -> Option<Vec3> {
    let phys = game_fn!(g::PHYSICS_COMPONENT, fn(u32) -> usize)(entity_id(ent));
    if phys == 0 {
        return None;
    }
    let mut v = Float4([0.0; 4]);
    game_fn!(g::PHYSICS_GET_VELOCITY, fn(usize, *mut Float4))(phys, &mut v);
    Some(Vec3::new(v.0[0], v.0[1], v.0[2]))
}

/// Sets the entity's velocity (m/s, world axes). `false` if it has no physics.
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn set_velocity(ent: usize, v: Vec3) -> bool {
    let phys = game_fn!(g::PHYSICS_COMPONENT, fn(u32) -> usize)(entity_id(ent));
    if phys == 0 {
        return false;
    }
    let f = Float4([v.x, v.y, v.z, 0.0]);
    game_fn!(g::PHYSICS_SET_VELOCITY, fn(usize, *const Float4))(phys, &f);
    true
}

/// Queues a vehicle for deletion if the game would let its own population code remove it: not owned
/// by a mission script and without a non-random occupant. Returns whether it was queued.
///
/// # Safety
/// `veh` must be a live vehicle.
pub unsafe fn delete_vehicle(veh: usize) -> bool {
    if game_fn!(g::ENTITY_SCRIPT_OWNER, fn(usize) -> usize)(veh) != 0
        || game_fn!(g::VEHICLE_NONRANDOM_OCCUPANT, fn(u32) -> bool)(entity_id(veh))
    {
        return false;
    }
    game_fn!(g::VEHICLE_DELETE, fn(usize, u32))(veh, 0);
    true
}

/// Queues an ambient ped for deletion (not one a mission owns, not in the player's group). Returns
/// whether it was queued.
///
/// # Safety
/// `ped` must be a live ped other than the player.
pub unsafe fn delete_ambient_ped(ped: usize) -> bool {
    if !is_ambient(ped) || !game_fn!(g::PED_CAN_BE_DELETED, fn(usize, u8, u8, u8, u8, u8, u8) -> bool)(ped, 0, 0, 0, 0, 0, 0) {
        return false;
    }
    delete_ped(ped);
    true
}

/// Whether an object is a pickup (it has a pickup component).
///
/// # Safety
/// `obj` must be a live object.
pub unsafe fn is_pickup(obj: usize) -> bool {
    game_fn!(g::PICKUP_COMPONENT, fn(u32) -> usize)(entity_id(obj)) != 0
}

// --- World -------------------------------------------------------------------------------------------------

/// The game clock's hour and minute.
pub fn clock() -> (u32, u32) {
    // SAFETY: the clock struct is pinned by a verified site.
    unsafe {
        let c = game_addr(g::GAME_CLOCK);
        (rd::<u32>(c + g::CLOCK_HOUR), rd::<u32>(c + g::CLOCK_MINUTE))
    }
}

/// Sets the game clock (`hour` < 24, `minute` < 60).
pub fn set_clock(hour: u32, minute: u32) {
    game_fn!(g::CLOCK_SET_TIME, fn(i32, i32, i32))(hour as i32, minute as i32, 0);
}

/// Whether the clock is stopped by the script flag.
pub fn clock_frozen() -> bool {
    // SAFETY: pinned by a verified site.
    unsafe { rd::<u8>(game_addr(g::CLOCK_PAUSED_BY_SCRIPT)) & 1 != 0 }
}

/// Stops (or restarts) the game clock.
pub fn set_clock_frozen(frozen: bool) {
    // SAFETY: pinned by a verified site; a flag byte the game reads each frame.
    unsafe { *(game_addr(g::CLOCK_PAUSED_BY_SCRIPT) as *mut u8) = frozen as u8 };
}

/// The weather types the game has, by name hash, in its own order.
pub fn weather_types() -> Vec<u32> {
    // SAFETY: pinned by verified sites; entries are game data.
    unsafe {
        let count = rd::<u32>(game_addr(g::WEATHER_COUNT)) as usize;
        let types = rd::<usize>(game_addr(g::WEATHER_TYPES));
        if types == 0 {
            return Vec::new();
        }
        (0..count.min(512)).map(|i| rd::<u32>(types + g::WEATHER_TYPE_SIZE * i)).collect()
    }
}

/// The game's index for weather `hash` (types can stand in for others), if it has one.
pub fn weather_index(hash: u32) -> Option<u32> {
    let idx = game_fn!(g::WEATHER_INDEX, fn(u32) -> i32)(hash);
    u32::try_from(idx).ok().filter(|&i| (i as usize) < weather_types().len())
}

/// The index of the weather held with [`set_weather`], if any.
pub fn persisting_weather_index() -> Option<u32> {
    // SAFETY: pinned by a verified site.
    u32::try_from(unsafe { rd::<i32>(game_addr(g::WEATHER_PERSIST)) }).ok()
}

/// The weather type held with [`set_weather`], if any.
pub fn persisting_weather() -> Option<u32> {
    // SAFETY: pinned by verified sites.
    unsafe {
        let i = rd::<i32>(game_addr(g::WEATHER_PERSIST));
        let types = weather_types();
        usize::try_from(i).ok().and_then(|i| types.get(i).copied())
    }
}

/// Changes the weather to `hash` now and holds it. `false` if the game has no such type.
pub fn set_weather(hash: u32) -> bool {
    let Some(idx) = weather_index(hash) else { return false };
    game_fn!(g::WEATHER_RESET_FORCED, fn(u8))(1);
    game_fn!(g::WEATHER_SET_NOW_PERSIST, fn(u32, u8))(idx, 0);
    true
}

/// Lets the weather follow its natural cycle again.
pub fn clear_weather() {
    game_fn!(g::WEATHER_CLEAR_PERSIST, fn())();
}

/// Sets the game's time scale (1.0 normal, smaller is slower). `false` while another system owns
/// time warping.
pub fn set_time_scale(scale: f32) -> bool {
    // SAFETY: pinned by a verified site.
    if unsafe { rd::<u8>(game_addr(g::TIME_WARP_BLOCKED)) } != 0 {
        return false;
    }
    game_fn!(g::TIME_SCALE_SET, fn(f32))(scale.clamp(0.05, 1.0));
    true
}

/// The player's map waypoint (x, y), if one is set.
pub fn waypoint() -> Option<(f32, f32)> {
    // SAFETY: pinned by a verified site; plain reads of the waypoint slot.
    unsafe {
        let m = rd::<usize>(game_addr(g::WAYPOINT_MGR));
        if m == 0 || (rd::<usize>(m + g::waypoint::BLIP) == 0 && rd::<u8>(m + g::waypoint::SET_FLAG) == 0) {
            return None;
        }
        let (x, y) = (rd::<f32>(m + g::waypoint::X), rd::<f32>(m + g::waypoint::Y));
        (x.is_finite() && y.is_finite()).then_some((x, y))
    }
}

/// The terrain height at (x, y) from the height map (`None` while it isn't loaded).
pub fn terrain_height(x: f32, y: f32) -> Option<f32> {
    let h = game_fn!(g::HEIGHTMAP_HEIGHT, fn(f32, f32) -> f32)(x, y);
    (h != 0.0 && h.is_finite()).then_some(h)
}

/// The ground height below `from`, if its collision is loaded.
pub fn ground_z(from: Vec3) -> Option<f32> {
    #[repr(C, align(16))]
    struct Float4([f32; 4]);
    let pos = Float4([from.x, from.y, from.z, 0.0]);
    let mut z = 0.0f32;
    let mut normal = Float4([0.0; 4]);
    let found = game_fn!(g::GROUND_Z, fn(*const Float4, *mut f32, *mut Float4) -> bool)(&pos, &mut z, &mut normal);
    (found && z.is_finite()).then_some(z)
}

/// Whether an entity is ambient (spawned by the world, not by a mission or for the player).
///
/// # Safety
/// `ent` must be a live ped or vehicle.
pub unsafe fn is_ambient(ent: usize) -> bool {
    let population = (rd::<u32>(ent + g::ENTITY_POPULATION) >> 18) & 0xF;
    (1..=5).contains(&population) && game_fn!(g::ENTITY_SCRIPT_OWNER, fn(usize) -> usize)(ent) == 0
}

/// Queues the ambient vehicles and peds within `radius` m of `center` for deletion, skipping the
/// player, `keep` (e.g. the player's vehicle), and anything a mission owns. Returns (vehicles, peds).
///
/// # Safety
/// `keep` may be 0; otherwise a live vehicle.
pub unsafe fn clear_area(center: Vec3, radius: f32, player: usize, keep: usize) -> (u32, u32) {
    // Ped deletion does some cleanup at once, alongside the game's own thread: a few per call.
    const MAX_VEHICLES: u32 = 30;
    const MAX_PEDS: u32 = 10;
    let r2 = radius * radius;
    let near = |e: usize| {
        let p = position(e);
        let (dx, dy, dz) = (p.x - center.x, p.y - center.y, p.z - center.z);
        dx * dx + dy * dy + dz * dz <= r2
    };
    let (mut vehicles, mut peds) = (0, 0);
    let delete_vehicle = game_fn!(g::VEHICLE_DELETE, fn(usize, u32));
    let occupied = game_fn!(g::VEHICLE_NONRANDOM_OCCUPANT, fn(u32) -> bool);
    for v in Pool::Vehicles.live() {
        if vehicles >= MAX_VEHICLES {
            break;
        }
        if v != keep && near(v) && is_ambient(v) && !occupied(entity_id(v)) {
            delete_vehicle(v, 0);
            vehicles += 1;
        }
    }
    let deletable = game_fn!(g::PED_CAN_BE_DELETED, fn(usize, u8, u8, u8, u8, u8, u8) -> bool);
    // (ped, 0): the second argument picks a cleanup variant; the game's callers pass 0.
    let delete_ped = game_fn!(g::PED_DELETE, fn(usize, u8));
    for p in Pool::Peds.live() {
        if peds >= MAX_PEDS {
            break;
        }
        if p != player && near(p) && is_ambient(p) && deletable(p, 0, 0, 0, 0, 0, 0) {
            delete_ped(p, 0);
            peds += 1;
        }
    }
    (vehicles, peds)
}

// --- Vehicles ----------------------------------------------------------------------------------------------

/// Repairs the vehicle fully (the game applies it on the next frame), restores every part and
/// cleans it.
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn repair_vehicle(veh: usize) {
    game_fn!(g::VEHICLE_REQUEST_FIX, fn(usize))(veh);
    let parts = game_fn!(g::VEHICLE_PART_HEALTH, fn(u32) -> usize)(entity_id(veh));
    if parts != 0 {
        let count = rd::<u32>(parts + g::VEH_PARTS_COUNT) as usize;
        let list = rd::<usize>(parts + g::VEH_PARTS);
        if list != 0 {
            let restore = game_fn!(g::VEHICLE_PART_RESTORE, fn(usize));
            for i in 0..count.min(256) {
                restore(list + g::VEH_PART_SIZE * i);
            }
        }
    }
    let drawable = rd::<usize>(veh + g::ENTITY_DRAWABLE);
    if drawable != 0 {
        let params = game_fn!(g::ENTITY_SHADER_PARAMS, fn(usize) -> usize)(drawable);
        if params != 0 {
            game_fn!(g::SHADER_SET_DIRT, fn(usize, f32, u8))(params, 0.0, 0);
        }
    }
}

/// The vehicle's own dirt level (0 clean .. 1), if it has shader params.
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn vehicle_dirt(veh: usize) -> Option<f32> {
    let drawable = rd::<usize>(veh + g::ENTITY_DRAWABLE);
    if drawable == 0 {
        return None;
    }
    let params = game_fn!(g::ENTITY_SHADER_PARAMS, fn(usize) -> usize)(drawable);
    (params != 0).then(|| rd::<f32>(params + g::SHADER_DIRT))
}

/// The vehicle's top-speed modifier in percent, if it has the damage component.
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn vehicle_top_speed_pct(veh: usize) -> Option<f32> {
    let c = game_fn!(g::VEHICLE_DAMAGE_COMPONENT, fn(u32) -> usize)(entity_id(veh));
    (c != 0).then(|| rd::<f32>(c + g::VEH_TOP_SPEED_PCT))
}

/// Puts the vehicle back on its wheels, keeping its heading. `false` if this vehicle class doesn't
/// use the expected heading setter.
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn flip_upright(veh: usize) -> bool {
    let vt = rd::<usize>(veh);
    let slot = rd::<usize>(vt + g::VT_SET_HEADING as usize);
    if slot != game_addr(g::CVEHICLE_SET_HEADING.rva) {
        return false;
    }
    let heading = heading(veh);
    let set_heading: extern "C" fn(usize, f32) = core::mem::transmute(slot);
    set_heading(veh, heading);
    game_fn!(g::VEHICLE_PLACE_ON_GROUND, fn(usize))(veh);
    true
}

/// Sets the vehicle moving at `speed` m/s along its forward direction.
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn set_forward_speed(veh: usize, speed: f32) -> bool {
    #[repr(C, align(16))]
    struct Float4([f32; 4]);
    let phys = game_fn!(g::PHYSICS_COMPONENT, fn(u32) -> usize)(entity_id(veh));
    if phys == 0 {
        return false;
    }
    let f = rd::<[f32; 4]>(veh + entity::FORWARD);
    let v = Float4([f[0] * speed, f[1] * speed, f[2] * speed, 0.0]);
    game_fn!(g::PHYSICS_SET_VELOCITY, fn(usize, *const Float4))(phys, &v);
    true
}

/// The vehicle's damage-proof bits, or `None` if it has no health component.
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn vehicle_damage_proof(veh: usize) -> Option<u8> {
    let hc = game_fn!(g::HEALTH_COMPONENT, fn(u32) -> usize)(entity_id(veh));
    (hc != 0).then(|| rd::<u8>(hc + g::VEH_DAMAGE_PROOF))
}

/// Sets the vehicle's damage-proof bits (all of [`g::VEH_DAMAGE_PROOF_ALL`]: no damage at all).
/// `false` if it has no health component.
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn set_vehicle_damage_proof(veh: usize, bits: u8) -> bool {
    let world = rd::<usize>(game_addr(g::ECS_WORLD));
    if world == 0 {
        return false;
    }
    let hc = game_fn!(g::HEALTH_COMPONENT_CREATE, fn(usize, usize) -> usize)(world, veh);
    if hc == 0 {
        return false;
    }
    let b = (hc + g::VEH_DAMAGE_PROOF) as *mut u8;
    *b = (*b & !g::VEH_DAMAGE_PROOF_ALL) | (bits & g::VEH_DAMAGE_PROOF_ALL);
    true
}

// --- Player abilities ------------------------------------------------------------------------------------

/// The ped's death state ([`g::death_state`]).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn death_state(ped: usize) -> u8 {
    game_fn!(g::PED_DEATH_STATE, fn(u32) -> u8)(entity_id(ped))
}

/// Heals the ped to full health, getting it up first if it is downed. `false` if it is dying or
/// dead (a heal doesn't bring it back).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn heal(ped: usize) -> bool {
    match death_state(ped) {
        s if s >= g::death_state::DYING => return false,
        g::death_state::DOWNED => {
            game_fn!(g::PED_REVIVE_DOWNED, fn(usize))(ped);
            game_fn!(g::PED_SET_DOWNED, fn(usize, u32))(ped, 0);
        }
        _ => {}
    }
    let max = game_fn!(g::PED_GET_MAX_HEALTH, fn(usize) -> f32)(ped);
    game_fn!(g::PED_SET_HEALTH, fn(usize, f32, u8))(ped, max, 1);
    true
}

/// Infinite ammo: shots use no ammo (so weapons never reload) and reserve ammo never runs out.
/// `false` if the ped has no inventory.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn set_infinite_ammo(ped: usize, on: bool) -> bool {
    let inv = inventory(ped);
    if inv == 0 {
        return false;
    }
    game_fn!(g::INV_SET_INFINITE_CLIP, fn(usize, u8))(inv + inv::QUERY, on as u8);
    game_fn!(g::INV_SET_INFINITE_AMMO, fn(usize, u8))(inv + inv::QUERY, on as u8);
    let comp = game_fn!(g::PED_COMPONENT_15, fn(usize) -> usize)(ped);
    if comp != 0 {
        let flags = (comp + g::PED_COMP15_FLAGS) as *mut u32;
        let bit = g::PED_COMP15_INFINITE_CLIP;
        *flags = if on { *flags | bit } else { *flags & !bit };
    }
    true
}

/// Whether the ped's stamina never drains.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn infinite_stamina(ped: usize) -> bool {
    game_fn!(g::PED_INFINITE_STAMINA, fn(usize) -> bool)(ped)
}

/// Makes the ped's stamina never drain (or drain normally again).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn set_infinite_stamina(ped: usize, on: bool) {
    game_fn!(g::PED_SET_CONFIG_FLAG, fn(usize, u32, u8))(ped, g::CONFIG_FLAG_INFINITE_STAMINA, on as u8);
}

/// Sets the player's sprint multiplier (clamped to 0..=[`g::RUN_MULTIPLIER_MAX`]). `false` if the
/// ped has no player component.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn set_run_multiplier(ped: usize, mult: f32) -> bool {
    let comp = game_fn!(g::PED_COMPONENT_51, fn(u32) -> usize)(entity_id(ped));
    if comp == 0 {
        return false;
    }
    *((comp + g::PLAYER_RUN_MULTIPLIER) as *mut f32) = mult.clamp(0.0, g::RUN_MULTIPLIER_MAX);
    true
}

/// Whether the ped is blocked from ragdolling, or `None` if it has no ragdoll component.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn ragdoll_blocked(ped: usize) -> Option<bool> {
    let comp = game_fn!(g::RAGDOLL_COMPONENT, fn(u32) -> usize)(entity_id(ped));
    (comp != 0).then(|| (rd::<u32>(comp + g::RAGDOLL_MODE) & g::RAGDOLL_MODE_MASK) == 0)
}

/// Blocks (`blocked = true`) or restores (`blocked = false`) ragdoll on `ped`.
///
/// Clears the low two mode bits at [`g::RAGDOLL_MODE`] (checked by every ragdoll activation gate)
/// and sets all cause-specific blocking bits (0..=32) in both [`g::RAGDOLL_BLOCK_FLAGS`] and
/// [`g::RAGDOLL_BLOCK_FLAGS_HARD`]. Restoring writes the ped's default mode from
/// [`g::RAGDOLL_DEFAULT_MODE`] and clears those blocking bits. Returns `false` if the ped has no
/// ragdoll component.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn set_ragdoll_blocked(ped: usize, blocked: bool) -> bool {
    let id = entity_id(ped);
    let comp = game_fn!(g::RAGDOLL_COMPONENT, fn(u32) -> usize)(id);
    if comp == 0 {
        return false;
    }
    let mode_ptr = (comp + g::RAGDOLL_MODE) as *mut u32;
    let lo = (comp + g::RAGDOLL_BLOCK_FLAGS) as *mut u32;
    let hi = (comp + g::RAGDOLL_BLOCK_FLAGS_HI) as *mut u32;
    let hard_lo = (comp + g::RAGDOLL_BLOCK_FLAGS_HARD) as *mut u32;
    let hard_hi = (comp + g::RAGDOLL_BLOCK_FLAGS_HARD_HI) as *mut u32;
    if blocked {
        *mode_ptr &= !g::RAGDOLL_MODE_MASK;
        *lo |= g::RAGDOLL_BLOCK_ALL_LO;
        *hi |= g::RAGDOLL_BLOCK_ALL_HI;
        *hard_lo |= g::RAGDOLL_BLOCK_ALL_LO;
        *hard_hi |= g::RAGDOLL_BLOCK_ALL_HI;
    } else {
        let default_mode = game_fn!(g::RAGDOLL_DEFAULT_MODE, fn(u32) -> u32)(id) & g::RAGDOLL_MODE_MASK;
        let mode = if default_mode == 0 { 1 } else { default_mode };
        *mode_ptr = (*mode_ptr & !g::RAGDOLL_MODE_MASK) | mode;
        *lo &= !g::RAGDOLL_BLOCK_ALL_LO;
        *hi &= !g::RAGDOLL_BLOCK_ALL_HI;
        *hard_lo &= !g::RAGDOLL_BLOCK_ALL_LO;
        *hard_hi &= !g::RAGDOLL_BLOCK_ALL_HI;
    }
    true
}

/// A ped's health as the game keeps it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HealthValues {
    /// Max health before the ped's multipliers and caps.
    pub base_max: f32,
    pub max: f32,
    pub current: f32,
}

/// The ped's health values, or `None` if it has no health component yet (it then has its model's
/// full health).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn health_values(ped: usize) -> Option<HealthValues> {
    let hc = game_fn!(g::HEALTH_COMPONENT, fn(u32) -> usize)(entity_id(ped));
    if hc == 0 {
        return None;
    }
    let obj = rd::<usize>(hc + g::HEALTH_OBJECT);
    if !plausible(obj) {
        return None;
    }
    let attr = rd::<usize>(obj + g::HEALTH_ATTRIBUTE);
    if !plausible(attr) {
        return None;
    }
    Some(HealthValues {
        base_max: rd(attr + g::HEALTH_BASE_MAX),
        max: rd(attr + g::HEALTH_MAX),
        current: rd(attr + g::HEALTH_CURRENT),
    })
}

/// Sets the ped's base max health (its max health before multipliers and caps).
///
/// # Safety
/// `ped` must be a live `CPed`; `base` finite and positive.
pub unsafe fn set_base_max_health(ped: usize, base: f32) {
    game_fn!(g::PED_SET_BASE_MAX_HEALTH, fn(usize, f32))(ped, base);
}

/// The ped's combat attribute bits, or `None` if it has no combat component.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn combat_attributes(ped: usize) -> Option<[u32; g::COMBAT_ATTRIBUTE_WORDS]> {
    let comp = game_fn!(g::PED_COMPONENT_15, fn(usize) -> usize)(ped);
    if comp == 0 {
        return None;
    }
    Some(rd(comp + g::PED_COMP15_COMBAT_ATTRIBUTES))
}

/// The vehicle's tint colour as stored in its shader parameters (`f32` 0..1 each), or `None` if
/// it has no drawable yet.
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn vehicle_tint(veh: usize) -> Option<[f32; 3]> {
    let drawable = rd::<usize>(veh + g::ENTITY_DRAWABLE);
    if !plausible(drawable) {
        return None;
    }
    let params = game_fn!(g::ENTITY_SHADER_PARAMS, fn(usize) -> usize)(drawable);
    if !plausible(params) {
        return None;
    }
    Some(rd(params + g::VEHICLE_TINT))
}

/// The part hashes of the vehicle's part state component (empty if it has none).
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn vehicle_parts(veh: usize) -> Vec<u32> {
    let comp = game_fn!(g::VEHICLE_PARTS_COMPONENT, fn(u32) -> usize)(entity_id(veh));
    if !plausible(comp) {
        return Vec::new();
    }
    let n = rd::<u32>(comp + g::PARTS_COUNT);
    let list = rd::<usize>(comp + g::PARTS_LIST);
    if n == 0 || n > g::PARTS_MAX || !plausible(list) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..n as usize {
        let def = rd::<usize>(list + g::PART_ENTRY_SIZE * i + g::PART_ENTRY_DEF);
        if plausible(def) {
            out.push(rd::<u32>(def + g::PART_DEF_HASH));
        }
    }
    out
}

/// Whether the vehicle has an appearance component ([`g::VEHICLE_APPEARANCE_COMPONENT`]).
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn has_vehicle_appearance(veh: usize) -> bool {
    plausible(game_fn!(g::VEHICLE_APPEARANCE_COMPONENT, fn(u32) -> usize)(entity_id(veh)))
}

/// The usable customisation items allowed on the vehicle: `(item_hash, slot)` pairs (empty if the
/// vehicle has no appearance component or no allowed items).
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn vehicle_custom_items(veh: usize) -> Vec<(u32, u32)> {
    let comp = game_fn!(g::VEHICLE_APPEARANCE_COMPONENT, fn(u32) -> usize)(entity_id(veh));
    if !plausible(comp) {
        return Vec::new();
    }
    let n = rd::<u32>(comp + g::APPEARANCE_ALLOWED_COUNT);
    let list = rd::<usize>(comp + g::APPEARANCE_ALLOWED_LIST);
    if n == 0 || n > g::APPEARANCE_ITEMS_MAX || !plausible(list) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..n as usize {
        let def = rd::<usize>(list + 8 * i);
        if plausible(def) && rd::<u8>(def + g::APPEARANCE_ITEM_DEF_USABLE) == 1 {
            out.push((
                rd::<u32>(def + g::APPEARANCE_ITEM_DEF_HASH),
                rd::<u32>(def + g::APPEARANCE_ITEM_DEF_SLOT),
            ));
        }
    }
    out
}

/// The hashes of customisation items currently installed on the vehicle's appearance component
/// (empty if it has none).
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn vehicle_installed_custom_items(veh: usize) -> Vec<u32> {
    let comp = game_fn!(g::VEHICLE_APPEARANCE_COMPONENT, fn(u32) -> usize)(entity_id(veh));
    if !plausible(comp) {
        return Vec::new();
    }
    let container = rd::<usize>(comp + g::APPEARANCE_INSTALLED);
    if !plausible(container) {
        return Vec::new();
    }
    let n = rd::<u32>(container + g::APPEARANCE_INSTALLED_COUNT);
    if n == 0 || n > g::APPEARANCE_INSTALLED_MAX {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..n as usize {
        let def = rd::<usize>(container + g::APPEARANCE_INSTALLED_LIST + 8 * i);
        if plausible(def) {
            out.push(rd::<u32>(def + g::APPEARANCE_ITEM_DEF_HASH));
        }
    }
    out
}

// --- Damage ----------------------------------------------------------------------------------------------

/// The ped's damage multipliers, or `None` if it has none set (all 1.0).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn damage_multipliers(ped: usize) -> Option<[f32; g::damage::TYPES]> {
    let comp = game_fn!(g::PED_COMPONENT_32, fn(u32) -> usize)(entity_id(ped));
    if comp == 0 {
        return None;
    }
    let block = rd::<usize>(comp + g::damage::MULTIPLIERS);
    if block == 0 {
        return None;
    }
    let mut out = [1.0; g::damage::TYPES];
    for (t, v) in out.iter_mut().enumerate() {
        *v = rd::<f32>(block + g::damage::FIRST + g::damage::STRIDE * t);
    }
    Some(out)
}

/// Sets the ped's damage multiplier for each damage type.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn set_damage_multipliers(ped: usize, values: &[f32; g::damage::TYPES]) {
    let set = game_fn!(g::PED_SET_DAMAGE_MULTIPLIER, fn(usize, i32, f32));
    for (t, &v) in values.iter().enumerate() {
        set(ped, t as i32, v);
    }
}

// --- Models ----------------------------------------------------------------------------------------------

/// A vehicle model the game defines: its hash and the text labels of its name and make.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VehicleModelEntry {
    pub hash: u64,
    pub name_label: u32,
    pub make_label: u32,
}

/// Every vehicle model the game defines, whether or not it is streamed in. Walk it on the thread
/// that runs actions (the pool has no lock; it only changes while content loads).
pub fn vehicle_models() -> Vec<VehicleModelEntry> {
    Pool::VehicleModels
        .live()
        .into_iter()
        .filter_map(|mi| unsafe {
            if rd::<u8>(mi + archetype::MODEL_TYPE) & archetype::MODEL_TYPE_MASK != archetype::TYPE_VEHICLE {
                return None;
            }
            Some(VehicleModelEntry {
                hash: rd::<u64>(mi + archetype::MODEL_HASH),
                name_label: rd::<u32>(mi + g::vehicle_model::NAME_LABEL),
                make_label: rd::<u32>(mi + g::vehicle_model::MAKE_LABEL),
            })
        })
        .collect()
}

/// The text for a label in the player's language, or `None` if no loaded text block has it.
pub fn text(label: u32) -> Option<alloc::string::String> {
    const MAX: usize = 512;
    let p = game_fn!(g::TEXT_GET_STRING, fn(u32, u8) -> *const u8)(label, 1);
    if p.is_null() {
        return None;
    }
    // SAFETY: a NUL-terminated string in a loaded text block; copied at once, bounded.
    let bytes = unsafe {
        let mut n = 0;
        while n < MAX && *p.add(n) != 0 {
            n += 1;
        }
        core::slice::from_raw_parts(p, n)
    };
    (!bytes.is_empty()).then(|| alloc::string::String::from_utf8_lossy(bytes).into_owned())
}

/// What a model hash resolves to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: u32,
    pub kind: u8,
}

/// Looks a 64-bit model hash up. `None` if the game has no such model.
pub fn lookup_model(hash: u64) -> Option<ModelInfo> {
    let f = game_fn!(g::GET_ARCHETYPE_FROM_HASH, fn(u64, *mut u32, u8) -> usize);
    let mut id = archetype::INVALID_MODEL_ID;
    let arch = f(hash, &mut id, 0);
    if arch == 0 || id & archetype::INVALID_MODEL_ID == archetype::INVALID_MODEL_ID {
        return None;
    }
    let kind = unsafe { rd::<u8>(arch + archetype::MODEL_TYPE) } & archetype::MODEL_TYPE_MASK;
    Some(ModelInfo { id, kind })
}

/// The archetype (model info) pointer of a 64-bit model hash, or 0.
pub fn archetype_ptr(hash: u64) -> usize {
    let f = game_fn!(g::GET_ARCHETYPE_FROM_HASH, fn(u64, *mut u32, u8) -> usize);
    let mut id = archetype::INVALID_MODEL_ID;
    f(hash, &mut id, 0)
}

/// Finds the `u32` model-id slot for `hash` in the archetype map.
///
/// # Safety
/// Must be called inside the hook on the game process.
unsafe fn archetype_value_slot(hash: u64) -> Option<*mut u32> {
    use g::archetype_map as am;
    if hash == 0 {
        return None;
    }
    let map = game_addr(g::ARCHETYPE_MAP);
    let buckets = rd::<u32>(map + am::BUCKETS) as usize;
    if buckets == 0 || buckets > 1 << 20 {
        return None;
    }
    let b = (hash % buckets as u64) as usize;
    let bucket = map + am::FIRST + am::BUCKET_SIZE * b;
    let n = rd::<u32>(bucket + am::KEY_COUNT) as usize;
    let keys = rd::<usize>(bucket + am::KEYS);
    let values = rd::<usize>(bucket + am::VALUES);
    if n == 0 || n > 1 << 16 || !plausible(keys) || !plausible(values) {
        return None;
    }
    for k in 0..n {
        if rd::<u64>(keys + 8 * k) == hash {
            return Some((values + 4 * k) as *mut u32);
        }
    }
    None
}

/// Writes `model_id` into `hash`'s slot in the archetype map, returning the previous model id.
/// Every subsequent lookup of `hash` resolves to `model_id`.
pub fn set_archetype_model_id(hash: u64, model_id: u32) -> Option<u32> {
    // SAFETY: pointers and bounds are validated in `archetype_value_slot`.
    unsafe {
        let slot = archetype_value_slot(hash)?;
        let prev = core::ptr::read_volatile(slot);
        core::ptr::write_volatile(slot, model_id);
        Some(prev)
    }
}

/// Every model the game defines, as `(hash, kind)` (kind: [`archetype::MODEL_TYPE_MASK`] bits; ped
/// and vehicle values are in [`archetype`]), whether or not it is loaded. Read from the game's own
/// archetype map; each hash is checked through the game's lookup.
pub fn all_models() -> Vec<(u64, u8)> {
    use g::archetype_map as am;
    let mut out = Vec::new();
    // SAFETY: the map is a game global pinned by a verified site; counts and pointers are checked.
    unsafe {
        let map = game_addr(g::ARCHETYPE_MAP);
        let buckets = rd::<u32>(map + am::BUCKETS) as usize;
        if buckets == 0 || buckets > 1 << 20 {
            return out;
        }
        for b in 0..buckets {
            let bucket = map + am::FIRST + am::BUCKET_SIZE * b;
            let n = rd::<u32>(bucket + am::KEY_COUNT) as usize;
            let keys = rd::<usize>(bucket + am::KEYS);
            if n == 0 || n > 1 << 16 || !plausible(keys) {
                continue;
            }
            for k in 0..n {
                let hash = rd::<u64>(keys + 8 * k);
                if let Some(info) = lookup_model(hash) {
                    out.push((hash, info.kind));
                }
            }
        }
    }
    out
}

/// Whether a model's data is streamed in.
pub fn model_loaded(id: u32) -> bool {
    game_fn!(g::HAS_MODEL_LOADED, fn(u32) -> u8)(id) != 0
}

/// Asks the streaming system for a model, the way the script request-model command does. Returns
/// the request word (0 if the game refused); the request holds the model in memory until
/// [`release_model_request`]. Non-blocking: poll [`model_request_loaded`] or [`model_loaded`].
pub fn request_model(id: u32) -> u16 {
    #[repr(C, align(16))]
    struct Zero16([u8; 16]);
    let f = game_fn!(g::MODEL_REQUEST, fn(*mut u16, *const u32, usize, *const u32, u8, u8, u8, *const Zero16));
    let mut word = 0u16;
    let zero = 0u32;
    let extra = Zero16([0; 16]);
    f(&mut word, &id, game_addr(g::MODEL_REQUEST_DEFAULTS), &zero, g::model_request::FLAGS_SCRIPT, 1, 0, &extra);
    word
}

/// Whether the model a request word holds is in memory.
pub fn model_request_loaded(word: u16) -> bool {
    if word & g::model_request::INDEX_MASK == 0 {
        return false;
    }
    let w = word;
    game_fn!(g::MODEL_REQUEST_LOADED, fn(*const u16) -> u8)(&w) != 0
}

/// Drops a model request.
pub fn release_model_request(word: u16) {
    let mut w = word;
    game_fn!(g::MODEL_REQUEST_RELEASE, fn(*mut u16))(&mut w);
}

// --- Streaming focus and collision ----------------------------------------------------------------------

/// Makes the world stream around `at` (moving at `velocity`) instead of around the player, until
/// [`clear_streaming_focus`].
pub fn set_streaming_focus(at: Vec3, velocity: Vec3) {
    let p = Float4([at.x, at.y, at.z, 0.0]);
    let v = Float4([velocity.x, velocity.y, velocity.z, 0.0]);
    game_fn!(g::FOCUS_SET_POS, fn(*const Float4, *const Float4))(&p, &v);
}

/// The raw focus state (to put back later with [`restore_streaming_focus`]).
pub fn streaming_focus_state() -> [u8; g::FOCUS_STATE_SIZE] {
    // SAFETY: a game global pinned by a verified site.
    unsafe { rd(game_addr(g::FOCUS_STATE)) }
}

/// Puts back a focus state read with [`streaming_focus_state`].
pub fn restore_streaming_focus(state: [u8; g::FOCUS_STATE_SIZE]) {
    // SAFETY: as above; plain data the game reads each frame.
    unsafe { wr(game_addr(g::FOCUS_STATE), state) }
}

/// Streaming follows the player again.
pub fn clear_streaming_focus() {
    game_fn!(g::FOCUS_CLEAR, fn())();
}

/// Asks the collision streaming to load the collision at `at` (one-shot; repeat while waiting).
pub fn request_collision_at(at: Vec3) {
    let p = Float4([at.x, at.y, at.z, 0.0]);
    game_fn!(g::COLLISION_REQUEST_AT, fn(*const Float4))(&p);
}

// --- Named asset stores --------------------------------------------------------------------------------

/// A named asset store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetStore {
    /// Animation (clip) dictionaries (32-bit name hashes).
    AnimDicts,
    /// Particle effect assets (32-bit name hashes).
    ParticleAssets,
    /// Texture dictionaries (64-bit name hashes).
    TextureDicts,
}

impl AssetStore {
    fn addr(self) -> usize {
        game_addr(match self {
            AssetStore::AnimDicts => g::CLIP_STORE,
            AssetStore::ParticleAssets => g::PTFX_ASSET_STORE,
            AssetStore::TextureDicts => g::TXD_STORE,
        })
    }

    fn wide(self) -> bool {
        self == AssetStore::TextureDicts
    }

    /// `(entry size, offset of slot, offset of next)`.
    fn entry(self) -> (usize, usize, usize) {
        use g::asset_store as s;
        if self.wide() {
            (s::WIDE_ENTRY_SIZE, 8, 12)
        } else {
            (s::ENTRY_SIZE, 4, 8)
        }
    }

    /// The store's key for a name hash (animation dictionaries resolve aliases first).
    fn key(self, hash: u64) -> u64 {
        if self == AssetStore::AnimDicts && hash != 0 {
            let mut out = hash as u32;
            game_fn!(g::CLIP_DICT_ALIAS, fn(*mut u32, u32))(&mut out, hash as u32);
            out as u64
        } else if self.wide() {
            hash
        } else {
            hash & 0xFFFF_FFFF
        }
    }

    /// # Safety
    /// `e` must be an entry of this store.
    unsafe fn entry_key(self, e: usize) -> u64 {
        if self.wide() {
            rd::<u64>(e)
        } else {
            rd::<u32>(e) as u64
        }
    }

    /// `(buckets, bucket count, entries)` if the map is up.
    fn map(self) -> Option<(usize, u32, usize)> {
        use g::asset_store as s;
        let store = self.addr();
        // SAFETY: a game global pinned by a verified site.
        unsafe {
            let buckets = rd::<usize>(store + s::BUCKETS);
            let n = rd::<u32>(store + s::BUCKET_COUNT);
            let entries = rd::<usize>(store + s::ENTRIES);
            (n != 0 && n <= 1 << 20 && plausible(buckets) && plausible(entries)).then_some((buckets, n, entries))
        }
    }

    /// The streaming object of the asset named `hash`, or `None` if the store has no such asset.
    pub fn object(self, hash: u64) -> Option<u32> {
        use g::asset_store as s;
        let key = self.key(hash);
        let (buckets, n, entries) = self.map()?;
        if key == 0 {
            return None;
        }
        let (size, slot_at, next_at) = self.entry();
        // SAFETY: indexes come from the game's own map; chains are bounded.
        unsafe {
            let mut i = rd::<u32>(buckets + 4 * (key % n as u64) as usize);
            for _ in 0..4096 {
                if i == u32::MAX {
                    return None;
                }
                let e = entries + size * i as usize;
                if self.entry_key(e) == key {
                    let slot = rd::<u32>(e + slot_at);
                    if slot == u32::MAX || slot & s::SLOT_MASK == s::SLOT_MASK {
                        return None;
                    }
                    return Some(rd::<u32>(self.addr() + s::BASE).wrapping_add(slot & s::SLOT_MASK));
                }
                i = rd::<u32>(e + next_at);
            }
            None
        }
    }

    /// The name hashes of every asset in the store.
    pub fn names(self) -> Vec<u64> {
        let mut out = Vec::new();
        let Some((buckets, n, entries)) = self.map() else { return out };
        let (size, _, next_at) = self.entry();
        // SAFETY: as in `object`.
        unsafe {
            for b in 0..n as usize {
                let mut i = rd::<u32>(buckets + 4 * b);
                for _ in 0..4096 {
                    if i == u32::MAX {
                        break;
                    }
                    let e = entries + size * i as usize;
                    out.push(self.entry_key(e));
                    i = rd::<u32>(e + next_at);
                }
            }
        }
        out
    }
}

/// Asks the streaming engine for an object and marks it held, as the script asset requests do.
pub fn request_streaming_object(object: u32) {
    game_fn!(g::STREAMING_REQUEST, fn(u32, u16, u32))(object, g::STREAMING_PRIORITY_SCRIPT, g::STREAMING_FLAG_SCRIPT);
    game_fn!(g::STREAMING_SET_FLAGS, fn(u32, u32))(object, g::STREAMING_FLAG_SCRIPT);
}

/// Whether a streaming object is in memory.
pub fn streaming_object_loaded(object: u32) -> bool {
    let o = object;
    game_fn!(g::STREAMING_HAS_LOADED, fn(*const u32) -> u8)(&o) != 0
}

/// Drops the hold [`request_streaming_object`] put on an object.
pub fn release_streaming_object(object: u32) {
    game_fn!(g::STREAMING_CLEAR_FLAGS, fn(u32, u32))(object, g::STREAMING_FLAG_SCRIPT);
}

// --- Peds ------------------------------------------------------------------------------------------------

/// Creates a ped synchronously, with the params filled like the game's create-ped-inside-vehicle
/// command. Returns the `CPed*`, or 0 if the game refused (pool full, model not loaded).
///
/// The model must be a loaded ped model (see [`lookup_model`], [`model_loaded`]).
pub fn create_ped(model_id: u32, at: Vec3, heading: f32) -> usize {
    use g::ped_params as pp;
    let init = game_fn!(g::PED_PARAMS_INIT, fn(*mut u8, *const u32, *const [f32; 16]));
    let create = game_fn!(g::CREATE_PED_FROM_PARAMS, fn(*mut u8) -> usize);
    let post = game_fn!(g::PED_POST_CREATE, fn(usize, i32, u8));
    let release_ref = game_fn!(g::STREAMING_REF_RELEASE, fn(usize, usize));
    #[repr(C, align(32))]
    struct Mtx([f32; 16]);
    let [r, f, u] = math::basis(heading);
    let m = Mtx([r.x, r.y, r.z, 0.0, f.x, f.y, f.z, 0.0, u.x, u.y, u.z, 0.0, at.x, at.y, at.z, 0.0]);
    let mut params = Block::<{ pp::SIZE }>::new();
    let id = model_id;
    init(params.ptr(), &id, &m.0);
    params.put(pp::KIND, pp::KIND_VALUE);
    params.put(pp::SOURCE, pp::SOURCE_VALUE);
    params.put(pp::ENTITY_TYPE, pp::ENTITY_TYPE_VALUE);
    params.put(pp::FLAG_60, 0u8);
    params.put(pp::FLAG_64, 1u8);
    params.put(pp::FLAG_69, 1u8);
    let ped = create(params.ptr());
    if ped != 0 {
        post(ped, 0, 0);
    }
    // SAFETY: fields of our own block, filled in by the game.
    unsafe {
        let base = params.ptr() as usize;
        let r = rd::<usize>(base + pp::REF);
        if r != 0 {
            release_ref(r, base + pp::REF);
        }
        wr::<usize>(base + pp::REF, 0);
        let obj = rd::<usize>(base + pp::RELEASE_OBJ);
        if plausible(obj) {
            let vt = rd::<usize>(obj);
            let rel: extern "C" fn(usize) = core::mem::transmute(rd::<usize>(vt + pp::RELEASE_OBJ_VT_SLOT));
            rel(obj);
        }
    }
    ped
}

// --- Objects ---------------------------------------------------------------------------------------------

/// Creates an object (a prop) of a loaded model at `at`, facing `heading`, the way the game's own
/// object spawners do. Returns the `CObject*`, or 0 if the game refused (pool full, unknown model).
pub fn create_object(model_hash: u64, at: Vec3, heading: f32) -> usize {
    #[repr(C, align(32))]
    struct Mtx([[f32; 4]; 4]);
    let [r, f, u] = math::basis(heading);
    let m = Mtx([[r.x, r.y, r.z, 0.0], [f.x, f.y, f.z, 0.0], [u.x, u.y, u.z, 0.0], [at.x, at.y, at.z, 0.0]]);
    // SAFETY: a game global pinned by a verified site.
    let owner = unsafe { rd::<u32>(game_addr(g::SCRIPT_OWNER_DEFAULT)) };
    game_fn!(g::OBJECT_CREATE_AT, fn(u64, *const Mtx, u32, u32) -> usize)(model_hash, &m, 1, owner)
}

/// A live object of this model that has its drawable: proof that the model's data is in memory.
/// The model store only tracks models with a streaming request (peds and vehicles), so props in the
/// world read as "not loaded" there; this is the check for them.
pub fn object_model_in_use(model_hash: u64) -> Option<usize> {
    Pool::Objects.live().into_iter().find(|&o| {
        // SAFETY: `live` only lists live pool slots.
        unsafe { model_of(o) == model_hash && rd::<usize>(o + g::ENTITY_DRAWABLE) != 0 }
    })
}

/// Removes an object (the game finishes it shortly after).
///
/// # Safety
/// `obj` must be a live `CObject`.
pub unsafe fn delete_object(obj: usize) {
    game_fn!(g::OBJECT_DESTROY, fn(usize))(obj);
}

/// Queues a ped for deletion (the game removes it shortly after).
///
/// # Safety
/// `ped` must be a live `CPed` that is not the player.
pub unsafe fn delete_ped(ped: usize) {
    game_fn!(g::PED_DELETE, fn(usize, u8))(ped, 0);
}

// --- Vehicles --------------------------------------------------------------------------------------------

/// The params block of a created vehicle. The world entity manager keeps a pointer to it for a
/// while, so it must live [`vp::KEEP_MS`] before [`VehicleParams::cleanup`].
#[repr(C, align(32))]
pub struct VehicleParams([u8; vp::SIZE]);

impl VehicleParams {
    fn addr(&mut self) -> usize {
        self.0.as_mut_ptr() as usize
    }

    /// Releases what the game put in the block, in the order the game's own creator does.
    pub fn cleanup(mut self: Box<Self>) {
        let p = self.addr();
        let sub_dtor = game_fn!(g::VEH_PARAMS_SUB_DTOR, fn(usize));
        let release = game_fn!(g::VEH_PARAMS_RELEASE, fn(usize));
        let free = game_fn!(g::GAME_FREE, fn(usize));
        unsafe {
            let q = p + vp::SUB_OBJECT;
            wr::<u64>(q + vp::SUB_OBJECT_TAG, vp::SUB_OBJECT_TAG_VALUE);
            sub_dtor(q);
            wr::<u64>(p + vp::BUFFER_A_TAG, vp::BUFFER_A_TAG_VALUE);
            wr::<u32>(p + vp::BUFFER_A_LEN, 0);
            let a = rd::<usize>(p + vp::BUFFER_A);
            if a != 0 {
                free(a);
            }
            wr::<u32>(p + vp::BUFFER_A_CAP, 0);
            wr::<u64>(p + vp::BUFFER_A, 0);
            release(rd::<usize>(p + vp::RESOURCE));
            wr::<u32>(p + vp::BUFFER_B_LEN, 0);
            let b = rd::<usize>(p + vp::BUFFER_B);
            if b != 0 {
                free(b);
            }
        }
    }
}

/// Creates a vehicle synchronously, the way vehicle population does, with the params filled like
/// the game's script vehicle creator. Returns the `CVehicle*` and, when the world kept a pointer to
/// them, the params (to clean up later). `None` if the game refused (pool full, model not loaded).
///
/// The model must be a loaded vehicle model (see [`lookup_model`], [`model_loaded`]).
pub fn create_vehicle(model_id: u32, at: Vec3, heading: f32) -> Option<(usize, Option<Box<VehicleParams>>)> {
    let ctor = game_fn!(g::VEH_PARAMS_CTOR, fn(usize));
    let create = game_fn!(g::CREATE_VEHICLE_FROM_PARAMS, fn(usize) -> usize);
    let register = game_fn!(g::WORLD_REGISTER_NEW_ENTITY, fn(usize, usize, usize, i32) -> u8);
    // On the heap: the world manager keeps a pointer to the params after registration.
    let mut params = Box::new(VehicleParams([0; vp::SIZE]));
    let p = params.addr();
    ctor(p);
    let [r, f, u] = math::basis(heading);
    unsafe {
        for &(off, v) in vp::DEFAULTS {
            match v {
                vp::Value::U8(x) => wr(p + off, x),
                vp::Value::U16(x) => wr(p + off, x),
                vp::Value::U32(x) => wr(p + off, x),
                vp::Value::F32(x) => wr(p + off, x),
            }
        }
        wr::<u32>(p + vp::MODEL_ID, model_id);
        wr::<u64>(p + vp::KIND, vp::KIND_VALUE);
        wr::<u16>(p + vp::ENTITY_TYPE, vp::ENTITY_TYPE_VALUE);
        for (i, row) in [r, f, u, at].into_iter().enumerate() {
            wr::<[f32; 4]>(p + vp::MATRIX + 16 * i, [row.x, row.y, row.z, 0.0]);
        }
        let counter = game_addr(g::VEHICLE_COUNTER);
        let c = rd::<u32>(counter).wrapping_add(1);
        wr::<u32>(counter, c);
        wr::<u32>(p + vp::COUNTER, c);
        wr::<u8>(p + vp::HAS_VARIATION, 0);
    }
    let veh = create(p);
    if veh == 0 {
        params.cleanup();
        return None;
    }
    // As vehicle population does next: hand the vehicle (and its params) to the world entity
    // manager, which finishes setting it up.
    let world = unsafe { rd::<usize>(game_addr(g::WORLD_ENTITY_MANAGER)) };
    if world != 0 && register(world, veh, p, -1) != 0 {
        Some((veh, Some(params)))
    } else {
        params.cleanup();
        Some((veh, None))
    }
}

/// Finalizes a newly created vehicle once the world entity manager has finished registering it:
/// adds it to the render scene (making it visible), queues physics/world activation, and removes
/// it from the world manager's pending-creation set.
///
/// # Safety
/// `veh` must be a live `CVehicle` created with `params`.
pub unsafe fn finalize_vehicle(veh: usize, params: &mut VehicleParams) {
    game_fn!(g::VEHICLE_POST_CREATE, fn(usize, usize))(veh, params.addr());
}

/// Inserts a newly registered entity into the world scene and wakes its physics body once the
/// world entity manager has attached its physics instance (`entity + 0x38`). Returns `false` if
/// the physics instance isn't ready yet (try again on a later hook call).
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn add_entity_to_world_and_wake(ent: usize) -> bool {
    if rd::<usize>(ent + entity::PHYSICS_INST) == 0 {
        return false;
    }
    let loc = rd::<u32>(game_addr(g::WORLD_DEFAULT_LOCATION));
    game_fn!(g::WORLD_ADD, fn(usize, u32, u8, u8) -> u64)(ent, loc, 0, 0);
    game_fn!(g::PHYS_WAKE, fn(usize, usize))(ent, game_addr(g::PHYSICS_WORLD));
    true
}

/// The vehicle a ped is in, if any.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn ped_vehicle(ped: usize) -> Option<usize> {
    let id = entity_id(ped);
    let info_comp = game_fn!(g::PED_COMPONENT_51, fn(u32) -> usize);
    let veh_of = game_fn!(g::VEHICLE_FROM_ID, fn(u32) -> usize);
    let c = info_comp(id);
    if c != 0 {
        let info = rd::<usize>(c + g::PED_VEHICLE_INFO);
        if info != 0 && rd::<u8>(info + g::VEHICLE_INFO_FLAGS) & g::VEHICLE_INFO_IN_VEHICLE != 0 {
            let v = veh_of(rd::<u32>(info + g::VEHICLE_INFO_VEHICLE_ID));
            if v != 0 {
                return Some(v);
            }
        }
    }
    // The ped vehicle component is set at once by a seat change, before the info above.
    let vc = game_fn!(g::PED_COMPONENT_71, fn(u32) -> usize)(id);
    if vc != 0 && rd::<u32>(vc + g::PED_VEHCOMP_FLAGS) & g::PED_VEHCOMP_IN_VEHICLE != 0 {
        let v = rd::<usize>(vc + g::PED_VEHCOMP_VEHICLE) & !0xF;
        if v != 0 && Pool::Vehicles.slot_of(v).is_some() {
            return Some(v);
        }
    }
    None
}

/// Whether `veh` has finished world registration enough to have a seat component.
///
/// Vehicles created with [`create_vehicle`] are registered asynchronously by the world entity
/// manager on a following frame; until then this is `false` and seating would be refused.
///
/// # Safety
/// `veh` must be a live `CVehicle`.
pub unsafe fn vehicle_seat_ready(veh: usize) -> bool {
    let id = entity_id(veh);
    if game_fn!(g::VEHICLE_SEAT_COMPONENT, fn(u32) -> usize)(id) == 0 {
        return false;
    }
    let c0d = game_fn!(g::VEHICLE_COMP_0D, fn(u32) -> usize)(id);
    c0d != 0 && rd::<u8>(c0d + g::VEHICLE_COMP_0D_FLAGS) & g::VEHICLE_COMP_0D_NO_SEAT == 0
}

/// Pure check matching the early refusals of [`g::SET_PED_IN_VEHICLE`], so [`seat_ped`] never
/// calls [`g::PED_INTO_VEHICLE`] (which clears the ped's tasks up front) when seating would be
/// refused and leave the ped unable to move.
///
/// # Safety
/// `ped` and `veh` must be a live `CPed` and `CVehicle`.
pub unsafe fn can_seat_ped(ped: usize, veh: usize, seat: u32) -> bool {
    let ped_id = entity_id(ped);
    let veh_id = entity_id(veh);
    let c0d = game_fn!(g::VEHICLE_COMP_0D, fn(u32) -> usize)(veh_id);
    if c0d == 0 || rd::<u8>(c0d + g::VEHICLE_COMP_0D_FLAGS) & g::VEHICLE_COMP_0D_NO_SEAT != 0 {
        return false;
    }
    let vc = game_fn!(g::PED_COMPONENT_71, fn(u32) -> usize)(ped_id);
    if vc != 0 && rd::<u32>(vc + g::PED_VEHCOMP_PENDING_SEAT) != u32::MAX {
        return false;
    }
    let mount = game_fn!(g::PED_MOUNT_COMPONENT, fn(u32) -> usize)(ped_id);
    if mount != 0 {
        game_fn!(g::VEHICLE_MOUNT_HAS_SEAT, fn(usize, u32) -> bool)(veh, seat)
    } else {
        game_fn!(g::PED_CAN_SEAT_IN_VEHICLE, fn(usize, usize, u32) -> bool)(ped, veh, seat)
    }
}

/// What [`try_seat_ped`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeatOutcome {
    /// The ped is in the seat.
    Seated,
    /// The game's checks refuse the seat for now; nothing was done to the ped.
    NotReady,
    /// The game's seat command ran (it clears the ped's tasks first) but the ped isn't seated.
    Failed,
}

/// Seats a ped in a vehicle at once, unless the game's own checks refuse it ([`can_seat_ped`]), in
/// which case the ped is left alone.
///
/// # Safety
/// `ped` and `veh` must be a live `CPed` and `CVehicle`.
pub unsafe fn try_seat_ped(ped: usize, veh: usize, seat: u32) -> SeatOutcome {
    if !can_seat_ped(ped, veh, seat) {
        return SeatOutcome::NotReady;
    }
    // The game's own command: clears the ped's tasks first, which a direct seat call doesn't.
    game_fn!(g::PED_INTO_VEHICLE, fn(usize, usize, u8, u32))(ped, veh, 0, seat);
    if ped_vehicle(ped) == Some(veh) {
        SeatOutcome::Seated
    } else {
        SeatOutcome::Failed
    }
}

/// [`try_seat_ped`], `true` when the ped is seated.
///
/// # Safety
/// `ped` and `veh` must be a live `CPed` and `CVehicle`.
pub unsafe fn seat_ped(ped: usize, veh: usize, seat: u32) -> bool {
    try_seat_ped(ped, veh, seat) == SeatOutcome::Seated
}

// --- Weapons -------------------------------------------------------------------------------------------

/// A weapon item the game defines: its hash, display-name label and group hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WeaponEntry {
    pub hash: u32,
    pub name_label: u32,
    pub group: u32,
}

/// Every weapon item the game defines (weapons that are items, so they can be in an inventory).
pub fn weapon_items() -> Vec<WeaponEntry> {
    // SAFETY: the registry is pinned by a verified read site; entries are game data, read in place.
    unsafe {
        let registry = rd::<usize>(game_addr(g::ITEMDEF_REGISTRY));
        if registry == 0 {
            return Vec::new();
        }
        let entries = rd::<usize>(registry + g::ITEMDEF_ENTRIES);
        let count = rd::<u16>(registry + g::ITEMDEF_COUNT) as usize;
        if entries == 0 {
            return Vec::new();
        }
        let find = game_fn!(g::WEAPON_INFO_FIND, fn(u32) -> usize);
        let label = game_fn!(g::ITEMDEF_NAME_LABEL, fn(u32, *mut u32, u8) -> bool);
        let mut out = Vec::new();
        for i in 0..count {
            let rec = entries + g::ITEMDEF_ENTRY_SIZE * i + g::ITEMDEF_ENTRY_REC;
            if rd::<u32>(rec + g::ITEMDEF_REC_TYPE) != g::ITEM_TYPE_WEAPON {
                continue;
            }
            let hash = rd::<u32>(rec + g::ITEMDEF_REC_HASH);
            if g::HIDDEN_WEAPONS.contains(&hash) {
                continue;
            }
            let info = find(hash);
            if info == 0 {
                continue;
            }
            let data = rd::<usize>(info + g::WEAPON_INFO_DATA);
            let group = if data == 0 { 0 } else { rd::<u32>(data + g::WEAPON_DATA_GROUP) };
            let mut name_label = hash;
            label(hash, &mut name_label, 0);
            out.push(WeaponEntry { hash, name_label, group });
        }
        out
    }
}

/// Whether the ped can take the weapon now (it fits, and it doesn't have it already).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn can_take_weapon(ped: usize, hash: u32) -> bool {
    let inv = inventory(ped);
    let info = game_fn!(g::WEAPON_INFO_FIND, fn(u32) -> usize)(hash);
    inv != 0 && info != 0 && game_fn!(g::INV_CAN_ADD_WEAPON, fn(usize, usize, u8) -> bool)(inv + inv::QUERY, info, 0)
}

/// What a lifted carry-limit field holds above its own value. The game's limits are a few weapons
/// (and there are fewer weapons of any kind than this), so a lifted limit is never reached, and
/// a field in `CARRY_LIFT..2 * CARRY_LIFT` is known to be lifted by whoever finds it: any copy of
/// any mod can put the game's value back, even if the one that lifted it is gone.
pub const CARRY_LIFT: i32 = 0x100;

/// Every carry-limit field of an inventory's query object: the limits, the kind-2/3 defaults the
/// inventory's reset puts back, and their maxima. All are lifted together, so a reset (which
/// clamps to the maximum and drops the weapons beyond the new limit) keeps the limit lifted.
const CARRY_FIELDS: [usize; 7] = [
    inv::CARRY_LIMITS[0],
    inv::CARRY_LIMITS[1],
    inv::CARRY_LIMITS[2],
    inv::CARRY_DEFAULTS[0],
    inv::CARRY_DEFAULTS[1],
    inv::CARRY_MAXIMA[0],
    inv::CARRY_MAXIMA[1],
];

/// `v` with the lift taken off (the game's own value), or `None` for a value that isn't a limit
/// VIper knows (negative or far above any lift).
pub const fn carry_unlifted(v: i32) -> Option<i32> {
    match v {
        0..CARRY_LIFT => Some(v),
        CARRY_LIFT..0x200 => Some(v - CARRY_LIFT),
        _ => None,
    }
}

/// Whether the ped's weapon carry limits are lifted (`None` without an inventory).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn carry_limits_lifted(ped: usize) -> Option<bool> {
    let inventory = inventory(ped);
    if !plausible(inventory) {
        return None;
    }
    let q = inventory + inv::QUERY;
    Some(inv::CARRY_LIMITS.iter().any(|&f| rd::<i32>(q + f) >= CARRY_LIFT && carry_unlifted(rd(q + f)).is_some()))
}

/// Lifts (`true`) or restores (`false`) the ped's weapon carry limits: how many weapons of each
/// carry kind it may hold (the "one per wheel slot" rule). Idempotent; `false` without an
/// inventory.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn set_carry_limits_lifted(ped: usize, lifted: bool) -> bool {
    let inventory = inventory(ped);
    if !plausible(inventory) {
        return false;
    }
    let q = inventory + inv::QUERY;
    for f in CARRY_FIELDS {
        if let Some(v) = carry_unlifted(rd::<i32>(q + f)) {
            wr(q + f, if lifted { v + CARRY_LIFT } else { v });
        }
    }
    true
}

/// Shows a short message on screen. `false` if the game's message queue isn't up.
pub fn show_text(text: &str) -> bool {
    // SAFETY: the queue global is pinned by a verified read site.
    let queue = unsafe { rd::<usize>(game_addr(g::UI_MSG_QUEUE)) };
    if queue == 0 {
        return false;
    }
    let mut s: Vec<u8> = text.bytes().filter(|&b| b != 0).take(250).collect();
    s.push(0);
    game_fn!(g::UI_SHOW_TEXT, fn(usize, *const u8))(queue, s.as_ptr());
    true
}

/// Whether the game defines a weapon (by its joaat name hash), whether or not its data is loaded.
pub fn weapon_exists(hash: u32) -> bool {
    // SAFETY: the registry global is pinned by a verified read site.
    let registry = unsafe { rd::<usize>(game_addr(g::ITEMDEF_REGISTRY)) };
    if registry == 0 {
        return false;
    }
    let rec = game_fn!(g::ITEMDEF_FIND, fn(usize, u32) -> usize)(registry, hash);
    // SAFETY: a record the game returned.
    rec != 0 && unsafe { rd::<u32>(rec + g::ITEMDEF_REC_TYPE) } == g::ITEM_TYPE_WEAPON
}

/// The 16-byte handle the game's script functions take for an entity.
///
/// # Safety
/// `ent` must be a live entity.
pub unsafe fn script_handle(ent: usize) -> [u64; 2] {
    let mut h = [0u64; 2];
    game_fn!(g::ENTITY_TO_SCRIPT_HANDLE, fn(usize, *mut [u64; 2], i32))(ent, &mut h, 2);
    h
}

/// A ped's inventory, or 0.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn inventory(ped: usize) -> usize {
    game_fn!(g::INVENTORY_GET, fn(u32) -> usize)(entity_id(ped))
}

/// The inventory item for a weapon hash, or 0.
///
/// # Safety
/// `inv` must be a live inventory.
pub unsafe fn find_item(inventory: usize, hash: u32) -> usize {
    let mut found = 0;
    if !for_each_item(inventory, |item, h| {
        if h == hash {
            found = item;
            false
        } else {
            true
        }
    }) {
        return found;
    }
    // No readable map: ask the game.
    let (mut slot, mut mode) = (-1i32, -1i32);
    game_fn!(g::INV_FIND_ITEM_BY_DEF, fn(usize, *const u32, *mut i32, *mut i32) -> usize)(
        inventory + inv::QUERY,
        &hash,
        &mut slot,
        &mut mode,
    )
}

/// Every inventory item with definition `hash` (a ped can hold more than one of a weapon).
///
/// # Safety
/// `inv` must be a live inventory.
pub unsafe fn find_items(inventory: usize, hash: u32) -> Vec<usize> {
    let mut out = Vec::new();
    if !for_each_item(inventory, |item, h| {
        if h == hash {
            out.push(item);
        }
        true
    }) {
        let one = find_item(inventory, hash);
        if one != 0 {
            out.push(one);
        }
    }
    out
}

/// Calls `f(item, def hash)` for each item in the inventory's map until it returns `false`.
/// Returns whether the map was readable (`true` also when `f` stopped the walk).
unsafe fn for_each_item(inventory: usize, mut f: impl FnMut(usize, u32) -> bool) -> bool {
    let c = rd::<usize>(inventory + inv::CONTAINER);
    if !plausible(c) {
        return false;
    }
    let n = rd::<u32>(c + inv::MAP_GROUP_COUNT) as usize;
    let groups = rd::<usize>(c + inv::MAP_GROUPS);
    if !(1..=4096).contains(&n) || !plausible(groups) {
        return false;
    }
    for gi in 0..n {
        let grp = groups + gi * inv::MAP_GROUP_SIZE;
        for j in 0..16 {
            if rd::<u8>(grp + j) >= 0x80 {
                continue;
            }
            let item = rd::<usize>(grp + 16 + j * 24 + 16);
            if !plausible(item) {
                continue;
            }
            let def = rd::<usize>(item + inv::ITEM_DEF);
            if plausible(def) && !f(item, rd::<u32>(def + inv::DEF_HASH)) {
                return true;
            }
        }
    }
    true
}

/// Queues a weapon item with `ammo` into an inventory, the way pickups do. Returns whether the
/// inventory accepted the request; the item appears shortly after.
///
/// # Safety
/// `inv` must be a live inventory and `hash` a weapon the game knows.
pub unsafe fn add_weapon_item(inventory: usize, hash: u32, ammo: u32) -> bool {
    let add = game_fn!(g::INV_ADD_WEAPON, fn(usize, *mut u32, *const u8, *const u8));
    let mut req = Block::<{ inv::GIVE_REQ_SIZE }>::new();
    req.put(inv::GIVE_WEAPON_HASH, hash);
    req.put(inv::GIVE_REASON, inv::REASON_PICKUP);
    req.put(inv::GIVE_AMMO, ammo.min(i32::MAX as u32) as i32);
    req.put(inv::GIVE_SLOT_HINT, inv::SLOT_NONE);
    let mut cb = Block::<{ inv::CALLBACK_SIZE }>::new();
    let mut txn = 0u32;
    add(inventory + inv::QUERY, &mut txn, req.ptr(), cb.ptr());
    txn != 0
}

/// Queues `count` more of a stackable item (an ammo type, by hash) into an inventory.
///
/// # Safety
/// `inventory` must be a live inventory.
pub unsafe fn add_items(inventory: usize, hash: u32, count: u32, reason: u32) -> bool {
    let obj = rd::<usize>(inventory + inv::TXN_OBJECT);
    if !plausible(obj) || count == 0 {
        return false;
    }
    let (mut id, flags) = (0u32, 0u8);
    game_fn!(g::INV_ADD_ITEMS, fn(usize, *mut u32, u32, i64, u32, *const u8))(obj, &mut id, hash, count as i64, reason, &flags);
    true
}

/// Queues the removal of one inventory item (by its key) through an inventory transaction, the way
/// the game removes items. Returns whether the transaction was queued.
///
/// # Safety
/// `inventory` must be a live inventory and `item` one of its items.
pub unsafe fn remove_item(inventory: usize, item: usize, reason: u32) -> bool {
    let obj = rd::<usize>(inventory + inv::TXN_OBJECT);
    let def = rd::<usize>(item + inv::ITEM_DEF);
    if !plausible(obj) || !plausible(def) {
        return false;
    }
    let mut txn = game_fn!(g::INV_BEGIN_TXN, fn(usize, u32, u8) -> usize)(obj, reason, 0);
    if txn == 0 {
        return false;
    }
    let mut op = Block::<{ inv::REMOVE_OP_SIZE }>::new();
    op.put(inv::REMOVE_OP_REASON, reason);
    op.put(inv::REMOVE_OP_KEY, rd::<[u64; 2]>(item + inv::ITEM_KEY));
    op.put(inv::REMOVE_OP_COUNT, 1i64);
    op.put(inv::REMOVE_OP_HASH, rd::<u32>(def + inv::DEF_HASH));
    game_fn!(g::INV_TXN_REMOVE, fn(usize, *mut u8, u8) -> bool)(txn, op.ptr(), 0);
    let mut id = 0u32;
    game_fn!(g::INV_SUBMIT_TXN, fn(usize, *mut u32, *mut usize))(obj, &mut id, &mut txn);
    txn != 0
}

/// How many items of definition `hash` an inventory holds.
///
/// # Safety
/// `inv` must be a live inventory.
pub unsafe fn item_count(inventory: usize, hash: u32) -> u32 {
    game_fn!(g::INV_ITEM_COUNT, fn(usize, u32) -> i32)(inventory + inv::QUERY, hash).max(0) as u32
}

/// Queues `count` items of definition `hash` into an inventory (any item, the way pickups add
/// one). Returns whether the inventory accepted the transaction.
///
/// # Safety
/// `inv` must be a live inventory and `hash` an item the game defines.
pub unsafe fn give_items(inventory: usize, hash: u32, count: u32) -> bool {
    let query2 = rd::<usize>(inventory + inv::QUERY + 8);
    if count == 0 || !plausible(query2) {
        return false;
    }
    let none = rd::<u32>(game_addr(g::INV_TXN_NONE));
    let mut txn = none;
    let flag = 0u8;
    game_fn!(g::INV_ADD_ITEMS_CHECKED, fn(usize, *mut u32, u32, i64, u32, *const u8))(query2, &mut txn, hash, count as i64, g::ITEM_ADD_REASON, &flag);
    txn != none
}

/// Queues the removal of `count` items of definition `hash` (fewer if it holds fewer). Returns
/// whether the inventory accepted the transaction.
///
/// # Safety
/// `inv` must be a live inventory.
pub unsafe fn take_items(inventory: usize, hash: u32, count: u32) -> bool {
    if count == 0 {
        return false;
    }
    let none = rd::<u32>(game_addr(g::INV_TXN_NONE));
    let mut txn = none;
    game_fn!(g::INV_REMOVE_ITEMS, fn(usize, *mut u32, u32, i64, u32, i32))(
        inventory + inv::QUERY,
        &mut txn,
        hash,
        count as i64,
        g::ITEM_REMOVE_REASON,
        0,
    );
    txn != none
}

/// The local player's balances, from the game's own wallet getters (see [`g::WALLET_LOCAL_CASH`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalletBalances {
    pub cash: i64,
    pub bank: i64,
    pub stash: i64,
    pub total: i64,
}

/// Reads the local player's balances. All 0 while there is no player ped or inventory: the getters
/// check both.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn wallet_balances() -> WalletBalances {
    WalletBalances {
        cash: game_fn!(g::WALLET_LOCAL_CASH, fn() -> i64)(),
        bank: game_fn!(g::WALLET_LOCAL_BANK, fn() -> i64)(),
        stash: game_fn!(g::WALLET_LOCAL_STASH, fn() -> i64)(),
        total: game_fn!(g::WALLET_LOCAL_TOTAL, fn() -> i64)(),
    }
}

/// The definition hashes of every item in an inventory (each once), read from its item map.
///
/// # Safety
/// `inv` must be a live inventory.
pub unsafe fn item_hashes(inventory: usize) -> Vec<u32> {
    let mut out = Vec::new();
    let c = rd::<usize>(inventory + inv::CONTAINER);
    if !plausible(c) {
        return out;
    }
    let n = rd::<u32>(c + inv::MAP_GROUP_COUNT) as usize;
    let groups = rd::<usize>(c + inv::MAP_GROUPS);
    if !(1..=4096).contains(&n) || !plausible(groups) {
        return out;
    }
    for gi in 0..n {
        let grp = groups + gi * inv::MAP_GROUP_SIZE;
        for j in 0..16 {
            if rd::<u8>(grp + j) >= 0x80 {
                continue;
            }
            let item = rd::<usize>(grp + 16 + j * 24 + 16);
            if !plausible(item) {
                continue;
            }
            let def = rd::<usize>(item + inv::ITEM_DEF);
            if plausible(def) {
                let h = rd::<u32>(def + inv::DEF_HASH);
                if h != 0 && !out.contains(&h) {
                    out.push(h);
                }
            }
        }
    }
    out
}

/// An item definition: `(type hash, name label)`, or `None` if the game defines no such item.
pub fn item_def(hash: u32) -> Option<(u32, u32)> {
    // SAFETY: the registry global is pinned by a verified read site; the record is the game's.
    unsafe {
        let registry = rd::<usize>(game_addr(g::ITEMDEF_REGISTRY));
        if registry == 0 {
            return None;
        }
        let rec = game_fn!(g::ITEMDEF_FIND, fn(usize, u32) -> usize)(registry, hash);
        if rec == 0 {
            return None;
        }
        let mut label = hash;
        game_fn!(g::ITEMDEF_NAME_LABEL, fn(u32, *mut u32, u8) -> bool)(hash, &mut label, 0);
        Some((rd::<u32>(rec + g::ITEMDEF_REC_TYPE), label))
    }
}

/// A ped's weapon manager, or 0.
unsafe fn weapon_manager(ped: usize) -> usize {
    game_fn!(g::PED_WEAPON_MGR_COMPONENT, fn(u32) -> usize)(entity_id(ped))
}

/// Whether the ped may hold weapons (`None` if it has no weapon manager).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn weapons_enabled(ped: usize) -> Option<bool> {
    let wm = weapon_manager(ped);
    (wm != 0).then(|| rd::<u8>(wm + g::WEAPON_MGR_ENABLED) & g::WEAPON_MGR_ENABLED_BIT != 0)
}

/// Game clock timestamp (ms) of the last shot fired by `ped` (`None` if no weapon manager).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn ped_last_fired_ms(ped: usize) -> Option<u32> {
    let wm = weapon_manager(ped);
    (wm != 0).then(|| rd::<u32>(wm + g::WEAPON_MGR_LAST_FIRED_MS))
}

/// Lets the ped hold weapons, through the game's own setter. Without it no weapon object is created
/// when a weapon is equipped.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn enable_weapons(ped: usize) {
    let h = script_handle(ped);
    if h[0] != 0 {
        game_fn!(g::PED_SET_WEAPONS_ENABLED, fn(*const [u64; 2], u64))(&h, 1);
    }
}

/// Asks the ped to draw an inventory item into its right hand. Tries the equip component's request
/// first (what works for the local player), then the script equip function. Returns whether the
/// direct request was accepted.
///
/// # Safety
/// `ped` must be a live `CPed` and `item` one of its inventory items.
pub unsafe fn draw_item(ped: usize, item: usize) -> bool {
    let id = entity_id(ped);
    let equip = game_fn!(g::EQUIP_COMPONENT, fn(u32) -> usize)(id);
    let wm = weapon_manager(ped);
    let key = (item + inv::ITEM_KEY) as *const u8;
    if equip != 0 && wm != 0 {
        let mut req = Block::<{ inv::EQUIP_REQ_SIZE }>::new();
        req.put(
            0,
            if rd::<u8>(wm + g::WEAPON_MGR_EQUIP_MODE) & 0x10 != 0 {
                1u32
            } else {
                2u32
            },
        );
        req.put(4, 3u32);
        req.put(0x0D, 1u8);
        req.put(0x0E, 1u8);
        if game_fn!(g::EQUIP_REQUEST, fn(usize, *const u8, u32, *mut u8) -> u8)(equip + inv::EQUIP_TARGET, key, 0, req.ptr()) != 0 {
            return true;
        }
    }
    let (k0, k1) = (rd::<u64>(item + inv::ITEM_KEY), rd::<u64>(item + inv::ITEM_KEY + 8));
    let key4: [u32; 4] = [(k0 >> 32) as u32, k0 as u32, (k1 >> 32) as u32, k1 as u32];
    // (ped, key, a3 = 0, slot = 0, instant = false, force = true, mode = 0)
    game_fn!(g::EQUIP_INVENTORY_WEAPON, fn(usize, *const u32, i32, i32, u8, u8, i32))(ped, key4.as_ptr(), 0, 0, 0, 1, 0);
    false
}

/// What the ped holds, as the HUD reads it (0 = nothing). Not always the weapon's own name hash.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn held_weapon(ped: usize) -> u32 {
    let wm = weapon_manager(ped);
    if wm == 0 {
        return 0;
    }
    let get = game_fn!(g::EQUIP_SLOTS_GET_WEAPON_HASH, fn(usize, u32) -> u32);
    let slots = wm + g::WEAPON_MGR_EQUIP_SLOTS;
    let (a, b) = (get(slots, 0), get(slots, 1));
    if a != b {
        a ^ b
    } else {
        a
    }
}

// --- Wanted level ---------------------------------------------------------------------------------------

/// The ped's wanted component, or 0 (only players have one).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn wanted_component(ped: usize) -> usize {
    game_fn!(g::WANTED_COMPONENT, fn(u32) -> usize)(entity_id(ped))
}

/// The ped's wanted level (0 without a wanted component).
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn wanted_level(ped: usize) -> u32 {
    let w = wanted_component(ped);
    if w == 0 {
        0
    } else {
        rd::<i32>(w + g::WANTED_CURRENT_LEVEL).clamp(0, g::WANTED_MAX_LEVEL as i32) as u32
    }
}

/// Clears the player's wanted level thoroughly: regular stars, police pursuit tasks, all three
/// wanted/APB incident slots (including the red wanted / recognition state), vehicle and clothing
/// recognition, witnessed-crime records, and the HUD clear event.
///
/// # Safety
/// `ped` must be a live player `CPed`.
pub unsafe fn clear_wanted_level(ped: usize) {
    // `WANTED_CLEAR_FOR_PLAYER` drops the regular wanted level to 0 and queues the HUD clear
    // event, but passes `r8b = 0` to `0x145828B60`, leaving the red wanted / recognition / APB
    // state intact.
    game_fn!(g::WANTED_CLEAR_FOR_PLAYER, fn(usize))(ped);
    // `WANTED_SET_LEVEL(ped, 0, ...)` jumps to `0x142367780` -> `0x1423679F0(wanted, 1)`.
    // Because `WANTED_CURRENT_LEVEL` is now 0, it also runs `0x142AF50A0` (clearing entity /
    // vehicle / ped recognition), clears cop tasks, clears vehicle recognition (`0x142D475E0`),
    // calls `0x145828B60(..., 4, 1)` to wipe all three APB/incident slots, and clears
    // witnessed-crime / clothing recognition records.
    game_fn!(g::WANTED_SET_LEVEL, fn(usize, i32, u8, u8, u8))(ped, 0, 1, 1, 1);
}

/// Sets the ped's wanted level at once, as the set-wanted script command does:
/// `Wanted_SetLevelForPed(ped, level, 1, 1, 1)`. 0 clears thoroughly.
///
/// # Safety
/// `ped` must be a live player `CPed`.
pub unsafe fn set_wanted_level(ped: usize, level: u32) {
    let level = level.min(g::WANTED_MAX_LEVEL) as i32;
    game_fn!(g::WANTED_SET_LEVEL, fn(usize, i32, u8, u8, u8))(ped, level, 1, 1, 1);
}

/// The highest wanted level the game currently allows.
pub fn max_wanted_level() -> u32 {
    // SAFETY: a game global, pinned by the verified setter.
    let v = unsafe { core::ptr::read_volatile(game_addr(g::WANTED_MAX_LEVEL_GLOBAL) as *const i32) };
    v.clamp(0, g::WANTED_MAX_LEVEL as i32) as u32
}

/// Sets the highest wanted level (clamped to the game's maximum, as the script command does).
/// 0 means the player can't become wanted.
pub fn set_max_wanted_level(max: u32) {
    game_fn!(g::WANTED_SET_MAX_LEVEL, fn(i32))(max.min(g::WANTED_MAX_LEVEL) as i32);
}

/// Whether crimes by the ped are ignored (no wanted points). `None` without a wanted component.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn ignored_by_police(ped: usize) -> Option<bool> {
    let w = wanted_component(ped);
    (w != 0).then(|| rd::<u32>(w + g::WANTED_FLAGS) & g::WANTED_IGNORE_CRIMES != 0)
}

/// Sets or clears the "crimes ignored" flag. Returns `false` without a wanted component.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn set_ignored_by_police(ped: usize, ignored: bool) -> bool {
    let w = wanted_component(ped);
    if w == 0 {
        return false;
    }
    let f = rd::<u32>(w + g::WANTED_FLAGS);
    wr::<u32>(
        w + g::WANTED_FLAGS,
        if ignored {
            f | g::WANTED_IGNORE_CRIMES
        } else {
            f & !g::WANTED_IGNORE_CRIMES
        },
    );
    true
}

/// Whether the persistent "everyone ignores player" flag (`CWantedComp + 0x10` bit 20) is set.
/// `None` without a wanted component.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn ignored_by_everyone(ped: usize) -> Option<bool> {
    let w = wanted_component(ped);
    (w != 0).then(|| rd::<u32>(w + g::WANTED_PERSISTENT_FLAGS) & g::WANTED_IGNORE_EVERYONE != 0)
}

/// Sets or clears the persistent AI perception/detection ignore flags in `CWantedComp + 0x10`
/// (`WANTED_IGNORE_EVERYONE_MASK`).
///
/// Intentionally does **not** set `g_bEveryoneIgnoresPlayer` (`0x09E4_0A60`) to `true`:
/// `0x00D1_2C71` already sets all five AI perception ignore flags directly from
/// `WANTED_IGNORE_EVERYONE_MASK`, whereas `g_bEveryoneIgnoresPlayer == true` also trips
/// `0x0123_5CC0` (entity interaction gate for Buildings/Vehicles/Peds/Objects), which breaks
/// doors and keypads. Clearing it to `false` here also recovers sessions where an older build
/// left it set.
///
/// # Safety
/// `ped` must be a live `CPed`.
pub unsafe fn set_ignored_by_everyone(ped: usize, ignored: bool) -> bool {
    let w = wanted_component(ped);
    if w == 0 {
        return false;
    }
    let f = rd::<u32>(w + g::WANTED_PERSISTENT_FLAGS);
    wr::<u32>(
        w + g::WANTED_PERSISTENT_FLAGS,
        if ignored {
            f | g::WANTED_IGNORE_EVERYONE_MASK
        } else {
            f & !g::WANTED_IGNORE_EVERYONE_MASK
        },
    );
    game_fn!(g::SET_EVERYONE_IGNORE_GLOBAL, fn(bool))(false);
    true
}

static NEVER_WANTED_PATCHED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Whether this mod currently has the runtime never-wanted code patches installed.
pub fn is_never_wanted_patched() -> bool {
    NEVER_WANTED_PATCHED.load(core::sync::atomic::Ordering::Acquire)
}

/// Installs (`on == true`) or reverts (`on == false`) the reversible inline code patches that
/// enforce "Never wanted" without polling:
///
/// 1. [`g::WANTED_GET_MAX_POINTS`] (`0x009A_F480`): `xor eax, eax; nop*4; ret` — clamps all
///    `CWantedComp` and APB/incident point writes (`Wanted_SetPoints`, `Incident_SetPoints`,
///    `Wanted_Update`, `Incident_Update`) to `0` even if missions/scripts raise `g_WantedMaxLevel`.
/// 2. [`g::WANTED_GET_MAX_LEVEL`] (`0x00E6_B1B0`): `xor eax, eax; nop*4; ret` — makes
///    `Wanted_IsEnabled` return `false` and prevents `0x0236_7300` from bumping wanted level.
/// 3. [`g::WANTED_IGNORE_READ`] (`0x000E_A540`, `Wanted_IgnoresCrimes`): 2-byte `jmp short +0x1f`
///    to its own `mov al, 1; jmp ret` epilogue at `+0x21` — ignores all crimes including
///    `edx != 0` (unignorable) crimes, across character switches and respawns.
///
/// Returns `true` if all patches are in the requested state. Fails safely (rolling back any
/// partial patch on enable) if the host Win32 API is unavailable or the bytes do not match.
///
/// # Safety
/// Must be called on the runtime's home thread inside a linked game image.
pub unsafe fn set_never_wanted_patch(on: bool) -> bool {
    use core::sync::atomic::Ordering;

    const RET_ZERO_8: [u8; 8] = [0x31, 0xc0, 0x90, 0x90, 0x90, 0x90, 0xc3, 0xcc];
    const IGNORE_ORIG_2: [u8; 2] = [0x85, 0xd2];
    const IGNORE_PATCH_2: [u8; 2] = [0xeb, 0x1f];
    const IGNORE_EPILOGUE_OFF: usize = 0x21;
    const IGNORE_EPILOGUE_BYTES: [u8; 4] = [0xb0, 0x01, 0xeb, 0xf7];

    let base = crate::hooks::game_base();
    let size = crate::hooks::game_size();
    if base == 0 {
        return false;
    }

    if on {
        let epi_rva = g::WANTED_IGNORE_READ.rva as usize + IGNORE_EPILOGUE_OFF;
        if epi_rva + IGNORE_EPILOGUE_BYTES.len() > size {
            return false;
        }
        let epi = core::slice::from_raw_parts(
            (base + epi_rva) as *const u8,
            IGNORE_EPILOGUE_BYTES.len(),
        );
        if epi != IGNORE_EPILOGUE_BYTES {
            crate::log!("never_wanted patch skipped: Wanted_IgnoresCrimes epilogue mismatch");
            return false;
        }
    }

    let r1 = crate::hooks::patch_bytes(
        base,
        size,
        g::WANTED_GET_MAX_POINTS.rva,
        g::WANTED_GET_MAX_POINTS.bytes,
        &RET_ZERO_8,
        on,
    );
    if let Err(e) = r1 {
        crate::log!("never_wanted patch (max points) failed: {e}");
        return false;
    }

    let r2 = crate::hooks::patch_bytes(
        base,
        size,
        g::WANTED_GET_MAX_LEVEL.rva,
        g::WANTED_GET_MAX_LEVEL.bytes,
        &RET_ZERO_8,
        on,
    );
    if let Err(e) = r2 {
        crate::log!("never_wanted patch (max level) failed: {e}");
        if on {
            let _ = crate::hooks::patch_bytes(
                base,
                size,
                g::WANTED_GET_MAX_POINTS.rva,
                g::WANTED_GET_MAX_POINTS.bytes,
                &RET_ZERO_8,
                false,
            );
        }
        return false;
    }

    let r3 = crate::hooks::patch_bytes(
        base,
        size,
        g::WANTED_IGNORE_READ.rva,
        &IGNORE_ORIG_2,
        &IGNORE_PATCH_2,
        on,
    );
    if let Err(e) = r3 {
        crate::log!("never_wanted patch (ignore crimes) failed: {e}");
        if on {
            let _ = crate::hooks::patch_bytes(
                base,
                size,
                g::WANTED_GET_MAX_LEVEL.rva,
                g::WANTED_GET_MAX_LEVEL.bytes,
                &RET_ZERO_8,
                false,
            );
            let _ = crate::hooks::patch_bytes(
                base,
                size,
                g::WANTED_GET_MAX_POINTS.rva,
                g::WANTED_GET_MAX_POINTS.bytes,
                &RET_ZERO_8,
                false,
            );
        }
        return false;
    }

    NEVER_WANTED_PATCHED.store(on, Ordering::Release);
    true
}

// --- The game's vehicle cheat -----------------------------------------------------------------------------

/// Runs the game's vehicle-cheat effect for a model: it loads the model synchronously and queues the
/// vehicle next to the player (it appears shortly after; no handle). It replaces the previous cheat
/// vehicle and marks the profile as having used cheats, like the game's own cheats.
///
/// The model must be a vehicle model the game knows (see [`lookup_model`]).
pub fn cheat_spawn_vehicle(model_hash: u64) {
    game_fn!(g::CHEAT_SPAWN_VEHICLE, fn(u64))(model_hash);
}

pub mod controls;
pub mod files;
pub mod fire;
pub mod gun;

// --- Relationship groups -------------------------------------------------------------------------------

/// The relationship group object with `hash` (0 if the game has no such group).
pub fn relationship_group(hash: u32) -> usize {
    game_fn!(g::RELATIONSHIP_GROUP_FIND, fn(u32) -> usize)(hash)
}

/// The hashes of every relationship group the game has, read from the sorted table the group
/// lookup searches (its location comes from the lookup's own verified code).
pub fn relationship_groups() -> Vec<u32> {
    use g::relationship_groups as rg;
    let f = game_addr(g::RELATIONSHIP_GROUP_FIND.rva);
    // SAFETY: the patcher verified the lookup's first instructions, so the two displacements are
    // the ones the game itself uses; the table is only read within the count it keeps.
    unsafe {
        let count_at = (f + rg::COUNT_NEXT).wrapping_add_signed(rd::<i32>(f + rg::COUNT_DISP) as isize);
        let table_at = (f + rg::TABLE_NEXT).wrapping_add_signed(rd::<i32>(f + rg::TABLE_DISP) as isize);
        let n = rd::<u16>(count_at) as usize;
        let table = rd::<usize>(table_at);
        if n == 0 || n > 4096 || !plausible(table) {
            return Vec::new();
        }
        (0..n).map(|i| rd::<u32>(table + i * rg::ENTRY)).collect()
    }
}

pub mod gameui;

// ---------------------------------------------------------------------------------------------
// Outfits
// ---------------------------------------------------------------------------------------------

/// The items (`hash, variant`) of outfit handle `h`, or `None` if the handle is stale. Holds the
/// outfit pool's lock while it reads.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn outfit_items(h: u32) -> Option<alloc::vec::Vec<[u32; 2]>> {
    use viper_layout::game::outfit as o;
    let lock = game_addr(g::OUTFIT_LOCK);
    let enter: extern "C" fn(usize) = core::mem::transmute(game_addr(g::LOCK_ENTER.rva));
    let leave: extern "C" fn(usize) = core::mem::transmute(game_addr(g::LOCK_LEAVE.rva));
    let lookup: extern "C" fn(u32) -> usize = core::mem::transmute(game_addr(g::OUTFIT_LOOKUP.rva));
    enter(lock);
    let e = lookup(h);
    let r = (e != 0).then(|| {
        let n = rd::<u32>(e + o::ITEM_COUNT).min(o::MAX_ITEMS) as usize;
        let p = rd::<usize>(e + o::ITEMS);
        if p == 0 {
            return alloc::vec::Vec::new();
        }
        (0..n).map(|i| [rd::<u32>(p + 8 * i), rd::<u32>(p + 8 * i + 4)]).collect()
    });
    leave(lock);
    r
}

/// Starts streaming outfit `h`'s items in (as the script command does, without its script
/// callback). Returns whether the game took the request.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn outfit_request(h: u32) -> bool {
    // Two empty 32-byte completion functors, as the game's own apply path passes.
    let done = [0u64; 4];
    let failed = [0u64; 4];
    let f: extern "C" fn(u32, i32, *const u64, *const u64) -> bool =
        core::mem::transmute(game_addr(g::OUTFIT_REQUEST.rva));
    f(h, g::outfit::OWNER_SCRIPT, done.as_ptr(), failed.as_ptr())
}

/// Builds a per-model outfit reference (default outfit when `asset_hash` is `None`, or a specific
/// per-model dictionary asset when `Some`) and starts streaming it. Returns the 12-byte outfit
/// request handle packed into two `u64` script slots, or `None` if the model has no such outfit.
///
/// # Safety
/// Inside the hook, in a verified game.
pub unsafe fn stream_ped_model_outfit(model_hash: u64, asset_hash: Option<u32>) -> Option<[u64; 2]> {
    let mut ref12 = [0u8; 16];
    match asset_hash {
        None => {
            let f: extern "C" fn(*mut u8, u64, usize) =
                core::mem::transmute(game_addr(g::PED_DEFAULT_OUTFIT_REF.rva));
            f(ref12.as_mut_ptr(), model_hash, 0);
        }
        Some(h) => {
            let f: extern "C" fn(*mut u8, u64, u32) =
                core::mem::transmute(game_addr(g::PED_ASSET_OUTFIT_REF.rva));
            f(ref12.as_mut_ptr(), model_hash, h);
        }
    }
    let resolved_hash = u32::from_le_bytes([ref12[0], ref12[1], ref12[2], ref12[3]]);
    if resolved_hash == 0 {
        return None;
    }

    let mut req12 = [0u8; 16];
    let z16 = [0u8; 16];
    let z32a = [0u8; 32];
    let z32b = [0u8; 32];
    let stream: extern "C" fn(*mut u8, *const u8, u8, *const u8, *const u8, *const u8) =
        core::mem::transmute(game_addr(g::OUTFIT_REF_STREAM.rva));
    stream(req12.as_mut_ptr(), ref12.as_ptr(), 0x1d, z16.as_ptr(), z32a.as_ptr(), z32b.as_ptr());

    let lo = u64::from_le_bytes(req12[0..8].try_into().unwrap());
    let hi = u32::from_le_bytes(req12[8..12].try_into().unwrap()) as u64;
    if lo == 0 && hi == 0 {
        return None;
    }
    Some([lo, hi])
}

// --- Cutscenes (animated scenes) -----------------------------------------------------------------------

/// One animated scene, as the scene manager holds it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnimSceneInfo {
    pub id: u32,
    pub ptr: usize,
    pub name_hash: u32,
    pub kind: u32,
    pub state: u32,
    pub time: f32,
    pub duration: f32,
    /// The definition's flag byte, and whether it allows skipping (cutscenes do).
    pub def_flags: u8,
    pub def_skippable: bool,
    /// The script let it be skipped.
    pub script_skippable: bool,
    pub was_skipped: bool,
    /// The game would let it be skipped now (the can-skip script command's answer).
    pub can_skip: bool,
}

/// A copy of every scene's fields, read under the scene manager's reader lock (the way the game's
/// own "is a cutscene running" query reads them). No scene lock is taken here.
fn read_scenes() -> Vec<AnimSceneInfo> {
    use g::anim_scene as a;
    let mut out = Vec::new();
    // SAFETY: the manager is a game global pinned by a verified site; its map is read under its
    // reader lock and every pointer is checked.
    unsafe {
        let mgr = rd::<usize>(game_addr(g::ANIM_SCENE_MANAGER));
        if !plausible(mgr) {
            return out;
        }
        let lock = game_addr(g::ANIM_SCENE_MANAGER_LOCK);
        let mut guard = 0usize;
        game_fn!(g::READ_LOCK_ENTER, fn(*mut usize, usize))(&mut guard, lock);
        let groups = rd::<u32>(mgr + a::MGR_GROUP_COUNT) as usize;
        let base = rd::<usize>(mgr + a::MGR_GROUPS);
        if plausible(base) && groups <= 64 {
            for gi in 0..groups {
                let grp = base + a::MGR_GROUP_SIZE * gi;
                for j in 0..16 {
                    if rd::<u8>(grp + j) >= 0x80 {
                        continue;
                    }
                    let e = grp + 16 + 16 * j;
                    let (id, scene) = (rd::<u32>(e), rd::<usize>(e + 8));
                    if !plausible(scene) {
                        continue;
                    }
                    let def = rd::<usize>(scene + a::DEFINITION);
                    let flags = rd::<u8>(scene + a::FLAGS_496);
                    let def_flags = if plausible(def) { rd::<u8>(def + a::DEF_FLAGS) } else { 0 };
                    out.push(AnimSceneInfo {
                        id,
                        ptr: scene,
                        name_hash: rd::<u32>(scene + a::NAME_HASH),
                        kind: rd::<u32>(scene + a::KIND),
                        state: rd::<u32>(scene + a::STATE),
                        time: rd::<f32>(scene + a::TIME),
                        duration: rd::<f32>(scene + a::DURATION),
                        def_flags,
                        def_skippable: def_flags & a::DEF_SKIPPABLE != 0,
                        script_skippable: flags & a::SKIPPABLE_BY_SCRIPT != 0,
                        was_skipped: flags & a::WAS_SKIPPED != 0,
                        can_skip: false,
                    });
                }
            }
        }
        game_fn!(g::READ_LOCK_LEAVE, fn(usize))(lock);
    }
    out
}

// --- Particle effects -----------------------------------------------------------------------------------

/// The name hashes of every particle effect in the loaded effect lists, with the list's slot.
pub fn particle_effects() -> Vec<(u16, u32)> {
    use g::ptfx_list as l;
    let mut out = Vec::new();
    // SAFETY: game globals pinned by verified sites; read-only walk with bounds and pointer checks.
    unsafe {
        let used = game_addr(g::PTFX_LISTS_USED);
        let disabled = game_addr(g::PTFX_LISTS_DISABLED);
        for i in 0..g::PTFX_LIST_ENTRIES {
            let w = i / 64;
            let bits = rd::<u64>(used + 8 * w) & !rd::<u64>(disabled + 8 * w);
            if bits & (1 << (i % 64)) == 0 {
                continue;
            }
            let slot = rd::<u16>(game_addr(g::PTFX_LIST_SLOTS) + 2 * i);
            let list = rd::<usize>(game_addr(g::PTFX_LISTS) + 8 * slot as usize);
            if !plausible(list) {
                continue;
            }
            let dict = rd::<usize>(list + l::RULES);
            if !plausible(dict) {
                continue;
            }
            let n = rd::<u16>(dict + l::RULE_COUNT) as usize;
            let hashes = rd::<usize>(dict + l::RULE_HASHES);
            if n == 0 || n > 4096 || !plausible(hashes) {
                continue;
            }
            for k in 0..n {
                out.push((slot, rd::<u32>(hashes + 4 * k)));
            }
        }
    }
    out
}

/// A scene reference as the script commands take it.
#[repr(C)]
struct SceneRef([u32; 4]);

fn scene_ref(id: u32) -> SceneRef {
    let mut r = SceneRef([0; 4]);
    r.0[g::anim_scene::REF_ID / 4] = id;
    r
}

/// The can-skip script command for a scene id (it does its own locking).
fn can_skip(id: u32) -> bool {
    game_fn!(g::ANIM_SCENE_CAN_SKIP, fn(*const SceneRef) -> u8)(&scene_ref(id)) != 0
}

/// Every animated scene the game is running. Asks whether each cutscene playing can be skipped now.
pub fn anim_scenes() -> Vec<AnimSceneInfo> {
    let mut v = read_scenes();
    for s in v.iter_mut() {
        if s.def_skippable && s.script_skippable && !s.was_skipped && is_cutscene(s) {
            s.can_skip = can_skip(s.id);
        }
    }
    v
}

/// Whether a scene is a cutscene being played: its definition is a cutscene's or skippable
/// (ambient scenes are neither) and it is starting or playing.
pub fn is_cutscene(s: &AnimSceneInfo) -> bool {
    use g::anim_scene as a;
    s.def_flags & (a::DEF_CUTSCENE | a::DEF_SKIPPABLE) != 0 && (a::STATE_STARTING..=a::STATE_PLAYING).contains(&s.state)
}

/// The render state of each cutscene camera director (`None` if it doesn't exist), see
/// [`g::camera_director`].
pub fn cutscene_camera_states() -> [Option<(u32, bool)>; 3] {
    use g::camera_director as c;
    g::ANIM_SCENE_DIRECTORS.map(|global| {
        // SAFETY: game globals pinned by verified sites.
        unsafe {
            let d = rd::<usize>(game_addr(global));
            plausible(d).then(|| (rd::<u32>(d + c::RENDER_STATE), rd::<u8>(d + c::SUSPENDED) != 0))
        }
    })
}

/// Whether a cutscene camera is showing (an animated scene's camera renders the picture).
pub fn cutscene_camera_active() -> bool {
    cutscene_camera_states().iter().flatten().any(|&(state, suspended)| !suspended && state != g::camera_director::NOT_RENDERING)
}

/// Skips every cutscene that the game lets the player skip now, through the skip script command
/// (what holding the skip button runs). Returns how many were skipped. `force` first marks the
/// cutscenes skippable for the script (for scenes whose script hasn't offered the skip yet).
pub fn skip_cutscenes(force: bool) -> u32 {
    use g::anim_scene as a;
    let mut n = 0;
    for s in read_scenes() {
        // A scene is skipped once, as the button does; skipping a skipped scene again isn't
        // something the game does.
        if !is_cutscene(&s) || s.was_skipped {
            continue;
        }
        if force && !s.script_skippable {
            // SAFETY: a flag byte of a scene that was live a moment ago, set the way the game's
            // own "skip allowed" event sets it; the can-skip command below re-resolves the scene.
            unsafe {
                if read_scenes().iter().any(|t| t.id == s.id && t.ptr == s.ptr) {
                    let f = (s.ptr + a::FLAGS_496) as *mut u8;
                    *f |= a::SKIPPABLE_BY_SCRIPT;
                }
            }
        }
        if can_skip(s.id) {
            game_fn!(g::ANIM_SCENE_SKIP, fn(*const SceneRef))(&scene_ref(s.id));
            n += 1;
        }
    }
    n
}

// --- Texture dictionaries and runtime textures ---------------------------------------------------------

use g::{tex_request as tr, txd, txd_store as ts};

fn txd_store() -> usize {
    game_addr(g::TXD_STORE)
}

/// The 64-bit key the texture dictionary store files a dictionary under.
pub fn txd_key(name: &str) -> u64 {
    let mut s: Vec<u8> = name.bytes().filter(|&b| b != 0).collect();
    s.push(0);
    game_fn!(g::HASH64_NS, fn(u32, *const u8) -> u64)(2, s.as_ptr())
}

/// The store slot of a texture dictionary (loaded or not), by key.
pub fn txd_slot(key: u64) -> Option<u32> {
    // SAFETY: the store's map, read as the game's own lookups do; chains are bounded.
    unsafe {
        let store = txd_store();
        let (entries, buckets) = (rd::<usize>(store + ts::MAP_ENTRIES), rd::<usize>(store + ts::MAP_BUCKETS));
        let n = rd::<u32>(store + ts::MAP_BUCKET_COUNT);
        if !plausible(entries) || !plausible(buckets) || n == 0 {
            return None;
        }
        let mut i = rd::<u32>(buckets + 4 * (key % n as u64) as usize);
        for _ in 0..4096 {
            if i == u32::MAX {
                return None;
            }
            let e = entries + 16 * i as usize;
            if rd::<u64>(e) == key {
                let s = rd::<u32>(e + 8);
                let slot = s & ts::SLOT_MASK;
                return (s != u32::MAX && slot != ts::SLOT_MASK && slot < rd::<u32>(store + ts::SLOT_COUNT)).then_some(slot);
            }
            i = rd::<u32>(e + 12);
        }
        None
    }
}

/// The dictionary in a store slot (0 while it isn't loaded).
pub fn txd_dict(slot: u32) -> usize {
    // SAFETY: a slot below the store's count; the slot array is the game's.
    unsafe {
        let store = txd_store();
        if slot >= rd::<u32>(store + ts::SLOT_COUNT) {
            return 0;
        }
        let slots = rd::<usize>(store + ts::SLOTS);
        let size = rd::<u32>(store + ts::SLOT_SIZE) as usize;
        if !plausible(slots) || size < 8 {
            return 0;
        }
        let d = rd::<usize>(slots + size * slot as usize);
        if plausible(d) {
            d
        } else {
            0
        }
    }
}

/// The texture name hashes and textures of a loaded dictionary.
///
/// # Safety
/// `dict` must be a live dictionary ([`txd_dict`]).
pub unsafe fn txd_entries(dict: usize) -> Vec<(u32, usize)> {
    let (keys, vals) = (rd::<usize>(dict + txd::KEYS), rd::<usize>(dict + txd::VALUES));
    let n = rd::<u16>(dict + txd::KEY_COUNT).min(rd::<u16>(dict + txd::VALUE_COUNT)) as usize;
    if !plausible(keys) || !plausible(vals) {
        return Vec::new();
    }
    (0..n).map(|i| (rd::<u32>(keys + 4 * i), rd::<usize>(vals + 8 * i))).collect()
}

/// Puts `texture` in place `index` of a dictionary; returns the one it replaced.
///
/// # Safety
/// `dict` must be a live dictionary with more than `index` textures and `texture` a live texture.
pub unsafe fn txd_set(dict: usize, index: usize, texture: usize) -> usize {
    let p = rd::<usize>(dict + txd::VALUES) + 8 * index;
    let old = rd::<usize>(p);
    wr(p, texture);
    old
}

/// Keeps a dictionary slot loaded (`true`) or lets it go again.
pub fn txd_hold(slot: u32, hold: bool) {
    // SAFETY: the store's module id; the game's ref calls ignore bad slots.
    let module = unsafe { rd::<u32>(txd_store() + ts::MODULE) };
    if hold {
        game_fn!(g::STORE_ADD_REF, fn(u32, u32, u32))(module, slot, 2);
    } else {
        game_fn!(g::STORE_REMOVE_REF, fn(u32, u32, u32))(module, slot, 2);
    }
}

/// Keeps a drawable-dictionary store slot loaded (`true`) or lets it go again.
pub fn dwd_hold(slot: u32, hold: bool) {
    // SAFETY: the store's module id (same store layout as the texture store).
    let module = unsafe { rd::<u32>(game_addr(g::DWD_STORE) + ts::MODULE) };
    if hold {
        game_fn!(g::STORE_ADD_REF, fn(u32, u32, u32))(module, slot, 2);
    } else {
        game_fn!(g::STORE_REMOVE_REF, fn(u32, u32, u32))(module, slot, 2);
    }
}

fn texture_manager() -> usize {
    // SAFETY: a global pinned by a verified read site.
    let m = unsafe { rd::<usize>(game_addr(g::TEXTURE_MANAGER)) };
    if plausible(m) {
        m
    } else {
        0
    }
}

/// Asks the game to make a texture dictionary `name` from an image file in memory (DDS, PNG or
/// JPEG). Returns the request id. `data` must stay valid until [`texture_request_release`].
///
/// # Safety
/// `data`/`len` must be readable for as long as the request lives.
pub unsafe fn texture_request(name: &str, data: *const u8, len: u32) -> Option<i32> {
    let mgr = texture_manager();
    if mgr == 0 || name.is_empty() || len < 16 {
        return None;
    }
    let mut req = Block::<{ tr::SIZE }>::new();
    req.put(tr::KEY, txd_key(name));
    let s = req.ptr().add(tr::NAME);
    game_fn!(g::STRING_ASSIGN, fn(*mut u8, *const u8, u64))(s, name.as_ptr(), name.len() as u64);
    req.put(tr::DATA, data as usize);
    req.put(tr::LEN, len);
    req.put(tr::SCALE, 1u32);
    req.put(tr::FLAG_A, 1u8);
    let mut id = -1i32;
    let r = game_fn!(g::TEXTURE_REQUEST, fn(usize, *mut i32, *mut u8) -> u32)(mgr, &mut id, req.ptr());
    game_fn!(g::STRING_FREE, fn(*mut u8))(s);
    (r == 4 && id >= 0).then_some(id)
}

/// A request's state and, once ready, its dictionary slot.
pub fn texture_request_state(id: i32) -> Option<(u32, u32)> {
    let mgr = texture_manager();
    if mgr == 0 || id < 0 {
        return None;
    }
    // SAFETY: a record index below the manager's count; plain reads of its state.
    unsafe {
        if id as u32 >= rd::<u32>(mgr + tr::RECORD_COUNT) {
            return None;
        }
        let rec = rd::<usize>(mgr + tr::RECORDS) + tr::RECORD_SIZE * id as usize;
        Some((rd::<u32>(rec + tr::STATE), rd::<u32>(rec + tr::SLOT)))
    }
}

/// Frees a request and the dictionary it made.
pub fn texture_request_release(id: i32) {
    let mgr = texture_manager();
    if mgr != 0 && id >= 0 {
        game_fn!(g::TEXTURE_RELEASE, fn(usize, i32))(mgr, id);
    }
}

// --- Script cameras ----------------------------------------------------------------------------------

/// The script camera director (0 before the game has made it).
pub fn cam_director() -> usize {
    let d = game_fn!(g::CAM_SCRIPT_DIRECTOR, fn() -> usize)();
    if plausible(d) {
        d
    } else {
        0
    }
}

/// Enters [`g::CAM_SCRIPT_CREATE`] at its body: the same frame as its prologue, then a jump to
/// `body` (rcx = director, edx = metadata, r8 = body). The body ends with the function's own
/// epilogue, which returns to our caller.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn cam_create_entry(_dir: usize, _metadata: u32, _body: usize) -> i32 {
    core::arch::naked_asm!("push rsi", "push rdi", "sub rsp, 0x28", "jmp r8")
}

/// Creates a script camera from camera metadata (e.g. [`g::CAM_DEFAULT_SCRIPTED`]): its handle, or
/// `None` if the game refused (unknown metadata, no free camera).
pub fn cam_create(metadata: u32) -> Option<i32> {
    let dir = cam_director();
    if dir == 0 {
        return None;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let body = game_addr(g::CAM_SCRIPT_CREATE.rva + g::CAM_SCRIPT_CREATE_BODY);
        // SAFETY: the patcher verified the function through its body's first instructions; the entry
        // builds exactly the frame the skipped prologue builds. The director's camera list isn't
        // locked by the game; the script lock keeps the game's own camera commands out meanwhile.
        let h = script_locked(|| unsafe { cam_create_entry(dir, metadata, body) });
        (h >= 0).then_some(h)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = metadata;
        None
    }
}

/// Deletes a script camera (nothing if the director doesn't own it).
pub fn cam_destroy(handle: i32) {
    let dir = cam_director();
    if dir != 0 {
        script_locked(|| game_fn!(g::CAM_SCRIPT_DESTROY, fn(usize, i32))(dir, handle));
    }
}

/// Script cameras take over the screen, blending in over `blend_ms`.
pub fn cam_start_rendering(blend_ms: u32) -> bool {
    let dir = cam_director();
    if dir != 0 {
        game_fn!(g::CAM_DIRECTOR_START_RENDERING, fn(usize, u32, u8))(dir, blend_ms, 1);
    }
    dir != 0
}

/// Hands the screen back to the gameplay camera, blending out over `blend_ms`.
pub fn cam_stop_rendering(blend_ms: u32) -> bool {
    let dir = cam_director();
    if dir != 0 {
        game_fn!(g::CAM_DIRECTOR_STOP_RENDERING, fn(usize, u32, u8))(dir, blend_ms, 1);
    }
    dir != 0
}

/// The script director's render state: 0 blending in, 1 rendering, 2 blending out, 3 off.
pub fn cam_render_state() -> Option<u32> {
    let dir = cam_director();
    // SAFETY: a live director (the game keeps it for its whole run); a field it owns.
    (dir != 0).then(|| unsafe { rd::<u32>(dir + g::CAM_DIRECTOR_RENDER_STATE) })
}

/// Runs `f` holding the script lock, as the game's command handlers do.
pub fn script_locked<R>(f: impl FnOnce() -> R) -> R {
    let lock = game_addr(g::SCRIPT_LOCK);
    game_fn!(g::LOCK_ENTER, fn(usize))(lock);
    let r = f();
    game_fn!(g::LOCK_LEAVE, fn(usize))(lock);
    r
}

/// Whether `entity` has the attachment sub-object (`*(entity+0x28)->+0x08`) that the particle
/// attachment helpers require.
unsafe fn entity_ready_for_ptfx(entity: usize) -> bool {
    if entity == 0 {
        return true;
    }
    if !plausible(entity) {
        return false;
    }
    let ext = rd::<usize>(entity + 40);
    plausible(ext) && rd::<usize>(ext + 8) != 0
}

/// Plays a particle effect once at `at` (rotation in radians), or on `entity` (then `at` and `rot`
/// are an offset from it; `bone` -1 for none), with an optional colour (r, g, b, a in 0..1).
/// Returns `false` if `entity` is not ready for particle attachment.
///
/// # Safety
/// `entity` must be 0 or a live entity.
pub unsafe fn trigger_particle_effect(effect: u32, entity: usize, bone: i32, at: Vec3, rot: Vec3, scale: f32, colour: Option<[f32; 4]>) -> bool {
    if !entity_ready_for_ptfx(entity) {
        return false;
    }
    let p = Float4([at.x, at.y, at.z, 0.0]);
    let r = Float4([rot.x, rot.y, rot.z, 0.0]);
    if let Some([red, green, blue, alpha]) = colour {
        let o = game_addr(g::PTFX_OVERRIDES);
        wr::<[f32; 4]>(o, [red.clamp(0.0, 1.0), green.clamp(0.0, 1.0), blue.clamp(0.0, 1.0), alpha.clamp(0.0, 1.0)]);
    }
    game_fn!(g::PTFX_TRIGGER, fn(u32, usize, i32, *const Float4, *const Float4, f32, u8, u8, u8, u32))(effect, entity, bone, &p, &r, scale, 0, 0, 0, 0);
    true
}

/// Starts a looping particle effect at `at` (rotation in radians), or attached to `entity` (then
/// `at` and `rot` are an offset from it; `bone` -1 for none). Returns the non-zero handle, or `0`
/// on failure.
///
/// # Safety
/// `entity` must be 0 or a live entity.
pub unsafe fn start_looped_particle_effect(effect: u32, entity: usize, bone: i32, at: Vec3, rot: Vec3, scale: f32) -> u32 {
    if !entity_ready_for_ptfx(entity) {
        return 0;
    }
    let p = Float4([at.x, at.y, at.z, 0.0]);
    let r = Float4([rot.x, rot.y, rot.z, 0.0]);
    game_fn!(g::PTFX_LOOPED_START, fn(u32, usize, i32, *const Float4, *const Float4, f32, u8, u8, u8, u32) -> u32)(
        effect, entity, bone, &p, &r, scale, 0, 0, 0, 0,
    )
}

/// Whether a looping particle effect handle is currently active.
pub fn is_looped_particle_active(handle: u32) -> bool {
    if handle == 0 {
        return false;
    }
    game_fn!(g::PTFX_LOOPED_FIND, fn(u32) -> usize)(handle) != 0
}

/// Stops a looping particle effect gracefully (stops emitting; existing particles fade out).
pub fn stop_looped_particle_effect(handle: u32) -> bool {
    if handle == 0 {
        return false;
    }
    game_fn!(g::PTFX_LOOPED_STOP, fn(u32) -> u8)(handle) != 0
}

/// Stops and immediately removes a looping particle effect.
pub fn remove_looped_particle_effect(handle: u32) -> bool {
    if handle == 0 {
        return false;
    }
    game_fn!(g::PTFX_LOOPED_REMOVE, fn(u32) -> u8)(handle) != 0
}

/// Sets the position/offset and rotation (radians) of a looping particle effect.
pub fn set_looped_particle_offsets(handle: u32, pos: Vec3, rot: Vec3) {
    if handle == 0 {
        return;
    }
    let p = Float4([pos.x, pos.y, pos.z, 0.0]);
    let r = Float4([rot.x, rot.y, rot.z, 0.0]);
    game_fn!(g::PTFX_LOOPED_SET_OFFSETS, fn(u32, *const Float4, *const Float4))(handle, &p, &r);
}

/// Sets the RGB colour (0..1) of a looping particle effect.
pub fn set_looped_particle_colour(handle: u32, rgb: [f32; 3]) {
    if handle == 0 {
        return;
    }
    let c = Float4([rgb[0].clamp(0.0, 1.0), rgb[1].clamp(0.0, 1.0), rgb[2].clamp(0.0, 1.0), 0.0]);
    game_fn!(g::PTFX_LOOPED_SET_COLOUR, fn(u32, *const Float4))(handle, &c);
}

/// Sets the alpha (0..1) of a looping particle effect.
pub fn set_looped_particle_alpha(handle: u32, alpha: f32) {
    if handle == 0 {
        return;
    }
    game_fn!(g::PTFX_LOOPED_SET_ALPHA, fn(u32, f32))(handle, alpha.clamp(0.0, 1.0));
}

/// Sets the scale of a looping particle effect (clamped by the game to 0..50).
pub fn set_looped_particle_scale(handle: u32, scale: f32) {
    if handle == 0 {
        return;
    }
    game_fn!(g::PTFX_LOOPED_SET_SCALE, fn(u32, f32))(handle, scale);
}

/// Sets an evolution parameter (by name hash) on a looping particle effect.
pub fn set_looped_particle_evolution(handle: u32, evo_hash: u32, value: f32) {
    if handle == 0 {
        return;
    }
    game_fn!(g::PTFX_LOOPED_SET_EVOLUTION, fn(u32, u32, f32))(handle, evo_hash, value);
}

#[cfg(test)]
mod carry_tests {
    use super::{carry_unlifted, CARRY_LIFT};

    #[test]
    fn a_lift_is_recognised_and_undone() {
        for v in [0, 1, 2, 10, CARRY_LIFT - 1] {
            assert_eq!(carry_unlifted(v), Some(v));
            assert_eq!(carry_unlifted(v + CARRY_LIFT), Some(v));
        }
        assert_eq!(carry_unlifted(-1), None);
        assert_eq!(carry_unlifted(2 * CARRY_LIFT), None);
        assert_eq!(carry_unlifted(i32::MAX), None);
    }
}
