//! Native RAGE9 ped drawable, geometry, meshlet, shader texture, and skeleton inspection &
//! replacement primitives.
//!
//! Operates directly on GTA VI's native `CPedDrawHandler` -> `CPedRenderData` -> `rmcDrawable`
//! -> `grmModel` -> `grmGeometry` (`grcVertexBuffer`, `grcIndexBuffer`, `MeshletData`) and
//! `grmShaderGroup` structures so external `.glb` models are rendered by RAGE9 itself (with full
//! native skeleton animations, ragdoll, shadows, GI, reflections, and depth occlusion).

use alloc::string::String;
use alloc::vec::Vec;

use viper_rt::engine;
use viper_rt::layout::game::{self as g, native_mesh as nm};
use viper_rt::link::game_addr;

use crate::glb::{self, GlbAsset, NativeMeshPack};
use crate::textures::{RuntimeTexture, TextureDict};
use crate::{Game, Ped};

const MAX_PED_COMPONENTS: usize = 64;
const MAX_GROUP_SHADERS: usize = 128;
const STREAMING_REF_FLAG: u32 = 0x20;
const VAR_TYPE_TEXTURE: u8 = 0;

/// Checks whether `p` is a plausible 4-byte-aligned x86_64 user-mode pointer.
#[inline]
pub fn plausible(p: usize) -> bool {
    p >= 0x1_0000 && p < 0x0000_7FFF_FFFF_0000 && (p & 3) == 0
}

#[inline]
unsafe fn rd<T: Copy>(addr: usize) -> T {
    core::ptr::read_unaligned(addr as *const T)
}

#[inline]
unsafe fn wr<T: Copy>(addr: usize, val: T) {
    core::ptr::write_unaligned(addr as *mut T, val);
}

/// 32-bit Jenkins one-at-a-time (JOAAT) hash of `s`, ASCII-lowercased first.
pub const fn joaat_lower(s: &str) -> u32 {
    let bytes = s.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        h = h.wrapping_add(bytes[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

// --- Skeleton & DrawHandler Resolution -----------------------------------------------------------

/// Resolves a live ped's `crSkeleton*` via `CPed::GetSkeleton`.
pub fn ped_skeleton(ped: &Ped<'_>) -> usize {
    let Ok(ptr) = ped.entity().live() else {
        return 0;
    };
    if !plausible(ptr) {
        return 0;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize) -> usize =
            core::mem::transmute(game_addr(g::CPED_GET_SKELETON.rva));
        f(ptr)
    }
}

/// Converts a 32-bit lowercase JOAAT GTA VI bone ID into a live skeleton bone index.
pub fn skeleton_bone_index(skel: usize, bone_id: u32) -> Option<i32> {
    if !plausible(skel) {
        return None;
    }
    let mut out = -1i32;
    let ok = unsafe {
        let f: unsafe extern "C" fn(usize, u32, *mut i32) -> u8 =
            core::mem::transmute(game_addr(g::SKEL_CONVERT_BONE_ID_TO_IDX.rva));
        f(skel, bone_id, &mut out)
    };
    (ok != 0 && out >= 0).then_some(out)
}

/// Resolves a live ped's `CPedDrawHandler*` (`*(ped + ENTITY_DRAWABLE)`).
pub fn ped_draw_handler(ped: &Ped<'_>) -> usize {
    let Ok(ped_ptr) = ped.entity().live() else {
        return 0;
    };
    if !plausible(ped_ptr) {
        return 0;
    }
    let dh = rd_chk::<usize>(ped_ptr + g::ENTITY_DRAWABLE).unwrap_or(0);
    if plausible(dh) && crate::native_vehicle::is_readable(dh, 0x200) { dh } else { 0 }
}

/// Returns the distinct, plausible `CPedRenderData*` pointers attached to `dh`
/// (`DH_RENDER_DATA_RENDER` first, then `DH_RENDER_DATA_MAIN` if distinct).
pub fn render_data_ptrs(dh: usize) -> Vec<usize> {
    let mut out = Vec::new();
    if !plausible(dh) {
        return out;
    }
    let rd_render = rd_chk::<usize>(dh + nm::DH_RENDER_DATA_RENDER).unwrap_or(0);
    let rd_main = rd_chk::<usize>(dh + nm::DH_RENDER_DATA_MAIN).unwrap_or(0);
    let ok = |r: usize| plausible(r) && crate::native_vehicle::is_readable(r, 0x400);
    if ok(rd_render) {
        out.push(rd_render);
    }
    if ok(rd_main) && rd_main != rd_render {
        out.push(rd_main);
    }
    out
}

/// Resolves a native `grcTexture*` pointer from a loaded [`TextureDict`] by name hash
/// (or the first valid texture when `tex_hash` is `None`).
pub fn resolve_texture_ptr(dict: TextureDict, tex_hash: Option<u32>) -> Option<usize> {
    let d = engine::txd_dict(dict.slot());
    if !plausible(d) {
        return None;
    }
    let entries = unsafe { engine::txd_entries(d) };
    match tex_hash {
        Some(h) => entries.into_iter().find(|&(eh, t)| eh == h && plausible(t)).map(|(_, t)| t),
        None => entries.into_iter().find(|&(_, t)| plausible(t)).map(|(_, t)| t),
    }
}

/// Resolves the native `grcTexture*` pointer of a ready [`RuntimeTexture`].
pub fn resolve_runtime_texture_ptr(g: &Game<'_>, tex: RuntimeTexture) -> Option<usize> {
    let dict = tex.dict(g)?;
    resolve_texture_ptr(dict, None)
}

// --- Native Ped Outfit Component Hider / Restorer ------------------------------------------------

/// Computes the updated 64-bit component hidden mask (`[u32; 2]`) for `comp_count` components
/// (clamped to 64), setting bit `i` for every component except `keep_index`.
pub fn compute_hidden_mask(base: [u32; 2], comp_count: usize, keep_index: Option<usize>) -> [u32; 2] {
    let mut mask = base;
    let n = comp_count.min(MAX_PED_COMPONENTS);
    for i in 0..n {
        if keep_index != Some(i) {
            mask[i >> 5] |= 1u32 << (i & 31);
        }
    }
    mask
}

/// Saved visibility state for one `CPedRenderData` instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderDataBackup {
    // Both lists can be replaced while retaining the same render-data address.
    pub source_entries: usize,
    /// Address of the `CPedRenderData` structure.
    pub render_data: usize,
    /// Saved `RD_HIDDEN_MASK` (`[u32; 2]` at `+0x38C`).
    pub hidden_mask: [u32; 2],
    /// Saved `RD_LOW_LOD_COUNT` (`i32` at `+0x170`).
    pub low_lod_count: i32,
    /// Saved `(entry_addr, original_flags)` for each `CompDrawEntry` (`+0x4B`).
    pub entry_flags: Vec<(usize, u8)>,
}

/// Guard holding saved ped outfit component visibility state across both
/// `DH_RENDER_DATA_RENDER` and `DH_RENDER_DATA_MAIN`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PedComponentGuard {
    pub draw_handler: usize,
    pub keep_index: Option<usize>,
    pub backups: Vec<RenderDataBackup>,
}

impl PedComponentGuard {
    /// Restores all saved hidden masks, low-LOD counts, and component entry flags,
    /// checking pointer plausibility before writing.
    pub fn restore(&self) {
        for b in &self.backups {
            if !plausible(b.render_data) {
                continue;
            }
            unsafe {
                wr::<[u32; 2]>(b.render_data + nm::RD_HIDDEN_MASK, b.hidden_mask);
                wr::<i32>(b.render_data + nm::RD_LOW_LOD_COUNT, b.low_lod_count);
                for &(entry_addr, orig_flags) in &b.entry_flags {
                    if plausible(entry_addr) {
                        wr::<u8>(entry_addr + nm::COMP_FLAGS, orig_flags);
                    }
                }
            }
        }
    }
}

/// Hides all outfit components on `ped` (or all except `keep_index`) across both
/// `DH_RENDER_DATA_RENDER` and `DH_RENDER_DATA_MAIN`, returning a [`PedComponentGuard`]
/// that cleanly restores the original visibility state.
pub fn hide_ped_components(ped: &Ped<'_>, keep_index: Option<usize>) -> Option<PedComponentGuard> {
    let dh = ped_draw_handler(ped);
    let rds = render_data_ptrs(dh);
    if rds.is_empty() {
        return None;
    }

    let mut backups = Vec::with_capacity(rds.len());
    for rd_ptr in rds {
        unsafe {
            let hidden_mask = rd::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK);
            let low_lod_count = rd::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT);
            let comp_count = (rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) as usize).min(MAX_PED_COMPONENTS);
            let entries_ptr = rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES);

            let mut entry_flags = Vec::new();
            if comp_count > 0 && plausible(entries_ptr) {
                entry_flags.reserve(comp_count);
                for i in 0..comp_count {
                    let entry_addr = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
                    let orig = rd::<u8>(entry_addr + nm::COMP_FLAGS);
                    entry_flags.push((entry_addr, orig));
                    if keep_index != Some(i) {
                        wr::<u8>(entry_addr + nm::COMP_FLAGS, orig & !1u8);
                    }
                }
            }

            let new_mask = compute_hidden_mask(hidden_mask, comp_count, keep_index);
            wr::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK, new_mask);
            wr::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT, 0);

            backups.push(RenderDataBackup {
                source_entries:rd::<usize>(rd_ptr+0x30),
                render_data: rd_ptr,
                hidden_mask,
                low_lod_count,
                entry_flags,
            });
        }
    }

    Some(PedComponentGuard { draw_handler: dh, keep_index, backups })
}

impl PedComponentGuard {
    /// Writes the hidden state again where the game changed it (it re-selects LODs and
    /// visibility when the ped is far away or re-dressed). Returns how many values it rewrote.
    pub fn reassert(&self, keep: &[usize]) -> usize {
        let mut n = 0;
        for b in &self.backups {
            if !crate::native_vehicle::is_readable(b.render_data + nm::RD_HIDDEN_MASK, 8) {
                continue;
            }
            unsafe {
                let mut mask = rd::<[u32; 2]>(b.render_data + nm::RD_HIDDEN_MASK);
                let before = mask;
                for (i, &(entry_addr, _)) in b.entry_flags.iter().enumerate() {
                    if keep.contains(&i) || !plausible(entry_addr) {
                        continue;
                    }
                    let f = rd::<u8>(entry_addr + nm::COMP_FLAGS);
                    if f & 1 != 0 {
                        wr::<u8>(entry_addr + nm::COMP_FLAGS, f & !1u8);
                        n += 1;
                    }
                    mask[i >> 5] |= 1u32 << (i & 31);
                }
                if mask != before {
                    wr::<[u32; 2]>(b.render_data + nm::RD_HIDDEN_MASK, mask);
                    n += 1;
                }
                if rd::<i32>(b.render_data + nm::RD_LOW_LOD_COUNT) != 0 {
                    wr::<i32>(b.render_data + nm::RD_LOW_LOD_COUNT, 0);
                    n += 1;
                }
            }
        }
        n
    }
}

/// [`hide_ped_components`] keeping every component in `keep` visible.
pub fn hide_ped_components_keep(ped: &Ped<'_>, keep: &[usize]) -> Option<PedComponentGuard> {
    let dh = ped_draw_handler(ped);
    let rds = render_data_ptrs(dh);
    if rds.is_empty() {
        return None;
    }
    let mut backups = Vec::with_capacity(rds.len());
    for rd_ptr in rds {
        unsafe {
            let hidden_mask = rd::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK);
            let low_lod_count = rd::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT);
            let comp_count = (rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) as usize).min(MAX_PED_COMPONENTS);
            let entries_ptr = rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES);
            let mut entry_flags = Vec::new();
            let mut mask = hidden_mask;
            if comp_count > 0
                && plausible(entries_ptr)
                && crate::native_vehicle::is_readable(entries_ptr, comp_count * nm::COMP_ENTRY_STRIDE)
            {
                for i in 0..comp_count {
                    let entry_addr = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
                    let orig = rd::<u8>(entry_addr + nm::COMP_FLAGS);
                    entry_flags.push((entry_addr, orig));
                    if !keep.contains(&i) {
                        wr::<u8>(entry_addr + nm::COMP_FLAGS, orig & !1u8);
                        mask[i >> 5] |= 1u32 << (i & 31);
                    }
                }
            }
            wr::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK, mask);
            wr::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT, 0);
            backups.push(RenderDataBackup { source_entries:rd::<usize>(rd_ptr+0x30),render_data: rd_ptr, hidden_mask, low_lod_count, entry_flags });
        }
    }
    Some(PedComponentGuard { draw_handler: dh, keep_index: keep.first().copied(), backups })
}

/// Restores ped outfit component visibility previously hidden by [`hide_ped_components`].
pub fn restore_ped_components(guard: &PedComponentGuard) {
    guard.restore();
}

// --- Native RAGE9 Shader Texture Binder / Restorer -----------------------------------------------

/// Calls `grcEffect::LookupVar(eff, hash, var_type)` -> 1-based local index (`None` if not found).
pub fn effect_lookup_var(eff: usize, hash: u32, var_type: u8) -> Option<u8> {
    if !plausible(eff) {
        return None;
    }
    let idx = unsafe {
        let f: unsafe extern "C" fn(usize, u32, u8) -> u8 =
            core::mem::transmute(game_addr(g::GRC_EFFECT_LOOKUP_VAR.rva));
        f(eff, hash, var_type)
    };
    (idx != 0).then_some(idx)
}

/// Resolves the `grcInstanceData` slot index for sampler variable `var_hash` on `shader`.
pub fn shader_var_slot(shader: usize, var_hash: u32, var_type: u8) -> Option<u16> {
    if !plausible(shader) {
        return None;
    }
    let tpl = unsafe { rd::<usize>(shader + nm::SHADER_TEMPLATE) };
    if !plausible(tpl) {
        return None;
    }
    let eff = unsafe { rd::<usize>(tpl) };
    let idx = effect_lookup_var(eff, var_hash, var_type)?;
    let li = (idx - 1) as usize;
    let lcnt = unsafe { rd::<u8>(eff + nm::EFFECT_LOCAL_COUNT) } as usize;
    let locals = unsafe { rd::<usize>(eff + nm::EFFECT_LOCALS) };
    if li < lcnt && plausible(locals) {
        Some(unsafe { rd::<u16>(locals + li * 16 + 8) })
    } else {
        None
    }
}

/// Calls `grcInstanceData::GetTextureView(data, slot)` -> `grcTextureView*`.
pub fn instance_get_texture_view(data: usize, slot: u16) -> usize {
    if !plausible(data) {
        return 0;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize, u16) -> usize =
            core::mem::transmute(game_addr(g::GRC_INSTANCE_GET_TEXTURE_VIEW.rva));
        f(data, slot)
    }
}

/// Calls `grmShader::SetTextureBySlot(shader, slot, var_type, view, streaming_ref)`.
pub fn shader_set_texture_by_slot(
    shader: usize,
    slot: u16,
    var_type: u8,
    view: usize,
    streaming_ref: usize,
) {
    if !plausible(shader) {
        return;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize, u16, u8, usize, usize) =
            core::mem::transmute(game_addr(g::GRM_SHADER_SET_TEXTURE_BY_SLOT.rva));
        f(shader, slot, var_type, view, streaming_ref);
    }
}

/// Calls `grmShaderGroup::SetTextureByHash(sg, var_hash, tex)` to bind a `grcTexture*`
/// onto every shader in `sg` that declares sampler variable `var_hash`.
pub fn set_shader_texture_by_hash(sg: usize, var_hash: u32, tex: usize) -> bool {
    if !plausible(sg) || !plausible(tex) {
        return false;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize, u32, usize) =
            core::mem::transmute(game_addr(g::GRM_SHADER_GROUP_SET_TEXTURE_BY_HASH.rva));
        f(sg, var_hash, tex);
    }
    true
}

/// Increments a RAGE9 streaming texture reference count (`flag = 0x20`).
pub fn streaming_tex_ref_addref(ref_ptr: usize) {
    if !plausible(ref_ptr) {
        return;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize, u32) =
            core::mem::transmute(game_addr(g::STREAMING_TEX_REF_ADDREF.rva));
        f(ref_ptr, STREAMING_REF_FLAG);
    }
}

/// Releases a RAGE9 streaming texture reference count (`flag = 0x20`).
pub fn streaming_tex_ref_release(ref_ptr: usize) {
    if !plausible(ref_ptr) {
        return;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize, u32) =
            core::mem::transmute(game_addr(g::STREAMING_TEX_REF_RELEASE.rva));
        f(ref_ptr, STREAMING_REF_FLAG);
    }
}

/// Set of optional native `grcTexture*` pointers to bind onto a shader group or drawable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureBindings {
    /// Diffuse / albedo `grcTexture*` (`HASH_DIFFUSE_TEX`).
    pub diffuse: Option<usize>,
    /// Normal / bump `grcTexture*` (`HASH_BUMP_TEX`).
    pub bump: Option<usize>,
    /// Specular / roughness `grcTexture*` (`HASH_SPEC_TEX`).
    pub spec: Option<usize>,
}

impl TextureBindings {
    fn iter_pairs(&self) -> [(u32, Option<usize>); 3] {
        [
            (nm::HASH_DIFFUSE_TEX, self.diffuse),
            (nm::HASH_BUMP_TEX, self.bump),
            (nm::HASH_SPEC_TEX, self.spec),
        ]
    }
}

/// Saved native texture view state for a single shader sampler slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedShaderSlot {
    pub shader: usize,
    pub slot: u16,
    pub var_type: u8,
    pub var_hash: u32,
    pub prev_view: usize,
    /// Optional streaming ref held across the swap (released on restore when non-zero).
    pub streaming_ref: usize,
}

/// Backup of native shader texture views across one or more `grmShaderGroup*`s.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShaderTextureBackup {
    pub slots: Vec<SavedShaderSlot>,
}

impl ShaderTextureBackup {
    /// Restores all backed-up shader slots to their exact original native `grcTextureView*`
    /// without leaking streaming refs.
    pub fn restore(&self) {
        for s in &self.slots {
            if !plausible(s.shader) || !crate::native_vehicle::is_readable(s.shader, 0x40) {
                continue;
            }
            // Only where the shader is still alive and the slot still holds what we bound (a
            // streamed-out model's shader memory may be freed or reused).
            let data = unsafe { rd::<usize>(s.shader + nm::SHADER_DATA) };
            if !plausible(data) || !crate::native_vehicle::is_readable(data, 0x20) {
                continue;
            }
            let table = unsafe { rd::<usize>(data + 0x10) };
            if !plausible(table) || !crate::native_vehicle::is_readable(table + s.slot as usize * 8, 8) {
                continue;
            }
            if !OUR_VIEWS.contains(instance_get_texture_view(data, s.slot)) {
                continue;
            }
            shader_set_texture_by_slot(s.shader, s.slot, s.var_type, s.prev_view, s.streaming_ref);
            if plausible(s.streaming_ref) {
                streaming_tex_ref_release(s.streaming_ref);
            }
        }
    }
}

/// Binds `bindings` onto all shaders in `sg` (`grmShaderGroup*`), appending previous
/// native texture view pointers to `backup`. Returns the number of shader slots backed up.
pub fn bind_shader_group_textures(
    sg: usize,
    bindings: TextureBindings,
    backup: &mut ShaderTextureBackup,
) -> usize {
    if !plausible(sg) {
        return 0;
    }
    let sh_arr = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
    let sh_cnt = (unsafe { rd::<u16>(sg + nm::SG_COUNT) } as usize).min(MAX_GROUP_SHADERS);

    let mut active = [(0u32, 0usize); 3];
    let mut active_len = 0usize;
    for (hash, maybe_tex) in bindings.iter_pairs() {
        if let Some(tex) = maybe_tex {
            if plausible(tex) {
                active[active_len] = (hash, tex);
                active_len += 1;
            }
        }
    }
    if active_len == 0 {
        return 0;
    }

    let mut backed_up = 0usize;
    if plausible(sh_arr) && sh_cnt > 0 {
        for si in 0..sh_cnt {
            let shader = unsafe { rd::<usize>(sh_arr + si * 8) };
            if !plausible(shader) {
                continue;
            }
            let data = unsafe { rd::<usize>(shader + nm::SHADER_DATA) };
            if !plausible(data) {
                continue;
            }
            for &(var_hash, _) in &active[..active_len] {
                let Some(slot) = shader_var_slot(shader, var_hash, VAR_TYPE_TEXTURE) else {
                    continue;
                };
                if backup.slots.iter().any(|s| s.shader == shader && s.slot == slot) {
                    continue;
                }
                let prev_view = instance_get_texture_view(data, slot);
                // Already one of ours (another swap shares this shader): that swap's backup holds
                // the original; backing up ours would put it back on restore after it's freed.
                if OUR_VIEWS.contains(prev_view) {
                    continue;
                }
                backup.slots.push(SavedShaderSlot {
                    shader,
                    slot,
                    var_type: VAR_TYPE_TEXTURE,
                    var_hash,
                    prev_view,
                    streaming_ref: 0,
                });
                backed_up += 1;
            }
        }
    }

    for &(var_hash, tex) in &active[..active_len] {
        set_shader_texture_by_hash(sg, var_hash, tex);
    }
    // Remember the views we just put in, so later backups of shared shaders skip them.
    if plausible(sh_arr) {
        for si in 0..sh_cnt {
            let shader = unsafe { rd::<usize>(sh_arr + si * 8) };
            if !plausible(shader) {
                continue;
            }
            let data = unsafe { rd::<usize>(shader + nm::SHADER_DATA) };
            if !plausible(data) {
                continue;
            }
            for &(var_hash, _) in &active[..active_len] {
                if let Some(slot) = shader_var_slot(shader, var_hash, VAR_TYPE_TEXTURE) {
                    OUR_VIEWS.add(instance_get_texture_view(data, slot));
                }
            }
        }
    }

    backed_up
}

/// Binds diffuse/bump/spec `grcTexture*` pointers onto an `rmcDrawable*`'s `grmShaderGroup*`,
/// saving the previous native texture views in the returned [`ShaderTextureBackup`].
pub fn bind_drawable_textures(drw: usize, bindings: TextureBindings) -> ShaderTextureBackup {
    let mut backup = ShaderTextureBackup::default();
    if !plausible(drw) {
        return backup;
    }
    let sg = unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) };
    bind_shader_group_textures(sg, bindings, &mut backup);
    backup
}

/// Binds diffuse/bump/spec `grcTexture*` pointers across all active shader groups on `ped`
/// (direct drawable and all `CPedRenderData` component entries), saving previous views.
pub fn bind_ped_textures(ped: &Ped<'_>, bindings: TextureBindings) -> ShaderTextureBackup {
    let mut backup = ShaderTextureBackup::default();
    let dh = ped_draw_handler(ped);
    if !plausible(dh) {
        return backup;
    }

    let mut seen_sg: Vec<usize> = Vec::new();
    let mut bind_once = |sg: usize| {
        if plausible(sg) && !seen_sg.contains(&sg) {
            seen_sg.push(sg);
            bind_shader_group_textures(sg, bindings, &mut backup);
        }
    };

    let direct_drw = unsafe { rd::<usize>(dh + nm::DH_DRAWABLE) };
    if plausible(direct_drw) {
        bind_once(unsafe { rd::<usize>(direct_drw + nm::DRAWABLE_SHADER_GROUP) });
    }

    for rd_ptr in render_data_ptrs(dh) {
        let comp_count =
            (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
        let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
        if comp_count == 0 || !plausible(entries_ptr) {
            continue;
        }
        for i in 0..comp_count {
            let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
            for sg_off in [nm::COMP_SG_HD, nm::COMP_SG_MID, nm::COMP_SG_LOW] {
                bind_once(unsafe { rd::<usize>(entry + sg_off) });
            }
            for drw_off in [nm::COMP_DRW_HD, nm::COMP_DRW_MID, nm::COMP_DRW_LOW] {
                let drw = unsafe { rd::<usize>(entry + drw_off) };
                if plausible(drw) {
                    bind_once(unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) });
                }
            }
        }
    }

    backup
}

/// Restores shader textures previously replaced by [`bind_drawable_textures`] or
/// [`bind_ped_textures`].
pub fn restore_drawable_textures(backup: &ShaderTextureBackup) {
    backup.restore();
}

// --- Native Geometry & Meshlet Inspector + Swap Scaffold -----------------------------------------

/// Snapshot of a native RAGE9 `grmGeometry` and its vertex, index, vertex-declaration,
/// and meshlet buffers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GeometryDesc {
    /// Address of the `grmGeometry` instance.
    pub geom: usize,
    /// `grcVertexBuffer*` (`*(geom + GEOM_VB)`).
    pub vb: usize,
    pub vert_count: u32,
    pub vert_stride: u16,
    pub vb_gpu_addr: usize,
    /// `grcIndexBuffer*` (`*(geom + GEOM_IB)`).
    pub ib: usize,
    pub index_count: u32,
    pub index_stride: u16,
    pub ib_gpu_addr: usize,
    /// `grcVertexDeclaration*` (`*(geom + GEOM_VDECL)`).
    pub vdecl: usize,
    pub attr_mask: u64,
    /// Pre-skinning buffer pointer (`*(geom + GEOM_PRESKIN)`).
    pub preskin: usize,
    /// `MeshletData*` (`*(geom + GEOM_MESHLET)`).
    pub meshlet_data: usize,
    /// `sgaBuffer*` (`*(meshlet_data + MD_BUFFER)`).
    pub meshlet_buf: usize,
    /// Raw 64-bit meshlet header (`*(meshlet_data + MD_HEADER)`).
    pub meshlet_header: u64,
    /// Meshlet count (`(meshlet_header & 0x7FFF) as u32`).
    pub meshlet_count: u32,
    /// GPU virtual address of the meshlet buffer (`*(meshlet_buf + SGA_BUF_GPU_ADDR)`).
    pub meshlet_gpu_addr: usize,
}

impl GeometryDesc {
    /// Whether this geometry has a valid meshlet buffer with at least one meshlet.
    pub const fn has_meshlets(&self) -> bool {
        self.meshlet_data != 0 && self.meshlet_count > 0 && self.meshlet_gpu_addr != 0
    }

    /// Whether this geometry has a valid vertex buffer.
    pub const fn has_vertex_buffer(&self) -> bool {
        self.vb != 0 && self.vert_count > 0 && self.vert_stride > 0 && self.vb_gpu_addr != 0
    }

    /// Whether this geometry has a valid index buffer.
    pub const fn has_index_buffer(&self) -> bool {
        self.ib != 0 && self.index_count > 0 && self.ib_gpu_addr != 0
    }

    /// Whether this geometry has a pre-skinning buffer attached (skinned mesh).
    pub const fn is_skinned(&self) -> bool {
        self.preskin != 0
    }

    /// Whether vertex attribute `bit` is present in `attr_mask`.
    pub const fn has_attr(&self, bit: u32) -> bool {
        bit < 64 && (self.attr_mask & (1u64 << bit)) != 0
    }

    /// Number of active vertex attributes in `attr_mask`.
    pub const fn attr_count(&self) -> u32 {
        self.attr_mask.count_ones()
    }

    /// Extracts the 15-bit meshlet count from a raw `MD_HEADER` word.
    pub const fn meshlet_count_from_header(header: u64) -> u32 {
        (header & 0x7FFF) as u32
    }

    /// Returns `header` with its low 15-bit meshlet count replaced by `count`, preserving
    /// all upper header flags.
    pub const fn meshlet_header_with_count(header: u64, count: u32) -> u64 {
        (header & !0x7FFF_u64) | ((count as u64) & 0x7FFF)
    }
}

/// Summary of a `grmModel`'s flags, mask, and geometry count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelDesc {
    pub model: usize,
    pub geom_count: u16,
    pub matrix_count: u16,
    pub mask: u8,
    pub flags: u8,
}

/// Summary of an `rmcDrawable`'s bucket masks and LOD0 models.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrawableDesc {
    pub drawable: usize,
    pub shader_group: usize,
    pub shader_count: u16,
    pub bucket_masks: [u32; 4],
    pub models: Vec<ModelDesc>,
}

/// Inspects a native `grmGeometry*`, returning its vertex, index, vertex-declaration,
/// and meshlet buffer descriptors.
pub fn inspect_geometry(geom: usize) -> Option<GeometryDesc> {
    if !plausible(geom) {
        return None;
    }
    unsafe {
        let vb = rd::<usize>(geom + nm::GEOM_VB);
        let ib = rd::<usize>(geom + nm::GEOM_IB);
        let vdecl = rd::<usize>(geom + nm::GEOM_VDECL);
        let preskin = rd::<usize>(geom + nm::GEOM_PRESKIN);
        let meshlet_data = rd::<usize>(geom + nm::GEOM_MESHLET);

        let (vert_count, vert_stride, vb_gpu_addr) = if plausible(vb) {
            (
                rd::<u32>(vb + nm::VB_VERT_COUNT),
                rd::<u16>(vb + nm::VB_STRIDE) & 0xFFF,
                rd::<usize>(vb + nm::VB_GPU_ADDR),
            )
        } else {
            (0, 0, 0)
        };

        let (index_count, index_stride, ib_gpu_addr) = if plausible(ib) {
            (
                rd::<u32>(ib + nm::IB_INDEX_COUNT),
                rd::<u16>(ib + nm::IB_STRIDE) & 0xFFF,
                rd::<usize>(ib + nm::IB_GPU_ADDR),
            )
        } else {
            (0, 0, 0)
        };

        let attr_mask = if plausible(vdecl) { rd::<u64>(vdecl + nm::VDECL_ATTR_MASK) } else { 0 };

        let (meshlet_buf, meshlet_header, meshlet_count, meshlet_gpu_addr) =
            if plausible(meshlet_data) {
                let b = rd::<usize>(meshlet_data + nm::MD_BUFFER);
                let h = rd::<u64>(meshlet_data + nm::MD_HEADER);
                let g = if plausible(b) { rd::<usize>(b + nm::SGA_BUF_GPU_ADDR) } else { 0 };
                (b, h, GeometryDesc::meshlet_count_from_header(h), g)
            } else {
                (0, 0, 0, 0)
            };

        Some(GeometryDesc {
            geom,
            vb,
            vert_count,
            vert_stride,
            vb_gpu_addr,
            ib,
            index_count,
            index_stride,
            ib_gpu_addr,
            vdecl,
            attr_mask,
            preskin,
            meshlet_data,
            meshlet_buf,
            meshlet_header,
            meshlet_count,
            meshlet_gpu_addr,
        })
    }
}

/// Inspects a native `grmModel*`'s `MODEL_FLAGS`, `MODEL_MASK`, and counts.
pub fn inspect_model(model: usize) -> Option<ModelDesc> {
    if !plausible(model) {
        return None;
    }
    unsafe {
        Some(ModelDesc {
            model,
            geom_count: rd::<u16>(model + nm::MODEL_GEOM_COUNT),
            matrix_count: rd::<u16>(model + nm::MODEL_MATRIX_COUNT),
            mask: rd::<u8>(model + nm::MODEL_MASK),
            flags: rd::<u8>(model + nm::MODEL_FLAGS),
        })
    }
}

/// Inspects an `rmcDrawable*`'s `DRAWABLE_BUCKET_MASKS`, shader group, and LOD0 models.
pub fn inspect_drawable(drw: usize) -> Option<DrawableDesc> {
    if !plausible(drw) {
        return None;
    }
    unsafe {
        let shader_group = rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP);
        let shader_count =
            if plausible(shader_group) { rd::<u16>(shader_group + nm::SG_COUNT) } else { 0 };
        let bucket_masks = rd::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS);
        let mut models = Vec::new();
        let lod0 = rd::<usize>(drw + nm::DRAWABLE_LODS);
        if plausible(lod0) {
            let model_arr = rd::<usize>(lod0 + nm::LOD_MODELS);
            let mcnt = (rd::<u16>(lod0 + nm::LOD_COUNT) as usize).min(64);
            if plausible(model_arr) && mcnt > 0 {
                models.reserve(mcnt);
                for mi in 0..mcnt {
                    let m = rd::<usize>(model_arr + mi * 8);
                    if let Some(desc) = inspect_model(m) {
                        models.push(desc);
                    }
                }
            }
        }
        Some(DrawableDesc { drawable: drw, shader_group, shader_count, bucket_masks, models })
    }
}

/// Fields to patch onto a native `grmGeometry`. Any `None` field is left untouched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GeometrySwapPatch {
    pub vb_gpu_addr: Option<usize>,
    pub vert_count: Option<u32>,
    pub ib_gpu_addr: Option<usize>,
    pub index_count: Option<u32>,
    pub meshlet_gpu_addr: Option<usize>,
    /// New meshlet count (written into the low 15 bits of `MD_HEADER`, preserving upper bits).
    pub meshlet_count: Option<u32>,
    /// Full replacement for `MD_HEADER` (takes precedence over `meshlet_count`).
    pub meshlet_header: Option<u64>,
}

/// Saved original `grcVertexBuffer`, `grcIndexBuffer`, and `MeshletData` GPU addresses and
/// counts for a patched `grmGeometry`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeometrySwapBackup {
    pub geom: usize,
    pub vb: usize,
    pub orig_vert_count: u32,
    pub orig_vb_gpu_addr: usize,
    pub ib: usize,
    pub orig_index_count: u32,
    pub orig_ib_gpu_addr: usize,
    pub meshlet_data: usize,
    pub meshlet_buf: usize,
    pub orig_meshlet_header: u64,
    pub orig_meshlet_gpu_addr: usize,
}

impl GeometrySwapBackup {
    /// Restores the original vertex, index, and meshlet buffer addresses and counts,
    /// checking pointer plausibility before writing.
    pub fn restore(&self) {
        unsafe {
            if plausible(self.vb) {
                wr::<usize>(self.vb + nm::VB_GPU_ADDR, self.orig_vb_gpu_addr);
                wr::<u32>(self.vb + nm::VB_VERT_COUNT, self.orig_vert_count);
            }
            if plausible(self.ib) {
                wr::<usize>(self.ib + nm::IB_GPU_ADDR, self.orig_ib_gpu_addr);
                wr::<u32>(self.ib + nm::IB_INDEX_COUNT, self.orig_index_count);
            }
            if plausible(self.meshlet_data) {
                wr::<u64>(self.meshlet_data + nm::MD_HEADER, self.orig_meshlet_header);
                if plausible(self.meshlet_buf) {
                    wr::<usize>(self.meshlet_buf + nm::SGA_BUF_GPU_ADDR, self.orig_meshlet_gpu_addr);
                }
            }
        }
    }
}

/// Saves the original buffer descriptors of `geom` and patches in any provided vertex, index,
/// and meshlet GPU addresses and counts from `patch`.
pub fn swap_geometry_buffers(
    geom: usize,
    patch: &GeometrySwapPatch,
) -> Option<GeometrySwapBackup> {
    let desc = inspect_geometry(geom)?;
    let backup = GeometrySwapBackup {
        geom: desc.geom,
        vb: desc.vb,
        orig_vert_count: desc.vert_count,
        orig_vb_gpu_addr: desc.vb_gpu_addr,
        ib: desc.ib,
        orig_index_count: desc.index_count,
        orig_ib_gpu_addr: desc.ib_gpu_addr,
        meshlet_data: desc.meshlet_data,
        meshlet_buf: desc.meshlet_buf,
        orig_meshlet_header: desc.meshlet_header,
        orig_meshlet_gpu_addr: desc.meshlet_gpu_addr,
    };

    unsafe {
        if plausible(desc.vb) {
            if let Some(addr) = patch.vb_gpu_addr {
                if plausible(addr) {
                    wr::<usize>(desc.vb + nm::VB_GPU_ADDR, addr);
                }
            }
            if let Some(cnt) = patch.vert_count {
                wr::<u32>(desc.vb + nm::VB_VERT_COUNT, cnt);
            }
        }
        if plausible(desc.ib) {
            if let Some(addr) = patch.ib_gpu_addr {
                if plausible(addr) {
                    wr::<usize>(desc.ib + nm::IB_GPU_ADDR, addr);
                }
            }
            if let Some(cnt) = patch.index_count {
                wr::<u32>(desc.ib + nm::IB_INDEX_COUNT, cnt);
            }
        }
        if plausible(desc.meshlet_data) {
            if let Some(hdr) = patch.meshlet_header {
                wr::<u64>(desc.meshlet_data + nm::MD_HEADER, hdr);
            } else if let Some(cnt) = patch.meshlet_count {
                let new_hdr = GeometryDesc::meshlet_header_with_count(desc.meshlet_header, cnt);
                wr::<u64>(desc.meshlet_data + nm::MD_HEADER, new_hdr);
            }
            if let Some(addr) = patch.meshlet_gpu_addr {
                if plausible(desc.meshlet_buf) && plausible(addr) {
                    wr::<usize>(desc.meshlet_buf + nm::SGA_BUF_GPU_ADDR, addr);
                }
            }
        }
    }

    Some(backup)
}

/// Restores geometry buffers previously patched by [`swap_geometry_buffers`].
pub fn restore_geometry_buffers(backup: &GeometrySwapBackup) {
    backup.restore();
}

// --- Native RAGE9 .glb SoA Vertex Buffer, Meshlet Buffer & GPU sgaBuffer Swapper -----------------

/// Converts an `f32` into an IEEE-754 binary16 (`f16`) bit pattern (pure `no_std`).
pub fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;

    if exp == 0xFF {
        // Inf or NaN
        return sign | 0x7C00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        // Clamp overflow to max finite f16 (65504.0) instead of Inf so shaders stay clean.
        return sign | 0x7BFF;
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - new_exp);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    let rounded = mant + 0x1000;
    if rounded >= 0x0080_0000 {
        let ne = new_exp + 1;
        if ne >= 31 {
            return sign | 0x7BFF;
        }
        return sign | ((ne as u16) << 10);
    }
    sign | ((new_exp as u16) << 10) | ((rounded >> 13) as u16)
}

#[inline]
fn clamp01(v: f32) -> f32 {
    if v < 0.0 {
        0.0
    } else if v > 1.0 {
        1.0
    } else {
        v
    }
}

/// Packs a unit normal `n` into `R10G10B10A2_UNORM` (`(n * 0.5 + 0.5) * 1023`).
pub fn pack_norm_10_10_10_2(n: [f32; 3]) -> u32 {
    let x = (clamp01(n[0] * 0.5 + 0.5) * 1023.0 + 0.5) as u32 & 0x3FF;
    let y = (clamp01(n[1] * 0.5 + 0.5) * 1023.0 + 0.5) as u32 & 0x3FF;
    let z = (clamp01(n[2] * 0.5 + 0.5) * 1023.0 + 0.5) as u32 & 0x3FF;
    x | (y << 10) | (z << 20) | (3u32 << 30)
}

/// Quantizes 4 non-negative skin weights into `[u8; 4]` summing to exactly `255`.
fn quantize_weights_u8(w: [f32; 4]) -> [u8; 4] {
    let sum = w[0] + w[1] + w[2] + w[3];
    if sum <= 1e-6 {
        return [255, 0, 0, 0];
    }
    let inv = 255.0 / sum;
    let mut out = [0u8; 4];
    let mut scaled = [0.0f32; 4];
    let mut total = 0u16;
    for i in 0..4 {
        let v = (w[i] * inv).clamp(0.0, 255.0);
        scaled[i] = v;
        out[i] = v as u8;
        total += out[i] as u16;
    }
    while total < 255 {
        let mut best_i = 0usize;
        let mut best_frac = -1.0f32;
        for i in 0..4 {
            if out[i] < 255 {
                let frac = scaled[i] - out[i] as f32;
                if frac > best_frac {
                    best_frac = frac;
                    best_i = i;
                }
            }
        }
        out[best_i] += 1;
        scaled[best_i] = out[best_i] as f32;
        total += 1;
    }
    while total > 255 {
        let mut best_i = 0usize;
        for i in 1..4 {
            if out[i] > out[best_i] {
                best_i = i;
            }
        }
        out[best_i] -= 1;
        total -= 1;
    }
    out
}

/// Template metadata extracted from a live `grcVertexDeclaration` + `grcVertexBuffer` so SoA
/// buffer building can be tested purely in unit tests without live game pointers.
#[derive(Clone, Debug)]
pub struct SoaTemplate {
    pub attr_mask: u64,
    pub formats: [u8; 52],
    pub old_offsets: [u32; 52],
    pub strides: [u8; 52],
    pub header_u32: [u32; 32],
    /// Vertex count of the live buffer the template was read from (room per channel stream).
    pub orig_vert_count: u32,
}

impl SoaTemplate {
    /// Re-lays `built` (from [`build_native_vb`]) into the template's own layout, starting from the
    /// live buffer bytes `orig`: every channel goes back to its original offset and the GPU channel
    /// table (header words 0..23) stays exactly as the game wrote it; only the position
    /// quantization words 24..31 change. `None` when `built` has more vertices than the original
    /// streams have room for.
    pub fn relayout(&self, built: &BuiltSoaVb, orig: &[u8]) -> Option<BuiltSoaVb> {
        let n = built.vert_count as usize;
        if n > self.orig_vert_count as usize {
            return None;
        }
        let mut out = orig.to_vec();
        let mut channel_offsets = [0u32; 52];
        for ch in 0..52usize {
            if (self.attr_mask & (1u64 << ch)) == 0 || self.strides[ch] == 0 || built.channel_offsets[ch] == 0 {
                continue;
            }
            let len = self.strides[ch] as usize * n;
            let (src, dst) = (built.channel_offsets[ch] as usize, self.old_offsets[ch] as usize);
            if src + len > built.bytes.len() || dst < 128 || dst + len > out.len() {
                return None;
            }
            out[dst..dst + len].copy_from_slice(&built.bytes[src..src + len]);
            channel_offsets[ch] = self.old_offsets[ch];
        }
        // Quantization origin/scale (24..26, 28..30), selector (27); 23 and 31 as the game had them.
        out[24 * 4..31 * 4].copy_from_slice(&built.bytes[24 * 4..31 * 4]);
        Some(BuiltSoaVb { bytes: out, vert_count: built.vert_count, channel_offsets })
    }
    /// Reads a live template from `vdecl` (`grcVertexDeclaration*`) and `vb` (`grcVertexBuffer*`).
    ///
    /// # Safety
    /// Caller must ensure `vdecl` and `vb` are valid live RAGE9 objects.
    pub unsafe fn from_live(vdecl: usize, vb: usize) -> Option<Self> {
        if !plausible(vdecl) || !plausible(vb) {
            return None;
        }
        let vcl = rd::<usize>(vb + nm::VB_CHANNEL_LAYOUT);
        let vb_cpu = rd::<usize>(vb + nm::VB_GPU_ADDR);
        if !plausible(vcl) || !plausible(vb_cpu) {
            return None;
        }
        let attr_mask = rd::<u64>(vdecl + nm::VDECL_ATTR_MASK);
        let mut formats = [0u8; 52];
        let mut old_offsets = [0u32; 52];
        let mut strides = [0u8; 52];
        for ch in 0..52 {
            formats[ch] = rd::<u8>(vdecl + nm::VDECL_FORMATS + ch);
            old_offsets[ch] = rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4);
            strides[ch] = rd::<u8>(vcl + nm::VCL_STRIDES + ch);
        }
        let mut header_u32 = [0u32; 32];
        for i in 0..32 {
            header_u32[i] = rd::<u32>(vb_cpu + i * 4);
        }
        let orig_vert_count = rd::<u32>(vcl + nm::VCL_VERT_COUNT) >> 10;
        Some(Self { attr_mask, formats, old_offsets, strides, header_u32, orig_vert_count })
    }
}

/// Built RAGE9 SoA vertex buffer ready to upload to a native GPU `sgaBuffer`.
#[derive(Clone, Debug)]
pub struct BuiltSoaVb {
    /// Raw buffer bytes (128-byte GPU channel offset table followed by SoA channel streams,
    /// padded to a multiple of 4 bytes).
    pub bytes: Vec<u8>,
    /// Actual vertex count.
    pub vert_count: u32,
    /// Updated `VertexChannelLayout` byte offsets for channels `0..52`.
    pub channel_offsets: [u32; 52],
}

/// Builds a RAGE9 SoA vertex buffer from `asset` matching `tpl`, remapping `.glb` joint indices
/// via `joint_palette` (direct `crSkeleton` bone indices).
pub fn build_rage_soa_vb_from_template(
    asset: &GlbAsset,
    joint_palette: &[u32],
    fallback_bone: u32,
    tpl: &SoaTemplate,
    scale: f32,
    z_offset: f32,
) -> Option<BuiltSoaVb> {
    let n = asset.positions.len();
    if n == 0 || n > u16::MAX as usize {
        return None;
    }

    let base_color = asset
        .materials
        .first()
        .map(|m| m.base_color_factor)
        .unwrap_or([1.0, 1.0, 1.0, 1.0]);

    // Estimate total size: 128-byte header + sum(stride) * n + alignment padding.
    let stride_sum: usize = (0..52)
        .filter(|&ch| (tpl.attr_mask & (1u64 << ch)) != 0)
        .map(|ch| tpl.strides[ch] as usize)
        .sum();
    let mut bytes = Vec::with_capacity(128 + stride_sum * n + 52 * 16);
    // Reserve 128-byte (0x80) GPU channel offset header.
    bytes.resize(128, 0u8);

    let mut channel_offsets = [0u32; 52];

    for ch in 0..52usize {
        if (tpl.attr_mask & (1u64 << ch)) == 0 {
            continue;
        }
        let stride = tpl.strides[ch] as usize;
        if stride == 0 {
            continue;
        }
        // Align each channel stream to 16 bytes (guarantees even byte offset for (off >> 1) << 8).
        let aligned = (bytes.len() + 15) & !15;
        bytes.resize(aligned, 0u8);
        channel_offsets[ch] = aligned as u32;

        match ch {
            // ch0: POSITION
            0 => {
                for i in 0..n {
                    let p = asset.positions[i];
                    let x = p[0] * scale;
                    let y = p[1] * scale;
                    let z = p[2] * scale + z_offset;
                    match stride {
                        8 => {
                            bytes.extend_from_slice(&f32_to_f16(x).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(y).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(z).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(1.0).to_le_bytes());
                        }
                        12 => {
                            bytes.extend_from_slice(&x.to_le_bytes());
                            bytes.extend_from_slice(&y.to_le_bytes());
                            bytes.extend_from_slice(&z.to_le_bytes());
                        }
                        16 => {
                            bytes.extend_from_slice(&x.to_le_bytes());
                            bytes.extend_from_slice(&y.to_le_bytes());
                            bytes.extend_from_slice(&z.to_le_bytes());
                            bytes.extend_from_slice(&1.0f32.to_le_bytes());
                        }
                        _ => bytes.resize(bytes.len() + stride, 0u8),
                    }
                }
            }
            // ch4: NORMAL
            4 => {
                for i in 0..n {
                    let nrm = asset.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    match stride {
                        4 => {
                            bytes.extend_from_slice(&pack_norm_10_10_10_2(nrm).to_le_bytes());
                        }
                        8 => {
                            bytes.extend_from_slice(&f32_to_f16(nrm[0]).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(nrm[1]).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(nrm[2]).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(0.0).to_le_bytes());
                        }
                        12 => {
                            bytes.extend_from_slice(&nrm[0].to_le_bytes());
                            bytes.extend_from_slice(&nrm[1].to_le_bytes());
                            bytes.extend_from_slice(&nrm[2].to_le_bytes());
                        }
                        _ => bytes.resize(bytes.len() + stride, 0u8),
                    }
                }
            }
            // ch16: BLENDWEIGHTS0
            16 => {
                for i in 0..n {
                    let w = asset.weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
                    let q = quantize_weights_u8(w);
                    if stride == 4 {
                        bytes.extend_from_slice(&q);
                    } else if stride == 16 {
                        for k in 0..4 {
                            bytes.extend_from_slice(&w[k].to_le_bytes());
                        }
                    } else {
                        bytes.resize(bytes.len() + stride, 0u8);
                    }
                }
            }
            // ch20: BLENDINDICES0 (direct crSkeleton bone indices!)
            20 => {
                for i in 0..n {
                    let j = asset.joints.get(i).copied().unwrap_or([0; 4]);
                    let bi = [
                        joint_palette.get(j[0] as usize).copied().unwrap_or(fallback_bone),
                        joint_palette.get(j[1] as usize).copied().unwrap_or(fallback_bone),
                        joint_palette.get(j[2] as usize).copied().unwrap_or(fallback_bone),
                        joint_palette.get(j[3] as usize).copied().unwrap_or(fallback_bone),
                    ];
                    match stride {
                        16 => {
                            for b in bi {
                                bytes.extend_from_slice(&b.to_le_bytes());
                            }
                        }
                        8 => {
                            for b in bi {
                                bytes.extend_from_slice(&(b.min(u16::MAX as u32) as u16).to_le_bytes());
                            }
                        }
                        4 => {
                            for b in bi {
                                bytes.push(b.min(255) as u8);
                            }
                        }
                        _ => bytes.resize(bytes.len() + stride, 0u8),
                    }
                }
            }
            // ch24: COLOR0 (vertex color modulated by material baseColorFactor)
            24 => {
                for i in 0..n {
                    let c = asset.colors.get(i).copied().unwrap_or([255, 255, 255, 255]);
                    let rgba = [
                        (clamp01((c[0] as f32 / 255.0) * base_color[0]) * 255.0 + 0.5) as u8,
                        (clamp01((c[1] as f32 / 255.0) * base_color[1]) * 255.0 + 0.5) as u8,
                        (clamp01((c[2] as f32 / 255.0) * base_color[2]) * 255.0 + 0.5) as u8,
                        (clamp01((c[3] as f32 / 255.0) * base_color[3]) * 255.0 + 0.5) as u8,
                    ];
                    if stride == 4 {
                        bytes.extend_from_slice(&rgba);
                    } else {
                        bytes.resize(bytes.len() + stride, 0u8);
                    }
                }
            }
            // ch25/26: COLOR1 / COLOR2 (neutral white)
            25 | 26 => {
                if stride == 4 {
                    for _ in 0..n {
                        bytes.extend_from_slice(&[255u8, 255, 255, 255]);
                    }
                } else {
                    bytes.resize(bytes.len() + stride * n, 0u8);
                }
            }
            // ch28/29: TEXCOORD0 / TEXCOORD1
            28 | 29 => {
                for i in 0..n {
                    let uv = asset.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    match stride {
                        4 => {
                            bytes.extend_from_slice(&f32_to_f16(uv[0]).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(uv[1]).to_le_bytes());
                        }
                        8 => {
                            bytes.extend_from_slice(&uv[0].to_le_bytes());
                            bytes.extend_from_slice(&uv[1].to_le_bytes());
                        }
                        _ => bytes.resize(bytes.len() + stride, 0u8),
                    }
                }
            }
            // ch33: TANGENT (or float4 extra)
            33 => {
                for i in 0..n {
                    let t = asset.tangents.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 1.0]);
                    match stride {
                        16 => {
                            for k in 0..4 {
                                bytes.extend_from_slice(&t[k].to_le_bytes());
                            }
                        }
                        8 => {
                            for k in 0..4 {
                                bytes.extend_from_slice(&f32_to_f16(t[k]).to_le_bytes());
                            }
                        }
                        4 => {
                            bytes.extend_from_slice(&pack_norm_10_10_10_2([t[0], t[1], t[2]]).to_le_bytes());
                        }
                        _ => bytes.resize(bytes.len() + stride, 0u8),
                    }
                }
            }
            // ch17 (BLENDWEIGHTS1), ch21 (BLENDINDICES1), and any other channels -> zeroed
            _ => {
                bytes.resize(bytes.len() + stride * n, 0u8);
            }
        }
    }

    // Pad total size to multiple of 4 bytes (sgaBuffer stride = 4).
    let final_len = (bytes.len() + 3) & !3;
    bytes.resize(final_len, 0u8);

    // Patch the 128-byte GPU channel offset header (vb_u32[0..32]) by matching each template slot's
    // old byte offset ((word >> 8) * 2) to its channel and rewriting with ((new_off >> 1) << 8) | low_byte.
    for slot in 0..32usize {
        let word = tpl.header_u32[slot];
        if word == 0 {
            continue;
        }
        let old_off = (word >> 8) * 2;
        let low_byte = word & 0xFF;
        let mut patched = word;
        for ch in 0..52usize {
            if (tpl.attr_mask & (1u64 << ch)) != 0 && tpl.old_offsets[ch] == old_off {
                let new_off = channel_offsets[ch];
                patched = ((new_off >> 1) << 8) | low_byte;
                break;
            }
        }
        bytes[slot * 4..slot * 4 + 4].copy_from_slice(&patched.to_le_bytes());
    }

    Some(BuiltSoaVb { bytes, vert_count: n as u32, channel_offsets })
}

// --- Native encoder (shader-verified layout) ------------------------------------------------------

/// Signed axis permutation + uniform scale + translation mapping `.glb` (raw glTF) coordinates
/// onto the skeleton's bind object space, fitted from matched joints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlbToBind {
    /// `bind[r] = scale * sign[r] * glb[axis[r]] + t[r]`.
    pub axis: [usize; 3],
    pub sign: [f32; 3],
    pub scale: f32,
    pub t: [f32; 3],
    /// Mean joint error after the fit (metres).
    pub err: f32,
}

impl GlbToBind {
    pub fn apply(&self, g: [f32; 3]) -> [f32; 3] {
        [
            self.scale * self.sign[0] * g[self.axis[0]] + self.t[0],
            self.scale * self.sign[1] * g[self.axis[1]] + self.t[1],
            self.scale * self.sign[2] * g[self.axis[2]] + self.t[2],
        ]
    }

    pub fn apply_dir(&self, g: [f32; 3]) -> [f32; 3] {
        [self.sign[0] * g[self.axis[0]], self.sign[1] * g[self.axis[1]], self.sign[2] * g[self.axis[2]]]
    }

    /// Whether the mapping mirrors (determinant -1), which reverses triangle winding.
    pub fn mirrors(&self) -> bool {
        let parity = match self.axis {
            [0, 1, 2] | [1, 2, 0] | [2, 0, 1] => 1.0,
            _ => -1.0,
        };
        parity * self.sign[0] * self.sign[1] * self.sign[2] < 0.0
    }

    /// Fits the best of the 48 signed axis permutations with least-squares uniform scale and
    /// translation to `pairs` of (glb position, bind position).
    pub fn fit(pairs: &[([f32; 3], [f32; 3])]) -> Option<Self> {
        if pairs.len() < 3 {
            return None;
        }
        let n = pairs.len() as f64;
        let mut b_bar = [0.0f64; 3];
        for (_, b) in pairs {
            for r in 0..3 {
                if !b[r].is_finite() {
                    return None;
                }
                b_bar[r] += b[r] as f64;
            }
        }
        for v in &mut b_bar {
            *v /= n;
        }
        let perms = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
        let mut best: Option<Self> = None;
        for axis in perms {
            for sbits in 0..8u32 {
                let sign = [
                    if sbits & 1 != 0 { -1.0f32 } else { 1.0f32 },
                    if sbits & 2 != 0 { -1.0f32 } else { 1.0f32 },
                    if sbits & 4 != 0 { -1.0f32 } else { 1.0f32 },
                ];
                let mut p_bar = [0.0f64; 3];
                let mut ok = true;
                for (g, _) in pairs {
                    for r in 0..3 {
                        let v = sign[r] as f64 * g[axis[r]] as f64;
                        if !v.is_finite() {
                            ok = false;
                            break;
                        }
                        p_bar[r] += v;
                    }
                    if !ok {
                        break;
                    }
                }
                if !ok {
                    continue;
                }
                for v in &mut p_bar {
                    *v /= n;
                }
                let mut num = 0.0f64;
                let mut den = 0.0f64;
                for (g, b) in pairs {
                    for r in 0..3 {
                        let dp = sign[r] as f64 * g[axis[r]] as f64 - p_bar[r];
                        let db = b[r] as f64 - b_bar[r];
                        num += db * dp;
                        den += dp * dp;
                    }
                }
                if den < 1e-12 || num <= 0.0 {
                    continue;
                }
                let scale = (num / den) as f32;
                if !scale.is_finite() || scale <= 1e-6 || scale >= 1e5 {
                    continue;
                }
                let t = [
                    (b_bar[0] - scale as f64 * p_bar[0]) as f32,
                    (b_bar[1] - scale as f64 * p_bar[1]) as f32,
                    (b_bar[2] - scale as f64 * p_bar[2]) as f32,
                ];
                let cand = Self { axis, sign, scale, t, err: 0.0 };
                let mut err = 0.0f32;
                for (g, b) in pairs {
                    let m = cand.apply(*g);
                    err += dist3(m, *b);
                }
                let err = err / pairs.len() as f32;
                if err.is_finite() && best.is_none_or(|b| err < b.err) {
                    best = Some(Self { err, ..cand });
                }
            }
        }
        best
    }
}

#[inline]
fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (x, y, z) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    glb::sqrt_f32(x * x + y * y + z * z)
}

/// The game bone each `.glb` joint follows on `skel` ([`glb::JointMap`]: recognised joints drive
/// their bone, extra bones ride their nearest recognised ancestor the skeleton has), and whether
/// the joint was recognised by its own name (only those place the mesh on the bind pose).
/// Logs which joints were recognised and which extra bones follow which bone.
/// Joints that follow another game bone than the one their name maps to (toml
/// `native_bone_override = "L_UpperArm=0x43715704,..."`).
pub static NATIVE_BONE_OVERRIDE: viper_rt::sys::Mutex<Vec<(String, u32)>> = viper_rt::sys::Mutex::new(Vec::new());
/// Groups placed on a chosen outfit part (toml `native_pin = "Spine3=5,L_Thigh=1"`): the group of
/// that joint goes to that part whenever it has room, whatever the palette costs say.
pub static NATIVE_PIN: viper_rt::sys::Mutex<Vec<(String, u32)>> = viper_rt::sys::Mutex::new(Vec::new());
/// Pins by bone instead of part number (`Spine3=@Spine`): the part whose palette has that bone of
/// the character's exactly (lowest cost; ties go to the part with the most room). Outfit part
/// numbers change between outfits, the bones each part carries don't.
pub static NATIVE_PIN_AT: viper_rt::sys::Mutex<Vec<(String, String)>> = viper_rt::sys::Mutex::new(Vec::new());
/// `native_face_comp = "@Head"` / `native_arm_comp = "@L_Forearm"`: the same by bone.
pub static NATIVE_FACE_AT: viper_rt::sys::Mutex<String> = viper_rt::sys::Mutex::new(String::new());
pub static NATIVE_ARM_AT: viper_rt::sys::Mutex<String> = viper_rt::sys::Mutex::new(String::new());

/// The game bone a joint's spare palette slot carries when `native_bone_override` names it.
fn palette_bone_override(name: &str) -> Option<u32> {
    NATIVE_BONE_OVERRIDE.lock().iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, b)| *b)
}

pub fn native_joint_ids(asset: &GlbAsset, skel: usize) -> (Vec<Option<u32>>, Vec<bool>) {
    let jm = glb::JointMap::from_asset(asset);
    let ids = jm.follow_where(|b| skeleton_bone_index(skel, b).is_some());
    let own: Vec<bool> = (0..ids.len()).map(|j| jm.own[j].is_some() && jm.own[j] == ids[j]).collect();
    crate::log!("native_mesh: rig {}", jm.report(&asset.joint_names));
    (ids, own)
}

/// World position of each `.glb` joint (translation of its inverse bind matrix's inverse).
pub fn glb_joint_positions(asset: &GlbAsset) -> Vec<[f32; 3]> {
    asset
        .inverse_bind_matrices
        .iter()
        .map(|m| {
            let w = crate::bone_rig::affine_inverse(m);
            [w[12], w[13], w[14]]
        })
        .collect()
}

/// Bind object space -> vertex space of the game's ped mesh buffers (X and Z exchanged).
#[inline]
pub fn bind_to_vertex_space(b: [f32; 3]) -> [f32; 3] {
    [b[2], b[1], b[0]]
}

/// For each skeleton bone in `targets`, picks the closest usable entry of `palette` (bone IDs):
/// the bone itself, else its nearest descendant (roll/helper bones), else its nearest ancestor.
/// Returns palette indices and the summed cost (0 = all exact).
pub fn map_to_palette(
    skel: usize,
    palette: &[u32],
    targets: &[Option<usize>],
    parents: &[Option<usize>],
    binds: &[Option<[f32; 3]>],
) -> (Vec<u16>, f32) {
    let pal_bones: Vec<Option<usize>> =
        palette.iter().map(|&id| skeleton_bone_index(skel, id).map(|i| i as usize)).collect();
    let depth_below = |bone: usize, anc: usize| -> Option<usize> {
        let mut cur = bone;
        for d in 0..64 {
            if cur == anc {
                return Some(d);
            }
            cur = parents.get(cur).copied().flatten()?;
        }
        None
    };
    let dist = |a: usize, b: usize| -> f32 {
        match (binds.get(a).copied().flatten(), binds.get(b).copied().flatten()) {
            (Some(p), Some(q)) => dist3(p, q),
            _ => 1.0,
        }
    };
    let mut out = Vec::with_capacity(targets.len());
    let mut total = 0.0f32;
    for t in targets {
        let Some(t) = *t else {
            out.push(0);
            total += 50.0;
            continue;
        };
        let mut best: Option<(f32, usize)> = None;
        for (pi, pb) in pal_bones.iter().enumerate() {
            let Some(pb) = *pb else { continue };
            let cost = if pb == t {
                0.0
            } else if let Some(d) = depth_below(pb, t) {
                d as f32 + dist(pb, t) * 4.0
            } else if let Some(d) = depth_below(t, pb) {
                10.0 + d as f32 + dist(pb, t) * 4.0
            } else {
                100.0 + dist(pb, t) * 10.0
            };
            if best.is_none_or(|b| cost < b.0) {
                best = Some((cost, pi));
            }
        }
        match best {
            Some((c, pi)) => {
                out.push(pi as u16);
                total += c;
            }
            None => {
                out.push(0);
                total += 1000.0;
            }
        }
    }
    (out, total)
}

/// `atan2(y, x)` to about 1e-4 rad (no_std).
fn atan2_approx(y: f32, x: f32) -> f32 {
    use core::f32::consts::{FRAC_PI_2, PI};
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    let (ax, ay) = (x.abs(), y.abs());
    let (mn, mx) = if ax < ay { (ax, ay) } else { (ay, ax) };
    let a = mn / mx;
    let s = a * a;
    // Minimax polynomial for atan on [0, 1].
    let mut r = ((-0.046_496_475 * s + 0.159_314_22) * s - 0.327_622_76) * s * a + a;
    if ay > ax {
        r = FRAC_PI_2 - r;
    }
    if x < 0.0 {
        r = PI - r;
    }
    if y < 0.0 {
        -r
    } else {
        r
    }
}

/// Reorders triangles by the Morton code of their centroids so consecutive triangles are
/// neighbours, which packs meshlets far tighter.
pub fn sort_triangles_spatially(positions: &[[f32; 3]], indices: &mut [u32]) {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in positions {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    let spread = |x: u32| -> u64 {
        let mut v = x as u64 & 0x1F_FFFF;
        v = (v | v << 32) & 0x1F_0000_0000_FFFF;
        v = (v | v << 16) & 0x1F_0000_FF00_00FF;
        v = (v | v << 8) & 0x100F_00F0_0F00_F00F;
        v = (v | v << 4) & 0x10C3_0C30_C30C_30C3;
        (v | v << 2) & 0x1249_2492_4924_9249
    };
    let mut tris: Vec<(u64, [u32; 3])> = indices
        .chunks_exact(3)
        .map(|t| {
            let mut key = 0u64;
            for a in 0..3 {
                let c = (positions.get(t[0] as usize).map_or(0.0, |p| p[a])
                    + positions.get(t[1] as usize).map_or(0.0, |p| p[a])
                    + positions.get(t[2] as usize).map_or(0.0, |p| p[a]))
                    / 3.0;
                let n = ((c - lo[a]) / (hi[a] - lo[a]).max(1e-6) * 2_097_151.0) as u32;
                key |= spread(n) << a;
            }
            (key, [t[0], t[1], t[2]])
        })
        .collect();
    tris.sort_by_key(|t| t.0);
    for (i, (_, t)) in tris.iter().enumerate() {
        indices[i * 3..i * 3 + 3].copy_from_slice(t);
    }
}

/// Builds a palette (<= 256 RGBA colours) from per-vertex colours quantized to 5 bits per
/// channel, keeping the most frequent ones; returns the palette and each vertex's slot.
pub fn build_color_palette(colors: &[[u8; 4]]) -> (Vec<[u8; 4]>, Vec<usize>) {
    let q = |c: [u8; 4]| ((c[0] as u32 >> 3) << 10) | ((c[1] as u32 >> 3) << 5) | (c[2] as u32 >> 3);
    let mut counts: alloc::collections::BTreeMap<u32, (u32, [u32; 4])> = alloc::collections::BTreeMap::new();
    for &c in colors {
        let e = counts.entry(q(c)).or_insert((0, [0; 4]));
        e.0 += 1;
        for k in 0..4 {
            e.1[k] += c[k] as u32;
        }
    }
    let mut ranked: Vec<(u32, u32, [u8; 4])> = counts
        .iter()
        .map(|(&key, &(n, sum))| (key, n, [0, 1, 2, 3].map(|k| (sum[k] / n.max(1)) as u8)))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1));
    ranked.truncate(256);
    let pal: Vec<[u8; 4]> = ranked.iter().map(|r| [r.2[0], r.2[1], r.2[2], 255]).collect();
    let slots = colors
        .iter()
        .map(|&c| {
            let key = q(c);
            if let Some(i) = ranked.iter().position(|r| r.0 == key) {
                return i;
            }
            let mut best = (u32::MAX, 0usize);
            for (i, p) in pal.iter().enumerate() {
                let d: u32 = (0..3).map(|k| (p[k] as i32 - c[k] as i32).unsigned_abs().pow(2)).sum();
                if d < best.0 {
                    best = (d, i);
                }
            }
            best.1
        })
        .collect();
    (pal, slots)
}

/// Packs a bind-frame unit normal `n` and tangent `t` into the ped shaders' 32-bit frame
/// (header slot type 1, decl format 41): bit 31 = 1, bit 30 = bitangent sign (set when
/// `sign < 0`), bits 20..29 = tangent angle around the rebuilt normal basis, bits 10..19 / 0..9 =
/// octahedral normal (v, u), each `q * 2 / 1023 - 1`.
pub fn pack_normal_frame(n: [f32; 3], t: Option<[f32; 3]>, sign: f32) -> u32 {
    let l1 = n[0].abs() + n[1].abs() + n[2].abs();
    let (mut u, mut v) = if l1 > 1e-12 { (n[0] / l1, n[1] / l1) } else { (0.0, 0.0) };
    if l1 > 1e-12 && n[2] < 0.0 {
        let (ou, ov) = (u, v);
        u = (1.0 - ov.abs()) * if ou >= 0.0 { 1.0 } else { -1.0 };
        v = (1.0 - ou.abs()) * if ov >= 0.0 { 1.0 } else { -1.0 };
    }
    let q = |x: f32| -> u32 { (((x + 1.0) * 0.5 * 1023.0) + 0.5).clamp(0.0, 1023.0) as u32 };
    let (qu, qv) = (q(u), q(v));
    // Rebuild the normal from the quantized values (the GPU's basis).
    let fq = |q: u32| q as f32 / 1023.0 * 2.0 - 1.0;
    let (uu, vv) = (fq(qu), fq(qv));
    let zz = 1.0 - uu.abs() - vv.abs();
    let tt = (-zz).clamp(0.0, 1.0);
    let xx = uu + if uu >= 0.0 { -tt } else { tt };
    let yy = vv + if vv >= 0.0 { -tt } else { tt };
    let ln = glb::sqrt_f32(xx * xx + yy * yy + zz * zz).max(1e-12);
    let nq = [xx / ln, yy / ln, zz / ln];
    let sgn = if nq[2] >= 0.0 { 1.0 } else { -1.0 };
    let a = -1.0 / (sgn + nq[2]);
    let b = nq[0] * nq[1] * a;
    let b1 = [1.0 + sgn * nq[0] * nq[0] * a, sgn * b, -sgn * nq[0]];
    let b2 = [b, sgn + nq[1] * nq[1] * a, -nq[1]];
    let qa = match t {
        Some(t) => {
            let d1 = -(t[0] * b1[0] + t[1] * b1[1] + t[2] * b1[2]);
            let d2 = t[0] * b2[0] + t[1] * b2[1] + t[2] * b2[2];
            let th = atan2_approx(d2, d1);
            ((((th + core::f32::consts::PI) / (2.0 * core::f32::consts::PI)) * 1023.0 + 0.5) as u32) % 1024
        }
        None => 512, // T = -b1
    };
    (1 << 31) | (if sign < 0.0 { 1 << 30 } else { 0 }) | (qa << 20) | (qv << 10) | qu
}

#[inline]
fn put_u32(bytes: &mut Vec<u8>, v: u32) {
    bytes.extend_from_slice(&v.to_le_bytes());
}

/// Builds a vertex buffer for the host channel set in `tpl` from vertex-space positions `vs`,
/// using the shader-verified position quantization (header words 24..31).
///
/// `palette_idx[i]` / `weights[i]` hold up to 4 (palette index, weight) pairs per vertex.
pub fn build_native_vb(
    tpl: &SoaTemplate,
    vs: &[[f32; 3]],
    normals_vs: &[[f32; 3]],
    uvs: &[[f32; 2]],
    colors: &[[u8; 4]],
    palette_idx: &[[u16; 4]],
    weights: &[[f32; 4]],
) -> Option<BuiltSoaVb> {
    flex_vb(tpl,vs,normals_vs,uvs,colors,palette_idx,weights,false)
}
fn flex_vb(
    tpl: &SoaTemplate,
    vs: &[[f32; 3]],
    normals_vs: &[[f32; 3]],
    uvs: &[[f32; 2]],
    colors: &[[u8; 4]],
    palette_idx: &[[u16; 4]],
    weights: &[[f32; 4]],
    flex:bool,
) -> Option<BuiltSoaVb> {
    let n = vs.len();
    if n == 0 || n > u16::MAX as usize {
        return None;
    }
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in vs {
        for a in 0..3 {
            let v = if p[a].is_finite() { p[a] } else { 0.0 };
            lo[a] = lo[a].min(v);
            hi[a] = hi[a].max(v);
        }
    }
    if !lo[0].is_finite() || !hi[0].is_finite() {
        return None;
    }
    if flex {
        for i in 0..3 {let margin=[0.15,0.21,0.27][i];lo[i]-=margin;hi[i]+=margin;}
    }
    let max_q = [16_777_215.0f32, 16_777_215.0, 65_535.0];
    let mut scale = [0.0f32; 3];
    for a in 0..3 {
        scale[a] = ((hi[a] - lo[a]) / max_q[a]).max(1e-12);
    }

    let stride_sum: usize = (0..52)
        .filter(|&ch| (tpl.attr_mask & (1u64 << ch)) != 0)
        .map(|ch| tpl.strides[ch] as usize)
        .sum();
    let mut bytes = Vec::with_capacity(128 + stride_sum * n + 52 * 16);
    bytes.resize(128, 0u8);
    let mut channel_offsets = [0u32; 52];

    for ch in 0..52usize {
        if (tpl.attr_mask & (1u64 << ch)) == 0 {
            continue;
        }
        let stride = tpl.strides[ch] as usize;
        if stride == 0 {
            continue;
        }
        let aligned = (bytes.len() + 15) & !15;
        bytes.resize(aligned, 0u8);
        channel_offsets[ch] = aligned as u32;
        let fmt = tpl.formats[ch];
        let start = bytes.len();
        match (ch, fmt, stride) {
            (0, _, 8) => {
                for p in vs {
                    let q = |a: usize| -> u32 {
                        let pa = if p[a].is_finite() { p[a] } else { lo[a] };
                        let v = ((pa - lo[a]) / scale[a] + 0.5).clamp(0.0, max_q[a]) as u32;
                        v.min(max_q[a] as u32)
                    };
                    let (a, b, c) = (q(0), q(1), q(2));
                    put_u32(&mut bytes, (a << 8) | (b & 0xFF));
                    put_u32(&mut bytes, ((b >> 8) & 0xFFFF) | (c << 16));
                }
            }
            (4, 24, 4) => {
                for i in 0..n {
                    let nn = normals_vs.get(i).copied().unwrap_or([1.0, 0.0, 0.0]);
                    put_u32(&mut bytes, pack_norm_10_10_10_2(nn));
                }
            }
            (4, 41, 4) => {
                for i in 0..n {
                    let nn = normals_vs.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    put_u32(&mut bytes, pack_normal_frame(nn, None, 1.0));
                }
            }
            // ch9/ch10: 10_10_10_2 or packed-frame tangent/normal channels (never leave zero-filled,
            // as borrowed DiffuseTex shaders may sample them for lighting/tangent space).
            (9 | 10, 24, 4) => {
                for i in 0..n {
                    let nn = normals_vs.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    let up = if nn[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
                    let tx = up[1] * nn[2] - up[2] * nn[1];
                    let ty = up[2] * nn[0] - up[0] * nn[2];
                    let tz = up[0] * nn[1] - up[1] * nn[0];
                    let tl = glb::sqrt_f32(tx * tx + ty * ty + tz * tz).max(1e-6);
                    put_u32(&mut bytes, pack_norm_10_10_10_2([tx / tl, ty / tl, tz / tl]));
                }
            }
            (9 | 10, 41, 4) => {
                for i in 0..n {
                    let nn = normals_vs.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    put_u32(&mut bytes, pack_normal_frame(nn, None, 1.0));
                }
            }
            // ch28 is the outfit shaders' UV set; 29-31 are further UV sets other (e.g. borrowed)
            // shaders may read: all get the same coordinates.
            (28..=31, 38, 4) => {
                let uv_scale = f32::from_bits(tpl.header_u32[31]).max(1e-6);
                for i in 0..n {
                    let uv = uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    for c in uv {
                        let v = (c / uv_scale).clamp(-1.0, 1.0);
                        bytes.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
                    }
                }
            }
            (31, 16, 8) if NATIVE_CH31_MODE.load(core::sync::atomic::Ordering::Relaxed) != 0 => {
                let m = NATIVE_CH31_MODE.load(core::sync::atomic::Ordering::Relaxed);
                let v: [f32; 2] = match m {
                    1 => [0.0, 0.0],
                    2 => [1.0, 1.0],
                    3 => [0.5, 0.5],
                    _ => [0.0, 1.0],
                };
                for _ in 0..n {
                    bytes.extend_from_slice(&v[0].to_le_bytes());
                    bytes.extend_from_slice(&v[1].to_le_bytes());
                }
            }
            (28..=31, 16, 8) => {
                for i in 0..n {
                    let uv = uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    bytes.extend_from_slice(&uv[0].to_le_bytes());
                    bytes.extend_from_slice(&uv[1].to_le_bytes());
                }
            }
            (28..=31, _, 8) => {
                // Packed dual-UV (4 x i16, scaled by uv_scale like ch28 fmt=38).
                let uv_scale = f32::from_bits(tpl.header_u32[31]).max(1e-6);
                for i in 0..n {
                    let uv = uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    for _ in 0..2 {
                        for c in uv {
                            let v = (c / uv_scale).clamp(-1.0, 1.0);
                            bytes.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
                        }
                    }
                }
            }
            (16, 28, 4) => {
                for i in 0..n {
                    let w = weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
                    bytes.extend_from_slice(&quantize_weights_u8(w));
                }
            }
            (20, 3, 16) | (21, 3, 16) => {
                for i in 0..n {
                    let pi = palette_idx.get(i).copied().unwrap_or([0; 4]);
                    let w = weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
                    let dom = pi[0];
                    for k in 0..4 {
                        let idx = if ch == 20 && w[k] > 0.0 { pi[k] } else { dom };
                        put_u32(&mut bytes, idx as u32);
                    }
                }
            }
            (20, _, 4) | (21, _, 4) => {
                for i in 0..n {
                    let pi = palette_idx.get(i).copied().unwrap_or([0; 4]);
                    let w = weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
                    let dom = pi[0];
                    for k in 0..4 {
                        let idx = if ch == 20 && w[k] > 0.0 { pi[k] } else { dom };
                        bytes.push(idx.min(255) as u8);
                    }
                }
            }
            (24, 28, 4) => {
                for i in 0..n {
                    bytes.extend_from_slice(&colors.get(i).copied().unwrap_or([255, 255, 255, 255]));
                }
            }
            // ch25 (header slot 12): white, alpha 0. ch26 (slot 13): body-region bytes; region 0
            // means "never culled by the outfit's covered-skin mask".
            (25, 28, 4) => {
                // MID outfit parts (diagnostic): the colour may come from this channel there.
                let mid = NATIVE_COMP_SLOT.load(core::sync::atomic::Ordering::Relaxed) == nm::COMP_DRW_MID
                    && NATIVE_MID_CH25.load(core::sync::atomic::Ordering::Relaxed);
                for i in 0..n {
                    if mid {
                        let c = colors.get(i).copied().unwrap_or([255, 255, 255, 255]);
                        bytes.extend_from_slice(&[c[0], c[1], c[2], 255]);
                    } else {
                        bytes.extend_from_slice(&[255, 255, 255, 0]);
                    }
                }
            }
            (26, 28, 4) => bytes.resize(start + 4 * n, 0u8),
            _ => bytes.resize(start + stride * n, 0u8),
        }
        debug_assert_eq!(bytes.len(), start + stride * n);
    }
    let final_len = (bytes.len() + 3) & !3;
    bytes.resize(final_len, 0u8);

    // Header: channel table words rewritten to the new offsets; quantization words 24..31.
    for slot in 0..23usize {
        let word = tpl.header_u32[slot];
        let mut patched = word;
        if word != 0 {
            let old_off = (word >> 8) * 2;
            let low_byte = word & 0xFF;
            for ch in 0..52usize {
                if (tpl.attr_mask & (1u64 << ch)) != 0 && tpl.old_offsets[ch] == old_off {
                    patched = ((channel_offsets[ch] >> 1) << 8) | low_byte;
                    break;
                }
            }
        }
        bytes[slot * 4..slot * 4 + 4].copy_from_slice(&patched.to_le_bytes());
    }
    let hdr_f = [lo[0], lo[1], lo[2]];
    bytes[23 * 4..24 * 4].copy_from_slice(&tpl.header_u32[23].to_le_bytes());
    for a in 0..3 {
        bytes[(24 + a) * 4..(25 + a) * 4].copy_from_slice(&hdr_f[a].to_le_bytes());
        bytes[(28 + a) * 4..(29 + a) * 4].copy_from_slice(&scale[a].to_le_bytes());
    }
    bytes[27 * 4..28 * 4].copy_from_slice(&0u32.to_le_bytes());
    bytes[31 * 4..32 * 4].copy_from_slice(&tpl.header_u32[31].to_le_bytes());

    Some(BuiltSoaVb { bytes, vert_count: n as u32, channel_offsets })
}

/// Builds a RAGE9 SoA vertex buffer from `asset` using a live `crSkeleton`, `grcVertexDeclaration`,
/// and `grcVertexBuffer` template.
pub fn build_rage_soa_vb(
    asset: &GlbAsset,
    skel: usize,
    template_vdecl: usize,
    template_vb: usize,
    scale: f32,
    z_offset: f32,
) -> Option<BuiltSoaVb> {
    let tpl = unsafe { SoaTemplate::from_live(template_vdecl, template_vb)? };
    let fallback_bone = skeleton_bone_index(skel, nm::BONE_PELVIS)
        .or_else(|| skeleton_bone_index(skel, nm::BONE_ROOT))
        .unwrap_or(0) as u32;
    let joint_palette: Vec<u32> = glb::JointMap::from_asset(asset)
        .follow_where(|b| skeleton_bone_index(skel, b).is_some())
        .iter()
        .map(|id| id.and_then(|b| skeleton_bone_index(skel, b)).map_or(fallback_bone, |i| i as u32))
        .collect();
    build_rage_soa_vb_from_template(asset, &joint_palette, fallback_bone, &tpl, scale, z_offset)
}

/// Builds the raw GPU meshlet buffer (`Vec<u32>`) and 64-bit `MeshletData::MD_HEADER` word
/// matching RAGE9's live meshlet layout:
/// - `u32[0] = 0x8000_0000 | meshlet_count`
/// - `u32[1] = total_prims`
/// - `u32[2] = total_verts`
/// - `meshlet_count * 4 u32`: per-meshlet 16-byte descriptors
/// - `total_prims u32`: packed local triangle indices `v0 | (v1 << 7) | (v2 << 14)`
/// - `ceil(total_verts / 2) u32`: packed `u16` global vertex indices (2 per dword)
pub fn build_rage_meshlet_buf(pack: &NativeMeshPack) -> Option<(Vec<u32>, u64)> {
    let mcnt = pack.meshlets.len();
    if mcnt == 0 || mcnt > 0x7FFF || pack.vertices.len() > u16::MAX as usize {
        return None;
    }

    let mut total_prims: u32 = 0;
    let mut total_verts: u32 = 0;
    for m in &pack.meshlets {
        let vc = m.vertex_indices.len();
        let pc = m.local_triangles.len();
        if vc == 0 || vc > 128 || pc == 0 || pc > 128 {
            return None;
        }
        total_prims = total_prims.checked_add(pc as u32)?;
        total_verts = total_verts.checked_add(vc as u32)?;
    }
    // Meshlet descriptor `w1 = (prim_off << 16) | (vert_off & 0xFFFF)` stores 16-bit offsets.
    if total_prims > u16::MAX as u32 || total_verts > u16::MAX as u32 {
        return None;
    }

    let vert_dwords = (total_verts as usize + 1) / 2;
    let mut out = Vec::with_capacity(3 + mcnt * 4 + total_prims as usize + vert_dwords);

    out.push(0x8000_0000u32 | (mcnt as u32));
    out.push(total_prims);
    out.push(total_verts);

    let mut prim_off: u32 = 0;
    let mut vert_off: u32 = 0;
    for m in &pack.meshlets {
        let vc = m.vertex_indices.len() as u32;
        let pc = m.local_triangles.len() as u32;
        // Generous bounding radius (>= 2.0m) + neutral center + disabled cone culling so RAGE9
        // never frustum-culls or cone-culls our skinned meshlets.
        let radius = m.bounding_sphere[3].max(2.0);
        let r_f16 = f32_to_f16(radius) as u32;
        let w0 = ((vc - 1) & 0x7F) | (((pc - 1) & 0x7F) << 7) | (r_f16 << 16);
        let w1 = (prim_off << 16) | (vert_off & 0xFFFF);
        let w2 = 0x007F_F7FFu32;
        let w3 = 0x7DF0_0809u32;
        out.push(w0);
        out.push(w1);
        out.push(w2);
        out.push(w3);
        prim_off += pc;
        vert_off += vc;
    }

    for m in &pack.meshlets {
        for tri in &m.local_triangles {
            let packed = (tri[0] as u32 & 0x7F)
                | ((tri[1] as u32 & 0x7F) << 7)
                | ((tri[2] as u32 & 0x7F) << 14);
            out.push(packed);
        }
    }

    let mut pending_lo: Option<u16> = None;
    for m in &pack.meshlets {
        for &vi in &m.vertex_indices {
            let v16 = vi as u16;
            if let Some(lo) = pending_lo.take() {
                out.push((lo as u32) | ((v16 as u32) << 16));
            } else {
                pending_lo = Some(v16);
            }
        }
    }
    if let Some(lo) = pending_lo {
        out.push(lo as u32);
    }

    let md_header: u64 = ((mcnt as u64) & 0x7FFF)
        | (((total_prims as u64) & 0x7F_FFFF) << 16)
        | (((total_verts as u64) & 0x7F_FFFF) << 40);

    Some((out, md_header))
}

#[repr(C)]
struct SgaBufferInitData {
    src_data: *const u8,
    src_size: usize,
    existing_ptr: usize,
    pad: [u64; 2],
}

/// Allocates a native RAGE9 GPU `sgaBuffer` with a valid `ID3D12Resource` and bindless SRV
/// descriptor by calling `sgaBuffer::Create` (`0x6EBAA0`) with flags & format cloned from
/// `template_buf`.
///
/// # Safety
/// `template_buf` must be a valid live `sgaBuffer*` (or `grcVertexBuffer*`).
pub unsafe fn create_sga_buffer_from_template(
    template_buf: usize,
    data: &[u8],
    elem_stride: u32,
) -> Option<usize> {
    if !plausible(template_buf) || data.is_empty() || elem_stride == 0 {
        return None;
    }
    let elem_count = (data.len() / elem_stride as usize) as u32;
    if elem_count == 0 {
        return None;
    }
    let flags = rd::<u16>(template_buf + nm::SGA_BUF_FLAGS) as u32;
    let w10 = rd::<u16>(template_buf + nm::SGA_BUF_TYPE_FMT);
    let mem_type = (w10 & 3) as u32;
    let a6 = ((w10 >> 3) & 3) as u8;
    let fmt = ((w10 >> 7) & 0x3F) as u8;

    let init = SgaBufferInitData {
        src_data: data.as_ptr(),
        src_size: data.len(),
        existing_ptr: 0,
        pad: [0; 2],
    };

    type CreateFn = unsafe extern "C" fn(
        u32,
        u32,
        u32,
        *const SgaBufferInitData,
        u32,
        u8,
        u8,
        u8,
        *const u8,
    ) -> usize;
    let create: CreateFn = core::mem::transmute(game_addr(g::SGA_BUFFER_CREATE.rva));
    let buf = create(
        elem_count,
        elem_stride,
        mem_type,
        &init,
        flags,
        a6,
        fmt,
        0,
        core::ptr::null(),
    );
    if !plausible(buf) {
        return None;
    }
    let gpu_va = rd::<usize>(buf + nm::SGA_BUF_GPU_ADDR);
    let view = rd::<usize>(buf + nm::SGA_BUF_VIEW);
    if !plausible(gpu_va) || !plausible(view) {
        return None;
    }
    Some(buf)
}

#[derive(Clone, Debug)]
struct SavedCompLods {
    // The compact source list owns each material separately. Redirect only HD
    // geometry there. The transient frame list can alias HD for other LODs.
    source_list: bool,
    private: Option<(usize,usize)>,
    material_link: Option<(usize,usize)>,
    // (original HD material, donor entry, donor drawable, donor material, host drawable)
    torso: Option<(usize,usize,usize,usize,usize)>,
    entry_addr: usize,
    orig_drw_mid: usize,
    orig_sg_mid: usize,
    orig_drw_low: usize,
    orig_sg_low: usize,
}

/// Asks the Holo runtime (`vodka.exe`'s `HoloRefreshV1`) to copy title memory at `gpu` again
/// into the host GPU's copy of it. The meshlet buffers are written through their CPU view, a
/// different mapping of the same memory than the address the GPU reads, so the runtime's write
/// watch never sees those writes. Returns the bytes copied, or None without the hook.
pub fn gpu_refresh(gpu: usize, len: usize) -> Option<u64> {
    type F = unsafe extern "C" fn(u64, u64) -> u64;
    static HOOK: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
    let mut f = HOOK.load(core::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        f = unsafe { viper_rt::win32::resolve_proc("vodka.exe", "HoloRefreshV1") }.map_or(1, |p| p as usize);
        HOOK.store(f, core::sync::atomic::Ordering::Relaxed);
    }
    if f <= 1 || gpu == 0 || len == 0 {
        return None;
    }
    let f: F = unsafe { core::mem::transmute(f) };
    Some(unsafe { f(gpu as u64, len as u64) })
}

/// One host component's in-place patch (multi-part installs), with everything needed to undo it.
struct HostPatch {
    flex:Option<Flex>,
    drawable: usize,
    private_entry: Option<(usize,usize)>,
    vb_cpu: usize,
    vb_backup: Vec<u8>,
    md_cpu: usize,
    md_gpu: usize,
    md_backup: Vec<u8>,
    vcl: usize,
    vcl_offsets: [u32; 52],
    vcl_count: u32,
    meshlet_data: usize,
    md_header: u64,
    model: usize,
    orig_geom_count: u16,
    /// The host drawable's LOD 0 and its model count before we kept only model 0 (the other
    /// models are the original's extra pieces, e.g. beard and brow cards on the head).
    lod0: usize,
    orig_lod_count: u16,
    /// What the install wrote; restore only touches buffers still holding it (a streamed-out
    /// drawable's memory may already belong to something else).
    installed_header: u64,
    installed_vb_head: [u8; 64],
}


// Session-owned copies. Render commands can outlive a component swap, so retain
// the backing objects for the process lifetime, like the runtime texture objects.
unsafe fn player_copy(src:usize,len:usize)->Option<usize>{
    if !plausible(src)||!crate::native_vehicle::is_readable(src,len){return None;}
    let dst=alloc::vec![0u128;(len+15)/16].leak().as_mut_ptr() as usize;
    core::ptr::copy_nonoverlapping(src as *const u8,dst as *mut u8,len);
    Some(dst)
}
unsafe fn player_mesh(drw:usize,model:usize,gd:&GeometryDesc,vcl:usize,built:&BuiltSoaVb,md:&[u8],hdr:u64)->Option<(usize,usize,usize)>{
    let link=|p:usize,off:usize,len:usize|->Option<usize>{
        let child=player_copy(rd_chk::<usize>(p+off)?,len)?;
        wr::<usize>(p+off,child);Some(child)
    };
    let dst=player_copy(drw,0x100)?;
    let lod=link(dst,nm::DRAWABLE_LODS,0x20)?;
    let models=link(lod,nm::LOD_MODELS,8)?;
    if rd::<usize>(models)!=model{return None;}
    let m=link(models,0,0x60)?;
    let geoms=link(m,nm::MODEL_GEOMS,8)?;
    let geom=link(geoms,0,0x80)?;
    let vb=link(geom,nm::GEOM_VB,0x60)?;
    if rd::<usize>(vb+nm::VB_CHANNEL_LAYOUT)!=vcl{return None;}
    let layout=link(vb,nm::VB_CHANNEL_LAYOUT,0x140)?;
    let mesh=link(geom,nm::GEOM_MESHLET,0x30)?;
    let n=rd::<u16>(m+nm::MODEL_MATRIX_COUNT) as usize;
    if n==0||n>512{return None;}
    link(m,MODEL_BONE_PALETTE,n*4)?;
    wr::<u16>(lod+nm::LOD_COUNT,1);
    wr::<u16>(m+nm::MODEL_GEOM_COUNT,1);
    for ch in 0..52 {
        if built.channel_offsets[ch]!=0 {wr::<u32>(layout+nm::VCL_OFFSETS+4*ch,built.channel_offsets[ch]);}
    }
    wr::<u32>(layout+nm::VCL_VERT_COUNT,(built.vert_count<<10)|(rd::<u32>(vcl+nm::VCL_VERT_COUNT)&1023));
    crate::log!("Private mesh allocating {} and {} bytes",built.bytes.len(),md.len());
    // Keep both private resources at their full original lengths and use the
    // matching placed view shapes. Only touch records owned by these new buffers.
    let make=|template:usize,data:&[u8]|->Option<usize>{
        let len=rd::<u32>(template+nm::SGA_BUF_ELEM_COUNT) as usize*4;
        if len<data.len() || len>4*1024*1024 {return None;}
        let mut bytes=alloc::vec![0u8;len];
        bytes[..data.len()].copy_from_slice(data);
        let backing=create_sga_buffer_from_template(template,&bytes,4)?;
        // The ray tracing builder reads packed index headers on the CPU.
        // A dynamic SGA buffer is GPU-owned on this runtime. Keep a private,
        // immutable title allocation for the index data so both sides see it.
        let obj=if rd::<usize>(template+nm::SGA_BUF_D3D_RES)==0 || template==gd.vb {
            // xmem_alloc_gpu_memory from this build's larp-game layout.
            // The write-combined allocation and its private view live for this session.
            type Allocate=unsafe extern "system" fn(u64,u64,u64,u64)->usize;
            let allocate:Allocate=core::mem::transmute(game_addr(0x0247_4690));
            let flags=rd::<u16>(template+nm::SGA_BUF_TYPE_FMT) as u64;
            let data_ptr=allocate((flags>>3)&3,flags&3,len as u64,256);
            if !plausible(data_ptr) || data_ptr>>40!=0 || !crate::native_vehicle::is_writable(data_ptr,len){return None;}
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), data_ptr as *mut u8,len);
            let copy=player_copy(template,0x40)?;
            let view=player_copy(rd::<usize>(template+nm::SGA_BUF_VIEW),0x20)?;
            let owned=rd::<usize>(backing+nm::SGA_BUF_VIEW);
            let record=rd_chk::<usize>(owned+0x18)?;
            wr::<usize>(view+8,copy);
            wr::<usize>(view+0x18,record);
            wr::<usize>(copy+nm::SGA_BUF_VIEW,view);
            wr::<usize>(copy+nm::SGA_BUF_D3D_RES,0);wr::<usize>(copy+nm::SGA_BUF_CPU_PTR,data_ptr);
            wr::<usize>(copy+nm::SGA_BUF_GPU_ADDR,data_ptr);
            crate::log!("Holo private title buffer {len} bytes, private CPU/GPU address {data_ptr:#x}");
            copy
        } else {backing};
        let rec=|buffer:usize|->Option<usize>{
            let view=rd_chk::<usize>(buffer+nm::SGA_BUF_VIEW)?;
            if rd_chk::<usize>(view+8)!=Some(buffer){return None;}
            let addr=rd_chk::<usize>(view+0x18)?;
            if rd_chk::<[u8;4]>(addr)!=Some(*b"vVIE"){return None;}
            Some(addr)
        };
        let from=rec(template)?;
        let to=rec(obj)?;
        let gpu=rd::<usize>(obj+nm::SGA_BUF_GPU_ADDR);
        let mut desc=rd_chk::<[u32;8]>(from)?;
        let mask=(1usize<<40)-1;
        let before=(desc[1] as usize)|(((desc[2]&255) as usize)<<32);
        if before!=rd::<usize>(template+nm::SGA_BUF_GPU_ADDR) || desc[2]>>30!=2 || gpu>mask || to==from || !crate::native_vehicle::is_writable(to,32) {return None;}
        desc[1]=gpu as u32;
        desc[2]=(desc[2]&!255)|((gpu>>32) as u32);
        wr::<[u32;8]>(to,desc);
        let _=gpu_refresh(to,32);
        Some(obj)
    };
    let v=make(gd.vb,&built.bytes)?;
    let b=make(gd.meshlet_buf,md)?;
    for obj in [v,b]{
        let gpu=rd::<usize>(obj+nm::SGA_BUF_GPU_ADDR);
        let view=rd::<usize>(obj+nm::SGA_BUF_VIEW);
        let record=rd_chk::<usize>(view+0x18).unwrap_or(0);
        let desc=rd_chk::<[u32;8]>(record).unwrap_or_default();
        crate::log!("Holo local GPU {obj:x} gpu={gpu:x} record={record:x} {desc:x?}");
    }
    for off in [nm::VB_GPU_ADDR,nm::VB_D3D_RES,nm::VB_VIEW,nm::VB_GPU_VA]{
        wr::<usize>(vb+off,rd::<usize>(v+off));
    }
    for (buf,bytes) in [(v,built.bytes.as_slice()),(b,md)] {
        let cpu=rd::<usize>(buf+nm::SGA_BUF_CPU_PTR);
        let gpu=rd::<usize>(buf+nm::SGA_BUF_GPU_ADDR);
        if !crate::native_vehicle::is_readable(cpu,bytes.len()) || core::slice::from_raw_parts(cpu as *const u8,bytes.len())!=bytes {return None;}
        let _=gpu_refresh(gpu,bytes.len());
    }
    wr::<usize>(mesh+nm::MD_BUFFER,b);
    wr::<u64>(mesh+nm::MD_HEADER,hdr);
    crate::log!("Private mesh ready {drw:#x} -> {dst:#x} vb={v:#x} md={b:#x}");
    Some((dst,m,v))
}

impl HostPatch {
    fn live(&self) -> bool {
        if let Some((_,drw))=self.private_entry {
            return rd_chk::<usize>(self.drawable+nm::DRAWABLE_LODS)==Some(self.lod0)
                && rd_chk::<usize>(drw+nm::DRAWABLE_LODS).is_some_and(plausible);
        }
        let ok = |a: usize, n: usize| crate::native_vehicle::is_readable(a, n);
        ok(self.meshlet_data + nm::MD_HEADER, 8)
            && unsafe { rd::<u64>(self.meshlet_data + nm::MD_HEADER) } == self.installed_header
            && ok(self.vb_cpu, 64)
            && unsafe { core::slice::from_raw_parts(self.vb_cpu as *const u8, 64) } == &self.installed_vb_head[..]
    }

    fn restore(&self) {
        if self.private_entry.is_some(){return;}
        if !self.live() {
            crate::dlog!("native_mesh: host at {:#x} no longer holds our mesh; not restoring", self.vb_cpu);
            return;
        }
        unsafe {
            core::ptr::copy_nonoverlapping(self.vb_backup.as_ptr(), self.vb_cpu as *mut u8, self.vb_backup.len());
            core::ptr::copy_nonoverlapping(self.md_backup.as_ptr(), self.md_cpu as *mut u8, self.md_backup.len());
            for ch in 0..52 {
                wr::<u32>(self.vcl + nm::VCL_OFFSETS + ch * 4, self.vcl_offsets[ch]);
            }
            wr::<u32>(self.vcl + nm::VCL_VERT_COUNT, self.vcl_count);
            wr::<u64>(self.meshlet_data + nm::MD_HEADER, self.md_header);
            if plausible(self.model) && self.orig_geom_count > 1 {
                wr::<u16>(self.model + nm::MODEL_GEOM_COUNT, self.orig_geom_count);
            }
            if plausible(self.lod0) && self.orig_lod_count > 1 {
                wr::<u16>(self.lod0 + nm::LOD_COUNT, self.orig_lod_count);
            }
        }
        self.refresh();
    }

    /// Pushes this host's rewritten buffers to the GPU's copies ([`gpu_refresh`]).
    fn refresh(&self) -> (Option<u64>, Option<u64>) {
        let vb = gpu_refresh(self.vb_cpu, self.vb_backup.len());
        let md = gpu_refresh(self.md_gpu, self.md_backup.len());
        // The meshlet buffer's GPU address is a piece of streamed memory: its bytes go up again
        // when its system (CPU) copy is announced.
        let _ = gpu_refresh(self.md_cpu, self.md_backup.len());
        (vb, md)
    }
}

#[derive(Clone, Debug)]
struct SavedVbFull {
    vb: usize,
    vcl: usize,
    orig_elem_count: u32,
    orig_cpu_ptr: usize,
    orig_d3d_res: usize,
    orig_view: usize,
    orig_gpu_va: usize,
    orig_vcl_offsets: [u32; 52],
    orig_vcl_vert_count: u32,
}

/// Active native RAGE9 `.glb` mesh swap on a live ped. Restores every patched buffer,
/// component visibility flag, LOD pointer, model geometry count, and shader texture cleanly
/// on [`NativePedMeshSwap::restore`].
pub struct NativePedMeshSwap {
    remaps:Vec<(Vec<u16>,Vec<u16>)>,
    /// Extra drawables hidden by bucket mask (render-data paths): (drawable, original masks).
    hidden_drawables: Vec<(usize, [u32; 4])>,
    /// Components whose geometries were silenced (meshlet header count 0): (MeshletData, header).
    killed: Vec<(usize, u64)>,
    /// Multi-part installs: one in-place patch per host component.
    parts: Vec<HostPatch>,
    /// Cached palette maps rewritten for our palette: (address, original u16 entries).
    palmap_backup: Vec<(usize, Vec<u16>)>,
    /// Exact-bone palettes written in place: (palette array, original bone ids).
    exact_restore: Vec<(usize, Vec<u32>)>,
    /// What those exact palettes and their cached maps must hold, re-asserted by `keep_hidden`
    /// (the game rebuilds them when it resets the outfit): (u16 maps, u32 id arrays).
    exact_keep: (Vec<(usize, Vec<u16>)>, Vec<(usize, Vec<u32>)>),
    /// (direct drawable, original bucket masks) when `NATIVE_HIDE_DIRECT` hid it.
    direct_backup: Option<(usize, [u32; 4])>,
    /// Our bone-ID palette installed on the host model (kept alive while patched).
    own_palette: Option<Vec<u32>>,
    /// Original host palette as skeleton bone indices (for finding per-ped cached palette maps).
    pub orig_pal_u16: Vec<u16>,
    /// Installed `own_palette` as skeleton bone indices (written into each ped's cached palette map).
    pub own_pal_u16: Vec<u16>,
    /// In-place mode: (vb cpu, original vb bytes, meshlet cpu, original meshlet bytes).
    in_place_backup: Option<(usize, Vec<u8>, usize, Vec<u8>)>,
    orig_palette_ptr: usize,
    orig_matrix_count: u16,
    pub ped_ptr: usize,
    /// Components that host the mesh (multi-part installs); every other component is hidden.
    pub hosts: Vec<usize>,
    pub host_comp_idx: usize,
    pub host_drw: usize,
    pub host_sgs: Vec<usize>,
    comp_guard: PedComponentGuard,
    saved_lods: Vec<SavedCompLods>,
    model: usize,
    orig_model_geom_count: u16,
    saved_vb: SavedVbFull,
    meshlet_data: usize,
    orig_md_buf: usize,
    orig_md_header: u64,
    #[allow(dead_code)]
    new_vb_sga_buf: usize,
    #[allow(dead_code)]
    new_md_sga_buf: usize,
    pending_tex: Option<RuntimeTexture>,
    /// Flat normal map and neutral specular map replacing the host's (skin/cloth detail).
    pending_aux: [Option<RuntimeTexture>; 2],
    tex_bound: bool,
    tex_backup: ShaderTextureBackup,
    /// Skin colour views (texture, view record, original 32 bytes) that show our texture.
    view_swaps: Vec<(usize, usize, [u8; VIEW_LEN])>,
    /// Jason's own detail textures pointed at the game's flat defaults: (texture, view, old, new).
    neutral_swaps: Vec<(usize, usize, [u8; VIEW_LEN], [u8; VIEW_LEN])>,
    /// Our texture's view record bytes.
    our_view: Option<[u8; VIEW_LEN]>,
    /// Times [`keep_hidden`](Self::keep_hidden) found the original shown again.
    reasserts: u32,
    /// The ped entity (its outfit rows name the textures each piece is really drawn with).
    entity: usize,
}

/// The rows of what `entity` (a ped) wears: entity+0x28 -> D; D+0x300 and D+0x5C0 each point at
/// a list whose rows (0x80 bytes, from +0x68) begin with eight bytes of ones; +0x18 is the
/// piece's colour picture (appearance_menu research notes).
pub fn outfit_rows(entity: usize) -> Vec<usize> {
    let ok = |a: usize, n: usize| plausible(a) && crate::native_vehicle::is_readable(a, n);
    let mut out = Vec::new();
    if !ok(entity, 0x30) {
        return out;
    }
    let d = unsafe { rd::<usize>(entity + 0x28) };
    if !ok(d, 0x5C8) {
        return out;
    }
    for list in [0x300usize, 0x5C0] {
        let first = unsafe { rd::<usize>(d + list) };
        if !plausible(first) {
            continue;
        }
        for k in 0..64 {
            let row = first + 0x68 + 0x80 * k;
            if !ok(row, 0x80) || unsafe { rd::<u64>(row) } != u64::MAX || unsafe { rd::<u64>(row + 0x18) } == 0 {
                break;
            }
            out.push(row);
        }
    }
    out
}

/// The texture a streamed handle (bit 63 set) names: its bytes 6-7 are the texture's number in
/// the game's list of streamed textures (16-byte entries).
pub fn streamed_texture(handle: u64) -> Option<usize> {
    const STREAMED_LIST: u32 = 0x09C3_E108;
    let ok = |a: usize, n: usize| plausible(a) && crate::native_vehicle::is_readable(a, n);
    if handle >> 63 == 0 {
        return None;
    }
    let at = (handle & !(1u64 << 63)) as usize;
    let list_at = game_addr(STREAMED_LIST);
    if !ok(at, 8) || !ok(list_at, 8) {
        return None;
    }
    let number = unsafe { rd::<u16>(at + 6) } as usize;
    let list = unsafe { rd::<usize>(list_at) };
    if number == 0 || !plausible(list) {
        return None;
    }
    let entry = list + number * 16;
    if !ok(entry, 8) {
        return None;
    }
    let tex = unsafe { rd::<usize>(entry) };
    ok(tex, 0x80).then_some(tex)
}

/// A texture view record as the GPU reads it ("vVIE", 32 bytes).
pub const VIEW_LEN: usize = 32;
/// Skin and outfit shaders take their colour from this texture variable; `DiffuseTex` there only
/// holds a placeholder (appearance_menu research notes).
pub const HASH_MATERIAL_COLOR: u32 = 0xCDB6_A6B5;

/// The view record behind `p`: `p` itself if it is one, else `p` as a texture object
/// (link at +0x50: link+8 = texture, link+0x18 = view) or as a link. Returns (texture, view).
pub fn view_record(p: usize) -> Option<(usize, usize)> {
    let ok = |a: usize, n: usize| plausible(a) && crate::native_vehicle::is_readable(a, n);
    let is_view = |a: usize| ok(a, VIEW_LEN) && unsafe { rd::<[u8; 4]>(a) } == *b"vVIE";
    if !ok(p, 0x80) {
        return None;
    }
    if is_view(p) {
        return Some((0, p));
    }
    // A texture object.
    let link = p + 0x50;
    if ok(link, 0x20) && unsafe { rd::<usize>(link + 8) } == p {
        let v = unsafe { rd::<usize>(link + 0x18) };
        if is_view(v) {
            return Some((p, v));
        }
    }
    // A link.
    let t = unsafe { rd::<usize>(p + 8) };
    let v = unsafe { rd::<usize>(p + 0x18) };
    if ok(t, 0x80) && t + 0x50 == p && is_view(v) {
        return Some((t, v));
    }
    None
}

/// Offset of the `u32` bone-ID palette pointer in `grmModel` (sorted ascending, length
/// `MODEL_MATRIX_COUNT`); skinned vertex indices index into this palette.
pub const MODEL_BONE_PALETTE: usize = 0x28;

/// Returns the palette (bone IDs) of `model`.
pub fn model_palette(model: usize) -> Vec<u32> {
    let (Some(pal), Some(cnt)) = (rd_chk::<usize>(model + MODEL_BONE_PALETTE), rd_chk::<u16>(model + nm::MODEL_MATRIX_COUNT)) else {
        return Vec::new();
    };
    let cnt = cnt as usize;
    if !plausible(pal) || cnt == 0 || cnt > 1024 || !crate::native_vehicle::is_readable(pal, cnt * 4) {
        return Vec::new();
    }
    (0..cnt).map(|k| unsafe { rd::<u32>(pal + k * 4) }).collect()
}

/// Returns the bone-palette length of `drw`'s first LOD0 model (0 if unreadable).
pub fn drawable_palette_len(drw: usize) -> usize {
    // Checked reads: called on drawables that may have streamed out (freed) since the scan.
    let Some(lod0) = rd_chk::<usize>(drw + nm::DRAWABLE_LODS) else { return 0 };
    let Some(models) = rd_chk::<usize>(lod0 + nm::LOD_MODELS) else { return 0 };
    let Some(model) = rd_chk::<usize>(models) else { return 0 };
    let (Some(pal), Some(cnt)) = (rd_chk::<usize>(model + MODEL_BONE_PALETTE), rd_chk::<u16>(model + nm::MODEL_MATRIX_COUNT)) else {
        return 0;
    };
    let cnt = cnt as usize;
    if !plausible(pal) || cnt > 1024 {
        return 0;
    }
    cnt
}

/// Index of `bone_id` in `model`'s bone palette.
pub fn model_palette_index(model: usize, bone_id: u32) -> Option<usize> {
    model_palette(model).iter().position(|&b| b == bone_id)
}

/// Constant per-vertex visibility region written into our meshlet header (toml `native_region`;
/// `u32::MAX` = per-vertex from the first bone index, like the game's own meshes).
pub static NATIVE_REGION: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

/// Test: keep the host's original meshlet buffer and header (toml `native_skip_md`).
pub static NATIVE_SKIP_MD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Hide the draw handler's own drawable (`dh + DH_DRAWABLE`) during swaps (toml `native_hide_direct`).
pub static NATIVE_HIDE_DIRECT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Forces the host component index (toml `native_host`).
pub static NATIVE_HOST: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

/// Test: forces every vertex's palette index (toml `native_force_index`).
pub static NATIVE_FORCE_INDEX: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

/// Render-data drawable paths hidden during swaps (toml `native_hide_drawables =
/// "0x150,0x158,0xa0+0xa8"`); unused slots are `(usize::MAX, _)`.
/// Why the last native swap install did not happen (empty after a success).
static LAST_INSTALL_NOTE: viper_rt::sys::Mutex<String> = viper_rt::sys::Mutex::new(String::new());

/// Why the last [`NativePedMeshSwap::install_multi`] / [`NativePedMeshSwap::install`] returned
/// `None`, or what it had to change to fit (empty when it went in unchanged).
pub fn last_install_note() -> String {
    LAST_INSTALL_NOTE.lock().clone()
}

fn set_install_note(note: String) {
    crate::log!("native_mesh: {note}");
    *LAST_INSTALL_NOTE.lock() = note;
}

/// Room in a host geometry's existing buffers: (vertex buffer bytes, meshlet buffer bytes,
/// meshlet buffer CPU pointer).
fn host_buffer_room(vcl: usize, gd: &GeometryDesc) -> (usize, usize, usize) {
    let n0 = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
    let mut vb_len = 128usize;
    for ch in 0..52usize {
        if (gd.attr_mask & (1u64 << ch)) != 0 {
            let off = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4) } as usize;
            let st = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + ch) } as usize;
            vb_len = vb_len.max(off + st * n0);
        }
    }
    let md_cpu = unsafe { rd::<usize>(gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) };
    let md_len = unsafe { rd::<u32>(gd.meshlet_buf + nm::SGA_BUF_ELEM_COUNT) } as usize * 4;
    (vb_len, md_len, md_cpu)
}

/// Vertex buffer bytes one vertex takes in `tpl`'s layout.
fn vb_bytes_per_vertex(tpl: &SoaTemplate) -> f32 {
    let built = |n: usize| {
        let vs: Vec<[f32; 3]> = (0..n).map(|i| [i as f32 * 0.001, 0.0, 0.0]).collect();
        build_native_vb(
            tpl,
            &vs,
            &alloc::vec![[0.0, 0.0, 1.0]; n],
            &alloc::vec![[0.0, 0.0]; n],
            &alloc::vec![[255; 4]; n],
            &alloc::vec![[0; 4]; n],
            &alloc::vec![[1.0, 0.0, 0.0, 0.0]; n],
        )
        .map(|b| b.bytes.len())
    };
    match (built(256), built(512)) {
        (Some(a), Some(b)) if b > a => (b - a) as f32 / 256.0,
        _ => 100.0,
    }
}

/// Palette cost from which a host's bones are unrelated to a joint (no ancestor or descendant of
/// its bone): vertices put there would follow some other bone.
const UNRELATED_COST: f32 = 50.0;

/// Splits triangle groups (`groups`: triangles per group, `group_cost[g][h]`: worst palette cost
/// of group `g` on host `h`) over hosts with triangle `budget`s. The groups with the fewest
/// related hosts (cost below [`UNRELATED_COST`]) go first, bigger ones first among equals. A
/// group goes whole to its cheapest related host with room, else is split over its related hosts
/// (cheapest first), and only what they can't hold spills to unrelated ones. Returns the host of
/// each triangle, or `None` if they don't fit at all.
fn assign_groups(groups: &[Vec<usize>], group_cost: &[Vec<f32>], budget: &[usize], tri_count: usize) -> Option<Vec<usize>> {
    let hosts = budget.len();
    let mut left: Vec<usize> = budget.to_vec();
    let mut tri_host = alloc::vec![usize::MAX; tri_count];
    let related = |g: usize, h: usize| budget[h] > 0 && group_cost[g][h] < UNRELATED_COST;
    let mut order: Vec<usize> = (0..groups.len()).collect();
    order.sort_by_key(|&g| ((0..hosts).filter(|&h| related(g, h)).count(), usize::MAX - groups[g].len()));
    for g in order {
        let tris = &groups[g];
        let mut by_cost: Vec<usize> = (0..hosts).filter(|&h| budget[h] > 0).collect();
        by_cost.sort_by(|&a, &b| {
            group_cost[g][a]
                .partial_cmp(&group_cost[g][b])
                .unwrap_or(core::cmp::Ordering::Equal)
                .then(left[b].cmp(&left[a]))
        });
        let good: Vec<usize> = by_cost.iter().copied().filter(|&h| related(g, h)).collect();
        let plan: Vec<usize> = match good.iter().copied().find(|&h| left[h] >= tris.len()) {
            Some(h) => alloc::vec![h],
            None => good.iter().copied().chain(by_cost.iter().copied().filter(|h| !good.contains(h))).collect(),
        };
        let mut i = 0;
        for h in plan {
            while i < tris.len() && left[h] > 0 {
                tri_host[tris[i]] = h;
                left[h] -= 1;
                i += 1;
            }
        }
        if i < tris.len() {
            return None;
        }
    }
    Some(tri_host)
}

pub static NATIVE_HIDE_PATHS: PathSlot = PathSlot::new();
/// Which outfit detail level [`NativePedMeshSwap::install_multi`] patches: the offset of the
/// drawable in a component entry (`COMP_DRW_HD`, `COMP_DRW_MID` or `COMP_DRW_LOW`).
/// Write vertex colours into channel 25 of MID installs (diagnostic).
pub static NATIVE_MID_CH25: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub static NATIVE_COMP_SLOT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(nm::COMP_DRW_HD);

/// A tiny lock-free holder for up to 8 render-data paths.
pub struct PathSlot(core::sync::atomic::AtomicUsize, core::cell::UnsafeCell<[(usize, usize); 8]>);
unsafe impl Sync for PathSlot {}
impl PathSlot {
    pub const fn new() -> Self {
        Self(core::sync::atomic::AtomicUsize::new(0), core::cell::UnsafeCell::new([(usize::MAX, usize::MAX); 8]))
    }
    /// Replaces the paths (called from the mod's frame thread only).
    pub fn set(&self, paths: &[(usize, usize)]) {
        let mut v = [(usize::MAX, usize::MAX); 8];
        for (i, p) in paths.iter().take(8).enumerate() {
            v[i] = *p;
        }
        unsafe { *self.1.get() = v };
        self.0.store(paths.len().min(8), core::sync::atomic::Ordering::Release);
    }
    pub fn lock_or_default(&self) -> &[(usize, usize); 8] {
        unsafe { &*self.1.get() }
    }
}

/// Bit mask of components whose geometries are silenced during swaps (toml `native_kill_comps`).
pub static NATIVE_KILL_MASK: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Outfit part that carries both arms whole (toml `native_arm_comp`); default: the part where forearms and hands are exact.
pub static NATIVE_ARM_COMP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);
/// Parts (bit per outfit index) whose unused palette slots carry the exact bones its joints lack (toml `native_spare_slots`).
pub static NATIVE_SPARE_SLOTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Pre-move vertices on fitted face-part slots by old rest * new rest^-1 (toml `native_slot_fix`).
pub static NATIVE_SLOT_FIX: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// The inverse pre-move (new * old^-1; toml `native_slot_fix_inv`).
pub static NATIVE_SLOT_FIX_INV: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Every part picks spare slots by the old bone's rest pose, like the face part (toml `native_fit_all`).
/// toml `native_spare_rest`: unfitted spare slots also get their rest-pose fix.
pub static NATIVE_SPARE_REST: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// toml `native_keep_palette`: re-assert the exact-bone palettes every keep-hidden pass.
pub static NATIVE_KEEP_PALETTE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static PALETTE_REASSERTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static NATIVE_FIT_ALL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Spare slots taken from the start of the palette instead of the end (toml `native_spare_low`).
pub static NATIVE_SPARE_LOW: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Face part slots chosen by nearest old rest pose (toml `native_face_fit`).
pub static NATIVE_FACE_FIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Exact neck/shoulder bones (spare slots) on the face part only (toml `native_spare_face`).
pub static NATIVE_SPARE_FACE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Which colour samplers get our view (bit 0 material colour, 1 0x12F4EBEB, 2 0x0814A7FC;
/// toml `native_color_mask`).
pub static NATIVE_COLOR_MASK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(7);
/// Shared detail samplers bound to the flat map per shader (bit 0 0x0CD27763, bit 1 0x7C0055B9;
/// toml `native_flat`).
pub static NATIVE_FLAT_MASK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Re-pose the mesh into the game's rest pose before skinning (toml `native_repose`).
pub static NATIVE_REPOSE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
fn libm_acos(x: f32) -> f32 {
    // acos via atan2(sqrt(1-x^2), x)
    let s = glb::sqrt_f32((1.0 - x * x).max(0.0));
    let mut a = (s / x.abs().max(1e-6)).min(1e6);
    // atan for a >= 0
    let inv = a > 1.0;
    if inv {
        a = 1.0 / a;
    }
    let t = a * (0.999866 + a * a * (-0.3302995 + a * a * (0.180141 + a * a * (-0.085133 + a * a * 0.0208351))));
    let t = if inv { core::f32::consts::FRAC_PI_2 - t } else { t };
    if x < 0.0 { core::f32::consts::PI - t } else { t }
}
/// Spare slots for every joint, arms and hands too (toml `native_spare_all`).
pub static NATIVE_SPARE_ALL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Parts (bit per outfit index) used only when nothing else has room (toml `native_avoid`).
pub static NATIVE_AVOID_MASK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// What channel 31 (float2, only on the head part) gets: 0 our UVs, 1 zeros, 2 ones, 3 halves, 4 (0,1). toml `native_ch31`.
pub static NATIVE_CH31_MODE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Outfit part that carries the face (and, with `native_head_all_body`, the whole head); toml `native_face_comp`.
pub static NATIVE_FACE_COMP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);
/// The whole head (hair too) on the body part, not just the face (toml `native_head_all_body`).
pub static NATIVE_HEAD_ALL_BODY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Move vertices on a re-pointed slot by the old bone's rest offset (toml `native_slot_shift`).
pub static NATIVE_SLOT_SHIFT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Face part: follow the head part's own head bone when its palette has it (toml `native_face_same_bone`).
pub static NATIVE_FACE_SAME_BONE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// Multi-part: helper-bone palette slots point at the real bones (toml `native_helper_slots`).
pub static NATIVE_HELPER_SLOTS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// Multi-part: forearm weights shared with the hand when no part has the forearm bone (toml `native_forearm_blend`).
pub static NATIVE_FOREARM_BLEND: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// Multi-part: every host palette gets the exact bones our joints need (toml `native_exact_bones`).
pub static NATIVE_EXACT_BONES: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Multi-part: each vertex follows its joints' offset to the game's bones (toml `native_retarget`).
pub static NATIVE_RETARGET: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Multi-part: only arm, hand and finger joints follow their offset to the game's bones; other
/// joints count as zero offset, so shoulders blend smoothly (toml `native_retarget_arms`).
pub static NATIVE_RETARGET_ARMS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Multi-part baked textures are linearised (sRGB -> linear) before upload (toml `native_linear_tex`).
pub static NATIVE_LINEAR_TEX: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
const SRGB_TO_LINEAR: [u8; 256] = [0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 8, 8, 8, 8, 9, 9, 9, 10, 10, 10, 11, 11, 12, 12, 12, 13, 13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 17, 18, 18, 19, 19, 20, 20, 21, 22, 22, 23, 23, 24, 24, 25, 25, 26, 27, 27, 28, 29, 29, 30, 30, 31, 32, 32, 33, 34, 35, 35, 36, 37, 37, 38, 39, 40, 41, 41, 42, 43, 44, 45, 45, 46, 47, 48, 49, 50, 51, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 76, 77, 78, 79, 80, 81, 82, 84, 85, 86, 87, 88, 90, 91, 92, 93, 95, 96, 97, 99, 100, 101, 103, 104, 105, 107, 108, 109, 111, 112, 114, 115, 116, 118, 119, 121, 122, 124, 125, 127, 128, 130, 131, 133, 134, 136, 138, 139, 141, 142, 144, 146, 147, 149, 151, 152, 154, 156, 157, 159, 161, 163, 164, 166, 168, 170, 171, 173, 175, 177, 179, 181, 183, 184, 186, 188, 190, 192, 194, 196, 198, 200, 202, 204, 206, 208, 210, 212, 214, 216, 218, 220, 222, 224, 226, 229, 231, 233, 235, 237, 239, 242, 244, 246, 248, 250, 253, 255];
/// Bits 0-2: Jason's detail textures 0x50786037 / 0xF7589342 / 0x7190CD19 shown as the flat
/// default bump texture (toml `native_neutral`).
pub static NATIVE_NEUTRAL_MASK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0b111);
/// Bits 0-3: 0x0814A7FC / 0x50786037 / 0xF7589342 / 0x7190CD19. A host shader whose slot holds a
/// texture whose view we swapped to show our colour (e.g. a drawable's default group binding the
/// skin colour map there as a placeholder) has that slot's texture rebound to the flat map, so the
/// colour atlas is not sampled as normal / detail data (toml `native_shared_detail_flat`; 0 = off).
pub static NATIVE_SHARED_DETAIL_FLAT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Lower parts 12/13 (toml `native_lower_mirror`): 0 off, 1 log which channel each shader input
/// slot reads (torso vs part), 2 also point every slot at the channel the torso reads there.
pub static NATIVE_LOWER_MIRROR: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Keep the lower parts' drawables on the torso's shader group (toml `native_sticky_link`). Off,
/// the first moment the component entries look reset puts them back on their own cloth shader
/// for good.
/// toml `native_link_instance`: link the lower drawables to the torso's instance shader group.
pub static NATIVE_LINK_INSTANCE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub static NATIVE_STICKY_LINK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static STICKY_RELINKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Lower parts 12/13 (toml `native_lower_fill`, a bit per channel number, e.g. 2^17+2^25+2^26):
/// colour-format channels filled with the torso's commonest value instead of the original
/// character's leftover per-vertex data. 0 = off (values are still logged).
pub static NATIVE_LOWER_FILL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// Multi-part: the head (but its eyes) goes on a body part (toml `native_head_on_body`).
pub static NATIVE_HEAD_ON_BODY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// Bit mask of components allowed as multi-part hosts (toml `native_hosts = "7,6"`; 0 = any).
pub static NATIVE_HOSTS_MASK: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Use the multi-part install (toml `native_multi`, default on).
pub static NATIVE_MULTI: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Extra shader texture variables (toml `native_extra_tex`, comma list of hashes) that get the
/// model's colour texture too: skin shaders sample detail layers (stubble, body hair) through
/// other variables, which would otherwise keep the original character's maps.
pub static NATIVE_EXTRA_TEX: [core::sync::atomic::AtomicU32; 16] = [const { core::sync::atomic::AtomicU32::new(0) }; 16];

/// Logs every texture variable of every shader in `sg` (name hash, semantic hash, slot).
pub fn log_group_textures(tag: &str, sg: usize) {
    if !plausible(sg) {
        return;
    }
    let sh_arr = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
    let sh_cnt = (unsafe { rd::<u16>(sg + nm::SG_COUNT) } as usize).min(MAX_GROUP_SHADERS);
    if !plausible(sh_arr) {
        return;
    }
    for si in 0..sh_cnt {
        let sh = unsafe { rd::<usize>(sh_arr + si * 8) };
        if !plausible(sh) {
            continue;
        }
        let tpl = unsafe { rd::<usize>(sh + nm::SHADER_TEMPLATE) };
        let eff = if plausible(tpl) { unsafe { rd::<usize>(tpl) } } else { 0 };
        if !plausible(eff) {
            continue;
        }
        let lcnt = unsafe { rd::<u8>(eff + nm::EFFECT_LOCAL_COUNT) } as usize;
        let locals = unsafe { rd::<usize>(eff + nm::EFFECT_LOCALS) };
        if !plausible(locals) {
            continue;
        }
        let mut line = String::new();
        let data = unsafe { rd::<usize>(sh + nm::SHADER_DATA) };
        for li in 0..lcnt {
            let lp = locals + li * 16;
            if unsafe { rd::<u8>(lp + 12) } == VAR_TYPE_TEXTURE {
                let name = unsafe { rd::<u32>(lp) };
                line.push_str(&alloc::format!(" {:08x}/{:08x}", name, unsafe { rd::<u32>(lp + 4) }));
                if si == 0 && plausible(data) {
                    let slot = unsafe { rd::<u16>(lp + 8) };
                    let view = instance_get_texture_view(data, slot);
                    let mut words = String::new();
                    if crate::native_vehicle::is_readable(view, 0x80) {
                        for k in 0..32 {
                            words.push_str(&alloc::format!(" {:08x}", unsafe { rd::<u32>(view + k * 4) }));
                        }
                        // The view's first pointer-sized fields that point at readable memory: the
                        // texture object behind it, dumped too.
                        for k in 0..8 {
                            let p = unsafe { rd::<usize>(view + k * 8) };
                            if plausible(p) && crate::native_vehicle::is_readable(p, 0x80) {
                                words.push_str(&alloc::format!(" | +{:#x}->{p:#x}:", k * 8));
                                for j in 0..32 {
                                    words.push_str(&alloc::format!(" {:08x}", unsafe { rd::<u32>(p + j * 4) }));
                                }
                            }
                        }
                    }
                    crate::log!("native_mesh: texview {tag} eff={eff:#x} {name:08x} slot={slot} view={view:#x}:{words}");
                }
            }
        }
        crate::log!("native_mesh: tex {tag} sg={sg:#x} shader[{si}] eff={eff:#x}:{line}");
    }
}

/// Minimal native swap (toml `native_minimal`): only the buffers are written; no texture binding,
/// LOD repointing or geometry-count change.
pub static NATIVE_MINIMAL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Whether native swaps hide the ped's other components (toml `native_hide_others`, default on).
pub static NATIVE_HIDE_OTHERS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Whether native swaps overwrite the host's existing buffers in place (toml
/// `native_in_place`, default on) instead of allocating new ones.
pub static NATIVE_IN_PLACE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Whether native swaps install their own bone palette on the host model (toml
/// `native_own_palette`, default on).
pub static NATIVE_OWN_PALETTE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Reverses the automatic triangle-winding choice of native swaps (toml `native_flip_winding`).
pub static NATIVE_FLIP_WINDING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Picks the host component whose model palette best covers `targets` (skeleton bones of the
/// `.glb` joints), among components with a real skinned, meshlet-backed geometry. Returns
/// `(comp_idx, drw, model, geom, shader_groups, joint -> palette index)`.
fn choose_host_component(
    dh: usize,
    skel: usize,
    targets: &[Option<usize>],
    parents: &[Option<usize>],
    binds: &[Option<[f32; 3]>],
) -> Option<(usize, usize, usize, usize, Vec<usize>, Vec<u16>)> {
    let rd_ptr = *render_data_ptrs(dh).first()?;
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if comp_count == 0 || !plausible(entries_ptr) {
        return None;
    }
    let mut best: Option<(f32, usize, usize, usize, usize, Vec<usize>, Vec<u16>)> = None;
    for i in 0..comp_count {
        let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
        let drw = unsafe { rd::<usize>(entry + nm::COMP_DRW_HD) };
        if !plausible(drw) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        if !plausible(lod0) {
            continue;
        }
        let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
        if !plausible(models) || unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) } == 0 {
            continue;
        }
        let model = unsafe { rd::<usize>(models) };
        let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
        if !plausible(model) || !plausible(geoms) {
            continue;
        }
        let geom = unsafe { rd::<usize>(geoms) };
        let Some(gd) = inspect_geometry(geom) else { continue };
        if !gd.has_meshlets() || !plausible(gd.vb) || !plausible(gd.vdecl) {
            continue;
        }
        let need = (1u64 << 0) | (1u64 << 16) | (1u64 << 20);
        if (gd.attr_mask & need) != need {
            continue;
        }
        let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
        if !plausible(vcl) {
            continue;
        }
        let vcount = unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10;
        let st20 = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + 20) };
        let pos_stride = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES) };
        if vcount < 1000 || pos_stride != 8 || (st20 != 16 && st20 != 4) {
            continue;
        }
        let pal = model_palette(model);
        if pal.is_empty() || (st20 == 4 && pal.len() > 256) {
            continue;
        }
        let (map, cost) = map_to_palette(skel, &pal, targets, parents, binds);
        {
            // Per-joint cost (debug): how well this palette covers each target bone.
            let mut line = String::new();
            for (j, t) in targets.iter().enumerate() {
                let (_, c) = map_to_palette(skel, &pal, core::slice::from_ref(t), parents, binds);
                let _ = core::fmt::Write::write_fmt(&mut line, format_args!("{j}:{c:.1} "));
            }
            crate::dlog!("native_mesh: joint costs comp[{i}] {line}");
        }
        let exact: Vec<usize> = targets
            .iter()
            .enumerate()
            .filter(|(_, t)| t.is_some_and(|t| pal.iter().any(|&id| skeleton_bone_index(skel, id) == Some(t as i32))))
            .map(|(j, _)| j)
            .collect();
        crate::dlog!("native_mesh: host candidate comp[{i}] verts={vcount} palette={} st20={st20} cost={cost:.2} exact_joints={exact:?}", pal.len());
        let forced = NATIVE_HOST.load(core::sync::atomic::Ordering::Relaxed);
        let cost = if forced != u32::MAX { if i as u32 == forced { -1.0 } else { cost + 1.0e6 } } else { cost };
        if best.as_ref().is_none_or(|b| cost < b.0) {
            let mut sgs = Vec::new();
            for sg_off in [nm::COMP_SG_HD, nm::COMP_SG_MID, nm::COMP_SG_LOW] {
                let sgp = unsafe { rd::<usize>(entry + sg_off) };
                if plausible(sgp) && !sgs.contains(&sgp) {
                    sgs.push(sgp);
                }
            }
            let drw_sg = unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) };
            if plausible(drw_sg) && !sgs.contains(&drw_sg) {
                sgs.push(drw_sg);
            }
            best = Some((cost, i, drw, model, geom, sgs, map));
        }
    }
    best.map(|(_, i, drw, model, geom, sgs, map)| (i, drw, model, geom, sgs, map))
}

/// Picks the best host component `(comp_idx, drw, model, geom)` on `dh` for native `.glb`
/// swapping, preferring an active HD skinned component with `DiffuseTex` + `ch20` (`stride=16`).
fn find_best_host_component(dh: usize) -> Option<(usize, usize, usize, usize, Vec<usize>)> {
    let rds = render_data_ptrs(dh);
    let rd_ptr = *rds.first()?;
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if comp_count == 0 || !plausible(entries_ptr) {
        return None;
    }

    let mut best: Option<(i32, usize, usize, usize, usize, Vec<usize>)> = None;

    for i in 0..comp_count {
        let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
        let drw_hd = unsafe { rd::<usize>(entry + nm::COMP_DRW_HD) };
        let drw_mid = unsafe { rd::<usize>(entry + nm::COMP_DRW_MID) };
        let drw_low = unsafe { rd::<usize>(entry + nm::COMP_DRW_LOW) };
        let drw = if plausible(drw_hd) {
            drw_hd
        } else if plausible(drw_mid) {
            drw_mid
        } else if plausible(drw_low) {
            drw_low
        } else {
            continue;
        };

        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        if !plausible(lod0) {
            continue;
        }
        let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
        let mcnt = unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) };
        if !plausible(models) || mcnt == 0 {
            continue;
        }
        let model = unsafe { rd::<usize>(models) };
        if !plausible(model) {
            continue;
        }
        let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
        let gcnt = unsafe { rd::<u16>(model + nm::MODEL_GEOM_COUNT) };
        if !plausible(geoms) || gcnt == 0 {
            continue;
        }
        let geom = unsafe { rd::<usize>(geoms) };
        let Some(gd) = inspect_geometry(geom) else {
            continue;
        };
        if !gd.has_meshlets() || !plausible(gd.vb) || !plausible(gd.vdecl) {
            crate::dlog!("native_mesh: host skip comp[{i}] meshlets={} vb={:#x}", gd.meshlet_count, gd.vb);
            continue;
        }
        let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
        if !plausible(vcl) {
            continue;
        }
        // Require ch0 (pos), ch16 (weights), ch20 (bone indices).
        if (gd.attr_mask & ((1u64 << 0) | (1u64 << 16) | (1u64 << 20)))
            != ((1u64 << 0) | (1u64 << 16) | (1u64 << 20))
        {
            continue;
        }

        let mut score = 0i32;
        if plausible(drw_hd) {
            score += 40;
        }
        // Prefer the component whose bone palette covers the body (pelvis, spine, limbs, head):
        // our vertices can only reference bones present in the host model's palette.
        let cover = [
            nm::BONE_PELVIS,
            nm::BONE_SPINE3,
            nm::BONE_HEAD,
            nm::BONE_L_THIGH,
            nm::BONE_R_THIGH,
            nm::BONE_L_UPPER_ARM,
            nm::BONE_R_UPPER_ARM,
        ];
        let covered = cover.iter().filter(|&&b| model_palette_index(model, b).is_some()).count();
        score += covered as i32 * 200;
        let vcount = unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10;
        if vcount < 1000 {
            continue;
        }
        let ch20_stride = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + 20) };
        if ch20_stride == 16 {
            score += 100; // Direct u32[4] bone indices -> supports all 884 crSkeleton bones!
        } else if ch20_stride == 8 {
            score += 60;
        }
        if (gd.attr_mask & (1u64 << 24)) != 0 {
            score += 30; // Has COLOR0 vertex color channel
        }
        if (gd.attr_mask & (1u64 << 28)) != 0 {
            score += 20; // Has UV0
        }
        if gcnt == 1 {
            score += 15;
        }

        // Collect shader groups for this component and check for DiffuseTex.
        let mut sgs = Vec::new();
        for sg_off in [nm::COMP_SG_HD, nm::COMP_SG_MID, nm::COMP_SG_LOW] {
            let s = unsafe { rd::<usize>(entry + sg_off) };
            if plausible(s) && !sgs.contains(&s) {
                sgs.push(s);
            }
        }
        let drw_sg = unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) };
        if plausible(drw_sg) && !sgs.contains(&drw_sg) {
            sgs.push(drw_sg);
        }

        let mut has_diffuse = false;
        for &sg in &sgs {
            let sh_arr = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
            let sh_cnt = (unsafe { rd::<u16>(sg + nm::SG_COUNT) } as usize).min(MAX_GROUP_SHADERS);
            if plausible(sh_arr) && sh_cnt > 0 {
                let sh0 = unsafe { rd::<usize>(sh_arr) };
                if shader_var_slot(sh0, nm::HASH_DIFFUSE_TEX, VAR_TYPE_TEXTURE).is_some() {
                    has_diffuse = true;
                    break;
                }
            }
        }
        if has_diffuse {
            score += 50;
        }

        crate::dlog!("native_mesh: host candidate comp[{i}] verts={vcount} covered={covered} score={score}");
        if best.as_ref().is_none_or(|b| score > b.0) {
            best = Some((score, i, drw, model, geom, sgs));
        }
    }

    best.map(|(_, i, drw, model, geom, sgs)| (i, drw, model, geom, sgs))
}

impl NativePedMeshSwap {
    /// Installs a native RAGE9 `.glb` mesh swap onto `ped`, hiding all other outfit components,
    /// replacing the host component's SoA vertex buffer & GPU meshlet buffer with newly allocated
    /// RAGE9 `sgaBuffer`s, and queuing the `.glb`'s albedo texture for `DiffuseTex`.
    pub fn install(
        g: &Game<'_>,
        ped: &Ped<'_>,
        asset: &GlbAsset,
        tex_name: &str,
        scale: f32,
        z_offset: f32,
        baked: Option<(u32, u32, &[u8])>,
    ) -> Option<Self> {
        let ped_ptr = ped.entity().live().ok()?;
        let dh = ped_draw_handler(ped);
        let skel = ped_skeleton(ped);
        if !plausible(dh) || !plausible(skel) {
            crate::dlog!("native_mesh: install aborted (dh={dh:#x} skel={skel:#x})");
            return None;
        }

        let _ = (scale, z_offset);
        let minimal = NATIVE_MINIMAL.load(core::sync::atomic::Ordering::Relaxed);
        // Skeleton bind pose, and the .glb joints matched to skeleton bones.
        let binds = crate::bone_rig::bind_object_positions(skel);
        let parents = crate::bone_rig::skeleton_parents(skel);
        let gjoints = glb_joint_positions(asset);
        let (joint_ids, recognised) = native_joint_ids(asset, skel);
        let targets: Vec<Option<usize>> = joint_ids
            .iter()
            .map(|id| id.and_then(|id| skeleton_bone_index(skel, id)).map(|i| i as usize))
            .collect();
        let pairs: Vec<([f32; 3], [f32; 3])> = targets
            .iter()
            .enumerate()
            .filter(|(j, _)| recognised[*j])
            .filter_map(|(j, t)| Some((*gjoints.get(j)?, binds.get((*t)?).copied().flatten()?)))
            .collect();
        let Some(map) = GlbToBind::fit(&pairs) else {
            crate::dlog!("native_mesh: install aborted (only {} joints matched)", pairs.len());
            return None;
        };
        if !map.scale.is_finite() || map.scale <= 0.0 || map.err > 0.65 {
            crate::log!(
                "native_mesh: install aborted: glb->bind bad fit scale={:.4} err={:.4}m",
                map.scale, map.err
            );
            return None;
        }
        crate::log!(
            "native_mesh: glb->bind scale={:.4} axis={:?} sign={:?} t=({:.3},{:.3},{:.3}) err={:.4}m mirrors={} joints={}",
            map.scale, map.axis, map.sign, map.t[0], map.t[1], map.t[2], map.err, map.mirrors(), pairs.len()
        );

        let (host_comp_idx, host_drw, model, geom, host_sgs, mut joint_pal) =
            choose_host_component(dh, skel, &targets, &parents, &binds)?;
        // Own palette: exactly the bones our joints use, sorted like the game's palettes.
        let own_palette = if NATIVE_OWN_PALETTE.load(core::sync::atomic::Ordering::Relaxed) {
            let ids: Vec<u32> = joint_ids
                .iter()
                .map(|id| id.filter(|&id| skeleton_bone_index(skel, id).is_some()).unwrap_or(nm::BONE_PELVIS))
                .collect();
            let mut pal = ids.clone();
            pal.sort_unstable();
            pal.dedup();
            joint_pal = ids.iter().map(|id| pal.iter().position(|p| p == id).unwrap_or(0) as u16).collect();
            Some(pal)
        } else {
            None
        };
        let gd = inspect_geometry(geom)?;
        let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
        if !plausible(vcl) || !plausible(gd.meshlet_buf) {
            return None;
        }
        let tpl = unsafe { SoaTemplate::from_live(gd.vdecl, gd.vb)? };

        // Vertex-space positions/normals, per-vertex palette indices.
        let n = asset.positions.len();
        let vs: Vec<[f32; 3]> = asset.positions.iter().map(|&p| bind_to_vertex_space(map.apply(p))).collect();
        let nvs: Vec<[f32; 3]> = (0..n)
            .map(|i| bind_to_vertex_space(map.apply_dir(asset.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]))))
            .collect();
        let pidx: Vec<[u16; 4]> = (0..n)
            .map(|i| {
                let j = asset.joints.get(i).copied().unwrap_or([0; 4]);
                [0, 1, 2, 3].map(|k| joint_pal.get(j[k] as usize).copied().unwrap_or(0))
            })
            .collect();
        // Vertex colours -> palette texture: the ped shader colours from DiffuseTex, so every
        // distinct vertex colour (<= 256, 5-bit quantized) gets a texel of a 16x16 texture and the
        // vertex's UV points at that texel's centre.
        // A baked or caller-shared texture goes with the .glb's own UVs; only without one do the
        // UVs index a palette of its vertex colours.
        let palette = (baked.is_none() && !asset.colors.is_empty()).then(|| build_color_palette(&asset.colors));
        let uvs: Vec<[f32; 2]> = match palette.as_ref() {
            Some((_, slots)) => slots
                .iter()
                .map(|&k| [(k as f32 + 0.5) / 256.0, 0.5])
                .collect(),
            None => asset.uvs.clone(),
        };
        let force = NATIVE_FORCE_INDEX.load(core::sync::atomic::Ordering::Relaxed);
        let pidx: Vec<[u16; 4]> = if force != u32::MAX { alloc::vec![[force as u16; 4]; n] } else { pidx };
        // The ped shader stops at the first zero weight: sort influences by weight, descending.
        let mut pidx = pidx;
        let mut weights: Vec<[f32; 4]> = (0..n).map(|i| asset.weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0])).collect();
        for i in 0..n {
            let mut order = [0usize, 1, 2, 3];
            order.sort_by(|&a, &b| weights[i][b].partial_cmp(&weights[i][a]).unwrap_or(core::cmp::Ordering::Equal));
            let (w, p) = (weights[i], pidx[i]);
            weights[i] = order.map(|k| w[k]);
            pidx[i] = order.map(|k| p[k]);
            if weights[i][0] <= 0.0 {
                weights[i] = [1.0, 0.0, 0.0, 0.0];
            }
        }
        let built_vb = build_native_vb(&tpl, &vs, &nvs, &uvs, &asset.colors, &pidx, &weights)?;

        // Meshlets over the vertex-space mesh; winding reversed when the mapping mirrors
        // (or when `NATIVE_FLIP_WINDING` asks for the opposite).
        let flip = map.mirrors() != NATIVE_FLIP_WINDING.load(core::sync::atomic::Ordering::Relaxed);
        let mut packed = asset.clone();
        packed.positions = vs.clone();
        if flip {
            for t in packed.indices.chunks_exact_mut(3) {
                t.swap(1, 2);
            }
        }
        sort_triangles_spatially(&packed.positions, &mut packed.indices);
        let pack = NativeMeshPack::from_glb(&packed, |_| 0);
        let (mut md_words, new_md_hdr) = build_rage_meshlet_buf(&pack)?;
        // Constant per-vertex region (bits 29+30 set, id in bits 17..28) so the clothing
        // visibility mask never culls our vertices.
        let region = NATIVE_REGION.load(core::sync::atomic::Ordering::Relaxed);
        if region != u32::MAX {
            md_words[0] = (md_words[0] & !(0x7FFE_0000)) | (3 << 29) | ((region & 0xFFF) << 17);
        }
        crate::dlog!(
            "native_mesh: region={region:#x} md_w0={:#010x}",
            md_words[0]
        );
        crate::dlog!(
            "native_mesh: host comp[{host_comp_idx}] palette={:?} flip={flip} verts={n} meshlets={}",
            joint_pal,
            pack.meshlets.len()
        );

        let md_bytes = unsafe {
            core::slice::from_raw_parts(md_words.as_ptr() as *const u8, md_words.len() * 4)
        };
        // In place: overwrite the host's existing vertex and meshlet buffers (the renderer keeps
        // the GPU addresses it set up at load, so repointed buffers are never read).
        let orig_vb_cpu = gd.vb_gpu_addr;
        let orig_vb_len = {
            let n0 = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
            let mut end = 128usize;
            for ch in 0..52usize {
                if (gd.attr_mask & (1u64 << ch)) != 0 {
                    let off = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4) } as usize;
                    let st = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + ch) } as usize;
                    end = end.max(off + st * n0);
                }
            }
            end
        };
        let orig_md_cpu = unsafe { rd::<usize>(gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) };
        let orig_md_len = unsafe { rd::<u32>(gd.meshlet_buf + nm::SGA_BUF_ELEM_COUNT) } as usize * 4;
        // In place: keep the host's own channel offsets and GPU channel table (see `relayout`).
        let built_vb = if NATIVE_IN_PLACE.load(core::sync::atomic::Ordering::Relaxed) && plausible(orig_vb_cpu) {
            let orig = unsafe { core::slice::from_raw_parts(orig_vb_cpu as *const u8, orig_vb_len) };
            match tpl.relayout(&built_vb, orig) {
                Some(v) => v,
                None => {
                    crate::log!(
                        "native_mesh: install aborted: {} vertices, host comp[{host_comp_idx}] has room for {}",
                        built_vb.vert_count, tpl.orig_vert_count
                    );
                    return None;
                }
            }
        } else {
            built_vb
        };
        let in_place = NATIVE_IN_PLACE.load(core::sync::atomic::Ordering::Relaxed)
            && plausible(orig_vb_cpu)
            && plausible(orig_md_cpu)
            && built_vb.bytes.len() <= orig_vb_len
            && md_bytes.len() <= orig_md_len;
        crate::dlog!(
            "native_mesh: in_place={in_place} vb {} / {orig_vb_len} bytes, meshlets {} / {orig_md_len} bytes",
            built_vb.bytes.len(),
            md_bytes.len()
        );
        let (new_vb_sga_buf, new_md_sga_buf, in_place_backup) = if in_place {
            let vb_backup = unsafe { core::slice::from_raw_parts(orig_vb_cpu as *const u8, orig_vb_len) }.to_vec();
            let md_backup = unsafe { core::slice::from_raw_parts(orig_md_cpu as *const u8, orig_md_len) }.to_vec();
            (0usize, 0usize, Some((orig_vb_cpu, vb_backup, orig_md_cpu, md_backup)))
        } else {
            // Allocate native GPU sgaBuffers via RAGE9's sgaBuffer::Create.
            let v = unsafe { create_sga_buffer_from_template(gd.vb, &built_vb.bytes, 4)? };
            let m = unsafe { create_sga_buffer_from_template(gd.meshlet_buf, md_bytes, 4)? };
            (v, m, None)
        };

        // Hide all other ped components, keeping only our host component.
        let direct_backup = if NATIVE_HIDE_DIRECT.load(core::sync::atomic::Ordering::Relaxed) {
            let drw = unsafe { rd::<usize>(dh + nm::DH_DRAWABLE) };
            plausible(drw).then(|| {
                let orig = unsafe { rd::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS) };
                unsafe { wr::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS, [0; 4]) };
                crate::dlog!("native_mesh: hid direct drawable {drw:#x} buckets={:#x?}", orig);
                (drw, orig)
            })
        } else {
            None
        };
        let comp_guard = if NATIVE_HIDE_OTHERS.load(core::sync::atomic::Ordering::Relaxed) {
            hide_ped_components(ped, Some(host_comp_idx))?
        } else {
            PedComponentGuard { draw_handler: dh, keep_index: Some(host_comp_idx), backups: Vec::new() }
        };

        // Point MID and LOW LODs of the host component to our swapped HD drawable so zooming out
        // never reverts to the original ped mesh.
        let mut saved_lods = Vec::new();
        for rd_ptr in if minimal { Vec::new() } else { render_data_ptrs(dh) } {
            let comp_count =
                (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
            let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
            if host_comp_idx < comp_count && plausible(entries_ptr) {
                let entry_addr = entries_ptr + host_comp_idx * nm::COMP_ENTRY_STRIDE;
                unsafe {
                    let orig_drw_mid = rd::<usize>(entry_addr + nm::COMP_DRW_MID);
                    let orig_sg_mid = rd::<usize>(entry_addr + nm::COMP_SG_MID);
                    let orig_drw_low = rd::<usize>(entry_addr + nm::COMP_DRW_LOW);
                    let orig_sg_low = rd::<usize>(entry_addr + nm::COMP_SG_LOW);
                    let hd_sg = rd::<usize>(entry_addr + nm::COMP_SG_HD);
                    saved_lods.push(SavedCompLods {
                        source_list:false,private:None, torso: None, material_link: None,
                        entry_addr,
                        orig_drw_mid,
                        orig_sg_mid,
                        orig_drw_low,
                        orig_sg_low,
                    });
                    wr::<usize>(entry_addr + nm::COMP_DRW_MID, host_drw);
                    wr::<usize>(entry_addr + nm::COMP_DRW_LOW, host_drw);
                    if plausible(hd_sg) {
                        wr::<usize>(entry_addr + nm::COMP_SG_MID, hd_sg);
                        wr::<usize>(entry_addr + nm::COMP_SG_LOW, hd_sg);
                    }
                }
            }
        }

        // Save original VB + VCL + MeshletData + model->geom_count, then patch live pointers.
        let orig_model_geom_count = unsafe { rd::<u16>(model + nm::MODEL_GEOM_COUNT) };
        let palmaps = if own_palette.is_some() { find_cached_palette_maps(dh, skel, model) } else { Vec::new() };
        crate::dlog!("native_mesh: cached palette maps: {palmaps:#x?}");
        let mut palmap_backup: Vec<(usize, Vec<u16>)> = Vec::new();
        let orig_palette_ptr = unsafe { rd::<usize>(model + MODEL_BONE_PALETTE) };
        let orig_matrix_count = unsafe { rd::<u16>(model + nm::MODEL_MATRIX_COUNT) };
        let mut orig_vcl_offsets = [0u32; 52];
        unsafe {
            for ch in 0..52 {
                orig_vcl_offsets[ch] = rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4);
            }
        }
        let orig_vcl_vert_count = unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) };

        let saved_vb = unsafe {
            SavedVbFull {
                vb: gd.vb,
                vcl,
                orig_elem_count: rd::<u32>(gd.vb + nm::VB_VERT_COUNT),
                orig_cpu_ptr: rd::<usize>(gd.vb + nm::VB_GPU_ADDR),
                orig_d3d_res: rd::<usize>(gd.vb + nm::VB_D3D_RES),
                orig_view: rd::<usize>(gd.vb + nm::VB_VIEW),
                orig_gpu_va: rd::<usize>(gd.vb + nm::VB_GPU_VA),
                orig_vcl_offsets,
                orig_vcl_vert_count,
            }
        };

        let orig_md_buf = gd.meshlet_buf;
        let orig_md_header = gd.meshlet_header;

        if let Some((vbp, _, mdp, _)) = in_place_backup.as_ref() {
            unsafe {
                core::ptr::copy_nonoverlapping(built_vb.bytes.as_ptr(), *vbp as *mut u8, built_vb.bytes.len());
                if !NATIVE_SKIP_MD.load(core::sync::atomic::Ordering::Relaxed) {
                    core::ptr::copy_nonoverlapping(md_bytes.as_ptr(), *mdp as *mut u8, md_bytes.len());
                }
            }
        }
        unsafe {
            // Patch VB fields from newly allocated sgaBuffer
            if !in_place {
            let new_elem_count = rd::<u32>(new_vb_sga_buf + nm::SGA_BUF_ELEM_COUNT);
            let new_cpu_ptr = rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_CPU_PTR);
            let new_d3d_res = rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_D3D_RES);
            let new_view = rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_VIEW);
            let new_gpu_va = rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_GPU_ADDR);

            wr::<u32>(gd.vb + nm::VB_VERT_COUNT, new_elem_count);
            wr::<usize>(gd.vb + nm::VB_GPU_ADDR, new_cpu_ptr);
            wr::<usize>(gd.vb + nm::VB_D3D_RES, new_d3d_res);
            wr::<usize>(gd.vb + nm::VB_VIEW, new_view);
            wr::<usize>(gd.vb + nm::VB_GPU_VA, new_gpu_va);
            }

            // Patch VCL channel offsets and vertex count (preserving low 10 flag bits)
            for ch in 0..52 {
                if built_vb.channel_offsets[ch] != 0 {
                    wr::<u32>(vcl + nm::VCL_OFFSETS + ch * 4, built_vb.channel_offsets[ch]);
                }
            }
            let vcl_low10 = orig_vcl_vert_count & 0x3FF;
            wr::<u32>(vcl + nm::VCL_VERT_COUNT, (built_vb.vert_count << 10) | vcl_low10);

            // Patch MeshletData buffer pointer + header
            if !in_place {
                wr::<usize>(gd.meshlet_data + nm::MD_BUFFER, new_md_sga_buf);
            }
            if !NATIVE_SKIP_MD.load(core::sync::atomic::Ordering::Relaxed) {
                wr::<u64>(gd.meshlet_data + nm::MD_HEADER, new_md_hdr);
            }

            // Install our bone palette, and rewrite the game's cached palette -> bone maps.
            if let Some(pal) = own_palette.as_ref() {
                for &m in &palmaps {
                    let orig: Vec<u16> = (0..pal.len()).map(|k| rd::<u16>(m + k * 2)).collect();
                    for (k, &id) in pal.iter().enumerate() {
                        let bi = skeleton_bone_index(skel, id).unwrap_or(0) as u16;
                        wr::<u16>(m + k * 2, bi);
                    }
                    palmap_backup.push((m, orig));
                }
                wr::<usize>(model + MODEL_BONE_PALETTE, pal.as_ptr() as usize);
                wr::<u16>(model + nm::MODEL_MATRIX_COUNT, pal.len() as u16);
            }

            // Render only geom[0] on the host component
            if orig_model_geom_count > 1 && !minimal {
                wr::<u16>(model + nm::MODEL_GEOM_COUNT, 1);
            }
        }

        // Queue albedo texture (solid 4x4 base_color_factor RGBA if no embedded image).
        let bc = asset
            .materials
            .first()
            .map(|m| m.base_color_factor)
            .unwrap_or([1.0, 1.0, 1.0, 1.0]);
        let rgba = [
            (clamp01(bc[0]) * 255.0 + 0.5) as u8,
            (clamp01(bc[1]) * 255.0 + 0.5) as u8,
            (clamp01(bc[2]) * 255.0 + 0.5) as u8,
            (clamp01(bc[3]) * 255.0 + 0.5) as u8,
        ];
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..16 {
            pixels.extend_from_slice(&rgba);
        }
        let solid = |name: &str, px: [u8; 4]| -> Option<RuntimeTexture> {
            let mut v = Vec::with_capacity(64);
            for _ in 0..16 {
                v.extend_from_slice(&px);
            }
            g.create_texture(name, 4, 4, &v).ok()
        };
        let pending_aux = if minimal {
            [None, None]
        } else {
            [
                solid(&alloc::format!("{tex_name}_n"), [128, 128, 255, 255]),
                solid(&alloc::format!("{tex_name}_s"), [40, 40, 40, 255]),
            ]
        };
        let pending_tex = if minimal {
            None
        } else if let Some((w, h, px)) = baked {
            g.create_texture(tex_name, w, h, px).ok()
        } else if let Some((pal, _)) = palette.as_ref() {
            let mut px = Vec::with_capacity(256 * 2 * 4);
            for _row in 0..2 {
                for k in 0..256 {
                    px.extend_from_slice(&pal.get(k).copied().unwrap_or(rgba));
                }
            }
            g.create_texture(tex_name, 256, 2, &px).ok()
        } else {
            g.create_texture(tex_name, 4, 4, &pixels).ok()
        };

        crate::dlog!(
            "native_mesh: SWAP INSTALLED ped={ped_ptr:#x} comp[{host_comp_idx}] drw={host_drw:#x} verts={} meshlets={} vb_bytes={} md_words={} new_vb={new_vb_sga_buf:#x} new_md={new_md_sga_buf:#x}",
            built_vb.vert_count,
            pack.meshlets.len(),
            built_vb.bytes.len(),
            md_words.len(),
        );

        Some(Self {
            hidden_drawables: Vec::new(),
            killed: Vec::new(),
            parts: Vec::new(),
            remaps:Vec::new(),
            ped_ptr,
            hosts: alloc::vec![host_comp_idx],
            host_comp_idx,
            host_drw,
            host_sgs,
            comp_guard,
            saved_lods,
            model,
            orig_model_geom_count,
            own_palette,
            orig_pal_u16: Vec::new(),
            own_pal_u16: Vec::new(),
            palmap_backup,
            exact_restore: Vec::new(),
            exact_keep: (Vec::new(), Vec::new()),
            direct_backup,
            in_place_backup,
            orig_palette_ptr,
            orig_matrix_count,
            saved_vb,
            meshlet_data: gd.meshlet_data,
            orig_md_buf,
            orig_md_header,
            new_vb_sga_buf,
            new_md_sga_buf,
            pending_tex,
            pending_aux,
            tex_bound: false,
            tex_backup: ShaderTextureBackup::default(),
            view_swaps: Vec::new(),
            neutral_swaps: Vec::new(),
            our_view: None,
            reasserts: 0,
            entity: ped.entity().live().unwrap_or(0),
        })
    }

    /// Installs `asset` across several ped components: every joint goes to the component whose own
    /// bone palette covers it best, every triangle to the component of its vertices' dominant
    /// joints, and each part is written in place into that component's buffers with its stock
    /// palette (the game only updates the matrices a component's palette names).
    pub fn install_multi(
        g: &Game<'_>,
        ped: &Ped<'_>,
        asset: &GlbAsset,
        tex_name: &str,
        baked: Option<(u32, u32, &[u8])>,
    ) -> Option<Self> {
        Self::install_multi_inner(g, ped, asset, tex_name, baked, None)
    }

    /// [`install_multi`](Self::install_multi) with textures made once by the caller (diffuse,
    /// then normal and specular), so many swaps of the same model share them instead of each
    /// creating its own (the game's pool of runtime textures is small).
    pub fn install_multi_shared(
        g: &Game<'_>,
        ped: &Ped<'_>,
        asset: &GlbAsset,
        textures: (RuntimeTexture, [Option<RuntimeTexture>; 2]),
    ) -> Option<Self> {
        Self::install_multi_inner(g, ped, asset, "", None, Some(textures))
    }

    fn install_multi_inner(
        g: &Game<'_>,
        ped: &Ped<'_>,
        asset: &GlbAsset,
        tex_name: &str,
        baked: Option<(u32, u32, &[u8])>,
        shared: Option<(RuntimeTexture, [Option<RuntimeTexture>; 2])>,
    ) -> Option<Self> {
        *LAST_INSTALL_NOTE.lock() = String::new();
        let ped_ptr = ped.entity().live().ok()?;
        let dh = ped_draw_handler(ped);
        let skel = ped_skeleton(ped);
        if !plausible(dh) || !plausible(skel) {
            set_install_note(alloc::format!("the character has no drawable or skeleton yet (dh={dh:#x} skel={skel:#x})"));
            return None;
        }
        let binds = crate::bone_rig::bind_object_positions(skel);
        let parents = crate::bone_rig::skeleton_parents(skel);
        let gjoints = glb_joint_positions(asset);
        let (joint_ids, recognised) = native_joint_ids(asset, skel);
        let targets: Vec<Option<usize>> =
            joint_ids.iter().map(|id| id.and_then(|id| skeleton_bone_index(skel, id)).map(|i| i as usize)).collect();
        let pairs: Vec<([f32; 3], [f32; 3])> = targets
            .iter()
            .enumerate()
            .filter(|(j, _)| recognised[*j])
            .filter_map(|(j, t)| Some((*gjoints.get(j)?, binds.get((*t)?).copied().flatten()?)))
            .collect();
        let Some(map) = GlbToBind::fit(&pairs) else {
            set_install_note(alloc::format!(
                "only {} of {} joints are humanoid bones the game skeleton has (need 3)",
                pairs.len(),
                asset.joint_names.len()
            ));
            return None;
        };
        if !map.scale.is_finite() || map.scale <= 0.0 || map.err > 0.65 {
            set_install_note(alloc::format!(
                "skeleton does not line up with the character (fit error {:.2}m, scale {:.4})",
                map.err,
                map.scale
            ));
            return None;
        }
        let nj = asset.joint_names.len();

        // Candidate components and their per-joint palette mapping + cost.
        struct Cand {
            idx: usize,
            drw: usize,
            model: usize,
            gd: GeometryDesc,
            vcl: usize,
            map: Vec<u16>,
            cost: Vec<f32>,
            sgs: Vec<usize>,
        }
        let comp_slot = NATIVE_COMP_SLOT.load(core::sync::atomic::Ordering::Relaxed);
        let rd_ptr = *render_data_ptrs(dh).first()?;
        let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
        let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
        // Snapshot before hiding, LOD overrides or palette edits, including unused slots.
        for rp in render_data_ptrs(dh) {
            let Some(count)=rd_chk::<u32>(rp+nm::RD_COMP_COUNT) else {continue};
            let Some(ep)=rd_chk::<usize>(rp+nm::RD_COMP_ENTRIES).filter(|p|plausible(*p)) else {continue};
            let records=rd_chk::<usize>(rp+nm::RD_COMP_RECORDS).unwrap_or(0);
            for slot in 0..(count as usize).min(MAX_PED_COMPONENTS) {
                let addr=ep+slot*nm::COMP_ENTRY_STRIDE;
                if let Some(entry)=rd_chk::<[u64;12]>(addr) {
                    crate::log!("Motion entry rd={rp:x} slot={slot} {entry:x?}");
                }
                if plausible(records) {
                    if let Some(row)=rd_chk::<[u32;68]>(records+slot*0x110) {
                        crate::log!("Motion record rd={rp:x} slot={slot} {row:x?}");
                    }
                }
            }
        }
        let mut cands: Vec<Cand> = Vec::new();
        for i in 0..comp_count {
            let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
            let drw = unsafe { rd::<usize>(entry + comp_slot) };
            if !plausible(drw) {
                continue;
            }
            let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
            let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
            let model = if plausible(models) { unsafe { rd::<usize>(models) } } else { 0 };
            let geoms = if plausible(model) { unsafe { rd::<usize>(model + nm::MODEL_GEOMS) } } else { 0 };
            if !plausible(geoms) {
                continue;
            }
            let Some(gd) = inspect_geometry(unsafe { rd::<usize>(geoms) }) else { continue };
            let need = (1u64 << 0) | (1u64 << 16) | (1u64 << 20);
            if !gd.has_meshlets() || !plausible(gd.vb) || !plausible(gd.vdecl) || (gd.attr_mask & need) != need {
                continue;
            }
            let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
            if !plausible(vcl) {
                continue;
            }
            let vcount = unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10;
            let st20 = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + 20) };
            let pos_stride = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES) };
            if vcount < 1000 || pos_stride != 8 || (st20 != 16 && st20 != 4) {
                continue;
            }
            let pal = model_palette(model);
            if pal.is_empty() || (st20 == 4 && pal.len() > 256) {
                continue;
            }
            let indices:Vec<_>=pal.iter().map(|&id|skeleton_bone_index(skel,id).unwrap_or(u16::MAX as _)).collect();
            crate::log!("Motion palette slot={i} {indices:?}");
            for (j,name) in asset.joint_names.iter().enumerate().take(21) {
                if let Some(Some(bi))=targets.get(j) {
                    if let Some(p)=binds.get(*bi).copied().flatten(){
                        let mut near:Vec<_>=indices.iter().enumerate().filter_map(|(k,&b)|Some((k,b,dist3(p,binds.get(b as usize).copied().flatten()?)))).collect();
                        near.sort_by(|x,y|x.2.total_cmp(&y.2));
                        near.truncate(3);
                        if matches!(name.as_str(),"Hips"|"L_Thigh"|"R_Thigh"|"L_Calf"|"L_Foot"){crate::log!("Motion near slot={i} {name} idx={bi} {near:?}");}
                    }
                }
            }
            let (mut m, _) = map_to_palette(skel, &pal, &targets, &parents, &binds);
            let mut cost: Vec<f32> = targets
                .iter()
                .map(|t| map_to_palette(skel, &pal, core::slice::from_ref(t), &parents, &binds).1)
                .collect();
            // A joint whose bone this palette has nothing related to rides its `.glb` parent's
            // palette entry (keeping its bind pose on it) when that one is closer.
            for _ in 0..16 {
                let mut changed = false;
                for j in 0..m.len() {
                    let Some(p) = asset.joint_parents.get(j).copied().flatten().map(|p| p as usize) else { continue };
                    if cost[j] >= UNRELATED_COST && p < m.len() && cost[p] < cost[j] {
                        m[j] = m[p];
                        cost[j] = cost[p];
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            let mut sgs = Vec::new();
            for sg_off in [nm::COMP_SG_HD, nm::COMP_SG_MID, nm::COMP_SG_LOW] {
                let sgp = unsafe { rd::<usize>(entry + sg_off) };
                if plausible(sgp) && !sgs.contains(&sgp) {
                    sgs.push(sgp);
                }
            }
            let drw_sg = unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) };
            if plausible(drw_sg) && !sgs.contains(&drw_sg) {
                sgs.push(drw_sg);
            }
            cands.push(Cand { idx: i, drw, model, gd, vcl, map: m, cost, sgs });
        }
        if cands.is_empty() {
            set_install_note(String::from("the character has no skinned outfit part to carry the mesh"));
            return None;
        }
        // Preferred host set: restrict to the hosts allowed by NATIVE_HOSTS (if set).
        let allowed = NATIVE_HOSTS_MASK.load(core::sync::atomic::Ordering::Relaxed);
        // Single-host own_palette: when restricted to one component (`allowed` has 1 bit set),
        // replace that host model's bone palette with the exact 14-19 skeleton bones our .glb uses
        // so every joint (arms, legs, wrists, head, torso) articulates with cost=0.0 instead of
        // collapsing missing limbs onto a single spine/pelvis bone.
        let mut multi_own_pal: Option<(usize, usize, Vec<u32>, Vec<u16>, Vec<u16>)> = None;
        if allowed != 0 && allowed.count_ones() == 1 && NATIVE_OWN_PALETTE.load(core::sync::atomic::Ordering::Relaxed) {
            if let Some(c) = cands.iter_mut().find(|c| (allowed >> c.idx) & 1 != 0) {
                let lod0 = unsafe { rd::<usize>(c.drw + nm::DRAWABLE_LODS) };
                let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
                let model = if plausible(models) { unsafe { rd::<usize>(models) } } else { 0 };
                let orig_pal = model_palette(model);
                let ids: Vec<u32> = joint_ids
                    .iter()
                    .map(|id| id.filter(|&id| skeleton_bone_index(skel, id).is_some()).unwrap_or(nm::BONE_PELVIS))
                    .collect();
                let mut pal = ids.clone();
                pal.sort_unstable();
                pal.dedup();
                if orig_pal.len() >= pal.len() && !pal.is_empty() {
                    let orig_u16: Vec<u16> = orig_pal
                        .iter()
                        .map(|&id| skeleton_bone_index(skel, id).unwrap_or(-1) as u16)
                        .collect();
                    let own_u16: Vec<u16> = pal
                        .iter()
                        .map(|&id| skeleton_bone_index(skel, id).unwrap_or(0) as u16)
                        .collect();
                    c.map = ids.iter().map(|id| pal.iter().position(|p| p == id).unwrap_or(0) as u16).collect();
                    c.cost = alloc::vec![0.0f32; nj];
                    multi_own_pal = Some((c.idx, model, pal, orig_u16, own_u16));
                }
            }
        }
        // Exact bones on every part: a part's palette lacks most of the bones Holo's joints need
        // (her forearms rode the upper arms, so a bent elbow left the hand floating away from the
        // sleeve). Palette slots none of our vertices use are pointed at the exact bones, and
        // put back on restore.
        let mut face_ci: Option<usize> = None;
        let mut head_ci_pre: Option<usize> = None;
        // The part that carries a bone of the character's exactly (see [`NATIVE_PIN_AT`]).
        // (A snapshot of each part's costs before helper slots are re-pointed.)
        let snap: Vec<(usize, Vec<f32>, f32)> = cands
            .iter()
            .map(|c| (c.idx, c.cost.clone(), (unsafe { rd::<u32>(c.vcl + nm::VCL_VERT_COUNT) } >> 10) as f32))
            .collect();
        let part_for_bone = |name: &str| -> Option<usize> {
            let j = asset.joint_names.iter().position(|n| n.eq_ignore_ascii_case(name.trim()))?;
            let max_room = snap.iter().map(|s| s.2).fold(1.0f32, f32::max);
            (0..snap.len())
                .filter(|&ci| allowed == 0 || (allowed >> snap[ci].0) & 1 != 0)
                .map(|ci| (snap[ci].1.get(j).copied().unwrap_or(1e9) - 0.01 * snap[ci].2 / max_room, ci))
                .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal))
                .map(|(_, ci)| ci)
        };
        let pin_at: Vec<(String, u32)> = NATIVE_PIN_AT
            .lock()
            .iter()
            .filter_map(|(j, b)| part_for_bone(b).map(|ci| (j.clone(), cands[ci].idx as u32)))
            .collect();
        if !pin_at.is_empty() {
            let l: Vec<String> = pin_at.iter().map(|(j, c)| alloc::format!("{j}={c}")).collect();
            crate::log!("native_mesh: pins by bone -> {}", l.join(","));
        }
        let mut exact_pals: Vec<(usize, usize, Vec<u32>, Vec<u32>, Vec<u16>, Vec<u16>)> = Vec::new();
        let head_j = asset.joint_names.iter().position(|n| n.eq_ignore_ascii_case("head"));
        let exact = multi_own_pal.is_none() && allowed == 0 && NATIVE_EXACT_BONES.load(core::sync::atomic::Ordering::Relaxed);
        if multi_own_pal.is_none() && allowed == 0 && cands.len() > 1 && NATIVE_HEAD_ON_BODY.load(core::sync::atomic::Ordering::Relaxed) {
            if let Some(hj) = head_j {
                let mut order: Vec<usize> = (0..cands.len()).collect();
                order.sort_by(|&a, &b| {
                    let ca = cands[a].cost.get(hj).copied().unwrap_or(1e9);
                    let cb = cands[b].cost.get(hj).copied().unwrap_or(1e9);
                    ca.partial_cmp(&cb).unwrap_or(core::cmp::Ordering::Equal)
                });
                head_ci_pre = order.first().copied();
                face_ci = order.iter().copied().skip(1).max_by_key(|&ci| unsafe { rd::<u32>(cands[ci].vcl + nm::VCL_VERT_COUNT) } >> 10);
                let want = NATIVE_FACE_COMP.load(core::sync::atomic::Ordering::Relaxed);
                if let Some(ci) = cands.iter().position(|c| c.idx as u32 == want) {
                    face_ci = Some(ci);
                }
                let at = NATIVE_FACE_AT.lock().clone();
                if let Some(b) = at.strip_prefix('@') {
                    if let Some(ci) = part_for_bone(b) {
                        face_ci = Some(ci);
                    }
                }
            }
        }
        // Helper slots: where a joint rides a helper bone at the same spot (an elbow or roll bone
        // one level below the real one, cost about 1), that helper's own slot is pointed at the
        // real bone. Its stored rest pose already matches, so the sleeve turns fully with the arm.
        // (Any other slot keeps a rest pose of its own and would throw the mesh off.)
        let helper = NATIVE_HELPER_SLOTS.load(core::sync::atomic::Ordering::Relaxed) && multi_own_pal.is_none() && allowed == 0;
        let cands_models: Vec<usize> = cands.iter().map(|c| c.model).collect();
        // Slots re-pointed at a bone elsewhere keep the old bone's rest pose: the vertices on
        // them are moved by (old bone - new bone) at bind so they land where they belong.
        let mut slot_shift: Vec<(usize, u16, [f32; 3])> = Vec::new();
        // (part, slot, old rest pos, old rest rot, new rest pos, new rest rot): face-part slots
        // that keep their old bone's rest pose; vertices on them are pre-moved by old * new^-1.
        let mut slot_fix: Vec<(usize, u16, [f32; 3], [f32; 4], [f32; 3], [f32; 4])> = Vec::new();
        let cands_maps_head: Vec<Option<u16>> = cands.iter().map(|c| head_j.and_then(|h| c.map.get(h).copied())).collect();
        let bind_rots0 = crate::bone_rig::bind_object_rotations(skel);
        let fit0 = |old: u32, new: u32| -> Option<(f32, f32)> {
            let a = skeleton_bone_index(skel, old)? as usize;
            let b = skeleton_bone_index(skel, new)? as usize;
            let pa = binds.get(a).copied().flatten()?;
            let pb = binds.get(b).copied().flatten()?;
            let d = { let (x, y, z) = (pa[0] - pb[0], pa[1] - pb[1], pa[2] - pb[2]); glb::sqrt_f32(x * x + y * y + z * z) };
            let qa = bind_rots0.get(a).copied().flatten()?;
            let qb = bind_rots0.get(b).copied().flatten()?;
            let dot = (qa[0] * qb[0] + qa[1] * qb[1] + qa[2] * qb[2] + qa[3] * qb[3]).abs().min(1.0);
            Some((d, 2.0 * libm_acos(dot) * 57.2958))
        };
        for ci in 0..cands.len() {
            if !helper && Some(ci) != face_ci {
                continue;
            }
            let orig_pal = model_palette(cands[ci].model);
            if orig_pal.is_empty() {
                continue;
            }
            let mut pal = orig_pal.clone();
            let c = &mut cands[ci];
            let mut changed = Vec::new();
            for j in 0..nj {
                // The head keeps its helper: the head part's own head slot sits where its hair and
                // eyes were drawn and the face part matches that (re-pointing it split the face off).
                if !helper || !recognised.get(j).copied().unwrap_or(false) || Some(j) == head_j {
                    continue;
                }
                let cost = c.cost.get(j).copied().unwrap_or(0.0);
                if !(cost > 0.0 && cost <= 1.25) {
                    continue;
                }
                let Some(Some(id)) = joint_ids.get(j).copied() else { continue };
                let k = c.map[j] as usize;
                if k >= pal.len() || pal[k] != orig_pal[k] || skeleton_bone_index(skel, id).is_none() {
                    continue;
                }
                // Only a slot no other recognised joint of ours uses.
                let shared = (0..nj).any(|o| o != j && recognised.get(o).copied().unwrap_or(false) && c.map[o] as usize == k);
                if shared {
                    continue;
                }
                {
                    let (dd, aa) = fit0(orig_pal[k], id).unwrap_or((-1.0, -1.0));
                    crate::log!("native_mesh: comp[{}] {} -> helper slot {k} (old bone {:#x} rests {dd:.3} m, {aa:.0} deg away)", c.idx, asset.joint_names.get(j).map(|s| s.as_str()).unwrap_or("?"), orig_pal[k]);
                }
                pal[k] = id;
                c.cost[j] = 0.0;
                changed.push(j);
            }
            // Spare slots: any joint still off its own bone gets an unused slot of this part
            // pointed at the real bone (a slot's rest pose comes from its bone, so it is exact).
            let face_only = Some(ci) == face_ci && NATIVE_SPARE_FACE.load(core::sync::atomic::Ordering::Relaxed);
            // On the face part a re-pointed slot keeps its old bone's rest pose (a hand bone's
            // slot swung the head round the wrist), so pick the free slot whose old bone rests
            // nearest the new one, in place and turn.
            let bind_rots = crate::bone_rig::bind_object_rotations(skel);
            let fit = |old: u32, new: u32| -> Option<(f32, f32)> {
                let a = skeleton_bone_index(skel, old)? as usize;
                let b = skeleton_bone_index(skel, new)? as usize;
                let pa = binds.get(a).copied().flatten()?;
                let pb = binds.get(b).copied().flatten()?;
                let d = { let (x, y, z) = (pa[0] - pb[0], pa[1] - pb[1], pa[2] - pb[2]); glb::sqrt_f32(x * x + y * y + z * z) };
                let qa = bind_rots.get(a).copied().flatten()?;
                let qb = bind_rots.get(b).copied().flatten()?;
                let dot = (qa[0] * qb[0] + qa[1] * qb[1] + qa[2] * qb[2] + qa[3] * qb[3]).abs().min(1.0);
                Some((d, 2.0 * libm_acos(dot) * 57.2958))
            };
            let rest = |id: u32| -> Option<([f32; 3], [f32; 4])> {
                let i = skeleton_bone_index(skel, id)? as usize;
                Some((binds.get(i).copied().flatten()?, bind_rots.get(i).copied().flatten()?))
            };
            let best_slot = |pal: &[u32], used: &[u16], id: u32| -> Option<(usize, f32, f32)> {
                (0..pal.len())
                    .filter(|&k| !used.contains(&(k as u16)) && pal[k] == orig_pal[k] && !pal.contains(&id))
                    .filter_map(|k| fit(orig_pal[k], id).map(|(d, a)| (k, d, a)))
                    .min_by(|x, y| (x.1 + x.2 * 0.003).partial_cmp(&(y.1 + y.2 * 0.003)).unwrap_or(core::cmp::Ordering::Equal))
            };
            let fit_face = (Some(ci) == face_ci && NATIVE_FACE_FIT.load(core::sync::atomic::Ordering::Relaxed))
                || NATIVE_FIT_ALL.load(core::sync::atomic::Ordering::Relaxed);
            if ((NATIVE_SPARE_SLOTS.load(core::sync::atomic::Ordering::Relaxed) >> c.idx.min(31)) & 1 != 0 || face_only) && multi_own_pal.is_none() && allowed == 0 {
                for j in 0..nj {
                    if !recognised.get(j).copied().unwrap_or(false) || (Some(j) == head_j && Some(ci) == face_ci) {
                        continue;
                    }
                    // Torso and legs only: the arms keep to their own part.
                    let nm_j = asset.joint_names.get(j).map(|s| s.as_str()).unwrap_or("");
                    let trunk = ["Hips", "Spine", "Spine2", "Spine3", "L_Thigh", "R_Thigh", "L_Calf", "R_Calf", "L_Foot", "R_Foot", "L_Toe", "R_Toe"];
                    let neck = ["Spine3", "Spine2", "L_Clavicle", "R_Clavicle"];
                    if face_only && palette_bone_override(nm_j).is_none() {
                        if !neck.iter().any(|t| t.eq_ignore_ascii_case(nm_j)) {
                            continue;
                        }
                    } else if !NATIVE_SPARE_ALL.load(core::sync::atomic::Ordering::Relaxed) && !trunk.iter().any(|t| t.eq_ignore_ascii_case(nm_j)) {
                        continue;
                    }
                    if c.cost.get(j).copied().unwrap_or(0.0) <= 0.0 {
                        continue;
                    }
                    let Some(Some(id)) = joint_ids.get(j).copied() else { continue };
                    let id = match palette_bone_override(nm_j) {
                        Some(o) if skeleton_bone_index(skel, o).is_some() => {
                            crate::log!("native_mesh: comp[{}] {} rides bone {:#x} instead of {:#x}", c.idx, nm_j, o, id);
                            o
                        }
                        _ => id,
                    };
                    if skeleton_bone_index(skel, id).is_none() {
                        continue;
                    }
                    let k = match orig_pal.iter().position(|&x| x == id) {
                        Some(k) => k,
                        None => {
                            let used: Vec<u16> = c.map.clone();
                            let k = if fit_face {
                                let Some((k, d, a)) = best_slot(&pal, &used, id) else { continue };
                                crate::log!("native_mesh: comp[{}] {} -> slot {k} (old bone {:#x} rests {d:.3} m, {a:.0} deg away)", c.idx, nm_j, orig_pal[k]);
                                if d > 0.08 || a > 25.0 {
                                    continue;
                                }
                                if let (Some((po, qo)), Some((pn, qn))) = (rest(orig_pal[k]), rest(id)) {
                                    slot_fix.push((ci, k as u16, po, qo, pn, qn));
                                }
                                k
                            } else {
                                let free = |k: &usize| !used.contains(&(*k as u16)) && pal[*k] == orig_pal[*k] && !pal.contains(&id);
                                let pick = if NATIVE_SPARE_LOW.load(core::sync::atomic::Ordering::Relaxed) {
                                    (0..pal.len()).find(free)
                                } else {
                                    (0..pal.len()).rev().find(free)
                                };
                                let Some(k) = pick else { continue };
                                let (d, a) = fit(orig_pal[k], id).unwrap_or((-1.0, -1.0));
                                crate::log!("native_mesh: comp[{}] {} -> spare slot {k} (old bone {:#x} rests {d:.3} m, {a:.0} deg away)", c.idx, nm_j, orig_pal[k]);
                                // The slot still skins with the old bone's rest pose: pre-move its
                                // vertices by that difference (as the fitted path does).
                                if NATIVE_SPARE_REST.load(core::sync::atomic::Ordering::Relaxed) {
                                    if let (Some((po, qo)), Some((pn, qn))) = (rest(orig_pal[k]), rest(id)) {
                                        slot_fix.push((ci, k as u16, po, qo, pn, qn));
                                    }
                                }
                                k
                            };
                            pal[k] = id;
                            k
                        }
                    };
                    c.map[j] = k as u16;
                    c.cost[j] = 0.0;
                    changed.push(j);
                }
            }
            // The face part: a spare slot for the head bone when it has none (the face rides the
            // neck otherwise and sticks out of the head when she turns it).
            if Some(ci) == face_ci {
                if let Some(hj) = head_j {
                    // Best: the very bone the head part draws the hair and eyes with, when this
                    // part's palette has it too (same bone, same rest pose: the face can't drift).
                    let hair_bone = head_ci_pre.and_then(|h| {
                        let hp = model_palette(cands_models[h]);
                        cands_maps_head[h].and_then(|k| hp.get(k as usize).copied())
                    });
                    let same = hair_bone.and_then(|b| orig_pal.iter().position(|&x| x == b));
                    crate::log!(
                        "native_mesh: face part comp[{}]: hair/eyes ride bone {:?}, here at slot {:?}; head id {:?}",
                        c.idx,
                        hair_bone.map(|b| alloc::format!("{b:#x}")),
                        same,
                        joint_ids.get(hj).copied().flatten().map(|b| alloc::format!("{b:#x}"))
                    );
                    if let (Some(k), true) = (same, NATIVE_FACE_SAME_BONE.load(core::sync::atomic::Ordering::Relaxed)) {
                        let old_slot = c.map[hj];
                        for j in 0..c.map.len() {
                            if j == hj || (c.map[j] == old_slot && asset.joint_parents.get(j).copied().flatten().map(|p| p as usize) == Some(hj)) {
                                c.map[j] = k as u16;
                                c.cost[j] = 0.0;
                            }
                        }
                        crate::log!("native_mesh: comp[{}] face follows the hair's own bone (slot {k})", c.idx);
                    } else if c.cost.get(hj).copied().unwrap_or(0.0) > 0.0 {
                        // Point the spare slot at the hair's own bone, so face and hair turn together.
                        let pick = if NATIVE_FACE_SAME_BONE.load(core::sync::atomic::Ordering::Relaxed) {
                            hair_bone.filter(|&b| skeleton_bone_index(skel, b).is_some()).or(joint_ids.get(hj).copied().flatten())
                        } else {
                            joint_ids.get(hj).copied().flatten()
                        };
                        if let Some(head_id) = pick {
                            let used: Vec<u16> = c.map.clone();
                            let spare = if fit_face {
                                best_slot(&pal, &used, head_id).map(|(k, d, a)| {
                                    crate::log!("native_mesh: face slot {k}: old bone {:#x} rests {d:.3} m, {a:.0} deg from {head_id:#x}", orig_pal[k]);
                                    if let (Some((po, qo)), Some((pn, qn))) = (rest(orig_pal[k]), rest(head_id)) {
                                        slot_fix.push((ci, k as u16, po, qo, pn, qn));
                                    }
                                    k
                                })
                            } else {
                                (0..pal.len()).rev().find(|&k| !used.contains(&(k as u16)) && pal[k] == orig_pal[k] && orig_pal[k] != head_id)
                            };
                            if let (Some(k), Some(_)) = (spare, skeleton_bone_index(skel, head_id)) {
                                let old_slot = c.map[hj];
                                pal[k] = head_id;
                                for j in 0..c.map.len() {
                                    if j == hj || (c.map[j] == old_slot && asset.joint_parents.get(j).copied().flatten().map(|p| p as usize) == Some(hj)) {
                                        c.map[j] = k as u16;
                                        c.cost[j] = 0.0;
                                    }
                                }
                                crate::log!("native_mesh: comp[{}] palette slot {k} (bone {:#x}) now carries bone {:#x} for the face", c.idx, orig_pal[k], head_id);
                                let bp = |id: u32| skeleton_bone_index(skel, id).and_then(|i| binds.get(i as usize).copied().flatten());
                                if let (Some(a), Some(b)) = (bp(orig_pal[k]), bp(head_id)) {
                                    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
                                    crate::log!(
                                        "native_mesh: rest of old bone {:?} vs new {:?} (head {:?}): shift ({:.3},{:.3},{:.3})",
                                        a, b, joint_ids.get(hj).copied().flatten().and_then(bp), d[0], d[1], d[2]
                                    );
                                    if NATIVE_SLOT_SHIFT.load(core::sync::atomic::Ordering::Relaxed) {
                                        slot_shift.push((ci, k as u16, d));
                                    }
                                }
                                changed.push(hj);
                            }
                        }
                    }
                }
            }
            if pal != orig_pal {
                let orig_u16: Vec<u16> = orig_pal.iter().map(|&id| skeleton_bone_index(skel, id).unwrap_or(-1) as u16).collect();
                let own_u16: Vec<u16> = pal.iter().map(|&id| skeleton_bone_index(skel, id).unwrap_or(0) as u16).collect();
                let names: Vec<&str> = changed.iter().filter_map(|&j| asset.joint_names.get(j).map(|s| s.as_str())).collect();
                crate::log!("native_mesh: comp[{}] helper slots now follow the real bones of {}", c.idx, names.join(" "));
                exact_pals.push((c.idx, c.model, pal, orig_pal, orig_u16, own_u16));
            }
        }
        let _ = (exact, &head_j);
        // Equal-cost ties go to the component with the most vertex-buffer room.
        let caps: Vec<f32> = cands
            .iter()
            .map(|c| (unsafe { rd::<u32>(c.vcl + nm::VCL_VERT_COUNT) } >> 10) as f32)
            .collect();
        let max_cap = caps.iter().cloned().fold(1.0f32, f32::max);
        let joint_host: Vec<usize> = (0..nj)
            .map(|j| {
                let mut best = (f32::MAX, 0usize);
                for (ci, c) in cands.iter().enumerate() {
                    if allowed != 0 && (allowed >> c.idx) & 1 == 0 {
                        continue;
                    }
                    let cst = c.cost.get(j).copied().unwrap_or(1e9) - 0.5 * caps[ci] / max_cap;
                    if cst < best.0 {
                        best = (cst, ci);
                    }
                }
                best.1
            })
            .collect();
        let jh_log: Vec<usize> = joint_host.iter().map(|&ci| cands[ci].idx).collect();
        {
            let names: Vec<String> = (0..nj)
                .map(|j| alloc::format!("{}:{}", asset.joint_names.get(j).map(|s| s.as_str()).unwrap_or("?"), jh_log[j]))
                .collect();
            crate::log!("native_mesh: joint -> comp {}", names.join(" "));
            let costs: Vec<String> = (0..nj)
                .filter(|&j| recognised.get(j).copied().unwrap_or(false))
                .map(|j| {
                    let per: Vec<String> = cands.iter().map(|c| alloc::format!("{}={:.1}", c.idx, c.cost.get(j).copied().unwrap_or(-1.0))).collect();
                    alloc::format!("{}[{}]", asset.joint_names.get(j).map(|s| s.as_str()).unwrap_or("?"), per.join(","))
                })
                .collect();
            crate::log!("native_mesh: joint costs {}", costs.join(" "));
        }

        // Match the same original helper IDs used by the animated leg parts. A spare
        // palette change cannot make an unrelated helper follow a leg on this runtime.
        let motion_pair=if asset.indices.len()==15745*3 && NATIVE_SPARE_SLOTS.load(core::sync::atomic::Ordering::Relaxed)==34 && [1,5,7,8,12,13].iter().all(|i|cands.iter().any(|c|c.idx==*i)) {
            let leg=cands.iter().position(|c|c.idx==7)?;
            let body=cands.iter().position(|c|c.idx==8)?;
            let mut matched=true;
            for (j,name) in asset.joint_names.iter().enumerate() {
                let upper=matches!(name.as_str(),"Hips"|"L_Thigh"|"R_Thigh");
                if !upper && !matches!(name.as_str(),"L_Calf"|"R_Calf"|"L_Foot"|"R_Foot"|"L_Toe"|"R_Toe"){continue;}
                let base=cands.iter().find(|c|c.idx==if upper {12}else{13})?;
                let ids=model_palette(base.model);
                let Some(&id)=ids.get(base.map[j] as usize) else {continue};
                for ci in [leg,body] {
                    if ci==body && !upper {continue;}
                    let c=&mut cands[ci];
                    let orig=model_palette(c.model);
                    if let Some(k)=orig.iter().position(|&v|v==id) {
                        c.map[j]=k as u16;
                    } else if ci==leg && upper && c.cost[j]>4.0 {matched=false;}
                    let k=c.map[j] as usize;
                    crate::log!("Motion link {} {} source={id:x} actual={:x} k={k}",c.idx,name,orig[k]);
                }
            }
            matched.then_some((leg,body))
        } else {None};
        // Room in each host's buffers, and what our vertices and triangles take there.
        let room: Vec<(usize, usize, usize)> = cands.iter().map(|c| host_buffer_room(c.vcl, &c.gd)).collect();
        let vpv: Vec<f32> = cands
            .iter()
            .map(|c| unsafe { SoaTemplate::from_live(c.gd.vdecl, c.gd.vb) }.map_or(100.0, |t| vb_bytes_per_vertex(&t)))
            .collect();
        let md_per_tri = |a: &GlbAsset| -> f32 {
            let tris = (a.indices.len() / 3).max(1);
            let pack = NativeMeshPack::from_glb(a, |_| 0);
            build_rage_meshlet_buf(&pack).map_or(6.0, |(w, _)| (w.len() * 4) as f32 / tris as f32)
        };
        let host_ok = |ci: usize| allowed == 0 || (allowed >> cands[ci].idx) & 1 != 0;
        let budgets = |mpt: f32, vpt: f32, scale: &[f32]| -> Vec<usize> {
            (0..cands.len())
                .map(|ci| {
                    if !host_ok(ci) {
                        return 0;
                    }
                    let (vb, md, _) = room[ci];
                    let by_md = md as f32 / mpt.max(0.5);
                    let by_vb = vb as f32 / (vpv[ci] * vpt).max(1.0);
                    (0.92 * scale[ci] * by_md.min(by_vb)) as usize
                })
                .collect()
        };

        // A mesh bigger than all the room there is gets simplified to fit.
        let total_tris = asset.indices.len() / 3;
        let mpt0 = md_per_tri(asset);
        let vpt0 = asset.positions.len() as f32 / total_tris.max(1) as f32;
        let room_tris: usize = budgets(mpt0, vpt0, &alloc::vec![1.0; cands.len()]).iter().sum();
        let simplified;
        let asset: &GlbAsset = if total_tris > room_tris {
            let target = room_tris * 9 / 10;
            let follow: Vec<u32> = targets.iter().map(|t| t.map_or(u32::MAX, |t| t as u32)).collect();
            simplified = asset.simplified(target, &follow);
            set_install_note(alloc::format!(
                "the model has {total_tris} triangles, the character's buffers hold about {room_tris}: simplified to {} triangles ({} vertices)",
                simplified.indices.len() / 3,
                simplified.positions.len()
            ));
            &simplified
        } else {
            *LAST_INSTALL_NOTE.lock() = String::new();
            asset
        };

        // Per-vertex data in bind/vertex space, weights sorted.
        let n = asset.positions.len();
        let mut pos_lo = [f32::MAX; 3];
        let mut pos_hi = [f32::MIN; 3];
        let mut vs_lo = [f32::MAX; 3];
        let mut vs_hi = [f32::MIN; 3];
        let mut non_finite = 0usize;
        // Per-joint retarget: the one rigid fit leaves each joint a few cm off the game's bone,
        // and a hand bound 5 cm from the wrist swings away from the sleeve once the arm bends.
        // Every vertex moves by its joints' offsets (game bone - fitted joint), weighted.
        let mut joint_delta: Vec<Option<[f32; 3]>> = alloc::vec![None; nj];
        let retarget_full = NATIVE_RETARGET.load(core::sync::atomic::Ordering::Relaxed);
        let retarget_arms = !retarget_full && NATIVE_RETARGET_ARMS.load(core::sync::atomic::Ordering::Relaxed);
        if retarget_full || retarget_arms {
            for j in 0..nj {
                if !recognised.get(j).copied().unwrap_or(false) {
                    continue;
                }
                let (Some(Some(t)), Some(g)) = (targets.get(j), gjoints.get(j)) else { continue };
                let Some(b) = binds.get(*t).copied().flatten() else { continue };
                let f = map.apply(*g);
                let mut d = [b[0] - f[0], b[1] - f[1], b[2] - f[2]];
                let len = glb::sqrt_f32(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]);
                if len > 0.15 {
                    d = d.map(|x| x * 0.15 / len);
                }
                joint_delta[j] = Some(d);
            }
            for _ in 0..16 {
                let mut changed = false;
                for j in 0..nj {
                    if joint_delta[j].is_none() {
                        if let Some(p) = asset.joint_parents.get(j).copied().flatten().map(|p| p as usize) {
                            if let Some(d) = joint_delta.get(p).copied().flatten() {
                                joint_delta[j] = Some(d);
                                changed = true;
                            }
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
            let worst: Vec<String> = (0..nj)
                .filter(|&j| recognised.get(j).copied().unwrap_or(false))
                .filter_map(|j| joint_delta[j].map(|d| (j, glb::sqrt_f32(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]))))
                .map(|(j, l)| alloc::format!("{}:{:.3}", asset.joint_names.get(j).map(|s| s.as_str()).unwrap_or("?"), l))
                .collect();
            crate::log!("native_mesh: retarget offsets (m) {}", worst.join(" "));
            if retarget_arms {
                for j in 0..nj {
                    let name = asset.joint_names.get(j).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
                    if !(name.contains("arm") || name.contains("hand") || name.contains("finger")) {
                        joint_delta[j] = None;
                    }
                }
                crate::log!("native_mesh: retarget limited to arms, hands and fingers");
            }
        }
        // Re-pose: her mesh is modelled in its own rest pose (arms raised), the game skins it
        // from the character's rest pose (arms lower), so every pose kept her arms out by the
        // difference. Each joint is turned (parent first) so its bone points where the game's
        // bone points at rest, and every vertex follows its joints (weighted).
        let repose: Vec<Option<([[f32; 3]; 3], [f32; 3], [f32; 3])>> = if NATIVE_REPOSE.load(core::sync::atomic::Ordering::Relaxed) {
            fn mm(a: &[[f32; 3]; 3], b: &[[f32; 3]; 3]) -> [[f32; 3]; 3] {
                let mut r = [[0.0f32; 3]; 3];
                for i in 0..3 {
                    for j in 0..3 {
                        r[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
                    }
                }
                r
            }
            fn mv(a: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
                [
                    a[0][0] * v[0] + a[0][1] * v[1] + a[0][2] * v[2],
                    a[1][0] * v[0] + a[1][1] * v[1] + a[1][2] * v[2],
                    a[2][0] * v[0] + a[2][1] * v[1] + a[2][2] * v[2],
                ]
            }
            fn norm(v: [f32; 3]) -> Option<[f32; 3]> {
                let l = glb::sqrt_f32(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
                (l > 1e-5).then(|| [v[0] / l, v[1] / l, v[2] / l])
            }
            fn rot(a: [f32; 3], b: [f32; 3]) -> [[f32; 3]; 3] {
                let v = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
                let c = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
                let id = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
                if c < -0.999 {
                    return id;
                }
                let k = [[0.0, -v[2], v[1]], [v[2], 0.0, -v[0]], [-v[1], v[0], 0.0]];
                let k2 = mm(&k, &k);
                let f = 1.0 / (1.0 + c);
                let mut r = id;
                for i in 0..3 {
                    for j in 0..3 {
                        r[i][j] += k[i][j] + k2[i][j] * f;
                    }
                }
                r
            }
            let gb: Vec<[f32; 3]> = (0..nj).map(|j| map.apply(gjoints.get(j).copied().unwrap_or([0.0; 3]))).collect();
            let bind_of = |j: usize| -> Option<[f32; 3]> {
                if !recognised.get(j).copied().unwrap_or(false) {
                    return None;
                }
                let t = targets.get(j).copied().flatten()?;
                binds.get(t).copied().flatten()
            };
            let parent = |j: usize| asset.joint_parents.get(j).copied().flatten().map(|p| p as usize);
            let child_of = |j: usize| -> Option<usize> {
                let kids: Vec<usize> = (0..nj).filter(|&c| parent(c) == Some(j) && bind_of(c).is_some()).collect();
                let name = |c: usize| asset.joint_names.get(c).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
                kids.iter().copied().find(|&c| name(c).contains("spine"))
                    .or_else(|| kids.iter().copied().find(|&c| name(c).contains("head")))
                    .or_else(|| (kids.len() == 1).then(|| kids[0]))
            };
            let id = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
            let mut out: Vec<Option<([[f32; 3]; 3], [f32; 3], [f32; 3])>> = alloc::vec![None; nj];
            // Parents first: repeat until every joint whose parent is done is done.
            for _ in 0..64 {
                let mut progress = false;
                for j in 0..nj {
                    if out[j].is_some() {
                        continue;
                    }
                    let (pr, pnew) = match parent(j) {
                        Some(p) => match out[p] {
                            Some((r, o, n)) => (r, {
                                let d = [gb[j][0] - o[0], gb[j][1] - o[1], gb[j][2] - o[2]];
                                let rd = mv(&r, d);
                                [n[0] + rd[0], n[1] + rd[1], n[2] + rd[2]]
                            }),
                            None => continue,
                        },
                        None => (id, gb[j]),
                    };
                    let mut r = pr;
                    if let (Some(c), Some(bj)) = (child_of(j), bind_of(j)) {
                        if let Some(bc) = bind_of(c) {
                            let cur = mv(&pr, [gb[c][0] - gb[j][0], gb[c][1] - gb[j][1], gb[c][2] - gb[j][2]]);
                            if let (Some(a), Some(b)) = (norm(cur), norm([bc[0] - bj[0], bc[1] - bj[1], bc[2] - bj[2]])) {
                                r = mm(&rot(a, b), &pr);
                            }
                        }
                    }
                    // The global fit already sets the pelvis orientation. The very short
                    // pelvis-to-Spine0 vector can point nearly horizontally on Lucia.
                    // Using it as an up axis rolled Holo's belt and tail by 80 degrees.
                    if parent(j).is_none() && asset.joint_names.get(j).is_some_and(|name| name.eq_ignore_ascii_case("Hips")) {
                        r = id;
                    }
                    out[j] = Some((r, gb[j], pnew));
                    progress = true;
                }
                if !progress {
                    break;
                }
            }
            let turned: Vec<String> = (0..nj)
                .filter(|&j| recognised.get(j).copied().unwrap_or(false))
                .filter_map(|j| {
                    let (r, _, _) = out[j]?;
                    let tr = (r[0][0] + r[1][1] + r[2][2] - 1.0) * 0.5;
                    let deg = libm_acos(tr.clamp(-1.0, 1.0)) * 57.2958;
                    Some(alloc::format!("{}:{:.0}", asset.joint_names.get(j).map(|s| s.as_str()).unwrap_or("?"), deg))
                })
                .collect();
            crate::log!("native_mesh: re-posed to the game's rest pose (deg) {}", turned.join(" "));
            out
        } else {
            Vec::new()
        };
        let repose_vec = |vi: usize, f: [f32; 3], dir: bool| -> [f32; 3] {
            if repose.is_empty() {
                return f;
            }
            let w = asset.weights.get(vi).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
            let js = asset.joints.get(vi).copied().unwrap_or([0; 4]);
            let mut acc = [0.0f32; 3];
            let mut ws = 0.0f32;
            for k in 0..4 {
                if w[k] <= 0.0 {
                    continue;
                }
                let Some(Some((r, o, n))) = repose.get(js[k] as usize).copied() else { continue };
                let d = if dir { f } else { [f[0] - o[0], f[1] - o[1], f[2] - o[2]] };
                let rd = [
                    r[0][0] * d[0] + r[0][1] * d[1] + r[0][2] * d[2],
                    r[1][0] * d[0] + r[1][1] * d[1] + r[1][2] * d[2],
                    r[2][0] * d[0] + r[2][1] * d[1] + r[2][2] * d[2],
                ];
                for a in 0..3 {
                    acc[a] += w[k] * if dir { rd[a] } else { n[a] + rd[a] };
                }
                ws += w[k];
            }
            if ws > 0.0 { [acc[0] / ws, acc[1] / ws, acc[2] / ws] } else { f }
        };
        let vs: Vec<[f32; 3]> = asset
            .positions
            .iter()
            .enumerate()
            .map(|(vi, &p)| {
                if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
                    non_finite += 1;
                    return [0.0, 0.0, 0.0];
                }
                for a in 0..3 {
                    pos_lo[a] = pos_lo[a].min(p[a]);
                    pos_hi[a] = pos_hi[a].max(p[a]);
                }
                let mut f = repose_vec(vi, map.apply(p), false);
                if joint_delta.iter().any(|d| d.is_some()) {
                    let w = asset.weights.get(vi).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
                    let js = asset.joints.get(vi).copied().unwrap_or([0; 4]);
                    let mut acc = [0.0f32; 3];
                    let mut wsum = 0.0f32;
                    for k in 0..4 {
                        if w[k] > 0.0 {
                            if let Some(d) = joint_delta.get(js[k] as usize).copied().flatten() {
                                for a in 0..3 {
                                    acc[a] += w[k] * d[a];
                                }
                                wsum += w[k];
                            }
                        }
                    }
                    if retarget_arms {
                        // Joints without an offset count as zero, so the blend into the torso is smooth.
                        wsum = w.iter().filter(|x| **x > 0.0).sum::<f32>();
                    }
                    if wsum > 0.0 {
                        for a in 0..3 {
                            f[a] += acc[a] / wsum;
                        }
                    }
                }
                let b = bind_to_vertex_space(f);
                if !b[0].is_finite() || !b[1].is_finite() || !b[2].is_finite() {
                    non_finite += 1;
                    return [0.0, 0.0, 0.0];
                }
                for a in 0..3 {
                    vs_lo[a] = vs_lo[a].min(b[a]);
                    vs_hi[a] = vs_hi[a].max(b[a]);
                }
                b
            })
            .collect();
        crate::log!(
            "native_mesh: glb->bind scale={:.4} axis={:?} sign={:?} t=({:.3},{:.3},{:.3}) err={:.4}m mirrors={} joints={} pos_aabb=({:.2}..{:.2},{:.2}..{:.2},{:.2}..{:.2}) vs_aabb=({:.2}..{:.2},{:.2}..{:.2},{:.2}..{:.2}){}",
            map.scale,
            map.axis,
            map.sign,
            map.t[0],
            map.t[1],
            map.t[2],
            map.err,
            map.mirrors(),
            pairs.len(),
            pos_lo[0], pos_hi[0], pos_lo[1], pos_hi[1], pos_lo[2], pos_hi[2],
            vs_lo[0], vs_hi[0], vs_lo[1], vs_hi[1], vs_lo[2], vs_hi[2],
            if non_finite > 0 { alloc::format!(" non_finite={non_finite}") } else { String::new() }
        );
        let vs_ext = [vs_hi[0] - vs_lo[0], vs_hi[1] - vs_lo[1], vs_hi[2] - vs_lo[2]];
        if !vs_lo[0].is_finite()
            || !vs_hi[0].is_finite()
            || vs_ext[0] > 15.0
            || vs_ext[1] > 15.0
            || vs_ext[2] > 15.0
        {
            set_install_note(alloc::format!(
                "fitted mesh bounds are too large ({:.1}m x {:.1}m x {:.1}m)",
                vs_ext[0], vs_ext[1], vs_ext[2]
            ));
            return None;
        }
        let nvs: Vec<[f32; 3]> =
            (0..n).map(|i| bind_to_vertex_space(repose_vec(i, map.apply_dir(asset.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0])), true))).collect();
        // Forearms: no part has the forearm bone, only an elbow helper that turns about half as
        // far, so a bent arm left the hand (on its exact bone) floating off the sleeve. Along the
        // forearm each vertex's forearm weight is shared with the hand by how far toward the
        // wrist it is, so the sleeve reaches the hand whatever the elbow does.
        let jidx = |name: &str| asset.joint_names.iter().position(|n| n.eq_ignore_ascii_case(name));
        let mut forearm_blend: Vec<(usize, usize, [f32; 3], [f32; 3])> = Vec::new();
        if NATIVE_FOREARM_BLEND.load(core::sync::atomic::Ordering::Relaxed) {
            for (fa, hd) in [("L_Forearm", "L_Hand"), ("R_Forearm", "R_Hand")] {
                let (Some(f), Some(h)) = (jidx(fa), jidx(hd)) else { continue };
                let inexact = cands.iter().all(|c| c.cost.get(f).copied().unwrap_or(0.0) > 0.0);
                let hand_ok = cands.iter().any(|c| c.cost.get(h).copied().unwrap_or(1.0) == 0.0);
                if let (true, true, Some(e), Some(w)) = (inexact, hand_ok, gjoints.get(f).copied(), gjoints.get(h).copied()) {
                    forearm_blend.push((f, h, e, w));
                }
            }
            if !forearm_blend.is_empty() {
                crate::log!("native_mesh: forearm weights shared with the hand on {} arm(s)", forearm_blend.len());
            }
        }
        let mut wsorted: Vec<([f32; 4], [u16; 4])> = Vec::with_capacity(n);
        for i in 0..n {
            let mut w = asset.weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
            let mut j = asset.joints.get(i).copied().unwrap_or([0; 4]);
            for &(f, h, e, wr) in &forearm_blend {
                let Some(kf) = (0..4).find(|&k| j[k] as usize == f && w[k] > 0.0) else { continue };
                let p = asset.positions.get(i).copied().unwrap_or(e);
                let d = [wr[0] - e[0], wr[1] - e[1], wr[2] - e[2]];
                let dd = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).max(1e-6);
                let t = (((p[0] - e[0]) * d[0] + (p[1] - e[1]) * d[1] + (p[2] - e[2]) * d[2]) / dd).clamp(0.0, 1.0);
                let moved = w[kf] * t;
                if moved <= 0.0 {
                    continue;
                }
                let kh = (0..4)
                    .find(|&k| j[k] as usize == h && w[k] > 0.0)
                    .or_else(|| (0..4).find(|&k| w[k] <= 0.0))
                    .or_else(|| (0..4).filter(|&k| k != kf).min_by(|&a, &b| w[a].partial_cmp(&w[b]).unwrap_or(core::cmp::Ordering::Equal)));
                let Some(kh) = kh else { continue };
                if j[kh] as usize != h {
                    // Taking over a slot: its weight goes to the forearm entry.
                    w[kf] += w[kh];
                    w[kh] = 0.0;
                    j[kh] = h as u16;
                }
                w[kf] -= moved;
                w[kh] += moved;
            }
            let mut order = [0usize, 1, 2, 3];
            order.sort_by(|&a, &b| w[b].partial_cmp(&w[a]).unwrap_or(core::cmp::Ordering::Equal));
            let mut ws = order.map(|k| w[k]);
            let js = order.map(|k| j[k]);
            if ws[0] <= 0.0 {
                ws = [1.0, 0.0, 0.0, 0.0];
            }
            wsorted.push((ws, js));
        }
        // A baked or caller-shared texture goes with the .glb's own UVs; only without one do the
        // UVs index a palette of its vertex colours.
        let palette = (baked.is_none() && shared.is_none() && !asset.colors.is_empty()).then(|| build_color_palette(&asset.colors));
        let uvs: Vec<[f32; 2]> = match palette.as_ref() {
            Some((_, slots)) => slots.iter().map(|&k| [(k as f32 + 0.5) / 256.0, 0.5]).collect(),
            None => asset.uvs.clone(),
        };
        let flip = map.mirrors() != NATIVE_FLIP_WINDING.load(core::sync::atomic::Ordering::Relaxed);

        // Triangles grouped by the game bone their first vertex follows most, so a limb, a tail
        // or a wing lands on one host whenever there is room; each group's cost on a host is the
        // worst palette cost of any joint its vertices use.
        let tri_count = asset.indices.len() / 3;
        let mut group_of_bone: Vec<(u32, usize)> = Vec::new();
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let mut group_cost: Vec<Vec<f32>> = Vec::new();
        // The head part's shaders draw the face from per-character textures we can't reach (a
        // dark grey mask): only the eyes stay there, the rest of the head goes to a body part.
        let head_joint = asset.joint_names.iter().position(|n| n.eq_ignore_ascii_case("head"));
        let head_key = head_joint.and_then(|j| targets.get(j).copied().flatten()).map(|b| b as u32);
        let head_ci = head_ci_pre.or_else(|| head_joint.and_then(|j| {
            (0..cands.len()).min_by(|&a, &b| {
                let ca = cands[a].cost.get(j).copied().unwrap_or(1e9);
                let cb = cands[b].cost.get(j).copied().unwrap_or(1e9);
                ca.partial_cmp(&cb).unwrap_or(core::cmp::Ordering::Equal)
            })
        }));
        let head_on_body = NATIVE_HEAD_ON_BODY.load(core::sync::atomic::Ordering::Relaxed) && cands.len() > 1;
        // Arms stay whole on the part where the hands and forearms follow their real bones (on
        // the head part the upper arm, forearm and clavicle share one helper and barely swing).
        let arm_names = ["L_Clavicle", "L_UpperArm", "L_Forearm", "L_Hand", "R_Clavicle", "R_UpperArm", "R_Forearm", "R_Hand"];
        let arm_j: Vec<usize> = arm_names.iter().filter_map(|n| asset.joint_names.iter().position(|x| x.eq_ignore_ascii_case(n))).collect();
        let arm_ci = (0..cands.len()).find(|&ci| {
            ["L_Forearm", "L_Hand", "R_Forearm", "R_Hand"].iter().all(|n| {
                asset.joint_names.iter().position(|x| x.eq_ignore_ascii_case(n)).is_some_and(|j| cands[ci].cost.get(j).copied().unwrap_or(1.0) == 0.0)
            })
        });
        let is_arm_joint = |j: usize| -> bool {
            let mut cur = Some(j);
            for _ in 0..8 {
                let Some(c) = cur else { return false };
                if arm_j.contains(&c) {
                    return true;
                }
                cur = asset.joint_parents.get(c).copied().flatten().map(|p| p as usize);
            }
            false
        };
        let arm_keys: Vec<u32> = (0..nj).filter(|&j| is_arm_joint(j)).filter_map(|j| targets.get(j).copied().flatten().map(|b| b as u32)).collect();
        let want_arm = NATIVE_ARM_COMP.load(core::sync::atomic::Ordering::Relaxed);
        let arm_ci = cands.iter().position(|c| c.idx as u32 == want_arm).or(arm_ci);
        let arm_at = NATIVE_ARM_AT.lock().clone();
        let arm_ci = arm_at.strip_prefix('@').and_then(|b| part_for_bone(b)).or(arm_ci);
        if let Some(a) = arm_ci {
            crate::log!("native_mesh: arms kept on comp[{}]", cands[a].idx);
        }
        let head_all_body = NATIVE_HEAD_ALL_BODY.load(core::sync::atomic::Ordering::Relaxed);
        for (ti, t) in asset.indices.chunks_exact(3).enumerate() {
            let mut key = targets.get(wsorted[t[0] as usize].1[0] as usize).copied().flatten().map_or(u32::MAX, |b| b as u32);
            let mut off_head = false;
            let on_head = head_on_body && Some(key) == head_key;
            if head_on_body && Some(key) == head_key {
                let uv = uvs.get(t[0] as usize).copied().unwrap_or([0.0, 0.0]);
                // The face and mouth texels of the atlas (bottom right quadrant, left half); hair,
                // ears and eyes stay on the head part.
                // Hair blended onto the spine goes with the body too: the head part has no spine
                // bone, so its share of the blend would ride a neck bone and kink the strands.
                let mixed = t.iter().any(|&v| {
                    let (ws, js) = wsorted[v as usize];
                    (0..4).any(|k| ws[k] > 0.0 && targets.get(js[k] as usize).copied().flatten().map(|b| b as u32) != head_key)
                });
                // With the whole head on the body part, the eyes (their own texels, right of the
                // face) stay on the head part: it must keep drawing something of hers, or the
                // game keeps showing the original head through it.
                let eye = uv[0] > 0.78 && uv[0] < 0.98 && uv[1] > 0.5 && uv[1] < 0.75;
                let face = if head_all_body { !eye } else { mixed || (uv[0] > 0.5 && uv[0] < 0.76 && uv[1] > 0.5) };
                if face {
                    key |= 0x8000_0000;
                    off_head = true;
                }
            }
            let g = match group_of_bone.iter().find(|(b, _)| *b == key) {
                Some(&(_, g)) => g,
                None => {
                    groups.push(Vec::new());
                    group_cost.push(alloc::vec![0.0; cands.len()]);
                    group_of_bone.push((key, groups.len() - 1));
                    groups.len() - 1
                }
            };
            groups[g].push(ti);
            let group_pin = if off_head {
                None
            } else {
                let name = (0..nj)
                    .find(|&j| targets.get(j).copied().flatten().map(|b| b as u32) == Some(key))
                    .and_then(|j| asset.joint_names.get(j));
                name.and_then(|n| {
                    pin_at
                        .iter()
                        .find(|(p, _)| p.eq_ignore_ascii_case(n))
                        .map(|(_, c)| *c)
                        .or_else(|| NATIVE_PIN.lock().iter().find(|(p, _)| p.eq_ignore_ascii_case(n)).map(|(_, c)| *c))
                })
            };
            for (ci, c) in cands.iter().enumerate() {
                let mut worst = group_cost[g][ci];
                for &v in t {
                    let (ws, js) = wsorted[v as usize];
                    for k in 0..4 {
                        // A weight of a few percent barely moves the vertex: it doesn't rule a part out.
                        if ws[k] > 0.02 {
                            worst = worst.max(c.cost.get(js[k] as usize).copied().unwrap_or(1e9));
                        }
                    }
                }
                // The face goes to its part (head bone in its palette), the rest of the head stays.
                let pin = match (off_head, face_ci) {
                    (true, Some(f)) => ci != f,
                    (true, None) => Some(ci) == head_ci,
                    (false, Some(_)) => on_head && Some(ci) != head_ci,
                    (false, None) => false,
                };
                let arm_pin = arm_ci.is_some_and(|a| a != ci) && arm_keys.contains(&(key & 0x7FFF_FFFF)) && !off_head;
                let user_pin = group_pin.is_some_and(|p| p != c.idx as u32);
                let avoid = (NATIVE_AVOID_MASK.load(core::sync::atomic::Ordering::Relaxed) >> cands[ci].idx.min(31)) & 1 != 0;
                group_cost[g][ci] = worst + if pin || arm_pin || user_pin { 1000.0 } else { 0.0 } + if avoid { 50.0 } else { 0.0 };
            }
        }

        // Build every part first (nothing is written yet); a part that comes out bigger than its
        // host's room shrinks that host's budget and the split is done again.
        struct Built {
            order:Vec<u32>,
            ci: usize,
            order_len: usize,
            tris: usize,
            vb: BuiltSoaVb,
            md_words: Vec<u32>,
            md_hdr: u64,
        }
        let mpt = md_per_tri(asset);
        let vpt = n as f32 / tri_count.max(1) as f32;
        let mut scale = alloc::vec![1.0f32; cands.len()];
        let mut built_parts: Vec<Built> = Vec::new();
        let mut last_tri_host: Vec<usize> = Vec::new();
        let mut fitted = false;
        for _attempt in 0..7 {
            let budget = budgets(mpt, vpt, &scale);
            {
                let b: Vec<String> = cands.iter().zip(&budget).map(|(c, b)| alloc::format!("comp[{}]={}", c.idx, b)).collect();
                crate::log!("native_mesh: room (tris) {} for {} tris", b.join(" "), tri_count);
            }
            let Some(tri_host) = assign_groups(&groups, &group_cost, &budget, tri_count) else {
                break;
            };
            let mut tri_host=tri_host;
            if let Some((leg,body))=motion_pair {
                if _attempt<6 && [1,5,7,8].iter().all(|idx|tri_host.iter().any(|&ci|cands[ci].idx==*idx)){
                    // Fit the waist first, then split only if the exact buffer checks fail.
                    let mut belt:Vec<usize>=tri_host.iter().enumerate().filter_map(|(i,&ci)|(cands[ci].idx==1).then_some(i)).collect();
                    let height=|i:usize|asset.indices[3*i..3*i+3].iter().map(|&k|asset.positions[k as usize][1]).sum::<f32>();
                    belt.sort_by(|&a,&b|height(b).total_cmp(&height(a)));
                    let take=[1408,1120,930,700,450,0][_attempt];
                    for ci in &mut tri_host {if matches!(cands[*ci].idx,1|5){*ci=leg;}}
                    for &i in belt.iter().take(take){tri_host[i]=body;}
                    crate::log!("Motion fit pass {_attempt} belt cap {take} rest to 7");
                }
            }
            last_tri_host = tri_host.clone();
            {
                let mut summary: Vec<String> = Vec::new();
                for (g, tris) in groups.iter().enumerate() {
                    let key = group_of_bone.iter().find(|(_, gi)| *gi == g).map_or(u32::MAX, |(b, _)| *b);
                    let name = (0..nj)
                        .find(|&j| targets.get(j).copied().flatten().map(|b| b as u32) == Some(key & 0x7FFF_FFFF))
                        .and_then(|j| asset.joint_names.get(j).map(|s| s.as_str()))
                        .unwrap_or("?");
                    let mut per: Vec<(usize, usize)> = Vec::new();
                    for &t in tris {
                        let h = cands[tri_host[t]].idx;
                        match per.iter_mut().find(|p| p.0 == h) {
                            Some(p) => p.1 += 1,
                            None => per.push((h, 1)),
                        }
                    }
                    let per: Vec<String> = per.iter().map(|(h, n)| alloc::format!("{h}:{n}")).collect();
                    summary.push(alloc::format!("{}{}[{}]", name, if key & 0x8000_0000 != 0 { "*" } else { "" }, per.join(",")));
                }
                crate::log!("native_mesh: groups {}", summary.join(" "));
            }
            if crate::debug::enabled() {
                for (g, tris) in groups.iter().enumerate() {
                    let host = tri_host[tris[0]];
                    let costs: Vec<String> = (0..cands.len()).map(|h| alloc::format!("{}:{:.1}/{}", cands[h].idx, group_cost[g][h], budget[h])).collect();
                    crate::log!(
                        "native_mesh: group bone#{} tris={} -> comp[{}] costs [{}]",
                        group_of_bone.iter().find(|(_, gi)| *gi == g).map_or(u32::MAX, |(b, _)| *b),
                        tris.len(),
                        cands[host].idx,
                        costs.join(" ")
                    );
                }
            }
            built_parts.clear();
            let mut overflow = false;
            for (ci, cand) in cands.iter().enumerate() {
                let tris: Vec<[u32; 3]> = asset
                    .indices
                    .chunks_exact(3)
                    .zip(&tri_host)
                    .filter(|(_, &h)| h == ci)
                    .map(|(t, _)| [t[0], t[1], t[2]])
                    .collect();
                if tris.is_empty() {
                    continue;
                }
                let mut remap: alloc::collections::BTreeMap<u32, u32> = alloc::collections::BTreeMap::new();
                let mut order: Vec<u32> = Vec::new();
                let mut local_idx: Vec<u32> = Vec::with_capacity(tris.len() * 3);
                for t in &tris {
                    let tt = if flip { [t[0], t[2], t[1]] } else { *t };
                    for v in tt {
                        let id = *remap.entry(v).or_insert_with(|| {
                            order.push(v);
                            (order.len() - 1) as u32
                        });
                        local_idx.push(id);
                    }
                }
                let sub = |i: &u32| *i as usize;
                let mut p_vs: Vec<[f32; 3]> = order.iter().map(|i| vs[sub(i)]).collect();
                let shifts: Vec<(u16, [f32; 3])> = slot_shift.iter().filter(|s| s.0 == ci).map(|s| (s.1, bind_to_vertex_space(s.2))).collect();
                if !shifts.is_empty() {
                    for (k, i) in order.iter().enumerate() {
                        let (w, js) = wsorted[sub(i)];
                        for s in 0..4 {
                            let slot = cand.map.get(js[s] as usize).copied().unwrap_or(u16::MAX);
                            if let Some((_, d)) = shifts.iter().find(|x| x.0 == slot) {
                                for a in 0..3 {
                                    p_vs[k][a] += w[s] * d[a];
                                }
                            }
                        }
                    }
                }
                let mut p_n: Vec<[f32; 3]> = order.iter().map(|i| nvs[sub(i)]).collect();
                let fixes: Vec<&(usize, u16, [f32; 3], [f32; 4], [f32; 3], [f32; 4])> =
                    slot_fix.iter().filter(|f| f.0 == ci).collect();
                if !fixes.is_empty() && NATIVE_SLOT_FIX.load(core::sync::atomic::Ordering::Relaxed) {
                    use crate::facial::{quat_mul, quat_rotate_vec3};
                    let rel: Vec<(u16, [f32; 4], [f32; 3], [f32; 3])> = fixes
                        .iter()
                        .map(|f| {
                            if NATIVE_SLOT_FIX_INV.load(core::sync::atomic::Ordering::Relaxed) {
                                let inv_o = [-f.3[0], -f.3[1], -f.3[2], f.3[3]];
                                (f.1, quat_mul(f.5, inv_o), f.4, f.2)
                            } else {
                                let inv_n = [-f.5[0], -f.5[1], -f.5[2], f.5[3]];
                                (f.1, quat_mul(f.3, inv_n), f.2, f.4)
                            }
                        })
                        .collect();
                    for (k, i) in order.iter().enumerate() {
                        let (w, js) = wsorted[sub(i)];
                        let vb = bind_to_vertex_space(p_vs[k]);
                        let nb = bind_to_vertex_space(p_n[k]);
                        let mut dv = [0.0f32; 3];
                        let mut dn = [0.0f32; 3];
                        for s in 0..4 {
                            if w[s] <= 0.0 {
                                continue;
                            }
                            let slot = cand.map.get(js[s] as usize).copied().unwrap_or(u16::MAX);
                            let Some(&(_, q, po, pn)) = rel.iter().find(|x| x.0 == slot) else { continue };
                            let r = quat_rotate_vec3(q, [vb[0] - pn[0], vb[1] - pn[1], vb[2] - pn[2]]);
                            let rn = quat_rotate_vec3(q, nb);
                            for a in 0..3 {
                                dv[a] += w[s] * (po[a] + r[a] - vb[a]);
                                dn[a] += w[s] * (rn[a] - nb[a]);
                            }
                        }
                        let nv = [vb[0] + dv[0], vb[1] + dv[1], vb[2] + dv[2]];
                        let nn = [nb[0] + dn[0], nb[1] + dn[1], nb[2] + dn[2]];
                        p_vs[k] = bind_to_vertex_space(nv);
                        let l = glb::sqrt_f32(nn[0] * nn[0] + nn[1] * nn[1] + nn[2] * nn[2]).max(1e-6);
                        p_n[k] = bind_to_vertex_space([nn[0] / l, nn[1] / l, nn[2] / l]);
                    }
                    crate::log!("native_mesh: comp[{}] {} slot(s) pre-moved by their old rest pose", cand.idx, rel.len());
                }
                let p_uv: Vec<[f32; 2]> = order.iter().map(|i| uvs.get(sub(i)).copied().unwrap_or([0.0, 0.0])).collect();
                let p_col: Vec<[u8; 4]> =
                    order.iter().map(|i| asset.colors.get(sub(i)).copied().unwrap_or([255, 255, 255, 255])).collect();
                // Diagnostic (`native_force_index`, any value): every vertex rigid on the host's
                // palette entry for joint 0, so skinning is ruled in or out.
                let rigid = NATIVE_FORCE_INDEX.load(core::sync::atomic::Ordering::Relaxed) != u32::MAX;
                let p_w: Vec<[f32; 4]> = if rigid {
                    alloc::vec![[1.0, 0.0, 0.0, 0.0]; order.len()]
                } else {
                    order.iter().map(|i| wsorted[sub(i)].0).collect()
                };
                let p_idx: Vec<[u16; 4]> = if rigid {
                    alloc::vec![[cand.map.first().copied().unwrap_or(0); 4]; order.len()]
                } else {
                    order
                        .iter()
                        .map(|i| wsorted[sub(i)].1.map(|j| cand.map.get(j as usize).copied().unwrap_or(0)))
                        .collect()
                };
                if crate::debug::enabled() {
                    // Vertices weighted (> 10%) to a palette bone more than 0.6 m away in bind pose.
                    let pal = model_palette(cand.model);
                    let bone_bind = |pi: u16| -> Option<[f32; 3]> {
                        let id = *pal.get(pi as usize)?;
                        let bi = skeleton_bone_index(skel, id)? as usize;
                        binds.get(bi).copied().flatten()
                    };
                    let (mut far, mut worst, mut worst_info) = (0usize, 0.0f32, (0u16, 0u32, 0usize));
                    for (k, i) in order.iter().enumerate() {
                        let vb_pos = bind_to_vertex_space(p_vs[k]); // swap back: vertex -> bind space
                        let _ = i;
                        for s in 0..4 {
                            if p_w[k][s] <= 0.1 {
                                continue;
                            }
                            if let Some(b) = bone_bind(p_idx[k][s]) {
                                let d = dist3(vb_pos, b);
                                if d > 0.6 {
                                    far += 1;
                                }
                                if d > worst {
                                    worst = d;
                                    worst_info = (p_idx[k][s], pal.get(p_idx[k][s] as usize).copied().unwrap_or(0), *i as usize);
                                }
                            }
                        }
                    }
                    crate::log!(
                        "native_mesh: part comp[{}] far-weighted={far} worst={worst:.2}m pal_idx={} bone={:#010x} src_vert={}",
                        cand.idx, worst_info.0, worst_info.1, worst_info.2
                    );
                }
                let tpl = unsafe { SoaTemplate::from_live(cand.gd.vdecl, cand.gd.vb)? };
                let Some(vb) = flex_vb(&tpl, &p_vs, &p_n, &p_uv, &p_col, &p_idx, &p_w,motion_pair.is_some()) else {
                    set_install_note(alloc::format!("comp[{}] vertex buffer could not be built ({} vertices)", cand.idx, order.len()));
                    return None;
                };
                // Minimal position+index asset so we never clone embedded texture bytes per part.
                let mut packed = GlbAsset {
                    positions: p_vs.clone(),
                    normals: Vec::new(),
                    tangents: Vec::new(),
                    uvs: Vec::new(),
                    colors: Vec::new(),
                    joints: Vec::new(),
                    weights: Vec::new(),
                    indices: local_idx,
                    triangle_materials: Vec::new(),
                    joint_names: Vec::new(),
                    joint_parents: Vec::new(),
                    inverse_bind_matrices: Vec::new(),
                    materials: Vec::new(),
                    coord_system: asset.coord_system,
                };
                sort_triangles_spatially(&packed.positions, &mut packed.indices);
                let pack = NativeMeshPack::from_glb(&packed, |_| 0);
                let Some((md_words, md_hdr)) = build_rage_meshlet_buf(&pack) else {
                    // May exceed 16-bit meshlet vertex/prim offset cap on this host; shrink budget
                    // and retry the split across hosts before giving up.
                    scale[ci] *= 0.7;
                    overflow = true;
                    continue;
                };
                let (vb_len, md_len, _) = room[ci];
                // Keep the host's own channel offsets and GPU channel table (see `relayout`).
                if !plausible(cand.gd.vb_gpu_addr) {
                    set_install_note(alloc::format!("comp[{}] has no CPU copy of its vertex buffer", cand.idx));
                    return None;
                }
                let orig_vb = unsafe { core::slice::from_raw_parts(cand.gd.vb_gpu_addr as *const u8, vb_len) };
                let Some(mut vb) = tpl.relayout(&vb, orig_vb) else {
                    crate::dlog!(
                        "native_mesh: multi part comp[{}] verts={} > room {}",
                        cand.idx, order.len(), tpl.orig_vert_count
                    );
                    scale[ci] *= (tpl.orig_vert_count as f32 / order.len().max(1) as f32).min(1.0) * 0.95;
                    overflow = true;
                    continue;
                };
                if matches!(cand.idx,12|13) {
                    let src=cands.iter().find(|c|c.idx==8)?;
                    let torso=unsafe{SoaTemplate::from_live(src.gd.vdecl,src.gd.vb)?};
                    // All UV layers carry the same atlas. Reuse the packed channel 28 stream
                    // for each UV fetch in the skin shader, leaving the float stream intact.
                    if tpl.formats[28]==38 && tpl.strides[28]==4 && vb.channel_offsets[28]>=128 &&
                        torso.header_u32[31]==tpl.header_u32[31] {
                        // The skin program reads the packed normal from slot 18 instead of 19.
                        if tpl.header_u32[18]==0 && tpl.header_u32[19]&255==0x27 && torso.header_u32[18]&255==0x27 {
                            vb.bytes[72..76].copy_from_slice(&tpl.header_u32[19].to_le_bytes());
                        }
                        let mut count=0;
                        for slot in 0..23 {
                            let word=torso.header_u32[slot];
                            if word==0 {continue;}
                            if (28..=31).any(|ch|torso.formats[ch]==38 && torso.old_offsets[ch]==(word>>8)*2) {
                                let new=((vb.channel_offsets[28]>>1)<<8)|(word&255);
                                vb.bytes[slot*4..slot*4+4].copy_from_slice(&new.to_le_bytes());
                                count+=1;
                            }
                        }
                        crate::log!("Holo packed UV part {} mapped={count} torso={:x?} target={:x?}",cand.idx,&torso.header_u32[..24],&tpl.header_u32[..24]);
                    }
                    // Which source channel each shader input slot reads, torso vs this part, and
                    // (mode 2) the torso's whole slot table mirrored onto this part's channels.
                    let mode = NATIVE_LOWER_MIRROR.load(core::sync::atomic::Ordering::Relaxed);
                    if mode >= 1 {
                        let ch_of = |t: &SoaTemplate, w: u32| -> Option<usize> {
                            (w != 0).then(|| (0..52).find(|&c| t.formats[c] != 0 && t.old_offsets[c] == (w >> 8) * 2)).flatten()
                        };
                        let mut desc = alloc::string::String::new();
                        let mut changed = 0;
                        for slot in 0..23 {
                            let tw = torso.header_u32[slot];
                            let cur = u32::from_le_bytes(vb.bytes[slot * 4..slot * 4 + 4].try_into().ok()?);
                            let tch = ch_of(&torso, tw);
                            let lch = ch_of(&tpl, cur);
                            if tw != 0 || cur != 0 {
                                desc.push_str(&alloc::format!(
                                    " s{slot}:torso={:?}/f{:02x}/cf{} part={:?}/f{:02x}/cf{}",
                                    tch, tw & 255, tch.map_or(0, |c| torso.formats[c]),
                                    lch, cur & 255, lch.map_or(0, |c| tpl.formats[c])
                                ));
                            }
                            if mode < 2 || tch == lch && (tw & 255) == (cur & 255) {
                                continue;
                            }
                            let new = match tch {
                                None if tw == 0 => 0,
                                Some(c) if tpl.formats[c] == torso.formats[c] && tpl.strides[c] == torso.strides[c]
                                    && vb.channel_offsets[c] >= 128 && (vb.channel_offsets[c] as usize) < vb.bytes.len() =>
                                {
                                    ((vb.channel_offsets[c] >> 1) << 8) | (tw & 255)
                                }
                                _ => continue,
                            };
                            vb.bytes[slot * 4..slot * 4 + 4].copy_from_slice(&new.to_le_bytes());
                            changed += 1;
                        }
                        crate::log!("Holo slots part {} mode={mode} changed={changed}:{desc}", cand.idx);
                    }
                    // Colour-format channels we never write keep the original character's per-vertex
                    // data: her torso's on part 8, her trousers' here. Log the commonest values of
                    // each and (toml native_lower_fill) fill this part's with the torso's commonest.
                    let fill = NATIVE_LOWER_FILL.load(core::sync::atomic::Ordering::Relaxed);
                    let top = |base: usize, off: u32, count: u32| -> Vec<(u32, u32)> {
                        let mut h: Vec<(u32, u32)> = Vec::new();
                        for i in 0..count as usize {
                            let a = base + off as usize + i * 4;
                            if !crate::native_vehicle::is_readable(a, 4) {
                                break;
                            }
                            let v = unsafe { rd::<u32>(a) };
                            if let Some(e) = h.iter_mut().find(|e| e.0 == v) {
                                e.1 += 1;
                            } else if h.len() < 64 {
                                h.push((v, 1));
                            }
                        }
                        h.sort_by(|a, b| b.1.cmp(&a.1));
                        h.truncate(4);
                        h
                    };
                    let mut info = alloc::string::String::new();
                    for c in [16usize, 17, 24, 25, 26] {
                        if torso.formats[c] != 28 || torso.strides[c] != 4 || tpl.formats[c] != 28 || tpl.strides[c] != 4 {
                            continue;
                        }
                        let t = top(src.gd.vb_gpu_addr, torso.old_offsets[c], torso.orig_vert_count);
                        let p = top(cand.gd.vb_gpu_addr, tpl.old_offsets[c], tpl.orig_vert_count);
                        info.push_str(&alloc::format!(" ch{c}: torso {:08x?} part {:08x?};", t, p));
                        if (fill >> c) & 1 != 0 {
                            if let Some(&(v, _)) = t.first() {
                                let start = vb.channel_offsets[c] as usize;
                                let n = vb.vert_count as usize;
                                if start >= 128 && start + n * 4 <= vb.bytes.len() {
                                    for i in 0..n {
                                        vb.bytes[start + i * 4..start + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
                                    }
                                    info.push_str(&alloc::format!(" filled ch{c}={v:08x};"));
                                }
                            }
                        }
                    }
                    crate::log!("Holo colour channels part {}:{info}", cand.idx);
                }
                let md_bytes = md_words.len() * 4;
                crate::log!("Motion size part {} verts={}/{} md={md_bytes}/{md_len}",cand.idx,order.len(),tpl.orig_vert_count);
                crate::dlog!(
                    "native_mesh: multi part comp[{}] verts={} tris={} vb {}/{} md {}/{}",
                    cand.idx, order.len(), tris.len(), vb.bytes.len(), vb_len, md_bytes, md_len
                );
                if vb.bytes.len() > vb_len || md_bytes > md_len {
                    let fit = (vb_len as f32 / vb.bytes.len() as f32).min(md_len as f32 / md_bytes as f32);
                    scale[ci] *= fit * 0.95;
                    overflow = true;
                }
                built_parts.push(Built { ci, order_len: order.len(), order, tris: tris.len(), vb, md_words, md_hdr });
            }
            if !overflow {
                fitted = true;
                break;
            }
        }
        if !fitted {
            set_install_note(alloc::format!(
                "the model ({} triangles, {} vertices) does not fit the character's outfit buffers",
                tri_count, n
            ));
            return None;
        }
        // Worst palette cost of the groups on each part (0 = every joint on its own bone).
        let split: Vec<String> = built_parts
            .iter()
            .map(|b| {
                let worst = (0..groups.len())
                    .filter(|&g| groups[g].iter().any(|&t| last_tri_host.get(t) == Some(&b.ci)))
                    .map(|g| group_cost[g][b.ci])
                    .fold(0.0f32, f32::max);
                alloc::format!("comp[{}] {}v/{}t cost<={worst:.1}", cands[b.ci].idx, b.order_len, b.tris)
            })
            .collect();
        crate::log!("native_mesh: split over {} outfit parts: {}", built_parts.len(), split.join(", "));

        if asset.indices.len()==15745*3 && (motion_pair.is_none() || built_parts.len()!=2 ||
            comp_slot!=nm::COMP_DRW_HD || NATIVE_MINIMAL.load(core::sync::atomic::Ordering::Relaxed)) {
            set_install_note(String::from("no skinned outfit part pair for private Holo geometry"));
            return None;
        }
        let mut private=Vec::new();
        let mut parts: Vec<HostPatch> = Vec::new();
        let mut hosts_used: Vec<usize> = Vec::new();
        let mut sgs_all: Vec<usize> = Vec::new();
        for b in &built_parts {
            let cand = &cands[b.ci];
            let (vb_len, md_len, md_cpu) = room[b.ci];
            if !plausible(md_cpu) || !plausible(cand.gd.vb_gpu_addr) {
                for p in parts.drain(..) {
                    p.restore();
                }
                set_install_note(alloc::format!("comp[{}] has no CPU copy of its buffers", cand.idx));
                return None;
            }
            let built = &b.vb;
            let md_bytes = unsafe { core::slice::from_raw_parts(b.md_words.as_ptr() as *const u8, b.md_words.len() * 4) };
            let md_hdr = b.md_hdr;
            let mut vcl_offsets = [0u32; 52];
            for ch in 0..52 {
                vcl_offsets[ch] = unsafe { rd::<u32>(cand.vcl + nm::VCL_OFFSETS + ch * 4) };
            }
            let orig_geom_count = if plausible(cand.model) {
                unsafe { rd::<u16>(cand.model + nm::MODEL_GEOM_COUNT) }
            } else {
                0
            };
            let lod0 = unsafe { rd::<usize>(cand.drw + nm::DRAWABLE_LODS) };
            let (lod0, orig_lod_count) = if plausible(lod0) && crate::native_vehicle::is_readable(lod0, 0x10) {
                let n = unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) };
                let arr = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
                let first = if plausible(arr) { unsafe { rd::<usize>(arr) } } else { 0 };
                let geoms: Vec<u16> = (0..n.min(16) as usize)
                    .map(|i| {
                        let m = if plausible(arr) { unsafe { rd::<usize>(arr + i * 8) } } else { 0 };
                        if plausible(m) { unsafe { rd::<u16>(m + nm::MODEL_GEOM_COUNT) } } else { 0 }
                    })
                    .collect();
                let chans = unsafe { SoaTemplate::from_live(cand.gd.vdecl, cand.gd.vb) }
                    .map(|t| {
                        (0..52usize)
                            .filter(|&c| t.attr_mask & (1u64 << c) != 0)
                            .map(|c| alloc::format!("{c}:{}/{}", t.formats[c], t.strides[c]))
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                crate::log!(
                    "native_mesh: comp[{}] LOD0 has {n} models (geoms {geoms:?}); ours is model 0: {}; channels {chans}",
                    cand.idx,
                    first == cand.model
                );
                if let Some(t) = unsafe { SoaTemplate::from_live(cand.gd.vdecl, cand.gd.vb) } {
                    if t.attr_mask & (1u64 << 33) != 0 && t.strides[33] == 16 {
                        let at = cand.gd.vb_gpu_addr + t.old_offsets[33] as usize;
                        let v: Vec<[f32; 4]> = (0..3usize)
                            .filter(|k| crate::native_vehicle::is_readable(at + k * 16, 16))
                            .map(|k| unsafe { rd::<[f32; 4]>(at + k * 16) })
                            .collect();
                        crate::log!("native_mesh: comp[{}] original ch33 (first verts) {v:?}", cand.idx);
                    }
                    if t.attr_mask & (1u64 << 31) != 0 && t.strides[31] == 8 {
                        let at = cand.gd.vb_gpu_addr + t.old_offsets[31] as usize;
                        let nv = (unsafe { rd::<u32>(cand.vcl + nm::VCL_VERT_COUNT) } >> 10).min(4000) as usize;
                        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
                        let mut first = Vec::new();
                        for k in 0..nv {
                            if !crate::native_vehicle::is_readable(at + k * 8, 8) {
                                break;
                            }
                            let v = unsafe { rd::<[f32; 2]>(at + k * 8) };
                            if k < 6 {
                                first.push(v);
                            }
                            for a in 0..2 {
                                lo[a] = lo[a].min(v[a]);
                                hi[a] = hi[a].max(v[a]);
                            }
                        }
                        crate::log!("native_mesh: comp[{}] original ch31 first {first:?} range {lo:?}..{hi:?} over {nv}", cand.idx);
                    }
                }
                if first == cand.model { (lod0, n) } else { (0, 0) }
            } else {
                (0, 0)
            };
            let mut patch = HostPatch {
                drawable:cand.drw,
                private_entry:None, flex:None,
                lod0,
                orig_lod_count,
                vb_cpu: cand.gd.vb_gpu_addr,
                vb_backup: unsafe { core::slice::from_raw_parts(cand.gd.vb_gpu_addr as *const u8, vb_len) }.to_vec(),
                md_cpu,
                md_gpu: cand.gd.meshlet_gpu_addr,
                md_backup: unsafe { core::slice::from_raw_parts(md_cpu as *const u8, md_len) }.to_vec(),
                vcl: cand.vcl,
                vcl_offsets,
                vcl_count: unsafe { rd::<u32>(cand.vcl + nm::VCL_VERT_COUNT) },
                meshlet_data: cand.gd.meshlet_data,
                md_header: cand.gd.meshlet_header,
                model: cand.model,
                orig_geom_count,
                installed_header: md_hdr,
                installed_vb_head: {
                    let mut h = [0u8; 64];
                    let n = built.bytes.len().min(64);
                    h[..n].copy_from_slice(&built.bytes[..n]);
                    h
                },
            };
            if crate::debug::enabled() {
                crate::log!(
                    "native_mesh: baseline comp[{}] {}",
                    cand.idx,
                    verify_host_buffers(cand.gd.vb_gpu_addr, cand.vcl, md_cpu)
                );
            }
            if crate::debug::enabled() {
                // Where the game's own vertices sit per bone (dominant weight), against the bone's
                // default-pose joint: tells whether the mesh is modelled in the default pose.
                if let Some(t) = unsafe { SoaTemplate::from_live(cand.gd.vdecl, cand.gd.vb) } {
                    let vb = cand.gd.vb_gpu_addr;
                    let nv = (unsafe { rd::<u32>(cand.vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
                    let pal0 = model_palette(cand.model);
                    let (s16, s20) = (t.strides[16] as usize, t.strides[20] as usize);
                    let (o0, o16, o20) = (t.old_offsets[0] as usize, t.old_offsets[16] as usize, t.old_offsets[20] as usize);
                    if nv > 0 && s16 == 4 && (s20 == 4 || s20 == 8 || s20 == 16) && !pal0.is_empty() {
                        let mut acc: Vec<([f64; 3], usize)> = alloc::vec![([0.0; 3], 0); pal0.len()];
                        for i in 0..nv {
                            let w = unsafe { rd::<[u8; 4]>(vb + o16 + i * 4) };
                            let mut best = 0usize;
                            for k in 1..4 {
                                if w[k] > w[best] {
                                    best = k;
                                }
                            }
                            let slot = unsafe {
                                match s20 {
                                    4 => rd::<[u8; 4]>(vb + o20 + i * 4)[best] as usize,
                                    8 => rd::<[u16; 4]>(vb + o20 + i * 8)[best] as usize,
                                    _ => rd::<[u32; 4]>(vb + o20 + i * 16)[best] as usize,
                                }
                            };
                            if slot >= pal0.len() {
                                continue;
                            }
                            let v = decode_position(vb, o0, i);
                            let b = [v[2], v[1], v[0]];
                            let e = &mut acc[slot];
                            for a in 0..3 {
                                e.0[a] += b[a] as f64;
                            }
                            e.1 += 1;
                        }
                        let mut parts = Vec::new();
                        for (j, id) in joint_ids.iter().enumerate() {
                            let Some(id) = *id else { continue };
                            if !recognised.get(j).copied().unwrap_or(false) {
                                continue;
                            }
                            let Some(k) = pal0.iter().position(|&x| x == id) else { continue };
                            let (sum, n) = acc[k];
                            if n == 0 {
                                continue;
                            }
                            let m = [sum[0] / n as f64, sum[1] / n as f64, sum[2] / n as f64];
                            let bj = skeleton_bone_index(skel, id).and_then(|i| binds.get(i as usize).copied().flatten()).unwrap_or([0.0; 3]);
                            parts.push(alloc::format!(
                                "{}:n{} mean({:.2},{:.2},{:.2}) joint({:.2},{:.2},{:.2})",
                                asset.joint_names.get(j).map(|s| s.as_str()).unwrap_or("?"),
                                n, m[0], m[1], m[2], bj[0], bj[1], bj[2]
                            ));
                        }
                        crate::log!("native_mesh: game verts comp[{}] per bone: {}", cand.idx, parts.join(" | "));
                        let mut big: Vec<(usize, usize)> = acc.iter().enumerate().filter(|(_, e)| e.1 >= 40).map(|(k, e)| (k, e.1)).collect();
                        big.sort_by(|x, y| y.1.cmp(&x.1));
                        let rows: Vec<String> = big
                            .iter()
                            .map(|&(k, n)| {
                                let (sum, _) = acc[k];
                                let m = [sum[0] / n as f64, sum[1] / n as f64, sum[2] / n as f64];
                                let bi = skeleton_bone_index(skel, pal0[k]).map(|i| i as usize);
                                let bj = bi.and_then(|i| binds.get(i).copied().flatten()).unwrap_or([0.0; 3]);
                                let par = bi.and_then(|i| parents.get(i).copied().flatten()).and_then(|p| binds.get(p).copied().flatten()).unwrap_or([0.0; 3]);
                                alloc::format!("slot{k} bone{:#x} n{n} mean({:.2},{:.2},{:.2}) joint({:.2},{:.2},{:.2}) parent({:.2},{:.2},{:.2})", pal0[k], m[0], m[1], m[2], bj[0], bj[1], bj[2], par[0], par[1], par[2])
                            })
                            .collect();
                        crate::log!("native_mesh: game verts comp[{}] busiest bones: {}", cand.idx, rows.join(" | "));
                    } else {
                        crate::log!("native_mesh: game verts comp[{}]: layout s16={s16} s20={s20} nv={nv}", cand.idx);
                    }
                }
            }
            if motion_pair.is_some() {
                let at=entries_ptr+cand.idx*nm::COMP_ENTRY_STRIDE+nm::COMP_DRW_HD;
                if comp_slot!=nm::COMP_DRW_HD || rd_chk::<usize>(at)!=Some(cand.drw) || !crate::native_vehicle::is_writable(at,8) {return None;}
                let (dst,m,owner)=unsafe{player_mesh(cand.drw,cand.model,&cand.gd,cand.vcl,built,md_bytes,md_hdr)}?;
                private.push((cand.idx,dst,m));
                patch.private_entry=Some((at,dst));
                patch.flex=Flex::new(owner,built,&b.order,asset,&cand.map, &unsafe {SoaTemplate::from_live(cand.gd.vdecl,cand.gd.vb)?});
            } else {
            unsafe {
                core::ptr::copy_nonoverlapping(built.bytes.as_ptr(), cand.gd.vb_gpu_addr as *mut u8, built.bytes.len());
                core::ptr::copy_nonoverlapping(md_bytes.as_ptr(), md_cpu as *mut u8, md_bytes.len());
                for ch in 0..52 {
                    if built.channel_offsets[ch] != 0 {
                        wr::<u32>(cand.vcl + nm::VCL_OFFSETS + ch * 4, built.channel_offsets[ch]);
                    }
                }
                wr::<u32>(cand.vcl + nm::VCL_VERT_COUNT, (built.vert_count << 10) | (patch.vcl_count & 0x3FF));
                wr::<u64>(cand.gd.meshlet_data + nm::MD_HEADER, md_hdr);
                if plausible(cand.model) && orig_geom_count > 1 && !NATIVE_MINIMAL.load(core::sync::atomic::Ordering::Relaxed) {
                    wr::<u16>(cand.model + nm::MODEL_GEOM_COUNT, 1);
                }
                if plausible(patch.lod0) && patch.orig_lod_count > 1 && !NATIVE_MINIMAL.load(core::sync::atomic::Ordering::Relaxed) {
                    wr::<u16>(patch.lod0 + nm::LOD_COUNT, 1);
                }
            }
            let (rvb, rmd) = patch.refresh();
            crate::log!(
                "native_mesh: comp[{}] pushed to GPU copies: vb={:#x} md={:#x} (md cpu={:#x} gpu={:#x})",
                cand.idx, rvb.unwrap_or(u64::MAX), rmd.unwrap_or(u64::MAX), md_cpu, cand.gd.meshlet_gpu_addr
            );
            if crate::debug::enabled() {
                crate::log!(
                    "native_mesh: verify comp[{}] {}",
                    cand.idx,
                    verify_host_buffers(cand.gd.vb_gpu_addr, cand.vcl, md_cpu)
                );
            }
            }
            parts.push(patch);
            hosts_used.push(cand.idx);
            for &sg in cand.sgs.iter().take(1) {
                if !sgs_all.contains(&sg) {
                    sgs_all.push(sg);
                }
            }
        }
        if parts.is_empty() {
            return None;
        }
        let comp_guard = hide_ped_components_keep(ped, &hosts_used)?;
        // Point MID and LOW LODs of every HD host component at its swapped HD drawable so
        // zooming out never reverts to unpatched stock clothing.
        let mut saved_lods = Vec::new();
        if comp_slot == nm::COMP_DRW_HD && !NATIVE_MINIMAL.load(core::sync::atomic::Ordering::Relaxed) {
            for rdp in render_data_ptrs(dh) {
                let cc = (unsafe { rd::<u32>(rdp + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
                let expanded = unsafe { rd::<usize>(rdp + nm::RD_COMP_ENTRIES) };
                for (ep,stride) in [(expanded,nm::COMP_ENTRY_STRIDE),(rd_chk::<usize>(rdp+0x30).unwrap_or(0),0x50)] {
                if stride==0x50 && (private.is_empty() || rd_chk::<u32>(rdp+0x28)!=Some(cc as u32) || ep==expanded){continue;}
                if !plausible(ep) {
                    continue;
                }
                for b in &built_parts {
                    let cand = &cands[b.ci];
                    if cand.idx >= cc {
                        continue;
                    }
                    let entry_addr = ep + cand.idx * stride;
                    if !crate::native_vehicle::is_writable(entry_addr,stride){continue;}
                    if stride==0x50 {
                        let live=expanded+cand.idx*nm::COMP_ENTRY_STRIDE;
                        if rd_chk::<usize>(entry_addr+nm::COMP_DRW_HD)!=Some(cand.drw)
                            || rd_chk::<usize>(entry_addr+nm::COMP_SG_HD)!=rd_chk::<usize>(live+nm::COMP_SG_HD){continue;}
                        crate::log!("Private outfit source {} matched",cand.idx);
                    }
                    if crate::native_vehicle::is_readable(entry_addr, nm::COMP_ENTRY_STRIDE) {
                        let q: Vec<u64> = (0..12).map(|i| unsafe { rd::<u64>(entry_addr + i * 8) }).collect();
                        crate::log!("Holo comp entry rd={rdp:#x} idx={} cc={cc} {:x?}", cand.idx, q);
                    }
                    unsafe {
                        let orig_drw_mid = rd::<usize>(entry_addr + nm::COMP_DRW_MID);
                        let orig_sg_mid = rd::<usize>(entry_addr + nm::COMP_SG_MID);
                        let orig_drw_low = rd::<usize>(entry_addr + nm::COMP_DRW_LOW);
                        let orig_sg_low = rd::<usize>(entry_addr + nm::COMP_SG_LOW);
                        let original = rd::<usize>(entry_addr + nm::COMP_SG_HD);
                        let torso = (|| {
                            if !matches!(cand.idx,12|13) || !hosts_used.contains(&8) || cc<=8 ||
                                rd::<usize>(entry_addr+nm::COMP_DRW_HD)!=cand.drw {return None;}
                            let donor=ep+8*nm::COMP_ENTRY_STRIDE;
                            let src=cands.iter().find(|c|c.idx==8)?;
                            let sg=rd::<usize>(donor+nm::COMP_SG_HD);
                            if rd::<usize>(donor+nm::COMP_DRW_HD)!=src.drw || !src.sgs.contains(&sg) || !plausible(sg) || sg==original {return None;}
                            let count=rd_chk::<u16>(sg+nm::SG_COUNT)?;
                            if count!=1 || (plausible(original) && rd_chk::<u16>(original+nm::SG_COUNT)?!=1){return None;}
                            let arr=rd_chk::<usize>(sg+nm::SG_SHADERS)?;
                            let sh=rd_chk::<usize>(arr)?;
                            if !plausible(sh){return None;}
                            shader_var_slot(sh,HASH_MATERIAL_COLOR,VAR_TYPE_TEXTURE)?;
                            Some((original,donor,src.drw,sg,cand.drw))
                        })();
                        let mut hd_sg=original;
                        if let Some((_,_,_,sg,_))=torso {
                            wr::<usize>(entry_addr+nm::COMP_SG_HD,sg);
                            hd_sg=sg;
                        }
                        if matches!(cand.idx,12|13){crate::log!("Holo torso shader part {} original={original:#x} active={hd_sg:#x} shared={}",cand.idx,torso.is_some());}
                        let target=private.iter().find(|x|x.0==cand.idx).map(|x|x.1).unwrap_or(cand.drw);
                        if target!=cand.drw {
                            if rd::<usize>(entry_addr+nm::COMP_DRW_HD)!=cand.drw {continue;}
                            wr::<usize>(entry_addr+nm::COMP_DRW_HD,target);
                        }
                        saved_lods.push(SavedCompLods {
                            source_list:stride==0x50, private:(target!=cand.drw).then_some((cand.drw,target)),
                            material_link: torso.and_then(|(_,_,src,inst,host)| {
                                let addr=host+nm::DRAWABLE_SHADER_GROUP;
                                let orig=rd_chk::<usize>(addr)?;
                                // native_link_instance: the torso's live instance group (what the
                                // torso itself renders with) instead of its drawable's default one.
                                let donor=if NATIVE_LINK_INSTANCE.load(core::sync::atomic::Ordering::Relaxed) {inst}
                                    else {rd_chk::<usize>(src+nm::DRAWABLE_SHADER_GROUP)?};
                                if orig==donor || !cand.sgs.contains(&orig) || !plausible(donor)
                                    || !crate::native_vehicle::is_writable(addr,8)
                                    || rd_chk::<u16>(orig+nm::SG_COUNT)?!=1
                                    || rd_chk::<u16>(donor+nm::SG_COUNT)?!=1 {return None;}
                                let sh=rd_chk::<usize>(rd_chk::<usize>(donor+nm::SG_SHADERS)?)?;
                                if !plausible(sh){return None;}
                                shader_var_slot(sh,HASH_MATERIAL_COLOR,VAR_TYPE_TEXTURE)?;
                                wr::<usize>(addr,donor);
                                crate::log!("Holo drawable part {} original={orig:#x} torso={donor:#x} verified={}",cand.idx,rd::<usize>(addr)==donor);
                                Some((orig,donor))
                            }),
                            torso,
                            entry_addr,
                            orig_drw_mid,
                            orig_sg_mid,
                            orig_drw_low,
                            orig_sg_low,
                        });
                        if stride==0x50 {continue;}
                        wr::<usize>(entry_addr + nm::COMP_DRW_MID, target);
                        wr::<usize>(entry_addr + nm::COMP_DRW_LOW, target);
                        if plausible(hd_sg) {
                            wr::<usize>(entry_addr + nm::COMP_SG_MID, hd_sg);
                            wr::<usize>(entry_addr + nm::COMP_SG_LOW, hd_sg);
                        }
                    }
                }
            }
        }
            }
        let direct_backup = if NATIVE_HIDE_DIRECT.load(core::sync::atomic::Ordering::Relaxed) {
            let drw = unsafe { rd::<usize>(dh + nm::DH_DRAWABLE) };
            plausible(drw).then(|| {
                let orig = unsafe { rd::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS) };
                unsafe { wr::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS, [0; 4]) };
                (drw, orig)
            })
        } else {
            None
        };

        // Textures: baked / palette diffuse + flat normal + neutral specular.
        let solid = |name: &str, px: [u8; 4]| -> Option<RuntimeTexture> {
            let mut v = Vec::with_capacity(64);
            for _ in 0..16 {
                v.extend_from_slice(&px);
            }
            g.create_texture(name, 4, 4, &v).ok()
        };
        let (pending_tex, pending_aux) = if let Some((t, aux)) = shared {
            (Some(t), aux)
        } else {
        let pending_aux = [
            solid(&alloc::format!("{tex_name}_n"), [128, 128, 255, 255]),
            solid(&alloc::format!("{tex_name}_s"), [40, 40, 40, 255]),
        ];
        let pending_tex = if let Some((w, h, px)) = baked {
            if NATIVE_LINEAR_TEX.load(core::sync::atomic::Ordering::Relaxed) {
                // The colour views read our texels as linear light: an sRGB image comes out
                // washed out (pale skin, tan hair) unless it is linearised first.
                let lin: Vec<u8> = px
                    .chunks_exact(4)
                    .flat_map(|c| [SRGB_TO_LINEAR[c[0] as usize], SRGB_TO_LINEAR[c[1] as usize], SRGB_TO_LINEAR[c[2] as usize], c[3]])
                    .collect();
                g.create_texture(tex_name, w, h, &lin).ok()
            } else {
                g.create_texture(tex_name, w, h, px).ok()
            }
        } else if let Some((pal, _)) = palette.as_ref() {
            let mut px = Vec::with_capacity(256 * 2 * 4);
            for _row in 0..2 {
                for k in 0..256 {
                    px.extend_from_slice(&pal.get(k).copied().unwrap_or([255, 255, 255, 255]));
                }
            }
            g.create_texture(tex_name, 256, 2, &px).ok()
        } else {
            solid(tex_name, [255, 255, 255, 255])
        };
        (pending_tex, pending_aux)
        };
        // Silence components listed in NATIVE_KILL_MASK (every LOD0 geometry: meshlet count 0).
        let kill = NATIVE_KILL_MASK.load(core::sync::atomic::Ordering::Relaxed);
        let mut killed = Vec::new();
        for i in 0..comp_count {
            if (kill >> i) & 1 == 0 || hosts_used.contains(&i) {
                continue;
            }
            let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
            for off in [nm::COMP_DRW_HD, nm::COMP_DRW_MID, nm::COMP_DRW_LOW] {
                let drw = unsafe { rd::<usize>(entry + off) };
                if !plausible(drw) {
                    continue;
                }
                let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
                let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
                let mcnt = if plausible(lod0) { (unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) }) as usize } else { 0 };
                for mi in 0..mcnt.min(8) {
                    let model = if plausible(models) { unsafe { rd::<usize>(models + mi * 8) } } else { 0 };
                    let Some(md) = inspect_model(model) else { continue };
                    let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
                    for gi in 0..(md.geom_count as usize).min(16) {
                        let Some(gd) = inspect_geometry(unsafe { rd::<usize>(geoms + gi * 8) }) else { continue };
                        if plausible(gd.meshlet_data) && !killed.iter().any(|(m, _)| *m == gd.meshlet_data) {
                            killed.push((gd.meshlet_data, gd.meshlet_header));
                            unsafe { wr::<u64>(gd.meshlet_data + nm::MD_HEADER, gd.meshlet_header & !0x7FFF) };
                        }
                    }
                }
            }
        }
        // Extra drawables (hair, lashes...) named by render-data paths in NATIVE_HIDE_PATHS:
        // each path is `off` (`*(rd + off)`) or `off+off2` (`*(*(rd + off) + off2)`).
        let mut hidden_drawables = Vec::new();
        let paths = *NATIVE_HIDE_PATHS.lock_or_default();
        for &(off, off2) in paths.iter().filter(|p| p.0 != usize::MAX) {
            let mut p = unsafe { rd::<usize>(rd_ptr + off) };
            if off2 != usize::MAX && plausible(p) {
                p = unsafe { rd::<usize>(p + off2) };
            }
            if plausible(p) && crate::native_vehicle::looks_like_drawable(p) {
                let orig = unsafe { rd::<[u32; 4]>(p + nm::DRAWABLE_BUCKET_MASKS) };
                unsafe { wr::<[u32; 4]>(p + nm::DRAWABLE_BUCKET_MASKS, [0; 4]) };
                hidden_drawables.push((p, orig));
            }
        }
        // Exact-bone palettes: written in place (array and each cached palette map), kept for restore.
        let mut remaps=Vec::new();
        let mut exact_restore: Vec<(usize, Vec<u32>)> = Vec::new();
        let mut exact_palmaps: Vec<(usize, Vec<u16>)> = Vec::new();
        let mut exact_keep: (Vec<(usize, Vec<u16>)>, Vec<(usize, Vec<u32>)>) = (Vec::new(), Vec::new());
        for (comp_idx, model, pal, orig_pal, orig_u16, own_u16) in exact_pals {
            if !hosts_used.contains(&comp_idx) || !plausible(model) {
                continue;
            }
            remaps.push((orig_u16.clone(),own_u16.clone()));
            let model=private.iter().find(|x|x.0==comp_idx).map(|x|x.2).unwrap_or(model);
            let ptr = unsafe { rd::<usize>(model + MODEL_BONE_PALETTE) };
            let writable = plausible(ptr)
                && viper_rt::sys::query(ptr).is_some_and(|r| r.writable() && ptr + pal.len() * 4 <= r.base + r.size);
            let pmaps = find_cached_palette_maps_for_want(dh, &orig_u16);
            unsafe {
                for &m in &pmaps {
                    let orig: Vec<u16> = (0..own_u16.len()).map(|k| rd::<u16>(m + k * 2)).collect();
                    for (k, &bi) in own_u16.iter().enumerate() {
                        wr::<u16>(m + k * 2, bi);
                    }
                    exact_palmaps.push((m, orig));
                    exact_keep.0.push((m, own_u16.clone()));
                }
                if writable {
                    for (k, &id) in pal.iter().enumerate() {
                        wr::<u32>(ptr + k * 4, id);
                    }
                    exact_restore.push((ptr, orig_pal));
                    exact_keep.1.push((ptr, pal.clone()));
                }
            }
            crate::log!("native_mesh: comp[{comp_idx}] exact palette written (array writable={writable}, cached maps={})", pmaps.len());
        }
        let (
            pal_model,
            orig_model_geom_count,
            own_palette,
            orig_palette_ptr,
            orig_matrix_count,
            palmap_backup,
            orig_pal_u16,
            own_pal_u16,
        ) = if let Some((comp_idx, model, pal, orig_u16, own_u16)) = multi_own_pal {
            if hosts_used.contains(&comp_idx) && plausible(model) {
                let pmaps = find_cached_palette_maps_for_want(dh, &orig_u16);
                let orig_ptr = unsafe { rd::<usize>(model + MODEL_BONE_PALETTE) };
                let orig_cnt = unsafe { rd::<u16>(model + nm::MODEL_MATRIX_COUNT) };
                let pal_writable = plausible(orig_ptr)
                    && viper_rt::sys::query(orig_ptr)
                        .is_some_and(|r| r.writable() && orig_ptr + pal.len() * 4 <= r.base + r.size);
                let mut backups = Vec::new();
                let mut saved_orig_ids: Option<Vec<u32>> = None;
                unsafe {
                    for &m in &pmaps {
                        let orig: Vec<u16> = (0..own_u16.len()).map(|k| rd::<u16>(m + k * 2)).collect();
                        for (k, &bi) in own_u16.iter().enumerate() {
                            wr::<u16>(m + k * 2, bi);
                        }
                        backups.push((m, orig));
                    }
                    if pal_writable {
                        let orig_ids: Vec<u32> = (0..pal.len()).map(|k| rd::<u32>(orig_ptr + k * 4)).collect();
                        for (k, &id) in pal.iter().enumerate() {
                            wr::<u32>(orig_ptr + k * 4, id);
                        }
                        saved_orig_ids = Some(orig_ids);
                    }
                }
                crate::dlog!(
                    "native_mesh: OWN_PALETTE_INPLACE comp[{comp_idx}] model={model:#x} orig_len={} own_len={} pmaps={} pal_writable={pal_writable}",
                    orig_u16.len(),
                    pal.len(),
                    pmaps.len()
                );
                (model, 0, saved_orig_ids, orig_ptr, orig_cnt, backups, orig_u16, own_u16)
            } else {
                (0, 0, None, 0, 0, Vec::new(), Vec::new(), Vec::new())
            }
        } else {
            (0, 0, None, 0, 0, Vec::new(), Vec::new(), Vec::new())
        };
        crate::dlog!(
            "native_mesh: MULTI SWAP INSTALLED ped={ped_ptr:#x} hosts={hosts_used:?} verts={n} killed={} hidden_drawables={}",
            killed.len(),
            hidden_drawables.len()
        );
        Some(Self {
            hidden_drawables,
            killed,
            parts,
            remaps,
            ped_ptr,
            hosts: hosts_used.clone(),
            host_comp_idx: hosts_used[0],
            host_drw: 0,
            host_sgs: sgs_all,
            comp_guard,
            saved_lods,
            model: pal_model,
            orig_model_geom_count,
            own_palette,
            orig_pal_u16,
            own_pal_u16,
            palmap_backup: { let mut v = palmap_backup; v.extend(exact_palmaps); v },
            exact_restore,
            exact_keep,
            direct_backup,
            in_place_backup: None,
            orig_palette_ptr,
            orig_matrix_count,
            saved_vb: SavedVbFull {
                vb: 0,
                vcl: 0,
                orig_elem_count: 0,
                orig_cpu_ptr: 0,
                orig_d3d_res: 0,
                orig_view: 0,
                orig_gpu_va: 0,
                orig_vcl_offsets: [0; 52],
                orig_vcl_vert_count: 0,
            },
            meshlet_data: 0,
            orig_md_buf: 0,
            orig_md_header: 0,
            new_vb_sga_buf: 0,
            new_md_sga_buf: 0,
            pending_tex,
            pending_aux,
            tex_bound: false,
            tex_backup: ShaderTextureBackup::default(),
            view_swaps: Vec::new(),
            neutral_swaps: Vec::new(),
            our_view: None,
            reasserts: 0,
            entity: ped.entity().live().unwrap_or(0),
        })
    }

    /// Polls the queued albedo `RuntimeTexture` and binds it onto `DiffuseTex` once ready.
    pub fn tick_texture(&mut self, g: &Game<'_>) {
        if self.render_data_moved(){return;}
        self.keep_hidden();
        if self.tex_bound {
            self.keep_views();
            return;
        }
        let Some(rt) = self.pending_tex else {
            self.tex_bound = true;
            return;
        };
        if !rt.is_ready(g) || self.pending_aux.iter().flatten().any(|t| !t.is_ready(g)) {
            return;
        }
        if let Some(tex_ptr) = resolve_runtime_texture_ptr(g, rt) {
            let aux = |t: Option<RuntimeTexture>| t.and_then(|t| resolve_runtime_texture_ptr(g, t));
            let bindings = TextureBindings {
                diffuse: Some(tex_ptr),
                bump: aux(self.pending_aux[0]),
                spec: aux(self.pending_aux[1]),
            };
            let mut total = 0usize;
            if crate::debug::enabled() {
                let mut seen: Vec<usize> = Vec::new();
                for &sg in &self.host_sgs {
                    if !seen.contains(&sg) {
                        seen.push(sg);
                        log_group_textures("orig", sg);
                    }
                }
            }
            for &sg in &self.host_sgs {
                total += bind_shader_group_textures(sg, bindings, &mut self.tex_backup);
                // Some ped shaders (e.g. soldiers' outfit shaders) have no DiffuseTex: their
                // colour comes from sampler 0x0149D3C3. Bind the colour there too.
                total += bind_shader_group_texture_hashes(sg, &[HASH_ALT_DIFFUSE], tex_ptr, &mut self.tex_backup);
                let extra: Vec<u32> = NATIVE_EXTRA_TEX
                    .iter()
                    .map(|h| h.load(core::sync::atomic::Ordering::Relaxed))
                    .filter(|&h| h != 0)
                    .collect();
                if !extra.is_empty() {
                    total += bind_shader_group_texture_hashes(sg, &extra, tex_ptr, &mut self.tex_backup);
                }
                // The game's shared detail samplers (tiling skin pores / cloth weave) drawn with
                // her UVs give a woolly look: this shader instance's slots get the flat map.
                let fm = NATIVE_FLAT_MASK.load(core::sync::atomic::Ordering::Relaxed);
                if let Some(flat) = bindings.bump {
                    let hs: Vec<u32> = [0x0CD2_7763u32, 0x7C00_55B9, 0xC1C0_1CC4]
                        .into_iter()
                        .enumerate()
                        .filter(|(b, _)| (fm >> b) & 1 != 0)
                        .map(|(_, h)| h)
                        .collect();
                    if !hs.is_empty() {
                        let n = bind_shader_group_texture_hashes(sg, &hs, flat, &mut self.tex_backup);
                        crate::log!("native_mesh: sg={sg:#x} detail samplers {hs:08x?} -> flat ({n} slots)");
                        total += n;
                    }
                }
            }
            crate::dlog!(
                "native_mesh: bound DiffuseTex={tex_ptr:#x} across {} shader slots",
                total
            );
            // Only the two HD shader instances from the player's outfit.
            // No descriptor writes, including the colour and normal maps.
            if self.parts.len()==2 {
                for &sg in &self.host_sgs {
                    let mut detail=0;
                    if let Some(flat)=bindings.bump {
                        detail=bind_shader_group_texture_hashes(sg,&[0x5078_6037,0xF758_9342,0x7190_CD19],flat,&mut self.tex_backup);
                    }
                    crate::log!("Holo material instance {sg:#x}, {detail} local detail slots, no global view writes");
                }
            } else {
                self.find_color_views(tex_ptr, bindings.bump);
            }
        } else {
            return;
        }
        self.tex_bound = true;
    }

    /// Restores the ped's original vertex buffer, meshlet buffer, component LODs,
    /// `model->geom_count`, shader textures, and component visibility masks.
    /// Drops the texture backups so [`restore`](Self::restore) leaves our textures bound: putting
    /// the old ones back makes the game release our views, which crashed on hot reload. Runtime
    /// textures are never freed implicitly, so they stay valid.
    /// Finds the textures the host shaders take their colour from ([`HASH_MATERIAL_COLOR`]) and
    /// notes their view records; [`keep_views`](Self::keep_views) shows our texture through them.
    fn find_color_views(&mut self, tex_ptr: usize, flat_tex: Option<usize>) {
        let Some((_, ours)) = view_record(tex_ptr) else {
            crate::log!("native_mesh: our texture {tex_ptr:#x} has no view record; skin colour stays");
            return;
        };
        self.our_view = Some(unsafe { rd::<[u8; VIEW_LEN]>(ours) });
        let mut seen: Vec<usize> = self.view_swaps.iter().map(|x|x.1).collect();
        seen.extend(self.neutral_swaps.iter().map(|x|x.1));
        for &sg in &self.host_sgs {
            if !plausible(sg) {
                continue;
            }
            let sh_arr = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
            let sh_cnt = (unsafe { rd::<u16>(sg + nm::SG_COUNT) } as usize).min(MAX_GROUP_SHADERS);
            if !plausible(sh_arr) {
                continue;
            }
            for si in 0..sh_cnt {
                let sh = unsafe { rd::<usize>(sh_arr + si * 8) };
                if !plausible(sh) {
                    continue;
                }
                let data = unsafe { rd::<usize>(sh + nm::SHADER_DATA) };
                // 0xCDB6A6B5 on every skin shader; 0x12F4EBEB is the same skin texture on the
                // body but the face's own colour map on the head shaders.
                let cm = NATIVE_COLOR_MASK.load(core::sync::atomic::Ordering::Relaxed);
                for (bit, hash) in [HASH_MATERIAL_COLOR, 0x12F4_EBEB, 0x0814_A7FC].into_iter().enumerate() {
                if (cm >> bit) & 1 == 0 {
                    continue;
                }
                let Some(slot) = shader_var_slot(sh, hash, VAR_TYPE_TEXTURE) else { continue };
                let p = instance_get_texture_view(data, slot);
                match view_record(p) {
                    Some((tex, at)) if tex!=0 && at != ours && !seen.contains(&at) && unsafe{rd::<u8>(at+11)}==0xc0 => {
                        seen.push(at);
                        let old = unsafe { rd::<[u8; VIEW_LEN]>(at) };
                        crate::log!(
                            "native_mesh: colour view sg={sg:#x} shader[{si}] slot={slot} ptr={p:#x} texture={tex:#x} view={at:#x} words={:02x?}",
                            &old[4..]
                        );
                        self.view_swaps.push((tex, at, old));
                    }
                    Some(_) => {}
                    None => crate::log!("native_mesh: colour slot sg={sg:#x} shader[{si}] slot={slot} ptr={p:#x}: no view record"),
                }
                }
                // Jason's own detail maps (sampled with our UVs they paint his shirt's creases
                // and shading on her): the shader's flat default bump texture instead.
                let mask = NATIVE_NEUTRAL_MASK.load(core::sync::atomic::Ordering::Relaxed);
                let flat = shader_var_slot(sh, 0xD7C3_8241, VAR_TYPE_TEXTURE)
                    .and_then(|s| view_record(instance_get_texture_view(data, s)))
                    .map(|(_, at)| unsafe { rd::<[u8; VIEW_LEN]>(at) });
                if let Some(flat) = flat {
                    for (bit, hash) in [0x5078_6037u32, 0xF758_9342, 0x7190_CD19].into_iter().enumerate() {
                        if (mask >> bit) & 1 == 0 {
                            continue;
                        }
                        let Some(slot) = shader_var_slot(sh, hash, VAR_TYPE_TEXTURE) else { continue };
                        let p = instance_get_texture_view(data, slot);
                        let Some((tex, at)) = view_record(p) else { continue };
                        // Only a character's own (streamed) texture, never a shared default.
                        let old = unsafe { rd::<[u8; VIEW_LEN]>(at) };
                        if at == ours || seen.contains(&at) || old == flat || old[11] != 0xC0 {
                            continue;
                        }
                        seen.push(at);
                        crate::log!("native_mesh: detail view {hash:08x} sg={sg:#x} shader[{si}] texture={tex:#x} view={at:#x} -> flat default");
                        self.neutral_swaps.push((tex, at, old, flat));
                    }
                }
            }
        }
        // The outfit rows: each worn piece's real colour texture (a streamed handle, or a texture
        // object / link), which the per-draw texture lists are built from.
        for row in outfit_rows(self.entity) {
            let handle = unsafe { rd::<u64>(row + 0x18) };
            let tex = if handle >> 63 != 0 { streamed_texture(handle) } else { Some(handle as usize) };
            let Some(tex) = tex else { continue };
            match view_record(tex) {
                Some((t, at)) if t!=0 && at != ours && !seen.contains(&at) && unsafe{rd::<u8>(at+11)}==0xc0 => {
                    seen.push(at);
                    let old = unsafe { rd::<[u8; VIEW_LEN]>(at) };
                    crate::log!("native_mesh: colour view row={row:#x} texture={t:#x} view={at:#x} words={:02x?}", &old[4..]);
                    self.view_swaps.push((t, at, old));
                }
                Some(_) => {}
                None => crate::log!("native_mesh: outfit row {row:#x} colour {handle:#x}: no view record"),
            }
        }
        // A shared default group (the lower parts borrow the torso drawable's) can bind the skin
        // colour texture into normal / detail slots. Its view now shows our atlas, so those slots
        // would read orange/cream colour as normals and masks: give them the flat map instead.
        let sdm = NATIVE_SHARED_DETAIL_FLAT.load(core::sync::atomic::Ordering::Relaxed);
        let cm = NATIVE_COLOR_MASK.load(core::sync::atomic::Ordering::Relaxed);
        if let (true, Some(flat)) = (sdm != 0, flat_tex) {
            let swapped: Vec<usize> = self.view_swaps.iter().map(|s| s.1).collect();
            let mut done: Vec<usize> = Vec::new();
            for &sg in &self.host_sgs {
                if !plausible(sg) || done.contains(&sg) {
                    continue;
                }
                done.push(sg);
                let sh_arr = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
                let sh_cnt = (unsafe { rd::<u16>(sg + nm::SG_COUNT) } as usize).min(MAX_GROUP_SHADERS);
                if !plausible(sh_arr) {
                    continue;
                }
                let mut hs: Vec<u32> = Vec::new();
                for (bit, hash) in [0x0814_A7FCu32, 0x5078_6037, 0xF758_9342, 0x7190_CD19].into_iter().enumerate() {
                    if (sdm >> bit) & 1 == 0 || (hash == 0x0814_A7FC && (cm >> 2) & 1 != 0) {
                        continue;
                    }
                    let hit = (0..sh_cnt).any(|si| {
                        let sh = unsafe { rd::<usize>(sh_arr + si * 8) };
                        if !plausible(sh) {
                            return false;
                        }
                        let data = unsafe { rd::<usize>(sh + nm::SHADER_DATA) };
                        if !plausible(data) {
                            return false;
                        }
                        shader_var_slot(sh, hash, VAR_TYPE_TEXTURE)
                            .and_then(|s| view_record(instance_get_texture_view(data, s)))
                            .is_some_and(|(_, at)| swapped.contains(&at))
                    });
                    if hit {
                        hs.push(hash);
                    }
                }
                if !hs.is_empty() {
                    let n = bind_shader_group_texture_hashes(sg, &hs, flat, &mut self.tex_backup);
                    crate::log!("native_mesh: shared detail sg={sg:#x} {hs:08x?} held our colour -> flat {flat:#x} ({n} slots)");
                }
            }
        }
        // Every texture variable of every host shader, with the texture behind it: which ones
        // the face actually samples (diagnostic, once per install).
        for (hi, &sg) in self.host_sgs.iter().enumerate() {
            if !plausible(sg) {
                continue;
            }
            let sh_arr = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
            let sh_cnt = (unsafe { rd::<u16>(sg + nm::SG_COUNT) } as usize).min(MAX_GROUP_SHADERS);
            if !plausible(sh_arr) {
                continue;
            }
            for si in 0..sh_cnt {
                let sh = unsafe { rd::<usize>(sh_arr + si * 8) };
                if !plausible(sh) {
                    continue;
                }
                let tpl = unsafe { rd::<usize>(sh + nm::SHADER_TEMPLATE) };
                let eff = if plausible(tpl) { unsafe { rd::<usize>(tpl) } } else { 0 };
                let data = unsafe { rd::<usize>(sh + nm::SHADER_DATA) };
                if !plausible(eff) || !plausible(data) {
                    continue;
                }
                let lcnt = unsafe { rd::<u8>(eff + nm::EFFECT_LOCAL_COUNT) } as usize;
                let locals = unsafe { rd::<usize>(eff + nm::EFFECT_LOCALS) };
                if !plausible(locals) {
                    continue;
                }
                let mut line = alloc::format!("host[{hi}] sg={sg:#x} shader[{si}] eff={eff:#x}:");
                for li in 0..lcnt {
                    let lp = locals + li * 16;
                    if unsafe { rd::<u8>(lp + 12) } != VAR_TYPE_TEXTURE {
                        continue;
                    }
                    let name = unsafe { rd::<u32>(lp) };
                    let slot = unsafe { rd::<u16>(lp + 8) };
                    let v = instance_get_texture_view(data, slot);
                    let r = view_record(v).map(|(t, at)| {
                        let w = unsafe { rd::<[u8; 8]>(at + 4) };
                        alloc::format!("t={t:#x} v={at:#x}{} {:02x?}", if seen.contains(&at) { "*" } else { "" }, w)
                    });
                    line.push_str(&alloc::format!(" [{name:08x} {}]", r.unwrap_or_else(|| alloc::format!("p={v:#x}"))));
                }
                crate::log!("native_mesh: tex {line}");
                // Read-only: every other variable (floats, vectors) with the raw instance entry
                // and, when it points at readable memory, the first four floats there. Hosts that
                // share an effect but draw differently should differ here.
                let mut pl = alloc::format!("host[{hi}] sg={sg:#x} shader[{si}] sh_hdr={:08x?}:", unsafe { rd::<[u32; 8]>(sh) });
                for li in 0..lcnt {
                    let lp = locals + li * 16;
                    let ty = unsafe { rd::<u8>(lp + 12) };
                    if ty == VAR_TYPE_TEXTURE {
                        continue;
                    }
                    let name = unsafe { rd::<u32>(lp) };
                    let slot = unsafe { rd::<u16>(lp + 8) };
                    let meta = unsafe { rd::<[u8; 4]>(lp + 12) };
                    let ent_at = data + slot as usize * 8;
                    if !crate::native_vehicle::is_readable(ent_at, 8) {
                        continue;
                    }
                    let ent = unsafe { rd::<usize>(ent_at) };
                    let vals = if plausible(ent) && crate::native_vehicle::is_readable(ent, 16) {
                        let f = unsafe { rd::<[f32; 4]>(ent) };
                        alloc::format!("{:.3?}", f)
                    } else {
                        alloc::format!("{:.3?}", [f32::from_bits(ent as u32), f32::from_bits((ent >> 32) as u32)])
                    };
                    pl.push_str(&alloc::format!(" [{name:08x} t{ty} m{meta:02x?} s{slot} e={ent:#x} {vals}]"));
                }
                crate::log!("native_mesh: params {pl}");
            }
        }
        crate::log!(
            "native_mesh: {} skin colour textures will show the model's texture (ours view={ours:#x} words={:02x?})",
            self.view_swaps.len(),
            &self.our_view.unwrap()[4..]
        );
        self.keep_views();
    }

    /// Writes our view over each noted colour view whose texture still owns it (streaming may
    /// rewrite a view; a texture let go gives its view to another).
    fn keep_views(&mut self) {
        for &(tex, at, old, flat) in &self.neutral_swaps {
            if tex != 0 && view_record(tex).map(|v| v.1) != Some(at) {
                continue;
            }
            if unsafe { rd::<[u8; VIEW_LEN]>(at) } == old {
                unsafe { wr::<[u8; VIEW_LEN]>(at, flat) };
                let _ = gpu_refresh(at, VIEW_LEN);
            }
        }
        let Some(new) = self.our_view else { return };
        for &(tex, at, old) in &self.view_swaps {
            if tex != 0 && view_record(tex).map(|v| v.1) != Some(at) {
                continue;
            }
            if unsafe { rd::<[u8; VIEW_LEN]>(at) } == old {
                unsafe { wr::<[u8; VIEW_LEN]>(at, new) };
                let _ = gpu_refresh(at, VIEW_LEN);
            }
        }
    }

    /// Re-applies what hides the original character when the game resets it: component
    /// visibility, the low-LOD list, and the host components' MID/LOW drawables (pinned to HD).
    /// Diagnostic: logs the player's draw handler, render data, component drawables and outfit
    /// rows whenever they change (weapon on back brought the stock outfit back).
    fn watch_outfit(&self) {
        use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
        static TICK: AtomicU32 = AtomicU32::new(0);
        static LAST: AtomicU64 = AtomicU64::new(0);
        static LINES: AtomicU32 = AtomicU32::new(0);
        if TICK.fetch_add(1, Relaxed) % 10 != 0 || LINES.load(Relaxed) > 1500 { return; }
        let ok = |a: usize, n: usize| plausible(a) && crate::native_vehicle::is_readable(a, n);
        let mut h: u64 = 0xcbf29ce484222325;
        let mut mix = |v: u64| { h ^= v; h = h.wrapping_mul(0x100000001b3); };
        let mut text = String::new();
        let dh = if ok(self.ped_ptr, g::ENTITY_DRAWABLE + 8) { unsafe { rd::<usize>(self.ped_ptr + g::ENTITY_DRAWABLE) } } else { 0 };
        mix(dh as u64);
        text.push_str(&alloc::format!("dh={dh:#x} (install dh={:#x})", self.comp_guard.draw_handler));
        for rdp in render_data_ptrs(dh) {
            let (cc, ep, mask, low) = unsafe { (
                (rd::<u32>(rdp + nm::RD_COMP_COUNT) as usize).min(MAX_PED_COMPONENTS),
                rd::<usize>(rdp + nm::RD_COMP_ENTRIES),
                rd::<[u32; 2]>(rdp + nm::RD_HIDDEN_MASK),
                rd::<i32>(rdp + nm::RD_LOW_LOD_COUNT)) };
            let known = self.comp_guard.backups.iter().any(|b| b.render_data == rdp);
            mix(rdp as u64); mix(cc as u64); mix(ep as u64);
            text.push_str(&alloc::format!(" | rd={rdp:#x} known={known} cc={cc} entries={ep:#x} mask={mask:08x?} low={low}:"));
            if !ok(ep, cc * nm::COMP_ENTRY_STRIDE) { continue; }
            for i in 0..cc {
                let e = ep + i * nm::COMP_ENTRY_STRIDE;
                let (drw, sg, fl) = unsafe { (rd::<usize>(e + nm::COMP_DRW_HD), rd::<usize>(e + nm::COMP_SG_HD), rd::<u8>(e + nm::COMP_FLAGS)) };
                mix(drw as u64);
                if !self.hosts.contains(&i) { mix(sg as u64); }
                if drw != 0 { text.push_str(&alloc::format!(" {i}:{drw:#x}/{sg:#x}/f{fl:x}")); }
            }
        }
        let rows = outfit_rows(self.entity);
        text.push_str(&alloc::format!(" | rows={}", rows.len()));
        for r in &rows {
            let c = if ok(*r + 0x18, 8) { unsafe { rd::<usize>(*r + 0x18) } } else { 0 };
            mix(*r as u64); mix(c as u64);
            text.push_str(&alloc::format!(" {r:#x}:{c:#x}"));
        }
        if LAST.swap(h, Relaxed) != h {
            LINES.fetch_add(1, Relaxed);
            crate::log!("native_mesh: OUTFIT WATCH {text}");
        }
    }

    /// Whether the game has given the character new render data (a weapon slung on the back
    /// does this, and it stays after the weapon is gone): what we hid and rebound then belongs
    /// to the old render data, which the game may free.
    pub fn render_data_moved(&self) -> bool {
        let now=render_data_ptrs(self.comp_guard.draw_handler);
        let old=&self.comp_guard.backups;
        if now.is_empty() || old.len()!=now.len(){return true;}
        for r in now {
            let Some(b)=old.iter().find(|b|b.render_data==r) else{return true};
            if rd_chk::<usize>(r+0x30)!=Some(b.source_entries)
              || rd_chk::<u32>(r+nm::RD_COMP_COUNT).map(|n|n as usize)!=Some(b.entry_flags.len())
              || rd_chk::<usize>(r+nm::RD_COMP_ENTRIES)!=b.entry_flags.first().map(|v|v.0){return true;}
            for (part,&idx) in self.parts.iter().zip(&self.hosts){
                let Some(&(e,_))=b.entry_flags.get(idx) else{return true};
                let expected=part.private_entry.map(|(_,dst)|dst).unwrap_or(part.drawable);
                if part.private_entry.is_some() && (!plausible(b.source_entries) ||
                    rd_chk::<usize>(b.source_entries+idx*0x50+nm::COMP_DRW_HD)!=Some(expected)){return true;}
                if rd_chk::<usize>(e+nm::COMP_DRW_HD)!=Some(expected)
                   || !rd_chk::<usize>(e+nm::COMP_SG_HD).is_some_and(|v|self.host_sgs.contains(&v)){return true;}
            }
        }
        false
    }

    // A fresh outfit may reorder the original drawables. Rebind only the
    // per-character fields. Never restore or rewrite the live mesh buffers here.
    pub fn rebind_outfit(&mut self,ped:&Ped<'_>)->Option<()> {
        let dh=ped_draw_handler(ped);
        if dh==0 || ped.entity().live().ok()?!=self.entity || self.parts.len()!=2 || !self.is_live(){return None;}
        let rds=render_data_ptrs(dh);
        if rds.is_empty(){return None;}
        let mut hosts=Vec::new();
        let mut sources=Vec::new();
        let mut groups=Vec::new();
        let mut lods=Vec::new();
        let mut identity=Vec::new();
        for &r in &rds{
            let cc=rd_chk::<u32>(r+nm::RD_COMP_COUNT)? as usize;
            let ep=rd_chk::<usize>(r+nm::RD_COMP_ENTRIES)?;
            if !(2..=MAX_PED_COMPONENTS).contains(&cc) || !plausible(ep)
              || !crate::native_vehicle::is_writable(ep,cc*nm::COMP_ENTRY_STRIDE)
              || !crate::native_vehicle::is_writable(r,0x400){return None;}
            let mut found=Vec::new();
            for part in &self.parts{
                let target=part.private_entry.map(|(_,dst)|dst).unwrap_or(part.drawable);
                let idx=(0..cc).find(|i|rd_chk::<usize>(ep+i*nm::COMP_ENTRY_STRIDE+nm::COMP_DRW_HD).is_some_and(|p|p==part.drawable || p==target))?;
                if found.contains(&idx){return None;}
                found.push(idx);
                let e=ep+idx*nm::COMP_ENTRY_STRIDE;
                let sg=rd_chk::<usize>(e+nm::COMP_SG_HD)?;
                if !plausible(sg) || !matches!(rd_chk::<u16>(sg+nm::SG_COUNT),Some(1..=16)){return None;}
                if !groups.contains(&sg){groups.push(sg);}
                let src=rd_chk::<usize>(r+0x30)?;
                if !plausible(src)||rd_chk::<u32>(r+0x28)!=Some(cc as u32){return None;}
                for e in [e,src+idx*0x50] {
                    if !crate::native_vehicle::is_writable(e,0x50) ||
                        !rd_chk::<usize>(e+nm::COMP_DRW_HD).is_some_and(|p|p==part.drawable||p==target) ||
                        rd_chk::<usize>(e+nm::COMP_SG_HD)!=Some(sg){return None;}
                    lods.push(SavedCompLods{entry_addr:e,material_link:None,torso:None,
                        source_list:e==src+idx*0x50, private:(target!=part.drawable).then_some((part.drawable,target)),
                        orig_drw_mid:rd_chk(e+nm::COMP_DRW_MID)?, orig_sg_mid:rd_chk(e+nm::COMP_SG_MID)?,
                        orig_drw_low:rd_chk(e+nm::COMP_DRW_LOW)?, orig_sg_low:rd_chk(e+nm::COMP_SG_LOW)?});
                }
            }
            if !hosts.is_empty() && hosts!=found{return None;}
            hosts=found;
            identity.push((r,ep,cc));
            sources.push((r,rd_chk::<usize>(r+0x30)?));
        }
        let mut maps=Vec::new();
        for (orig,want) in &self.remaps {
            if orig.len()!=want.len() || orig==want{continue;}
            for addr in find_cached_palette_maps_for_want(dh,orig){
                if crate::native_vehicle::is_writable(addr,want.len()*2){
                    maps.push((addr,orig.clone(),want.clone()));
                }
            }
        }
        if sources.iter().any(|&(r,src)|rd_chk::<usize>(r+0x30)!=Some(src)) || render_data_ptrs(dh)!=rds || identity.iter().any(|&(r,e,c)|rd_chk::<usize>(r+nm::RD_COMP_ENTRIES)!=Some(e)
            ||rd_chk::<u32>(r+nm::RD_COMP_COUNT)!=Some(c as u32)){return None;}
        // When the baseline 14-piece outfit gains one extra attachment,
        // preserve that final item. The 19-piece respawn layout is reordered.
        if hosts.as_slice()==[7,8] && identity.iter().all(|&(_,_,cc)|cc==15) {
            let extra=identity.iter().all(|&(_,ep,_)| {
                let e=ep+14*nm::COMP_ENTRY_STRIDE;
                rd_chk::<usize>(e+nm::COMP_DRW_HD).is_some_and(plausible)
                    && rd_chk::<usize>(e+nm::COMP_SG_HD)==Some(0)
            });
            if extra {hosts.push(14);}
        }
        let guard=hide_ped_components_keep(ped,&hosts)?;
        self.comp_guard=guard;
        for item in &lods {
            if let Some((_,dst))=item.private {
                unsafe {wr::<usize>(item.entry_addr+nm::COMP_DRW_HD,dst);}
            }
        }
        self.saved_lods=lods;
        self.hosts=hosts;
        self.host_comp_idx=self.hosts[0];
        self.host_sgs=groups;
        self.tex_backup.slots.clear();
        self.palmap_backup.clear();
        self.exact_keep.0.clear();
        self.tex_bound=false;
        if self.render_data_moved(){return None;}
        for (at,orig,want) in maps{
            if orig.iter().enumerate().all(|(k,&v)|rd_chk::<u16>(at+2*k)==Some(v)){
                for (k,&v) in want.iter().enumerate(){unsafe{wr::<u16>(at+k*2,v);}}
                self.palmap_backup.push((at,orig));
                self.exact_keep.0.push((at,want));
            }
        }
        crate::log!("Holo rebound outfit {:?} slots {:?} refreshed maps {}, buffers unchanged",identity,self.hosts,self.palmap_backup.len());
        Some(())
    }

    pub fn forget_render_data(&mut self) {
        self.saved_lods.clear();
        self.comp_guard.backups.clear();
        self.palmap_backup.clear();
        self.exact_keep.0.clear();
        self.tex_backup.slots.clear();
    }

    fn keep_hidden(&mut self) {
        self.watch_outfit();
        if self.render_data_moved() {
            return;
        }
        let mut n = self.comp_guard.reassert(&self.hosts);
        // Exact-bone palettes: the game may rebuild them from the original outfit data.
        if NATIVE_KEEP_PALETTE.load(core::sync::atomic::Ordering::Relaxed) {
            let mut drift = 0usize;
            for (m, want) in &self.exact_keep.0 {
                if !crate::native_vehicle::is_writable(*m, want.len() * 2) { continue; }
                for (k, &v) in want.iter().enumerate() {
                    unsafe { if rd::<u16>(m + k * 2) != v { wr::<u16>(m + k * 2, v); drift += 1; } }
                }
            }
            for (p, want) in &self.exact_keep.1 {
                if !crate::native_vehicle::is_writable(*p, want.len() * 4) { continue; }
                for (k, &v) in want.iter().enumerate() {
                    unsafe { if rd::<u32>(p + k * 4) != v { wr::<u32>(p + k * 4, v); drift += 1; } }
                }
            }
            if drift > 0 {
                n += 1;
                let c = PALETTE_REASSERTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                if c < 5 || c % 500 == 0 {
                    crate::log!("native_mesh: exact bone palette had been reset ({drift} entries); written again (#{})", c + 1);
                }
            }
        }
        for s in &self.saved_lods {
            if s.source_list {continue;}
            let e = s.entry_addr;
            if !crate::native_vehicle::is_readable(e, nm::COMP_ENTRY_STRIDE) {
                continue;
            }
            unsafe {
                let mut hd = rd::<usize>(e + nm::COMP_DRW_HD);
                if let Some((orig,dst))=s.private {
                    if hd==orig {wr::<usize>(e+nm::COMP_DRW_HD,dst);hd=dst;}
                    if hd!=dst {continue;}
                }
                let mut hd_sg = rd::<usize>(e + nm::COMP_SG_HD);
                if let Some((original,donor,drw,sg,host))=s.torso {
                    if hd!=host {continue;}
                    let valid=rd_chk::<usize>(donor+nm::COMP_DRW_HD)==Some(drw)
                        && rd_chk::<usize>(donor+nm::COMP_SG_HD)==Some(sg);
                    if let Some((old,new))=s.material_link {
                        let addr=host+nm::DRAWABLE_SHADER_GROUP;
                        let donor_alive=rd_chk::<usize>(drw+nm::DRAWABLE_SHADER_GROUP)==Some(new)
                            || (NATIVE_LINK_INSTANCE.load(core::sync::atomic::Ordering::Relaxed) && valid);
                        if NATIVE_STICKY_LINK.load(core::sync::atomic::Ordering::Relaxed) {
                            // The game rewrites the component entries many times a second, so `valid`
                            // flickers: keep the drawable on the torso's group for as long as the
                            // torso drawable itself still owns that group (so it is alive).
                            if donor_alive && rd_chk::<usize>(addr)==Some(old) && crate::native_vehicle::is_writable(addr,8) {
                                wr::<usize>(addr,new);
                                n += 1;
                                let c=STICKY_RELINKS.fetch_add(1,core::sync::atomic::Ordering::Relaxed);
                                if c<5 || c%500==0 {
                                    crate::log!("native_mesh: drawable {host:#x} was back on its own shader group {old:#x}; relinked to the torso's {new:#x} (#{})",c+1);
                                }
                            } else if !donor_alive && rd_chk::<usize>(addr)==Some(new) && crate::native_vehicle::is_writable(addr,8) {
                                wr::<usize>(addr,old);
                            }
                        } else if (!valid || !donor_alive)
                            && rd_chk::<usize>(addr)==Some(new) && crate::native_vehicle::is_writable(addr,8) {
                            wr::<usize>(addr,old);
                        }
                    }
                    let target=if valid {sg} else {original};
                    if (hd_sg==original || hd_sg==sg) && hd_sg!=target {
                        wr::<usize>(e+nm::COMP_SG_HD,target);
                        hd_sg=target;
                    }
                }
                if !plausible(hd) {
                    continue;
                }
                for (d, sgo) in [(nm::COMP_DRW_MID, nm::COMP_SG_MID), (nm::COMP_DRW_LOW, nm::COMP_SG_LOW)] {
                    if rd::<usize>(e + d) != hd {
                        wr::<usize>(e + d, hd);
                        n += 1;
                    }
                    if plausible(hd_sg) && rd::<usize>(e + sgo) != hd_sg {
                        wr::<usize>(e + sgo, hd_sg);
                        n += 1;
                    }
                }
            }
        }
        if n > 0 {
            self.reasserts += 1;
            if self.reasserts <= 5 || self.reasserts % 300 == 0 {
                crate::log!("native_mesh: the game showed the original character again ({n} values); hidden again (#{})", self.reasserts);
            }
        }
    }

    /// Puts the original colour views back.
    fn restore_views(&mut self) {
        for s in &self.saved_lods {
            if let (Some((_,_,_,_,host)),Some((old,new)))=(s.torso,s.material_link) {
                let addr=host+nm::DRAWABLE_SHADER_GROUP;
                if rd_chk::<usize>(addr)==Some(new) && crate::native_vehicle::is_writable(addr,8)
                    && rd_chk::<u16>(old+nm::SG_COUNT)==Some(1) {
                    unsafe{wr::<usize>(addr,old);}
                }
            }
        }
        for (tex, at, old, flat) in self.neutral_swaps.drain(..) {
            if tex != 0 && view_record(tex).map(|v| v.1) != Some(at) {
                continue;
            }
            if unsafe { rd::<[u8; VIEW_LEN]>(at) } == flat {
                unsafe { wr::<[u8; VIEW_LEN]>(at, old) };
                let _ = gpu_refresh(at, VIEW_LEN);
            }
        }
        for (tex, at, old) in self.view_swaps.drain(..) {
            if tex != 0 && view_record(tex).map(|v| v.1) != Some(at) {
                continue;
            }
            if Some(unsafe { rd::<[u8; VIEW_LEN]>(at) }) == self.our_view {
                unsafe { wr::<[u8; VIEW_LEN]>(at, old) };
                let _ = gpu_refresh(at, VIEW_LEN);
            }
        }
    }

    pub fn forget_textures(&mut self) {
        self.tex_backup.slots.clear();
    }

    /// Whether every patched host still holds our mesh (its drawables haven't streamed out).
    pub fn is_live(&self) -> bool {
        !self.parts.is_empty() && self.parts.iter().all(|p| p.live())
    }

    pub fn restore(&mut self, g: &Game<'_>) {
        if self.render_data_moved(){self.forget_render_data();}
        self.restore_views();
        let all_live = self.parts.iter().all(|p| p.live());
        if all_live {
            self.tex_backup.restore();
        }
        for (d, orig) in self.hidden_drawables.drain(..) {
            if crate::native_vehicle::is_readable(d + nm::DRAWABLE_BUCKET_MASKS, 16)
                && unsafe { rd::<[u32; 4]>(d + nm::DRAWABLE_BUCKET_MASKS) } == [0; 4]
                && crate::native_vehicle::looks_like_drawable(d)
            {
                unsafe { wr::<[u32; 4]>(d + nm::DRAWABLE_BUCKET_MASKS, orig) };
            }
        }
        for (md, hdr) in self.killed.drain(..) {
            if all_live
                && crate::native_vehicle::is_readable(md + nm::MD_HEADER, 8)
                && unsafe { rd::<u64>(md + nm::MD_HEADER) } == hdr & !0x7FFF
            {
                unsafe { wr::<u64>(md + nm::MD_HEADER, hdr) };
            }
        }
        for p in self.parts.drain(..) {
            p.restore();
        }
        for (m, orig) in self.palmap_backup.drain(..) {
            if !all_live {
                continue;
            }
            for (k, v) in orig.iter().enumerate() {
                unsafe { wr::<u16>(m + k * 2, *v) };
            }
        }
        for (ptr, ids) in self.exact_restore.drain(..) {
            if plausible(ptr) && viper_rt::sys::query(ptr).is_some_and(|r| r.writable() && ptr + ids.len() * 4 <= r.base + r.size) {
                for (k, &id) in ids.iter().enumerate() {
                    unsafe { wr::<u32>(ptr + k * 4, id) };
                }
            }
        }
        if let Some((drw, orig)) = self.direct_backup.take() {
            if plausible(drw) {
                unsafe { wr::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS, orig) };
            }
        }
        if let Some((vbp, vb, mdp, md)) = self.in_place_backup.take() {
            unsafe {
                core::ptr::copy_nonoverlapping(vb.as_ptr(), vbp as *mut u8, vb.len());
                core::ptr::copy_nonoverlapping(md.as_ptr(), mdp as *mut u8, md.len());
            }
        }
        if let Some(rt) = self.pending_tex.take() {
            rt.release(g);
        }
        for t in self.pending_aux.iter_mut() {
            if let Some(rt) = t.take() {
                rt.release(g);
            }
        }
        unsafe {
            if plausible(self.saved_vb.vb) {
                wr::<u32>(self.saved_vb.vb + nm::VB_VERT_COUNT, self.saved_vb.orig_elem_count);
                wr::<usize>(self.saved_vb.vb + nm::VB_GPU_ADDR, self.saved_vb.orig_cpu_ptr);
                wr::<usize>(self.saved_vb.vb + nm::VB_D3D_RES, self.saved_vb.orig_d3d_res);
                wr::<usize>(self.saved_vb.vb + nm::VB_VIEW, self.saved_vb.orig_view);
                wr::<usize>(self.saved_vb.vb + nm::VB_GPU_VA, self.saved_vb.orig_gpu_va);
            }
            if plausible(self.saved_vb.vcl) {
                for ch in 0..52 {
                    wr::<u32>(
                        self.saved_vb.vcl + nm::VCL_OFFSETS + ch * 4,
                        self.saved_vb.orig_vcl_offsets[ch],
                    );
                }
                wr::<u32>(self.saved_vb.vcl + nm::VCL_VERT_COUNT, self.saved_vb.orig_vcl_vert_count);
            }
            if plausible(self.meshlet_data) {
                wr::<usize>(self.meshlet_data + nm::MD_BUFFER, self.orig_md_buf);
                wr::<u64>(self.meshlet_data + nm::MD_HEADER, self.orig_md_header);
            }
            if plausible(self.model) {
                if self.orig_model_geom_count != 0 {
                    wr::<u16>(self.model + nm::MODEL_GEOM_COUNT, self.orig_model_geom_count);
                }
                if let Some(orig_ids) = self.own_palette.as_ref() {
                    if !self.parts.is_empty() {
                        // Multi-part swap overwrote the game's own palette array in place.
                        if plausible(self.orig_palette_ptr)
                            && viper_rt::sys::query(self.orig_palette_ptr)
                                .is_some_and(|r| r.writable() && self.orig_palette_ptr + orig_ids.len() * 4 <= r.base + r.size)
                        {
                            for (k, &id) in orig_ids.iter().enumerate() {
                                wr::<u32>(self.orig_palette_ptr + k * 4, id);
                            }
                        }
                    } else {
                        wr::<usize>(self.model + MODEL_BONE_PALETTE, self.orig_palette_ptr);
                        wr::<u16>(self.model + nm::MODEL_MATRIX_COUNT, self.orig_matrix_count);
                    }
                }
            }
            for s in &self.saved_lods {
                if plausible(s.entry_addr) {
                    if let Some((orig,dst))=s.private {
                        if rd_chk::<usize>(s.entry_addr+nm::COMP_DRW_HD)!=Some(dst){continue;}
                        wr::<usize>(s.entry_addr+nm::COMP_DRW_HD,orig);
                    }
                    if s.source_list {continue;}
                    if let Some((original,_,_,sg,host))=s.torso {
                        if rd::<usize>(s.entry_addr+nm::COMP_DRW_HD)!=host {continue;}
                        if rd::<usize>(s.entry_addr+nm::COMP_SG_HD)==sg {
                            wr::<usize>(s.entry_addr+nm::COMP_SG_HD,original);
                        }
                    }
                    wr::<usize>(s.entry_addr + nm::COMP_DRW_MID, s.orig_drw_mid);
                    wr::<usize>(s.entry_addr + nm::COMP_SG_MID, s.orig_sg_mid);
                    wr::<usize>(s.entry_addr + nm::COMP_DRW_LOW, s.orig_drw_low);
                    wr::<usize>(s.entry_addr + nm::COMP_SG_LOW, s.orig_sg_low);
                }
            }
        }
        self.comp_guard.restore();
        crate::dlog!("native_mesh: SWAP RESTORED ped={:#x} comp[{}]", self.ped_ptr, self.host_comp_idx);
    }
}

/// Logs, per ped component, geom[0]'s vertex count, attribute mask, and the position
/// quantization offset/scale stored in its vertex buffer header (`f32` words 24..31).
static SKEL_FOR_PROBE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[allow(dead_code)]
fn log_component_quantization(dh: usize) {
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if !plausible(entries) {
        return;
    }
    for i in 0..comp_count {
        let e = entries + i * nm::COMP_ENTRY_STRIDE;
        let drw = unsafe { rd::<usize>(e + nm::COMP_DRW_HD) };
        if !plausible(drw) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        if !plausible(lod0) {
            continue;
        }
        let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
        let mcnt = unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) } as usize;
        if !plausible(models) {
            continue;
        }
        for mi in 0..mcnt.min(4) {
            let model = unsafe { rd::<usize>(models + mi * 8) };
            let Some(md) = inspect_model(model) else { continue };
            let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
            if !plausible(geoms) {
                continue;
            }
            {
                let pal = unsafe { rd::<usize>(model + 0x28) };
                if plausible(pal) && (i == 7 || i == 5) {
                    let skel = SKEL_FOR_PROBE.load(core::sync::atomic::Ordering::Relaxed);
                    let mut pl = String::new();
                    for k in 0..(md.matrix_count as usize).min(64) {
                        let id = unsafe { rd::<u32>(pal + k * 4) };
                        let bi = skeleton_bone_index(skel, id);
                        let _ = core::fmt::Write::write_fmt(&mut pl, format_args!("{k}:{id:08x}->{bi:?} "));
                    }
                    crate::dlog!("native_mesh: palette comp[{i}] {pl}");
                }

            }
            for gi in 0..(md.geom_count as usize).min(6) {
                let geom = unsafe { rd::<usize>(geoms + gi * 8) };
                let Some(gd) = inspect_geometry(geom) else { continue };
                if !plausible(gd.vb_gpu_addr) {
                    continue;
                }
                let f = |w: usize| unsafe { rd::<f32>(gd.vb_gpu_addr + w * 4) };
                let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
                let n = if plausible(vcl) { (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) }) >> 10 } else { 0 };
                crate::dlog!(
                    "native_mesh: quant comp[{i}] model[{mi}] geom[{gi}] verts={n} mats={} mask={:#x} off=({:.4},{:.4},{:.4}) scale=({:.3e},{:.3e},{:.3e}) w27={:#x} w31={:.2}",
                    md.matrix_count,
                    gd.attr_mask,
                    f(24), f(25), f(26), f(28), f(29), f(30),
                    unsafe { rd::<u32>(gd.vb_gpu_addr + 27 * 4) },
                    f(31)
                );
            }
        }
    }
}

/// Decodes vertex `i`'s position from a RAGE9 SoA vertex buffer at CPU address `vb` whose
/// position channel starts at byte `off`, exactly as the game's mesh shaders do:
/// `A = w0 >> 8`, `B = (w0 & 0xFF) | ((w1 & 0xFFFF) << 8)`, `C = w1 >> 16`, each scaled by header
/// `f32` words 28..30 and offset by words 24..26, then permuted by header word 27
/// (0 = identity, 1 = swap Y/Z, 2 = swap X/Z).
pub fn decode_position(vb: usize, off: usize, i: usize) -> [f32; 3] {
    unsafe {
        let w0 = rd::<u32>(vb + off + i * 8);
        let w1 = rd::<u32>(vb + off + i * 8 + 4);
        let a = (w0 >> 8) as f32;
        let b = ((w0 & 0xFF) | ((w1 & 0xFFFF) << 8)) as f32;
        let c = (w1 >> 16) as f32;
        let f = |w: usize| rd::<f32>(vb + w * 4);
        let x = a * f(28) + f(24);
        let y = b * f(29) + f(25);
        let z = c * f(30) + f(26);
        match rd::<u32>(vb + 27 * 4) {
            0 => [x, y, z],
            1 => [x, z, y],
            _ => [z, y, x],
        }
    }
}

/// Diagnostic: decodes a patched host exactly as the GPU would see it (vertex buffer at `vb`,
/// channel layout `vcl`, meshlet words at `md`) and reports the vertex bounds and triangle edge
/// lengths. Long edges here mean the buffers themselves are wrong, not the skinning.
pub fn verify_host_buffers(vb: usize, vcl: usize, md: usize) -> String {
    let off0 = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS) } as usize;
    let nverts = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
    let w = |k: usize| unsafe { rd::<u32>(md + k * 4) };
    let mcnt = (w(0) & 0x7FFF) as usize;
    let total_prims = w(1) as usize;
    let prims_base = 3 + mcnt * 4;
    let verts_base = prims_base + total_prims;
    let vid = |k: usize| -> usize {
        let d = w(verts_base + k / 2);
        (if k % 2 == 0 { d & 0xFFFF } else { d >> 16 }) as usize
    };
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for i in 0..nverts {
        let p = decode_position(vb, off0, i);
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    let (mut tris, mut long, mut worst, mut bad_idx) = (0usize, 0usize, 0.0f32, 0usize);
    let mut worst_tri = [0usize; 3];
    for m in 0..mcnt {
        let w0 = w(3 + m * 4);
        let w1 = w(3 + m * 4 + 1);
        let vc = ((w0 & 0x7F) + 1) as usize;
        let pc = (((w0 >> 7) & 0x7F) + 1) as usize;
        let (vo, po) = ((w1 & 0xFFFF) as usize, (w1 >> 16) as usize);
        for t in 0..pc {
            let pk = w(prims_base + po + t);
            let loc = [pk & 0x7F, (pk >> 7) & 0x7F, (pk >> 14) & 0x7F].map(|l| l as usize);
            if loc.iter().any(|&l| l >= vc) {
                bad_idx += 1;
                continue;
            }
            let g = loc.map(|l| vid(vo + l));
            if g.iter().any(|&v| v >= nverts) {
                bad_idx += 1;
                continue;
            }
            let p = g.map(|v| decode_position(vb, off0, v));
            let e = dist3(p[0], p[1]).max(dist3(p[1], p[2])).max(dist3(p[0], p[2]));
            tris += 1;
            if e > 0.3 {
                long += 1;
            }
            if e > worst {
                worst = e;
                worst_tri = g;
            }
        }
    }
    alloc::format!(
        "verts={nverts} meshlets={mcnt} tris={tris} bad_idx={bad_idx} long(>0.3m)={long} worst={worst:.3}m at {worst_tri:?} aabb=({:.2}..{:.2},{:.2}..{:.2},{:.2}..{:.2})",
        lo[0], hi[0], lo[1], hi[1], lo[2], hi[2]
    )
}

/// Logs sampled vertices of every ped component next to the bind-pose position of their
/// dominant palette bone, to pin down the vertex space vs the skeleton's object space.
#[allow(dead_code)]
fn log_vertex_vs_bone(dh: usize, skel: usize) {
    let binds = crate::bone_rig::bind_object_positions(skel);
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if !plausible(entries) {
        return;
    }
    for ci in 0..comp_count {
        let e = entries + ci * nm::COMP_ENTRY_STRIDE;
        let drw = unsafe { rd::<usize>(e + nm::COMP_DRW_HD) };
        if !plausible(drw) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        if !plausible(lod0) {
            continue;
        }
        let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
        if !plausible(models) {
            continue;
        }
        let model = unsafe { rd::<usize>(models) };
        let pal = model_palette(model);
        let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
        if pal.is_empty() || !plausible(geoms) {
            continue;
        }
        let geom = unsafe { rd::<usize>(geoms) };
        let Some(gd) = inspect_geometry(geom) else { continue };
        let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
        if !plausible(vcl) || !plausible(gd.vb_gpu_addr) || (gd.attr_mask & (1 << 20)) == 0 {
            continue;
        }
        let n = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
        let off0 = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS) } as usize;
        let off16 = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + 16 * 4) } as usize;
        let off20 = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + 20 * 4) } as usize;
        let st20 = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + 20) } as usize;
        if n < 100 || (st20 != 16 && st20 != 4) {
            continue;
        }
        let mut line = String::new();
        let mut shown = 0;
        let mut i = 0usize;
        while i < n && shown < 6 {
            let w = unsafe { rd::<u8>(gd.vb_gpu_addr + off16 + i * 4) };
            if w >= 250 {
                let pi = if st20 == 16 {
                    (unsafe { rd::<u32>(gd.vb_gpu_addr + off20 + i * 16) } & 0xFFFF) as usize
                } else {
                    (unsafe { rd::<u8>(gd.vb_gpu_addr + off20 + i * 4) }) as usize
                };
                let p = decode_position(gd.vb_gpu_addr, off0, i);
                let bone = pal.get(pi).and_then(|&id| skeleton_bone_index(skel, id));
                let bp = bone.and_then(|b| binds.get(b as usize).copied().flatten());
                let lateral = bp.is_some_and(|q| q[0].abs() > 0.12);
                if let (Some(b), Some(bp), true) = (bone, bp, lateral) {
                    let _ = core::fmt::Write::write_fmt(
                        &mut line,
                        format_args!(
                            "v=({:.3},{:.3},{:.3}) bone{b}=({:.3},{:.3},{:.3}) | ",
                            p[0], p[1], p[2], bp[0], bp[1], bp[2]
                        ),
                    );
                    shown += 1;
                }
            }
            i += n / 3000 + 1;
        }
        crate::dlog!("native_mesh: vtx comp[{ci}] st20={st20} sel={} {line}", unsafe { rd::<u32>(gd.vb_gpu_addr + 27 * 4) });
    }
}

static MESHLET_TEST: spin_free::Slot = spin_free::Slot::new();

mod spin_free {
    use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    /// Saved (meshlet_data, original buffer, original header) of the meshlet-rebuild test.
    pub struct Slot {
        md: AtomicUsize,
        buf: AtomicUsize,
        hdr: AtomicU64,
    }
    impl Slot {
        pub const fn new() -> Self {
            Self { md: AtomicUsize::new(0), buf: AtomicUsize::new(0), hdr: AtomicU64::new(0) }
        }
        pub fn set(&self, md: usize, buf: usize, hdr: u64) {
            self.buf.store(buf, Ordering::Relaxed);
            self.hdr.store(hdr, Ordering::Relaxed);
            self.md.store(md, Ordering::Relaxed);
        }
        pub fn take(&self) -> Option<(usize, usize, u64)> {
            let md = self.md.swap(0, Ordering::Relaxed);
            (md != 0).then(|| (md, self.buf.load(Ordering::Relaxed), self.hdr.load(Ordering::Relaxed)))
        }
    }
}

static VB_TEST: spin_free::Slot = spin_free::Slot::new();

struct HideSlot(core::sync::atomic::AtomicPtr<PedComponentGuard>);
impl HideSlot {
    fn put(&self, g: PedComponentGuard) {
        let old = self.0.swap(alloc::boxed::Box::into_raw(alloc::boxed::Box::new(g)), core::sync::atomic::Ordering::Relaxed);
        if !old.is_null() {
            drop(unsafe { alloc::boxed::Box::from_raw(old) });
        }
    }
    fn lock_take(&self) -> Option<PedComponentGuard> {
        let p = self.0.swap(core::ptr::null_mut(), core::sync::atomic::Ordering::Relaxed);
        (!p.is_null()).then(|| *unsafe { alloc::boxed::Box::from_raw(p) })
    }
}
static HIDE_TEST: HideSlot = HideSlot(core::sync::atomic::AtomicPtr::new(core::ptr::null_mut()));
static VB_TEST_VCL: core::sync::atomic::AtomicPtr<(usize, [u32; 52])> = core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());
static VB_TEST_BACKUP: core::sync::atomic::AtomicPtr<Vec<u8>> = core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

/// Test: re-encodes the positions of `ped`'s largest component in place with our quantizer
/// (header words 24..31 + channel 0), leaving every other channel as the game wrote it.
/// `stage >= 2` also rewrites weights (ch16 = dominant 255, ch17 = 0); `stage >= 3` also points all
/// four slot-8 indices at the vertex's first index. `stage = 0` restores.
pub fn vb_reencode_test(ped: &Ped<'_>, stage: u32) {
    if let Some((vbp, len, _)) = VB_TEST.take() {
        let b = VB_TEST_BACKUP.swap(core::ptr::null_mut(), core::sync::atomic::Ordering::Relaxed);
        if !b.is_null() {
            let backup = unsafe { alloc::boxed::Box::from_raw(b) };
            unsafe { core::ptr::copy_nonoverlapping(backup.as_ptr(), vbp as *mut u8, len.min(backup.len())) };
        }
        let v = VB_TEST_VCL.swap(core::ptr::null_mut(), core::sync::atomic::Ordering::Relaxed);
        if !v.is_null() {
            let b = unsafe { alloc::boxed::Box::from_raw(v) };
            for ch in 0..52 {
                unsafe { wr::<u32>(b.0 + nm::VCL_OFFSETS + ch * 4, b.1[ch]) };
            }
        }
        crate::dlog!("native_mesh: vb test restored");
    }
    if let Some(g) = HIDE_TEST.lock_take() {
        restore_ped_components(&g);
        crate::dlog!("native_mesh: hide test restored");
    }
    if stage == 0 {
        return;
    }
    if stage == 8 {
        // Hide every component except the largest one, without touching any data.
        let dh = ped_draw_handler(ped);
        let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
        let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
        let cc = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
        let mut best = (0usize, 0usize);
        for i in 0..cc {
            let drw = unsafe { rd::<usize>(entries + i * nm::COMP_ENTRY_STRIDE + nm::COMP_DRW_HD) };
            if !plausible(drw) { continue; }
            let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
            let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
            let model = if plausible(models) { unsafe { rd::<usize>(models) } } else { 0 };
            let geoms = if plausible(model) { unsafe { rd::<usize>(model + nm::MODEL_GEOMS) } } else { 0 };
            if !plausible(geoms) { continue; }
            let Some(gd) = inspect_geometry(unsafe { rd::<usize>(geoms) }) else { continue };
            let vcl = if plausible(gd.vb) { unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) } } else { 0 };
            if !plausible(vcl) { continue; }
            let n = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
            if n > best.1 { best = (i, n); }
        }
        if let Some(g) = hide_ped_components(ped, Some(best.0)) {
            crate::dlog!("native_mesh: hide test keeps comp[{}]", best.0);
            HIDE_TEST.put(g);
        }
        return;
    }
    let dh = ped_draw_handler(ped);
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let mut best: Option<(usize, usize, GeometryDesc, usize)> = None;
    for i in 0..comp_count {
        let drw = unsafe { rd::<usize>(entries + i * nm::COMP_ENTRY_STRIDE + nm::COMP_DRW_HD) };
        if !plausible(drw) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
        let model = if plausible(models) { unsafe { rd::<usize>(models) } } else { 0 };
        let geoms = if plausible(model) { unsafe { rd::<usize>(model + nm::MODEL_GEOMS) } } else { 0 };
        if !plausible(geoms) {
            continue;
        }
        let Some(gd) = inspect_geometry(unsafe { rd::<usize>(geoms) }) else { continue };
        let vcl = if plausible(gd.vb) { unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) } } else { 0 };
        if !plausible(vcl) || !plausible(gd.vb_gpu_addr) {
            continue;
        }
        let n = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
        if best.as_ref().is_none_or(|b| n > b.3) {
            best = Some((i, vcl, gd, n));
        }
    }
    let Some((ci, vcl, gd, n)) = best else { return };
    let vb = gd.vb_gpu_addr;
    let off = |ch: usize| unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4) } as usize;
    let st = |ch: usize| unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + ch) } as usize;
    let mut len = 128usize;
    for ch in 0..52 {
        if (gd.attr_mask & (1u64 << ch)) != 0 {
            len = len.max(off(ch) + st(ch) * n);
        }
    }
    if stage == 7 {
        let md_cpu = unsafe { rd::<usize>(gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) };
        let w0 = if plausible(md_cpu) { unsafe { rd::<u32>(md_cpu) } } else { 0 };
        let mut hand = [0u32; 256];
        let mut all = [0u32; 256];
        for i in 0..n {
            let p = decode_position(vb, off(0), i);
            let b = [p[2], p[1], p[0]];
            let f = unsafe { rd::<u8>(vb + off(20) + i * st(20)) } as usize;
            all[f] += 1;
            if b[0].abs() > 0.45 {
                hand[f] += 1;
            }
        }
        let mut hl = String::new();
        let mut al = String::new();
        for v in 0..256 {
            if hand[v] > 0 {
                let _ = core::fmt::Write::write_fmt(&mut hl, format_args!("{v}:{} ", hand[v]));
            }
            if all[v] > 0 {
                let _ = core::fmt::Write::write_fmt(&mut al, format_args!("{v}:{} ", all[v]));
            }
        }
        crate::dlog!("native_mesh: region probe comp[{ci}] md_w0={w0:#010x} hdr32={:#010x} hands[{hl}] all[{al}]", unsafe { rd::<u32>(vb + 32) });
        return;
    }
    let backup = unsafe { core::slice::from_raw_parts(vb as *const u8, len) }.to_vec();
    // Decode to bind space (shader order (C, B, A) after the selector), then re-encode with
    // selector 0: A = bind Z, B = bind Y, C = bind X.
    let bind: Vec<[f32; 3]> = (0..n)
        .map(|i| {
            let p = decode_position(vb, off(0), i); // [x, y, z] slots after our permutation helper
            let sel = unsafe { rd::<u32>(vb + 27 * 4) };
            // decode_position returns (A', B', C') permuted like the shader's (out0,out1,out2);
            // the bone transform consumes (out2, out1, out0).
            let _ = sel;
            [p[2], p[1], p[0]]
        })
        .collect();
    let lift = if stage == 9 { 0.5 } else { 0.0 };
    let vs: Vec<[f32; 3]> = bind.iter().map(|&b| bind_to_vertex_space([b[0], b[1], b[2] + lift])).collect();
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in &vs {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    if stage == 4 {
        // Full encoder: own geometry through build_native_vb (new layout + header), in place.
        let Some(tpl) = (unsafe { SoaTemplate::from_live(gd.vdecl, gd.vb) }) else { return };
        let pidx: Vec<[u16; 4]> = (0..n)
            .map(|i| {
                let first = if st(20) == 4 {
                    (unsafe { rd::<u8>(vb + off(20) + i * 4) }) as u16
                } else {
                    (unsafe { rd::<u32>(vb + off(20) + i * 16) } & 0xFFFF) as u16
                };
                [first; 4]
            })
            .collect();
        let weights = alloc::vec![[1.0f32, 0.0, 0.0, 0.0]; n];
        let normals = alloc::vec![[0.0f32, 0.0, 1.0]; n];
        let Some(built) = build_native_vb(&tpl, &vs, &normals, &[], &[], &pidx, &weights) else { return };
        let Some(built) = tpl.relayout(&built, &backup) else {
            crate::dlog!("native_mesh: vb test 4: relayout failed");
            return;
        };
        if built.bytes.len() > len {
            crate::dlog!("native_mesh: vb test 4: built {} > {len}", built.bytes.len());
            return;
        }
        let mut vcl_backup = [0u32; 52];
        unsafe {
            core::ptr::copy_nonoverlapping(built.bytes.as_ptr(), vb as *mut u8, built.bytes.len());
            for ch in 0..52 {
                vcl_backup[ch] = rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4);
                if built.channel_offsets[ch] != 0 {
                    wr::<u32>(vcl + nm::VCL_OFFSETS + ch * 4, built.channel_offsets[ch]);
                }
            }
        }
        let mut hdr = String::new();
        for w in 0..24usize {
            let _ = core::fmt::Write::write_fmt(&mut hdr, format_args!("{:08x}/{:08x} ", tpl.header_u32[w], u32::from_le_bytes(built.bytes[w * 4..w * 4 + 4].try_into().unwrap())));
        }
        crate::dlog!("native_mesh: vb test stage=4 comp[{ci}] verts={n} bytes={} of {len} hdr old/new: {hdr}", built.bytes.len());
        VB_TEST_VCL.store(alloc::boxed::Box::into_raw(alloc::boxed::Box::new((vcl, vcl_backup))), core::sync::atomic::Ordering::Relaxed);
        VB_TEST_BACKUP.store(alloc::boxed::Box::into_raw(alloc::boxed::Box::new(backup)), core::sync::atomic::Ordering::Relaxed);
        VB_TEST.set(vb, len, 0);
        return;
    }
    let max_q = [16_777_215.0f32, 16_777_215.0, 65_535.0];
    let scale = [0, 1, 2].map(|a| ((hi[a] - lo[a]) / max_q[a]).max(1e-12));
    unsafe {
        for (i, p) in vs.iter().enumerate() {
            let q = |a: usize| (((p[a] - lo[a]) / scale[a] + 0.5) as u32).min(max_q[a] as u32);
            let (a, b, c) = (q(0), q(1), q(2));
            wr::<u32>(vb + off(0) + i * 8, (a << 8) | (b & 0xFF));
            wr::<u32>(vb + off(0) + i * 8 + 4, ((b >> 8) & 0xFFFF) | (c << 16));
        }
        for a in 0..3 {
            wr::<f32>(vb + (24 + a) * 4, lo[a]);
            wr::<f32>(vb + (28 + a) * 4, scale[a]);
        }
        let old_sel = rd::<u32>(vb + 27 * 4);
        wr::<u32>(vb + 27 * 4, 0);
        if stage >= 2 && (gd.attr_mask & (1 << 16)) != 0 {
            for i in 0..n {
                wr::<u32>(vb + off(16) + i * 4, 255);
                if (gd.attr_mask & (1 << 17)) != 0 {
                    wr::<u32>(vb + off(17) + i * 4, 0);
                }
            }
        }
        if stage >= 3 && (gd.attr_mask & (1 << 20)) != 0 {
            for i in 0..n {
                if st(20) == 4 {
                    let b0 = rd::<u8>(vb + off(20) + i * 4) as u32;
                    wr::<u32>(vb + off(20) + i * 4, b0 * 0x0101_0101);
                } else {
                    let w0 = rd::<u32>(vb + off(20) + i * 16) & 0xFFFF;
                    for k in 0..4 {
                        wr::<u32>(vb + off(20) + i * 16 + k * 4, w0);
                    }
                }
            }
        }
        crate::dlog!(
            "native_mesh: vb test stage={stage} comp[{ci}] verts={n} old_sel={old_sel} lo=({:.3},{:.3},{:.3}) st20={} mask={:#x}",
            lo[0], lo[1], lo[2], st(20), gd.attr_mask
        );
    }
    VB_TEST_BACKUP.store(alloc::boxed::Box::into_raw(alloc::boxed::Box::new(backup)), core::sync::atomic::Ordering::Relaxed);
    VB_TEST.set(vb, len, 0);
}

/// Test: rebuilds the meshlet buffer of `ped`'s largest component from its own triangles with
/// [`build_rage_meshlet_buf`] and swaps only that (vertex buffer untouched). If the component
/// disappears, our meshlet encoding is wrong. `restore = true` undoes it.
pub fn meshlet_rebuild_test(ped: &Ped<'_>, restore: bool) {
    if let Some((md, buf, hdr)) = MESHLET_TEST.take() {
        unsafe {
            wr::<usize>(md + nm::MD_BUFFER, buf);
            wr::<u64>(md + nm::MD_HEADER, hdr);
        }
        crate::dlog!("native_mesh: meshlet test restored");
    }
    if restore {
        return;
    }
    let dh = ped_draw_handler(ped);
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if !plausible(entries) {
        return;
    }
    let mut best: Option<(usize, usize, GeometryDesc, usize)> = None;
    for i in 0..comp_count {
        let drw = unsafe { rd::<usize>(entries + i * nm::COMP_ENTRY_STRIDE + nm::COMP_DRW_HD) };
        if !plausible(drw) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        if !plausible(lod0) {
            continue;
        }
        let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
        if !plausible(models) {
            continue;
        }
        let model = unsafe { rd::<usize>(models) };
        let geoms = if plausible(model) { unsafe { rd::<usize>(model + nm::MODEL_GEOMS) } } else { 0 };
        if !plausible(geoms) {
            continue;
        }
        let Some(gd) = inspect_geometry(unsafe { rd::<usize>(geoms) }) else { continue };
        let vcl = if plausible(gd.vb) { unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) } } else { 0 };
        if !gd.has_meshlets() || !plausible(vcl) {
            continue;
        }
        let n = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
        if best.as_ref().is_none_or(|b| n > b.3) {
            best = Some((i, vcl, gd, n));
        }
    }
    let Some((ci, vcl, gd, n)) = best else { return };
    let md_cpu = unsafe { rd::<usize>(gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) };
    if !plausible(md_cpu) || !plausible(gd.vb_gpu_addr) {
        return;
    }
    let w = |k: usize| unsafe { rd::<u32>(md_cpu + k * 4) };
    let mc = (w(0) & 0x7FFF) as usize;
    let tp = w(1) as usize;
    let pbase = 3 + 4 * mc;
    let vbase = pbase + tp;
    let vidx = |k: usize| (w(vbase + k / 2) >> (16 * (k & 1))) & 0xFFFF;
    let mut indices = Vec::new();
    for m in 0..mc {
        let d0 = w(3 + 4 * m);
        let d1 = w(4 + 4 * m);
        let pc = (((d0 >> 7) & 0x7F) + 1) as usize;
        let po = (d1 >> 16) as usize;
        let vo = (d1 & 0xFFFF) as usize;
        for t in 0..pc {
            let p = w(pbase + po + t);
            for sh in [0, 7, 14] {
                indices.push(vidx(vo + ((p >> sh) & 0x7F) as usize));
            }
        }
    }
    let off0 = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS) } as usize;
    let positions: Vec<[f32; 3]> = (0..n).map(|i| decode_position(gd.vb_gpu_addr, off0, i)).collect();
    let asset = GlbAsset {
        positions,
        normals: Vec::new(),
        tangents: Vec::new(),
        uvs: Vec::new(),
        colors: Vec::new(),
        joints: Vec::new(),
        weights: Vec::new(),
        indices,
        triangle_materials: Vec::new(),
        joint_names: Vec::new(),
        joint_parents: Vec::new(),
        inverse_bind_matrices: Vec::new(),
        materials: Vec::new(),
        coord_system: glb::CoordSystem::GltfYUp,
    };
    let pack = NativeMeshPack::from_glb(&asset, |_| 0);
    let Some((words, hdr)) = build_rage_meshlet_buf(&pack) else {
        crate::log!("native_mesh: meshlet test: build failed");
        return;
    };
    let bytes = unsafe { core::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 4) };
    let Some(newbuf) = (unsafe { create_sga_buffer_from_template(gd.meshlet_buf, bytes, 4) }) else {
        return;
    };
    MESHLET_TEST.set(gd.meshlet_data, gd.meshlet_buf, gd.meshlet_header);
    unsafe {
        wr::<usize>(gd.meshlet_data + nm::MD_BUFFER, newbuf);
        wr::<u64>(gd.meshlet_data + nm::MD_HEADER, hdr);
    }
    crate::dlog!(
        "native_mesh: meshlet test comp[{ci}] verts={n} tris={} orig_meshlets={mc} new_meshlets={} hdr {:#x} -> {hdr:#x}",
        asset.indices.len() / 3,
        pack.meshlets.len(),
        gd.meshlet_header
    );
}

/// Finds the game's cached palette -> skeleton-index maps (`u16` arrays) for `model`, reached
/// from the render data as `*(*(rd + 0x90) + off) + 2`. They are built once from the model's bone
/// palette, so a swap that installs its own palette must rewrite them too.
pub fn find_cached_palette_maps(dh: usize, skel: usize, model: usize) -> Vec<usize> {
    let pal = model_palette(model);
    if pal.len() < 2 {
        return Vec::new();
    }
    let want: Vec<u16> = pal.iter().map(|&id| skeleton_bone_index(skel, id).unwrap_or(-1) as u16).collect();
    find_cached_palette_maps_for_want(dh, &want)
}

/// Same as [`find_cached_palette_maps`], using a precomputed `want` array of original skeleton
/// bone indices (so it still matches after `model`'s palette pointer has already been replaced).
pub fn find_cached_palette_maps_for_want(dh: usize, want: &[u16]) -> Vec<usize> {
    let mut out = Vec::new();
    if want.len() < 2 {
        return out;
    }
    let writable = |p: usize, len: usize| {
        plausible(p) && viper_rt::sys::query(p).is_some_and(|r| r.writable() && p + len <= r.base + r.size)
    };
    let need_bytes = 2 + want.len() * 2;
    for rd_ptr in render_data_ptrs(dh) {
        let x = unsafe { rd::<usize>(rd_ptr + 0x90) };
        if !plausible(x) {
            continue;
        }
        let Some(xr) = viper_rt::sys::query(x).filter(|r| r.readable()) else {
            continue;
        };
        let max_off = ((xr.base + xr.size).saturating_sub(x)).min(0x1000) & !7usize;
        for off in (0..max_off).step_by(8) {
            let y = unsafe { rd::<usize>(x + off) };
            if !writable(y, need_bytes) {
                continue;
            }
            let ok = want.iter().enumerate().all(|(k, &w)| {
                let got = unsafe { rd::<u16>(y + 2 + k * 2) };
                got == w || (w == u16::MAX && got == 0)
            });
            if ok && !out.contains(&(y + 2)) {
                out.push(y + 2);
            }
        }
    }
    out
}

/// Searches memory reachable from comp `ci`'s draw entry, the render data, the draw handler and
/// the model (fields and one pointer hop, 0x200 bytes each) for an array holding the skeleton
/// indices of the model's first palette entries (u16 or u32), i.e. a cached palette -> bone map.
#[allow(dead_code)]
fn find_palette_map(dh: usize, skel: usize, ci: usize) {
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    let entry = entries + ci * nm::COMP_ENTRY_STRIDE;
    let drw = unsafe { rd::<usize>(entry + nm::COMP_DRW_HD) };
    let lod0 = if plausible(drw) { unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) } } else { 0 };
    let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
    let model = if plausible(models) { unsafe { rd::<usize>(models) } } else { 0 };
    let pal = model_palette(model);
    if pal.len() < 4 {
        return;
    }
    let want: Vec<u32> = pal.iter().take(4).map(|&id| skeleton_bone_index(skel, id).unwrap_or(-1) as u32).collect();
    crate::dlog!("native_mesh: palmap search comp[{ci}] want={want:?} entry={entry:#x} rd={rd_ptr:#x} dh={dh:#x} drw={drw:#x} model={model:#x}");
    let roots = [("entry", entry), ("rd", rd_ptr), ("dh", dh), ("drw", drw), ("model", model), ("skel", skel)];
    let scan = |tag: &str, base: usize, hop: usize| {
        if !plausible(base) || !viper_rt::sys::query(base).is_some_and(|r| r.readable() && base + 0x400 <= r.base + r.size) {
            return;
        }
        for off in (0..0x400usize).step_by(2) {
            let a = base + off;
            let u16s = [0, 1, 2, 3].map(|k| unsafe { rd::<u16>(a + k * 2) } as u32);
            let u32s = [0, 1, 2, 3].map(|k| unsafe { rd::<u32>(a + k * 4) });
            if u16s.as_slice() == want.as_slice() {
                crate::dlog!("native_mesh: palmap FOUND u16 at {tag}+hop{hop:#x}+{off:#x} = {a:#x}");
            }
            if off % 4 == 0 && u32s.as_slice() == want.as_slice() {
                crate::dlog!("native_mesh: palmap FOUND u32 at {tag}+hop{hop:#x}+{off:#x} = {a:#x}");
            }
        }
    };
    let ok = |p: usize| {
        plausible(p)
            && (p & 7) == 0
            && viper_rt::sys::query(p).is_some_and(|r| r.readable() && p + 0x400 <= r.base + r.size)
    };
    for (tag, root) in roots {
        if !plausible(root) {
            continue;
        }
        scan(tag, root, usize::MAX);
        for f in (0..0x400usize).step_by(8) {
            let p = unsafe { rd::<usize>(root + f) };
            if !ok(p) {
                continue;
            }
            scan(tag, p, f);
            for f2 in (0..0x200usize).step_by(8) {
                let p2 = unsafe { rd::<usize>(p + f2) };
                if ok(p2) {
                    scan(tag, p2, (f << 16) | f2);
                }
            }
        }
    }
    crate::dlog!("native_mesh: palmap search done");
}

/// Logs every drawable-looking pointer within the draw handler (`dh + 0..0x400`, one hop), with
/// its LOD0 model/geometry vertex counts, to find what else draws the ped (hair, props).
fn probe_handler_drawables(dh: usize) {
    let readable = |p: usize, len: usize| {
        plausible(p) && viper_rt::sys::query(p).is_some_and(|r| r.readable() && p + len <= r.base + r.size)
    };
    // Candidates: draw handler and render data fields, and one pointer hop from the render data.
    let mut cands: Vec<(String, usize)> = Vec::new();
    for off in (0..0x400usize).step_by(8) {
        cands.push((alloc::format!("dh+{off:#x}"), unsafe { rd::<usize>(dh + off) }));
    }
    for rdp in render_data_ptrs(dh) {
        if !readable(rdp, 0x400) {
            continue;
        }
        for off in (0..0x400usize).step_by(8) {
            let p = unsafe { rd::<usize>(rdp + off) };
            cands.push((alloc::format!("rd+{off:#x}"), p));
            if readable(p, 0x200) {
                for o2 in (0..0x200usize).step_by(8) {
                    cands.push((alloc::format!("rd+{off:#x}->+{o2:#x}"), unsafe { rd::<usize>(p + o2) }));
                }
            }
        }
    }
    let mut seen: Vec<usize> = Vec::new();
    crate::dlog!("native_mesh: drawable probe: {} candidate pointers", cands.len());
    for (tag, p) in cands {
        if seen.contains(&p) {
            continue;
        }
        let off = 0usize;
        let _ = off;
        if !readable(p, 0x100) || !crate::native_vehicle::looks_like_drawable(p) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(p + nm::DRAWABLE_LODS) };
        let models = if readable(lod0, 0x10) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
        let mcnt = if readable(lod0, 0x10) { unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) } } else { 0 };
        let mut info = String::new();
        for mi in 0..(mcnt as usize).min(4) {
            let model = if readable(models, 0x20) { unsafe { rd::<usize>(models + mi * 8) } } else { 0 };
            if let Some(md) = inspect_model(model) {
                let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
                let g0 = if readable(geoms, 8) { unsafe { rd::<usize>(geoms) } } else { 0 };
                let vc = inspect_geometry(g0).map_or(0, |g| g.vert_count);
                let _ = core::fmt::Write::write_fmt(&mut info, format_args!("m{mi}(geoms={} verts~{vc}) ", md.geom_count));
            }
        }
        let b = unsafe { rd::<[u32; 4]>(p + nm::DRAWABLE_BUCKET_MASKS) };
        seen.push(p);
        crate::dlog!("native_mesh: drawable {tag} = {p:#x} buckets={b:x?} {info}");
    }
}

/// Dumps the best host component's raw SoA vertex buffer, channel table, and meshlet buffer of
/// `ped` to `<game>\\viper_vbdump.bin` so the encodings can be studied offline.
///
/// Layout: `b"VBD1"`, `attr_mask: u64`, `vert_count: u32`, `formats: [u8; 52]`,
/// `offsets: [u32; 52]`, `strides: [u8; 52]`, `vb_len: u32`, `md_len: u32`, then the VB bytes
/// and the meshlet bytes.
pub fn dump_host_geometry(ped: &Ped<'_>) -> bool {
    let dh = ped_draw_handler(ped);
    if !plausible(dh) {
        return false;
    }
    SKEL_FOR_PROBE.store(ped_skeleton(ped), core::sync::atomic::Ordering::Relaxed);
    probe_handler_drawables(dh);
    let Some((comp, _drw, _model, geom, _)) = find_best_host_component(dh) else {
        return false;
    };
    let Some(gd) = inspect_geometry(geom) else {
        return false;
    };
    let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
    if !plausible(vcl) || !plausible(gd.vb_gpu_addr) {
        return false;
    }
    let n = unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10;
    let mut out = Vec::new();
    out.extend_from_slice(b"VBD1");
    out.extend_from_slice(&gd.attr_mask.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    let mut vb_len = 128usize;
    let mut offs = [0u32; 52];
    let mut strides = [0u8; 52];
    for ch in 0..52usize {
        out.push(unsafe { rd::<u8>(gd.vdecl + nm::VDECL_FORMATS + ch) });
        offs[ch] = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4) };
        strides[ch] = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + ch) };
        if (gd.attr_mask & (1u64 << ch)) != 0 {
            vb_len = vb_len.max(offs[ch] as usize + strides[ch] as usize * n as usize);
        }
    }
    for o in offs {
        out.extend_from_slice(&o.to_le_bytes());
    }
    out.extend_from_slice(&strides);
    let md_cpu = if plausible(gd.meshlet_buf) {
        unsafe { rd::<usize>(gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) }
    } else {
        0
    };
    let md_len = if plausible(md_cpu) {
        (unsafe { rd::<u32>(gd.meshlet_buf + nm::SGA_BUF_ELEM_COUNT) } as usize * 4).min(64 << 20)
    } else {
        0
    };
    let vb_len = vb_len.min(64 << 20);
    out.extend_from_slice(&(vb_len as u32).to_le_bytes());
    out.extend_from_slice(&(md_len as u32).to_le_bytes());
    out.extend_from_slice(unsafe { core::slice::from_raw_parts(gd.vb_gpu_addr as *const u8, vb_len) });
    if md_len > 0 {
        out.extend_from_slice(unsafe { core::slice::from_raw_parts(md_cpu as *const u8, md_len) });
    }
    let mut path = crate::files::game_folder();
    path.push_str("\\viper_vbdump.bin");
    let wide: Vec<u16> = path.encode_utf16().collect();
    let wp = viper_rt::sys::WidePath::join(&[&wide], "");
    let ok = viper_rt::sys::write_file_atomic(&wp, &out);
    crate::dlog!(
        "native_mesh: dumped comp[{comp}] geom={geom:#x} verts={n} vb_len={vb_len} md_len={md_len} mesh_hdr={:#x} -> {path} ok={ok}",
        gd.meshlet_header
    );
    ok
}

// --- Live Ped Probing / Diagnostics --------------------------------------------------------------

/// Logs the full native RAGE9 drawable, vertex buffer, index buffer, meshlet buffer, shader
/// texture locals, and skeleton (body + facial) bone indices of `ped` for verification.
pub fn probe_ped(_g: &Game<'_>, ped: &Ped<'_>) {
    let Ok(ped_ptr) = ped.entity().live() else {
        crate::dlog!("native_mesh: ped is not alive");
        return;
    };
    if !plausible(ped_ptr) {
        crate::dlog!("native_mesh: invalid ped ptr {ped_ptr:#x}");
        return;
    }

    let skel = ped_skeleton(ped);
    if plausible(skel) {
        let (prim, total, active) = unsafe {
            (
                rd::<i32>(skel + nm::SKEL_PRIMARY_BONES),
                rd::<u32>(skel + nm::SKEL_TOTAL_BONES),
                rd::<i32>(skel + nm::SKEL_ACTIVE_BONES),
            )
        };
        let pelvis = skeleton_bone_index(skel, nm::BONE_PELVIS);
        let spine3 = skeleton_bone_index(skel, nm::BONE_SPINE3);
        let head = skeleton_bone_index(skel, nm::BONE_HEAD);
        let l_arm = skeleton_bone_index(skel, nm::BONE_L_UPPER_ARM);
        let r_arm = skeleton_bone_index(skel, nm::BONE_R_UPPER_ARM);
        let l_thigh = skeleton_bone_index(skel, nm::BONE_L_THIGH);
        let r_thigh = skeleton_bone_index(skel, nm::BONE_R_THIGH);
        crate::dlog!(
            "native_mesh: ped={ped_ptr:#x} skel={skel:#x} bones=(prim={prim} total={total} active={active}) idx=(pelvis={pelvis:?} spine3={spine3:?} head={head:?} l_arm={l_arm:?} r_arm={r_arm:?} l_thigh={l_thigh:?} r_thigh={r_thigh:?})"
        );

        let f_root = skeleton_bone_index(skel, joaat_lower("FACIAL_C_FacialRoot"));
        let fb_root = skeleton_bone_index(skel, joaat_lower("FB_Root"));
        let f_jaw = skeleton_bone_index(skel, joaat_lower("FB_Jaw"));
        let f_rjaw = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_Jaw"));
        let f_leye = skeleton_bone_index(skel, joaat_lower("FB_L_Eyeball"));
        let f_reye = skeleton_bone_index(skel, joaat_lower("FB_R_Eyeball"));
        let f_llid = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_L_EyeLid"));
        let f_rlid = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_R_EyeLid"));
        let f_lbrow = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_L_EyebrowInner"));
        let f_llip = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_L_LipUpper"));
        let f_rlip = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_R_LipUpper"));
        let f_chin = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_C_Chin"));
        let f_tongue = skeleton_bone_index(skel, joaat_lower("FB_Tongue00"));
        crate::dlog!(
            "native_mesh: facial idx=(root={f_root:?} fb_root={fb_root:?} jaw={f_jaw:?} rjaw={f_rjaw:?} chin={f_chin:?} l_eye={f_leye:?} r_eye={f_reye:?} l_lid={f_llid:?} r_lid={f_rlid:?} l_brow={f_lbrow:?} l_lip={f_llip:?} r_lip={f_rlip:?} tongue={f_tongue:?})"
        );
    } else {
        crate::dlog!("native_mesh: ped={ped_ptr:#x} skel=NULL");
    }

    let dh = unsafe { rd::<usize>(ped_ptr + g::ENTITY_DRAWABLE) };
    if !plausible(dh) {
        crate::dlog!("native_mesh: ped={ped_ptr:#x} draw_handler=NULL");
        return;
    }
    let direct_drw = unsafe { rd::<usize>(dh + nm::DH_DRAWABLE) };
    let rd_render = unsafe { rd::<usize>(dh + nm::DH_RENDER_DATA_RENDER) };
    let rd_main = unsafe { rd::<usize>(dh + nm::DH_RENDER_DATA_MAIN) };
    crate::dlog!(
        "native_mesh: draw_handler={dh:#x} direct_drw={direct_drw:#x} rd_render={rd_render:#x} rd_main={rd_main:#x}"
    );

    if plausible(direct_drw) {
        probe_drawable("direct", direct_drw, true);
    }

    if plausible(rd_render) {
        probe_render_data("render", rd_render, true);
    }
    if plausible(rd_main) && rd_main != rd_render {
        probe_render_data("main", rd_main, !plausible(rd_render));
    }
}

fn probe_render_data(tag: &str, rd_ptr: usize, inspect_drawables: bool) {
    let comp_count = unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) };
    let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    let low_lod_count = unsafe { rd::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT) };
    let hidden_mask = unsafe { rd::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK) };
    crate::dlog!(
        "native_mesh: render_data[{tag}]={rd_ptr:#x} comps={comp_count} entries={entries_ptr:#x} low_lod={low_lod_count} hidden=[{:#010x}, {:#010x}]",
        hidden_mask[0],
        hidden_mask[1]
    );

    if comp_count == 0 || comp_count as usize > MAX_PED_COMPONENTS || !plausible(entries_ptr) {
        return;
    }

    let mut detailed = 0usize;
    for i in 0..comp_count as usize {
        let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
        let drw_hd = unsafe { rd::<usize>(entry + nm::COMP_DRW_HD) };
        let sg_hd = unsafe { rd::<usize>(entry + nm::COMP_SG_HD) };
        let drw_mid = unsafe { rd::<usize>(entry + nm::COMP_DRW_MID) };
        let sg_mid = unsafe { rd::<usize>(entry + nm::COMP_SG_MID) };
        let drw_low = unsafe { rd::<usize>(entry + nm::COMP_DRW_LOW) };
        let sg_low = unsafe { rd::<usize>(entry + nm::COMP_SG_LOW) };
        let flags = unsafe { rd::<u8>(entry + nm::COMP_FLAGS) };
        crate::dlog!(
            "native_mesh:   comp[{i}] flags={flags:#04x} hd=(drw={drw_hd:#x} sg={sg_hd:#x}) mid=(drw={drw_mid:#x} sg={sg_mid:#x}) low=(drw={drw_low:#x} sg={sg_low:#x})"
        );

        if inspect_drawables {
            let drw = if plausible(drw_hd) {
                drw_hd
            } else if plausible(drw_mid) {
                drw_mid
            } else if plausible(drw_low) {
                drw_low
            } else {
                0
            };
            if drw != 0 {
                probe_drawable("comp", drw, detailed < 2);
                detailed += 1;
            }
        }
    }
}

fn probe_drawable(tag: &str, drw: usize, dump_bytes: bool) {
    let sg = unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) };
    let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
    let b0 = unsafe { rd::<u32>(drw + nm::DRAWABLE_BUCKET_MASKS) };
    let sg_cnt = if plausible(sg) { unsafe { rd::<u16>(sg + nm::SG_COUNT) } } else { 0 };
    crate::dlog!(
        "native_mesh:   {tag} drw={drw:#x} sg={sg:#x} (shaders={sg_cnt}) lod0={lod0:#x} bucket0={b0:#x}"
    );

    if dump_bytes && plausible(sg) && sg_cnt > 0 {
        let shaders = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
        if plausible(shaders) {
            let sh0 = unsafe { rd::<usize>(shaders) };
            if plausible(sh0) {
                let tpl = unsafe { rd::<usize>(sh0 + nm::SHADER_TEMPLATE) };
                let eff = if plausible(tpl) { unsafe { rd::<usize>(tpl) } } else { 0 };
                if plausible(eff) {
                    let lcnt = unsafe { rd::<u8>(eff + nm::EFFECT_LOCAL_COUNT) };
                    let locals = unsafe { rd::<usize>(eff + nm::EFFECT_LOCALS) };
                    crate::dlog!("native_mesh:     shader[0]={sh0:#x} eff={eff:#x} locals={lcnt}");
                    if plausible(locals) {
                        for li in 0..(lcnt.min(24) as usize) {
                            let lp = locals + li * 16;
                            let nh = unsafe { rd::<u32>(lp) };
                            let sh = unsafe { rd::<u32>(lp + 4) };
                            let slot = unsafe { rd::<u16>(lp + 8) };
                            let ty = unsafe { rd::<u8>(lp + 12) };
                            if ty == VAR_TYPE_TEXTURE {
                                crate::dlog!(
                                    "native_mesh:       tex local[{li}] name={nh:#010x} sem={sh:#010x} slot={slot}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    if !plausible(lod0) {
        return;
    }
    let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
    let mcnt = unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) };
    if !plausible(models) || mcnt == 0 {
        return;
    }
    for mi in 0..(mcnt.min(4) as usize) {
        let model = unsafe { rd::<usize>(models + mi * 8) };
        let Some(mdesc) = inspect_model(model) else {
            continue;
        };
        crate::dlog!(
            "native_mesh:     model[{mi}]={model:#x} geoms={} mat_cnt={} mask={:#x} flags={:#x}",
            mdesc.geom_count,
            mdesc.matrix_count,
            mdesc.mask,
            mdesc.flags
        );
        let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
        if !plausible(geoms) {
            continue;
        }
        for gi in 0..(mdesc.geom_count.min(3) as usize) {
            let geom = unsafe { rd::<usize>(geoms + gi * 8) };
            let Some(gd) = inspect_geometry(geom) else {
                continue;
            };
            crate::dlog!(
                "native_mesh:       geom[{gi}]={geom:#x} vb=(n={} stride={} gpu={:#x}) ib=(n={} stride={} gpu={:#x}) vdecl_mask={:#x} preskin={:#x} md=(cnt={} hdr={:#x} buf={:#x} gpu={:#x})",
                gd.vert_count,
                gd.vert_stride,
                gd.vb_gpu_addr,
                gd.index_count,
                gd.index_stride,
                gd.ib_gpu_addr,
                gd.attr_mask,
                gd.preskin,
                gd.meshlet_count,
                gd.meshlet_header,
                gd.meshlet_buf,
                gd.meshlet_gpu_addr
            );
            if dump_bytes && gi == 0 {
                if plausible(gd.vdecl) && plausible(gd.vb) {
                    let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
                    let actual_vc = if plausible(vcl) {
                        unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) >> 10 }
                    } else {
                        0
                    };
                    let mut ch_info = String::new();
                    for ch in 0..52usize {
                        if (gd.attr_mask & (1u64 << ch)) != 0 {
                            let fmt = unsafe { rd::<u8>(gd.vdecl + nm::VDECL_FORMATS + ch) };
                            let (off, strd) = if plausible(vcl) {
                                unsafe {
                                    (
                                        rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4),
                                        rd::<u8>(vcl + nm::VCL_STRIDES + ch),
                                    )
                                }
                            } else {
                                (0, 0)
                            };
                            let _ = core::fmt::Write::write_fmt(
                                &mut ch_info,
                                format_args!("ch{ch}(fmt={fmt} off={off:#x} str={strd}) "),
                            );
                        }
                    }
                    crate::dlog!(
                        "native_mesh:         soa vcl={vcl:#x} actual_verts={actual_vc} channels=[{ch_info}]"
                    );
                }
                if plausible(gd.vb_gpu_addr) && gd.vert_count >= 4 {
                    let vb_flags = unsafe { rd::<u16>(gd.vb + nm::SGA_BUF_FLAGS) };
                    let vb_tf = unsafe { rd::<u16>(gd.vb + nm::SGA_BUF_TYPE_FMT) };
                    let mut vhex = String::new();
                    for wi in 0..32usize.min(gd.vert_count as usize) {
                        let val = unsafe { rd::<u32>(gd.vb_gpu_addr + wi * 4) };
                        let _ = core::fmt::Write::write_fmt(&mut vhex, format_args!("{val:08x} "));
                    }
                    crate::dlog!("native_mesh:         vb flags={vb_flags:#06x} tf={vb_tf:#06x} hdr[0..32]=[{vhex}]");
                    // Sample first 2 vertices of ch0 (pos), ch4 (nrm), ch28 (uv) for format verification.
                    let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
                    if plausible(vcl) {
                        for ch in [0usize, 4, 28] {
                            if (gd.attr_mask & (1u64 << ch)) != 0 {
                                let off = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4) } as usize;
                                let strd = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + ch) } as usize;
                                if off >= 0x80 && strd >= 4 && off + strd * 2 <= (gd.vert_count as usize) * 4 {
                                    let w0 = unsafe { rd::<u32>(gd.vb_gpu_addr + off) };
                                    let w1 = unsafe { rd::<u32>(gd.vb_gpu_addr + off + 4) };
                                    let w2 = unsafe { rd::<u32>(gd.vb_gpu_addr + off + strd) };
                                    let w3 = unsafe { rd::<u32>(gd.vb_gpu_addr + off + strd + 4) };
                                    crate::dlog!(
                                        "native_mesh:         sample ch{ch} off={off:#x} str={strd}: v0=[{w0:08x} {w1:08x}] v1=[{w2:08x} {w3:08x}]"
                                    );
                                }
                            }
                        }
                    }
                }
                if plausible(gd.meshlet_buf) && gd.meshlet_count > 0 {
                    let md_elems = unsafe { rd::<u32>(gd.meshlet_buf + nm::SGA_BUF_ELEM_COUNT) };
                    let md_flags = unsafe { rd::<u16>(gd.meshlet_buf + nm::SGA_BUF_FLAGS) };
                    let md_tf = unsafe { rd::<u16>(gd.meshlet_buf + nm::SGA_BUF_TYPE_FMT) };
                    let md_cpu = unsafe { rd::<usize>(gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) };
                    let md_gpu = gd.meshlet_gpu_addr;
                    let src = if plausible(md_cpu) { md_cpu } else { md_gpu };
                    crate::dlog!(
                        "native_mesh:         md_buf elems={md_elems} flags={md_flags:#06x} tf={md_tf:#06x} cpu={md_cpu:#x} gpu={md_gpu:#x}"
                    );
                    if plausible(src) {
                        let nwords = (md_elems as usize).min(64);
                        for row in (0..nwords).step_by(16) {
                            let mut mhex = String::new();
                            for wi in row..(row + 16).min(nwords) {
                                let val = unsafe { rd::<u32>(src + wi * 4) };
                                let _ = core::fmt::Write::write_fmt(&mut mhex, format_args!("{val:08x} "));
                            }
                            crate::dlog!("native_mesh:         md_u32[{row}..]=[{mhex}]");
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glb_to_bind_fits_cm_and_tall_scales_accurately() {
        // Real Jason bind positions (pelvis, head, L/R upper arms, L/R feet).
        let jason: [[f32; 3]; 6] = [
            [0.0, 0.012, 0.056],
            [0.0, -0.015, 0.649],
            [0.186, 0.038, 0.451],
            [-0.186, 0.038, 0.451],
            [0.159, 0.063, -0.902],
            [-0.159, 0.063, -0.902],
        ];
        // Same joints in glTF Y-up metres: (x, z+0.95, -y)
        let glb_m: [[f32; 3]; 6] = jason.map(|b| [b[0], b[2] + 0.95, -b[1]]);
        // Centimetre-baked export (100x, no Armature scale node)
        let pairs_cm: Vec<([f32; 3], [f32; 3])> = glb_m
            .iter()
            .zip(&jason)
            .map(|(g, b)| ([g[0] * 100.0, g[1] * 100.0, g[2] * 100.0], *b))
            .collect();
        let fit = GlbToBind::fit(&pairs_cm).expect("fit cm pairs");
        assert!((fit.scale - 0.01).abs() < 1e-4, "scale={}", fit.scale);
        assert!(fit.err < 1e-3, "err={}", fit.err);
        let mapped_head = fit.apply([glb_m[1][0] * 100.0, glb_m[1][1] * 100.0, glb_m[1][2] * 100.0]);
        assert!(dist3(mapped_head, jason[1]) < 1e-3, "mapped_head={mapped_head:?}");

        // Tall 2.5x avatar rescales to ~0.4x.
        let pairs_tall: Vec<([f32; 3], [f32; 3])> = glb_m
            .iter()
            .zip(&jason)
            .map(|(g, b)| ([g[0] * 2.5, g[1] * 2.5, g[2] * 2.5], *b))
            .collect();
        let fit_tall = GlbToBind::fit(&pairs_tall).expect("fit tall pairs");
        assert!((fit_tall.scale - 0.4).abs() < 1e-3, "scale={}", fit_tall.scale);
        assert!(fit_tall.err < 1e-3, "err={}", fit_tall.err);
    }

    #[test]
    fn build_rage_meshlet_buf_rejects_16bit_offset_overflow() {
        // 513 meshlets x 128 vertices = 65,664 total_verts > u16::MAX (65535), while unique
        // vertices stays well below 65535 (128). Must return None rather than wrapping w1.
        let meshlets: Vec<glb::MeshletCluster> = (0..513)
            .map(|_| glb::MeshletCluster {
                vertex_indices: (0..128u32).collect(),
                local_triangles: alloc::vec![[0, 1, 2]],
                bounding_sphere: [0.0, 0.0, 0.0, 1.0],
                cone_axis_cutoff: [0.0, 0.0, 1.0, 1.0],
            })
            .collect();
        let pack = NativeMeshPack {
            vertices: alloc::vec![
                glb::RageSkinnedVertex {
                    pos: [0.0; 3],
                    normal: [0, 0, 32767, 0],
                    tangent: [32767, 0, 0, 32767],
                    uv: [0.0; 2],
                    color: [255; 4],
                    bone_indices: [0; 4],
                    bone_weights: [255, 0, 0, 0],
                };
                128
            ],
            indices: alloc::vec![0, 1, 2],
            meshlets,
            bounding_min: [0.0; 3],
            bounding_max: [1.0; 3],
        };
        assert!(build_rage_meshlet_buf(&pack).is_none());
    }

    #[test]
    fn groups_split_over_related_hosts_before_unrelated_ones() {
        // Hosts: 0 and 1 carry the arm bones (cost 1-2) with 1000 tris of room each; 2 has room
        // for everything but no arm bones (cost 103).
        let groups: Vec<Vec<usize>> = alloc::vec![(0..900).collect(), (900..1500).collect(), (1500..1600).collect()];
        let cost = alloc::vec![
            alloc::vec![1.0, 1.0, 103.0],
            alloc::vec![2.0, 1.0, 103.0],
            alloc::vec![1.8, 1.8, 102.8],
        ];
        let tri_host = assign_groups(&groups, &cost, &[1000, 1000, 5000], 1600).unwrap();
        assert!(tri_host.iter().all(|&h| h != 2), "nothing on the unrelated host while related room is left");
        // Only when related room runs out does the rest go to the unrelated host.
        let tri_host = assign_groups(&groups, &cost, &[700, 700, 5000], 1600).unwrap();
        assert_eq!(tri_host.iter().filter(|&&h| h == 2).count(), 200);
        assert!(assign_groups(&groups, &cost, &[100, 100, 100], 1600).is_none());
    }

    #[test]
    fn joaat_lower_hashes() {
        assert_eq!(joaat_lower(""), 0);
        assert_eq!(joaat_lower("WEAPON_PISTOL"), 0x1B06_D571);
        assert_eq!(joaat_lower("weapon_pistol"), 0x1B06_D571);

        for name in [
            "FACIAL_facialRoot",
            "FACIAL_jaw",
            "FACIAL_L_eye",
            "FACIAL_R_eye",
            "FACIAL_L_lipCorner",
            "FACIAL_R_lipCorner",
        ] {
            assert_eq!(joaat_lower(name), viper_rt::hash::joaat(name), "{name}");
            assert_eq!(
                joaat_lower(name),
                joaat_lower(&name.to_ascii_lowercase()),
                "case-insensitivity for {name}"
            );
        }

        // Verify sampler hashes match layout constants.
        assert_eq!(joaat_lower("DiffuseSampler"), joaat_lower("diffusesampler"));
        const COMPILE_TIME: u32 = joaat_lower("FACIAL_jaw");
        assert_eq!(COMPILE_TIME, joaat_lower("facial_jaw"));
    }

    #[test]
    fn hidden_mask_bit_calculations() {
        // Hide all 0 components -> unchanged
        assert_eq!(compute_hidden_mask([0, 0], 0, None), [0, 0]);

        // Hide all 12 components
        assert_eq!(compute_hidden_mask([0, 0], 12, None), [0x0000_0FFF, 0]);

        // Keep index 0 out of 4
        assert_eq!(compute_hidden_mask([0, 0], 4, Some(0)), [0b1110, 0]);

        // Keep index 31 out of 34 (crosses 32-bit word boundary)
        assert_eq!(
            compute_hidden_mask([0, 0], 34, Some(31)),
            [0x7FFF_FFFF, 0b11]
        );

        // Keep index 33 out of 34 (in second word)
        assert_eq!(
            compute_hidden_mask([0, 0], 34, Some(33)),
            [0xFFFF_FFFF, 0b01]
        );

        // Clamps above 64 without panicking
        assert_eq!(
            compute_hidden_mask([0, 0], 128, None),
            [0xFFFF_FFFF, 0xFFFF_FFFF]
        );

        // Preserves pre-existing bits outside comp_count
        assert_eq!(
            compute_hidden_mask([0x8000_0000, 0x0000_0004], 2, Some(1)),
            [0x8000_0001, 0x0000_0004]
        );
    }

    #[test]
    fn plausible_pointer_validation() {
        assert!(!plausible(0));
        assert!(!plausible(0xFFFF));
        assert!(plausible(0x1_0000));
        assert!(!plausible(0x1_0001));
        assert!(!plausible(0x1_0002));
        assert!(!plausible(0x1_0003));
        assert!(plausible(0x1_0004));
        assert!(plausible(0x0000_7FF7_1234_5678));
        assert!(plausible(0x0000_7FFF_FFFE_FFFC));
        assert!(!plausible(0x0000_7FFF_FFFF_0000));
        assert!(!plausible(usize::MAX));
    }

    #[test]
    fn geometry_desc_flag_helpers() {
        let empty = GeometryDesc::default();
        assert!(!empty.has_meshlets());
        assert!(!empty.has_vertex_buffer());
        assert!(!empty.has_index_buffer());
        assert!(!empty.is_skinned());
        assert!(!empty.has_attr(0));
        assert!(!empty.has_attr(64));
        assert_eq!(empty.attr_count(), 0);

        let raw_hdr = 0xDEAD_BEEF_0000_8000u64 | 42;
        assert_eq!(GeometryDesc::meshlet_count_from_header(raw_hdr), 42);
        let patched_hdr = GeometryDesc::meshlet_header_with_count(raw_hdr, 128);
        assert_eq!(patched_hdr & !0x7FFF_u64, 0xDEAD_BEEF_0000_8000u64);
        assert_eq!(GeometryDesc::meshlet_count_from_header(patched_hdr), 128);

        let desc = GeometryDesc {
            geom: 0x2000_0000,
            vb: 0x2000_1000,
            vert_count: 1024,
            vert_stride: 32,
            vb_gpu_addr: 0x3000_0000,
            ib: 0x2000_2000,
            index_count: 3072,
            index_stride: 2,
            ib_gpu_addr: 0x3001_0000,
            vdecl: 0x2000_3000,
            attr_mask: (1u64 << 0) | (1u64 << 3) | (1u64 << 63),
            preskin: 0x2000_4000,
            meshlet_data: 0x2000_5000,
            meshlet_buf: 0x2000_6000,
            meshlet_header: patched_hdr,
            meshlet_count: GeometryDesc::meshlet_count_from_header(patched_hdr),
            meshlet_gpu_addr: 0x3002_0000,
        };
        assert!(desc.has_meshlets());
        assert!(desc.has_vertex_buffer());
        assert!(desc.has_index_buffer());
        assert!(desc.is_skinned());
        assert!(desc.has_attr(0));
        assert!(!desc.has_attr(1));
        assert!(desc.has_attr(3));
        assert!(desc.has_attr(63));
        assert!(!desc.has_attr(64));
        assert_eq!(desc.attr_count(), 3);
    }

    #[test]
    fn f32_to_f16_conversions() {
        assert_eq!(f32_to_f16(0.0), 0x0000);
        assert_eq!(f32_to_f16(-0.0), 0x8000);
        assert_eq!(f32_to_f16(1.0), 0x3C00);
        assert_eq!(f32_to_f16(-1.0), 0xBC00);
        assert_eq!(f32_to_f16(2.0), 0x4000);
        assert_eq!(f32_to_f16(0.5), 0x3800);
        assert_eq!(f32_to_f16(100_000.0), 0x7BFF); // clamped finite max
    }

    #[test]
    fn rage_soa_vb_and_meshlet_buf_for_ballerina() {
        let path = alloc::format!(
            "{}/../../assets/brainrot/ballerina_cappuccina.glb",
            env!("CARGO_MANIFEST_DIR")
        );
        let bytes = std::fs::read(&path).expect("read ballerina_cappuccina.glb");
        let asset = GlbAsset::from_bytes(&bytes).expect("parse ballerina_cappuccina.glb");

        // Build a template matching live comp[1] (vdecl_mask=0x237330011).
        let mut formats = [0u8; 52];
        let mut old_offsets = [0u32; 52];
        let mut strides = [0u8; 52];
        let chans: &[(usize, u8, u32, u8)] = &[
            (0, 16, 0x80, 8),
            (4, 41, 0x7E0, 4),
            (16, 28, 0xB90, 4),
            (17, 28, 0xF40, 4),
            (20, 3, 0x12F0, 16),
            (21, 3, 0x21B0, 16),
            (24, 28, 0x3070, 4),
            (25, 28, 0x3420, 4),
            (26, 28, 0x37D0, 4),
            (28, 38, 0x3B80, 4),
            (29, 38, 0x3F30, 4),
            (33, 2, 0x42E0, 16),
        ];
        for &(ch, f, o, s) in chans {
            formats[ch] = f;
            old_offsets[ch] = o;
            strides[ch] = s;
        }
        let mut header_u32 = [0u32; 32];
        header_u32[0] = 0x0000_4042; // ch0 off=0x80
        header_u32[1] = 0x0018_3826; // ch24 off=0x3070
        header_u32[2] = 0x0003_F021; // ch4 off=0x7e0
        header_u32[3] = 0x001D_C028; // ch28 off=0x3b80
        header_u32[6] = 0x0005_C826; // ch16 off=0xb90
        header_u32[8] = 0x0009_788C; // ch20 off=0x12f0

        let tpl = SoaTemplate {
            attr_mask: 0x237330011,
            formats,
            old_offsets,
            strides,
            header_u32,
            orig_vert_count: 0,
        };
        let palette: Vec<u32> = (0..asset.joint_names.len() as u32).map(|i| i + 10).collect();
        let built = build_rage_soa_vb_from_template(&asset, &palette, 1, &tpl, 1.0, -1.0)
            .expect("build_rage_soa_vb_from_template");

        assert_eq!(built.vert_count as usize, asset.positions.len());
        assert_eq!(built.bytes.len() % 4, 0);
        // Verify ch0 header dword still points to 0x80 with low byte 0x42.
        let h0 = u32::from_le_bytes(built.bytes[0..4].try_into().unwrap());
        assert_eq!(h0, 0x0000_4042);
        // Verify ch20 header dword points to new ch20 offset with low byte 0x8C.
        let h8 = u32::from_le_bytes(built.bytes[32..36].try_into().unwrap());
        assert_eq!(h8 & 0xFF, 0x8C);
        assert_eq!((h8 >> 8) * 2, built.channel_offsets[20]);

        // Verify meshlet buffer matches exact RAGE9 layout (spatial sort packs meshlets tightly,
        // matching install / install_multi and keeping 16-bit meshlet vertex offsets in range).
        let mut sorted = asset.clone();
        sort_triangles_spatially(&sorted.positions, &mut sorted.indices);
        let pack = NativeMeshPack::from_glb(&sorted, |id| (id & 0x3F) as u8);
        let (md_words, md_hdr) = build_rage_meshlet_buf(&pack).expect("build_rage_meshlet_buf");
        let mcnt = pack.meshlets.len() as u32;
        assert_eq!(md_words[0], 0x8000_0000 | mcnt);
        let total_prims = md_words[1];
        let total_verts = md_words[2];
        assert_eq!(
            md_words.len(),
            3 + (mcnt as usize) * 4 + (total_prims as usize) + (total_verts as usize + 1) / 2
        );
        assert_eq!((md_hdr & 0x7FFF) as u32, mcnt);
        assert_eq!(((md_hdr >> 16) & 0x7F_FFFF) as u32, total_prims);
        assert_eq!(((md_hdr >> 40) & 0x7F_FFFF) as u32, total_verts);
    }
}

/// Like [`bind_shader_group_textures`], for any sampler variables: binds `tex` to each of
/// `hashes` on every shader of the group that has it, saving the previous views.
pub fn bind_shader_group_texture_hashes(sg: usize, hashes: &[u32], tex: usize, backup: &mut ShaderTextureBackup) -> usize {
    if !plausible(sg) || !plausible(tex) {
        return 0;
    }
    let sh_arr = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
    let sh_cnt = (unsafe { rd::<u16>(sg + nm::SG_COUNT) } as usize).min(MAX_GROUP_SHADERS);
    let mut n = 0;
    if plausible(sh_arr) {
        for si in 0..sh_cnt {
            let shader = unsafe { rd::<usize>(sh_arr + si * 8) };
            if !plausible(shader) {
                continue;
            }
            let data = unsafe { rd::<usize>(shader + nm::SHADER_DATA) };
            if !plausible(data) {
                continue;
            }
            for &var_hash in hashes {
                let Some(slot) = shader_var_slot(shader, var_hash, VAR_TYPE_TEXTURE) else { continue };
                if backup.slots.iter().any(|s| s.shader == shader && s.slot == slot) {
                    continue;
                }
                let prev_view = instance_get_texture_view(data, slot);
                backup.slots.push(SavedShaderSlot { shader, slot, var_type: VAR_TYPE_TEXTURE, var_hash, prev_view, streaming_ref: 0 });
                n += 1;
            }
        }
    }
    for &h in hashes {
        set_shader_texture_by_hash(sg, h, tex);
    }
    if plausible(sh_arr) {
        for si in 0..sh_cnt {
            let shader = unsafe { rd::<usize>(sh_arr + si * 8) };
            let data = if plausible(shader) { unsafe { rd::<usize>(shader + nm::SHADER_DATA) } } else { 0 };
            if !plausible(data) {
                continue;
            }
            for &h in hashes {
                if let Some(slot) = shader_var_slot(shader, h, VAR_TYPE_TEXTURE) {
                    OUR_VIEWS.add(instance_get_texture_view(data, slot));
                }
            }
        }
    }
    n
}

/// The HD drawable of each of `ped`'s outfit components (render data entries), in component
/// order; zero where a component has none. Peds showing the same set share these drawables.
pub fn ped_component_drawables(ped: &Ped<'_>) -> Vec<usize> {
    ped_component_drawables_at(ped, nm::COMP_DRW_HD)
}

/// Like [`ped_component_drawables`], for the drawable at `slot` of each component entry
/// (`COMP_DRW_HD`, `COMP_DRW_MID` or `COMP_DRW_LOW`).
pub fn ped_component_drawables_at(ped: &Ped<'_>, slot: usize) -> Vec<usize> {
    let dh = ped_draw_handler(ped);
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return Vec::new() };
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if !plausible(entries) || !crate::native_vehicle::is_readable(entries, comp_count.max(1) * nm::COMP_ENTRY_STRIDE) {
        return Vec::new();
    }
    (0..comp_count)
        .map(|i| {
            let d = unsafe { rd::<usize>(entries + i * nm::COMP_ENTRY_STRIDE + slot) };
            if plausible(d) { d } else { 0 }
        })
        .collect()
}

/// One-line description of a ped's draw handler (direct drawable, render data, components).
pub fn describe_ped_drawables(ped: &Ped<'_>) -> alloc::string::String {
    let dh = ped_draw_handler(ped);
    if !plausible(dh) {
        return alloc::format!("dh={dh:#x} (none)");
    }
    let direct = unsafe { rd::<usize>(dh + nm::DH_DRAWABLE) };
    let rds = render_data_ptrs(dh);
    let comps: Vec<(u32, usize)> = rds
        .iter()
        .map(|&r| (unsafe { rd::<u32>(r + nm::RD_COMP_COUNT) }, unsafe { rd::<usize>(r + nm::RD_COMP_ENTRIES) }))
        .collect();
    let dverts = if plausible(direct) { crate::native_vehicle::drawable_lod0_verts(direct) } else { 0 };
    let dok = plausible(direct) && crate::native_vehicle::looks_like_drawable(direct);
    alloc::format!("dh={dh:#x} direct={direct:#x} (drawable={dok}, lod0 verts={dverts}) render_data={rds:#x?} comps={comps:x?}")
}

/// Dumps the first 0x300 bytes of a ped's first render data as pointers, marking drawables and
/// one level of pointers to drawables (to find where NPC outfits live).
pub fn dump_ped_render_data(ped: &Ped<'_>) {
    let dh = ped_draw_handler(ped);
    let Some(&r) = render_data_ptrs(dh).first() else { return };
    let mut line = alloc::string::String::new();
    for o in (0..0x300usize).step_by(8) {
        let v = unsafe { rd::<usize>(r + o) };
        if !plausible(v) || !crate::native_vehicle::is_readable(v, 0x100) {
            continue;
        }
        let mut tag = "";
        if crate::native_vehicle::looks_like_drawable(v) {
            tag = "DRW";
        } else {
            for k in 0..8 {
                let w = unsafe { rd::<usize>(v + k * 8) };
                if plausible(w) && crate::native_vehicle::is_readable(w, 0x100) && crate::native_vehicle::looks_like_drawable(w) {
                    tag = "->DRW";
                    break;
                }
            }
        }
        if !tag.is_empty() {
            let _ = core::fmt::Write::write_fmt(&mut line, format_args!("+{o:#x}={v:#x}{tag}({}) ", crate::native_vehicle::drawable_lod0_verts(v)));
        }
    }
    let cnt = (unsafe { rd::<u32>(r + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(r + nm::RD_COMP_ENTRIES) };
    let _ = core::fmt::Write::write_fmt(&mut line, format_args!("| count={cnt} entries={entries:#x}: "));
    if plausible(entries) {
        for i in 0..cnt {
            let e = entries + i * nm::COMP_ENTRY_STRIDE;
            let d = unsafe { rd::<usize>(e + nm::COMP_DRW_HD) };
            let ok = plausible(d) && crate::native_vehicle::looks_like_drawable(d);
            let _ = core::fmt::Write::write_fmt(
                &mut line,
                format_args!("[{i}] {d:#x} ok={ok} v={} ", if ok { crate::native_vehicle::drawable_lod0_verts(d) } else { 0 }),
            );
        }
    }
    crate::dlog!("native_mesh: npc rd {r:#x}: {line}");
}

/// Per component of `ped`: (LOW, MID, HD) LOD0 vertex counts (0 when the slot is empty).
pub fn ped_component_lod_verts(ped: &Ped<'_>) -> Vec<(u32, u32, u32)> {
    let dh = ped_draw_handler(ped);
    let Some(&r) = render_data_ptrs(dh).first() else { return Vec::new() };
    let cnt = (unsafe { rd::<u32>(r + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(r + nm::RD_COMP_ENTRIES) };
    if !plausible(entries) || !crate::native_vehicle::is_readable(entries, cnt.max(1) * nm::COMP_ENTRY_STRIDE) {
        return Vec::new();
    }
    let v = |d: usize| if plausible(d) { crate::native_vehicle::drawable_lod0_verts(d) } else { 0 };
    (0..cnt)
        .map(|i| {
            let e = entries + i * nm::COMP_ENTRY_STRIDE;
            unsafe { (v(rd::<usize>(e + nm::COMP_DRW_LOW)), v(rd::<usize>(e + nm::COMP_DRW_MID)), v(rd::<usize>(e + nm::COMP_DRW_HD))) }
        })
        .collect()
}

/// Texture views this generation bound into game shaders (fixed capacity, lock-free).
pub struct ViewSet([core::sync::atomic::AtomicUsize; 256]);

impl ViewSet {
    pub const fn new() -> Self {
        Self([const { core::sync::atomic::AtomicUsize::new(0) }; 256])
    }
    pub fn contains(&self, v: usize) -> bool {
        v != 0 && self.0.iter().any(|a| a.load(core::sync::atomic::Ordering::Relaxed) == v)
    }
    pub fn add(&self, v: usize) {
        if v == 0 || self.contains(v) {
            return;
        }
        for a in &self.0 {
            if a.compare_exchange(0, v, core::sync::atomic::Ordering::Relaxed, core::sync::atomic::Ordering::Relaxed).is_ok() {
                return;
            }
        }
    }
}

pub static OUR_VIEWS: ViewSet = ViewSet::new();

/// One line per shader of `sg`: its texture samplers (name hash) and the view each holds,
/// marking ours.
pub fn describe_shader_group(sg: usize) -> alloc::string::String {
    let mut out = alloc::string::String::new();
    let (Some(arr), Some(cnt)) = (rd_chk::<usize>(sg + nm::SG_SHADERS), rd_chk::<u16>(sg + nm::SG_COUNT)) else { return out };
    for si in 0..(cnt as usize).min(16) {
        let Some(sh) = rd_chk::<usize>(arr + si * 8) else { continue };
        let Some(tpl) = rd_chk::<usize>(sh + nm::SHADER_TEMPLATE) else { continue };
        let (Some(eff), Some(data)) = (rd_chk::<usize>(tpl), rd_chk::<usize>(sh + nm::SHADER_DATA)) else { continue };
        let (Some(n), Some(locals)) = (rd_chk::<u8>(eff + nm::EFFECT_LOCAL_COUNT), rd_chk::<usize>(eff + nm::EFFECT_LOCALS)) else { continue };
        let n = (n as usize).min(24);
        if !crate::native_vehicle::is_readable(locals, n.max(1) * 16) || !crate::native_vehicle::is_readable(data, 0x10) {
            continue;
        }
        let _ = core::fmt::Write::write_fmt(&mut out, format_args!("[sh{si} eff {eff:#x}:"));
        for li in 0..n {
            let lp = locals + li * 16;
            let (name, ty) = unsafe { (rd::<u32>(lp), rd::<u8>(lp + 12)) };
            if ty != 0 {
                continue;
            }
            let slot = unsafe { rd::<u16>(lp + 8) };
            let view = instance_get_texture_view(data, slot);
            let ours = if OUR_VIEWS.contains(view) { "*" } else { "" };
            let _ = core::fmt::Write::write_fmt(&mut out, format_args!(" {name:08x}{ours}"));
        }
        out.push_str("] ");
    }
    out
}

/// The colour sampler of ped shaders that have no `DiffuseTex`.
pub const HASH_ALT_DIFFUSE: u32 = 0x0149_D3C3;

/// Reads a `T` at `addr` only if that memory is committed and readable.
fn rd_chk<T: Copy>(addr: usize) -> Option<T> {
    (plausible(addr) && crate::native_vehicle::is_readable(addr, core::mem::size_of::<T>()))
        .then(|| unsafe { rd::<T>(addr) })
}

/// Address of component `comp`'s entry in each of `ped`'s render data (main and render copies).
pub fn ped_entry_addrs(ped: &Ped<'_>, comp: usize) -> Vec<usize> {
    let dh = ped_draw_handler(ped);
    render_data_ptrs(dh)
        .into_iter()
        .filter_map(|r| {
            let cnt = rd_chk::<u32>(r + nm::RD_COMP_COUNT)? as usize;
            let entries = rd_chk::<usize>(r + nm::RD_COMP_ENTRIES)?;
            let e = entries + comp * nm::COMP_ENTRY_STRIDE;
            (comp < cnt.min(MAX_PED_COMPONENTS) && crate::native_vehicle::is_readable(e, nm::COMP_ENTRY_STRIDE))
                .then_some(e)
        })
        .collect()
}

/// Whether `shader` and the template/effect it points at are readable.
fn shader_readable(sh: usize) -> bool {
    let Some(tpl) = rd_chk::<usize>(sh + nm::SHADER_TEMPLATE) else { return false };
    let Some(eff) = rd_chk::<usize>(tpl) else { return false };
    crate::native_vehicle::is_readable(eff, 0x100)
}

/// Index of the first shader in `sg` that has a `DiffuseTex` sampler.
pub fn sg_diffuse_shader(sg: usize) -> Option<u16> {
    let arr = rd_chk::<usize>(sg + nm::SG_SHADERS)?;
    let cnt = (rd_chk::<u16>(sg + nm::SG_COUNT)? as usize).min(MAX_GROUP_SHADERS);
    if cnt == 0 || !crate::native_vehicle::is_readable(arr, cnt * 8) {
        return None;
    }
    (0..cnt)
        .find(|&i| {
            let sh = unsafe { rd::<usize>(arr + i * 8) };
            shader_readable(sh) && shader_var_slot(sh, nm::HASH_DIFFUSE_TEX, VAR_TYPE_TEXTURE).is_some()
        })
        .map(|i| i as u16)
}

/// The HD shader groups (with a `DiffuseTex` shader) of `ped`'s components other than `skip`.
pub fn ped_spare_diffuse_groups(ped: &Ped<'_>, skip: &[usize]) -> Vec<(usize, u16)> {
    let mut out: Vec<(usize, u16)> = Vec::new();
    let dh = ped_draw_handler(ped);
    let Some(&r) = render_data_ptrs(dh).first() else { return out };
    let Some(cnt) = rd_chk::<u32>(r + nm::RD_COMP_COUNT) else { return out };
    let cnt = (cnt as usize).min(MAX_PED_COMPONENTS);
    let Some(entries) = rd_chk::<usize>(r + nm::RD_COMP_ENTRIES) else { return out };
    for i in 0..cnt {
        if skip.contains(&i) {
            continue;
        }
        let Some(sg) = rd_chk::<usize>(entries + i * nm::COMP_ENTRY_STRIDE + nm::COMP_SG_HD) else { continue };
        if let Some(idx) = sg_diffuse_shader(sg) {
            if !out.iter().any(|(s, _)| *s == sg) {
                out.push((sg, idx));
            }
        }
    }
    out
}

/// As [`ped_spare_diffuse_groups`], with the vertex channel mask of each group's HD drawable.
/// Every shader group the ped's components currently draw with: each entry's HD group and its
/// drawable's own group (`drawable + 0x10`). Cheap enough to call every frame.
pub fn ped_live_shader_groups(ped: &Ped<'_>) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    let dh = ped_draw_handler(ped);
    for r in render_data_ptrs(dh) {
        let Some(cnt) = rd_chk::<u32>(r + nm::RD_COMP_COUNT) else { continue };
        let Some(entries) = rd_chk::<usize>(r + nm::RD_COMP_ENTRIES) else { continue };
        let cnt = (cnt as usize).min(MAX_PED_COMPONENTS);
        // One check for the whole entry array instead of one per field (runs every frame).
        if cnt == 0 || !plausible(entries) || !crate::native_vehicle::is_readable(entries, cnt * nm::COMP_ENTRY_STRIDE) {
            continue;
        }
        for i in 0..cnt {
            let e = entries + i * nm::COMP_ENTRY_STRIDE;
            let sg = unsafe { rd::<usize>(e + nm::COMP_SG_HD) };
            if sg != 0 {
                out.push(sg);
            }
            let d = unsafe { rd::<usize>(e + 0x30) };
            if d != 0 {
                if let Some(sg) = rd_chk::<usize>(d + 0x10) {
                    out.push(sg);
                }
            }
        }
    }
    out
}

pub fn ped_spare_diffuse_groups_masked(ped: &Ped<'_>, skip: &[usize]) -> Vec<(usize, u16, u64)> {
    let mut out: Vec<(usize, u16, u64)> = Vec::new();
    let dh = ped_draw_handler(ped);
    let Some(&r) = render_data_ptrs(dh).first() else { return out };
    let Some(cnt) = rd_chk::<u32>(r + nm::RD_COMP_COUNT) else { return out };
    let cnt = (cnt as usize).min(MAX_PED_COMPONENTS);
    let Some(entries) = rd_chk::<usize>(r + nm::RD_COMP_ENTRIES) else { return out };
    for i in 0..cnt {
        if skip.contains(&i) {
            continue;
        }
        let e = entries + i * nm::COMP_ENTRY_STRIDE;
        let (Some(sg), Some(d)) = (rd_chk::<usize>(e + nm::COMP_SG_HD), rd_chk::<usize>(e + 0x30)) else { continue };
        if let Some(idx) = sg_diffuse_shader(sg) {
            let mask = crate::native_vehicle::drawable_attr_mask(d);
            if mask != 0 && !out.iter().any(|(s, _, _)| *s == sg) {
                out.push((sg, idx, mask));
            }
        }
        let _ = i;
    }
    out
}

/// Shader index used by the first LOD0 geometry of `drw`.
pub fn drawable_first_shader_index(drw: usize) -> Option<u16> {
    let lod0 = rd_chk::<usize>(drw + nm::DRAWABLE_LODS)?;
    let models = rd_chk::<usize>(lod0 + nm::LOD_MODELS)?;
    let m = rd_chk::<usize>(models)?;
    let arr = rd_chk::<usize>(m + nm::MODEL_SHADER_IDX)?;
    rd_chk::<u16>(arr)
}

/// The effect (`grcEffect*`) of shader `idx` in group `sg` (0 if unreadable).
pub fn sg_shader_effect(sg: usize, idx: u16) -> usize {
    let Some(arr) = rd_chk::<usize>(sg + nm::SG_SHADERS) else { return 0 };
    let Some(sh) = rd_chk::<usize>(arr + idx as usize * 8) else { return 0 };
    let Some(tpl) = rd_chk::<usize>(sh + nm::SHADER_TEMPLATE) else { return 0 };
    rd_chk::<usize>(tpl).unwrap_or(0)
}

/// Points every LOD0 geometry of `drw` at shader `idx`; returns (shader index array entry, old).
pub fn set_all_geometry_shaders(drw: usize, idx: u16) -> Vec<(usize, u16)> {
    let mut out = Vec::new();
    let Some(lod0) = rd_chk::<usize>(drw + nm::DRAWABLE_LODS) else { return out };
    let Some(models) = rd_chk::<usize>(lod0 + nm::LOD_MODELS) else { return out };
    let Some(mcnt) = rd_chk::<u16>(lod0 + nm::LOD_COUNT) else { return out };
    for mi in 0..(mcnt as usize).min(8) {
        let Some(m) = rd_chk::<usize>(models + mi * 8) else { continue };
        let Some(arr) = rd_chk::<usize>(m + nm::MODEL_SHADER_IDX) else { continue };
        let Some(gc) = rd_chk::<u16>(m + nm::MODEL_GEOM_COUNT) else { continue };
        let gc = (gc as usize).min(32);
        if gc == 0 || !crate::native_vehicle::is_readable(arr, gc * 2) {
            continue;
        }
        for gi in 0..gc {
            let a = arr + gi * 2;
            let old = unsafe { rd::<u16>(a) };
            out.push((a, old));
            unsafe { wr::<u16>(a, idx) };
        }
    }
    out
}

// Secondary motion in bind space. The original packed positions are immutable.
// Keep the roots fixed and interpolate three damped links along each lock.
// Rider corrections live entirely on the two private player buffers.
// Blend torso and belt influences together over a longer section of the back.
struct RiderWeights {
    offset:usize, stride:usize, index_offset:usize, last:bool,
    foot:Vec<([u8;4],[u32;4])>, bike:Vec<([u8;4],[u32;4])>
}
fn ease(x:f32)->f32 {let t=x.clamp(0.,1.);t*t*(3.-2.*t)}
impl RiderWeights {
    fn new(b:&BuiltSoaVb,order:&[u32],a:&GlbAsset,map:&[u16],tpl:&SoaTemplate)->Option<Self>{
        let stride=tpl.strides[20] as usize;
        if !matches!(stride,4|16)||tpl.strides[16]!=4||tpl.formats[16]!=28||map.len()<4{return None;}
        let waist=|i:usize|{
            let p=a.positions[i];
            (2285..5006).contains(&i) && p[0].abs()<0.195 && (0.93..1.31).contains(&p[1])
            && a.weights[i].iter().zip(a.joints[i].iter()).all(|(&w,&j)|w<0.001||j<4)
        };
        let start=order.iter().position(|&i|waist(i as usize))?;
        let end=order.iter().rposition(|&i|waist(i as usize))?+1;
        let offset=b.channel_offsets[16] as usize+4*start;
        let index_offset=b.channel_offsets[20] as usize+stride*start;
        if b.channel_offsets[16]<128||b.channel_offsets[20]<128||map[..4].iter().any(|&x|x>=256){return None;}
        let mut foot=Vec::new();let mut bike=Vec::new();let mut count=0;
        for (k,&id) in order[start..end].iter().enumerate(){
            let i=id as usize;
            let w:[u8;4]=b.bytes.get(offset+4*k..offset+4*k+4)?.try_into().ok()?;
            let mut idx=[0u32;4];
            for j in 0..4{
                let off=index_offset+k*stride+j*stride/4;
                idx[j]=if stride==4{*b.bytes.get(off)? as u32}else{u32::from_le_bytes(b.bytes.get(off..off+4)?.try_into().ok()?)};
            }
            foot.push((w,idx));
            if !waist(i){bike.push((w,idx));continue;}
            let y=a.positions[i][1];
            let blend=0.82*ease((y-0.93)/0.09)*ease((1.31-y)/0.12);
            let spine=ease((y-0.94)/0.27);
            let mid=ease((y-1.03)/0.24);
            let high=ease((y-1.13)/0.26);
            let mut weights=[1.-spine,spine-mid,mid-high,high];
            for x in &mut weights{*x*=blend;}
            for (&j,&v) in a.joints[i].iter().zip(a.weights[i].iter()){if j<4{weights[j as usize]+=v*(1.-blend);}}
            let mut keys=[0usize,1,2,3];
            keys.sort_by(|&a,&b|weights[b].total_cmp(&weights[a]));
            bike.push((quantize_weights_u8(keys.map(|j|weights[j])),keys.map(|j|map[j] as u32)));
            count+=1;
        }
        crate::log!("Rider waist {count} vertices, stride {stride}");
        Some(Self{offset,stride,index_offset,last:false,foot,bike})
    }
    fn update(&mut self,cpu:usize,gpu:usize,riding:bool){
        if riding==self.last{return;}
        let data=if riding{&self.bike}else{&self.foot};
        let w=cpu+self.offset;let j=cpu+self.index_offset;
        if !crate::native_vehicle::is_writable(w,4*data.len())||!crate::native_vehicle::is_writable(j,self.stride*data.len()){return;}
        for (k,&(weights,indices)) in data.iter().enumerate(){
            if self.foot[k]==self.bike[k]{continue;}
            unsafe{
                if self.stride==4{wr::<[u8;4]>(j+4*k,indices.map(|x|x as u8));}
                else {wr::<[u32;4]>(j+16*k,indices);}
                wr::<[u8;4]>(w+4*k,weights);
            }
        }
        let i=gpu_refresh(gpu+self.index_offset,self.stride*data.len());
        let v=gpu_refresh(gpu+self.offset,4*data.len());
        self.last=riding;
        crate::log!("Rider waist active={riding} indices={i:x?} weights={v:x?}");
    }
}

struct Flex {
    waist:Option<RiderWeights>, ride:f32, shape:Vec<(usize,[f32;3])>,
    owner:usize, cpu:usize, gpu:usize, off:usize, inv:[f32;3],
    rest:Vec<u64>, out:Vec<u64>, points:Vec<(usize,usize,f32)>,
    prev:[f32;8], time:u64, speed:[f32;3], x:[[f32;3];6], v:[[f32;3];6],
    wave:[f32;2], frames:u32,
}
impl Flex {
    fn new(owner:usize,b:&BuiltSoaVb,order:&[u32],a:&GlbAsset,map:&[u16],tpl:&SoaTemplate)->Option<Self>{
        if a.positions.len()!=12945 || order.len()!=b.vert_count as usize || b.channel_offsets[0]<128{return None;}
        let mut points=Vec::new();let mut shape=Vec::new();
        for (k,&id) in order.iter().enumerate(){
            let i=id as usize;
            let p=*a.positions.get(i)?;
            let uv=*a.uvs.get(i)?;
            // RAGE packed position space is up, back, left.
            if (7068..10665).contains(&i) && uv[0]<0.5 && uv[1]>0.5 && a.joints.get(i)?[0]==4 {
                let rear=ease((0.055-p[2])/0.145);
                let bend=ease((1.735-p[1])/0.32)*rear;
                let tip=ease((1.51-p[1])/0.43);
                if bend>0.0{shape.push((k,[bend*(0.012+0.035*tip),bend*(0.092+0.042*tip),0.]));}
            }
            if (2285..5006).contains(&i) && p[0].abs()<0.21 {
                let band=ease((p[1]-0.94)/0.16)*ease((1.27-p[1])/0.17);
                if band>0. && p[2]<0.10 {
                    shape.push((k,[0.,0.026*band*ease((0.10-p[2])/0.16),-p[0]*band*0.13]));
                }
            }
            let (base,t)=if i>=11540 && uv[0]>0.5 && uv[1]<0.5 {
                (0,(0.99-p[1])/0.78)
            }else if (7068..10665).contains(&i) && uv[0]<0.5 && uv[1]>0.5 && a.joints.get(i)?[0]==4{
                (3,(1.68-p[1])/0.57)
            }else{continue};
            if t>0.0 {points.push((k,base,t.min(1.0)));}
        }
        let start=points.first()?.0.min(shape.first().map_or(usize::MAX,|e|e.0));
        let end=points.last()?.0.max(shape.last().map_or(0,|e|e.0))+1;
        let off=b.channel_offsets[0] as usize+start*8;
        let rest:Vec<u64>=b.bytes.get(off..off+(end-start)*8)?.chunks_exact(8).map(|x|u64::from_le_bytes(x.try_into().unwrap())).collect();
        let mut inv=[0.;3];
        for i in 0..3 {inv[i]=1./f32::from_le_bytes(b.bytes[112+4*i..116+4*i].try_into().ok()?);if !inv[i].is_finite(){return None;}}
        let cpu=rd_chk::<usize>(owner+nm::SGA_BUF_CPU_PTR)?;
        let gpu=rd_chk::<usize>(owner+nm::SGA_BUF_GPU_ADDR)?;
        if !plausible(cpu)||!plausible(gpu)||!crate::native_vehicle::is_writable(cpu+off,rest.len()*8){return None;}
        for z in &mut points{z.0-=start;}for z in &mut shape{z.0-=start;}
        let tails=points.iter().filter(|p|p.1==0).count();
        crate::log!("Holo flex tail={} hair={} range={} cpu={cpu:x} gpu={gpu:x}",tails,points.len()-tails,rest.len());
        Some(Self{waist:RiderWeights::new(b,order,a,map,tpl),ride:0.,shape,owner,cpu,gpu,off,inv,out:rest.clone(),rest,points,prev:[0.;8],time:0,speed:[0.;3],x:[[0.;3];6],v:[[0.;3];6],wave:[0.,1.],frames:0})
    }
    fn step(&mut self,now:u64,p:[f32;8],bike:bool){
        let ms=now.saturating_sub(self.time);
        if ms<12 || !p.iter().all(|z|z.is_finite()){return;}
        let old=self.prev;
        self.prev=p;self.time=now;
        let d=[p[0]-old[0],p[1]-old[1],p[2]-old[2]];
        if ms>180 || d.iter().any(|z|z.abs()>1.8){
            self.speed=[0.;3];self.v=[[0.;3];6];self.x=[[0.;3];6];return;
        }
        let dt=ms as f32*0.001;
        let target=if bike{(0.70+0.85*(p[6]-0.22)).clamp(0.70,1.10)}else{0.0};
        self.ride+=(target-self.ride)*(dt*8.).min(1.);
        if !bike && self.ride<0.001 {self.ride=0.;}
        let vel=[(d[0]*p[4]-d[1]*p[3])/dt,(d[0]*p[3]+d[1]*p[4])/dt,d[2]/dt];
        let accel=|i:usize|((vel[i]-self.speed[i])/dt).clamp(-10.,10.);
        let side=accel(0);let front=accel(1);let up=accel(2);
        self.speed=vel;
        let turn=((p[3]*old[4]-p[4]*old[3])/dt).clamp(-4.,4.);
        let pace=(vel[1].abs()+vel[0].abs()).min(7.);
        let head=|i:usize|((p[i]-old[i])/dt).clamp(-1.,1.);
        let steps=(ms+7)/8;
        let h=dt/steps as f32;
        for _ in 0..steps{
            self.wave[0]+=h*2.4*self.wave[1];self.wave[1]-=h*2.4*self.wave[0];
            let sway=self.wave[0];
            let goals=[
                [0.010*sway+0.017*pace+0.003*up,0.025*pace+0.003*front,0.072*sway-0.039*turn-0.006*side],
                [0.003*pace-0.016*head(7),0.009*pace+0.001*front+0.015*head(6),0.004*sway-0.015*turn-0.002*side-0.028*head(5)]
            ];
            for j in 0..6{
                let w=if j<3{10.0}else{16.0};
                for a in 0..3{
                    let target=if j%3==0 {goals[j/3][a]}else{self.x[j-1][a]};
                    self.v[j][a]+=h*(w*w*(target-self.x[j][a])-1.53*w*self.v[j][a]);
                    self.x[j][a]+=h*self.v[j][a];
                }
            }
        }
        self.out.copy_from_slice(&self.rest);
        for &(k,base,t) in &self.points {
            let u=t*2.;let j=base+(u as usize).min(1);let f=u-(j-base) as f32;
            let r=self.rest[k];let mut q=[(r>>8)&0xffffff, (r&255)|((r>>24)&0xffff00),r>>48];
            for i in 0..3 {
                let limit=if base==0{[0.14,0.20,0.26]}else{[0.04,0.075,0.10]};
                let delta=((1.-f)*self.x[j][i]+f*self.x[j+1][i]).clamp(-limit[i],limit[i]);
                let z=delta*t*t*self.inv[i];
                q[i]=(q[i] as i64+(z+if z<0.{-0.5}else{0.5}) as i64).clamp(0,if i==2{65535}else{16777215}) as u64;
            }
            self.out[k]=(q[0]<<8)|(q[1]&255)|((q[1]&0xffff00)<<24)|(q[2]<<48);
        }
        if self.ride>0. {
            for &(k,offset) in &self.shape {
                let r=self.out[k];
                let mut q=[(r>>8)&0xffffff, (r&255)|((r>>24)&0xffff00),r>>48];
                for i in 0..3{
                    let z=offset[i]*self.ride*self.inv[i];
                    q[i]=(q[i] as i64+(z+if z<0.{-0.5}else{0.5}) as i64).clamp(0,if i==2{65535}else{16777215}) as u64;
                }
                self.out[k]=(q[0]<<8)|(q[1]&255)|((q[1]&0xffff00)<<24)|(q[2]<<48);
            }
        }
        let len=self.out.len()*8;
        if rd_chk::<usize>(self.owner+nm::SGA_BUF_CPU_PTR)!=Some(self.cpu)||rd_chk::<usize>(self.owner+nm::SGA_BUF_GPU_ADDR)!=Some(self.gpu)||!crate::native_vehicle::is_writable(self.cpu+self.off,len){return;}
        unsafe{core::ptr::copy_nonoverlapping(self.out.as_ptr() as *const u8,(self.cpu+self.off) as *mut u8,len);}
        let result=gpu_refresh(self.gpu+self.off,len);
        if let Some(w)=&mut self.waist{w.update(self.cpu,self.gpu,self.ride>0.35);}
        self.frames+=1;
        if self.frames==60||self.frames%600==0{crate::log!("Flex {} upload={:x?} tip={:?} hair={:?}",self.frames,result,self.x[2],self.x[5]);}
    }
}
impl NativePedMeshSwap {
    pub fn tick_flex(&mut self,ped:&Ped<'_>,now:u64){
        if !self.is_live()||self.render_data_moved(){return;}
        let (Ok(p),Ok([r,f,_]))=(ped.position(),ped.entity().basis())else{return};
        let head=ped.head_position().unwrap_or(p)-p;
        let state=[p.x,p.y,p.z,f.x,f.y,head.x*r.x+head.y*r.y,head.x*f.x+head.y*f.y,head.z];
        let bike=ped.vehicle().ok().flatten().and_then(|v|v.wheel_count().ok())==Some(2);
        for part in &mut self.parts{if let Some(flex)=part.flex.as_mut(){flex.step(now,state,bike);}}
    }
}

