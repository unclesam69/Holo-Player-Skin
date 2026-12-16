//! The contract between `viper-patch` and the VIper runtime.
//!
//! A VIper mod is built as a freestanding (`no_std`) Windows DLL image with **no imports**. The
//! patcher copies it into a new section ([`SECTION_NAME`]) of the user's own game executable. Every
//! OS/CRT function the runtime calls is one the game already imports, reached through the game's own
//! import-address-table slot ([`IMPORTS`]). Whatever loads the game fills those slots anyway, so the
//! patched executable needs nothing the original didn't.
//!
//! This crate holds:
//! * the [`Link`] block ABI: the patcher finds the exported block ([`LINK_EXPORT`]) in the mod image
//!   and fills it with the game's base, the IAT slot of every import, where the hooked game code
//!   continues, and the embedded config text;
//! * the supported build ([`game::SUPPORTED`]) with every game address VIper uses and the bytes
//!   expected there. [`Build::verify`] checks them all; the patcher refuses any executable where one
//!   differs, so VIper never calls into a build it wasn't written for.
//!
//! The crate is `no_std` and allocation-free so the runtime can use it inside the game.

#![cfg_attr(not(test), no_std)]

pub mod game;
pub mod table;

pub use table::{
    subsystem, FieldOff, GameTable, OptImp, Sym, ALL_FIELD_OFFS, ALL_SYMS, FIELD_OFF_COUNT, GAME_TABLE_EXPORT, GAME_TABLE_MAGIC, GAME_TABLE_SIZE,
    GAME_TABLE_VERSION, OPT_IMPORTS, OPT_IMPORT_COUNT, SYM_COUNT,
};

/// `"VIPRLNK1"`, the first eight bytes of the [`Link`] block.
pub const LINK_MAGIC: u64 = u64::from_le_bytes(*b"VIPRLNK1");
/// Bumped whenever [`Link`] or [`IMPORTS`] change.
pub const ABI_VERSION: u32 = 2;
/// Export name of the [`Link`] block in a mod DLL.
pub const LINK_EXPORT: &str = "VIPER_LINK";
/// Export name of the hook entry the patcher points [`game::Build::input_dispatch`] at.
pub const HOOK_EXPORT: &str = "viper_input_hook";
/// Export name of a mod's register-only entry (optional: mods built before it existed lack it, and
/// register on their first [`HOOK_EXPORT`] call as before). `extern "C" fn()`: registers the mod if
/// it hasn't yet and does nothing else. The patcher calls it from [`Build::early_dispatch`], so
/// mods are in before the game's UI boots.
pub const EARLY_EXPORT: &str = "viper_early_init";
/// Export name of the function that runs one of a mod's actions by name (optional: mods built
/// before it existed lack it). `extern "C" fn(name: *const u8, len: usize) -> i32`, see
/// `viper::__private::queue_action` for the result codes.
pub const ACTION_EXPORT: &str = "viper_queue_action";
/// Export name of the function a hot-reload host calls before it replaces a running copy of a
/// mod with a rebuilt one (optional: mods built before it existed lack it, and are just stopped).
/// `extern "C" fn() -> i32`, see `viper::__private::unload` for the result codes.
pub const UNLOAD_EXPORT: &str = "viper_unload";
/// The folder next to the game whose mod DLLs are loaded, and reloaded when they change, while the
/// game runs (hot reload, `viper::hot`). Its existence turns hot reload on in the launcher.
pub const HOT_DIR: &str = "hotreload";
/// Room for the embedded config text (UTF-8, NUL-padded).
pub const CONFIG_SIZE: usize = 4096;
/// Name of the section the patcher adds to the game executable.
pub const SECTION_NAME: [u8; 8] = *b".viper\0\0";

/// Filled by the patcher, read by the runtime.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Link {
    pub magic: u64,
    pub abi: u32,
    /// Non-zero once the patcher has filled the block.
    pub linked: u32,
    /// The game image's base (a relocated pointer: at run time, the actual base).
    pub game_base: u64,
    /// Where the hooked game code continues once the runtime is done (relocated pointer).
    pub hook_resume: u64,
    /// RVA (in the game image) where the mod image starts.
    pub payload_rva: u32,
    pub payload_size: u32,
    /// The game executable's TimeDateStamp, for the log.
    pub game_timestamp: u32,
    /// Where this mod sits among the mods linked into the same executable: index in the low 16
    /// bits, count in the high 16 ([`Link::slot`]). Mods are chained in index order.
    pub mods: u32,
    /// Address of the game's IAT slot for `IMPORTS[i]` (relocated pointers).
    pub imports: [u64; IMPORT_COUNT],
    /// The embedded config text, NUL-padded.
    pub config: [u8; CONFIG_SIZE],
}

impl Link {
    /// The block as a freshly built mod carries it, before patching.
    pub const fn unlinked() -> Self {
        Self {
            magic: LINK_MAGIC,
            abi: ABI_VERSION,
            linked: 0,
            game_base: 0,
            hook_resume: 0,
            payload_rva: 0,
            payload_size: 0,
            game_timestamp: 0,
            mods: 0,
            imports: [0; IMPORT_COUNT],
            config: [0; CONFIG_SIZE],
        }
    }

    /// `(index, count)` of this mod among the mods linked into the executable. A block filled by a
    /// patcher that linked one mod reads `(0, 1)`.
    pub const fn slot(mods: u32) -> (u16, u16) {
        let count = (mods >> 16) as u16;
        ((mods & 0xFFFF) as u16, if count == 0 { 1 } else { count })
    }
}

/// Byte offsets inside [`Link`], for the patcher (which writes the block as bytes) and the hook
/// entry (which reads [`Link::hook_resume`] from assembly).
pub mod link_offsets {
    pub const MAGIC: usize = 0;
    pub const ABI: usize = 8;
    pub const LINKED: usize = 12;
    pub const GAME_BASE: usize = 16;
    pub const HOOK_RESUME: usize = 24;
    pub const PAYLOAD_RVA: usize = 32;
    pub const PAYLOAD_SIZE: usize = 36;
    pub const GAME_TIMESTAMP: usize = 40;
    pub const MODS: usize = 44;
    pub const IMPORTS: usize = 48;
    pub const CONFIG: usize = IMPORTS + 8 * super::IMPORT_COUNT;
    pub const SIZE: usize = CONFIG + super::CONFIG_SIZE;
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(offset_of!(Link, game_base) == link_offsets::GAME_BASE);
    assert!(offset_of!(Link, hook_resume) == link_offsets::HOOK_RESUME);
    assert!(offset_of!(Link, payload_rva) == link_offsets::PAYLOAD_RVA);
    assert!(offset_of!(Link, game_timestamp) == link_offsets::GAME_TIMESTAMP);
    assert!(offset_of!(Link, mods) == link_offsets::MODS);
    assert!(offset_of!(Link, imports) == link_offsets::IMPORTS);
    assert!(offset_of!(Link, config) == link_offsets::CONFIG);
    assert!(size_of::<Link>() == link_offsets::SIZE);
};

macro_rules! imports {
    ($( $(#[$m:meta])* $idx:ident = $dll:literal ! $name:literal ),* $(,)?) => {
        /// Indices into [`Link::imports`].
        #[allow(non_camel_case_types)]
        #[repr(usize)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Imp { $( $(#[$m])* $idx ),* }
        /// `(dll, function)` for each import, in [`Imp`] order. The DLL name is matched
        /// case-insensitively against the game's import table, the function by exact name.
        pub const IMPORTS: &[(&str, &str)] = &[ $( ($dll, $name) ),* ];
        /// Number of entries in [`IMPORTS`].
        pub const IMPORT_COUNT: usize = [ $( $dll ),* ].len();
    };
}

imports! {
    // The game's CRT heap.
    MALLOC = "api-ms-win-crt-heap-l1-1-0.dll" ! "malloc",
    FREE = "api-ms-win-crt-heap-l1-1-0.dll" ! "free",
    REALLOC = "api-ms-win-crt-heap-l1-1-0.dll" ! "realloc",
    ABORT = "api-ms-win-crt-runtime-l1-1-0.dll" ! "abort",
    // Memory primitives the compiler emits calls to.
    MEMCPY = "VCRUNTIME140.dll" ! "memcpy",
    MEMMOVE = "VCRUNTIME140.dll" ! "memmove",
    MEMSET = "VCRUNTIME140.dll" ! "memset",
    MEMCMP = "VCRUNTIME140.dll" ! "memcmp",
    /// Personality routine named by unwind data in the precompiled `core`/`alloc`. Never reached
    /// with `panic = "abort"`, but forwarded so a foreign exception passing through is handled.
    CXX_FRAME_HANDLER3 = "VCRUNTIME140.dll" ! "__CxxFrameHandler3",
    // Threads, locks, time.
    CREATE_THREAD = "api-ms-win-core-processthreads-l1-1-0.dll" ! "CreateThread",
    GET_CURRENT_THREAD_ID = "api-ms-win-core-processthreads-l1-1-0.dll" ! "GetCurrentThreadId",
    SLEEP = "api-ms-win-core-synch-l1-2-0.dll" ! "Sleep",
    ACQUIRE_SRW_EXCLUSIVE = "api-ms-win-core-synch-l1-1-0.dll" ! "AcquireSRWLockExclusive",
    RELEASE_SRW_EXCLUSIVE = "api-ms-win-core-synch-l1-1-0.dll" ! "ReleaseSRWLockExclusive",
    QPC = "api-ms-win-core-profile-l1-1-0.dll" ! "QueryPerformanceCounter",
    QPF = "api-ms-win-core-profile-l1-1-0.dll" ! "QueryPerformanceFrequency",
    // Logging and config files.
    OUTPUT_DEBUG_STRING_A = "api-ms-win-core-debug-l1-1-0.dll" ! "OutputDebugStringA",
    CREATE_FILE_W = "api-ms-win-core-file-l1-1-0.dll" ! "CreateFileW",
    READ_FILE = "api-ms-win-core-file-l1-1-0.dll" ! "ReadFile",
    WRITE_FILE = "api-ms-win-core-file-l1-1-0.dll" ! "WriteFile",
    FLUSH_FILE_BUFFERS = "api-ms-win-core-file-l1-1-0.dll" ! "FlushFileBuffers",
    CLOSE_HANDLE = "api-ms-win-core-handle-l1-1-0.dll" ! "CloseHandle",
    GET_MODULE_FILE_NAME_W = "api-ms-win-core-libraryloader-l1-2-0.dll" ! "GetModuleFileNameW",
}

/// One of the game's imports the runtime may use that is not in [`IMPORTS`] (so not in the link
/// block): its import-address-table slot in a given build. The runtime reads the function from
/// the slot at run time; the patcher checks the slot is `dll!name` in the executable's import
/// table. Features built on one stay unavailable on a build that has no slot for it, and adding
/// one needs no new link ABI. (The import directory's name tables can't be read at run time: the
/// way the game is loaded doesn't keep them intact.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportSlot {
    pub dll: &'static str,
    pub name: &'static str,
    pub rva: u32,
}

/// A game address with the bytes that must be there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Site {
    pub name: &'static str,
    pub rva: u32,
    /// Expected bytes at `rva`. Empty for a [placeholder](Site::placeholder).
    pub bytes: &'static [u8],
}

impl Site {
    /// A site that is still being researched: no address, no signature. The runtime treats every
    /// feature that needs it as unsupported, and [`Build::verify`] skips it.
    pub const fn placeholder(name: &'static str) -> Self {
        Self { name, rva: 0, bytes: &[] }
    }

    /// Whether the site has an address and a signature.
    pub const fn is_known(&self) -> bool {
        self.rva != 0 && !self.bytes.is_empty()
    }
}

/// One of the game's script command handlers, as VIper calls it (see `viper_rt::command`).
///
/// Every handler takes one argument, the call context, and starts by checking the context's
/// argument count: when it is negative the handler stores its own 64-bit command hash through the
/// argument pointer (and then runs the command anyway). [`Command::handler`] pins the handler's
/// first bytes, [`Command::id`] the `movabs rcx, <hash>` of that store, so the patcher proves each
/// handler is the command VIper means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    pub name: &'static str,
    /// The command hash the handler identifies itself with.
    pub hash: u64,
    pub handler: Site,
    /// `48 b9 <hash, little-endian>`, inside the handler.
    pub id: Site,
}

impl Command {
    /// Whether [`Command::id`] holds `movabs rcx, hash` for this command's hash.
    pub fn id_matches_hash(&self) -> bool {
        let b = self.id.bytes;
        b.len() == 10 && b[0] == 0x48 && b[1] == 0xb9 && b[2..] == self.hash.to_le_bytes()
    }
}

/// A vtable slot that must point at a given function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VtableSlot {
    pub name: &'static str,
    /// RVA of the vtable.
    pub vtable: u32,
    /// Byte offset of the slot in the vtable.
    pub slot: u32,
    /// RVA of the function the slot must hold.
    pub target: u32,
}

/// How the patcher takes over the code at a hook site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookKind {
    /// The site is a `call rel32` (`E8`) or `jmp rel32` (`E9`). The patcher retargets it at the
    /// hook entry; the branch's original target becomes [`Link::hook_resume`].
    Branch,
    /// The site is the start of a function whose first `len` bytes (at least 5) are whole,
    /// position-independent instructions. The patcher copies them into a trampoline that ends in a
    /// jump back to `site + len`, writes a `jmp rel32` to the hook entry over them, and makes the
    /// trampoline [`Link::hook_resume`]. The hook therefore runs first and the function runs
    /// unchanged after it.
    Prologue { len: u8 },
}

/// The game code the patcher hooks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hook {
    /// The code at the hook; its bytes are checked like any other site.
    pub site: Site,
    pub kind: HookKind,
}

impl Hook {
    /// A hook that is not identified yet.
    pub const fn placeholder(name: &'static str) -> Self {
        Self {
            site: Site::placeholder(name),
            kind: HookKind::Branch,
        }
    }

    /// Whether the site's address and bytes are known.
    pub const fn is_known(&self) -> bool {
        self.site.is_known()
    }

    /// Whether the signature has the shape [`HookKind`] needs.
    pub fn shape_ok(&self) -> bool {
        let b = self.site.bytes;
        match self.kind {
            HookKind::Branch => b.len() >= 5 && matches!(b[0], 0xE8 | 0xE9),
            HookKind::Prologue { len } => len >= 5 && b.len() >= len as usize,
        }
    }
}

/// One supported game build.
#[derive(Clone, Copy, Debug)]
pub struct Build {
    pub name: &'static str,
    pub timestamp: u32,
    pub size_of_image: u32,
    pub preferred_base: u64,
    /// The game code the patcher hooks with [`HOOK_EXPORT`].
    pub input_dispatch: Hook,
    /// A branch the game reaches early in boot, before its first Scaleform movie exists. The patcher
    /// points it at a stub that calls every mod's [`EARLY_EXPORT`] and then the branch's original
    /// target. A placeholder when there is none (mods then register on their first input call).
    pub early_dispatch: Hook,
    /// Every other site the runtime uses (placeholders included; they are skipped).
    pub sites: &'static [Site],
    pub vtable_slots: &'static [VtableSlot],
}

/// Read access to a mapped image (bytes at their RVAs).
pub trait Image {
    /// `len` bytes at `rva`, or `None` if they aren't backed by the file.
    fn read(&self, rva: u32, len: usize) -> Option<&[u8]>;
}

/// Why an image is not the expected build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mismatch {
    Timestamp {
        found: u32,
    },
    SizeOfImage {
        found: u32,
    },
    ImageBase {
        found: u64,
    },
    /// A site's bytes differ (or can't be read).
    Site(Site),
    /// A vtable slot holds something else.
    VtableSlot {
        slot: VtableSlot,
        found: u64,
    },
    /// The hook site's signature doesn't fit its [`HookKind`].
    HookShape(Site),
}

impl Build {
    /// Checks the headers' values. Separate from [`Build::verify`] so a caller can report a wrong
    /// build before reading any code.
    pub fn check_headers(&self, timestamp: u32, size_of_image: u32, image_base: u64) -> Result<(), Mismatch> {
        if timestamp != self.timestamp {
            return Err(Mismatch::Timestamp { found: timestamp });
        }
        if size_of_image != self.size_of_image {
            return Err(Mismatch::SizeOfImage { found: size_of_image });
        }
        if image_base != self.preferred_base {
            return Err(Mismatch::ImageBase { found: image_base });
        }
        Ok(())
    }

    /// Checks every known site's signature and every vtable slot.
    pub fn verify(&self, image: &dyn Image) -> Result<(), Mismatch> {
        let check = |s: &Site| match image.read(s.rva, s.bytes.len()) {
            Some(b) if b == s.bytes => Ok(()),
            _ => Err(Mismatch::Site(*s)),
        };
        if self.input_dispatch.is_known() {
            if !self.input_dispatch.shape_ok() {
                return Err(Mismatch::HookShape(self.input_dispatch.site));
            }
            check(&self.input_dispatch.site)?;
        }
        if self.early_dispatch.is_known() {
            if self.early_dispatch.kind != HookKind::Branch || !self.early_dispatch.shape_ok() {
                return Err(Mismatch::HookShape(self.early_dispatch.site));
            }
            check(&self.early_dispatch.site)?;
        }
        for s in self.sites.iter().filter(|s| s.is_known()) {
            check(s)?;
        }
        for v in self.vtable_slots {
            let want = self.preferred_base + v.target as u64;
            let found = image
                .read(v.vtable + v.slot, 8)
                .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                .unwrap_or(0);
            if found != want {
                return Err(Mismatch::VtableSlot { slot: *v, found });
            }
        }
        Ok(())
    }

    /// Looks a site up by name (placeholders included).
    pub fn site(&self, name: &str) -> Option<&Site> {
        if self.input_dispatch.site.name == name {
            return Some(&self.input_dispatch.site);
        }
        if self.early_dispatch.site.name == name {
            return Some(&self.early_dispatch.site);
        }
        self.sites.iter().find(|s| s.name == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_are_unique_and_counted() {
        for (i, a) in IMPORTS.iter().enumerate() {
            assert!(!IMPORTS[i + 1..].contains(a), "{a:?} listed twice");
        }
        assert_eq!(IMPORTS.len(), IMPORT_COUNT);
        assert_eq!(Imp::GET_MODULE_FILE_NAME_W as usize, IMPORT_COUNT - 1);
    }

    #[test]
    fn subtitle_record_fields_fit_and_dont_overlap() {
        use game::subtitle as s;
        // Each field a u32 inside the record, mode and flags distinct (BUG-16).
        for off in [s::MODE, s::FLAGS] {
            assert!(off + 4 <= s::REC_SIZE && off % 4 == 0);
        }
        assert!(s::MODE.abs_diff(s::FLAGS) >= 4);
        // Not the "hidden" bit, which the manager tests next to it.
        assert_eq!(s::FLAG_NO_SPEAKER & 0x400, 0);
        assert_eq!(s::FLAG_NO_POSITION & 0x400, 0);
        // Two distinct single bits, neither the 0x4000_0000 "speaker flags computed" bit.
        for f in [s::FLAG_NO_SPEAKER, s::FLAG_NO_POSITION] {
            assert!(f.is_power_of_two() && f & 0x4000_0000 == 0);
        }
        assert_eq!(s::FLAG_NO_SPEAKER & s::FLAG_NO_POSITION, 0);
    }

    #[test]
    fn link_block_layout() {
        let l = Link::unlinked();
        assert_eq!(l.magic.to_le_bytes(), *b"VIPRLNK1");
        assert_eq!(l.linked, 0);
        assert_eq!(link_offsets::SIZE % 8, 0);
    }

    /// A fake image: RVA = offset into a byte vector.
    struct Fake(Vec<u8>);
    impl Image for Fake {
        fn read(&self, rva: u32, len: usize) -> Option<&[u8]> {
            self.0.get(rva as usize..rva as usize + len)
        }
    }

    const SITES: &[Site] = &[
        Site {
            name: "A",
            rva: 0x100,
            bytes: &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28],
        },
        Site {
            name: "B",
            rva: 0x200,
            bytes: &[0xc3],
        },
        Site::placeholder("LATER"),
    ];
    const SLOTS: &[VtableSlot] = &[VtableSlot {
        name: "vt",
        vtable: 0x300,
        slot: 0x10,
        target: 0x100,
    }];

    fn branch(site: Site) -> Hook {
        Hook {
            site,
            kind: HookKind::Branch,
        }
    }

    fn build(hook: Hook) -> Build {
        Build {
            name: "fake",
            timestamp: 1,
            size_of_image: 0x1000,
            preferred_base: 0x1_4000_0000,
            input_dispatch: hook,
            early_dispatch: Hook::placeholder("FAKE_EARLY"),
            sites: SITES,
            vtable_slots: SLOTS,
        }
    }

    fn image() -> Fake {
        let mut b = vec![0u8; 0x1000];
        b[0x100..0x106].copy_from_slice(&[0x56, 0x57, 0x48, 0x83, 0xec, 0x28]);
        b[0x200] = 0xc3;
        b[0x310..0x318].copy_from_slice(&0x1_4000_0100u64.to_le_bytes());
        b[0x400..0x405].copy_from_slice(&[0xe9, 0x10, 0, 0, 0]);
        Fake(b)
    }

    #[test]
    fn verify_accepts_matching_image_and_skips_placeholders() {
        let b = build(Hook::placeholder("HOOK"));
        assert_eq!(b.verify(&image()), Ok(()));
        let b = build(branch(Site {
            name: "HOOK",
            rva: 0x400,
            bytes: &[0xe9, 0x10, 0, 0, 0],
        }));
        assert_eq!(b.verify(&image()), Ok(()));
        // The function at 0x100 as a prologue hook: 6 whole instruction bytes.
        let b = build(Hook {
            site: SITES[0],
            kind: HookKind::Prologue { len: 6 },
        });
        assert_eq!(b.verify(&image()), Ok(()));
        assert!(b.site("LATER").is_some_and(|s| !s.is_known()));
    }

    #[test]
    fn verify_names_the_first_difference() {
        let b = build(Hook::placeholder("HOOK"));
        let mut img = image();
        img.0[0x203] = 0xcc; // outside every site: still fine
        assert_eq!(b.verify(&img), Ok(()));
        img.0[0x102] = 0x90;
        assert_eq!(b.verify(&img), Err(Mismatch::Site(SITES[0])));

        let mut img = image();
        img.0[0x311] = 0x02;
        assert_eq!(
            b.verify(&img),
            Err(Mismatch::VtableSlot {
                slot: SLOTS[0],
                found: 0x1_4000_0200
            })
        );
    }

    #[test]
    fn verify_rejects_a_hook_site_that_is_not_a_branch() {
        let mut img = image();
        img.0[0x400] = 0x90;
        let hook = Site {
            name: "HOOK",
            rva: 0x400,
            bytes: &[0x90, 0x10, 0, 0, 0],
        };
        assert_eq!(build(branch(hook)).verify(&img), Err(Mismatch::HookShape(hook)));
        // A prologue hook needs at least 5 bytes, all of them in the signature.
        let short = Hook {
            site: SITES[0],
            kind: HookKind::Prologue { len: 4 },
        };
        assert_eq!(build(short).verify(&image()), Err(Mismatch::HookShape(SITES[0])));
        let long = Hook {
            site: SITES[0],
            kind: HookKind::Prologue { len: 7 },
        };
        assert_eq!(build(long).verify(&image()), Err(Mismatch::HookShape(SITES[0])));
    }

    #[test]
    fn headers() {
        let b = build(Hook::placeholder("HOOK"));
        assert_eq!(b.check_headers(1, 0x1000, 0x1_4000_0000), Ok(()));
        assert_eq!(b.check_headers(2, 0x1000, 0x1_4000_0000), Err(Mismatch::Timestamp { found: 2 }));
        assert_eq!(
            b.check_headers(1, 0x2000, 0x1_4000_0000),
            Err(Mismatch::SizeOfImage { found: 0x2000 })
        );
    }

    #[test]
    fn commands_are_pinned_and_self_identify() {
        let b = &game::SUPPORTED;
        for (i, c) in game::COMMANDS.iter().enumerate() {
            assert!(!game::COMMANDS[i + 1..].iter().any(|d| d.hash == c.hash), "{} listed twice", c.name);
            assert!(c.id_matches_hash(), "{}: the id site is not `movabs rcx, hash`", c.name);
            let h = c.handler.bytes;
            assert!(h.windows(4).any(|w| w == [0x83, 0x79, 0x10, 0x00]), "{}: no argument-count check", c.name);
            assert!(c.id.rva > c.handler.rva && c.id.rva - c.handler.rva < 0x200, "{}: id outside the handler", c.name);
            for s in [&c.handler, &c.id] {
                assert!(b.sites.contains(s), "{} is not verified by the patcher", s.name);
            }
        }
        let wrong = Command { hash: 1, ..game::GET_GAME_TIMER };
        assert!(!wrong.id_matches_hash());
    }

    #[test]
    fn supported_build_is_consistent() {
        let b = &game::SUPPORTED;
        for (i, s) in b.sites.iter().enumerate() {
            assert!(!b.sites[i + 1..].iter().any(|t| t.name == s.name), "{} listed twice", s.name);
            assert!(s.is_known() || (s.rva == 0 && s.bytes.is_empty()), "{} is half filled in", s.name);
            assert!(s.bytes.len() <= 24, "{}: signatures stay short", s.name);
            assert!(s.rva < b.size_of_image);
        }
        // The cheat-input handler is hooked at its prologue; the relocated bytes are the whole
        // `push rsi; push rdi; push rbx; sub rsp, 0x30`.
        assert!(b.input_dispatch.is_known() && b.input_dispatch.shape_ok());
        assert_eq!(b.input_dispatch.kind, HookKind::Prologue { len: 7 });
        assert_eq!(&b.input_dispatch.site.bytes[..7], &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30]);
        assert!(b.sites.iter().all(|s| s.is_known()), "no placeholders left");
        assert!(!b.sites.iter().any(|s| s.name == b.input_dispatch.site.name));
    }

    /// The `lea reg, [rip+disp32]` at `at` bytes into `site` points at `global`.
    fn lea_target(site: &Site, at: usize) -> u32 {
        let d = i32::from_le_bytes(site.bytes[at + 3..at + 7].try_into().unwrap());
        (site.rva as i64 + at as i64 + 7 + d as i64) as u32
    }

    /// The `u32` displacement at `at` bytes into `site`.
    fn disp_at(site: &Site, at: usize) -> usize {
        u32::from_le_bytes(site.bytes[at..at + 4].try_into().unwrap()) as usize
    }

    #[test]
    fn carry_limit_offsets_match_their_sites() {
        use game::inventory as inv;
        let reads = [&game::INV_CARRY_LIMIT1_READ, &game::INV_CARRY_LIMIT2_READ, &game::INV_CARRY_LIMIT3_READ];
        for (site, &off) in reads.iter().zip(&inv::CARRY_LIMITS) {
            assert_eq!(&site.bytes[..4], &[0x89, 0xc7, 0x2b, 0xbe], "{}", site.name);
            assert_eq!(disp_at(site, 4), off, "{}", site.name);
        }
        assert_eq!(disp_at(&game::INV_CARRY_DEFAULTS_READ, 2), inv::CARRY_DEFAULTS[1]);
        assert_eq!(disp_at(&game::INV_CARRY_DEFAULTS_READ, 16), inv::CARRY_DEFAULTS[0]);
        assert_eq!(disp_at(&game::INV_CARRY_MAX2_READ, 2), inv::CARRY_MAXIMA[0]);
        assert_eq!(disp_at(&game::INV_CARRY_MAX3_READ, 2), inv::CARRY_MAXIMA[1]);
        assert_eq!(game::INV_CARRY_WEAPON_READ.bytes[3] as usize, game::WEAPON_INFO_WEAPON);
        assert_eq!(game::INV_CARRY_WEAPON_READ.rva, game::INV_CARRY_ROOM.rva + 0x18);
        assert_eq!(game::INV_CARRY_KIND_READ.bytes[3] as usize, game::WEAPON_INFO_DATA);
        assert_eq!(game::INV_CARRY_KIND_READ.bytes[11] as usize, game::WEAPON_DATA_CARRY_KIND);
        // The reset's call goes to the kind-3 setter, whose max read is at +0x14.
        let call = game::INV_CARRY_DEFAULTS_READ.rva as i64 + 14 + disp_at(&game::INV_CARRY_DEFAULTS_READ, 10) as i32 as i64;
        assert_eq!(call as u32 + 0x14, game::INV_CARRY_MAX3_READ.rva);
    }

    #[test]
    fn audio_and_outfit_globals_match_their_sites() {
        assert_eq!(lea_target(&game::FRONTEND_AUDIO_READ, 0), game::FRONTEND_AUDIO);
        assert_eq!(&game::FRONTEND_AUDIO_READ.bytes[19..23], &game::FRONTEND_SOUND_LAST_ARG.to_le_bytes());
        assert_eq!(lea_target(&game::OUTFIT_LOCK_READ, 0), game::OUTFIT_LOCK);
        assert_eq!(lea_target(&game::OUTFIT_REQUEST, 14), game::OUTFIT_LOCK);
    }

    #[test]
    fn script_context_globals_match_their_sites() {
        assert_eq!(lea_target(&game::SCRIPT_LOCK_READ, 0), game::SCRIPT_LOCK);
        let c = game::CURRENT_SCRIPT_READ.bytes;
        assert_eq!(u32::from_le_bytes(c[15..19].try_into().unwrap()) as usize, game::TLS_SCRIPT_CONTEXT);
    }

    #[test]
    fn fire_pool_matches_start_fire_site() {
        let b = game::START_FIRE.bytes;
        assert_eq!(&b[14..17], &[0x48, 0x8d, 0x05]);
        assert_eq!(lea_target(&game::START_FIRE, 14), game::FIRE_POOL);
    }
}
