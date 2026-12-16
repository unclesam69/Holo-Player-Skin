//! Per-draw ped component textures. The ped draw handler (`0x3AE7E0`) sets each component's
//! textures right before drawing it (`0x293C10`: diffuse, bump, spec and the outfit shaders'
//! colour sampler `0x0149D3C3`, from the ped's texture table), overriding anything bound to the
//! shader. Its three calls are redirected here: the original runs, then the textures of the
//! character a swapped component shows are set on top.

use core::sync::atomic::{AtomicUsize, Ordering, Ordering::Relaxed};

const SETTER_RVA: u32 = 0x0029_3C10;
/// `grmShaderGroup` texture-by-name setter: (texture, group, name hash).
const SET_TEX_RVA: usize = 0x0516_0E40;
const CALL_SITES: [u32; 3] = [0x003A_E8C6, 0x003A_E92D, 0x003A_E994];

/// Per-component render-thread material & palette binder:
/// `sub_144E2F530(CPedDrawHandler* dh, rmcDrawable* drw, u32* pass, u32 comp_idx, u8 flag)`.
/// Uploads cbuffer `0xF6C3FF80` from `*(dh + 0x5C0) + comp * 0x80`, palette `0x2737F80B` from
/// `dh + 0x880`, and global texture `0x822F6C34`.
const MAT_SETUP_RVA: u32 = 0x04E2_F530;
const MAT_CALL_SITES: [u32; 2] = [0x027A_5F8E, 0x027A_6630];

/// Per-component render-thread drawable & shader-group lookup:
/// `sub_1402A8970(entry, lod, *mut drw, *mut sg, *mut out_lod, *mut out_flag) -> *mut u8`.
/// The game resets `*(entry + 0x20)` back to 0 every frame on NPCs, so we override `*out_sg`
/// directly in the render thread when `*out_drw` is a retargeted soldier drawable.
const GET_COMP_RVA: u32 = 0x002A_8970;
const GET_COMP_CALL_SITES: [u32; 2] = [0x027A_5C41, 0x027A_6443];

const HASH_DIFFUSE: u32 = 0xC8E8_C282;
const HASH_BUMP: u32 = 0xD7C3_8241;
const HASH_SPEC: u32 = 0xC1C0_1CC4;
const HASH_ALT: u32 = 0x0149_D3C3;

const SLOTS: usize = 1024;
/// (shader group, unused, diffuse, bump, spec); 0 = free.
static MAP: [[AtomicUsize; 5]; SLOTS] = [const { [const { AtomicUsize::new(0) }; 5] }; SLOTS];
/// Used slots of `MAP` (the render-thread hook scans only these).
static MAP_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Original 5 bytes of each call site (restored on unload).
static SAVED: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static MAT_SAVED: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GET_COMP_SAVED: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static INSTALLED: AtomicUsize = AtomicUsize::new(0);
static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
pub static CALLS: AtomicUsize = AtomicUsize::new(0);
pub static HITS: AtomicUsize = AtomicUsize::new(0);
/// Last few (tbl, comp) seen, for diagnostics.
pub static LAST: [[AtomicUsize; 2]; 4] = [const { [const { AtomicUsize::new(0) }; 2] }; 4];

/// Full-RGB lender `(CPedDrawHandler*, comp_idx, last_flag)` substituted into `sub_144E2F530`
/// when drawing swapped soldier components that borrowed Jason's shader group.
/// `LENDER_DH == 0` disables substitution.
static LENDER_DH: AtomicUsize = AtomicUsize::new(0);
static LENDER_COMP: AtomicUsize = AtomicUsize::new(0);
static LENDER_FLAG: AtomicUsize = AtomicUsize::new(0);
/// `(CPedDrawHandler*, comp_idx)` pairs that should borrow the lender's material & palette state.
static MAT_TARGETS: [[AtomicUsize; 2]; SLOTS] = [const { [const { AtomicUsize::new(0) }; 2] }; SLOTS];
static MAT_TARGET_COUNT: AtomicUsize = AtomicUsize::new(0);
pub static MAT_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static MAT_HITS: AtomicUsize = AtomicUsize::new(0);

/// `(rmcDrawable*, borrowed_sg*)` pairs whose `*out_sg` is overridden in `sub_1402A8970`.
static SG_MAP: [[AtomicUsize; 2]; SLOTS] = [const { [const { AtomicUsize::new(0) }; 2] }; SLOTS];
static SG_MAP_COUNT: AtomicUsize = AtomicUsize::new(0);
pub static SG_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static SG_HITS: AtomicUsize = AtomicUsize::new(0);

type Setter = unsafe extern "C" fn(usize, usize, u32, u32) -> usize;
type SetTex = unsafe extern "C" fn(usize, usize, u64) -> usize;
type MatSetup = unsafe extern "C" fn(usize, usize, usize, u32, u8) -> usize;
type GetComp = unsafe extern "C" fn(usize, u8, *mut usize, *mut usize, *mut u8, *mut u8) -> usize;

unsafe extern "C" fn get_comp_hook(
    entry: usize,
    lod: u8,
    out_drw: *mut usize,
    out_sg: *mut usize,
    out_lod: *mut u8,
    out_flag: *mut u8,
) -> usize {
    let base = GAME_BASE.load(Relaxed);
    let orig: GetComp = unsafe { core::mem::transmute(base + GET_COMP_RVA as usize) };
    let r = unsafe { orig(entry, lod, out_drw, out_sg, out_lod, out_flag) };
    if viper::debug::enabled() {
        SG_CALLS.fetch_add(1, Relaxed);
    }
    let n = SG_MAP_COUNT.load(Ordering::Acquire).min(SLOTS);
    if n != 0 && !out_drw.is_null() && !out_sg.is_null() {
        let drw = unsafe { *out_drw };
        if drw != 0 {
            for slot in &SG_MAP[..n] {
                if slot[0].load(Relaxed) == drw {
                    let sg = slot[1].load(Relaxed);
                    if sg != 0 {
                        unsafe { *out_sg = sg };
                        if viper::debug::enabled() {
                            SG_HITS.fetch_add(1, Relaxed);
                        }
                    }
                    break;
                }
            }
        }
    }
    r
}

unsafe extern "C" fn mat_hook(dh: usize, drw: usize, pass: usize, comp: u32, flag: u8) -> usize {
    let base = GAME_BASE.load(Relaxed);
    let orig: MatSetup = unsafe { core::mem::transmute(base + MAT_SETUP_RVA as usize) };
    if viper::debug::enabled() {
        MAT_CALLS.fetch_add(1, Relaxed);
    }
    let lender_dh = LENDER_DH.load(Ordering::Acquire);
    if lender_dh != 0 {
        let lender_comp = LENDER_COMP.load(Relaxed) as u32;
        if dh == lender_dh && comp == lender_comp {
            LENDER_FLAG.store(flag as usize, Relaxed);
        } else if dh != lender_dh {
            let n = MAT_TARGET_COUNT.load(Ordering::Acquire).min(SLOTS);
            let comp_u = comp as usize;
            for slot in &MAT_TARGETS[..n] {
                if slot[0].load(Relaxed) == dh && slot[1].load(Relaxed) == comp_u {
                    if viper::debug::enabled() {
                        MAT_HITS.fetch_add(1, Relaxed);
                    }
                    let lflag = LENDER_FLAG.load(Relaxed) as u8;
                    return unsafe { orig(lender_dh, drw, pass, lender_comp, lflag) };
                }
            }
        }
    }
    unsafe { orig(dh, drw, pass, comp, flag) }
}

unsafe extern "C" fn setter_hook(tbl: usize, sg: usize, comp: u32, flag: u32) -> usize {
    let base = viper_rt::hooks::game_base();
    GAME_BASE.store(base, Relaxed);
    let orig: Setter = unsafe { core::mem::transmute(base + SETTER_RVA as usize) };
    let r = unsafe { orig(tbl, sg, comp, flag) };
    // Debug-only bookkeeping (shared counters are contended across render threads).
    if viper::debug::enabled() {
        let n = CALLS.fetch_add(1, Relaxed);
        let l = &LAST[n & 3];
        l[0].store(tbl, Relaxed);
        l[1].store(comp as usize, Relaxed);
    }
    let n = MAP_COUNT.load(Ordering::Acquire).min(SLOTS);
    for m in &MAP[..n] {
        // Keyed by shader group: a host drawable's group is shared by every ped wearing it, and
        // each ped's setup re-binds its own textures into it (last one wins).
        let _ = (tbl, comp);
        if m[0].load(Relaxed) == sg {
            let set: SetTex = unsafe { core::mem::transmute(base + SET_TEX_RVA) };
            let d = m[2].load(Relaxed);
            if d != 0 {
                unsafe {
                    set(d, sg, HASH_DIFFUSE as u64);
                    set(d, sg, HASH_ALT as u64);
                }
            }
            for (i, h) in [(3usize, HASH_BUMP), (4, HASH_SPEC)] {
                let t = m[i].load(Relaxed);
                if t != 0 {
                    unsafe { set(t, sg, h as u64) };
                }
            }
            if viper::debug::enabled() {
                HITS.fetch_add(1, Relaxed);
            }
            break;
        }
    }
    r
}

/// Sets the textures on `sg` now (same calls as the hook).
pub fn apply(sg: usize, d: usize, b: usize, sp: usize) {
    let base = viper_rt::hooks::game_base();
    GAME_BASE.store(base, Relaxed);
    let set: SetTex = unsafe { core::mem::transmute(base + SET_TEX_RVA) };
    unsafe {
        set(d, sg, HASH_DIFFUSE as u64);
        set(d, sg, HASH_ALT as u64);
        if b != 0 {
            set(b, sg, HASH_BUMP as u64);
        }
        if sp != 0 {
            set(sp, sg, HASH_SPEC as u64);
        }
    }
}

/// Redirects the draw handler's texture-setter and material-setup calls (once).
pub fn install() -> Result<(), alloc::string::String> {
    if INSTALLED.load(Relaxed) != 0 {
        return Ok(());
    }
    let base = viper_rt::hooks::game_base();
    GAME_BASE.store(base, Relaxed);
    for (i, &rva) in CALL_SITES.iter().enumerate() {
        let a = base + rva as usize;
        let mut b = [0u8; 8];
        unsafe { core::ptr::copy_nonoverlapping(a as *const u8, b.as_mut_ptr(), 5) };
        SAVED[i].store(usize::from_le_bytes(b), Relaxed);
    }
    for (i, &rva) in MAT_CALL_SITES.iter().enumerate() {
        let a = base + rva as usize;
        let mut b = [0u8; 8];
        unsafe { core::ptr::copy_nonoverlapping(a as *const u8, b.as_mut_ptr(), 5) };
        MAT_SAVED[i].store(usize::from_le_bytes(b), Relaxed);
    }
    for (i, &rva) in GET_COMP_CALL_SITES.iter().enumerate() {
        let a = base + rva as usize;
        let mut b = [0u8; 8];
        unsafe { core::ptr::copy_nonoverlapping(a as *const u8, b.as_mut_ptr(), 5) };
        GET_COMP_SAVED[i].store(usize::from_le_bytes(b), Relaxed);
    }
    let mut calls: alloc::vec::Vec<viper_rt::hooks::CallSite> = CALL_SITES
        .iter()
        .map(|&call_rva| viper_rt::hooks::CallSite {
            call_rva,
            original_rva: SETTER_RVA,
            replacement: setter_hook as *const core::ffi::c_void,
        })
        .collect();
    calls.extend(MAT_CALL_SITES.iter().map(|&call_rva| viper_rt::hooks::CallSite {
        call_rva,
        original_rva: MAT_SETUP_RVA,
        replacement: mat_hook as *const core::ffi::c_void,
    }));
    calls.extend(GET_COMP_CALL_SITES.iter().map(|&call_rva| viper_rt::hooks::CallSite {
        call_rva,
        original_rva: GET_COMP_RVA,
        replacement: get_comp_hook as *const core::ffi::c_void,
    }));
    let st = unsafe { viper_rt::hooks::redirect_with_tail_jumps(base, viper_rt::hooks::game_size(), &calls, &[]) }?;
    if st == viper_rt::hooks::HookStatus::AlreadyPatched {
        return Err(alloc::string::String::from("texture setter calls already redirected"));
    }
    INSTALLED.store(1, Relaxed);
    Ok(())
}

/// Puts the original call bytes back.
pub fn uninstall() {
    if INSTALLED.swap(0, Relaxed) == 0 {
        return;
    }
    LENDER_DH.store(0, Ordering::Release);
    MAT_TARGET_COUNT.store(0, Ordering::Release);
    SG_MAP_COUNT.store(0, Ordering::Release);
    for m in &MAP {
        m[0].store(0, Relaxed);
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        let Some(api) = viper_rt::win32::api() else { return };
        let base = viper_rt::hooks::game_base();
        GAME_BASE.store(base, Relaxed);
        let restore_site = |rva: u32, saved: usize| {
            let a = base + rva as usize;
            let b = saved.to_le_bytes();
            unsafe {
                let mut old = 0u32;
                if (api.virtual_protect)(a as *const _, 5, 0x40, &mut old) != 0 {
                    core::ptr::copy_nonoverlapping(b.as_ptr(), a as *mut u8, 5);
                    let mut unused = 0u32;
                    (api.virtual_protect)(a as *const _, 5, old, &mut unused);
                    (api.flush_instruction_cache)((api.get_current_process)(), a as *const _, 5);
                }
            }
        };
        for (i, &rva) in CALL_SITES.iter().enumerate() {
            restore_site(rva, SAVED[i].load(Relaxed));
        }
        for (i, &rva) in MAT_CALL_SITES.iter().enumerate() {
            restore_site(rva, MAT_SAVED[i].load(Relaxed));
        }
        for (i, &rva) in GET_COMP_CALL_SITES.iter().enumerate() {
            restore_site(rva, GET_COMP_SAVED[i].load(Relaxed));
        }
    }
}

/// Sets the full-RGB lender `(CPedDrawHandler*, comp_idx)` for `sub_144E2F530`.
/// Pass `dh == 0` to disable material substitution.
pub fn set_mat_lender(dh: usize, comp: usize) {
    if dh == 0 {
        LENDER_DH.store(0, Ordering::Release);
    } else {
        LENDER_COMP.store(comp, Relaxed);
        LENDER_DH.store(dh, Ordering::Release);
    }
}

/// Replaces the list of `(rmcDrawable*, borrowed_sg*)` pairs whose shader group is
/// substituted at draw time in `sub_1402A8970`.
pub fn set_sg_map(entries: &[(usize, usize)]) {
    let n = entries.len().min(SLOTS);
    for (i, &(drw, sg)) in entries.iter().take(n).enumerate() {
        SG_MAP[i][0].store(drw, Relaxed);
        SG_MAP[i][1].store(sg, Relaxed);
    }
    SG_MAP_COUNT.store(n, Ordering::Release);
}

/// Replaces the list of `(CPedDrawHandler*, comp_idx)` pairs that borrow the lender's
/// material & palette state in `sub_144E2F530`.
pub fn set_mat_targets(targets: &[(usize, usize)]) {
    let n = targets.len().min(SLOTS);
    for (i, &(dh, comp)) in targets.iter().take(n).enumerate() {
        MAT_TARGETS[i][0].store(dh, Relaxed);
        MAT_TARGETS[i][1].store(comp, Relaxed);
    }
    MAT_TARGET_COUNT.store(n, Ordering::Release);
}

/// Replaces the whole map (called each scan with the current swapped components).
pub fn set_map(entries: &[(usize, usize, usize, usize, usize)]) {
    for (i, m) in MAP.iter().enumerate() {
        match entries.get(i) {
            Some(&(t, c, d, b, s)) => {
                m[0].store(0, Relaxed);
                m[1].store(c, Relaxed);
                m[2].store(d, Relaxed);
                m[3].store(b, Relaxed);
                m[4].store(s, Relaxed);
                m[0].store(t, Relaxed);
            }
            None => m[0].store(0, Relaxed),
        }
    }
    if entries.len() > SLOTS {
        viper::dlog!("model-replacement: texture map full ({} > {SLOTS} entries)", entries.len());
    }
    MAP_COUNT.store(entries.len().min(SLOTS), Ordering::Release);
}
