//! Every outfit drawable of a ped model, found from the model itself instead of from peds nearby.
//!
//! The chain (all read-only; offsets in `viper_rt::layout::game::ped_outfit`):
//!
//! 1. The model's archetype holds a ped type key. It keys the **preset map**, which lists the
//!    model's outfit presets (`hash`, `asset`, random flag).
//! 2. A streamed preset is an **outfit container** in the container map, keyed by
//!    `(preset.asset, type key)`. So every loaded container of the model is found by its second key,
//!    with no ped needed.
//! 3. A container has one **record** per outfit component, in the order the ped's render data uses.
//!    A record's dependency list names one **streaming object** per detail level (HD, MID, LOW), in
//!    a default set and an alternate set.
//! 4. Those ids are **DwdStore slots**. The game's entry writer (`0x0046_9440`) binds
//!    `**(dwd + 0x30)` (the dictionary's first drawable) for each loaded slot: record `+0x2C` to
//!    entry `+0x00` (LOW), `+0x28` to `+0x18` (MID), `+0x30` to `+0x30` (HD).
//!
//! Drawables are streamed per object: LOW and MID are usually in memory while the model is used,
//! and HD objects only near the camera. [`request_ped_model_outfit_streams`] asks for the missing
//! ones; [`request_ped_model_outfit_presets`] streams presets whose container is not loaded yet.
//!
//! The same DwdStore slot (so the same drawable) can serve several models (bodies, heads and
//! hands come from shared assets). [`OutfitDrawable::shared`] says when another loaded container
//! with a different type key uses it; [`mark_shared_with_ped`] checks a given ped (the player).

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use viper_rt::layout::game::{self as g, archetype, native_mesh as nm, ped_outfit as po};
use viper_rt::link::game_addr;

use crate::Ped;

/// Most component records a container can have (the game uses up to about 20).
const MAX_RECORDS: u32 = 256;
/// Most dependencies a record can list.
const MAX_DEPS: u32 = 1024;
/// Most presets per model.
const MAX_PRESETS: u32 = 4096;
/// Most groups in the container map.
const MAX_GROUPS: u32 = 1 << 16;

/// Detail levels in [`OutfitDrawable::lod`], matching the render data entry slots.
pub const LOD_LOW: u8 = 0;
pub const LOD_MID: u8 = 1;
pub const LOD_HD: u8 = 2;

/// One outfit drawable of a ped model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutfitDrawable {
    /// Component index (the render data entry index for a ped wearing this preset).
    pub component: u16,
    /// Preset index in the model's preset list (`u16::MAX` if the container's preset is not in it).
    pub variation: u16,
    /// [`LOD_LOW`], [`LOD_MID`] or [`LOD_HD`] (entry slot `+0x00`, `+0x18`, `+0x30`).
    pub lod: u8,
    /// The `rmcDrawable`.
    pub drawable: usize,
    /// Preset name hash.
    pub preset_hash: u32,
    /// Item hash of the component.
    pub item_hash: u32,
    /// Streaming object the drawable came from.
    pub stream_object: u32,
    /// From the record's alternate drawable set.
    pub alt: bool,
    /// Another loaded container with a different type key (another model) uses the same object.
    pub shared: bool,
}

/// One streaming object behind an outfit drawable, loaded or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutfitStream {
    pub component: u16,
    pub variation: u16,
    pub lod: u8,
    pub preset_hash: u32,
    pub item_hash: u32,
    pub stream_object: u32,
    pub alt: bool,
    /// The drawable dictionary in the slot (0 while not loaded).
    pub dwd: usize,
    /// The drawable the game binds from it (0 while not loaded).
    pub drawable: usize,
}

/// One outfit preset of a ped model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutfitPreset {
    pub index: u16,
    /// Name hash (what [`viper_rt::engine::stream_ped_model_outfit`] takes).
    pub hash: u32,
    /// Asset id (first key of its container).
    pub asset: u32,
    /// The game may pick it for random peds.
    pub random: bool,
}

// --- Memory access ------------------------------------------------------------------------------

/// Reads game memory; `None` where it can't. Lets the parsing run on fake memory in tests.
pub trait Mem {
    fn bytes<const N: usize>(&self, addr: usize) -> Option<[u8; N]>;
    fn u8(&self, a: usize) -> Option<u8> {
        self.bytes::<1>(a).map(|b| b[0])
    }
    fn u16(&self, a: usize) -> Option<u16> {
        self.bytes(a).map(u16::from_le_bytes)
    }
    fn u32(&self, a: usize) -> Option<u32> {
        self.bytes(a).map(u32::from_le_bytes)
    }
    fn u64(&self, a: usize) -> Option<u64> {
        self.bytes(a).map(u64::from_le_bytes)
    }
    /// A pointer that looks like a user-mode heap/image address.
    fn ptr(&self, a: usize) -> Option<usize> {
        self.u64(a).map(|v| v as usize).filter(|&p| plausible(p))
    }
}

fn plausible(p: usize) -> bool {
    (0x1_0000..0x0000_7FFF_FFFF_0000).contains(&p) && p & 7 == 0
}

/// The running game's memory, every read checked.
#[derive(Default)]
pub struct LiveMem;

impl LiveMem {
    pub fn new() -> Self {
        Self
    }
}

impl Mem for LiveMem {
    fn bytes<const N: usize>(&self, addr: usize) -> Option<[u8; N]> {
        if !crate::native_vehicle::is_readable(addr, N) {
            return None;
        }
        // SAFETY: the range was checked readable just now.
        Some(unsafe { core::ptr::read_unaligned(addr as *const [u8; N]) })
    }
}

// --- Pure parsing -------------------------------------------------------------------------------

/// Presets keyed by `type_key` in the preset map at `map` (the map struct, not the global holding it).
pub fn read_presets<M: Mem>(m: &M, map: usize, type_key: u32) -> Vec<OutfitPreset> {
    let mut out = Vec::new();
    if type_key == 0 {
        return out;
    }
    let Some(cap) = m.u32(map + po::PMAP_CAPACITY) else { return out };
    if cap == 0 || !cap.is_power_of_two() || cap > 1 << 20 {
        return out;
    }
    let Some(entries) = m.ptr(map + po::PMAP_ENTRIES) else { return out };
    let mut idx = type_key & (cap - 1);
    for _ in 0..cap {
        let e = entries + po::PMAP_ENTRY_SIZE * idx as usize;
        let Some(k) = m.u32(e + po::PMAP_E_KEY) else { return out };
        if k == 0 {
            return out;
        }
        if k == type_key {
            let n = m.u32(e + po::PMAP_E_COUNT).unwrap_or(0).min(MAX_PRESETS);
            let Some(list) = m.ptr(e + po::PMAP_E_PRESETS) else { return out };
            for i in 0..n {
                let p = list + po::PRESET_SIZE * i as usize;
                let (Some(hash), Some(asset)) = (m.u32(p + po::PRESET_HASH), m.u32(p + po::PRESET_ASSET)) else { break };
                out.push(OutfitPreset { index: i as u16, hash, asset, random: m.u8(p + po::PRESET_RANDOM).unwrap_or(0) != 0 });
            }
            return out;
        }
        idx = (idx + 1) & (cap - 1);
    }
    out
}

/// Every loaded outfit container in the container map at `map`: `(key1, key2, container)`.
pub fn read_containers<M: Mem>(m: &M, map: usize) -> Vec<(u32, u32, usize)> {
    let mut out = Vec::new();
    let Some(groups) = m.u32(map + po::CMAP_GROUP_COUNT) else { return out };
    if groups == 0 || groups > MAX_GROUPS {
        return out;
    }
    let Some(base) = m.ptr(map + po::CMAP_GROUPS) else { return out };
    for gi in 0..groups as usize {
        let grp = base + po::CMAP_GROUP_SIZE * gi;
        let Some(ctrl) = m.bytes::<16>(grp) else { continue };
        for (j, &c) in ctrl.iter().enumerate().take(po::CMAP_GROUP_SLOTS) {
            if c >= 0x80 {
                continue;
            }
            let s = grp + 16 + po::CMAP_SLOT_SIZE * j;
            let (Some(k1), Some(k2), Some(c)) = (m.u32(s), m.u32(s + 4), m.ptr(s + 8)) else { continue };
            out.push((k1, k2, c));
        }
    }
    out
}

/// One drawable dependency of a component record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dep {
    pub object: u32,
    pub lod: u8,
    pub alt: bool,
}

/// A component record of a container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    pub index: u16,
    pub item_hash: u32,
    pub deps: Vec<Dep>,
}

/// Maps a dependency detail byte to [`LOD_HD`] / [`LOD_MID`] / [`LOD_LOW`] (`None` for others).
pub fn detail_to_lod(detail: u8) -> Option<u8> {
    match detail {
        po::DETAIL_HD => Some(LOD_HD),
        po::DETAIL_MID => Some(LOD_MID),
        po::DETAIL_LOW => Some(LOD_LOW),
        _ => None,
    }
}

/// The component records of container `c`, numbered the way the render data builder numbers them
/// (records missing any of their pointers or dependencies are skipped and take no index).
pub fn read_components<M: Mem>(m: &M, c: usize) -> Vec<Component> {
    let mut out = Vec::new();
    let n = m.u32(c + po::CONT_RECORD_COUNT).unwrap_or(0).min(MAX_RECORDS);
    let Some(groups) = m.ptr(c + po::CONT_RECORD_GROUPS) else { return out };
    for i in 0..n as usize {
        let Some(grp) = m.ptr(groups + 8 * (i / po::RECORDS_PER_GROUP)) else { continue };
        let rec = grp + po::RECORD_SIZE * (i % po::RECORDS_PER_GROUP);
        let (Some(def), Some(_), Some(_), Some(deps)) = (
            m.ptr(rec + po::REC_ITEM_DEF),
            m.ptr(rec + po::REC_ITEM_REF),
            m.ptr(rec + po::REC_ASSET),
            m.ptr(rec + po::REC_DEPS),
        ) else {
            continue;
        };
        let count = m.u32(deps + po::DEPS_COUNT).unwrap_or(0);
        if count == 0 {
            continue;
        }
        let mut comp = Component { index: out.len() as u16, item_hash: m.u32(def + po::ITEM_DEF_HASH).unwrap_or(0), deps: Vec::new() };
        if let Some(ents) = m.ptr(deps + po::DEPS_ENTRIES) {
            for k in 0..count.min(MAX_DEPS) as usize {
                let e = ents + po::DEP_SIZE * k;
                let (Some(object), Some(kind), Some(detail)) = (m.u32(e + po::DEP_OBJECT), m.u16(e + po::DEP_KIND), m.u8(e + po::DEP_DETAIL)) else { break };
                if (!object & po::SLOT_MASK) == 0 {
                    continue;
                }
                let alt = match kind {
                    po::DEP_KIND_DRAWABLE => false,
                    po::DEP_KIND_DRAWABLE_ALT => true,
                    _ => continue,
                };
                let Some(lod) = detail_to_lod(detail) else { continue };
                comp.deps.push(Dep { object, lod, alt });
            }
        }
        out.push(comp);
    }
    out
}

/// How a DwdStore slot resolved (every step kept for debugging).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotInfo {
    pub slot: u32,
    /// The slot is inside the store's slot count.
    pub in_range: bool,
    /// The store's loaded bit for the slot.
    pub loaded: bool,
    /// The slot's raw value: the drawable dictionary (0 when not loaded).
    pub dwd: usize,
    /// `**(dwd + 0x30)`: the drawable the game binds (0 if none).
    pub drawable: usize,
}

/// Resolves outfit drawable id `id` in the asset store at `store`, as `GetEntryRaw` and the entry
/// writer do.
pub fn resolve_slot<M: Mem>(m: &M, store: usize, id: u32) -> SlotInfo {
    let slot = id & po::SLOT_MASK;
    let mut r = SlotInfo { slot, ..Default::default() };
    if slot == po::SLOT_MASK {
        return r;
    }
    let count = m.u32(store + po::STORE_SLOT_COUNT).unwrap_or(0);
    r.in_range = count == 0 || slot < count;
    if !r.in_range {
        return r;
    }
    let Some(bits) = m.ptr(store + po::STORE_LOADED_BITS) else { return r };
    let Some(b) = m.u8(bits + (slot >> 3) as usize) else { return r };
    r.loaded = b & (1 << (slot & 7)) != 0;
    if !r.loaded {
        return r;
    }
    let (Some(slots), Some(size)) = (m.ptr(store + po::STORE_SLOTS), m.u32(store + po::STORE_SLOT_SIZE)) else { return r };
    if !(8..=0x1000).contains(&size) {
        return r;
    }
    r.dwd = m.ptr(slots + size as usize * slot as usize).unwrap_or(0);
    if r.dwd != 0 {
        r.drawable = m.ptr(r.dwd + po::DWD_VALUES).and_then(|v| m.ptr(v)).unwrap_or(0);
    }
    r
}

/// The streaming object of DwdStore slot `id` (store base + slot), for streaming requests.
pub fn slot_object<M: Mem>(m: &M, store: usize, id: u32) -> Option<u32> {
    let slot = id & po::SLOT_MASK;
    if slot == po::SLOT_MASK {
        return None;
    }
    m.u32(store + po::STORE_BASE).map(|b| b.wrapping_add(slot))
}

// --- Live game ----------------------------------------------------------------------------------

fn dwd_store() -> usize {
    game_addr(g::DWD_STORE)
}

/// The ped type key of a ped model (0 if the model is unknown or not a ped).
pub fn ped_model_type_key(model_hash: u64) -> u32 {
    let m = LiveMem::new();
    let a = viper_rt::engine::archetype_ptr(model_hash);
    if !plausible(a) || m.u8(a + archetype::MODEL_TYPE).map(|t| t & archetype::MODEL_TYPE_MASK) != Some(archetype::TYPE_PED) {
        return 0;
    }
    m.u32(a + po::ARCH_TYPE_KEY).unwrap_or(0)
}

/// The outfit presets of a ped model, static data that needs nothing streamed.
pub fn ped_model_outfit_presets(model_hash: u64) -> Vec<OutfitPreset> {
    let m = LiveMem::new();
    let Some(map) = m.ptr(game_addr(g::OUTFIT_PRESET_MAP)) else { return Vec::new() };
    read_presets(&m, map, ped_model_type_key(model_hash))
}

/// Runs `f` over every loaded container while holding the container map's lock.
fn with_containers<R>(f: impl FnOnce(&LiveMem, Vec<(u32, u32, usize)>) -> R) -> R {
    let m = LiveMem::new();
    let lock = game_addr(g::OUTFIT_CONTAINER_LOCK);
    // SAFETY: the game's recursive lock around this map, taken and released the way the game does.
    unsafe {
        let enter: extern "C" fn(usize) = core::mem::transmute(game_addr(g::LOCK_ENTER.rva));
        enter(lock);
    }
    let r = f(&m, read_containers(&m, game_addr(g::OUTFIT_CONTAINER_MAP)));
    unsafe {
        let leave: extern "C" fn(usize) = core::mem::transmute(game_addr(g::LOCK_LEAVE.rva));
        leave(lock);
    }
    r
}

/// Every drawable streaming object of every loaded outfit container of `model_hash`, loaded or not.
pub fn ped_model_outfit_streams(model_hash: u64) -> Vec<OutfitStream> {
    let key = ped_model_type_key(model_hash);
    if key == 0 {
        return Vec::new();
    }
    let presets = ped_model_outfit_presets(model_hash);
    with_containers(|m, conts| {
        let store = dwd_store();
        let mut out = Vec::new();
        for (k1, k2, c) in conts {
            if k2 != key {
                continue;
            }
            let pre = presets.iter().find(|p| p.asset == k1);
            for comp in read_components(m, c) {
                for d in comp.deps {
                    let r = resolve_slot(m, store, d.object);
                    out.push(OutfitStream {
                        component: comp.index,
                        variation: pre.map_or(u16::MAX, |p| p.index),
                        lod: d.lod,
                        preset_hash: pre.map_or(0, |p| p.hash),
                        item_hash: comp.item_hash,
                        stream_object: d.object,
                        alt: d.alt,
                        dwd: r.dwd,
                        drawable: r.drawable,
                    });
                }
            }
        }
        out
    })
}

/// For each streaming object used by some loaded container: the type keys using it.
fn object_users() -> BTreeMap<u32, Vec<u32>> {
    with_containers(|m, conts| {
        let mut users: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (_, k2, c) in conts {
            for comp in read_components(m, c) {
                for d in comp.deps {
                    let v = users.entry(d.object & po::SLOT_MASK).or_default();
                    if !v.contains(&k2) {
                        v.push(k2);
                    }
                }
            }
        }
        users
    })
}

/// Every resident outfit drawable of a ped model: all components of all loaded presets, every
/// detail level whose streaming object is in memory. Deduplicated per (component, preset, lod,
/// drawable). Needs no ped nearby; presets never streamed have no container yet (see
/// [`request_ped_model_outfit_presets`]) and missing detail levels can be asked for with
/// [`request_ped_model_outfit_streams`].
pub fn ped_model_outfit_drawables(model_hash: u64) -> Vec<OutfitDrawable> {
    let key = ped_model_type_key(model_hash);
    let streams = ped_model_outfit_streams(model_hash);
    if streams.is_empty() {
        return Vec::new();
    }
    let users = object_users();
    let mut out: Vec<OutfitDrawable> = Vec::new();
    for s in streams {
        let shared = users.get(&(s.stream_object & po::SLOT_MASK)).is_some_and(|v| v.iter().any(|&k| k != key));
        let d = s.drawable;
        if d != 0 && crate::native_vehicle::looks_like_drawable(d) {
            let od = OutfitDrawable {
                component: s.component,
                variation: s.variation,
                lod: s.lod,
                drawable: d,
                preset_hash: s.preset_hash,
                item_hash: s.item_hash,
                stream_object: s.stream_object,
                alt: s.alt,
                shared,
            };
            if !out.iter().any(|o| o.component == od.component && o.variation == od.variation && o.lod == od.lod && o.drawable == od.drawable) {
                out.push(od);
            }
        }
    }
    out
}

/// The distinct drawables of [`ped_model_outfit_drawables`], with the detail levels each serves.
pub fn unique_drawables(list: &[OutfitDrawable]) -> Vec<(usize, u8)> {
    let mut v: Vec<(usize, u8)> = Vec::new();
    for o in list {
        match v.iter_mut().find(|(d, _)| *d == o.drawable) {
            Some((_, mask)) => *mask |= 1 << o.lod,
            None => v.push((o.drawable, 1 << o.lod)),
        }
    }
    v
}

/// Asks the streaming system for every drawable dictionary of the model's loaded containers that
/// is not in memory (typically the HD level), and holds them. Returns the streaming objects
/// requested (DwdStore base + slot); release them with [`release_outfit_streams`].
pub fn request_ped_model_outfit_streams(model_hash: u64) -> Vec<u32> {
    let m = LiveMem::new();
    let store = dwd_store();
    let mut req: Vec<u32> = Vec::new();
    for s in ped_model_outfit_streams(model_hash) {
        let Some(o) = slot_object(&m, store, s.stream_object) else { continue };
        if s.dwd == 0 && !req.contains(&o) {
            req.push(o);
        }
    }
    for &o in &req {
        viper_rt::engine::request_streaming_object(o);
    }
    req
}

/// Drops the holds [`request_ped_model_outfit_streams`] took.
pub fn release_outfit_streams(objects: &[u32]) {
    for &o in objects {
        viper_rt::engine::release_streaming_object(o);
    }
}

/// Streams every preset of the model whose container is not loaded, so its components become
/// visible to [`ped_model_outfit_drawables`]. Returns the presets asked for. The game keeps these
/// containers only while something uses them.
pub fn request_ped_model_outfit_presets(model_hash: u64) -> Vec<OutfitPreset> {
    let key = ped_model_type_key(model_hash);
    let loaded: Vec<u32> = with_containers(|_, c| c.into_iter().filter(|&(_, k2, _)| k2 == key).map(|(k1, _, _)| k1).collect());
    let mut asked = Vec::new();
    for p in ped_model_outfit_presets(model_hash) {
        if loaded.contains(&p.asset) {
            continue;
        }
        // SAFETY: inside the hook, in a verified game (the caller's contract for mod code).
        if unsafe { viper_rt::engine::stream_ped_model_outfit(model_hash, Some(p.hash)) }.is_some() {
            asked.push(p);
        }
    }
    asked
}

/// Per component of `ped`: item hash, the HD/MID/LOW DwdStore slots of its render data record, the
/// drawables they resolve to (HD/MID/LOW), and the entry's LOW/MID/HD drawables. Resolved HD, MID
/// and LOW should equal entry `+0x30`, `+0x18` and `+0x00`.
pub fn ped_component_streams(ped: &Ped<'_>) -> Vec<(u32, [u32; 3], [usize; 3], [usize; 3])> {
    let m = LiveMem::new();
    let store = dwd_store();
    let dh = crate::native_mesh::ped_draw_handler(ped);
    let Some(&rd) = crate::native_mesh::render_data_ptrs(dh).first() else { return Vec::new() };
    let n = m.u32(rd + nm::RD_COMP_COUNT).unwrap_or(0).min(64) as usize;
    let (Some(recs), Some(ents)) = (m.ptr(rd + nm::RD_COMP_RECORDS), m.ptr(rd + nm::RD_COMP_ENTRIES)) else { return Vec::new() };
    (0..n)
        .map(|i| {
            let r = recs + po::RDREC_SIZE * i;
            let e = ents + nm::COMP_ENTRY_STRIDE * i;
            let objs = [po::RDREC_OBJ_HD, po::RDREC_OBJ_MID, po::RDREC_OBJ_LOW].map(|o| m.u32(r + o).unwrap_or(po::SLOT_MASK));
            let res = objs.map(|o| resolve_slot(&m, store, o).drawable);
            let slots = [nm::COMP_DRW_LOW, nm::COMP_DRW_MID, nm::COMP_DRW_HD].map(|o| m.ptr(e + o).unwrap_or(0));
            (m.u32(r + po::RDREC_ITEM_HASH).unwrap_or(0), objs, res, slots)
        })
        .collect()
}

/// Marks the drawables `ped` (for example the player) also shows in its render data entries.
pub fn mark_shared_with_ped(list: &mut [OutfitDrawable], ped: &Ped<'_>) -> usize {
    let mut theirs: Vec<usize> = Vec::new();
    for slot in [nm::COMP_DRW_LOW, nm::COMP_DRW_MID, nm::COMP_DRW_HD] {
        theirs.extend(crate::native_mesh::ped_component_drawables_at(ped, slot).into_iter().filter(|&d| d != 0));
    }
    let mut n = 0;
    for o in list.iter_mut() {
        if theirs.contains(&o.drawable) {
            o.shared = true;
            n += 1;
        }
    }
    n
}

/// A multi-line report of every step from `model_hash` to its drawables, for logging in game:
/// type key, presets, the DwdStore header, containers found for the key (or the keys seen when
/// none match), and for the first components the dependency ids with slot, range, loaded bit, raw
/// slot value and bound drawable.
pub fn outfit_debug(model_hash: u64) -> String {
    use core::fmt::Write;
    let mut o = String::new();
    let m = LiveMem::new();
    let key = ped_model_type_key(model_hash);
    let arch = viper_rt::engine::archetype_ptr(model_hash);
    let _ = writeln!(o, "model {model_hash:#018x}: archetype {arch:#x} type key {key:#010x}");
    let presets = ped_model_outfit_presets(model_hash);
    let _ = write!(o, "presets {}:", presets.len());
    for p in presets.iter().take(4) {
        let _ = write!(o, " [{} hash {:#010x} asset {:#010x}{}]", p.index, p.hash, p.asset, if p.random { " rnd" } else { "" });
    }
    let _ = writeln!(o);
    let st = dwd_store();
    let _ = writeln!(
        o,
        "DwdStore {st:#x}: base {:#x} slots {:#x} size {:#x} count {:#x} bits {:#x}",
        m.u32(st + po::STORE_BASE).unwrap_or(0),
        m.u64(st + po::STORE_SLOTS).unwrap_or(0),
        m.u32(st + po::STORE_SLOT_SIZE).unwrap_or(0),
        m.u32(st + po::STORE_SLOT_COUNT).unwrap_or(0),
        m.u64(st + po::STORE_LOADED_BITS).unwrap_or(0),
    );
    let map = game_addr(g::OUTFIT_CONTAINER_MAP);
    let _ = writeln!(o, "container map {map:#x}: groups {} at {:#x}", m.u32(map).unwrap_or(0), m.u64(map + 8).unwrap_or(0));
    with_containers(|m, conts| {
        let mine: Vec<&(u32, u32, usize)> = conts.iter().filter(|c| c.1 == key).collect();
        let _ = writeln!(o, "containers: {} total, {} with key {key:#010x}", conts.len(), mine.len());
        if mine.is_empty() {
            let mut keys: Vec<u32> = conts.iter().map(|c| c.1).collect();
            keys.sort_unstable();
            keys.dedup();
            let _ = writeln!(o, "  keys seen ({}): {:x?}", keys.len(), &keys[..keys.len().min(24)]);
        }
        for &&(k1, _, c) in mine.iter().take(6) {
            let pre = presets.iter().find(|p| p.asset == k1).map_or(-1, |p| p.index as i32);
            let comps = read_components(m, c);
            let _ = writeln!(
                o,
                "  container {c:#x} asset {k1:#010x} preset {pre}: records {} -> components {}",
                m.u32(c + po::CONT_RECORD_COUNT).unwrap_or(0),
                comps.len()
            );
            for comp in comps.iter().take(3) {
                let _ = write!(o, "    c{} item {:#010x} deps {}:", comp.index, comp.item_hash, comp.deps.len());
                for d in comp.deps.iter().take(4) {
                    let r = resolve_slot(m, st, d.object);
                    let _ = write!(
                        o,
                        " [id {:#x} lod {}{} slot {:#x} range {} bit {} dwd {:#x} drw {:#x}]",
                        d.object,
                        d.lod,
                        if d.alt { " alt" } else { "" },
                        r.slot,
                        r.in_range as u8,
                        r.loaded as u8,
                        r.dwd,
                        r.drawable
                    );
                }
                let _ = writeln!(o);
            }
        }
    });
    o
}

/// The soldier models seen at the military base (Mile Zero Air Station).
pub const KNOWN_SOLDIER_MODELS: [u64; 4] = [0x3fdc_a8bf_d9f8_00ae, 0x4a7b_7af9_8f05_be42, 0x6cdd_53b4_f85a_54fc, 0xe309_3586_4a8f_db5a];

/// Soldier ped models: [`KNOWN_SOLDIER_MODELS`] plus every ped model whose loaded outfit
/// containers use an item a known soldier model also uses (model names aren't in the game, so
/// "soldier" is found by shared outfit items). Only models with loaded containers can be related.
pub fn soldier_model_hashes() -> Vec<u64> {
    let mut out: Vec<u64> = KNOWN_SOLDIER_MODELS.to_vec();
    let seed_keys: Vec<u32> = KNOWN_SOLDIER_MODELS.iter().map(|&h| ped_model_type_key(h)).filter(|&k| k != 0).collect();
    if seed_keys.is_empty() {
        return out;
    }
    // Items per type key.
    let items: BTreeMap<u32, Vec<u32>> = with_containers(|m, conts| {
        let mut map: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (_, k2, c) in conts {
            let v = map.entry(k2).or_default();
            for comp in read_components(m, c) {
                if comp.item_hash != 0 && !v.contains(&comp.item_hash) {
                    v.push(comp.item_hash);
                }
            }
        }
        map
    });
    let seed_items: Vec<u32> = seed_keys.iter().filter_map(|k| items.get(k)).flatten().copied().collect();
    let related: Vec<u32> = items
        .iter()
        .filter(|(k, v)| !seed_keys.contains(k) && v.iter().any(|i| seed_items.contains(i)))
        .map(|(&k, _)| k)
        .collect();
    if related.is_empty() {
        return out;
    }
    for (h, kind) in viper_rt::engine::all_models() {
        if kind == archetype::TYPE_PED && !out.contains(&h) && related.contains(&ped_model_type_key(h)) {
            out.push(h);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;

    /// Sparse little-endian fake memory.
    #[derive(Default)]
    struct Fake {
        mem: RefCell<BTreeMap<usize, u8>>,
    }
    impl Fake {
        fn put(&self, a: usize, b: &[u8]) {
            let mut m = self.mem.borrow_mut();
            for (i, &x) in b.iter().enumerate() {
                m.insert(a + i, x);
            }
        }
        fn p32(&self, a: usize, v: u32) {
            self.put(a, &v.to_le_bytes());
        }
        fn p64(&self, a: usize, v: u64) {
            self.put(a, &v.to_le_bytes());
        }
        fn p16(&self, a: usize, v: u16) {
            self.put(a, &v.to_le_bytes());
        }
    }
    impl Mem for Fake {
        fn bytes<const N: usize>(&self, addr: usize) -> Option<[u8; N]> {
            let m = self.mem.borrow();
            let mut out = [0u8; N];
            for (i, o) in out.iter_mut().enumerate() {
                *o = *m.get(&(addr + i))?;
            }
            Some(out)
        }
    }

    #[test]
    fn presets_linear_probe() {
        let f = Fake::default();
        let map = 0x10_0000;
        let ents = 0x20_0000;
        f.p32(map, 4);
        f.p64(map + 8, ents as u64);
        // key 6 collides at slot 2 with key 2 and lands in slot 3.
        for s in 0..4 {
            f.p32(ents + 24 * s, 0);
        }
        f.p32(ents + 24 * 2, 2);
        f.p32(ents + 24 * 3, 6);
        f.p32(ents + 24 * 3 + 12, 2);
        f.p64(ents + 24 * 3 + 16, 0x30_0000);
        f.p32(0x30_0000, 0xAAAA);
        f.p32(0x30_0004, 0x1111);
        f.put(0x30_0018, &[1]);
        f.p32(0x30_0020, 0xBBBB);
        f.p32(0x30_0024, 0x2222);
        f.put(0x30_0038, &[0]);
        let p = read_presets(&f, map, 6);
        assert_eq!(
            p,
            alloc::vec![
                OutfitPreset { index: 0, hash: 0xAAAA, asset: 0x1111, random: true },
                OutfitPreset { index: 1, hash: 0xBBBB, asset: 0x2222, random: false }
            ]
        );
        assert!(read_presets(&f, map, 10).is_empty()); // probes slot 2, 3, then empty slot 0
        assert!(read_presets(&f, map, 0).is_empty());
    }

    #[test]
    fn containers_skip_empty_slots() {
        let f = Fake::default();
        let map = 0x10_0000;
        let grp = 0x20_0000;
        f.p32(map, 1);
        f.p64(map + 8, grp as u64);
        let mut ctrl = [0x80u8; 16];
        ctrl[3] = 0x12;
        ctrl[7] = 0xFE; // deleted
        f.put(grp, &ctrl);
        f.p32(grp + 16 + 16 * 3, 7);
        f.p32(grp + 16 + 16 * 3 + 4, 9);
        f.p64(grp + 16 + 16 * 3 + 8, 0x40_0000);
        assert_eq!(read_containers(&f, map), alloc::vec![(7, 9, 0x40_0000)]);
    }

    fn record(f: &Fake, rec: usize, item: u32, deps: &[(u32, u16, u8)], at: usize) {
        f.p64(rec, at as u64); // item def
        f.p32(at + 80, item);
        f.p64(rec + 8, 0x7_0000);
        f.p64(rec + 24, 0x7_0100);
        f.p64(rec + 32, (at + 0x100) as u64);
        f.p64(at + 0x100, (at + 0x200) as u64);
        f.p32(at + 0x108, deps.len() as u32);
        for (i, &(o, k, d)) in deps.iter().enumerate() {
            f.p32(at + 0x200 + 8 * i, o);
            f.p16(at + 0x204 + 8 * i, k);
            f.put(at + 0x206 + 8 * i, &[d]);
        }
    }

    #[test]
    fn components_number_valid_records_only() {
        let f = Fake::default();
        let c = 0x10_0000;
        let groups = 0x11_0000;
        f.p32(c + 152, 4);
        f.p64(c + 160, groups as u64);
        f.p64(groups, 0x12_0000);
        f.p64(groups + 8, 0x13_0000);
        record(&f, 0x12_0000, 0xA, &[(100, 0, 0), (101, 0, 1), (102, 0, 2), (103, 1, 0), (104, 0x84, 0)], 0x20_0000);
        // record 1: missing asset pointer -> skipped
        record(&f, 0x12_0000 + 40, 0xB, &[(200, 0, 0)], 0x21_0000);
        f.p64(0x12_0000 + 40 + 24, 0);
        // record 2: no dependencies -> skipped
        record(&f, 0x12_0000 + 80, 0xC, &[], 0x22_0000);
        record(&f, 0x13_0000, 0xD, &[(0x3F_FFFF, 0, 0), (400, 0, 2)], 0x23_0000);
        let comps = read_components(&f, c);
        assert_eq!(comps.len(), 2);
        assert_eq!(comps[0].index, 0);
        assert_eq!(comps[0].item_hash, 0xA);
        assert_eq!(
            comps[0].deps,
            alloc::vec![
                Dep { object: 100, lod: LOD_HD, alt: false },
                Dep { object: 101, lod: LOD_MID, alt: false },
                Dep { object: 102, lod: LOD_LOW, alt: false },
                Dep { object: 103, lod: LOD_HD, alt: true },
            ]
        );
        assert_eq!(comps[1].index, 1);
        assert_eq!(comps[1].item_hash, 0xD);
        assert_eq!(comps[1].deps, alloc::vec![Dep { object: 400, lod: LOD_LOW, alt: false }]);
    }

    #[test]
    fn resolve_dwd_slots() {
        let f = Fake::default();
        let store = 0x10_0000;
        f.p32(store + 0x08, 0x5_0000); // first streaming object
        f.p64(store + 0x38, 0x20_0000); // slots
        f.p32(store + 0x40, 16); // slot size
        f.p32(store + 0x44, 0x1_0000); // slot count
        f.p64(store + 0x60, 0x30_0000); // loaded bits
        f.put(0x30_0000, &[0u8; 0x2000]);
        // slot 0x955b loaded: dwd 0x40_0000, values[0] = drawable 0x50_0000
        let slot = 0x955busize;
        f.put(0x30_0000 + (slot >> 3), &[1 << (slot & 7)]);
        f.p64(0x20_0000 + 16 * slot, 0x40_0000);
        f.p64(0x40_0000 + 0x30, 0x41_0000);
        f.p64(0x41_0000, 0x50_0000);
        let r = resolve_slot(&f, store, 0x80_955b); // module bits above the slot are ignored
        assert_eq!(r, SlotInfo { slot: 0x955b, in_range: true, loaded: true, dwd: 0x40_0000, drawable: 0x50_0000 });
        // not loaded
        f.p64(0x20_0000 + 16 * 0x955c, 0x40_1000);
        let r = resolve_slot(&f, store, 0x80_955c);
        assert!(r.in_range && !r.loaded && r.dwd == 0 && r.drawable == 0);
        // none / out of range
        assert_eq!(resolve_slot(&f, store, 0x3F_FFFF).drawable, 0);
        assert!(!resolve_slot(&f, store, 0x2_0000).in_range);
        assert_eq!(slot_object(&f, store, 0x80_955b), Some(0x5_0000 + 0x955b));
        assert_eq!(slot_object(&f, store, 0x3F_FFFF), None);
    }

    #[test]
    fn unique_masks_lods() {
        let mk = |d, lod| OutfitDrawable { component: 0, variation: 0, lod, drawable: d, preset_hash: 0, item_hash: 0, stream_object: 0, alt: false, shared: false };
        let u = unique_drawables(&[mk(1, LOD_LOW), mk(1, LOD_HD), mk(2, LOD_MID)]);
        assert_eq!(u, alloc::vec![(1, 0b101), (2, 0b010)]);
    }
}
