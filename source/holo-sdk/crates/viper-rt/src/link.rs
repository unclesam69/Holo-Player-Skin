//! The link block the patcher filled in.
//!
//! The block itself is a static in the mod image (emitted by `viper::register!`); its address is
//! handed to [`install`] on the first hook call. The values were written by the patcher after
//! compilation, so every read is volatile.

use core::ptr::{addr_of, read_volatile};
use core::sync::atomic::{AtomicPtr, Ordering};

use viper_layout::{FieldOff, GameTable, Imp, Link, OptImp, Sym, CONFIG_SIZE, LINK_MAGIC};

static LINK: AtomicPtr<Link> = AtomicPtr::new(core::ptr::null_mut());
static GAME_TABLE: AtomicPtr<GameTable> = AtomicPtr::new(core::ptr::null_mut());

/// Records where the link block is.
///
/// # Safety
/// `link` must point at the mod's exported link block, valid for the life of the process.
pub unsafe fn install(link: *const Link) {
    LINK.store(link as *mut Link, Ordering::Release);
}

/// Records the patcher-filled [`GameTable`] (when the patcher populated `VIPER_GAME_TABLE`).
///
/// # Safety
/// If non-null, `table` must point at a valid [`GameTable`] in `.viper` for the life of the process.
pub unsafe fn install_game_table(table: *const GameTable) {
    if !table.is_null() && unsafe { (*table).is_valid() } {
        GAME_TABLE.store(table as *mut GameTable, Ordering::Release);
    }
}

/// The installed [`GameTable`], if the patcher supplied one.
pub fn game_table() -> Option<&'static GameTable> {
    let p = GAME_TABLE.load(Ordering::Acquire);
    if p.is_null() {
        None
    } else {
        // SAFETY: validated on install and immutable for the life of the process.
        Some(unsafe { &*p })
    }
}

/// Raw pointer to the installed [`GameTable`] (0 when none is installed), for hot-reload hosts to
/// forward to reloaded mods.
pub fn game_table_ptr() -> u64 {
    GAME_TABLE.load(Ordering::Acquire) as usize as u64
}

/// Resolved RVA of `sym` for the running build (from [`GameTable`] if installed and resolved,
/// falling back to `sym.supported_rva()` when running under a legacy patcher without a table).
pub fn sym_rva(sym: Sym) -> u32 {
    match game_table() {
        Some(t) => t.sym(sym).unwrap_or(0),
        None => sym.supported_rva(),
    }
}

/// Run-time address of `sym` if resolved on the running build, else `None`.
pub fn try_sym_addr(sym: Sym) -> Option<usize> {
    let rva = sym_rva(sym);
    (rva != 0).then(|| game_addr(rva))
}

/// Run-time address of `sym` (falls back to `sym.supported_rva()` if no [`GameTable`] is present).
pub fn sym_addr(sym: Sym) -> usize {
    let rva = match game_table() {
        Some(t) => t.sym(sym).unwrap_or_else(|| sym.supported_rva()),
        None => sym.supported_rva(),
    };
    game_addr(rva)
}

/// Resolved struct/vtable byte offset for `field` (or the supported-build default).
pub fn field_offset(field: FieldOff) -> usize {
    match game_table() {
        Some(t) => t.field_offset(field),
        None => field.supported_offset() as usize,
    }
}

/// Whether the running build resolved all subsystems in `mask`.
pub fn has_capability(mask: u32) -> bool {
    match game_table() {
        Some(t) => t.has_capability(mask),
        None => true,
    }
}

fn block() -> *const Link {
    LINK.load(Ordering::Acquire)
}

/// The installed link block (null before the first hook call). A hot-reload host copies its values
/// into the mods it loads (`crate::hot`).
pub fn raw() -> *const Link {
    block()
}

/// Whether a link block was installed and the patcher filled it.
pub fn is_linked() -> bool {
    let l = block();
    // SAFETY: `install` promised a valid block; plain reads.
    !l.is_null() && unsafe { read_volatile(addr_of!((*l).magic)) == LINK_MAGIC && read_volatile(addr_of!((*l).linked)) != 0 }
}

/// The game image's base address at run time.
pub fn game_base() -> usize {
    // SAFETY: only called once linked.
    unsafe { read_volatile(addr_of!((*block()).game_base)) as usize }
}

/// The run-time address of a game RVA.
pub fn game_addr(rva: u32) -> usize {
    game_base() + rva as usize
}

/// The TimeDateStamp of the executable that was patched.
pub fn game_timestamp() -> u32 {
    unsafe { read_volatile(addr_of!((*block()).game_timestamp)) }
}

/// `(index, count)` of this mod among the mods linked into the executable.
pub fn slot() -> (u16, u16) {
    viper_layout::Link::slot(unsafe { read_volatile(addr_of!((*block()).mods)) })
}

/// The config text embedded by the patcher.
pub fn config_text() -> &'static [u8] {
    // SAFETY: the block is never written at run time.
    let cfg: &'static [u8; CONFIG_SIZE] = unsafe { &*addr_of!((*block()).config) };
    let n = cfg.iter().position(|&b| b == 0).unwrap_or(cfg.len());
    &cfg[..n]
}

/// The function the game's import slot for `i` currently points to.
#[inline]
pub(crate) fn import(i: Imp) -> usize {
    // SAFETY: the patcher resolved this slot; the loader filled it before the game ran.
    unsafe {
        let slot = read_volatile(addr_of!((*block()).imports[i as usize])) as *const usize;
        read_volatile(slot)
    }
}

/// The function behind one of the game's imports that is not in the link block (`IMPORTS`): read
/// from its import slot as resolved in [`GameTable`] (or `viper_layout::game::optional_imports`
/// when running under an older patcher without a table). `None` when the build has no slot for it
/// or the slot is empty; features built on such an import report themselves unavailable.
pub fn optional_import(func: &str) -> Option<usize> {
    if !is_linked() {
        return None;
    }
    let rva = if let Some(table) = game_table() {
        OptImp::from_name(func).and_then(|imp| table.opt_import(imp))?
    } else {
        viper_layout::game::optional_imports(game_timestamp())
            .iter()
            .find(|s| s.name == func)?
            .rva
    };
    // SAFETY: an IAT slot of the game image (patcher-checked), filled by the loader before the
    // game ran; plain pointer-sized read.
    let f = unsafe { read_volatile(game_addr(rva) as *const usize) };
    (f != 0).then_some(f)
}
