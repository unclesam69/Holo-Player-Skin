//! Verified runtime branch redirects and prologue detours in the mapped game image.
//!
//! Each patch checks that the instruction at a call/jump site or function prologue
//! matches the expected stock bytes before modifying memory, routes 64-bit targets
//! through a nearby executable relay/trampoline page (within `rel32` range of the
//! image), and flushes the instruction cache.
//!
//! All installers are idempotent: if a site has already been redirected (for example
//! by `default_emulator.dll` or an earlier VIper mod), they report `AlreadyPatched`
//! / `Ok(None)` without failing.

use alloc::string::String;
use core::ffi::c_void;
use core::sync::atomic::AtomicUsize;

/// One checked direct `call rel32` (`0xE8`) site.
#[derive(Clone, Copy)]
pub struct CallSite {
    pub call_rva: u32,
    pub original_rva: u32,
    pub replacement: *const c_void,
}

/// One checked direct tail `jmp rel32` (`0xE9`) site.
#[derive(Clone, Copy)]
pub struct TailJumpSite {
    pub jump_rva: u32,
    pub original_rva: u32,
    pub replacement: *const c_void,
}

/// Outcome of an idempotent hook installation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookStatus {
    /// Hooks were installed cleanly on stock game bytes.
    Installed,
    /// The target site was already redirected; no bytes were modified.
    AlreadyPatched,
}

/// Returns the mapped game image base address, or `0` if the mod is not linked.
pub fn game_base() -> usize {
    if crate::link::is_linked() {
        crate::link::game_base()
    } else {
        0
    }
}

/// Returns the mapped game image size (`SizeOfImage`) for the supported build.
pub const fn game_size() -> usize {
    viper_layout::game::SUPPORTED.size_of_image as usize
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod imp {
    use super::*;
    use crate::win32::{
        self, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_READWRITE,
    };
    use alloc::format;
    use alloc::vec::Vec;
    use core::sync::atomic::Ordering;

    const BRANCH_LEN: usize = 5;
    const PAGE_LEN: usize = 4096;
    const RELAY_LEN: usize = 16;

    #[derive(Clone, Copy)]
    #[repr(u8)]
    enum Opcode {
        Call = 0xE8,
        TailJump = 0xE9,
    }

    struct BranchSpec {
        site_rva: u32,
        original_rva: u32,
        replacement: *const c_void,
        opcode: Opcode,
    }

    fn encode_branch(from: usize, to: usize, opcode: Opcode) -> Option<[u8; BRANCH_LEN]> {
        let next = from.checked_add(BRANCH_LEN)?;
        let disp = i32::try_from(to as i128 - next as i128).ok()?;
        let mut bytes = [opcode as u8; BRANCH_LEN];
        bytes[1..].copy_from_slice(&disp.to_le_bytes());
        Some(bytes)
    }

    fn encode_relay(to: *const c_void) -> [u8; RELAY_LEN] {
        let mut bytes = [0xCC; RELAY_LEN];
        // jmp qword ptr [rip + 0]: preserves all registers and stack layout.
        bytes[..6].copy_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
        bytes[6..14].copy_from_slice(&(to as u64).to_le_bytes());
        bytes
    }

    fn alloc_near(image_base: usize, image_size: usize) -> Result<*mut u8, String> {
        let api = win32::api().ok_or_else(|| String::from("host Win32 APIs unavailable"))?;
        const STEP: usize = 64 * 1024;
        const MAX_DIST: usize = 0x7000_0000;
        let start_hi = (image_base.saturating_add(image_size) + STEP - 1) & !(STEP - 1);
        for step in 0..(MAX_DIST / STEP) {
            let addr = start_hi.saturating_add(step * STEP);
            // SAFETY: probing unmapped VA space with a hint address.
            let p = unsafe {
                (api.virtual_alloc)(
                    addr as *const c_void,
                    PAGE_LEN,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_READWRITE,
                )
            };
            if !p.is_null() {
                return Ok(p.cast());
            }
            if let Some(lo) = image_base.checked_sub((step + 1) * STEP) {
                if lo >= 0x10000 {
                    // SAFETY: probing unmapped VA space below image base.
                    let p = unsafe {
                        (api.virtual_alloc)(
                            lo as *const c_void,
                            PAGE_LEN,
                            MEM_RESERVE | MEM_COMMIT,
                            PAGE_READWRITE,
                        )
                    };
                    if !p.is_null() {
                        return Ok(p.cast());
                    }
                }
            }
        }
        Err(String::from(
            "could not allocate executable relay page within 2 GiB of game image",
        ))
    }

    /// Returns `true` if the branch site at `site_rva` is already redirected (`E8`/`E9` not
    /// targeting `original_rva`).
    ///
    /// # Safety
    /// `image_base..image_base + image_size` must be a readable mapped game image.
    pub unsafe fn is_branch_patched(
        image_base: usize,
        image_size: usize,
        site_rva: u32,
        original_rva: u32,
        is_tail_jump: bool,
    ) -> bool {
        let Some(site_end) = (site_rva as usize).checked_add(BRANCH_LEN) else {
            return false;
        };
        if site_end > image_size || (original_rva as usize) >= image_size {
            return false;
        }
        let from = image_base + site_rva as usize;
        let opcode = if is_tail_jump {
            Opcode::TailJump
        } else {
            Opcode::Call
        };
        let Some(expected) = encode_branch(from, image_base + original_rva as usize, opcode) else {
            return false;
        };
        let actual = core::slice::from_raw_parts(from as *const u8, BRANCH_LEN);
        actual != expected && (actual[0] == 0xE8 || actual[0] == 0xE9)
    }

    /// Returns `true` if the function entry at `func_rva` is already detoured (`E9`, `E8`, or
    /// `FF 25` indirect jump instead of `expected_prologue`).
    ///
    /// # Safety
    /// `image_base..image_base + image_size` must be a readable mapped game image.
    pub unsafe fn is_prologue_patched(
        image_base: usize,
        image_size: usize,
        func_rva: u32,
        expected_prologue: &[u8],
    ) -> bool {
        let Some(end) = (func_rva as usize).checked_add(expected_prologue.len()) else {
            return false;
        };
        if end > image_size || expected_prologue.len() < 2 {
            return false;
        }
        let target = image_base + func_rva as usize;
        let actual = core::slice::from_raw_parts(target as *const u8, expected_prologue.len());
        actual != expected_prologue
            && (actual[0] == 0xE9
                || actual[0] == 0xE8
                || (actual[0] == 0xFF && actual[1] == 0x25))
    }

    /// Verifies every call/jump site against its expected opcode and target RVA,
    /// then redirects them through a newly allocated executable relay page.
    ///
    /// If the first site is already redirected (`E8` or `E9` not targeting its stock RVA),
    /// returns `Ok(HookStatus::AlreadyPatched)` without modifying memory.
    ///
    /// # Safety
    /// `image_base..image_base + image_size` must be the mapped game image, and every
    /// `replacement` function pointer must remain valid for the lifetime of the process
    /// and match the calling convention of its target.
    pub unsafe fn redirect_with_tail_jumps(
        image_base: usize,
        image_size: usize,
        calls: &[CallSite],
        jumps: &[TailJumpSite],
    ) -> Result<HookStatus, String> {
        let api = win32::api().ok_or_else(|| String::from("host Win32 APIs unavailable"))?;
        let specs: Vec<BranchSpec> = calls
            .iter()
            .map(|c| BranchSpec {
                site_rva: c.call_rva,
                original_rva: c.original_rva,
                replacement: c.replacement,
                opcode: Opcode::Call,
            })
            .chain(jumps.iter().map(|j| BranchSpec {
                site_rva: j.jump_rva,
                original_rva: j.original_rva,
                replacement: j.replacement,
                opcode: Opcode::TailJump,
            }))
            .collect();

        if specs.is_empty() {
            return Ok(HookStatus::Installed);
        }
        if specs.len() * RELAY_LEN > PAGE_LEN {
            return Err(format!("too many branch redirects ({})", specs.len()));
        }

        // Idempotency check on the first site: if already redirected (e.g. by
        // default_emulator.dll or an earlier mod), skip silently.
        let first = &specs[0];
        if is_branch_patched(
            image_base,
            image_size,
            first.site_rva,
            first.original_rva,
            matches!(first.opcode, Opcode::TailJump),
        ) {
            return Ok(HookStatus::AlreadyPatched);
        }

        // 1. Verify every site before touching any memory.
        for spec in &specs {
            let site_end = (spec.site_rva as usize)
                .checked_add(BRANCH_LEN)
                .ok_or_else(|| String::from("site RVA overflow"))?;
            if site_end > image_size {
                return Err(format!("site RVA {:#x} outside image", spec.site_rva));
            }
            if (spec.original_rva as usize) >= image_size {
                return Err(format!(
                    "original target RVA {:#x} outside image",
                    spec.original_rva
                ));
            }
            let from = image_base + spec.site_rva as usize;
            let expected = encode_branch(from, image_base + spec.original_rva as usize, spec.opcode)
                .ok_or_else(|| String::from("original target out of rel32 range"))?;
            let actual = core::slice::from_raw_parts(from as *const u8, BRANCH_LEN);
            if actual != expected {
                return Err(format!(
                    "site {:#x} mismatch: expected {:02x?}, found {:02x?}",
                    spec.site_rva, expected, actual
                ));
            }
        }

        // 2. Allocate nearby relay page and verify all new displacements fit.
        let relay_page = alloc_near(image_base, image_size)?;
        let mut patches = Vec::with_capacity(specs.len());
        for (i, spec) in specs.iter().enumerate() {
            let relay_addr = relay_page as usize + i * RELAY_LEN;
            let from = image_base + spec.site_rva as usize;
            let Some(encoded) = encode_branch(from, relay_addr, spec.opcode) else {
                (api.virtual_free)(relay_page.cast(), 0, MEM_RELEASE);
                return Err(format!(
                    "relay {relay_addr:#x} out of rel32 range from {from:#x}"
                ));
            };
            let stub = encode_relay(spec.replacement);
            core::ptr::copy_nonoverlapping(stub.as_ptr(), relay_addr as *mut u8, RELAY_LEN);
            patches.push((from, encoded));
        }

        let mut old_relay = 0u32;
        if (api.virtual_protect)(
            relay_page.cast(),
            PAGE_LEN,
            PAGE_EXECUTE_READ,
            &mut old_relay,
        ) == 0
        {
            (api.virtual_free)(relay_page.cast(), 0, MEM_RELEASE);
            return Err(String::from("VirtualProtect(RX) on relay page failed"));
        }
        (api.flush_instruction_cache)((api.get_current_process)(), relay_page.cast(), PAGE_LEN);

        // 3. Patch each verified call/jump site.
        for (from, encoded) in patches {
            let mut old = 0u32;
            if (api.virtual_protect)(
                from as *const c_void,
                BRANCH_LEN,
                PAGE_EXECUTE_READWRITE,
                &mut old,
            ) == 0
            {
                return Err(format!("VirtualProtect(RWX) at {from:#x} failed"));
            }
            core::ptr::copy_nonoverlapping(encoded.as_ptr(), from as *mut u8, BRANCH_LEN);
            let mut unused = 0u32;
            (api.virtual_protect)(from as *const c_void, BRANCH_LEN, old, &mut unused);
            (api.flush_instruction_cache)(
                (api.get_current_process)(),
                from as *const c_void,
                BRANCH_LEN,
            );
        }

        Ok(HookStatus::Installed)
    }

    /// Verifies `expected_prologue` (must be >= 14 bytes and position-independent) at `func_rva`,
    /// builds an executable trampoline calling the original function, publishes the trampoline
    /// pointer to `trampoline_out` (if provided) before patching, and overwrites the entry with
    /// a 14-byte `jmp qword ptr [rip + 0]` to `replacement`.
    ///
    /// Returns `Ok(None)` if the prologue is already redirected (`E9`, `E8`, or `FF 25`),
    /// `Ok(Some(tramp))` if newly installed.
    ///
    /// # Safety
    /// `image_base..image_base + image_size` must be the mapped game image, `expected_prologue`
    /// must contain whole instructions with no RIP-relative addressing, and `replacement` must
    /// remain valid for the lifetime of the process.
    pub unsafe fn detour_prologue(
        image_base: usize,
        image_size: usize,
        func_rva: u32,
        expected_prologue: &[u8],
        replacement: *const c_void,
        trampoline_out: Option<&AtomicUsize>,
    ) -> Result<Option<*const c_void>, String> {
        const JMP_LEN: usize = 14;
        let api = win32::api().ok_or_else(|| String::from("host Win32 APIs unavailable"))?;
        if expected_prologue.len() < JMP_LEN {
            return Err(format!(
                "prologue too short ({} < {JMP_LEN})",
                expected_prologue.len()
            ));
        }
        let end = (func_rva as usize)
            .checked_add(expected_prologue.len())
            .ok_or_else(|| String::from("func RVA overflow"))?;
        if end > image_size {
            return Err(format!("func RVA {func_rva:#x} outside image"));
        }

        if is_prologue_patched(image_base, image_size, func_rva, expected_prologue) {
            return Ok(None);
        }

        let target = image_base + func_rva as usize;
        let actual = core::slice::from_raw_parts(target as *const u8, expected_prologue.len());
        if actual != expected_prologue {
            return Err(format!(
                "prologue at {func_rva:#x} mismatch: expected {:02x?}, found {:02x?}",
                expected_prologue, actual
            ));
        }

        // Allocate an executable page for the trampoline: [original prologue bytes] + [jmp back].
        let tramp = alloc_near(image_base, image_size)?;
        let resume = (target + expected_prologue.len()) as *const c_void;
        let back_jmp = encode_relay(resume);
        core::ptr::copy_nonoverlapping(expected_prologue.as_ptr(), tramp, expected_prologue.len());
        core::ptr::copy_nonoverlapping(
            back_jmp.as_ptr(),
            tramp.add(expected_prologue.len()),
            JMP_LEN,
        );

        let mut old_t = 0u32;
        if (api.virtual_protect)(tramp.cast(), PAGE_LEN, PAGE_EXECUTE_READ, &mut old_t) == 0 {
            (api.virtual_free)(tramp.cast(), 0, MEM_RELEASE);
            return Err(String::from("VirtualProtect(RX) on trampoline failed"));
        }
        (api.flush_instruction_cache)((api.get_current_process)(), tramp.cast(), PAGE_LEN);

        // Publish trampoline pointer BEFORE patching entry so live calls never see 0.
        if let Some(slot) = trampoline_out {
            slot.store(tramp as usize, Ordering::Release);
        }

        // Overwrite function entry with 14-byte absolute indirect jump to replacement.
        let entry_jmp = encode_relay(replacement);
        let mut old = 0u32;
        if (api.virtual_protect)(
            target as *const c_void,
            JMP_LEN,
            PAGE_EXECUTE_READWRITE,
            &mut old,
        ) == 0
        {
            return Err(format!("VirtualProtect(RWX) at {target:#x} failed"));
        }
        core::ptr::copy_nonoverlapping(entry_jmp.as_ptr(), target as *mut u8, JMP_LEN);
        let mut unused = 0u32;
        (api.virtual_protect)(target as *const c_void, JMP_LEN, old, &mut unused);
        (api.flush_instruction_cache)(
            (api.get_current_process)(),
            target as *const c_void,
            JMP_LEN,
        );

        Ok(Some(tramp.cast()))
    }

    /// Applies or reverts a verified, reversible inline byte patch at `rva` in the mapped game
    /// image.
    ///
    /// - When `enable` is `true`, verifies the live bytes match `original` before writing
    ///   `patched` (or returns `Ok(HookStatus::AlreadyPatched)` if they already match `patched`).
    /// - When `enable` is `false`, verifies the live bytes match `patched` before restoring
    ///   `original` (or returns `Ok(HookStatus::AlreadyPatched)` if they already match `original`).
    ///
    /// For naturally aligned 2-, 4-, or 8-byte patches, the write is issued as a single atomic
    /// store so concurrent game threads never observe a torn instruction.
    ///
    /// # Safety
    /// `image_base..image_base + image_size` must be the mapped game image, and `patched` must be
    /// valid machine code that preserves the calling convention and stack invariants of `rva`.
    pub unsafe fn patch_bytes(
        image_base: usize,
        image_size: usize,
        rva: u32,
        original: &[u8],
        patched: &[u8],
        enable: bool,
    ) -> Result<HookStatus, String> {
        use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU64};

        let api = win32::api().ok_or_else(|| String::from("host Win32 APIs unavailable"))?;
        if original.is_empty() || original.len() != patched.len() {
            return Err(String::from("patch_bytes: mismatched or empty slice lengths"));
        }
        let len = original.len();
        let end = (rva as usize)
            .checked_add(len)
            .ok_or_else(|| String::from("patch_bytes: RVA overflow"))?;
        if end > image_size {
            return Err(format!("patch_bytes: RVA {rva:#x} outside image"));
        }

        let (from, to) = if enable {
            (original, patched)
        } else {
            (patched, original)
        };
        let target = image_base + rva as usize;
        let actual = core::slice::from_raw_parts(target as *const u8, len);
        if actual == to {
            return Ok(HookStatus::AlreadyPatched);
        }
        if actual != from {
            return Err(format!(
                "patch_bytes at {rva:#x} mismatch: expected {:02x?}, found {:02x?}",
                from, actual
            ));
        }

        let mut old = 0u32;
        if (api.virtual_protect)(
            target as *const c_void,
            len,
            PAGE_EXECUTE_READWRITE,
            &mut old,
        ) == 0
        {
            return Err(format!("VirtualProtect(RWX) at {target:#x} failed"));
        }

        match len {
            2 if target & 1 == 0 => {
                let v = u16::from_le_bytes([to[0], to[1]]);
                AtomicU16::from_ptr(target as *mut u16).store(v, Ordering::Release);
            }
            4 if target & 3 == 0 => {
                let v = u32::from_le_bytes([to[0], to[1], to[2], to[3]]);
                AtomicU32::from_ptr(target as *mut u32).store(v, Ordering::Release);
            }
            8 if target & 7 == 0 => {
                let v = u64::from_le_bytes([
                    to[0], to[1], to[2], to[3], to[4], to[5], to[6], to[7],
                ]);
                AtomicU64::from_ptr(target as *mut u64).store(v, Ordering::Release);
            }
            _ => {
                core::ptr::copy_nonoverlapping(to.as_ptr(), target as *mut u8, len);
            }
        }

        let mut unused = 0u32;
        (api.virtual_protect)(target as *const c_void, len, old, &mut unused);
        (api.flush_instruction_cache)((api.get_current_process)(), target as *const c_void, len);

        Ok(HookStatus::Installed)
    }
}

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
mod imp {
    use super::*;

    pub unsafe fn is_branch_patched(
        _image_base: usize,
        _image_size: usize,
        _site_rva: u32,
        _original_rva: u32,
        _is_tail_jump: bool,
    ) -> bool {
        false
    }

    pub unsafe fn is_prologue_patched(
        _image_base: usize,
        _image_size: usize,
        _func_rva: u32,
        _expected_prologue: &[u8],
    ) -> bool {
        false
    }

    pub unsafe fn redirect_with_tail_jumps(
        _image_base: usize,
        _image_size: usize,
        _calls: &[CallSite],
        _jumps: &[TailJumpSite],
    ) -> Result<HookStatus, String> {
        Err(String::from("runtime hooks are only supported on Windows x86_64"))
    }

    pub unsafe fn detour_prologue(
        _image_base: usize,
        _image_size: usize,
        _func_rva: u32,
        _expected_prologue: &[u8],
        _replacement: *const c_void,
        _trampoline_out: Option<&AtomicUsize>,
    ) -> Result<Option<*const c_void>, String> {
        Err(String::from("runtime hooks are only supported on Windows x86_64"))
    }

    pub unsafe fn patch_bytes(
        _image_base: usize,
        _image_size: usize,
        _rva: u32,
        _original: &[u8],
        _patched: &[u8],
        _enable: bool,
    ) -> Result<HookStatus, String> {
        Err(String::from("runtime hooks are only supported on Windows x86_64"))
    }
}

pub use imp::{
    detour_prologue, is_branch_patched, is_prologue_patched, patch_bytes, redirect_with_tail_jumps,
};
