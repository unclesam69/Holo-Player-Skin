//! Native vehicle drawables: probing and in-place mesh replacement.
//!
//! How a live vehicle reaches its meshes (from the game's code, RVAs of this build):
//!
//! - `Entity_GetDrawable` (`0x04E2_58F0`) actually returns the entity's `fragInst`: for vehicles
//!   and peds (entity type 2/3) it is `*(component97(entity id) + 0x18)`, where component 97 comes
//!   from the shared entity component table at `0x0ABB_F3B0` (0x238 bytes per entity type, the same
//!   table [`viper_rt::layout::game::VEHICLE_SEAT_COMPONENT`] indexes); otherwise
//!   `*(entity + 0x38)` when `entity+0xB0 & 0x10`.
//! - `fragInst` +0x170 = cache entry (null until the fragment is cached), +0x1A0 = fallback
//!   skeleton, +0x1A8 = `fragType` (see `CPed::GetSkeleton` at `0x04E2_58A0` and the bone lookup
//!   at `0x0003_8190`, which reads `*(*(*(inst + 0x1A8) + 0x18) + 0x18)` as the skeleton data).
//! - `fragType` +0x18 = the common drawable (an `rmcDrawable`; +0x18 in it is the
//!   `crSkeletonData`), +0x20 / u16 +0x34 = the group/child table used to map bones to parts.
//! - `rmcDrawable` +0x10 shader group, +0x18 skeleton data, +0x50 four `grmLod*`, +0x70 four f32
//!   LOD distances, +0x80 bucket masks (the `native_mesh` offsets).
//! - The entity's draw handler (`*(entity + 0x28)`) also carries a drawable at +0x08 for peds; the
//!   probe checks whether the same holds for vehicles and scans the handler and the `fragType`
//!   for any further drawable (an HD variant, damaged parts).
//!
//! The vehicle meshes are shared by every instance of the model: an in-place write changes every
//! vehicle of that model, and must be restored before the model streams out.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

use viper_rt::layout::game::{self as g, native_mesh as nm};
use viper_rt::link::game_addr;

use crate::glb::{CoordSystem, GlbAsset, NativeMeshPack};
use crate::native_mesh::{
    bind_to_vertex_space, build_color_palette, build_native_vb, build_rage_meshlet_buf, joaat_lower,
    plausible, sort_triangles_spatially, SoaTemplate, MODEL_BONE_PALETTE,
};

// --- Offsets found in the game's code (see the module docs) --------------------------------------

/// The entity component table (`GetEntityComponentFromTypeSlot97` at `0x04E2_5990`).
const COMPONENT_TABLE: u32 = 0x0ABB_F3B0;
const COMPONENT_TYPE_STRIDE: usize = 0x238;
const COMPONENT_SLOT_FRAG: usize = 97;
/// In a component-type record: u32 slots per entity, u8 slot of component 97, u16 index table,
/// 16-byte (base, stride) entries.
const CT_PER_ENTITY: usize = 20;
const CT_INDEX_TABLE: usize = 32;
const CT_ENTRIES: usize = 48;
/// In component 97: the `fragInst*`.
const COMP97_FRAG_INST: usize = 0x18;
const ENTITY_FLAGS_B0: usize = 0xB0;

const FRAG_INST_CACHE_ENTRY: usize = 0x170;
const FRAG_INST_SKELETON: usize = 0x1A0;
const FRAG_INST_TYPE: usize = 0x1A8;
const FRAG_TYPE_DRAWABLE: usize = 0x18;
const FRAG_TYPE_GROUPS: usize = 0x20;
const FRAG_TYPE_GROUP_COUNT: usize = 0x34;

const DRAWABLE_SKELETON_DATA: usize = 0x18;
const DRAWABLE_LOD_COUNT: usize = 4;
const DRAWABLE_LOD_DIST: usize = 0x70;

/// `u64 GetModelHashFromString(const char*)` (`atHash64` namespace 5), and its first bytes
/// (`mov rdx, rcx; mov ecx, 5`), checked before calling. Belongs in viper-layout as a `site!`.
const GET_MODEL_HASH_FROM_STRING: u32 = 0x020A_1950;
const GET_MODEL_HASH_SIG: [u8; 8] = [0x48, 0x89, 0xca, 0xb9, 0x05, 0x00, 0x00, 0x00];

/// Meshlet buffer `u32[0]` bits 17..30: the matrix selector (bits 29+30 set = the constant in
/// bits 17..28 is the rigid matrix index of every vertex; otherwise per-vertex indices come from the
/// channel described by vertex-buffer header word 8).
const MESHLET_SELECTOR_MASK: u32 = 0x7FFE_0000;

const MAX_MODELS: usize = 128;
const MAX_GEOMS: usize = 64;
const MAX_VERTS: usize = 1 << 20;

// --- Safe memory access ---------------------------------------------------------------------------

#[inline]
fn in_user(p: usize) -> bool {
    p >= 0x1_0000 && p < 0x0000_7FFF_FFFF_0000
}

/// Whether `[addr, addr + len)` is committed, readable memory (`VirtualQuery`, region by region).
fn readable(addr: usize, len: usize) -> bool {
    span_ok(addr, len, |r| r.readable())
}

/// Whether `[addr, addr + len)` is committed, writable memory.
fn writable(addr: usize, len: usize) -> bool {
    span_ok(addr, len, |r| r.writable() && r.readable())
}

fn span_ok(addr: usize, len: usize, ok: impl Fn(&viper_rt::sys::Region) -> bool) -> bool {
    if !in_user(addr) || len == 0 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else { return false };
    if !in_user(end - 1) {
        return false;
    }
    let mut p = addr;
    while p < end {
        let Some(r) = viper_rt::sys::query(p) else { return false };
        if !ok(&r) {
            return false;
        }
        let rend = r.base.saturating_add(r.size);
        if rend <= p {
            return false;
        }
        p = rend;
    }
    true
}

/// Reads a `T` at `addr` after checking the memory is readable.
fn rd<T: Copy>(addr: usize) -> Option<T> {
    if !readable(addr, core::mem::size_of::<T>()) {
        return None;
    }
    // SAFETY: the range was just checked to be committed and readable.
    Some(unsafe { core::ptr::read_unaligned(addr as *const T) })
}

/// Reads a pointer at `addr`, returning it only when plausible.
fn ptr(addr: usize) -> Option<usize> {
    rd::<usize>(addr).filter(|&p| plausible(p))
}

/// Unchecked read; callers check the whole range first.
#[inline]
unsafe fn rdu<T: Copy>(addr: usize) -> T {
    core::ptr::read_unaligned(addr as *const T)
}

#[inline]
unsafe fn wru<T: Copy>(addr: usize, v: T) {
    core::ptr::write_unaligned(addr as *mut T, v);
}

// --- Model hash -------------------------------------------------------------------------------------

/// The game's 64-bit model hash of `name`, through its own `GetModelHashFromString` (checked by
/// signature first). `None` if the function isn't where this build has it.
pub fn model_hash_from_name(name: &str) -> Option<u64> {
    let f = game_addr(GET_MODEL_HASH_FROM_STRING);
    let bytes = rd::<[u8; 8]>(f)?;
    if bytes != GET_MODEL_HASH_SIG || name.is_empty() || name.len() > 63 {
        return None;
    }
    let mut buf = [0u8; 64];
    buf[..name.len()].copy_from_slice(name.as_bytes());
    // SAFETY: signature checked; the function only reads the NUL-terminated string.
    Some(unsafe {
        let func: unsafe extern "C" fn(*const u8) -> u64 = core::mem::transmute(f);
        func(buf.as_ptr())
    })
}

/// The P-996 Lazer's model hash (`"lazer"`).
pub fn lazer_model_hash() -> Option<u64> {
    model_hash_from_name("lazer")
}

// --- Vehicle -> fragInst -> drawables ---------------------------------------------------------------

/// Component 97 of an entity id (a replica of the game's lookup, with every read checked).
fn component97(id: u32) -> Option<usize> {
    let base = game_addr(COMPONENT_TABLE) + COMPONENT_TYPE_STRIDE * ((id >> 17) & 0x1F) as usize;
    let per = rd::<u32>(base + CT_PER_ENTITY)?;
    if per == 0 {
        return None;
    }
    let slot = rd::<u8>(base + COMPONENT_SLOT_FRAG)?;
    if slot == 0xFF {
        return None;
    }
    let tbl = ptr(base + CT_INDEX_TABLE)?;
    let k = slot as usize + (id & 0x1FFFF) as usize * per as usize;
    let idx = rd::<u16>(tbl + 2 * k)?;
    if idx == 0xFFFF {
        return None;
    }
    let ents = ptr(base + CT_ENTRIES)?;
    let eb = rd::<usize>(ents + 16 * slot as usize)?;
    let es = rd::<u64>(ents + 16 * slot as usize + 8)? as usize;
    let p = eb.wrapping_add(es.wrapping_mul(idx as usize));
    plausible(p).then_some(p)
}

/// The vehicle's `fragInst*`, the way `Entity_GetDrawable` finds it.
pub fn vehicle_frag_inst(veh: usize) -> Option<usize> {
    let ty = rd::<u8>(veh + g::entity::TYPE)?;
    if ty & 0xFE == 2 {
        let id = rd::<u32>(veh + g::entity::ID)?;
        if let Some(c) = component97(id) {
            if let Some(fi) = ptr(c + COMP97_FRAG_INST) {
                return Some(fi);
            }
        }
    }
    if rd::<u8>(veh + ENTITY_FLAGS_B0)? & 0x10 != 0 {
        return ptr(veh + g::entity::PHYSICS_INST);
    }
    None
}

/// Whether `p` structurally looks like an `rmcDrawable` with at least one meshlet geometry.
pub fn looks_like_drawable(p: usize) -> bool {
    (|| -> Option<()> {
        let sg = ptr(p + nm::DRAWABLE_SHADER_GROUP)?;
        let sc = rd::<u16>(sg + nm::SG_COUNT)?;
        if sc == 0 || sc > 512 {
            return None;
        }
        ptr(sg + nm::SG_SHADERS)?;
        let lod0 = ptr(p + nm::DRAWABLE_LODS)?;
        let models = ptr(lod0 + nm::LOD_MODELS)?;
        let mc = rd::<u16>(lod0 + nm::LOD_COUNT)?;
        if mc == 0 || mc as usize > MAX_MODELS * 8 {
            return None;
        }
        let m0 = ptr(models)?;
        let geoms = ptr(m0 + nm::MODEL_GEOMS)?;
        let gc = rd::<u16>(m0 + nm::MODEL_GEOM_COUNT)?;
        if gc == 0 || gc as usize > MAX_GEOMS * 8 {
            return None;
        }
        let g0 = ptr(geoms)?;
        ptr(g0 + nm::GEOM_VB)?;
        ptr(g0 + nm::GEOM_VDECL)?;
        Some(())
    })()
    .is_some()
}

/// The distinct drawables reachable from a live vehicle, with where each was found:
/// `"frag"` (fragType common drawable via component 97), `"phys"` (via `entity + 0x38`),
/// `"dh+0x08"` (draw handler), and any other drawable-looking pointer in the draw handler or the
/// fragType (`"dh+0x..."`, `"type+0x..."`).
pub fn vehicle_drawables(veh: usize) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    let push = |tag: String, d: usize, out: &mut Vec<(String, usize)>| {
        if plausible(d) && !out.iter().any(|(_, x)| *x == d) && looks_like_drawable(d) {
            out.push((tag, d));
        }
    };
    if !plausible(veh) {
        return out;
    }
    let types: Vec<usize> = [vehicle_frag_inst(veh), ptr(veh + g::entity::PHYSICS_INST)]
        .into_iter()
        .flatten()
        .filter_map(|fi| ptr(fi + FRAG_INST_TYPE))
        .collect();
    for (k, &ft) in types.iter().enumerate() {
        if let Some(d) = ptr(ft + FRAG_TYPE_DRAWABLE) {
            push(String::from(if k == 0 { "frag" } else { "phys" }), d, &mut out);
        }
    }
    if let Some(dh) = ptr(veh + g::ENTITY_DRAWABLE) {
        if let Some(d) = ptr(dh + nm::DH_DRAWABLE) {
            push(String::from("dh+0x08"), d, &mut out);
        }
        for off in (0..0x400).step_by(8) {
            if let Some(d) = ptr(dh + off) {
                push(format!("dh+{off:#x}"), d, &mut out);
            }
        }
    }
    for &ft in &types {
        for off in (0..0x200).step_by(8) {
            if let Some(d) = ptr(ft + off) {
                push(format!("type+{off:#x}"), d, &mut out);
            }
        }
    }
    out
}

// --- Geometry description ---------------------------------------------------------------------------

/// What a live `grmGeometry` holds, read with checked accesses.
#[derive(Clone, Debug)]
pub struct VehGeom {
    pub geom: usize,
    pub vb: usize,
    pub vcl: usize,
    pub vdecl: usize,
    /// CPU-visible address of the vertex data (`*(vb + VB_GPU_ADDR)`).
    pub vb_cpu: usize,
    /// Vertex count (`VCL_VERT_COUNT >> 10`).
    pub verts: u32,
    pub attr_mask: u64,
    pub formats: [u8; 52],
    pub offsets: [u32; 52],
    pub strides: [u8; 52],
    /// Bytes the original layout occupies (header + every channel): the in-place capacity.
    pub vb_bytes: usize,
    pub header: [u32; 32],
    pub index_count: u32,
    pub md: usize,
    pub md_header: u64,
    pub md_buf: usize,
    pub md_cpu: usize,
    /// Meshlet buffer capacity in bytes (`SGA_BUF_ELEM_COUNT * 4`).
    pub md_bytes: usize,
    /// Meshlet buffer `u32[0..3]`.
    pub md_words: [u32; 3],
}

impl VehGeom {
    pub fn meshlet_count(&self) -> u32 {
        (self.md_header & 0x7FFF) as u32
    }
    pub fn selector(&self) -> u32 {
        (self.md_words[0] >> 17) & 0xFFF
    }
    pub fn constant_matrix(&self) -> bool {
        self.md_words[0] & (3 << 29) == (3 << 29)
    }
    /// Channel whose original offset is `off`.
    fn channel_at(&self, off: u32) -> Option<usize> {
        (0..52).find(|&ch| self.attr_mask & (1u64 << ch) != 0 && self.offsets[ch] == off && self.strides[ch] != 0)
    }
    /// Whether the vertex and meshlet data can be read (and written, with `write`).
    fn data_ok(&self, write: bool) -> bool {
        // The emulator write-protects title memory to track changes and handles the write fault,
        // so read-only-looking resource pages still take writes (the ped swaps rely on it).
        let _ = write;
        let f = readable;
        self.vb_bytes > 0 && self.md_bytes > 0 && f(self.vb_cpu, self.vb_bytes) && f(self.md_cpu, self.md_bytes)
    }
}

/// Reads a geometry's buffers and layout. `None` if any structure is unreadable.
pub fn read_geom(geom: usize) -> Option<VehGeom> {
    let mut d = VehGeom {
        geom,
        vb: 0,
        vcl: 0,
        vdecl: 0,
        vb_cpu: 0,
        verts: 0,
        attr_mask: 0,
        formats: [0; 52],
        offsets: [0; 52],
        strides: [0; 52],
        vb_bytes: 0,
        header: [0; 32],
        index_count: 0,
        md: 0,
        md_header: 0,
        md_buf: 0,
        md_cpu: 0,
        md_bytes: 0,
        md_words: [0; 3],
    };
    d.vb = ptr(geom + nm::GEOM_VB)?;
    d.vdecl = ptr(geom + nm::GEOM_VDECL)?;
    d.vcl = ptr(d.vb + nm::VB_CHANNEL_LAYOUT)?;
    d.vb_cpu = rd::<usize>(d.vb + nm::VB_GPU_ADDR)?;
    if !readable(d.vcl, nm::VCL_VERT_COUNT + 4) || !readable(d.vdecl, nm::VDECL_FORMATS + 52) {
        return None;
    }
    d.attr_mask = rd::<u64>(d.vdecl + nm::VDECL_ATTR_MASK)?;
    d.verts = rd::<u32>(d.vcl + nm::VCL_VERT_COUNT)? >> 10;
    let mut end = 128usize;
    for ch in 0..52 {
        // SAFETY: both ranges checked above.
        unsafe {
            d.formats[ch] = rdu::<u8>(d.vdecl + nm::VDECL_FORMATS + ch);
            d.offsets[ch] = rdu::<u32>(d.vcl + nm::VCL_OFFSETS + ch * 4);
            d.strides[ch] = rdu::<u8>(d.vcl + nm::VCL_STRIDES + ch);
        }
        if d.attr_mask & (1u64 << ch) != 0 {
            end = end.max(d.offsets[ch] as usize + d.strides[ch] as usize * d.verts as usize);
        }
    }
    d.vb_bytes = if (d.verts as usize) < MAX_VERTS { end } else { 0 };
    if let Some(h) = rd::<[u32; 32]>(d.vb_cpu) {
        d.header = h;
    }
    if let Some(ib) = ptr(geom + nm::GEOM_IB) {
        d.index_count = rd::<u32>(ib + nm::IB_INDEX_COUNT).unwrap_or(0);
    }
    if let Some(md) = ptr(geom + nm::GEOM_MESHLET) {
        d.md = md;
        d.md_header = rd::<u64>(md + nm::MD_HEADER).unwrap_or(0);
        if let Some(buf) = ptr(md + nm::MD_BUFFER) {
            d.md_buf = buf;
            d.md_cpu = rd::<usize>(buf + nm::SGA_BUF_CPU_PTR).unwrap_or(0);
            d.md_bytes = rd::<u32>(buf + nm::SGA_BUF_ELEM_COUNT).unwrap_or(0) as usize * 4;
            if let Some(w) = rd::<[u32; 3]>(d.md_cpu) {
                d.md_words = w;
            }
        }
    }
    Some(d)
}

/// The models of a `grmLod`.
fn lod_models(lod: usize) -> Vec<usize> {
    let Some(arr) = ptr(lod + nm::LOD_MODELS) else { return Vec::new() };
    let n = (rd::<u16>(lod + nm::LOD_COUNT).unwrap_or(0) as usize).min(MAX_MODELS);
    (0..n).filter_map(|i| ptr(arr + i * 8)).collect()
}

/// The geometries of a `grmModel`.
fn model_geoms(model: usize) -> Vec<usize> {
    let Some(arr) = ptr(model + nm::MODEL_GEOMS) else { return Vec::new() };
    let n = (rd::<u16>(model + nm::MODEL_GEOM_COUNT).unwrap_or(0) as usize).min(MAX_GEOMS);
    (0..n).filter_map(|i| ptr(arr + i * 8)).collect()
}

/// Makes vertex channel `to` read channel `from`'s data in every LOD0 geometry of `drw` (its
/// channel table entry: offset and stride). Returns (table, old `to` offset, old `to` stride)
/// per geometry for [`unalias_vertex_channel`].
pub fn alias_vertex_channel(drw: usize, from: usize, to: usize) -> Vec<(usize, u32, u8)> {
    let mut out = Vec::new();
    let Some(lod0) = ptr(drw + nm::DRAWABLE_LODS) else { return out };
    for m in lod_models(lod0) {
        for g in model_geoms(m) {
            let Some(vb) = ptr(g + nm::GEOM_VB) else { continue };
            let Some(vcl) = ptr(vb + nm::VB_CHANNEL_LAYOUT) else { continue };
            if !readable(vcl, nm::VCL_VERT_COUNT + 4) {
                continue;
            }
            let (Some(off), Some(st)) = (rd::<u32>(vcl + nm::VCL_OFFSETS + from * 4), rd::<u8>(vcl + nm::VCL_STRIDES + from)) else { continue };
            let (Some(old_off), Some(old_st)) = (rd::<u32>(vcl + nm::VCL_OFFSETS + to * 4), rd::<u8>(vcl + nm::VCL_STRIDES + to)) else { continue };
            unsafe {
                core::ptr::write_unaligned((vcl + nm::VCL_OFFSETS + to * 4) as *mut u32, off);
                core::ptr::write_unaligned((vcl + nm::VCL_STRIDES + to) as *mut u8, st);
            }
            out.push((vcl, old_off, old_st));
        }
    }
    out
}

/// Undoes [`alias_vertex_channel`] for channel `to`.
pub fn unalias_vertex_channel(saved: &[(usize, u32, u8)], to: usize) {
    for &(vcl, off, st) in saved {
        if readable(vcl, nm::VCL_VERT_COUNT + 4) {
            unsafe {
                core::ptr::write_unaligned((vcl + nm::VCL_OFFSETS + to * 4) as *mut u32, off);
                core::ptr::write_unaligned((vcl + nm::VCL_STRIDES + to) as *mut u8, st);
            }
        }
    }
}

/// Vertex channel mask of the first LOD0 geometry of `drw` (0 if unreadable).
pub fn drawable_attr_mask(drw: usize) -> u64 {
    let Some(lod0) = ptr(drw + nm::DRAWABLE_LODS) else { return 0 };
    let Some(&m) = lod_models(lod0).first() else { return 0 };
    let Some(&g) = model_geoms(m).first() else { return 0 };
    let Some(vd) = ptr(g + nm::GEOM_VDECL) else { return 0 };
    rd::<u64>(vd + nm::VDECL_ATTR_MASK).unwrap_or(0)
}

/// Shader index of geometry `gi` in `model` (`*(model + MODEL_SHADER_IDX)` as a `u16` array).
fn model_shader_index(model: usize, gi: usize) -> Option<u16> {
    let arr = ptr(model + nm::MODEL_SHADER_IDX)?;
    rd::<u16>(arr + gi * 2)
}

/// `(shader, effect)` of shader `idx` in the drawable's shader group.
fn shader_effect(drw: usize, idx: u16) -> Option<(usize, usize)> {
    let sg = ptr(drw + nm::DRAWABLE_SHADER_GROUP)?;
    let cnt = rd::<u16>(sg + nm::SG_COUNT)?;
    if idx >= cnt {
        return None;
    }
    let arr = ptr(sg + nm::SG_SHADERS)?;
    let sh = ptr(arr + idx as usize * 8)?;
    let tpl = ptr(sh + nm::SHADER_TEMPLATE)?;
    let eff = ptr(tpl)?;
    Some((sh, eff))
}

/// Texture variable name hashes of an effect (first 12).
fn effect_textures(eff: usize) -> String {
    let mut s = String::new();
    let Some(n) = rd::<u8>(eff + nm::EFFECT_LOCAL_COUNT) else { return s };
    let Some(locals) = ptr(eff + nm::EFFECT_LOCALS) else { return s };
    let mut shown = 0;
    for li in 0..n as usize {
        let lp = locals + li * 16;
        let (Some(name), Some(ty)) = (rd::<u32>(lp), rd::<u8>(lp + 12)) else { break };
        if ty == 0 && shown < 12 {
            let tag = match name {
                nm::HASH_DIFFUSE_TEX => "Diffuse",
                nm::HASH_BUMP_TEX => "Bump",
                nm::HASH_SPEC_TEX => "Spec",
                _ => "",
            };
            let _ = write!(s, "{name:08x}{tag} ");
            shown += 1;
        }
    }
    let _ = write!(s, "(locals={n})");
    s
}

/// Vehicle bone names worth labelling in the probe.
const BONE_NAMES: &[&str] = &[
    "chassis", "chassis_dummy", "chassis_lowlod", "bodyshell", "misc_a", "misc_b", "wing_l", "wing_r",
    "aileron_l", "aileron_r", "elevator_l", "elevator_r", "rudder", "rudder_2", "airbrake_l",
    "airbrake_r", "gear_f", "gear_rl", "gear_rr", "gear_door_fl", "gear_door_fr", "gear_door_rl",
    "gear_door_rr", "gear_door_rl1", "gear_door_rr1", "wheel_lf", "wheel_rf", "wheel_lr", "wheel_rr",
    "door_dside_f", "door_pside_f", "canopy", "cockpit", "seat_dside_f", "prop_1", "exhaust",
    "exhaust_2", "weapon_1a", "weapon_1b", "afterburner", "windscreen", "overheat",
];

fn bone_label(id: u32) -> &'static str {
    BONE_NAMES.iter().copied().find(|n| joaat_lower(n) == id || (joaat_lower(n) & 0xFFFF) == id).unwrap_or("")
}

/// Most frequent element (first `stride` bytes) of channel `ch` over the original vertices.
fn dominant_element(d: &VehGeom, ch: usize) -> Option<([u8; 16], u32, usize)> {
    let st = d.strides[ch] as usize;
    if st == 0 || st > 16 || d.verts == 0 {
        return None;
    }
    let base = d.vb_cpu + d.offsets[ch] as usize;
    if !readable(base, st * d.verts as usize) {
        return None;
    }
    let mut counts: BTreeMap<[u8; 16], u32> = BTreeMap::new();
    for i in 0..d.verts as usize {
        let mut k = [0u8; 16];
        for (b, slot) in k.iter_mut().enumerate().take(st) {
            // SAFETY: range checked above.
            *slot = unsafe { rdu::<u8>(base + i * st + b) };
        }
        *counts.entry(k).or_insert(0) += 1;
    }
    let distinct = counts.len();
    counts.into_iter().max_by_key(|e| e.1).map(|(k, n)| (k, n, distinct))
}

/// Bounding box of the decoded quantized slots `(A, B, C)` (`value * scale + offset`).
fn slot_bbox(d: &VehGeom) -> Option<([f32; 3], [f32; 3])> {
    if d.attr_mask & 1 == 0 || d.strides[0] != 8 || d.verts == 0 {
        return None;
    }
    let base = d.vb_cpu + d.offsets[0] as usize;
    if !readable(base, 8 * d.verts as usize) {
        return None;
    }
    let f = |w: usize| f32::from_bits(d.header[w]);
    let (off, sc) = ([f(24), f(25), f(26)], [f(28), f(29), f(30)]);
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for i in 0..d.verts as usize {
        // SAFETY: range checked above.
        let (w0, w1) = unsafe { (rdu::<u32>(base + i * 8), rdu::<u32>(base + i * 8 + 4)) };
        let q = [(w0 >> 8) as f32, ((w0 & 0xFF) | ((w1 & 0xFFFF) << 8)) as f32, (w1 >> 16) as f32];
        for a in 0..3 {
            let v = q[a] * sc[a] + off[a];
            lo[a] = lo[a].min(v);
            hi[a] = hi[a].max(v);
        }
    }
    Some((lo, hi))
}

// --- Probe ------------------------------------------------------------------------------------------

/// Logs a live vehicle's fragInst, fragType and every drawable reachable from it, down to each
/// geometry's buffers, channel layout, quantization header, meshlet selector, and capacities.
pub fn probe_vehicle(veh: usize) {
    if !plausible(veh) || !readable(veh, 0xB8) {
        crate::dlog!("native_vehicle: bad vehicle pointer {veh:#x}");
        return;
    }
    let ty = rd::<u8>(veh + g::entity::TYPE).unwrap_or(0);
    let id = rd::<u32>(veh + g::entity::ID).unwrap_or(0);
    let arch = ptr(veh + g::entity::ARCHETYPE).unwrap_or(0);
    let hash = if arch != 0 { rd::<u64>(arch + g::archetype::MODEL_HASH).unwrap_or(0) } else { 0 };
    let lazer = lazer_model_hash();
    let dh = ptr(veh + g::ENTITY_DRAWABLE).unwrap_or(0);
    let phys = ptr(veh + g::entity::PHYSICS_INST).unwrap_or(0);
    let c97 = component97(id).unwrap_or(0);
    let fi = vehicle_frag_inst(veh).unwrap_or(0);
    crate::dlog!(
        "native_vehicle: veh={veh:#x} type={ty} id={id:#x} model={hash:#018x} (lazer={lazer:#x?}) dh={dh:#x} phys={phys:#x} comp97={c97:#x} fragInst={fi:#x}"
    );
    if fi != 0 {
        let ce = ptr(fi + FRAG_INST_CACHE_ENTRY).unwrap_or(0);
        let sk = ptr(fi + FRAG_INST_SKELETON).unwrap_or(0);
        let ft = ptr(fi + FRAG_INST_TYPE).unwrap_or(0);
        crate::dlog!("native_vehicle:   fragInst cache={ce:#x} skel={sk:#x} type={ft:#x}");
        if ft != 0 {
            let groups = ptr(ft + FRAG_TYPE_GROUPS).unwrap_or(0);
            let ng = rd::<u16>(ft + FRAG_TYPE_GROUP_COUNT).unwrap_or(0);
            let drw = ptr(ft + FRAG_TYPE_DRAWABLE).unwrap_or(0);
            crate::dlog!("native_vehicle:   fragType drawable={drw:#x} groups={groups:#x} n={ng}");
        }
    }
    if dh != 0 {
        let d8 = ptr(dh + nm::DH_DRAWABLE).unwrap_or(0);
        crate::dlog!("native_vehicle:   draw handler +0x08={d8:#x} (drawable-like: {})", looks_like_drawable(d8));
    }
    let drws = vehicle_drawables(veh);
    crate::dlog!("native_vehicle:   {} drawable(s): {:x?}", drws.len(), drws);
    for (k, (tag, drw)) in drws.iter().enumerate() {
        probe_vehicle_drawable(tag, *drw, k == 0);
    }
}

/// Probes a live [`crate::Vehicle`].
pub fn probe(v: &crate::Vehicle<'_>) {
    match v.entity().live() {
        Ok(p) => probe_vehicle(p),
        Err(_) => crate::dlog!("native_vehicle: vehicle is not alive"),
    }
}

/// Logs one drawable: skeleton bones, LODs, and every model/geometry (full detail for LOD0 when
/// `detail`).
pub fn probe_vehicle_drawable(tag: &str, drw: usize, detail: bool) {
    let sg = ptr(drw + nm::DRAWABLE_SHADER_GROUP).unwrap_or(0);
    let sc = if sg != 0 { rd::<u16>(sg + nm::SG_COUNT).unwrap_or(0) } else { 0 };
    let lods: Vec<usize> = (0..DRAWABLE_LOD_COUNT).map(|i| rd::<usize>(drw + nm::DRAWABLE_LODS + i * 8).unwrap_or(0)).collect();
    let dist = rd::<[f32; 4]>(drw + DRAWABLE_LOD_DIST).unwrap_or([0.0; 4]);
    let buckets = rd::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS).unwrap_or([0; 4]);
    crate::dlog!(
        "native_vehicle: drawable[{tag}]={drw:#x} sg={sg:#x} shaders={sc} lods={lods:#x?} dist={dist:?} buckets={buckets:#x?}"
    );
    if let Some(sd) = ptr(drw + DRAWABLE_SKELETON_DATA) {
        let nb = rd::<u16>(sd + nm::SKEL_DATA_NUM_BONES).unwrap_or(0) as usize;
        let bones = ptr(sd + nm::SKEL_DATA_BONES).unwrap_or(0);
        let mut s = String::new();
        if bones != 0 && nb <= 512 {
            for i in 0..nb.min(96) {
                let b = bones + i * nm::BONE_DATA_STRIDE;
                let bid = rd::<u32>(b + nm::BONE_DATA_ID_OFF).unwrap_or(0);
                let t = rd::<[f32; 3]>(b + 0x10).unwrap_or([0.0; 3]);
                let _ = write!(s, "[{i}:{bid:x}{} ({:.2},{:.2},{:.2})] ", bone_label(bid), t[0], t[1], t[2]);
            }
        }
        crate::dlog!("native_vehicle:   skeleton data={sd:#x} bones={nb}: {s}");
    }
    for (li, &lod) in lods.iter().enumerate() {
        if !plausible(lod) || lods[..li].contains(&lod) {
            continue;
        }
        let models = lod_models(lod);
        let mut total_v = 0u64;
        let mut total_m = 0u64;
        let mut total_vb = 0u64;
        let mut total_md = 0u64;
        crate::dlog!("native_vehicle:   lod[{li}]={lod:#x} models={}", models.len());
        for (mi, &model) in models.iter().enumerate() {
            let gc = rd::<u16>(model + nm::MODEL_GEOM_COUNT).unwrap_or(0);
            let mc = rd::<u16>(model + nm::MODEL_MATRIX_COUNT).unwrap_or(0);
            let mask = rd::<u8>(model + nm::MODEL_MASK).unwrap_or(0);
            let flags = rd::<u8>(model + nm::MODEL_FLAGS).unwrap_or(0);
            let raw = rd::<[u32; 16]>(model).unwrap_or([0; 16]);
            let mut pal = String::new();
            if mc > 0 && mc <= 64 {
                if let Some(p) = ptr(model + MODEL_BONE_PALETTE) {
                    for k in 0..mc as usize {
                        let id = rd::<u32>(p + k * 4).unwrap_or(0);
                        let _ = write!(pal, "{id:x}{} ", bone_label(id));
                    }
                }
            }
            crate::dlog!(
                "native_vehicle:     model[{mi}]={model:#x} geoms={gc} matrices={mc} mask={mask:#x} flags={flags:#x} palette=[{pal}] raw={raw:08x?}"
            );
            for (gi, &geom) in model_geoms(model).iter().enumerate() {
                let Some(d) = read_geom(geom) else {
                    crate::dlog!("native_vehicle:       geom[{gi}]={geom:#x} unreadable");
                    continue;
                };
                total_v += d.verts as u64;
                total_m += d.meshlet_count() as u64;
                total_vb += d.vb_bytes as u64;
                total_md += d.md_bytes as u64;
                let shader = model_shader_index(model, gi);
                let eff = shader.and_then(|s| shader_effect(drw, s));
                crate::dlog!(
                    "native_vehicle:       geom[{gi}]={geom:#x} verts={} idx={} mask={:#x} vb_cap={}B md_cap={}B meshlets={} md_hdr={:#x} md_w=[{:#010x},{},{}] sel={:#x} b29={} b30={} const={} b15_16={} shader={shader:?} eff={:#x}",
                    d.verts,
                    d.index_count,
                    d.attr_mask,
                    d.vb_bytes,
                    d.md_bytes,
                    d.meshlet_count(),
                    d.md_header,
                    d.md_words[0],
                    d.md_words[1],
                    d.md_words[2],
                    d.selector(),
                    (d.md_words[0] >> 29) & 1,
                    (d.md_words[0] >> 30) & 1,
                    d.constant_matrix(),
                    (d.md_words[0] >> 15) & 3,
                    eff.map(|e| e.1).unwrap_or(0),
                );
                if !(detail && li == 0) {
                    continue;
                }
                probe_geom_detail(&d);
                if let Some((_, e)) = eff {
                    crate::dlog!("native_vehicle:         textures: {}", effect_textures(e));
                }
            }
        }
        crate::dlog!(
            "native_vehicle:   lod[{li}] totals: verts={total_v} meshlets={total_m} vb_cap={total_vb}B md_cap={total_md}B"
        );
    }
}

fn probe_geom_detail(d: &VehGeom) {
    let mut chs = String::new();
    for ch in 0..52 {
        if d.attr_mask & (1u64 << ch) != 0 {
            let _ = write!(chs, "ch{ch}(fmt={} off={} st={}) ", d.formats[ch], d.offsets[ch], d.strides[ch]);
        }
    }
    crate::dlog!("native_vehicle:         channels: {chs}");
    let mut slots = String::new();
    for s in 0..24 {
        let w = d.header[s];
        if w != 0 {
            let off = (w >> 8) * 2;
            let ch = d.channel_at(off);
            let _ = write!(slots, "s{s}={w:#x}(off={off} type={} ch={ch:?}) ", w & 0x1F);
        }
    }
    let f = |w: usize| f32::from_bits(d.header[w]);
    crate::dlog!(
        "native_vehicle:         header: {slots}| w23={:#x} offset=({:.4},{:.4},{:.4}) axis_sel={} scale=({:.3e},{:.3e},{:.3e}) uv_scale={}",
        d.header[23],
        f(24),
        f(25),
        f(26),
        d.header[27],
        f(28),
        f(29),
        f(30),
        f(31)
    );
    if let Some((lo, hi)) = slot_bbox(d) {
        crate::dlog!(
            "native_vehicle:         slot bbox A=[{:.3},{:.3}] B=[{:.3},{:.3}] C=[{:.3},{:.3}] (axis_sel 0: bone space = (C,B,A))",
            lo[0], hi[0], lo[1], hi[1], lo[2], hi[2]
        );
    }
    // Per-vertex matrix index channel (header word 8), and every other non-geometric channel.
    let w8 = d.header[8];
    let idx_ch = if w8 != 0 { d.channel_at((w8 >> 8) * 2) } else { None };
    crate::dlog!("native_vehicle:         matrix-index channel (header word 8 = {w8:#x}): {idx_ch:?}");
    for ch in 0..52 {
        if d.attr_mask & (1u64 << ch) == 0 || matches!(ch, 0 | 4 | 28 | 29) {
            continue;
        }
        if let Some((k, n, distinct)) = dominant_element(d, ch) {
            let st = d.strides[ch] as usize;
            crate::dlog!(
                "native_vehicle:         ch{ch} dominant={:02x?} ({n}/{} verts, {distinct} distinct)",
                &k[..st],
                d.verts
            );
        }
    }
}

// --- In-place replacement ---------------------------------------------------------------------------

/// How [`install_vehicle_mesh`] places and writes the `.glb`.
#[derive(Clone, Copy, Debug)]
pub struct VehicleMeshOptions {
    /// Host geometry `(model, geometry)` in LOD0; `None` picks the one with the most vertex-buffer
    /// capacity.
    pub host: Option<(usize, usize)>,
    /// Spill triangles that don't fit into the host model's other geometries that use the same
    /// shader effect (the vertices stay on the host model's matrix).
    pub spill: bool,
    /// Uniform scale, then this offset (vehicle space, metres) after the `.glb` -> vehicle rotation.
    pub scale: f32,
    pub offset: [f32; 3],
    /// Centre the `.glb` on the host geometry's original bounding box instead of using `offset`.
    pub auto_align: bool,
    /// Zero the meshlet count of every other LOD0 geometry.
    pub hide_others: bool,
    /// Point LOD1..3 at LOD0 so the replacement shows at every distance.
    pub collapse_lods: bool,
    pub flip_winding: bool,
    /// Write the `.glb` vertex colours into COLOR0 (else the original's dominant value).
    pub vertex_colors: bool,
    /// UVs index a 256x2 palette of the vertex colours ([`VehicleMeshSwap::palette`]) for a
    /// texture the caller binds as `DiffuseTex`.
    pub palette_uvs: bool,
}

impl Default for VehicleMeshOptions {
    fn default() -> Self {
        Self {
            host: None,
            spill: true,
            scale: 1.0,
            // The Bombardiro sits on y = 0 in the .glb; the Lazer's origin is ~1.95 m above ground.
            offset: [0.0, 0.0, -1.95],
            auto_align: false,
            hide_others: true,
            collapse_lods: true,
            flip_winding: false,
            vertex_colors: true,
            palette_uvs: true,
        }
    }
}

/// `.glb` position/direction -> vehicle space (X right, Y forward, Z up). The source model faces
/// +Z with Y up in glTF; `GlbAsset` already turned that into `(x, -z, y)` for [`CoordSystem::GtaZUp`].
fn glb_to_vehicle(v: [f32; 3], cs: &CoordSystem) -> [f32; 3] {
    match cs {
        CoordSystem::GltfYUp => [-v[0], v[2], v[1]],
        CoordSystem::GtaZUp => [-v[0], -v[1], v[2]],
    }
}

struct HostBackup {
    geom: usize,
    vb: usize,
    vcl: usize,
    md: usize,
    md_buf: usize,
    vb_cpu: usize,
    vb_orig: Vec<u8>,
    md_cpu: usize,
    md_orig: Vec<u8>,
    vcl_offsets: [u32; 52],
    vcl_vert_count: u32,
    md_header: u64,
    /// What the install wrote, to tell our still-live buffers from freed or recycled memory.
    installed_header: u64,
    installed_vb_head: [u8; 64],
}

impl HostBackup {
    /// Whether the geometry still owns the same buffers (the model hasn't streamed out).
    fn resident(&self) -> bool {
        rd::<usize>(self.geom + nm::GEOM_VB) == Some(self.vb)
            && rd::<usize>(self.vb + nm::VB_GPU_ADDR) == Some(self.vb_cpu)
            && rd::<usize>(self.vb + nm::VB_CHANNEL_LAYOUT) == Some(self.vcl)
            && rd::<usize>(self.geom + nm::GEOM_MESHLET) == Some(self.md)
            && rd::<usize>(self.md + nm::MD_BUFFER) == Some(self.md_buf)
            && rd::<usize>(self.md_buf + nm::SGA_BUF_CPU_PTR) == Some(self.md_cpu)
            && rd::<u64>(self.md + nm::MD_HEADER) == Some(self.installed_header)
            && readable(self.vb_cpu, 64)
            // SAFETY: checked readable.
            && unsafe { core::slice::from_raw_parts(self.vb_cpu as *const u8, 64) } == &self.installed_vb_head[..]
            // (Readable, not writable: the runtime keeps streamed asset pages read-only and
            // takes the first write through its own fault handler.)
            && readable(self.vb_cpu, self.vb_orig.len())
            && readable(self.md_cpu, self.md_orig.len())
            && readable(self.vcl, nm::VCL_VERT_COUNT + 4)
            && readable(self.md + nm::MD_HEADER, 8)
    }
}

/// An installed in-place vehicle mesh replacement. Call [`VehicleMeshSwap::restore`] before the
/// vehicle model can stream out (the buffers belong to the shared model).
pub struct VehicleMeshSwap {
    pub drawable: usize,
    hosts: Vec<HostBackup>,
    /// (MeshletData, original header) of hidden geometries.
    hidden: Vec<(usize, usize, u64)>,
    /// (address of a LOD pointer, original value).
    lods: Vec<(usize, usize)>,
    /// Vertex-colour palette the UVs point into (256 entries, row 0.5 of a 256x2 texture).
    pub palette: Option<Vec<[u8; 4]>>,
    pub verts: usize,
    pub tris: usize,
    restored: bool,
}

impl VehicleMeshSwap {
    /// The drawable this swap patched.
    pub fn drawable(&self) -> usize {
        self.drawable
    }

    /// Why the swap isn't live (first failing check per host), for logs.
    pub fn liveness_report(&self) -> alloc::string::String {
        let mut out = alloc::string::String::new();
        for h in &self.hosts {
            let checks = [
                ("geom.vb", rd::<usize>(h.geom + nm::GEOM_VB) == Some(h.vb)),
                ("vb.cpu", rd::<usize>(h.vb + nm::VB_GPU_ADDR) == Some(h.vb_cpu)),
                ("vb.vcl", rd::<usize>(h.vb + nm::VB_CHANNEL_LAYOUT) == Some(h.vcl)),
                ("geom.md", rd::<usize>(h.geom + nm::GEOM_MESHLET) == Some(h.md)),
                ("md.buf", rd::<usize>(h.md + nm::MD_BUFFER) == Some(h.md_buf)),
                ("buf.cpu", rd::<usize>(h.md_buf + nm::SGA_BUF_CPU_PTR) == Some(h.md_cpu)),
                ("md.header", rd::<u64>(h.md + nm::MD_HEADER) == Some(h.installed_header)),
                ("vb.head", readable(h.vb_cpu, 64) && rd::<[u8; 64]>(h.vb_cpu) == Some(h.installed_vb_head)),
            ];
            let bad: Vec<&str> = checks.iter().filter(|c| !c.1).map(|c| c.0).collect();
            out += &alloc::format!("[{}; header now {:x?} want {:#x}] ", bad.join(","), rd::<u64>(h.md + nm::MD_HEADER), h.installed_header);
        }
        out
    }

    /// Whether every patched buffer still holds our mesh (the model hasn't streamed out).
    pub fn is_live(&self) -> bool {
        !self.restored && self.hosts.iter().all(|h| h.resident())
    }

    /// Writes every original byte and header back, where the buffers are still the same ones.
    pub fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        let mut skipped = 0;
        for h in &self.hosts {
            if !h.resident() {
                skipped += 1;
                continue;
            }
            // SAFETY: `resident` checked every range is the same writable buffer.
            unsafe {
                core::ptr::copy_nonoverlapping(h.vb_orig.as_ptr(), h.vb_cpu as *mut u8, h.vb_orig.len());
                core::ptr::copy_nonoverlapping(h.md_orig.as_ptr(), h.md_cpu as *mut u8, h.md_orig.len());
                for ch in 0..52 {
                    wru::<u32>(h.vcl + nm::VCL_OFFSETS + ch * 4, h.vcl_offsets[ch]);
                }
                wru::<u32>(h.vcl + nm::VCL_VERT_COUNT, h.vcl_vert_count);
                wru::<u64>(h.md + nm::MD_HEADER, h.md_header);
            }
        }
        if skipped > 0 {
            // The asset streamed out (its memory may already belong to something else): the
            // next load reads fresh data, so there is nothing to put back and nothing safe to touch.
            crate::dlog!("native_vehicle: drawable {:#x} streamed out; nothing restored", self.drawable);
            return;
        }
        for &(geom, md, hdr) in &self.hidden {
            if rd::<usize>(geom + nm::GEOM_MESHLET) == Some(md)
                && rd::<u64>(md + nm::MD_HEADER) == Some(hdr & !0x7FFF)
                && writable(md + nm::MD_HEADER, 8)
            {
                // SAFETY: checked writable and still this geometry's meshlet data.
                unsafe { wru::<u64>(md + nm::MD_HEADER, hdr) };
            }
        }
        if looks_like_drawable(self.drawable) {
            let lod0 = rd::<usize>(self.drawable + nm::DRAWABLE_LODS);
            for &(addr, orig) in &self.lods {
                if rd::<usize>(addr) == lod0 && writable(addr, 8) {
                    // SAFETY: checked writable; the drawable is still structurally valid.
                    unsafe { wru::<usize>(addr, orig) };
                }
            }
        }
        crate::dlog!(
            "native_vehicle: restored drawable {:#x} ({} hosts, {skipped} no longer resident)",
            self.drawable,
            self.hosts.len()
        );
    }
}

/// A built chunk for one host geometry.
struct Built {
    vb: Vec<u8>,
    channel_offsets: [u32; 52],
    verts: u32,
    md: Vec<u32>,
    md_header: u64,
}

/// The prepared `.glb` in host vertex space.
struct Prepared {
    /// Vertex-space positions (`bind_to_vertex_space` of the vehicle-space position).
    vs: Vec<[f32; 3]>,
    /// Vehicle-space normals (the encoder packs normals in bone space, as for peds).
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    colors: Vec<[u8; 4]>,
    /// Triangles, spatially sorted.
    tris: Vec<[u32; 3]>,
}

/// Original per-channel fill for channels the encoder doesn't write (matrix indices, weights,
/// region bytes, tangents ...).
fn host_fills(d: &VehGeom, vertex_colors: bool) -> Vec<(usize, [u8; 16])> {
    let mut out = Vec::new();
    for ch in 0..52 {
        if d.attr_mask & (1u64 << ch) == 0 || d.strides[ch] == 0 {
            continue;
        }
        let (fmt, st) = (d.formats[ch], d.strides[ch]);
        let encoded = match (ch, fmt, st) {
            (0, _, 8) => true,
            (4, 24 | 41, 4) => true,
            (28, 38, 4) => true,
            (24, 28, 4) => vertex_colors,
            _ => false,
        };
        if encoded {
            continue;
        }
        if let Some((k, _, _)) = dominant_element(d, ch) {
            out.push((ch, k));
        }
    }
    out
}

/// Builds the vertex and meshlet buffers for triangles `tris` on host `d`.
fn build_chunk(
    p: &Prepared,
    tris: &[[u32; 3]],
    d: &VehGeom,
    tpl: &SoaTemplate,
    fills: &[(usize, [u8; 16])],
    remap: &mut Vec<u32>,
) -> Option<Built> {
    remap.clear();
    remap.resize(p.vs.len(), u32::MAX);
    let mut order: Vec<u32> = Vec::new();
    let mut local: Vec<u32> = Vec::with_capacity(tris.len() * 3);
    for t in tris {
        for &v in t {
            let v = v as usize;
            if remap[v] == u32::MAX {
                remap[v] = order.len() as u32;
                order.push(v as u32);
            }
            local.push(remap[v]);
        }
    }
    if order.is_empty() || order.len() > u16::MAX as usize {
        return None;
    }
    let pick = |src: &[[f32; 3]]| -> Vec<[f32; 3]> { order.iter().map(|&i| src[i as usize]).collect() };
    let vs = pick(&p.vs);
    let normals = pick(&p.normals);
    let uvs: Vec<[f32; 2]> = order.iter().map(|&i| p.uvs.get(i as usize).copied().unwrap_or([0.0, 0.0])).collect();
    let colors: Vec<[u8; 4]> =
        order.iter().map(|&i| p.colors.get(i as usize).copied().unwrap_or([255, 255, 255, 255])).collect();
    let n = vs.len();
    let pidx = vec![[0u16; 4]; n];
    let weights = vec![[1.0f32, 0.0, 0.0, 0.0]; n];
    let mut built = build_native_vb(tpl, &vs, &normals, &uvs, &colors, &pidx, &weights)?;
    for &(ch, k) in fills {
        let st = d.strides[ch] as usize;
        let off = built.channel_offsets[ch] as usize;
        if st == 0 || off == 0 || off + st * n > built.bytes.len() {
            continue;
        }
        for i in 0..n {
            built.bytes[off + i * st..off + (i + 1) * st].copy_from_slice(&k[..st]);
        }
    }
    let asset = GlbAsset {
        positions: vs,
        normals: Vec::new(),
        tangents: Vec::new(),
        uvs: Vec::new(),
        colors: Vec::new(),
        joints: Vec::new(),
        weights: Vec::new(),
        indices: local,
        triangle_materials: Vec::new(),
        joint_names: Vec::new(),
        joint_parents: Vec::new(),
        inverse_bind_matrices: Vec::new(),
        materials: Vec::new(),
        coord_system: CoordSystem::GltfYUp,
    };
    let pack = NativeMeshPack::from_glb(&asset, |_| 0);
    let (mut md, md_header) = build_rage_meshlet_buf(&pack)?;
    md[0] = (md[0] & !MESHLET_SELECTOR_MASK) | (d.md_words[0] & MESHLET_SELECTOR_MASK);
    Some(Built { vb: built.bytes, channel_offsets: built.channel_offsets, verts: built.vert_count, md, md_header })
}

fn fits(b: &Built, d: &VehGeom) -> bool {
    b.vb.len() <= d.vb_bytes && b.md.len() * 4 <= d.md_bytes
}

/// The largest prefix of `tris` (at least one triangle) that fits host `d`, with its build.
fn fit_prefix(
    p: &Prepared,
    tris: &[[u32; 3]],
    d: &VehGeom,
    tpl: &SoaTemplate,
    fills: &[(usize, [u8; 16])],
    remap: &mut Vec<u32>,
) -> Option<(usize, Built)> {
    if let Some(b) = build_chunk(p, tris, d, tpl, fills, remap) {
        if fits(&b, d) {
            return Some((tris.len(), b));
        }
    }
    let (mut lo, mut hi) = (0usize, tris.len());
    let mut best: Option<(usize, Built)> = None;
    for _ in 0..20 {
        if hi - lo <= 64 {
            break;
        }
        let mid = (lo + hi) / 2;
        match build_chunk(p, &tris[..mid], d, tpl, fills, remap) {
            Some(b) if fits(&b, d) => {
                lo = mid;
                best = Some((mid, b));
            }
            _ => hi = mid,
        }
    }
    best
}

/// Writes `asset` into a vehicle drawable's LOD0 geometry in place, every vertex bound to the
/// host's own matrix (the host's meshlet selector bits are kept, and the channels the encoder
/// doesn't produce, including any per-vertex matrix index, repeat the host's most common value).
/// Hides the other LOD0 geometries and folds LOD1..3 onto LOD0 as `opts` asks.
pub fn install_vehicle_mesh(drw: usize, asset: &GlbAsset, opts: &VehicleMeshOptions) -> Option<VehicleMeshSwap> {
    if !looks_like_drawable(drw) || asset.positions.is_empty() || asset.indices.len() < 3 {
        crate::dlog!("native_vehicle: install aborted (drawable {drw:#x} invalid or empty mesh)");
        return None;
    }
    let Some(lod0) = ptr(drw + nm::DRAWABLE_LODS) else {
        crate::dlog!("native_vehicle: install aborted (no LOD0)");
        return None;
    };
    let models = lod_models(lod0);
    // Every LOD0 geometry: (model index, geom index, model, desc).
    let mut all: Vec<(usize, usize, usize, VehGeom)> = Vec::new();
    for (mi, &m) in models.iter().enumerate() {
        for (gi, &geom) in model_geoms(m).iter().enumerate() {
            if let Some(d) = read_geom(geom) {
                all.push((mi, gi, m, d));
            }
        }
    }
    let usable = |d: &VehGeom| {
        d.attr_mask & 1 != 0 && d.strides[0] == 8 && d.md_cpu != 0 && d.meshlet_count() > 0 && d.data_ok(true)
    };
    for (mi, gi, _, d) in &all {
        crate::dlog!(
            "native_vehicle: lod0 geom m{mi} g{gi}: pos_attr={} stride0={} md_cpu={:#x} meshlets={} data_ok={} vb={}B",
            d.attr_mask & 1 != 0,
            d.strides[0],
            d.md_cpu,
            d.meshlet_count(),
            d.data_ok(true),
            d.vb_bytes
        );
    }
    let primary = match opts.host {
        Some((mi, gi)) => all.iter().position(|e| e.0 == mi && e.1 == gi)?,
        None => all
            .iter()
            .enumerate()
            .filter(|(_, e)| usable(&e.3))
            .max_by_key(|(_, e)| e.3.vb_bytes)
            .map(|(i, _)| i)?,
    };
    if !usable(&all[primary].3) {
        crate::dlog!("native_vehicle: host geometry not usable (layout/meshlets/memory)");
        return None;
    }
    let (pmi, pgi, pmodel, _) = all[primary].clone();
    let peff = model_shader_index(pmodel, pgi).and_then(|s| shader_effect(drw, s)).map(|e| e.1);
    let mut host_ids = vec![primary];
    if opts.spill {
        let mut extra: Vec<usize> = (0..all.len())
            .filter(|&i| {
                let e = &all[i];
                i != primary
                    && e.0 == pmi
                    && usable(&e.3)
                    && model_shader_index(e.2, e.1).and_then(|s| shader_effect(drw, s)).map(|x| x.1) == peff
            })
            .collect();
        extra.sort_by_key(|&i| core::cmp::Reverse(all[i].3.vb_bytes));
        host_ids.extend(extra);
    }

    // The mesh in vehicle space, then vertex space.
    let n = asset.positions.len();
    let mut pos: Vec<[f32; 3]> = asset
        .positions
        .iter()
        .map(|&p| {
            let v = glb_to_vehicle(p, &asset.coord_system);
            [v[0] * opts.scale, v[1] * opts.scale, v[2] * opts.scale]
        })
        .collect();
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in &pos {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    let host_box = slot_bbox(&all[primary].3).map(|(l, h)| (bind_to_vertex_space(l), bind_to_vertex_space(h)));
    let shift = match (opts.auto_align, host_box) {
        (true, Some((hl, hh))) => [0, 1, 2].map(|a| 0.5 * (hl[a] + hh[a]) - 0.5 * (lo[a] + hi[a])),
        _ => opts.offset,
    };
    for p in &mut pos {
        for a in 0..3 {
            p[a] += shift[a];
        }
    }
    crate::dlog!(
        "native_vehicle: glb box (vehicle space, before shift) [{:.2},{:.2}]x[{:.2},{:.2}]x[{:.2},{:.2}] shift={shift:?}; host box (bone space, axis_sel {}) {host_box:?}",
        lo[0], hi[0], lo[1], hi[1], lo[2], hi[2], all[primary].3.header[27]
    );
    let normals: Vec<[f32; 3]> =
        (0..n).map(|i| glb_to_vehicle(asset.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]), &asset.coord_system)).collect();
    let colors: Vec<[u8; 4]> = (0..n).map(|i| asset.colors.get(i).copied().unwrap_or([255, 255, 255, 255])).collect();
    let palette = (opts.palette_uvs && !asset.colors.is_empty()).then(|| build_color_palette(&colors));
    let uvs: Vec<[f32; 2]> = match palette.as_ref() {
        Some((_, slots)) => slots.iter().map(|&k| [(k as f32 + 0.5) / 256.0, 0.5]).collect(),
        None => (0..n).map(|i| asset.uvs.get(i).copied().unwrap_or([0.0, 0.0])).collect(),
    };
    let vs: Vec<[f32; 3]> = pos.iter().map(|&p| bind_to_vertex_space(p)).collect();
    let mut idx: Vec<u32> = asset.indices.clone();
    idx.truncate(idx.len() / 3 * 3);
    if idx.iter().any(|&i| i as usize >= n) {
        crate::dlog!("native_vehicle: install aborted (index out of range)");
        return None;
    }
    if opts.flip_winding {
        for t in idx.chunks_exact_mut(3) {
            t.swap(1, 2);
        }
    }
    sort_triangles_spatially(&vs, &mut idx);
    let tris: Vec<[u32; 3]> = idx.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect();
    let prep = Prepared { vs, normals, uvs, colors, tris };

    // Distribute the triangles over the hosts, largest prefix that fits each.
    let mut remap = Vec::new();
    let mut plan: Vec<(usize, Built)> = Vec::new();
    let mut done = 0usize;
    for &hi_ in &host_ids {
        if done >= prep.tris.len() {
            break;
        }
        let d = &all[hi_].3;
        // SAFETY: `usable` checked the structures; `from_live` reads the decl, layout and header.
        let Some(tpl) = (unsafe { SoaTemplate::from_live(d.vdecl, d.vb) }) else { continue };
        let fills = host_fills(d, opts.vertex_colors);
        match fit_prefix(&prep, &prep.tris[done..], d, &tpl, &fills, &mut remap) {
            Some((k, b)) => {
                crate::dlog!(
                    "native_vehicle: host model[{}] geom[{}]: {k} tris, {} verts, vb {}/{}B, meshlets {}/{}B ({} meshlets), fills={:?}",
                    all[hi_].0, all[hi_].1, b.verts, b.vb.len(), d.vb_bytes, b.md.len() * 4, d.md_bytes,
                    b.md[0] & 0x7FFF, fills.iter().map(|f| f.0).collect::<Vec<_>>()
                );
                done += k;
                plan.push((hi_, b));
            }
            None => crate::dlog!(
                "native_vehicle: host model[{}] geom[{}] too small (vb {}B, md {}B)",
                all[hi_].0, all[hi_].1, d.vb_bytes, d.md_bytes
            ),
        }
    }
    if done < prep.tris.len() {
        crate::dlog!(
            "native_vehicle: install aborted: only {done}/{} triangles fit the {} host geometr(ies); decimate the mesh or allow more hosts",
            prep.tris.len(),
            host_ids.len()
        );
        return None;
    }

    // Write: back up, then overwrite each host in place.
    let mut swap = VehicleMeshSwap {
        drawable: drw,
        hosts: Vec::new(),
        hidden: Vec::new(),
        lods: Vec::new(),
        palette: palette.map(|(p, _)| p),
        verts: 0,
        tris: prep.tris.len(),
        restored: false,
    };
    for (hi_, b) in &plan {
        let d = &all[*hi_].3;
        if !d.data_ok(true) || !readable(d.vcl, nm::VCL_VERT_COUNT + 4) || !readable(d.md + nm::MD_HEADER, 8) {
            crate::dlog!("native_vehicle: host memory not writable, rolling back");
            swap.restore();
            return None;
        }
        // SAFETY: every range checked readable and writable just above.
        unsafe {
            let vb_orig = core::slice::from_raw_parts(d.vb_cpu as *const u8, d.vb_bytes).to_vec();
            let md_orig = core::slice::from_raw_parts(d.md_cpu as *const u8, d.md_bytes).to_vec();
            let mut vcl_offsets = [0u32; 52];
            for (ch, o) in vcl_offsets.iter_mut().enumerate() {
                *o = rdu::<u32>(d.vcl + nm::VCL_OFFSETS + ch * 4);
            }
            let vcl_vert_count = rdu::<u32>(d.vcl + nm::VCL_VERT_COUNT);
            swap.hosts.push(HostBackup {
                geom: d.geom,
                vb: d.vb,
                vcl: d.vcl,
                md: d.md,
                md_buf: d.md_buf,
                vb_cpu: d.vb_cpu,
                vb_orig,
                md_cpu: d.md_cpu,
                md_orig,
                vcl_offsets,
                vcl_vert_count,
                md_header: d.md_header,
                installed_header: b.md_header,
                installed_vb_head: {
                    let mut h = [0u8; 64];
                    let n = b.vb.len().min(64);
                    h[..n].copy_from_slice(&b.vb[..n]);
                    h
                },
            });
            core::ptr::copy_nonoverlapping(b.vb.as_ptr(), d.vb_cpu as *mut u8, b.vb.len());
            core::ptr::copy_nonoverlapping(b.md.as_ptr() as *const u8, d.md_cpu as *mut u8, b.md.len() * 4);
            for ch in 0..52 {
                if b.channel_offsets[ch] != 0 {
                    wru::<u32>(d.vcl + nm::VCL_OFFSETS + ch * 4, b.channel_offsets[ch]);
                }
            }
            wru::<u32>(d.vcl + nm::VCL_VERT_COUNT, (b.verts << 10) | (vcl_vert_count & 0x3FF));
            wru::<u64>(d.md + nm::MD_HEADER, b.md_header);
        }
        swap.verts += b.verts as usize;
    }

    if opts.hide_others {
        let hosts: Vec<usize> = plan.iter().map(|(i, _)| all[*i].3.geom).collect();
        for (_, _, _, d) in &all {
            if hosts.contains(&d.geom) || d.md == 0 || !writable(d.md + nm::MD_HEADER, 8) {
                continue;
            }
            swap.hidden.push((d.geom, d.md, d.md_header));
            // SAFETY: checked writable.
            unsafe { wru::<u64>(d.md + nm::MD_HEADER, d.md_header & !0x7FFF) };
        }
    }
    if opts.collapse_lods {
        for li in 1..DRAWABLE_LOD_COUNT {
            let addr = drw + nm::DRAWABLE_LODS + li * 8;
            let Some(cur) = rd::<usize>(addr) else { continue };
            if plausible(cur) && cur != lod0 && writable(addr, 8) {
                swap.lods.push((addr, cur));
                // SAFETY: checked writable.
                unsafe { wru::<usize>(addr, lod0) };
            }
        }
    }
    crate::dlog!(
        "native_vehicle: INSTALLED on drawable {drw:#x}: {} verts, {} tris over {} host(s); hid {} geometries, folded {} LODs",
        swap.verts,
        swap.tris,
        swap.hosts.len(),
        swap.hidden.len(),
        swap.lods.len()
    );
    Some(swap)
}

/// Installs `asset` on every distinct drawable of a live vehicle ([`vehicle_drawables`]).
/// Every vehicle of the same model shares these drawables, so do this once per model.
pub fn install_on_vehicle(veh: usize, asset: &GlbAsset, opts: &VehicleMeshOptions) -> Vec<VehicleMeshSwap> {
    vehicle_drawables(veh)
        .into_iter()
        .filter_map(|(tag, d)| {
            crate::dlog!("native_vehicle: installing on drawable[{tag}] {d:#x}");
            install_vehicle_mesh(d, asset, opts)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sizes the Bombardiro needs on a typical rigid layout (position 8 B, normal frame 4 B,
    /// COLOR0 4 B, UV0 4 B per vertex).
    #[test]
    fn bombardiro_capacity() {
        let path = alloc::format!("{}/../../assets/brainrot/bombardiro_crocodilo.glb", env!("CARGO_MANIFEST_DIR"));
        let Ok(bytes) = std::fs::read(&path) else { return };
        let asset = GlbAsset::from_bytes_with_coords(&bytes, CoordSystem::GltfYUp).unwrap();
        let mut tpl = SoaTemplate {
            attr_mask: (1 << 0) | (1 << 4) | (1 << 24) | (1 << 28),
            formats: [0; 52],
            old_offsets: [0; 52],
            strides: [0; 52],
            header_u32: [0; 32],
            orig_vert_count: 0,
        };
        for (ch, fmt) in [(0usize, 0u8), (4, 41), (24, 28), (28, 38)] {
            tpl.formats[ch] = fmt;
            tpl.strides[ch] = if ch == 0 { 8 } else { 4 };
        }
        tpl.header_u32[31] = 4.0f32.to_bits();
        let mut d = read_geom_stub();
        d.attr_mask = tpl.attr_mask;
        d.strides = tpl.strides;
        d.formats = tpl.formats;
        d.vb_bytes = usize::MAX;
        d.md_bytes = usize::MAX;
        let n = asset.positions.len();
        let pos: Vec<[f32; 3]> = asset.positions.iter().map(|&p| glb_to_vehicle(p, &asset.coord_system)).collect();
        let mut idx = asset.indices.clone();
        let vs: Vec<[f32; 3]> = pos.iter().map(|&p| bind_to_vertex_space(p)).collect();
        sort_triangles_spatially(&vs, &mut idx);
        let prep = Prepared {
            vs,
            normals: vec![[0.0, 0.0, 1.0]; n],
            uvs: vec![[0.5, 0.5]; n],
            colors: asset.colors.clone(),
            tris: idx.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect(),
        };
        let mut remap = Vec::new();
        let b = build_chunk(&prep, &prep.tris, &d, &tpl, &[], &mut remap).unwrap();
        std::println!(
            "bombardiro: {} verts {} tris -> vb {} B, meshlet buffer {} B ({} meshlets)",
            b.verts,
            prep.tris.len(),
            b.vb.len(),
            b.md.len() * 4,
            b.md[0] & 0x7FFF
        );
        assert_eq!(b.verts as usize, n);
    }

    fn read_geom_stub() -> VehGeom {
        VehGeom {
            geom: 0,
            vb: 0,
            vcl: 0,
            vdecl: 0,
            vb_cpu: 0,
            verts: 0,
            attr_mask: 0,
            formats: [0; 52],
            offsets: [0; 52],
            strides: [0; 52],
            vb_bytes: 0,
            header: [0; 32],
            index_count: 0,
            md: 0,
            md_header: 0,
            md_buf: 0,
            md_cpu: 0,
            md_bytes: 0,
            md_words: [0; 3],
        }
    }
}

/// Live `CVehicle*` of `v` (for the raw-pointer helpers above).
pub fn vehicle_ptr(v: &crate::Vehicle<'_>) -> Option<usize> {
    v.entity().live().ok()
}

/// Logs every drawable reachable from the vehicle entity within two pointer hops (0x400 bytes per
/// level, crash-safe reads), with its LOD0 vertex count, to find the drawable actually rendered
/// (e.g. a high-detail fragment streamed in near the camera).
pub fn deep_scan_drawables(veh: usize) {
    let ok = |p: usize, len: usize| readable(p, len);
    let mut seen: Vec<usize> = Vec::new();
    let report = |tag: &str, p: usize, seen: &mut Vec<usize>| {
        if seen.contains(&p) || !ok(p, 0x100) || !looks_like_drawable(p) {
            return;
        }
        seen.push(p);
        let lod0 = ptr(p + nm::DRAWABLE_LODS).unwrap_or(0);
        let mut verts = 0u32;
        for m in lod_models(lod0) {
            for g in model_geoms(m) {
                if let Some(d) = read_geom(g) {
                    verts += d.verts;
                }
            }
        }
        crate::dlog!("native_vehicle: deep drawable {tag} = {p:#x} lod0_verts={verts}");
    };
    if !ok(veh, 0x400) {
        return;
    }
    for o1 in (0..0x400usize).step_by(8) {
        let p1 = unsafe { core::ptr::read_unaligned((veh + o1) as *const usize) };
        report(&alloc::format!("veh+{o1:#x}"), p1, &mut seen);
        if !ok(p1, 0x400) {
            continue;
        }
        for o2 in (0..0x400usize).step_by(8) {
            let p2 = unsafe { core::ptr::read_unaligned((p1 + o2) as *const usize) };
            report(&alloc::format!("veh+{o1:#x}->+{o2:#x}"), p2, &mut seen);
            if !ok(p2, 0x200) {
                continue;
            }
            for o3 in (0..0x200usize).step_by(8) {
                let p3 = unsafe { core::ptr::read_unaligned((p2 + o3) as *const usize) };
                report(&alloc::format!("veh+{o1:#x}->+{o2:#x}->+{o3:#x}"), p3, &mut seen);
            }
        }
    }
    crate::dlog!("native_vehicle: deep scan done ({} drawables)", seen.len());
}

/// For each LOD0 geometry of `drw`: its shader index, and whether that shader has a `DiffuseTex`
/// texture slot (logged), plus every shader of the group with a `DiffuseTex` slot.
pub fn log_shader_slots(drw: usize) {
    let Some(lod0) = ptr(drw + nm::DRAWABLE_LODS) else { return };
    for (mi, &m) in lod_models(lod0).iter().enumerate() {
        for gi in 0..model_geoms(m).len() {
            let si = model_shader_index(m, gi);
            let has = si
                .and_then(|s| shader_effect(drw, s))
                .is_some_and(|(sh, _)| crate::native_mesh::shader_var_slot(sh, nm::HASH_DIFFUSE_TEX, 0).is_some());
            crate::dlog!("native_vehicle: drw {drw:#x} m{mi} g{gi} shader={si:?} diffuse_slot={has}");
        }
    }
    if let Some(sg) = ptr(drw + nm::DRAWABLE_SHADER_GROUP) {
        let cnt = rd::<u16>(sg + nm::SG_COUNT).unwrap_or(0);
        let mut with = Vec::new();
        for s in 0..cnt {
            if let Some((sh, _)) = shader_effect(drw, s) {
                if crate::native_mesh::shader_var_slot(sh, nm::HASH_DIFFUSE_TEX, 0).is_some() {
                    with.push(s);
                }
            }
        }
        crate::dlog!("native_vehicle: drw {drw:#x} shaders={cnt} with DiffuseTex: {with:?}");
    }
}

/// Points geometry `gi` of LOD0 model `mi` at shader `idx` of the drawable's group; returns the
/// previous index (for restoring).
pub fn set_geometry_shader(drw: usize, mi: usize, gi: usize, idx: u16) -> Option<u16> {
    let lod0 = ptr(drw + nm::DRAWABLE_LODS)?;
    let m = *lod_models(lod0).get(mi)?;
    let arr = ptr(m + nm::MODEL_SHADER_IDX)?;
    let old = rd::<u16>(arr + gi * 2)?;
    unsafe { core::ptr::write_unaligned((arr + gi * 2) as *mut u16, idx) };
    Some(old)
}

/// The shader group of a drawable (for binding textures).
pub fn drawable_shader_group(drw: usize) -> Option<usize> {
    ptr(drw + nm::DRAWABLE_SHADER_GROUP)
}

/// Number of skeleton bones of a drawable (0 if none).
pub fn drawable_bone_count(drw: usize) -> usize {
    if !readable(drw + DRAWABLE_SKELETON_DATA, 8) {
        return 0;
    }
    ptr(drw + DRAWABLE_SKELETON_DATA)
        .and_then(|sd| rd::<u16>(sd + nm::SKEL_DATA_NUM_BONES))
        .map_or(0, |n| n as usize)
}

/// Drawables of the vehicle that share its fragment drawable's skeleton (same bone count),
/// found within two pointer hops of the entity: the fragment drawable first, then the others
/// (e.g. the high-detail one rendered near the camera), largest LOD0 first.
pub fn vehicle_body_drawables(veh: usize) -> Vec<usize> {
    let frag = vehicle_drawables(veh).into_iter().map(|(_, d)| d).next();
    let Some(frag) = frag else { return Vec::new() };
    let bones = drawable_bone_count(frag);
    let mats = |d: usize| -> u16 {
        ptr(d + nm::DRAWABLE_LODS)
            .map(lod_models)
            .and_then(|ms| ms.first().copied())
            .and_then(|m| rd::<u16>(m + nm::MODEL_MATRIX_COUNT))
            .unwrap_or(0)
    };
    let frag_mats = mats(frag);
    let mut found: Vec<(u32, usize)> = Vec::new();
    let mut seen: Vec<usize> = vec![frag];
    let consider = |p: usize, found: &mut Vec<(u32, usize)>, seen: &mut Vec<usize>| {
        if seen.contains(&p) || !readable(p, 0x100) || !looks_like_drawable(p) {
            return;
        }
        seen.push(p);
        let same_skel = bones != 0 && drawable_bone_count(p) == bones;
        let same_mats = frag_mats > 1 && mats(p) == frag_mats;
        if !same_skel && !same_mats {
            return;
        }
        let lod0 = ptr(p + nm::DRAWABLE_LODS).unwrap_or(0);
        let mut verts = 0u32;
        for m in lod_models(lod0) {
            for g in model_geoms(m) {
                if let Some(d) = read_geom(g) {
                    verts += d.verts;
                }
            }
        }
        found.push((verts, p));
    };
    if readable(veh, 0x400) {
        for o1 in (0..0x400usize).step_by(8) {
            let p1 = rd::<usize>(veh + o1).unwrap_or(0);
            consider(p1, &mut found, &mut seen);
            if !readable(p1, 0x400) {
                continue;
            }
            for o2 in (0..0x400usize).step_by(8) {
                let p2 = rd::<usize>(p1 + o2).unwrap_or(0);
                consider(p2, &mut found, &mut seen);
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = vec![frag];
    out.extend(found.into_iter().map(|(_, p)| p));
    out
}

/// First shader of the drawable's group that has a `DiffuseTex` slot.
pub fn first_diffuse_shader(drw: usize) -> Option<u16> {
    let sg = ptr(drw + nm::DRAWABLE_SHADER_GROUP)?;
    let cnt = rd::<u16>(sg + nm::SG_COUNT)?;
    (0..cnt).find(|&s| {
        shader_effect(drw, s).is_some_and(|(sh, _)| crate::native_mesh::shader_var_slot(sh, nm::HASH_DIFFUSE_TEX, 0).is_some())
    })
}

/// Whether LOD0 geometry `(mi, gi)` uses a shader with a `DiffuseTex` slot.
pub fn geometry_has_diffuse(drw: usize, mi: usize, gi: usize) -> bool {
    let Some(lod0) = ptr(drw + nm::DRAWABLE_LODS) else { return false };
    let Some(&m) = lod_models(lod0).get(mi) else { return false };
    model_shader_index(m, gi)
        .and_then(|s| shader_effect(drw, s))
        .is_some_and(|(sh, _)| crate::native_mesh::shader_var_slot(sh, nm::HASH_DIFFUSE_TEX, 0).is_some())
}

/// The per-part drawables of the vehicle's fragment: for each entry of the `fragType`'s
/// group/child pointer table (`+0x20`, count u16 `+0x34`, checked up to 256), every drawable
/// pointer within the entry's first 0x100 bytes and one hop further. Cheap and bounded.
pub fn frag_part_drawables(veh: usize) -> Vec<(String, usize, u32)> {
    let mut out: Vec<(String, usize, u32)> = Vec::new();
    let Some(inst) = vehicle_frag_inst(veh) else { return out };
    let Some(ft) = ptr(inst + FRAG_INST_TYPE) else { return out };
    let verts_of = |d: usize| -> u32 {
        let lod0 = ptr(d + nm::DRAWABLE_LODS).unwrap_or(0);
        lod_models(lod0).into_iter().flat_map(model_geoms).filter_map(read_geom).map(|g| g.verts).sum()
    };
    let mut seen: Vec<usize> = Vec::new();
    let mut add = |tag: String, d: usize, out: &mut Vec<(String, usize, u32)>| {
        if d != 0 && !seen.contains(&d) && readable(d, 0x100) && looks_like_drawable(d) {
            seen.push(d);
            out.push((tag, d, verts_of(d)));
        }
    };
    // Every pointer table among the fragType's first 0x100 bytes whose element count sits nearby.
    for to in (0..0x100usize).step_by(8) {
        let Some(table) = ptr(ft + to) else { continue };
        if !readable(table, 8) {
            continue;
        }
        for k in 0..64usize {
            let Some(e) = rd::<usize>(table + k * 8) else { break };
            if !readable(e, 0x100) {
                continue;
            }
            add(alloc::format!("ft+{to:#x}[{k}]"), e, &mut out);
            for o in (0..0x100usize).step_by(8) {
                let Some(p) = ptr(e + o) else { continue };
                add(alloc::format!("ft+{to:#x}[{k}]+{o:#x}"), p, &mut out);
            }
        }
    }
    for (tag, d, v) in &out {
        crate::dlog!("native_vehicle: frag part drawable {tag} = {d:#x} lod0_verts={v}");
    }
    crate::dlog!("native_vehicle: frag part scan done ({} drawables)", out.len());
    out
}

/// Drawables reachable from the model's archetype (fields and one hop, 0x400 bytes each,
/// crash-safe): the fragment / high-detail fragment drawables the renderer uses for the model.
pub fn archetype_drawables(model_hash: u64) -> Vec<(String, usize, u32)> {
    let mut out: Vec<(String, usize, u32)> = Vec::new();
    let arch = viper_rt::engine::archetype_ptr(model_hash);
    if !readable(arch, 0x400) {
        return out;
    }
    let verts_of = |d: usize| -> u32 {
        let lod0 = ptr(d + nm::DRAWABLE_LODS).unwrap_or(0);
        lod_models(lod0).into_iter().flat_map(model_geoms).filter_map(read_geom).map(|g| g.verts).sum()
    };
    let mut seen: Vec<usize> = Vec::new();
    let mut add = |tag: String, d: usize, out: &mut Vec<(String, usize, u32)>| {
        if d != 0 && !seen.contains(&d) && readable(d, 0x100) && looks_like_drawable(d) {
            seen.push(d);
            out.push((tag, d, verts_of(d)));
        }
    };
    for o1 in (0..0x400usize).step_by(8) {
        let Some(p1) = ptr(arch + o1) else { continue };
        add(alloc::format!("arch+{o1:#x}"), p1, &mut out);
        if !readable(p1, 0x200) {
            continue;
        }
        for o2 in (0..0x200usize).step_by(8) {
            let Some(p2) = ptr(p1 + o2) else { continue };
            add(alloc::format!("arch+{o1:#x}->+{o2:#x}"), p2, &mut out);
        }
    }
    for (t, d, v) in &out {
        crate::dlog!("native_vehicle: archetype drawable {t} = {d:#x} lod0_verts={v}");
    }
    crate::dlog!("native_vehicle: archetype {arch:#x} scan done ({} drawables)", out.len());
    out
}

/// Bounded breadth-first search from the vehicle's `fragType` (pointer fields every 8 bytes over
/// 0x200 bytes, depth <= 4, at most 4000 nodes) for drawables, e.g. fragment child parts.
pub fn frag_bfs_drawables(veh: usize) -> Vec<(String, usize, u32)> {
    let mut out: Vec<(String, usize, u32)> = Vec::new();
    let Some(inst) = vehicle_frag_inst(veh) else { return out };
    let Some(ft) = ptr(inst + FRAG_INST_TYPE) else { return out };
    let verts_of = |d: usize| -> u32 {
        let lod0 = ptr(d + nm::DRAWABLE_LODS).unwrap_or(0);
        lod_models(lod0).into_iter().flat_map(model_geoms).filter_map(read_geom).map(|g| g.verts).sum()
    };
    let mut visited: Vec<usize> = vec![ft];
    let mut queue: alloc::collections::VecDeque<(usize, String, u32)> = alloc::collections::VecDeque::new();
    queue.push_back((ft, String::from("ft"), 0));
    while let Some((node, path, depth)) = queue.pop_front() {
        if visited.len() > 4000 {
            break;
        }
        if !readable(node, 0x200) {
            continue;
        }
        for o in (0..0x200usize).step_by(8) {
            let Some(p) = ptr(node + o) else { continue };
            if visited.contains(&p) || !readable(p, 0x40) {
                continue;
            }
            visited.push(p);
            let tag = alloc::format!("{path}+{o:#x}");
            if readable(p, 0x100) && looks_like_drawable(p) {
                out.push((tag.clone(), p, verts_of(p)));
                continue;
            }
            if depth < 4 {
                queue.push_back((p, tag, depth + 1));
            }
        }
    }
    for (t, d, v) in &out {
        crate::dlog!("native_vehicle: bfs drawable {t} = {d:#x} lod0_verts={v}");
    }
    crate::dlog!("native_vehicle: frag bfs done ({} drawables, {} nodes)", out.len(), visited.len());
    out
}

/// Zeroes the meshlet count of every geometry of every LOD of `drw` (it draws nothing); returns
/// `(MeshletData, original header)` pairs for [`unsilence`].
pub fn silence_drawable(drw: usize) -> Vec<(usize, u64)> {
    let mut out = Vec::new();
    for l in 0..DRAWABLE_LOD_COUNT {
        let Some(lod) = ptr(drw + nm::DRAWABLE_LODS + l * 8) else { continue };
        for m in lod_models(lod) {
            for g in model_geoms(m) {
                if let Some(d) = read_geom(g) {
                    if d.md != 0 && !out.iter().any(|(x, _)| *x == d.md) {
                        out.push((d.md, d.md_header));
                        unsafe { core::ptr::write_unaligned((d.md + nm::MD_HEADER) as *mut u64, d.md_header & !0x7FFF) };
                    }
                }
            }
        }
    }
    out
}

/// Undoes [`silence_drawable`].
pub fn unsilence(saved: &[(usize, u64)]) {
    for &(md, h) in saved {
        unsafe { core::ptr::write_unaligned((md + nm::MD_HEADER) as *mut u64, h) };
    }
}

/// Drawables that share the fragment drawable's shader group (the renderer draws a vehicle's
/// high-detail body from such a drawable with the fragment's shaders): searched from the vehicle
/// entity (two hops) and breadth-first from the `fragType`. The fragment drawable comes first.
pub fn drawables_sharing_shaders(veh: usize) -> Vec<usize> {
    let Some(frag) = vehicle_drawables(veh).into_iter().map(|(_, d)| d).next() else { return Vec::new() };
    let sg = ptr(frag + nm::DRAWABLE_SHADER_GROUP).unwrap_or(0);
    let mut out = vec![frag];
    let consider = |p: usize, out: &mut Vec<usize>| {
        if p != 0 && !out.contains(&p) && readable(p, 0x100) && looks_like_drawable(p) && ptr(p + nm::DRAWABLE_SHADER_GROUP) == Some(sg) {
            out.push(p);
        }
    };
    if readable(veh, 0x400) {
        for o1 in (0..0x400usize).step_by(8) {
            let p1 = rd::<usize>(veh + o1).unwrap_or(0);
            consider(p1, &mut out);
            if !readable(p1, 0x400) {
                continue;
            }
            for o2 in (0..0x400usize).step_by(8) {
                consider(rd::<usize>(p1 + o2).unwrap_or(0), &mut out);
            }
        }
    }
    for (_, d, _) in frag_bfs_drawables(veh) {
        consider(d, &mut out);
    }
    crate::dlog!("native_vehicle: drawables sharing shader group {sg:#x}: {out:#x?}");
    out
}

/// Bounded breadth-first search from the vehicle's `fragInst` (per-instance data: cache entry,
/// clones), logging every drawable with its shader group and LOD0 vertex count.
pub fn inst_bfs_drawables(veh: usize) -> Vec<(String, usize, u32)> {
    let mut out: Vec<(String, usize, u32)> = Vec::new();
    let Some(inst) = vehicle_frag_inst(veh) else { return out };
    let verts_of = |d: usize| -> u32 {
        let lod0 = ptr(d + nm::DRAWABLE_LODS).unwrap_or(0);
        lod_models(lod0).into_iter().flat_map(model_geoms).filter_map(read_geom).map(|g| g.verts).sum()
    };
    let mut visited: Vec<usize> = vec![inst];
    let mut queue: alloc::collections::VecDeque<(usize, String, u32)> = alloc::collections::VecDeque::new();
    queue.push_back((inst, String::from("inst"), 0));
    while let Some((node, path, depth)) = queue.pop_front() {
        if visited.len() > 3000 {
            break;
        }
        if !readable(node, 0x200) {
            continue;
        }
        for o in (0..0x200usize).step_by(8) {
            let Some(p) = ptr(node + o) else { continue };
            if visited.contains(&p) || !readable(p, 0x40) {
                continue;
            }
            visited.push(p);
            let tag = alloc::format!("{path}+{o:#x}");
            if readable(p, 0x100) && looks_like_drawable(p) {
                out.push((tag.clone(), p, verts_of(p)));
                continue;
            }
            if depth < 3 {
                queue.push_back((p, tag, depth + 1));
            }
        }
    }
    for (t, d, v) in &out {
        let sg = ptr(d + nm::DRAWABLE_SHADER_GROUP).unwrap_or(0);
        crate::dlog!("native_vehicle: inst drawable {t} = {d:#x} sg={sg:#x} lod0_verts={v}");
    }
    crate::dlog!("native_vehicle: inst bfs done ({} drawables, {} nodes)", out.len(), visited.len());
    out
}

/// Incremental scan of the process's committed read-write memory for qwords equal to any of
/// `targets`, a slice per call so no frame stalls.
pub struct PtrScan {
    targets: Vec<usize>,
    cursor: usize,
    pub hits: Vec<(usize, usize)>,
    pub done: bool,
    pub scanned: usize,
    ranges: Vec<(usize, usize)>,
}

impl PtrScan {
    pub fn new(targets: Vec<usize>) -> Self {
        Self { targets, cursor: 0x1_0000, hits: Vec::new(), done: false, scanned: 0, ranges: Vec::new() }
    }

    /// Scan only within `ranges` (sorted, merged here).
    pub fn with_ranges(targets: Vec<usize>, mut ranges: Vec<(usize, usize)>) -> Self {
        ranges.sort();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (lo, hi) in ranges {
            match merged.last_mut() {
                Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
                _ => merged.push((lo, hi)),
            }
        }
        let cursor = merged.first().map(|r| r.0).unwrap_or(0x1_0000);
        Self { targets, cursor, hits: Vec::new(), done: false, scanned: 0, ranges: merged }
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Scan up to `budget` bytes; returns whether the scan finished.
    pub fn step(&mut self, budget: usize) -> bool {
        let mut left = budget;
        while !self.done && left > 0 {
            if !self.ranges.is_empty() {
                match self.ranges.iter().find(|r| self.cursor < r.1) {
                    Some(r) => self.cursor = self.cursor.max(r.0),
                    None => {
                        self.done = true;
                        break;
                    }
                }
            }
            if !in_user(self.cursor) {
                self.done = true;
                break;
            }
            let Some(r) = viper_rt::sys::query(self.cursor) else {
                self.done = true;
                break;
            };
            let end = r.base.saturating_add(r.size.max(0x1000));
            if !(r.readable() && r.writable()) || self.hits.len() > 4096 {
                self.cursor = end;
                continue;
            }
            let range_end = self.ranges.iter().find(|r| self.cursor < r.1).map(|r| r.1).unwrap_or(usize::MAX);
            let end = end.min(range_end);
            let stop = end.min(self.cursor.saturating_add(left));
            let mut a = (self.cursor + 7) & !7;
            while a + 8 <= stop {
                let v = unsafe { core::ptr::read_volatile(a as *const usize) };
                if let Some(&t) = self.targets.iter().find(|&&t| t == v) {
                    self.hits.push((a, t));
                }
                a += 8;
            }
            let n = stop - self.cursor;
            self.scanned += n;
            left = left.saturating_sub(n.max(1));
            self.cursor = stop;
        }
        self.done
    }
}

/// LOD0 vertex count of a drawable (0 when unreadable).
pub fn drawable_lod0_verts(d: usize) -> u32 {
    let lod0 = ptr(d + nm::DRAWABLE_LODS).unwrap_or(0);
    lod_models(lod0).into_iter().flat_map(model_geoms).filter_map(read_geom).map(|g| g.verts).sum()
}

/// The shader-group pointer of a drawable.
pub fn shader_group_of(d: usize) -> usize {
    ptr(d + nm::DRAWABLE_SHADER_GROUP).unwrap_or(0)
}

/// The vehicle's fragment drawable (`fragInst -> fragType -> drawable`).
pub fn frag_drawable(veh: usize) -> Option<usize> {
    let inst = vehicle_frag_inst(veh)?;
    let ft = ptr(inst + FRAG_INST_TYPE)?;
    ptr(ft + FRAG_TYPE_DRAWABLE)
}

/// Whether `[addr, addr + len)` is committed, readable memory.
pub fn is_readable(addr: usize, len: usize) -> bool {
    readable(addr, len)
}

/// Whether `[addr, addr + len)` is committed, readable and writable memory.
pub fn is_writable(addr: usize, len: usize) -> bool {
    writable(addr, len)
}

/// Logs where each LOD0 geometry's buffers live: CPU pointer vs GPU VA for the vertex and
/// meshlet buffers, and the pre-skin pointer, plus the first bytes at each.
pub fn log_buffer_addresses(drw: usize) {
    let lod0 = ptr(drw + nm::DRAWABLE_LODS).unwrap_or(0);
    for (mi, m) in lod_models(lod0).into_iter().enumerate() {
        for (gi, g) in model_geoms(m).into_iter().enumerate() {
            let q = |a: usize| rd::<usize>(a).unwrap_or(0);
            let vb = q(g + nm::GEOM_VB);
            let md = q(g + nm::GEOM_MESHLET);
            let mb = if md != 0 { q(md + nm::MD_BUFFER) } else { 0 };
            let pre = q(g + nm::GEOM_PRESKIN);
            let head = |a: usize| -> [u32; 4] {
                if readable(a, 16) { rd::<[u32; 4]>(a).unwrap_or([0; 4]) } else { [0xDEAD; 4] }
            };
            let (vcpu, vva) = (q(vb + nm::VB_GPU_ADDR), q(vb + nm::VB_GPU_VA));
            let (mcpu, mva) = (q(mb + nm::SGA_BUF_CPU_PTR), q(mb + nm::SGA_BUF_GPU_ADDR));
            crate::dlog!(
                "native_vehicle: bufs m{mi} g{gi} geom={g:#x} vb={vb:#x} cpu={vcpu:#x} va={vva:#x} [{:x?} vs {:x?}] md_buf={mb:#x} cpu={mcpu:#x} va={mva:#x} [{:x?} vs {:x?}] preskin={pre:#x} geom+0x30..0x50={:x?}",
                head(vcpu), head(vva), head(mcpu), head(mva),
                rd::<[usize; 4]>(g + 0x30).unwrap_or([0; 4])
            );
            if pre != 0 && readable(pre, 0x40) {
                crate::dlog!("native_vehicle:   preskin {pre:#x}: {:x?}", rd::<[usize; 8]>(pre).unwrap_or([0; 8]));
            }
        }
    }
}

/// Finds other CPU addresses showing the same bytes as `[addr, addr + 256)` at the same offset
/// within a 64 KiB block: aliases (other views) of the same physical pages. Incremental.
pub struct AliasScan {
    addr: usize,
    key: [u8; 256],
    cursor: usize,
    pub found: Vec<usize>,
    pub done: bool,
    pub blocks: usize,
}

impl AliasScan {
    pub fn new(addr: usize) -> Option<Self> {
        if !readable(addr, 256) {
            return None;
        }
        let key = rd::<[u8; 256]>(addr)?;
        Some(Self { addr, key, cursor: 0x1_0000, found: Vec::new(), done: false, blocks: 0 })
    }

    /// Looks at up to `budget` 64 KiB blocks; returns whether the scan finished.
    pub fn step(&mut self, budget: usize) -> bool {
        const BLOCK: usize = 0x1_0000;
        let off = self.addr % BLOCK;
        let mut left = budget;
        while !self.done && left > 0 {
            if !in_user(self.cursor) {
                self.done = true;
                break;
            }
            let Some(r) = viper_rt::sys::query(self.cursor) else {
                self.done = true;
                break;
            };
            let end = r.base.saturating_add(r.size.max(0x1000));
            if !r.readable() {
                self.cursor = end;
                continue;
            }
            let mut b = (self.cursor & !(BLOCK - 1)) + off;
            if b < self.cursor {
                b += BLOCK;
            }
            while b + 256 <= end && left > 0 {
                left -= 1;
                self.blocks += 1;
                // SAFETY: inside a committed readable region.
                let here = unsafe { core::slice::from_raw_parts(b as *const u8, 256) };
                if here == &self.key[..] && b != self.addr {
                    self.found.push(b);
                }
                b += BLOCK;
            }
            self.cursor = if b + 256 > end { end } else { b - off };
        }
        self.done
    }
}

/// Re-stores one dword per 4 KiB page over `[addr, addr + len)` (same value), so a write guard
/// on that view fires and the runtime marks the pages written. Returns pages touched.
pub fn touch_pages(addr: usize, len: usize) -> usize {
    let mut n = 0;
    let mut p = addr & !0xFFF;
    while p < addr + len {
        if writable(p, 4) || readable(p, 4) {
            // SAFETY: committed memory; the same value is written back.
            unsafe {
                let v = core::ptr::read_volatile(p as *const u32);
                core::ptr::write_volatile(p as *mut u32, v);
            }
            n += 1;
        }
        p += 0x1000;
    }
    n
}

impl VehicleMeshSwap {
    /// The patched CPU ranges `(start, len)`: vertex and meshlet bytes of each host.
    pub fn patched_ranges(&self) -> Vec<(usize, usize)> {
        let mut v = Vec::new();
        for h in &self.hosts {
            v.push((h.vb_cpu, h.vb_orig.len()));
            v.push((h.md_cpu, h.md_orig.len()));
        }
        v
    }
}

/// The shader pointers of a shader group.
pub fn shader_group_shaders(sg: usize) -> Vec<usize> {
    let n = rd::<u16>(sg + nm::SG_COUNT).unwrap_or(0).min(64) as usize;
    let arr = ptr(sg + nm::SG_SHADERS).unwrap_or(0);
    (0..n).filter_map(|i| ptr(arr + i * 8)).collect()
}

/// Follows `fragType -> +o1 -> +o2 ...` (each step a pointer read); the last pointer must look
/// like a drawable.
pub fn resolve_ft_path(veh: usize, path: &[usize]) -> Option<usize> {
    let inst = vehicle_frag_inst(veh)?;
    let mut p = ptr(inst + FRAG_INST_TYPE)?;
    for &o in path {
        p = ptr(p + o)?;
    }
    looks_like_drawable(p).then_some(p)
}

/// The fragType's inline drawable array: `*(fragType + 0x18)` is element 0, elements are 0x110
/// bytes apart, `u16` count at `fragType + 0x30`. Also returns `u16 fragType + 0xD8`.
pub fn frag_drawable_array(veh: usize) -> (Vec<usize>, u16) {
    let Some(inst) = vehicle_frag_inst(veh) else { return (Vec::new(), 0xFFFF) };
    let Some(ft) = ptr(inst + FRAG_INST_TYPE) else { return (Vec::new(), 0xFFFF) };
    let Some(base) = ptr(ft + FRAG_TYPE_DRAWABLE) else { return (Vec::new(), 0xFFFF) };
    let n = rd::<u16>(ft + 0x30).unwrap_or(0).min(64) as usize;
    let alt = rd::<u16>(ft + 0xD8).unwrap_or(0xFFFF);
    ((0..n).map(|i| base + i * 0x110).collect(), alt)
}

/// Searches the vehicle draw handler (`entity + 0x28`), its item list (count `+0x854`, array
/// `+0x858`, 192-byte items) and the objects those items point at (two levels) for fragTypes
/// other than the instance's: anything whose `+0x18` is a drawable with LOD0 geometry.
pub fn handler_frag_types(veh: usize) -> Vec<(String, usize, usize, u32)> {
    let mut out = Vec::new();
    let Some(h) = ptr(veh + 0x28) else { return out };
    let inst_ft = vehicle_frag_inst(veh).and_then(|i| ptr(i + FRAG_INST_TYPE)).unwrap_or(0);
    let n = rd::<u32>(h + 0x854).unwrap_or(0).min(64) as usize;
    let arr = ptr(h + 0x858).unwrap_or(h + 0x860);
    crate::dlog!("native_vehicle: handler {h:#x} items={n} arr={arr:#x} inst fragType={inst_ft:#x}");
    let mut seen: Vec<usize> = Vec::new();
    let mut check = |tag: String, p: usize, out: &mut Vec<(String, usize, usize, u32)>| {
        if seen.contains(&p) || !readable(p, 0x40) {
            return;
        }
        seen.push(p);
        if let Some(d) = ptr(p + FRAG_TYPE_DRAWABLE) {
            if readable(d, 0x100) && looks_like_drawable(d) {
                let v = drawable_lod0_verts(d);
                out.push((tag, p, d, v));
            }
        }
    };
    let mut level1: Vec<(String, usize)> = Vec::new();
    for i in 0..n {
        let item = arr + i * 0xC0;
        if !readable(item, 0xC0) {
            continue;
        }
        for o in (0..0xC0).step_by(8) {
            if let Some(p) = ptr(item + o) {
                check(alloc::format!("item{i}+{o:#x}"), p, &mut out);
                level1.push((alloc::format!("item{i}+{o:#x}"), p));
            }
        }
    }
    for (tag, obj) in level1 {
        if !readable(obj, 0x300) {
            continue;
        }
        for o in (0..0x300).step_by(8) {
            if let Some(p) = ptr(obj + o) {
                check(alloc::format!("{tag}->+{o:#x}"), p, &mut out);
            }
        }
    }
    for (t, ft, d, v) in &out {
        let sg = ptr(d + nm::DRAWABLE_SHADER_GROUP).unwrap_or(0);
        crate::dlog!("native_vehicle: fragType-like {t} = {ft:#x} (inst? {}) drawable={d:#x} sg={sg:#x} verts={v}", *ft == inst_ft);
    }
    out
}

/// `*(fragType + 0x18)` when that is a readable drawable (a fragType seen in a draw call may
/// already be freed by the time this runs).
pub fn frag_type_drawable(ft: usize) -> Option<usize> {
    if !readable(ft + FRAG_TYPE_DRAWABLE, 8) {
        return None;
    }
    let d = ptr(ft + FRAG_TYPE_DRAWABLE)?;
    (readable(d, 0x100) && looks_like_drawable(d)).then_some(d)
}

/// For each LOD0 model of `drw`: its usable geometry with the most vertex-buffer capacity.
pub fn best_host_per_model(drw: usize) -> Vec<(usize, usize)> {
    let Some(lod0) = ptr(drw + nm::DRAWABLE_LODS) else { return Vec::new() };
    let mut out = Vec::new();
    for (mi, &m) in lod_models(lod0).iter().enumerate() {
        let best = model_geoms(m)
            .iter()
            .enumerate()
            .filter_map(|(gi, &g)| read_geom(g).map(|d| (gi, d)))
            .filter(|(_, d)| {
                d.attr_mask & 1 != 0 && d.strides[0] == 8 && d.md_cpu != 0 && d.meshlet_count() > 0 && d.data_ok(true)
            })
            .max_by_key(|(_, d)| d.vb_bytes)
            .map(|(gi, _)| gi);
        if let Some(gi) = best {
            out.push((mi, gi));
        }
    }
    out
}

/// Installs the mesh into the best geometry of every LOD0 model of `drw` (the renderer may draw
/// any subset of a high-detail drawable's models), then hides every other LOD0 geometry.
pub fn install_vehicle_mesh_every_model(
    drw: usize,
    asset: &GlbAsset,
    opts: &VehicleMeshOptions,
) -> (Vec<VehicleMeshSwap>, Vec<(usize, usize)>) {
    let hosts = best_host_per_model(drw);
    let mut swaps: Vec<VehicleMeshSwap> = Vec::new();
    let mut kept: Vec<(usize, usize)> = Vec::new();
    for &(mi, gi) in &hosts {
        // (LODs folded once: a second fold would record the folded pointers as originals.)
        let o = VehicleMeshOptions {
            host: Some((mi, gi)),
            hide_others: false,
            spill: false,
            collapse_lods: opts.collapse_lods && swaps.is_empty(),
            ..*opts
        };
        if let Some(sw) = install_vehicle_mesh(drw, asset, &o) {
            swaps.push(sw);
            kept.push((mi, gi));
        }
    }
    if swaps.is_empty() {
        return (swaps, kept);
    }
    // Hide the rest; their headers go back with the first swap.
    let lod0 = ptr(drw + nm::DRAWABLE_LODS).unwrap_or(0);
    for (mi, &m) in lod_models(lod0).iter().enumerate() {
        for (gi, &g) in model_geoms(m).iter().enumerate() {
            if kept.contains(&(mi, gi)) {
                continue;
            }
            let Some(md) = ptr(g + nm::GEOM_MESHLET) else { continue };
            let Some(hdr) = rd::<u64>(md + nm::MD_HEADER) else { continue };
            if hdr & 0x7FFF == 0 || !readable(md + nm::MD_HEADER, 8) {
                continue;
            }
            swaps[0].hidden.push((g, md, hdr));
            // SAFETY: readable; the runtime's fault handler takes the write on guarded pages.
            unsafe { wru::<u64>(md + nm::MD_HEADER, hdr & !0x7FFF) };
        }
    }
    crate::dlog!("native_vehicle: drawable {drw:#x}: mesh in {} model(s) {kept:?}", kept.len());
    (swaps, kept)
}

/// Whether geometry `gi` of LOD0 model `mi` uses a shader with a `DiffuseTex` slot.
pub fn geometry_shader_has_diffuse(drw: usize, mi: usize, gi: usize) -> bool {
    let Some(lod0) = ptr(drw + nm::DRAWABLE_LODS) else { return false };
    let Some(&m) = lod_models(lod0).get(mi) else { return false };
    model_shader_index(m, gi)
        .and_then(|s| shader_effect(drw, s))
        .is_some_and(|(sh, _)| crate::native_mesh::shader_var_slot(sh, nm::HASH_DIFFUSE_TEX, 0).is_some())
}

/// Shader indices of the drawable's group that have a `DiffuseTex` slot.
pub fn diffuse_shaders(drw: usize) -> Vec<u16> {
    let Some(sg) = ptr(drw + nm::DRAWABLE_SHADER_GROUP) else { return Vec::new() };
    let cnt = rd::<u16>(sg + nm::SG_COUNT).unwrap_or(0);
    (0..cnt)
        .filter(|&s| {
            shader_effect(drw, s).is_some_and(|(sh, _)| crate::native_mesh::shader_var_slot(sh, nm::HASH_DIFFUSE_TEX, 0).is_some())
        })
        .collect()
}

/// Logs each shader of a drawable's group: effect pointer, whether it has `DiffuseTex`, and any
/// short ASCII string reachable from the effect's first words (its name, when stored).
pub fn log_shader_effects(drw: usize) {
    let Some(sg) = ptr(drw + nm::DRAWABLE_SHADER_GROUP) else { return };
    let cnt = rd::<u16>(sg + nm::SG_COUNT).unwrap_or(0).min(64);
    for s in 0..cnt {
        let Some((sh, eff)) = shader_effect(drw, s) else { continue };
        let diffuse = crate::native_mesh::shader_var_slot(sh, nm::HASH_DIFFUSE_TEX, 0).is_some();
        let mut names = Vec::new();
        for o in (0..0x80).step_by(8) {
            let Some(p) = ptr(eff + o) else { continue };
            if !readable(p, 32) {
                continue;
            }
            let Some(b) = rd::<[u8; 32]>(p) else { continue };
            let n = b.iter().position(|&c| c == 0).unwrap_or(32);
            if n >= 4 && b[..n].iter().all(|&c| c.is_ascii_graphic()) {
                names.push(alloc::format!("+{o:#x}:{}", core::str::from_utf8(&b[..n]).unwrap_or("")));
            }
        }
        let words = rd::<[u32; 8]>(eff).unwrap_or([0; 8]);
        crate::dlog!("native_vehicle: shader[{s}] eff={eff:#x} diffuse={diffuse} words={words:x?} names={names:?}");
    }
}

/// Sampler variable hashes of shader `idx` of the drawable's group.
pub fn shader_sampler_hashes(drw: usize, idx: u16) -> Vec<u32> {
    let Some((_, eff)) = shader_effect(drw, idx) else { return Vec::new() };
    let Some(n) = rd::<u8>(eff + nm::EFFECT_LOCAL_COUNT) else { return Vec::new() };
    let Some(locals) = ptr(eff + nm::EFFECT_LOCALS) else { return Vec::new() };
    (0..n as usize)
        .filter_map(|li| {
            let lp = locals + li * 16;
            (rd::<u8>(lp + 12)? == 0).then(|| rd::<u32>(lp)).flatten()
        })
        .collect()
}

/// The drawables of a fragType's inline array (element 0 is the common drawable).
pub fn frag_type_drawables(ft: usize) -> Vec<usize> {
    if !readable(ft + 0x30, 8) {
        return Vec::new();
    }
    let Some(base) = ptr(ft + FRAG_TYPE_DRAWABLE) else { return Vec::new() };
    let n = rd::<u16>(ft + 0x30).unwrap_or(0).min(16) as usize;
    (0..n).map(|i| base + i * 0x110).filter(|&d| readable(d, 0x100) && looks_like_drawable(d)).collect()
}

/// Zeroes the meshlet count of every LOD0 geometry of `drw`; returns (MeshletData, header) to
/// put back with [`unhide_geometries`].
pub fn hide_geometries(drw: usize) -> Vec<(usize, u64)> {
    let mut out = Vec::new();
    let lod0 = ptr(drw + nm::DRAWABLE_LODS).unwrap_or(0);
    for m in lod_models(lod0) {
        for g in model_geoms(m) {
            let Some(md) = ptr(g + nm::GEOM_MESHLET) else { continue };
            let Some(h) = rd::<u64>(md + nm::MD_HEADER) else { continue };
            if h & 0x7FFF == 0 {
                continue;
            }
            out.push((md, h));
            // SAFETY: readable MeshletData header; the runtime takes the write on guarded pages.
            unsafe { wru::<u64>(md + nm::MD_HEADER, h & !0x7FFF) };
        }
    }
    out
}

/// Puts back headers saved by [`hide_geometries`] that still read as hidden.
pub fn unhide_geometries(saved: &[(usize, u64)]) {
    for &(md, h) in saved {
        if readable(md + nm::MD_HEADER, 8) && rd::<u64>(md + nm::MD_HEADER) == Some(h & !0x7FFF) {
            // SAFETY: as above, and it still holds what we wrote.
            unsafe { wru::<u64>(md + nm::MD_HEADER, h) };
        }
    }
}

/// The vehicle's fragType (`fragInst + 0x1A8`).
pub fn vehicle_frag_type(veh: usize) -> Option<usize> {
    ptr(vehicle_frag_inst(veh)? + FRAG_INST_TYPE)
}

/// Whether every header saved by [`hide_geometries`] still reads as hidden.
pub fn still_hidden(saved: &[(usize, u64)]) -> bool {
    saved.iter().all(|&(md, h)| readable(md + nm::MD_HEADER, 8) && rd::<u64>(md + nm::MD_HEADER) == Some(h & !0x7FFF))
}
