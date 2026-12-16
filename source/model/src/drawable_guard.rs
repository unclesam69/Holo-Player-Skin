//! Keeps re-pointed drawables safe to destroy. A MID outfit part draws with a borrowed shader
//! group (its own has no colour texture), set in the drawable's own group pointer (+0x10). The
//! game frees that group together with the drawable, so before a guarded drawable's destructor
//! runs, its original group is put back. The destructor is wrapped by replacing slot 0 of the
//! drawable's vtable (MSVC scalar deleting destructor), once per vtable.

use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const SLOTS: usize = 512;
/// (drawable, original group) pairs; 0 = free.
static GUARD: [[AtomicUsize; 2]; SLOTS] = [const { [const { AtomicUsize::new(0) }; 2] }; SLOTS];
/// Patched vtables: (vtable, original slot 0).
static VTABLES: [[AtomicUsize; 2]; 8] = [const { [const { AtomicUsize::new(0) }; 2] }; 8];

type Dtor = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;

unsafe extern "C" fn dtor_hook(this: usize, flags: usize, a3: usize, a4: usize) -> usize {
    for g in &GUARD {
        if g[0].load(Relaxed) == this {
            let orig = g[1].load(Relaxed);
            unsafe { core::ptr::write_unaligned((this + 0x10) as *mut usize, orig) };
            g[1].store(0, Relaxed);
            g[0].store(0, Relaxed);
            break;
        }
    }
    let vt = unsafe { core::ptr::read_unaligned(this as *const usize) };
    for v in &VTABLES {
        if v[0].load(Relaxed) == vt {
            let f: Dtor = unsafe { core::mem::transmute(v[1].load(Relaxed)) };
            return unsafe { f(this, flags, a3, a4) };
        }
    }
    // Not one of ours (should not happen): nothing safe to call.
    this
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn protect_write(addr: usize, val: usize) -> bool {
    let Some(api) = viper_rt::win32::api() else { return false };
    unsafe {
        let mut old = 0u32;
        if (api.virtual_protect)(addr as *const _, 8, 0x04, &mut old) == 0 {
            return false;
        }
        core::ptr::write_unaligned(addr as *mut usize, val);
        let mut unused = 0u32;
        (api.virtual_protect)(addr as *const _, 8, old, &mut unused);
    }
    true
}

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
fn protect_write(_addr: usize, _val: usize) -> bool {
    false
}

/// Wraps the destructor of `drw`'s vtable (once) and records `orig_sg` to restore on destruction.
pub fn guard(drw: usize, orig_sg: usize) -> bool {
    if !viper::native_vehicle::is_readable(drw, 0x18) {
        return false;
    }
    let vt = unsafe { core::ptr::read_unaligned(drw as *const usize) };
    if !viper::native_vehicle::is_readable(vt, 8) {
        return false;
    }
    if !VTABLES.iter().any(|v| v[0].load(Relaxed) == vt) {
        let Some(free) = VTABLES.iter().find(|v| v[0].load(Relaxed) == 0) else { return false };
        let orig = unsafe { core::ptr::read_unaligned(vt as *const usize) };
        free[1].store(orig, Relaxed);
        free[0].store(vt, Relaxed);
        if !protect_write(vt, dtor_hook as *const () as usize) {
            free[0].store(0, Relaxed);
            return false;
        }
        viper::dlog!("model-replacement: drawable destructor guarded (vtable {vt:#x})");
    }
    if GUARD.iter().any(|g| g[0].load(Relaxed) == drw) {
        return true;
    }
    let Some(slot) = GUARD.iter().find(|g| g[0].load(Relaxed) == 0) else { return false };
    slot[1].store(orig_sg, Relaxed);
    slot[0].store(drw, Relaxed);
    true
}

/// Whether `drw` is guarded (alive and re-pointed).
pub fn is_guarded(drw: usize) -> bool {
    GUARD.iter().any(|g| g[0].load(Relaxed) == drw)
}

/// Stops guarding `drw` (its group was put back by the caller).
pub fn release(drw: usize) {
    for g in &GUARD {
        if g[0].load(Relaxed) == drw {
            g[0].store(0, Relaxed);
            g[1].store(0, Relaxed);
        }
    }
}

/// Puts every vtable slot back (on unload; guarded drawables must be restored first).
pub fn uninstall() {
    for g in &GUARD {
        g[0].store(0, Relaxed);
    }
    for v in &VTABLES {
        let vt = v[0].load(Relaxed);
        if vt != 0 {
            let orig = v[1].load(Relaxed);
            if unsafe { core::ptr::read_unaligned(vt as *const usize) } == dtor_hook as *const () as usize {
                protect_write(vt, orig);
            }
            v[0].store(0, Relaxed);
        }
    }
}
