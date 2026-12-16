//! Hot reload, the mechanics: what a host (`viper::hot`) does to a mod DLL it loads into the
//! running game, instead of `viper-patch` linking it into the executable beforehand.
//!
//! The DLL is loaded by the system loader through the game's own import ([`crate::sys::load_library`]),
//! which maps it, relocates it and registers its unwind data. A VIper mod has no imports and no
//! entry point, so that is all it needs; then [`fill_link`] gives its link block (`VIPER_LINK`)
//! the values the patcher would have written: the game's base and timestamp and the game's import
//! slots, all copied from the host's own block, the mod's slot, its settings, and as
//! `hook_resume` a function of the host that just returns. The host then calls the mod's hook entry
//! (`viper_input_hook`) on every one of its own hook calls: the entry runs the mod's dispatcher and
//! "continues" into that function, which returns to the host.
//!
//! Everything here works on plain memory and is unit-tested on fake images.

use alloc::string::String;
use core::ptr::{read_unaligned, write_bytes, write_unaligned, write_volatile};

use viper_layout::{link_offsets as lo, Link, ABI_VERSION, CONFIG_SIZE, IMPORT_COUNT, LINK_MAGIC};

/// How often the host looks at the folder.
pub const POLL_MS: u64 = 500;
/// The largest DLL the host loads.
pub const MAX_DLL: usize = 64 << 20;
/// Name prefix of the copies the host loads (the original stays free to be rebuilt over). VIctory,
/// which runs the game, hands a DLL the title doesn't ship to the system loader only when its file
/// name is on an allow-list, which has prefix entries such as `vcruntime140`; any other name is
/// refused. The name is never one of a real system DLL.
pub const COPY_PREFIX: &str = "vcruntime140_viper_hot_";

/// What the host sees of a mod in the folder: the DLL's size and last-write time, and a stamp of
/// the settings it starts with (`viper.toml`, its own `<name>.toml`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub modified: u64,
    pub settings: u64,
}

/// Decides when to (re)load a mod: when its [`Stamp`] differs from the one last handled and has
/// stayed the same over two polls, so a DLL still being written is not picked up half done.
#[derive(Clone, Copy, Debug, Default)]
pub struct Watcher {
    last: Option<Stamp>,
    handled: Option<Stamp>,
}

impl Watcher {
    pub const fn new() -> Self {
        Self { last: None, handled: None }
    }

    /// One poll; `stamp` is `None` while the DLL is missing. Returns whether to load it now.
    pub fn poll(&mut self, stamp: Option<Stamp>) -> bool {
        let Some(s) = stamp.filter(|s| s.size > 0) else {
            self.last = None;
            return false;
        };
        let stable = self.last == Some(s);
        self.last = Some(s);
        stable && self.handled != Some(s)
    }

    /// The DLL with `stamp` was handled (loaded, found unchanged, or refused): don't try it again
    /// until it changes.
    pub fn done(&mut self, stamp: Stamp) {
        self.handled = Some(stamp);
    }
}

/// 64-bit FNV-1a: tells a rebuilt DLL from one that was only touched, and stamps settings files.
pub fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Whether a file in the folder is a mod to load: a `.dll` that is not hidden (`.name`) and not one
/// of the host's own copies.
pub fn is_mod_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.len() > 4 && lower.ends_with(".dll") && !lower.starts_with('.') && !lower.starts_with(COPY_PREFIX)
}

/// The file name of generation `generation` of the mod `stem`, copied at `ms`: unique per load (a
/// loaded DLL can't be overwritten or loaded twice under one name), plain ASCII, on the allow-list.
pub fn copy_name(stem: &str, generation: u32, ms: u64) -> String {
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    alloc::format!("{COPY_PREFIX}{clean}_{generation}_{ms}.dll")
}

/// The `(index, count)` a hot-loaded mod reports: after every mod linked into the executable (the
/// host's own `count`), one index per mod file the host has seen. The count is at least 2, so the
/// mod logs to `mods\<name>.log` and doesn't treat other mods' `[keys]` entries as mistakes; the
/// index gives its menu a scene apart from the linked mods'.
pub fn slot_for(linked_count: u16, ordinal: u16) -> (u16, u16) {
    let index = linked_count.saturating_add(ordinal);
    (index, index.saturating_add(1).max(2))
}

/// Whether `bytes` is a 64-bit Windows DLL (the shape a mod image has).
pub fn is_dll(bytes: &[u8]) -> bool {
    let u16_at = |o: usize| bytes.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| bytes.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if u16_at(0) != Some(0x5A4D) {
        return false;
    }
    let Some(nt) = u32_at(0x3C).map(|v| v as usize) else { return false };
    const IMAGE_FILE_DLL: u16 = 0x2000;
    u32_at(nt) == Some(0x4550) && u16_at(nt + 4) == Some(0x8664) && u16_at(nt + 22).is_some_and(|c| c & IMAGE_FILE_DLL != 0)
}

/// The address of the export `name` of the image mapped at `base` (forwarded exports count as
/// missing).
///
/// # Safety
/// `base` must be a mapped PE image (its headers and export directory readable).
pub unsafe fn find_export(base: usize, name: &str) -> Option<usize> {
    let p = base as *const u8;
    let rd16 = |o: usize| read_unaligned(p.add(o) as *const u16);
    let rd32 = |o: usize| read_unaligned(p.add(o) as *const u32) as usize;
    if rd16(0) != 0x5A4D {
        return None;
    }
    let nt = rd32(0x3C);
    if rd32(nt) != 0x4550 || rd16(nt + 24) != 0x20B {
        return None;
    }
    // PE32+ optional header: data directory 0 (exports) at +112.
    let (dir, dir_size) = (rd32(nt + 24 + 112), rd32(nt + 24 + 116));
    if dir == 0 || dir_size == 0 {
        return None;
    }
    let count = rd32(dir + 24);
    let (funcs, names, ordinals) = (rd32(dir + 28), rd32(dir + 32), rd32(dir + 36));
    for i in 0..count {
        let n = rd32(names + 4 * i);
        let s = p.add(n);
        let len = (0..256).position(|k| *s.add(k) == 0)?;
        if core::slice::from_raw_parts(s, len) != name.as_bytes() {
            continue;
        }
        let ord = rd16(ordinals + 2 * i) as usize;
        let f = rd32(funcs + 4 * ord);
        if f == 0 || (dir..dir + dir_size).contains(&f) {
            return None;
        }
        return Some(base + f);
    }
    None
}

/// What [`fill_link`] writes into a hot-loaded mod's link block.
#[derive(Clone, Copy)]
pub struct LinkValues<'a> {
    pub game_base: u64,
    pub game_timestamp: u32,
    /// `(index, count)`, see [`slot_for`].
    pub slot: (u16, u16),
    /// The game's import slots, as the patcher resolved them for the host.
    pub imports: [u64; IMPORT_COUNT],
    /// Where the mod's hook entry continues: a function of the host that returns.
    pub hook_resume: u64,
    /// The mod's own settings text (at most [`CONFIG_SIZE`] bytes).
    pub config: &'a [u8],
}

impl<'a> LinkValues<'a> {
    /// The host's values from its own filled link block (`None` if it isn't filled).
    ///
    /// # Safety
    /// `link` must point to a readable [`Link`].
    pub unsafe fn from_host(link: *const Link, slot: (u16, u16), hook_resume: u64, config: &'a [u8]) -> Option<Self> {
        let l = core::ptr::read_volatile(link);
        (l.magic == LINK_MAGIC && l.linked != 0).then_some(Self {
            game_base: l.game_base,
            game_timestamp: l.game_timestamp,
            slot,
            imports: l.imports,
            hook_resume,
            config,
        })
    }
}

/// Fills the link block at `link` (a freshly loaded mod's `VIPER_LINK` export) with `v`, marking
/// it linked last. Nothing is written when the block isn't a VIper link block of this ABI, is
/// already filled, or the settings don't fit.
///
/// # Safety
/// `link` must point to [`lo::SIZE`] writable bytes.
pub unsafe fn fill_link(link: *mut u8, v: &LinkValues<'_>) -> Result<(), &'static str> {
    if read_unaligned(link.add(lo::MAGIC) as *const u64) != LINK_MAGIC {
        return Err("its VIPER_LINK is not a VIper link block");
    }
    if read_unaligned(link.add(lo::ABI) as *const u32) != ABI_VERSION {
        return Err("it was built against another VIper link ABI (rebuild it with this VIper)");
    }
    if read_unaligned(link.add(lo::LINKED) as *const u32) != 0 {
        return Err("its link block is already filled");
    }
    if v.config.len() > CONFIG_SIZE {
        return Err("its settings file is over 4 KiB");
    }
    write_unaligned(link.add(lo::GAME_BASE) as *mut u64, v.game_base);
    write_unaligned(link.add(lo::HOOK_RESUME) as *mut u64, v.hook_resume);
    write_unaligned(link.add(lo::PAYLOAD_RVA) as *mut u32, 0);
    write_unaligned(link.add(lo::PAYLOAD_SIZE) as *mut u32, 0);
    write_unaligned(link.add(lo::GAME_TIMESTAMP) as *mut u32, v.game_timestamp);
    write_unaligned(link.add(lo::MODS) as *mut u32, v.slot.0 as u32 | (v.slot.1 as u32) << 16);
    for (i, &s) in v.imports.iter().enumerate() {
        write_unaligned(link.add(lo::IMPORTS + 8 * i) as *mut u64, s);
    }
    let cfg = link.add(lo::CONFIG);
    write_bytes(cfg, 0, CONFIG_SIZE);
    core::ptr::copy_nonoverlapping(v.config.as_ptr(), cfg, v.config.len());
    write_volatile(link.add(lo::LINKED) as *mut u32, 1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    #[test]
    fn watcher_waits_for_a_stable_file_and_loads_once() {
        let mut w = Watcher::new();
        let a = Stamp {
            size: 100,
            modified: 1,
            settings: 0,
        };
        assert!(!w.poll(None));
        assert!(!w.poll(Some(a)), "first sight: may still be being written");
        assert!(w.poll(Some(a)), "stable: load");
        w.done(a);
        assert!(!w.poll(Some(a)), "handled already");
        let b = Stamp {
            size: 120,
            modified: 2,
            settings: 0,
        };
        assert!(!w.poll(Some(b)));
        let b2 = Stamp {
            size: 130,
            modified: 3,
            settings: 0,
        };
        assert!(!w.poll(Some(b2)), "still growing");
        assert!(w.poll(Some(b2)));
        w.done(b2);
        let c = Stamp { settings: 9, ..b2 };
        assert!(!w.poll(Some(c)));
        assert!(w.poll(Some(c)), "settings changed: reload");
        w.done(c);
        assert!(!w.poll(Some(Stamp { size: 0, ..c })), "an empty file is never loaded");
        assert!(!w.poll(None), "deleted");
        assert!(!w.poll(Some(c)), "back as it was: already handled");
    }

    #[test]
    fn fnv_differs_on_one_byte() {
        assert_ne!(fnv1a(b"viper 1"), fnv1a(b"viper 2"));
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
    }

    #[test]
    fn mod_files_and_copy_names() {
        assert!(is_mod_file("viper_stopwatch.dll"));
        assert!(is_mod_file("My Mod.DLL"));
        assert!(!is_mod_file("viper_stopwatch.toml"));
        assert!(!is_mod_file(".dll"));
        assert!(!is_mod_file(".hidden.dll"));
        let c = copy_name("My Mod (2)", 3, 12345);
        assert_eq!(c, "vcruntime140_viper_hot_My_Mod__2__3_12345.dll");
        assert!(!is_mod_file(&c), "the host's own copies are never loaded as mods");
        assert!(!is_mod_file(&c.to_uppercase()));
        assert!(c.is_ascii());
    }

    #[test]
    fn hot_slots_follow_the_linked_mods() {
        assert_eq!(slot_for(1, 0), (1, 2), "a lone host: the first hot mod is mod 2 of 2");
        assert_eq!(slot_for(3, 0), (3, 4));
        assert_eq!(slot_for(3, 2), (5, 6));
        assert_eq!(slot_for(0, 0), (0, 2), "always several: logs go to mods\\<name>.log");
    }

    /// A fake mapped image: headers, an export directory at 0x200 naming `VIPER_LINK` (0x1000) and
    /// `viper_input_hook` (0x2000), and the link block at 0x1000.
    fn image() -> Vec<u8> {
        let mut img = vec![0u8; 0x1000 + lo::SIZE];
        let put32 = |img: &mut Vec<u8>, o: usize, v: u32| img[o..o + 4].copy_from_slice(&v.to_le_bytes());
        img[0..2].copy_from_slice(b"MZ");
        put32(&mut img, 0x3C, 0x80);
        img[0x80..0x84].copy_from_slice(b"PE\0\0");
        img[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        img[0x96..0x98].copy_from_slice(&0x2022u16.to_le_bytes()); // DLL | executable | large address
        img[0x98..0x9A].copy_from_slice(&0x20Bu16.to_le_bytes());
        put32(&mut img, 0x98 + 112, 0x200);
        put32(&mut img, 0x98 + 116, 0x100);
        // Export directory: 3 names, functions at 0x240, names at 0x250, ordinals at 0x260.
        put32(&mut img, 0x200 + 24, 3);
        put32(&mut img, 0x200 + 28, 0x240);
        put32(&mut img, 0x200 + 32, 0x250);
        put32(&mut img, 0x200 + 36, 0x260);
        put32(&mut img, 0x240, 0x1000);
        put32(&mut img, 0x244, 0x2000);
        put32(&mut img, 0x248, 0x2F0); // forwarded (inside the directory)
        put32(&mut img, 0x250, 0x270);
        put32(&mut img, 0x254, 0x280);
        put32(&mut img, 0x258, 0x2A0);
        img[0x260..0x266].copy_from_slice(&[0, 0, 1, 0, 2, 0]);
        img[0x270..0x27A].copy_from_slice(b"VIPER_LINK");
        img[0x280..0x290].copy_from_slice(b"viper_input_hook");
        img[0x2A0..0x2A7].copy_from_slice(b"forward");
        let link = Link::unlinked();
        // SAFETY: the vector holds the whole block at 0x1000.
        unsafe { write_unaligned(img.as_mut_ptr().add(0x1000) as *mut Link, link) };
        img
    }

    #[test]
    fn finds_exports() {
        let img = image();
        let b = img.as_ptr() as usize;
        // SAFETY: a complete fake image.
        unsafe {
            assert_eq!(find_export(b, "VIPER_LINK"), Some(b + 0x1000));
            assert_eq!(find_export(b, "viper_input_hook"), Some(b + 0x2000));
            assert_eq!(find_export(b, "forward"), None, "forwarded");
            assert_eq!(find_export(b, "VIPER"), None, "names match whole");
            assert_eq!(find_export(b, "viper_unload"), None);
        }
        assert!(is_dll(&img));
        let mut exe = img.clone();
        exe[0x96] = 0x22;
        exe[0x97] = 0x00;
        assert!(!is_dll(&exe), "not a DLL");
        assert!(!is_dll(b"MZ"));
    }

    fn values(config: &[u8]) -> LinkValues<'_> {
        let mut imports = [0u64; IMPORT_COUNT];
        for (i, v) in imports.iter_mut().enumerate() {
            *v = 0x7000 + i as u64;
        }
        LinkValues {
            game_base: 0x1_4000_0000,
            game_timestamp: 0x1234_5678,
            slot: (3, 4),
            imports,
            hook_resume: 0xABCD,
            config,
        }
    }

    fn u32_at(img: &[u8], o: usize) -> u32 {
        u32::from_le_bytes(img[o..o + 4].try_into().unwrap())
    }
    fn u64_at(img: &[u8], o: usize) -> u64 {
        u64::from_le_bytes(img[o..o + 8].try_into().unwrap())
    }

    #[test]
    fn fills_a_link_block_like_the_patcher() {
        let mut img = image();
        let link = unsafe { img.as_mut_ptr().add(0x1000) };
        // SAFETY: the block is in the vector.
        unsafe { fill_link(link, &values(b"[keys]\nhello = \"F9\"\n")) }.unwrap();
        let l = 0x1000;
        assert_eq!(u32_at(&img, l + lo::LINKED), 1);
        assert_eq!(u64_at(&img, l + lo::GAME_BASE), 0x1_4000_0000);
        assert_eq!(u64_at(&img, l + lo::HOOK_RESUME), 0xABCD);
        assert_eq!(u32_at(&img, l + lo::GAME_TIMESTAMP), 0x1234_5678);
        assert_eq!(Link::slot(u32_at(&img, l + lo::MODS)), (3, 4));
        assert_eq!(u64_at(&img, l + lo::IMPORTS + 8), 0x7001);
        assert_eq!(&img[l + lo::CONFIG..l + lo::CONFIG + 7], b"[keys]\n");
        assert_eq!(img[l + lo::CONFIG + 21], 0, "NUL-padded");
        // Twice: refused, the first values stay.
        let again = LinkValues {
            game_base: 1,
            ..values(b"")
        };
        assert!(unsafe { fill_link(link, &again) }.unwrap_err().contains("already"));
        assert_eq!(u64_at(&img, l + lo::GAME_BASE), 0x1_4000_0000);
    }

    #[test]
    fn refuses_other_blocks_and_writes_nothing() {
        let mut img = image();
        let l = 0x1000;
        img[l + lo::ABI] = 1;
        let link = unsafe { img.as_mut_ptr().add(l) };
        assert!(unsafe { fill_link(link, &values(b"")) }.unwrap_err().contains("ABI"));
        assert_eq!(u64_at(&img, l + lo::GAME_BASE), 0);
        img[l + lo::ABI] = ABI_VERSION as u8;
        let big = vec![b'#'; CONFIG_SIZE + 1];
        assert!(unsafe { fill_link(link, &values(&big)) }.unwrap_err().contains("4 KiB"));
        assert_eq!(u32_at(&img, l + lo::LINKED), 0);
        img[l] = b'X';
        assert!(unsafe { fill_link(link, &values(b"")) }.unwrap_err().contains("not a VIper"));
    }

    #[test]
    fn host_values_come_from_a_filled_block() {
        let mut l = Link::unlinked();
        assert!(unsafe { LinkValues::from_host(&l, (1, 2), 5, b"") }.is_none(), "unfilled");
        l.linked = 1;
        l.game_base = 0x1_4000_0000;
        l.imports[2] = 0x99;
        let v = unsafe { LinkValues::from_host(&l, (1, 2), 5, b"x") }.unwrap();
        assert_eq!(
            (v.game_base, v.imports[2], v.slot, v.hook_resume, v.config),
            (0x1_4000_0000, 0x99, (1, 2), 5, &b"x"[..])
        );
    }
}
