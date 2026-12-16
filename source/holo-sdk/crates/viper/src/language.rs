//! The game's languages, and switching to one this edition doesn't offer.
//!
//! The game keeps a table of its languages (English, French, German, Italian, Spanish, Mexican
//! Spanish, Brazilian Portuguese, Polish, Russian, Korean, Simplified and Traditional Chinese,
//! Japanese), each with its text file, font set and font library. Every entry carries a mask of the
//! editions it is offered in. In the supported build Japanese is marked for another edition only,
//! so the game never selects it, although its text and its font library (Noto Sans JP) ship with
//! the game and load fine.
//!
//! [`request`] switches the game to a language the way its own settings pages do: the entry is
//! marked as offered in this edition, and a copy of the current settings block with the new
//! language goes to the settings manager's `set`. The game then reloads its text and its font
//! library itself. Nothing is written unless the language table, the settings manager and the
//! game code they are read through match the measured build. The switch is not saved with the
//! player's settings; `viper.game_language` in `viper.toml` applies it on every start.
//!
//! ```ignore
//! for l in viper::language::list().unwrap_or_default() {
//!     viper::log!("{} ({}) {}", l.display, l.iso, if l.offered { "" } else { "(not offered)" });
//! }
//! viper::language::request(viper::language::find("japanese").unwrap().id);
//! ```

use alloc::string::String;
use alloc::vec::Vec;

/// One of the game's languages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Language {
    /// The game's id: the hash of [`Self::iso`] (`joaat("ja")`).
    pub id: u32,
    /// The game's internal name (`"japanese"`, `"american"`, `"chinesetrad"`).
    pub name: String,
    /// The English name (`"Japanese"`, `"Traditional-Chinese"`).
    pub display: String,
    /// Language code (`"ja"`, `"en"`, `"zh-Hant"`).
    pub iso: String,
    /// Locale (`"ja-JP"`, `"en-US"`).
    pub locale: String,
    /// The text file name (`"japanese.txt"`).
    pub text_file: String,
    /// The font set (`"latin"`, `"cyrllic"`, `"japanese"`, `"korean"`, `"chinese"`).
    pub font_set: String,
    /// Whether the game offers it in this edition now (a [`request`] for a language the edition
    /// doesn't offer turns this on for the session).
    pub offered: bool,
}

impl Language {
    /// Whether `s` names this language: its name, English name, code or locale, any case.
    pub fn matches(&self, s: &str) -> bool {
        let s = s.trim();
        !s.is_empty()
            && [&self.name, &self.display, &self.iso, &self.locale]
                .iter()
                .any(|v| v.eq_ignore_ascii_case(s))
    }
}

/// What a [`request`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The settings manager took the new language; the game reloads its text within a frame or two.
    Queued,
    /// The game already uses it.
    Same,
    /// Another settings change is pending, or the player's settings aren't loaded yet; try later.
    Busy,
    /// No such language, or the game build, its tables or its settings manager did not match:
    /// nothing was written.
    Unavailable,
}

/// The language table's entries and the bits that matter, by offset (see `imp`).
pub(crate) fn find_in<'a>(all: &'a [Language], s: &str) -> Option<&'a Language> {
    all.iter().find(|l| l.matches(s))
}

/// The game's languages, in table order; `None` before the game has loaded them or on another build.
pub fn list() -> Option<Vec<Language>> {
    imp::list()
}

/// The language named `s` (name, English name, code or locale, any case).
pub fn find(s: &str) -> Option<Language> {
    find_in(&list()?, s).cloned()
}

/// The id of the language the game uses now; `None` before the player's settings are in (the
/// game then follows the system locale) or on another build.
pub fn current() -> Option<u32> {
    imp::current()
}

/// Switches the game to language `id` (see the module docs). Call it on the hook thread.
pub fn request(id: u32) -> Outcome {
    imp::request(id)
}

/// Applies `viper.game_language` once per session: waits until the player's settings are in, then
/// switches (retrying while the manager is busy), and leaves the game alone afterwards so the
/// player can still pick another language in the game's own menu.
#[derive(Default)]
pub(crate) struct Apply {
    want: Option<String>,
    done: bool,
    next_ms: u64,
    tries: u32,
}

impl Apply {
    pub(crate) fn new(want: Option<String>) -> Self {
        Self { want, ..Self::default() }
    }

    /// Run on the home thread, every hook call (cheap: it looks at most twice a second).
    pub(crate) fn tick(&mut self, now: u64) {
        let Some(want) = self.want.as_deref() else { return };
        if self.done || now < self.next_ms {
            return;
        }
        self.next_ms = now + 500;
        let Some(all) = list() else {
            self.give_up_after(120, "the game's language table did not show up (another game build?)");
            return;
        };
        let Some(l) = find_in(&all, want) else {
            let names: Vec<&str> = all.iter().map(|l| l.name.as_str()).collect();
            crate::log!("language: `{want}` is not one of the game's languages ({})", names.join(", "));
            self.done = true;
            return;
        };
        if current() == Some(l.id) {
            crate::log!("language: the game runs in {} ({})", l.display, l.iso);
            self.done = true;
            return;
        }
        match request(l.id) {
            Outcome::Queued => {
                crate::log!(
                    "language: switching to {} ({}){}",
                    l.display,
                    l.iso,
                    if l.offered {
                        ""
                    } else {
                        ", which this edition doesn't offer by itself"
                    }
                );
                // `current()` confirms it on a later tick.
            }
            Outcome::Same => {}
            Outcome::Busy => self.give_up_after(600, "the game's settings stayed busy"),
            Outcome::Unavailable => {
                crate::log!("language: can't switch on this game build; `viper.game_language` ignored");
                self.done = true;
            }
        }
    }

    fn give_up_after(&mut self, n: u32, why: &str) {
        self.tries += 1;
        if self.tries >= n {
            crate::log!("language: {why}; `viper.game_language` ignored");
            self.done = true;
        }
    }
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod imp {
    use super::*;
    use core::ptr::read_volatile;
    use core::sync::atomic::{AtomicU8, Ordering};
    use viper_rt::hooks;

    /// The language table: a hash map `{u32 capacity, u32, buckets}`; each bucket is 192 bytes:
    /// `u32 id` (0 = empty) and the entry at +8.
    const MAP_RVA: usize = 0x0745_3E00;
    const BUCKET: usize = 192;
    /// Entry fields (offsets from the bucket): C strings.
    const DISPLAY_AT: usize = 8 + 32;
    const NAME_AT: usize = 8 + 40;
    const TEXT_FILE_AT: usize = 8 + 48;
    const ISO_AT: usize = 8 + 56;
    const LOCALE_AT: usize = 8 + 64;
    const FONT_SET_AT: usize = 8 + 112;
    /// The editions the language is offered in: bit `n` for edition `n`.
    const OFFERED_AT: usize = 0xB8;
    /// The language the game uses (0 until the player's settings are in; then the system locale
    /// or English is used).
    const CURRENT_RVA: usize = 0x071B_8C70;

    /// `g_SettingsHost`: a pointer; the settings manager is at host + 8.
    const HOST_RVA: usize = 0x0AAD_3CE0;
    /// The settings manager's vtable (`set` +0x40, current block getter +0x48).
    const MGR_VTABLE_RVA: usize = 0x0619_4CC0;
    const SLOT_SET: usize = 0x40;
    const SLOT_BLOCK: usize = 0x48;
    /// `lea rax, [rcx+848h]; ret`: the current block is the manager + 0x848.
    const BLOCK_GETTER_RVA: usize = 0x0507_3A10;
    const BLOCK_GETTER_SIG: [u8; 8] = [0x48, 0x8D, 0x81, 0x48, 0x08, 0x00, 0x00, 0xC3];
    /// `frame_settings_mgr_set(manager, block) -> bool` (a jmp thunk).
    const SET_RVA: usize = 0x0224_27F0;
    const SET_SIG: [u8; 5] = [0xE9, 0xFB, 0x23, 0x00, 0x00];
    const BLOCK_AT: usize = 0x848;
    const BLOCK_SIZE: usize = 0x6F8;
    const PENDING_FLAG_AT: usize = 0x2488;
    const RESTART_FLAG_AT: usize = 0x248B;
    /// The language in the settings block (a language id; 0 = follow the system).
    const LANG_AT: usize = 0x424;

    /// The settings listener that applies the language: `call [rax+48h]; mov edx, [rax+424h];
    /// test edx, edx` (block getter, then the language field).
    const LISTENER_RVA: usize = 0x05B0_3783;
    const LISTENER_SIG: [u8; 11] = [0xFF, 0x50, 0x48, 0x8B, 0x90, 0x24, 0x04, 0x00, 0x00, 0x85, 0xD2];
    /// The availability check: `mov eax, dword ptr [rip+..]` of the table's capacity ...
    const AVAIL_MAP_RVA: usize = 0x0223_4CF3;
    /// ... and `movzx ecx, byte ptr [rsi+rcx+0B8h]; bt ecx, eax`: the offered mask.
    const AVAIL_MASK_RVA: usize = 0x0223_4D82;
    const AVAIL_MASK_SIG: [u8; 11] = [0x0F, 0xB6, 0x8C, 0x0E, 0xB8, 0x00, 0x00, 0x00, 0x0F, 0xA3, 0xC1];
    /// The setter: `cmp cs:CURRENT, ecx` at +0x11 (rip-relative).
    const SETTER_CMP_RVA: usize = 0x0221_7641;

    const USER_MIN: usize = 0x1_0000;
    const USER_MAX: usize = 0x7FFF_FFFF_FFFF;

    /// 0 unchecked, 1 code matches, 2 it does not (never retried).
    static CODE: AtomicU8 = AtomicU8::new(0);

    type SetFn = unsafe extern "C" fn(*mut u8, *const u8) -> bool;

    fn user(p: usize) -> bool {
        (USER_MIN..=USER_MAX).contains(&p)
    }

    /// The target of a rip-relative operand whose 4-byte displacement is at `at` and whose
    /// instruction ends at `end` (both RVAs).
    unsafe fn rip_target(base: usize, at: usize, end: usize) -> usize {
        let d = read_volatile((base + at) as *const i32);
        (end as isize + d as isize) as usize
    }

    fn code_ok(base: usize) -> bool {
        match CODE.load(Ordering::Acquire) {
            1 => return true,
            2 => return false,
            _ => {}
        }
        let size = hooks::game_size();
        let inside = |rva: usize, n: usize| size == 0 || rva + n <= size;
        let ok = inside(LISTENER_RVA, 16)
            && inside(AVAIL_MASK_RVA, 16)
            && inside(BLOCK_GETTER_RVA, 8)
            && inside(SET_RVA, 5)
            // SAFETY: inside the mapped game image (checked against its size above).
            && unsafe {
                let at = |rva: usize, n: usize| core::slice::from_raw_parts((base + rva) as *const u8, n);
                at(BLOCK_GETTER_RVA, 8) == BLOCK_GETTER_SIG
                    && at(SET_RVA, 5) == SET_SIG
                    && at(LISTENER_RVA, 11) == LISTENER_SIG
                    && at(AVAIL_MASK_RVA, 11) == AVAIL_MASK_SIG
                    && at(AVAIL_MAP_RVA, 2) == [0x8B, 0x05]
                    && rip_target(base, AVAIL_MAP_RVA + 2, AVAIL_MAP_RVA + 6) == MAP_RVA
                    && at(SETTER_CMP_RVA, 2) == [0x39, 0x0D]
                    && rip_target(base, SETTER_CMP_RVA + 2, SETTER_CMP_RVA + 6) == CURRENT_RVA
            };
        CODE.store(if ok { 1 } else { 2 }, Ordering::Release);
        if !ok {
            crate::log!("language: game code differs from the measured build; language switching stays off");
        }
        ok
    }

    fn base() -> Option<usize> {
        let base = hooks::game_base();
        (base != 0 && code_ok(base)).then_some(base)
    }

    /// The table's buckets: (capacity, address).
    fn table(base: usize) -> Option<(usize, usize)> {
        // SAFETY: the table header in the game's data section (the code that reads it was checked).
        let (cap, buckets) = unsafe {
            (
                read_volatile((base + MAP_RVA) as *const u32) as usize,
                read_volatile((base + MAP_RVA + 8) as *const usize),
            )
        };
        (cap > 0 && cap <= 256 && cap.is_power_of_two() && user(buckets)).then_some((cap, buckets))
    }

    /// A C string the table points at (at most 64 bytes, printable ASCII).
    unsafe fn text(p: usize) -> String {
        let mut s = String::new();
        if !user(p) {
            return s;
        }
        for i in 0..64 {
            let b = read_volatile((p + i) as *const u8);
            if b == 0 || !(0x20..0x7F).contains(&b) {
                break;
            }
            s.push(b as char);
        }
        s
    }

    /// The bucket of language `id`, if the table has it.
    fn bucket(base: usize, id: u32) -> Option<usize> {
        let (cap, buckets) = table(base)?;
        (0..cap)
            .map(|i| buckets + i * BUCKET)
            // SAFETY: inside the table the game allocated (capacity checked above).
            .find(|&b| id != 0 && unsafe { read_volatile(b as *const u32) } == id)
    }

    fn edition_mask(base: usize) -> Option<u8> {
        // The language in use is offered in this edition, so its mask has this edition's bit.
        // English (`joaat("en")`) is the game's own fallback.
        let cur = current().unwrap_or(0x0865_9ED8);
        let b = bucket(base, cur).or_else(|| bucket(base, 0x0865_9ED8))?;
        // SAFETY: a bucket of the table.
        let m = unsafe { read_volatile((b + OFFERED_AT) as *const u8) };
        (m != 0).then_some(m)
    }

    pub fn list() -> Option<Vec<Language>> {
        let base = base()?;
        let (cap, buckets) = table(base)?;
        let ed = edition_mask(base).unwrap_or(0);
        let mut v = Vec::new();
        for i in 0..cap {
            let b = buckets + i * BUCKET;
            // SAFETY: inside the table; the strings are the game's own constants.
            unsafe {
                let id = read_volatile(b as *const u32);
                if id == 0 {
                    continue;
                }
                let s = |o: usize| text(read_volatile((b + o) as *const usize));
                let mask = read_volatile((b + OFFERED_AT) as *const u8);
                v.push(Language {
                    id,
                    name: s(NAME_AT),
                    display: s(DISPLAY_AT),
                    iso: s(ISO_AT),
                    locale: s(LOCALE_AT),
                    text_file: s(TEXT_FILE_AT),
                    font_set: s(FONT_SET_AT),
                    offered: mask & ed != 0,
                });
            }
        }
        (!v.is_empty()).then_some(v)
    }

    pub fn current() -> Option<u32> {
        let base = base()?;
        // SAFETY: a game global (the setter that writes it was checked).
        let id = unsafe { read_volatile((base + CURRENT_RVA) as *const u32) };
        (id != 0).then_some(id)
    }

    /// The settings manager and its current block, all checked.
    fn manager(base: usize) -> Option<(usize, usize, SetFn)> {
        // SAFETY: reads of the game's own globals and objects, each pointer range-checked before
        // it is followed; the vtable must be the settings manager's.
        unsafe {
            let host = read_volatile((base + HOST_RVA) as *const usize);
            if !user(host) || host % 8 != 0 {
                return None;
            }
            let mgr = read_volatile((host + 8) as *const usize);
            if !user(mgr) || mgr % 8 != 0 {
                return None;
            }
            let vt = read_volatile(mgr as *const usize);
            if vt != base + MGR_VTABLE_RVA {
                return None;
            }
            let set = read_volatile((vt + SLOT_SET) as *const usize);
            let get = read_volatile((vt + SLOT_BLOCK) as *const usize);
            if set != base + SET_RVA || get != base + BLOCK_GETTER_RVA {
                return None;
            }
            Some((mgr, mgr + BLOCK_AT, core::mem::transmute::<usize, SetFn>(set)))
        }
    }

    pub fn request(id: u32) -> Outcome {
        let Some(base) = base() else { return Outcome::Unavailable };
        let Some(b) = bucket(base, id) else { return Outcome::Unavailable };
        let Some((mgr, block, set)) = manager(base) else {
            return Outcome::Busy;
        };
        // SAFETY: the checked manager, block and table; the block copy is ours, aligned like the
        // game's blocks; `set` copies it (it keeps no pointer to it).
        unsafe {
            if read_volatile((block + LANG_AT) as *const u32) == 0 {
                // The player's settings aren't in yet: they would overwrite ours.
                return Outcome::Busy;
            }
            if read_volatile((mgr + PENDING_FLAG_AT) as *const u8) != 0 || read_volatile((mgr + RESTART_FLAG_AT) as *const u8) != 0 {
                return Outcome::Busy;
            }
            if current() == Some(id) && read_volatile((block + LANG_AT) as *const u32) == id {
                return Outcome::Same;
            }
            let Some(ed) = edition_mask(base) else {
                return Outcome::Unavailable;
            };
            let m = (b + OFFERED_AT) as *mut u8;
            if read_volatile(m) & ed != ed {
                core::ptr::write_volatile(m, read_volatile(m) | ed);
            }
            let mut copy = alloc::vec![0u128; BLOCK_SIZE.div_ceil(16)];
            let p = copy.as_mut_ptr().cast::<u8>();
            core::ptr::copy_nonoverlapping(block as *const u8, p, BLOCK_SIZE);
            if read_volatile((block + LANG_AT) as *const u32) == id {
                // The block has it but the game didn't take it (it wasn't offered then): send a
                // change the listener sees, through English, then ours on a later call.
                core::ptr::write_unaligned(p.add(LANG_AT).cast::<u32>(), 0x0865_9ED8);
            } else {
                core::ptr::write_unaligned(p.add(LANG_AT).cast::<u32>(), id);
            }
            let _ = set(mgr as *mut u8, p);
            drop(copy);
        }
        Outcome::Queued
    }
}

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
mod imp {
    use super::*;
    pub fn list() -> Option<Vec<Language>> {
        None
    }
    pub fn current() -> Option<u32> {
        None
    }
    pub fn request(_: u32) -> Outcome {
        Outcome::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    fn lang(name: &str, display: &str, iso: &str, locale: &str) -> Language {
        Language {
            id: 1,
            name: name.to_string(),
            display: display.to_string(),
            iso: iso.to_string(),
            locale: locale.to_string(),
            text_file: String::new(),
            font_set: String::new(),
            offered: true,
        }
    }

    #[test]
    fn matches_name_display_code_and_locale_in_any_case() {
        let ja = lang("japanese", "Japanese", "ja", "ja-JP");
        for s in ["japanese", "Japanese", "JA", "ja-jp", " ja "] {
            assert!(ja.matches(s), "{s}");
        }
        for s in ["", "jp", "japan", "en"] {
            assert!(!ja.matches(s), "{s}");
        }
        let all = [lang("american", "English", "en", "en-US"), ja.clone()];
        assert_eq!(find_in(&all, "ja-JP"), Some(&ja));
        assert_eq!(find_in(&all, "klingon"), None);
    }
}
