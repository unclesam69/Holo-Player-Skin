//! Build-independent runtime symbol table (`GameTable`) filled by `viper-patch`.
//!
//! Instead of baking every game RVA, optional IAT slot, and inferred struct offset as a
//! compile-time constant into each mod DLL, `viper-patch` resolves them for the target executable
//! and writes a single read-only [`GameTable`] into `.viper`. Each mod that exports
//! [`GAME_TABLE_EXPORT`] receives a relocated pointer to it, so compiled mod DLLs can run across
//! different game builds without being rebuilt.

use crate::game as g;

/// `"VIPRGTB1"`, the first eight bytes of [`GameTable`].
pub const GAME_TABLE_MAGIC: u64 = u64::from_le_bytes(*b"VIPRGTB1");
/// Version of the [`GameTable`] binary layout.
pub const GAME_TABLE_VERSION: u32 = 1;
/// Optional export name of the `u64` pointer slot in a mod DLL that the patcher fills with the
/// relocated address of the shared [`GameTable`]. Mods built before it existed lack this export
/// and continue to link cleanly under `ABI_VERSION == 2`.
pub const GAME_TABLE_EXPORT: &str = "VIPER_GAME_TABLE";

/// Bitflags describing which subsystems resolved cleanly on the target game build.
pub mod subsystem {
    /// Core hooks (`INPUT_DISPATCH`, optional `EARLY_DISPATCH`) and keyboard input table.
    pub const CORE: u32 = 1 << 0;
    /// Local player, entity pools (ped/vehicle/object/building/type), vehicle models, text.
    pub const ENTITIES: u32 = 1 << 1;
    /// Scaleform movie store, UI scene manager, draw list.
    pub const UI: u32 = 1 << 2;
    /// Script command (native) handler indexing (`.pdata` + `.text` bounds).
    pub const COMMANDS: u32 = 1 << 3;
    /// Running script threads, script lock, TLS script context.
    pub const SCRIPTS: u32 = 1 << 4;
    /// Fire pool and `StartFire`.
    pub const FIRE: u32 = 1 << 5;
    /// Inventory carry limits and weapon carry kind offsets.
    pub const CARRY: u32 = 1 << 6;
    /// Frontend audio and outfit lock/request globals.
    pub const AUDIO_OUTFIT: u32 = 1 << 7;
    /// Streaming asset stores (clip, ptfx, txd, archetype map, model request defaults).
    pub const STREAMING: u32 = 1 << 8;
    /// Vtable slot checks/targets.
    pub const VTABLES: u32 = 1 << 9;

    /// All subsystems bitmask.
    pub const ALL: u32 = CORE | ENTITIES | UI | COMMANDS | SCRIPTS | FIRE | CARRY | AUDIO_OUTFIT | STREAMING | VTABLES;
}

macro_rules! sym_enum {
    ($( $variant:ident = $default:expr ),* $(,)?) => {
        /// Indices into [`GameTable::syms`]. Every entry holds a game RVA (0 = unresolved).
        #[allow(non_camel_case_types)]
        #[repr(usize)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Sym {
            $( $variant ),*
        }

        /// Number of entries in [`GameTable::syms`].
        pub const SYM_COUNT: usize = [ $( Sym::$variant ),* ].len();

        /// All [`Sym`] variants in index order.
        pub const ALL_SYMS: &[Sym] = &[ $( Sym::$variant ),* ];

        impl Sym {
            /// Human-readable symbol name (used in build profiles, diagnostics, and tests).
            pub const fn name(self) -> &'static str {
                match self {
                    $( Sym::$variant => stringify!($variant), )*
                }
            }

            /// Lookup a [`Sym`] by its exact name.
            pub fn from_name(name: &str) -> Option<Self> {
                match name {
                    $( stringify!($variant) => Some(Sym::$variant), )*
                    _ => None,
                }
            }

            /// Default RVA from the known supported build (`game::SUPPORTED`).
            pub const fn supported_rva(self) -> u32 {
                match self {
                    $( Sym::$variant => $default, )*
                }
            }
        }
    };
}

sym_enum! {
    // Core hooks & keyboard
    CHEAT_PROCESS_PAD_INPUT = g::CHEAT_PROCESS_PAD_INPUT.rva,
    STREAMED_MOVIE_CREATE_CALL = g::STREAMED_MOVIE_CREATE_CALL.rva,
    KEYBOARD_STATE = g::KEYBOARD_STATE,
    KEYBOARD_CURRENT = g::KEYBOARD_CURRENT,

    // Player, entities & pools
    FIND_PLAYER_PED = g::FIND_PLAYER_PED.rva,
    LOCAL_PLAYER_PED = g::LOCAL_PLAYER_PED,
    PED_FROM_ID = g::PED_FROM_ID.rva,
    PED_POOL = g::PED_POOL,
    VEHICLE_FROM_ID = g::VEHICLE_FROM_ID.rva,
    VEHICLE_POOL = g::VEHICLE_POOL,
    VEHICLE_MODEL_HASH_AT = g::VEHICLE_MODEL_HASH_AT.rva,
    VEHICLE_MODEL_POOL = g::VEHICLE_MODEL_POOL,
    TEXT_GET_STRING = g::TEXT_GET_STRING.rva,
    OBJECT_POOL = g::OBJECT_POOL,
    BUILDING_POOL = g::BUILDING_POOL,
    ENTITY_TYPE_POOLS = g::ENTITY_TYPE_POOLS,

    // Scaleform & UI
    SCALEFORM_STORE = g::SCALEFORM_STORE,
    SCALEFORM_STORE_VTABLE = g::SCALEFORM_STORE_VTABLE,
    GFX_CREATE_MOVIE = g::GFX_CREATE_MOVIE.rva,
    MOVIE_MGR = g::MOVIE_MGR,
    UI_SCENE_MGR = g::UI_SCENE_MGR,
    DRAW_LIST_LOCK = g::DRAW_LIST_LOCK,
    DRAW_LIST = g::DRAW_LIST,
    AS3_ROOT_VTABLE = g::AS3_ROOT_VTABLE,
    AS3_ROOT_SET_VARIABLE = g::AS3_ROOT_SET_VARIABLE,
    AS3_ROOT_GET_VARIABLE = g::AS3_ROOT_GET_VARIABLE,
    AS3_ROOT_INVOKE = g::AS3_ROOT_INVOKE,
    MOVIE_VIEW_VTABLE = g::MOVIE_VIEW_VTABLE,
    MOVIE_VIEW_DELETE = g::MOVIE_VIEW_DELETE,
    SCALEFORM_STORE_RELEASE_SLOT = g::SCALEFORM_STORE_RELEASE_SLOT,

    // Entity / ped vtables
    CPED_VTABLE = g::CPED_VTABLE,
    CPED_SET_POSITION = g::CPED_SET_POSITION,
    CPED_SET_HEADING = g::CPED_SET_HEADING,

    // Streaming & stores
    ARCHETYPE_MAP = g::ARCHETYPE_MAP,
    MODEL_REQUEST_DEFAULTS = g::MODEL_REQUEST_DEFAULTS,
    CLIP_STORE = g::CLIP_STORE,
    PTFX_ASSET_STORE = g::PTFX_ASSET_STORE,
    TXD_STORE = g::TXD_STORE,
    FOCUS_STATE = g::FOCUS_STATE,

    // Scripts & fire
    SCRIPT_THREADS = g::SCRIPT_THREADS,
    SCRIPT_THREAD_COUNT = g::SCRIPT_THREAD_COUNT,
    SCRIPT_LOCK = g::SCRIPT_LOCK,
    START_FIRE = g::START_FIRE.rva,
    FIRE_POOL = g::FIRE_POOL,

    // Audio & outfit
    FRONTEND_AUDIO = g::FRONTEND_AUDIO,
    OUTFIT_LOCK = g::OUTFIT_LOCK,
    OUTFIT_REQUEST = g::OUTFIT_REQUEST.rva,
}

macro_rules! opt_imp_enum {
    ($( $variant:ident = $dll:literal ! $name:literal ),* $(,)?) => {
        /// Indices into [`GameTable::optional_imports`].
        #[allow(non_camel_case_types)]
        #[repr(usize)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum OptImp {
            $( $variant ),*
        }

        /// `(dll, function)` for each optional import, in [`OptImp`] order.
        pub const OPT_IMPORTS: &[(&str, &str)] = &[ $( ($dll, $name) ),* ];

        /// Number of entries in [`GameTable::optional_imports`].
        pub const OPT_IMPORT_COUNT: usize = [ $( $dll ),* ].len();

        impl OptImp {
            /// Lookup an [`OptImp`] by function name.
            pub fn from_name(name: &str) -> Option<Self> {
                match name {
                    $( $name => Some(OptImp::$variant), )*
                    _ => None,
                }
            }
        }
    };
}

opt_imp_enum! {
    GetFileAttributesW = "api-ms-win-core-file-l1-1-0.dll" ! "GetFileAttributesW",
    CreateDirectoryW = "api-ms-win-core-file-l1-1-0.dll" ! "CreateDirectoryW",
    DeleteFileW = "api-ms-win-core-file-l1-1-0.dll" ! "DeleteFileW",
    MoveFileExW = "api-ms-win-core-file-l2-1-0.dll" ! "MoveFileExW",
    FindFirstFileW = "api-ms-win-core-file-l1-1-0.dll" ! "FindFirstFileW",
    FindNextFileW = "api-ms-win-core-file-l1-1-0.dll" ! "FindNextFileW",
    FindClose = "api-ms-win-core-file-l1-1-0.dll" ! "FindClose",
    VirtualAlloc = "api-ms-win-core-memory-l1-1-0.dll" ! "VirtualAlloc",
    VirtualQueryEx = "api-ms-win-core-memory-l1-1-0.dll" ! "VirtualQueryEx",
    GetCurrentProcess = "api-ms-win-core-processthreads-l1-1-0.dll" ! "GetCurrentProcess",
    LoadLibraryExW = "api-ms-win-core-libraryloader-l1-2-0.dll" ! "LoadLibraryExW",
    LoadLibraryExA = "api-ms-win-core-libraryloader-l1-2-0.dll" ! "LoadLibraryExA",
}

macro_rules! field_off_enum {
    ($( $variant:ident = $default:expr ),* $(,)?) => {
        /// Indices into [`GameTable::field_offsets`]. Every entry holds a struct field or vtable
        /// byte offset (0 = use compiled default).
        #[allow(non_camel_case_types)]
        #[repr(usize)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum FieldOff {
            $( $variant ),*
        }

        /// Number of entries in [`GameTable::field_offsets`].
        pub const FIELD_OFF_COUNT: usize = [ $( FieldOff::$variant ),* ].len();

        /// All [`FieldOff`] variants in index order.
        pub const ALL_FIELD_OFFS: &[FieldOff] = &[ $( FieldOff::$variant ),* ];

        impl FieldOff {
            /// Human-readable field offset name.
            pub const fn name(self) -> &'static str {
                match self {
                    $( FieldOff::$variant => stringify!($variant), )*
                }
            }

            /// Lookup a [`FieldOff`] by exact name.
            pub fn from_name(name: &str) -> Option<Self> {
                match name {
                    $( stringify!($variant) => Some(FieldOff::$variant), )*
                    _ => None,
                }
            }

            /// Default byte offset from the known supported build (`game::SUPPORTED`).
            pub const fn supported_offset(self) -> u32 {
                match self {
                    $( FieldOff::$variant => $default as u32, )*
                }
            }
        }
    };
}

field_off_enum! {
    CARRY_LIMIT_1 = g::inventory::CARRY_LIMITS[0],
    CARRY_LIMIT_2 = g::inventory::CARRY_LIMITS[1],
    CARRY_LIMIT_3 = g::inventory::CARRY_LIMITS[2],
    CARRY_DEFAULT_1 = g::inventory::CARRY_DEFAULTS[0],
    CARRY_DEFAULT_2 = g::inventory::CARRY_DEFAULTS[1],
    CARRY_MAX_2 = g::inventory::CARRY_MAXIMA[0],
    CARRY_MAX_3 = g::inventory::CARRY_MAXIMA[1],
    WEAPON_INFO_WEAPON = g::WEAPON_INFO_WEAPON,
    WEAPON_INFO_DATA = g::WEAPON_INFO_DATA,
    WEAPON_DATA_CARRY_KIND = g::WEAPON_DATA_CARRY_KIND,
    TLS_SCRIPT_CONTEXT = g::TLS_SCRIPT_CONTEXT,
    VT_SET_POSITION = g::VT_SET_POSITION,
    VT_SET_HEADING = g::VT_SET_HEADING,
    VT_STORE_RELEASE_SLOT = g::VT_STORE_RELEASE_SLOT,
    VT_SET_VARIABLE = g::movie_view::VT_SET_VARIABLE,
    VT_GET_VARIABLE = g::movie_view::VT_GET_VARIABLE,
    VT_INVOKE = g::movie_view::VT_INVOKE,
}

/// Resolved per-build table placed in `.viper` by `viper-patch` and read by `viper-rt`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GameTable {
    pub magic: u64,
    pub version: u32,
    pub capabilities: u32,
    pub timestamp: u32,
    pub size_of_image: u32,
    pub code_start: u32,
    pub code_end: u32,
    pub pdata_rva: u32,
    pub pdata_entries: u32,
    pub syms: [u32; SYM_COUNT],
    pub optional_imports: [u32; OPT_IMPORT_COUNT],
    pub field_offsets: [u32; FIELD_OFF_COUNT],
}

impl GameTable {
    /// An empty, unpopulated table with valid magic and version.
    pub const fn empty() -> Self {
        Self {
            magic: GAME_TABLE_MAGIC,
            version: GAME_TABLE_VERSION,
            capabilities: 0,
            timestamp: 0,
            size_of_image: 0,
            code_start: 0,
            code_end: 0,
            pdata_rva: 0,
            pdata_entries: 0,
            syms: [0; SYM_COUNT],
            optional_imports: [0; OPT_IMPORT_COUNT],
            field_offsets: [0; FIELD_OFF_COUNT],
        }
    }

    /// The golden table populated with every known value for `game::SUPPORTED`.
    pub const fn for_supported() -> Self {
        let mut t = Self::empty();
        t.capabilities = subsystem::ALL;
        t.timestamp = g::TIMESTAMP;
        t.size_of_image = g::SIZE_OF_IMAGE;
        t.code_start = g::CODE_START;
        t.code_end = g::CODE_END;
        t.pdata_rva = g::EXCEPTION_TABLE.rva;
        t.pdata_entries = g::EXCEPTION_TABLE_ENTRIES;
        let mut i = 0;
        while i < SYM_COUNT {
            t.syms[i] = ALL_SYMS[i].supported_rva();
            i += 1;
        }
        let mut k = 0;
        while k < OPT_IMPORT_COUNT {
            t.optional_imports[k] = g::OPTIONAL_IMPORTS[k].rva;
            k += 1;
        }
        let mut f = 0;
        while f < FIELD_OFF_COUNT {
            t.field_offsets[f] = ALL_FIELD_OFFS[f].supported_offset();
            f += 1;
        }
        t
    }

    /// Whether the magic and version match this runtime's expectations.
    pub const fn is_valid(&self) -> bool {
        self.magic == GAME_TABLE_MAGIC && self.version == GAME_TABLE_VERSION
    }

    /// Whether every bit in `mask` is present in `capabilities`.
    pub const fn has_capability(&self, mask: u32) -> bool {
        (self.capabilities & mask) == mask
    }

    /// Resolved RVA for `sym`, or `None` if unresolved (`0`).
    pub const fn sym(&self, sym: Sym) -> Option<u32> {
        let r = self.syms[sym as usize];
        if r != 0 { Some(r) } else { None }
    }

    /// Resolved IAT slot RVA for optional import `imp`, or `None` if absent (`0`).
    pub const fn opt_import(&self, imp: OptImp) -> Option<u32> {
        let r = self.optional_imports[imp as usize];
        if r != 0 { Some(r) } else { None }
    }

    /// Resolved struct/vtable byte offset for `field`, or its supported-build default if `0`.
    pub const fn field_offset(&self, field: FieldOff) -> usize {
        let v = self.field_offsets[field as usize];
        if v != 0 { v as usize } else { field.supported_offset() as usize }
    }
}

/// Byte size of [`GameTable`].
pub const GAME_TABLE_SIZE: usize = core::mem::size_of::<GameTable>();

const _: () = {
    assert!(GAME_TABLE_SIZE % 8 == 0 || GAME_TABLE_SIZE % 4 == 0);
    assert!(OPT_IMPORT_COUNT == g::OPTIONAL_IMPORTS.len());
};
