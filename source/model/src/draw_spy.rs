//! Debug: a detour on the fragment draw (`0x4E5_1210`, args: sub-draw, draw handler, fragType,
//! mask, ...) that records which fragTypes are drawn (each tick the mod looks at them and adopts
//! a vehicle's high-detail fragment, which streams in and out with the camera).

use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const RVA: u32 = 0x04E5_1210;
const PROLOGUE: [u8; 19] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0xC8, 0x01, 0x00, 0x00,
];

static TRAMP: AtomicUsize = AtomicUsize::new(0);
/// The draw handler to watch (0: record every call's handler too).
pub static WATCH: AtomicUsize = AtomicUsize::new(0);
/// Recorded (handler, fragType, mask) triples.
pub static SEEN: [[AtomicUsize; 3]; 64] = [const { [const { AtomicUsize::new(0) }; 3] }; 64];
pub static CALLS: AtomicUsize = AtomicUsize::new(0);

type Orig = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize, usize, usize) -> usize;

unsafe extern "C" fn spy(a: usize, h: usize, ft: usize, mask: usize, e: usize, f: usize, g: usize, i: usize, j: usize, k: usize) -> usize {
    if viper::debug::enabled() {
        CALLS.fetch_add(1, Relaxed);
    }
    let w = WATCH.load(Relaxed);
    if w == 0 || w == h {
        for slot in &SEEN {
            let cur = slot[1].load(Relaxed);
            if cur == ft {
                break;
            }
            if cur == 0 {
                slot[0].store(h, Relaxed);
                slot[2].store(mask, Relaxed);
                slot[1].store(ft, Relaxed);
                break;
            }
        }
    }
    let t: Orig = unsafe { core::mem::transmute(TRAMP.load(Relaxed)) };
    unsafe { t(a, h, ft, mask, e, f, g, i, j, k) }
}

pub fn install() -> Result<(), alloc::string::String> {
    if TRAMP.load(Relaxed) != 0 {
        return Ok(());
    }
    let base = viper_rt::hooks::game_base();
    let r = unsafe {
        viper_rt::hooks::detour_prologue(base, viper_rt::hooks::game_size(), RVA, &PROLOGUE, spy as *const core::ffi::c_void, Some(&TRAMP))
    }?;
    if r.is_none() {
        return Err(alloc::string::String::from("already patched"));
    }
    Ok(())
}

/// Puts the original prologue back.
pub fn uninstall() {
    if TRAMP.load(Relaxed) == 0 {
        return;
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        let Some(api) = viper_rt::win32::api() else { return };
        let target = viper_rt::hooks::game_base() + RVA as usize;
        unsafe {
            let mut old = 0u32;
            if (api.virtual_protect)(target as *const _, PROLOGUE.len(), 0x40, &mut old) != 0 {
                core::ptr::copy_nonoverlapping(PROLOGUE.as_ptr(), target as *mut u8, PROLOGUE.len());
                let mut unused = 0u32;
                (api.virtual_protect)(target as *const _, PROLOGUE.len(), old, &mut unused);
                (api.flush_instruction_cache)((api.get_current_process)(), target as *const _, PROLOGUE.len());
            }
        }
    }
    // The trampoline page stays (a thread may still be inside it).
    TRAMP.store(0, Relaxed);
}

pub fn take() -> alloc::vec::Vec<(usize, usize, usize)> {
    let mut v = alloc::vec::Vec::new();
    for s in &SEEN {
        let ft = s[1].load(Relaxed);
        if ft != 0 {
            v.push((s[0].load(Relaxed), ft, s[2].load(Relaxed)));
        }
        s[1].store(0, Relaxed);
        s[0].store(0, Relaxed);
    }
    v
}
