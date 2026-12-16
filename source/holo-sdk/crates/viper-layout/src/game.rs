//! Xbox Series `game_scarlett_master.exe` 1.0.2.1: the addresses, signatures and struct offsets
//! VIper uses.
//!
//! Every function or data reference is a [`Site`]: an RVA plus the first bytes expected there. Data
//! globals are pinned through an instruction that references them (`*_READ` sites), so a different
//! build is caught even when only data moved.
//!
//! Behaviour that still needs confirming in the game (as opposed to in the binary) is noted on
//! the entries concerned; see also `docs/architecture.md`.

use crate::{Build, Command, Hook, HookKind, ImportSlot, Site, VtableSlot};

macro_rules! site {
    ($(#[$m:meta])* $name:ident, $rva:literal, [$($b:literal)*]) => {
        $(#[$m])*
        pub const $name: Site = Site { name: stringify!($name), rva: $rva, bytes: &[$($b),*] };
    };
}

pub const TIMESTAMP: u32 = 0x6AF7_83D4;
pub const SIZE_OF_IMAGE: u32 = 0x0B06_D000;
pub const PREFERRED_BASE: u64 = 0x1_4000_0000;

// =================================================================================================
// The cheat-input handler (where VIper runs trainer actions) and the keyboard
// =================================================================================================

site!(
    /// `void Cheat_ProcessPadInput(void)`: the game's cheat-input handler. It turns newly pressed pad
    /// buttons into cheat-sequence characters; the game runs it as a job each time it handles input.
    /// VIper hooks it to run trainer actions: [`INPUT_DISPATCH`] detours its prologue
    /// (`push rsi; push rdi; push rbx; sub rsp, 0x30`, 7 position-independent bytes), so the
    /// runtime's hook entry runs first and the handler then runs unchanged.
    ///
    /// **To confirm in the game:** which thread runs this job. The effects the handler triggers are
    /// deferred to the main thread, which suggests a worker thread; the runtime therefore runs
    /// actions only on the thread it first saw (see `viper::runtime`).
    CHEAT_PROCESS_PAD_INPUT, 0x01BA_E8B0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x8b 0x35 0x93 0x56 0xe0 0x08 0xb1 0x01 0x83 0xce 0x08 0xe8 0x49 0xea 0x40 0x03]);

site!(
    /// In `ScaleformStore_CreateStreamedMovie` (the store's loader for a streamed movie, formatted as
    /// `memory:$<ptr>,<len>,0:str:%05d(%d)`): `call GFxLoaderImpl_CreateMovieByUrl`
    /// ([`GFX_CREATE_MOVIE`]). Every streamed UI movie is created here, the first during boot,
    /// long before the cheat-input handler first runs.
    STREAMED_MOVIE_CREATE_CALL, 0x0403_3C89, [0xe8 0xa2 0x60 0xa6 0x01 0x48 0x89 0xf1 0x48 0x89 0xc2 0x48 0x83 0xc1 0x08 0xe8]);

/// Where the patcher registers mods early (see [`crate::EARLY_EXPORT`]): before the first UI movie,
/// so a mod that changes how the UI loads (the K&M keycap icons) is in before any movie loads.
pub const EARLY_DISPATCH: Hook = Hook {
    site: STREAMED_MOVIE_CREATE_CALL,
    kind: HookKind::Branch,
};

/// The hook the patcher installs.
pub const INPUT_DISPATCH: Hook = Hook {
    site: CHEAT_PROCESS_PAD_INPUT,
    kind: HookKind::Prologue { len: 7 },
};

site!(
    /// In `Keyboard_GetInputSource`: `mov ecx, [rip+X]; lea r9, [rip+Y]`, X = [`KEYBOARD_CURRENT`],
    /// Y = [`KEYBOARD_STATE`].
    KEYBOARD_STATE_READ, 0x0523_99C1, [0x8b 0x0d 0x21 0x81 0x87 0x04 0x4c 0x8d 0x0d 0x1a 0x7e 0x87 0x04]);
/// The keyboard table: two 256-byte buffers indexed by Windows virtual-key code; `0x80` = down.
/// The game's keyboard update fills the inactive buffer from GameInput readings, then flips
/// [`KEYBOARD_CURRENT`]. Left/right modifier keys appear under their own codes (`VK_LSHIFT`...).
///
/// **To confirm in the game:** that the platform delivers GameInput keyboard readings (otherwise the
/// table stays zero and no hotkey fires).
pub const KEYBOARD_STATE: u32 = 0x09AB_17E8;
/// u32 index (0/1) of the current buffer in [`KEYBOARD_STATE`].
pub const KEYBOARD_CURRENT: u32 = 0x09AB_1AE8;
pub const KEYBOARD_BUFFER: usize = 256;
pub const KEY_DOWN: u8 = 0x80;

/// The game's four pad devices (static data, constructed in a row by the input init at
/// `0x0439_E64A..0x0439_E67D`), [`PAD_DEVICE_STRIDE`] apart. Each one's update (vtable slot 2,
/// `0x007A_4150`) takes the pad's reading from the platform (GameInput, whatever the runtime puts
/// behind it) and writes it here before any control action is computed, so these fields read the
/// same while a control-action disable is in force.
pub const PAD_DEVICES: u32 = 0x09AB_1CE0;
pub const PAD_DEVICE_COUNT: usize = 4;
pub const PAD_DEVICE_STRIDE: usize = 0x4B0;
/// The device class's vtable (written by its constructor `0x05B1_5FE0`); a check that the address
/// really holds a pad device.
pub const PAD_DEVICE_VTABLE: u32 = 0x065F_1CC0;
/// u8: 1 while a pad is connected (`[rsi+0x28]` in the update).
pub const PAD_DEVICE_CONNECTED: usize = 0x28;
/// f32 x4: left x, -left y, right x, -right y (`[rsi+0x498]`, the reading's sticks, y negated).
pub const PAD_DEVICE_STICKS: usize = 0x498;
/// u32: buttons down, bit = the game's button index ([`PAD_DEVICE_BUTTON_BITS`]); written by
/// `0x0439_EEB0` (`or/and [rcx+0x4A8], 1 << index`).
pub const PAD_DEVICE_BUTTONS: usize = 0x4A8;
/// `(game button index, GameInputGamepadButtons bit)`, as the update maps them (`0x007A_4327..`).
pub const PAD_DEVICE_BUTTON_BITS: [(u8, u32); 14] = [
    (2, 0x0400),  // left shoulder
    (3, 0x0800),  // right shoulder
    (4, 0x0020),  // Y
    (5, 0x0008),  // B
    (6, 0x0004),  // A
    (7, 0x0010),  // X
    (8, 0x0002),  // view
    (9, 0x1000),  // left stick
    (10, 0x2000), // right stick
    (11, 0x0001), // menu
    (12, 0x0040), // up
    (13, 0x0200), // right
    (14, 0x0080), // down
    (15, 0x0100), // left
];

// The player's control actions (what `DISABLE_CONTROL_ACTION` and the control queries act on).

site!(
    /// `CControl* Controls_OfPad0(u32 = 0)`: the control object of pad 0, the player's: the local
    /// player ped's controls, or the default object when there is no player yet
    /// (`DISABLE_CONTROL_ACTION` for pad 0 goes through it).
    PLAYER_CONTROLS, 0x00A3_35F0, [0x48 0x83 0xec 0x28 0x89 0xca 0x48 0x8b 0x0d 0x3b 0x38 0x12 0x0a]);
site!(
    /// `void Controls_DisableAllFor(CControl*, u32 ms, u32 sources)`: disables every control action
    /// of the object (the same per-action disable `DISABLE_CONTROL_ACTION` makes, for each action
    /// in the object's action array) and keeps a deadline `now + ms` at `+0x381C` (the later of the
    /// old and new). The game's own scripted "block the player's controls for a while" uses it.
    CONTROLS_DISABLE_ALL_FOR, 0x0223_3910, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x83 0xb9 0x1c 0x38 0x00 0x00 0x00]);
/// u32: the disable-source mask the game passes to [`CONTROLS_DISABLE_ALL_FOR`] (`0xFFFFFFFF` in
/// the file: every source).
pub const CONTROL_DISABLE_SOURCES: u32 = 0x0A9B_3F54;
/// The control object's action map: a hash table from a control action's name hash to its
/// action (`Controls_FindAction` 0x00B1_B050 looks names up here; an unknown name finds nothing,
/// so disabling it does nothing).
pub mod control_map {
    /// The map inside the control object.
    pub const OF_CONTROLS: usize = 0x2C0;
    /// u32: number of 16-slot groups (a power of two).
    pub const GROUPS: usize = 0x30;
    /// Pointer to the groups.
    pub const GROUP_PTR: usize = 0x38;
    /// One group: 16 control bytes (`hash & 0x7F` in a used slot, the top bit set in a free one),
    /// then 16 slots of 8 bytes.
    pub const GROUP_STRIDE: usize = 144;
    pub const SLOTS: usize = 16;
    pub const SLOT_START: usize = 16;
    pub const SLOT_LEN: usize = 8;
    /// u32 in a slot: the action's name hash (joaat).
    pub const SLOT_HASH: usize = 0;
    /// u32: number of actions in the action array (352 bytes each).
    pub const ACTION_COUNT: usize = 0x44;
}

// =================================================================================================
// Local player, entities, pools
// =================================================================================================

site!(
    /// `FindPlayerPed`: `mov rax, [rip+X]` where X ([`LOCAL_PLAYER_PED`]) holds the local `CPed*`.
    FIND_PLAYER_PED, 0x004B_0330, [0x84 0xc9 0x75 0x08 0x48 0x8b 0x05 0xfd 0x6a 0x6a 0x0a 0xc3]);
pub const LOCAL_PLAYER_PED: u32 = 0x0AB5_6E38;

site!(
    /// `CPed* PedFromEntityId(u32)`: reads the ped pool object pointer ([`PED_POOL`]).
    PED_FROM_ID, 0x0082_65C0, [0x48 0x8b 0x15 0x51 0x03 0x39 0x0a 0x89 0xc8 0x25 0xff 0xff 0x01 0x00 0x0f 0xaf 0x42 0x08 0x48 0x03 0x02 0xc3]);
pub const PED_POOL: u32 = 0x0ABB_6918;

site!(
    /// `CVehicle* VehicleFromEntityId(u32)`: generation-checked lookup in the vehicle pool
    /// ([`VEHICLE_POOL`]).
    VEHICLE_FROM_ID, 0x00BC_0170, [0x81 0xf9 0xff 0xff 0x01 0x00 0x75 0x03 0x31 0xc0 0xc3 0x48 0x8b 0x15 0x46 0xe7 0xff 0x09]);
pub const VEHICLE_POOL: u32 = 0x0ABB_E8C8;

site!(
    /// `u64 VehicleModels_HashAt(u32 n)`, the model hash of the n-th vehicle model:
    /// `mov rdx, [rip+X]` where X ([`VEHICLE_MODEL_POOL`]) holds the vehicle model pool.
    VEHICLE_MODEL_HASH_AT, 0x04AA_C670, [0x56 0x57 0x48 0x8b 0x15 0xc7 0xd5 0xa0 0x05 0x31 0xc0 0x39 0x4a 0x10 0x76 0x7a 0x44 0x8b 0x42 0x0c 0x45 0x85 0xc0 0x74]);
/// The pool of every vehicle model the game defines, loaded or not (the [`pool`] layout; each slot
/// is a vehicle model info, which is also its archetype).
pub const VEHICLE_MODEL_POOL: u32 = 0x0A4B_9C40;

/// Vehicle model info (an archetype; see [`archetype`] for the hash and type).
pub mod vehicle_model {
    /// u32 text label of the display name (`gameName`), as shown when entering the vehicle.
    pub const NAME_LABEL: usize = 0x118;
    /// u32 text label of the manufacturer (`vehicleMakeName`).
    pub const MAKE_LABEL: usize = 0x11C;
}

site!(
    /// `const char* Text_GetString(u32 label, bool emptyIfMissing)`: the UTF-8 text for a label in
    /// the player's language, from the loaded text blocks. Takes its own lock; copy the result at
    /// once (a block can unload).
    TEXT_GET_STRING, 0x010F_BF80, [0x48 0x83 0xec 0x28 0x41 0x89 0xd0 0x89 0xca 0x48 0x8d 0x4c 0x24 0x20 0x48 0xb8 0x00 0x00 0x00 0x00 0xff 0xff 0xff 0xff]);

// =================================================================================================
// The game's UI (Scaleform): showing a mod's own movie, drawn by the game's UI pass
// =================================================================================================

/// The Scaleform movie store object (a game global). Checked at run time through its vtable.
pub const SCALEFORM_STORE: u32 = 0x0AB4_2F70;
pub const SCALEFORM_STORE_VTABLE: u32 = 0x0656_89A0;
pub mod scaleform_store {
    /// `u32` index base of the store's slots in the streaming module table.
    pub const MODULE_BASE: usize = 8;
    /// The movie loader (`*(store + LOADER)`): loader impl at +8, its flags at +24.
    pub const LOADER: usize = 184;
    pub const LOADER_IMPL: usize = 8;
    pub const LOADER_FLAGS: usize = 24;
    /// In a store entry: the MovieDef.
    pub const ENTRY_MOVIE_DEF: usize = 8;
    /// Slot index bits of a slot id.
    pub const SLOT_INDEX_MASK: u32 = 0x3F_FFFF;
    /// `u32` head of the slot pool's free list ([`FREE_HEAD_EMPTY`] when every slot is taken; the
    /// slot add then stops the game with a breakpoint). The pool has about a hundred slots and the
    /// game itself keeps most of them.
    pub const FREE_HEAD: usize = 0x58;
    pub const FREE_HEAD_EMPTY: u32 = 0xFFFF_FFFE;
    /// A movie reference's request word with these bits set reads as "loaded" without streaming.
    pub const REQUEST_LOADED: u32 = 0x5000_0000;
}
site!(
    /// `MovieDef* GFxLoaderImpl_CreateMovieByUrl(LoaderImpl*, u32 flags, const char* url)`; accepts
    /// `memory:$<ptr>,<len>,0:<name>` URLs (uncompressed SWF/GFX).
    GFX_CREATE_MOVIE, 0x05A9_9D30, [0x4d 0x85 0xc0 0x74 0x1d 0x41 0x80 0x38 0x00 0x74 0x17 0x48 0x85 0xc9 0x74 0x12 0x89 0xd0 0x4c 0x89 0xc2 0x0d 0x01 0x00]);
site!(
    /// `char* MemoryUrl_Format(char* out, u32 outSize, const void* data, i32 len, u8 flag, const char* name)`:
    /// formats `memory:$%p,%d,%d:%s` the way the game's movie store does (flag 0).
    MEMORY_URL, 0x014E_7EB0, [0x41 0x57 0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x38 0x4c 0x8b 0xbc 0x24 0x98 0x00 0x00 0x00 0x40 0x8a 0xac 0x24]);
site!(
    /// `u32* ScaleformStore_AddSlot(store, u32* outSlot, u32 nameHash, u64 0)` (store vtable slot 28).
    SCALEFORM_STORE_ADD_SLOT, 0x0198_D1D0, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x4c 0x89 0xce 0x48 0x89 0xd7 0x48 0x89 0xcb 0xe8 0x2b 0x00 0x00 0x00 0x8b 0x17 0x48]);
site!(
    /// `Entry* ScaleformStore_GetEntry(store, u32 slot)`.
    SCALEFORM_STORE_ENTRY, 0x0003_B530, [0x81 0xe2 0xff 0xff 0x3f 0x00 0x41 0xb8 0xff 0xff 0xff 0xff 0x48 0x8b 0x41 0x60 0x81 0xfa 0xff 0xff 0x3f 0x00 0x44 0x0f]);
site!(
    /// `u32 atHash32_NsRegister(u32 namespace, const char*)`; movie names use namespace 1.
    HASH32_NS, 0x04FC_1290, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x68 0xc5 0xf9 0x7f 0x74 0x24 0x50 0x49 0x89]);
site!(
    /// `void* GameAlloc(usize size)` (16-aligned; free with [`GAME_FREE`]).
    GAME_ALLOC, 0x04F9_7130, [0xba 0x10 0x00 0x00 0x00 0xe9 0x36 0x50 0xe0 0xff]);
site!(
    /// `View* SfMovieView_ctor(View* mem, const RefPair* {MovieRef*, 0}, const ViewParams*)`.
    SF_MOVIE_VIEW_CTOR, 0x0059_D520, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x48 0x8d 0x05 0xd2 0xb3 0xfc 0x05 0x48 0xc7 0x41 0x08 0xff 0xff 0xff 0xff 0xc7 0x41]);
site!(
    /// `MovieMgr* SfMovieMgr_Get()`: `mov rax, [rip+X]; ret`, X = [`MOVIE_MGR`]: the manager that
    /// makes views of the game's own movies (streamed in by name hash).
    MOVIE_MGR_READ, 0x0059_D4A0, [0x48 0x8b 0x05 0x01 0xd7 0x3f 0x09 0xc3]);
pub const MOVIE_MGR: u32 = 0x0999_ABA8;
site!(
    /// `View* SfMovieMgr_CreateView(mgr, const ViewParams*)`: a new view of the movie whose name
    /// hash is in the request (see [`movie_view`]); the movie is requested from the store and
    /// streamed in, and the view reaches [`movie_view::STATE_READY`] once it has run its first frame.
    MOVIE_VIEW_REQUEST, 0x0059_D4B0, [0x56 0x57 0x48 0x83 0xec 0x38 0x48 0x89 0xd7 0x48 0x8d 0x54 0x24 0x28 0x49 0x89 0xf8 0xe8 0x7a 0x08 0x00 0x00 0xb9 0x00]);
site!(
    /// `void GFxValue_ReleaseManaged(Value*, data)`: drops the reference a managed value (type bit
    /// [`movie_view::VALUE_MANAGED`]) holds, as the game does after reading a variable.
    GFX_VALUE_RELEASE, 0x00EA_EC00, [0x56 0x57 0x48 0x83 0xec 0x28 0xb8 0x8f 0x00 0x00 0x00 0x23 0x41 0x18 0x44 0x8d 0x40 0xf8 0x41 0x83 0xf8 0x03 0x0f 0x83]);
/// The AS3 movie root class (`*(movie + ROOT)`) and the slots VIper calls on it.
pub const AS3_ROOT_VTABLE: u32 = 0x0663_E450;
pub const AS3_ROOT_SET_VARIABLE: u32 = 0x01BE_5200;
pub const AS3_ROOT_GET_VARIABLE: u32 = 0x0124_A7B0;
pub const AS3_ROOT_INVOKE: u32 = 0x045F_7ED0;
/// The movie view class: slot 0 is its deleting destructor `(view, 1)`.
pub const MOVIE_VIEW_VTABLE: u32 = 0x0656_8900;
pub const MOVIE_VIEW_DELETE: u32 = 0x0403_9580;
/// The movie store's slot 29: `void ReleaseSlot(store, u32 slot)` (drops the movie definition).
pub const VT_STORE_RELEASE_SLOT: u32 = 29 * 8;
pub const SCALEFORM_STORE_RELEASE_SLOT: u32 = 0x0403_3A30;
pub mod movie_view {
    pub const SIZE: usize = 4352;
    /// `u32` state: 1 once the movie has run its first frame (ActionScript calls only then).
    pub const STATE: usize = 208;
    pub const STATE_READY: u32 = 1;
    /// `*(*(view + MOVIE) + ROOT)` is the ActionScript root object.
    pub const MOVIE: usize = 192;
    pub const ROOT: usize = 24;
    /// The root's vtable slot of `bool Invoke(root, const char* path, Value* result, const Value* args, u32 n)`.
    pub const VT_INVOKE: usize = 456;
    /// View request: float pos[4], size[2], scaled size[2], u32 hash, flags, 0, 1, 1. The game
    /// fills both sizes with its UI resolution and sets [`PARAMS_FLAG_SIZED`] when it is not zero
    /// (`0x530e0b7`); a view asked for at size 0 is advanced but covers no pixels.
    pub const PARAMS_SIZE: usize = 52;
    pub const PARAMS_POS: usize = 0;
    pub const PARAMS_EXTENT: usize = 16;
    pub const PARAMS_SCALED_EXTENT: usize = 24;
    pub const PARAMS_HASH: usize = 32;
    pub const PARAMS_FLAGS_AT: usize = 36;
    pub const PARAMS_FLAGS: u32 = 6;
    pub const PARAMS_FLAG_SIZED: u32 = 0x80;
    /// `f32 [2]`: the size a view was asked for (the request's `size`). Every view the game
    /// makes holds its UI resolution here (3840 x 2160 on the Series X path).
    pub const EXTENT: usize = 0xa0;
    /// GFx value: two all-ones qwords, object interface (0), u32 type, data.
    pub const VALUE_SIZE: usize = 48;
    pub const VALUE_NULL: u32 = 1;
    pub const VALUE_BOOL: u32 = 2;
    pub const VALUE_INT: u32 = 3;
    pub const VALUE_STRING: u32 = 6;
    pub const VALUE_UNDEFINED: u32 = 0;
    pub const VALUE_UINT: u32 = 4;
    pub const VALUE_NUMBER: u32 = 5;
    /// Type bit of a value that holds a reference (release it with [`super::GFX_VALUE_RELEASE`]);
    /// a managed string's data is a node whose first field is the text.
    pub const VALUE_MANAGED: u32 = 0x40;
    pub const VALUE_TYPE_MASK: u32 = 0x3F;
    /// The root's vtable slots of `bool SetVariable(root, const char* path, const Value*, u32 1)` and
    /// `bool GetVariable(root, Value* out, const char* path)`.
    pub const VT_SET_VARIABLE: usize = 392;
    pub const VT_GET_VARIABLE: usize = 400;
    /// `{movie reference*, control}`: the reference's first `u32` is the movie's name hash.
    pub const REFERENCE: usize = 0xB0;
}
site!(
    /// `void UIScene_ctor(Scene* mem, ctx, const u32* id, u8 kind)`; kind 2 = drawn by the layer passes.
    UI_SCENE_CTOR, 0x01CB_FCD0, [0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x38 0x48 0x8d 0x05 0xf0 0xf8 0x64 0x04 0x48 0xc7 0x41 0x08 0xff 0xff 0xff 0xff]);
site!(
    /// `bool UISceneMgr_AddScene(mgr, scene)`: appended scenes are advanced and drawn every frame.
    UI_SCENE_ADD, 0x01B1_7990, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x58 0xc5 0xf9 0x7f 0x74 0x24 0x40 0x48 0x8d]);
site!(
    /// `Scene* UISceneMgr_FindSceneById(mgr, u32 id)`: `mgr + UI_SCENE_MGR_NONE` if there's none.
    UI_SCENE_FIND, 0x05A3_5620, [0x56 0x57 0x48 0x83 0xec 0x28 0x48 0x89 0xcf 0x8b 0x49 0x08 0x41 0x89 0xd0 0x48 0x8b 0x77 0x10 0x48 0x89 0xf2 0xe8 0xe5]);
site!(
    /// `void UIScene_SetMovieView(scene, view)` (under the scene's lock).
    UI_SCENE_SET_VIEW, 0x0059_CAB0, [0x56 0x57 0x48 0x83 0xec 0x28 0x48 0x89 0x91 0x28 0x13 0x00 0x00 0x48 0x85 0xd2 0x74 0x3d 0x48 0x8b 0x41 0x08 0x48 0x83]);
site!(
    /// `void UISceneMgr_DestroySceneById(u32 id)`: `mov rsi, [rip+X]` where X ([`UI_SCENE_MGR`]) holds
    /// the UI scene manager.
    UI_SCENE_DESTROY, 0x0404_2C90, [0x56 0x48 0x83 0xec 0x30 0x48 0x8b 0x35 0x04 0x7f 0x95 0x05 0x48 0x85 0xf6 0x75 0x06]);
pub const UI_SCENE_MGR: u32 = 0x0999_ABA0;
site!(
    /// `SfMovieComponent* SfMovieComponent_ctor(comp)`: a 208-byte movie component, the thing the
    /// game actually draws. A UI scene only advances and captures its view; each frame the game
    /// draws, in order, the components registered with [`MOVIE_DRAW_REGISTER`].
    MOVIE_COMPONENT_CTOR, 0x019C_36E0, [0x56 0x57 0x48 0x83 0xec 0x28 0x48 0x89 0xce 0xe8 0xe2 0x00 0x00 0x00 0x48 0x8d 0x05 0xab 0x18 0x7f 0x04 0x48 0x8d 0x0d]);
site!(
    /// `void SfMovieDraw_Register(comp, u8 0)`: adds a movie component to the draw list (takes the
    /// list's lock itself).
    MOVIE_DRAW_REGISTER, 0x0102_D7C0, [0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x38 0x48 0x89 0xce 0x48 0x8d 0x0d 0xb5 0x9e 0x4c 0x06 0x89 0xd3 0xe8 0x66 0x73]);
site!(
    /// `void SfMovieDraw_Unregister(comp)`.
    MOVIE_DRAW_UNREGISTER, 0x0102_D8E0, [0x56 0x57 0x48 0x83 0xec 0x28 0x48 0x89 0xce 0x48 0x8d 0x0d 0x98 0x9d 0x4c 0x06 0xe8 0x4b 0x72 0xfd 0xfe 0x8b 0x3d 0xb1]);
/// The draw list: `{u32 capacity, u32 count, Component** items}` (sorted by order), and its lock
/// (both pinned by [`MOVIE_DRAW_UNREGISTER`]: `lea rcx, [rip+lock]`, then the count read).
pub const DRAW_LIST_LOCK: u32 = 0x074F_7688;
pub const DRAW_LIST: u32 = 0x074F_76A8;
/// The game's movie component class (pinned by [`MOVIE_COMPONENT_CTOR`]'s `lea rax, [rip+X]`).
pub const MOVIE_COMPONENT_VTABLE: u32 = 0x061B_4FA0;
pub mod movie_component {
    pub const SIZE: usize = 208;
    /// `i32` draw order: the list is drawn in ascending order; the game's menus stay below about
    /// 1 000 012. The sort subtracts orders, so keep it well below 2^31.
    pub const ORDER: usize = 88;
    pub const ORDER_ON_TOP: i32 = 0x4000_0000;
    /// `char*`: the component's name in the game's UI data ("hud", "minimap", ...).
    pub const NAME: usize = 184;
    /// `u8`: the flag the game registers the component with (see [`super::MOVIE_DRAW_REGISTER`]).
    pub const REGISTER_FLAG: usize = 205;
    /// The movie view it draws, and its controller (none).
    pub const VIEW: usize = 120;
    pub const CTRL: usize = 128;
    /// `u32` mode (2, as the game's), then three flag bytes that stay 0 (+207 set would draw a
    /// different capture).
    pub const MODE: usize = 200;
    pub const MODE_VALUE: u32 = 2;
    pub const FLAGS: usize = 205;
}
site!(
    /// `void Lock_Enter(lock)`: a recursive lock; the UI scene manager's is at `mgr + MGR_LOCK`,
    /// held by the game while it queues scenes.
    LOCK_ENTER, 0x0000_4B40, [0x41 0x57 0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x28 0x8b 0x69 0x1c 0x48 0x8b 0x19 0x65 0x48 0x8b 0x04 0x25 0x58]);
site!(
    /// `void Lock_Leave(lock)`.
    LOCK_LEAVE, 0x04D9_DAB0, [0x48 0x8b 0x01 0xff 0x49 0x10 0x75 0x2a 0x49 0xb8 0x00 0x00 0x00 0x00 0xff 0xff 0xff 0xff 0x44 0x8d 0x48 0xff 0x48 0x89]);
pub mod ui_scene {
    pub const SIZE: usize = 4944;
    /// In the manager: the context `UIScene_ctor` takes, and the "no such scene" sentinel offset.
    pub const MGR_CTX: usize = 5112;
    pub const MGR_NONE: usize = 168;
    /// The manager's lock (see [`super::LOCK_ENTER`]).
    pub const MGR_LOCK: usize = 0x1420;
    /// In the manager: `u32` scene count and the scene pointer array (in draw order), and how many
    /// of them, at the front, are kind 1.
    pub const MGR_SCENE_COUNT: usize = 0x1c;
    pub const MGR_SCENES: usize = 0x20;
    pub const MGR_KIND1_COUNT: usize = 0x1414;
    /// `u32` layer. A UI pass ticks only the scenes whose layer is its own: kind-2 scenes are
    /// ticked by the passes of layers 0, 8, 9 and 10 (`0x56a8970`), kind-1 scenes by passes whose
    /// layer is data.
    pub const LAYER: usize = 4900;
    /// The movie view `UIScene_SetMovieView` stores.
    pub const VIEW: usize = 0x1328;
    pub const KIND_LAYERED: u8 = 2;
    /// The layer the game's own kind-2 overlays use last in its pass order (0, 9, 8, 10); no
    /// kind-2 scene of the game is on layer 0.
    pub const LAYER_OVERLAY: u32 = 10;
    /// Scene vtable slots of its recursive lock.
    pub const VT_LOCK: usize = 8;
    pub const VT_UNLOCK: usize = 16;
}

site!(
    /// In `ObjectPool_RegisterType`: `mov rax, [rip+X]`, X ([`OBJECT_POOL`]) holds the object (prop)
    /// pool.
    OBJECT_POOL_READ, 0x01D3_2E49, [0x48 0x8b 0x05 0x98 0xb4 0xe8 0x08]);
/// The object pool: props, doors, pickups' objects, thrown things (the [`pool`] layout, 272-byte
/// slots). Entity type 4.
pub const OBJECT_POOL: u32 = 0x0ABB_E2E8;
site!(
    /// In `BuildingPool_RegisterType`: `mov rax, [rip+X]`, X ([`BUILDING_POOL`]) holds the building
    /// pool.
    BUILDING_POOL_READ, 0x05AD_7BE9, [0x48 0x8b 0x05 0x48 0x4d 0xf1 0x04]);
/// The building pool: static map pieces (the [`pool`] layout, 224-byte slots). Entity type 1.
pub const BUILDING_POOL: u32 = 0x0A9E_C938;
site!(
    /// In `EntityGuid_Init`: `lea rax, [rip+X]; xor edx, edx; mov r9, [rax+r8*8]`, X
    /// ([`ENTITY_TYPE_POOLS`]) is the pool of each entity type, indexed by [`entity::TYPE`].
    ENTITY_TYPE_POOLS_READ, 0x026E_7057, [0x48 0x8d 0x05 0x62 0x77 0x4d 0x08 0x31 0xd2 0x4e 0x8b 0x0c 0xc0 0x41 0x83 0xe0 0x1f 0x41 0xc1 0xe0 0x11 0x49 0x2b 0x19]);
/// `Pool* [32]`: the pool of each entity type (null while the type has none registered).
pub const ENTITY_TYPE_POOLS: u32 = 0x0ABB_E7C0;
/// Entity types ([`entity::TYPE`]).
pub mod entity_type {
    pub const BUILDING: u8 = 1;
    pub const VEHICLE: u8 = 2;
    pub const PED: u8 = 3;
    pub const OBJECT: u8 = 4;
    /// Types the [`super::ENTITY_TYPE_POOLS`] table can hold.
    pub const COUNT: usize = 32;
}

site!(
    /// `CEntity* ScriptHandle_ToEntity(const Handle16*)`: the inverse of
    /// [`ENTITY_TO_SCRIPT_HANDLE`], as script commands resolve their entity arguments. Looks the
    /// 16-byte handle up (under the handle table's reader lock) and checks the object is a `CEntity`
    /// (`IsA(joaat("CEntity"))`); null for a stale or foreign handle.
    SCRIPT_HANDLE_TO_ENTITY, 0x0035_0170, [0x56 0x48 0x83 0xec 0x20 0xe8 0x56 0x71 0x0e 0x00 0x48 0x85 0xc0 0x74 0x1e 0x48 0x89 0xc6 0x48 0x8b 0x00 0xba 0x14 0x96]);
site!(
    /// `void Entity_GetHealthAndMax(CEntity*, float* health, float* max)`: what the entity-health
    /// script command reads (vehicles: body health; peds: the health attribute; others: their health
    /// component, else the model's).
    ENTITY_HEALTH_AND_MAX, 0x002B_A4E0, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x0f 0xb6 0x41 0x30 0x4c 0x89 0xc6 0x48 0x89 0xd7 0x48 0x89 0xcb 0x83 0xf8 0x02 0x74]);
site!(
    /// `void PhysComp_GetVelocity(comp, float4* out)` (16-aligned; m/s, world axes): what the
    /// entity-velocity script commands read.
    PHYSICS_GET_VELOCITY, 0x04E4_0A00, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x81 0xec 0xf8 0x00 0x00 0x00 0xc5 0xf8 0x29 0xbc 0x24]);
site!(
    /// `PickupComp* (u32 entityId)`: the pickup component of an object (null for other objects).
    PICKUP_COMPONENT, 0x00AD_FB80, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x08 0x00 0x75 0x23 0x81 0xe1 0xff 0xff 0x01 0x00 0x0f 0xaf 0x0d 0x89]);

site!(
    /// `void CEntity::SetPosition(CEntity*, const float4* pos, bool, bool, bool warp)`: the base
    /// entity's position setter (vtable slot [`VT_SET_POSITION`]); peds and most entities use it.
    ENTITY_SET_POSITION, 0x052A_E150, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x58 0x40 0x8a 0xac 0x24 0xc0 0x00 0x00 0x00]);
site!(
    /// `void CVehicle::SetPosition(...)`: the vehicles' override of [`ENTITY_SET_POSITION`] (moves
    /// the vehicle with its occupants and settles its wheels/physics state).
    VEHICLE_SET_POSITION, 0x01A5_7430, [0x56 0x57 0x53 0x48 0x81 0xec 0x90 0x00 0x00 0x00 0x8a 0x9c 0x24 0xd0 0x00 0x00 0x00 0x44 0x88 0x44 0x24 0x30 0x44 0x88]);
site!(
    /// `void CEntity::SetHeading(CEntity*, float radians (xmm1))`: the base entity's heading setter
    /// (vtable slot [`VT_SET_HEADING`]).
    ENTITY_SET_HEADING, 0x01A3_A670, [0x56 0x48 0x83 0xec 0x70 0xc5 0x78 0x29 0x54 0x24 0x60 0xc5 0x78 0x29 0x4c 0x24 0x50 0xc5 0x78 0x29 0x44 0x24 0x40 0xc5]);

/// Entity pool object (peds and vehicles share the layout).
pub mod pool {
    pub const STORAGE: usize = 0x00;
    pub const STRIDE: usize = 0x08;
    pub const CAPACITY: usize = 0x0C;
    /// Pointer to `u32 flags[capacity]`; bits 17..26 are the slot generation.
    pub const FLAGS: usize = 0x28;
    /// A slot is live when `(live_mask & !flags[i]) == 0`.
    pub const LIVE_MASK: usize = 0x30;
    /// The generation bits of a slot's flags.
    pub const GENERATION_MASK: u32 = 0x07FE_0000;
}

/// Entity facade (`CEntity`, shared by peds and vehicles).
pub mod entity {
    /// Archetype pointer.
    pub const ARCHETYPE: usize = 0x20;
    /// Matrix rows (float4 each).
    pub const RIGHT: usize = 0x40;
    pub const FORWARD: usize = 0x50;
    pub const UP: usize = 0x60;
    /// Packed position: `f32 xRem, f32 yRem, f32 z, i16 cellX, i16 cellY`; world = rem + CELL * cell.
    pub const POSITION: usize = 0x70;
    pub const POSITION_CELL: f32 = 32.0;
    /// ECS entity id (bits 0..16 slot, 17..21 type).
    pub const ID: usize = 0x9C;
    /// `u8` entity type ([`super::entity_type`]).
    pub const TYPE: usize = 0x30;
    /// Physics instance pointer (`phInst*`), set by the world entity manager after registration.
    pub const PHYSICS_INST: usize = 0x38;
    /// World/scene slot (`u32`): `(slot & 0xFFFE) == 0x7FFE` means not yet in the world.
    pub const WORLD_SLOT: usize = 0xA4;
}

/// Model archetypes.
pub mod archetype {
    /// The 64-bit model hash.
    pub const MODEL_HASH: usize = 0x60;
    /// Model type in the low 3 bits.
    pub const MODEL_TYPE: usize = 153;
    pub const MODEL_TYPE_MASK: u8 = 7;
    pub const TYPE_VEHICLE: u8 = 5;
    pub const TYPE_PED: u8 = 6;
    /// Model id meaning "none" (low 22 bits).
    pub const INVALID_MODEL_ID: u32 = 0x3F_FFFF;
}

/// The CPed vtable and the slots called through it (checked by the patcher).
pub const CPED_VTABLE: u32 = 0x062F_7170;
/// `void SetPosition(CEntity*, const float4* worldPos, bool updateWorld, bool updatePhysics, bool warp)`.
pub const VT_SET_POSITION: u32 = 0x178;
pub const CPED_SET_POSITION: u32 = 0x052A_E150;
/// `void SetHeading(CEntity*, float radians)`.
pub const VT_SET_HEADING: u32 = 0x180;
pub const CPED_SET_HEADING: u32 = 0x01A3_A160;

// =================================================================================================
// Models
// =================================================================================================

site!(
    /// `CBaseModelInfo* GetArchetypeFromHashKey(u64 hash, u32* outModelId, bool)`.
    GET_ARCHETYPE_FROM_HASH, 0x000B_F810, [0x56 0x57 0x55 0x53 0x48 0x85 0xc9 0x74 0x4b 0x44 0x8b 0x15 0xb4 0x64 0x61 0x07]);
/// The archetype hash map [`GET_ARCHETYPE_FROM_HASH`] searches (pinned by its
/// `mov r10d, [rip+X]`, X = `ARCHETYPE_MAP + 4`): every model the game defines, loaded or not.
pub const ARCHETYPE_MAP: u32 = 0x076D_5CD0;
pub mod archetype_map {
    /// `u32` bucket count.
    pub const BUCKETS: usize = 0x04;
    /// Buckets start here, [`BUCKET_SIZE`] bytes each (bucket = `hash % BUCKETS`).
    pub const FIRST: usize = 0x08;
    pub const BUCKET_SIZE: usize = 0x58;
    /// In a bucket: `u32` key count, the `u64` model hash array, and the parallel `u32` model id array.
    pub const KEY_COUNT: usize = 0x04;
    pub const KEYS: usize = 0x08;
    pub const VALUES: usize = 0x18;
}
site!(
    /// `bool HasModelLoaded(u32 modelId)`.
    HAS_MODEL_LOADED, 0x04F1_6110, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x28 0x89 0xcd 0x81 0xe5 0xff 0xff 0x3f 0x00]);

// --- Streaming: model requests ---------------------------------------------------------------------

site!(
    /// `void ModelRequest_Request(u16* request, const u32* modelId, const Defaults*, const u32* zero,
    /// u8 flags, u8 1, u8 0, const u8 zero16[16])`: asks the streaming system for a model and
    /// writes a request word ([`model_request`]) that holds it until released. Takes the streaming
    /// lock itself. The script request-model command and the game's vehicle cheat both build one.
    MODEL_REQUEST, 0x007A_0F90, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x38 0x40 0x8a 0xac 0x24 0xb0 0x00 0x00 0x00]);
site!(
    /// In the vehicle cheat's blocking request: `lea r8, [rip+X]`, X = [`MODEL_REQUEST_DEFAULTS`].
    MODEL_REQUEST_DEFAULTS_READ, 0x03B2_5469, [0x4c 0x8d 0x05 0x7c 0x62 0xfc 0x06]);
/// The request defaults every model request passes (a 12-byte game global).
pub const MODEL_REQUEST_DEFAULTS: u32 = 0x0AAE_B6EC;
site!(
    /// `bool ModelRequest_IsLoaded(const u16* request)`: the requested model is in memory.
    MODEL_REQUEST_LOADED, 0x051E_7FF0, [0x56 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0xe8 0xe3 0x00 0x12 0x00 0x84 0xc0 0x74 0x0d 0x48 0x89 0xf1 0x48 0x83 0xc4 0x20]);
site!(
    /// `void ModelRequest_Release(u16* request)`: drops the request (null-safe on an empty word,
    /// which it leaves 0). The model may then be streamed out once nothing else uses it.
    MODEL_REQUEST_RELEASE, 0x052D_56F0, [0x56 0x48 0x83 0xec 0x20 0x0f 0xb7 0x01 0xa9 0xff 0x3f 0x00 0x00 0x75 0x06 0x48 0x83 0xc4 0x20 0x5e 0xc3]);

/// The `u16` request word [`MODEL_REQUEST`] writes.
pub mod model_request {
    /// Request index (0 = none).
    pub const INDEX_MASK: u16 = 0x3FFF;
    /// Set for ped models (they also stream their variation data).
    pub const PED: u16 = 0x4000;
    /// The request was registered with the streaming system.
    pub const REGISTERED: u16 = 0x8000;
    /// The flags the script request-model command passes (the vehicle cheat's blocking load passes 9).
    pub const FLAGS_SCRIPT: u8 = 6;
}

// --- Streaming: named asset stores (animation dictionaries, particle assets) ------------------------

site!(
    /// In the has-anim-dict-loaded script command: `mov rax, [rip+X]`, X = [`CLIP_STORE`] +
    /// [`asset_store::ENTRIES`].
    CLIP_STORE_READ, 0x0446_CCF9, [0x48 0x8b 0x05 0x78 0x01 0x6d 0x06]);
/// The clip dictionary store ("ClipStore"): animation dictionaries, by name hash.
pub const CLIP_STORE: u32 = 0x0AB3_CDF8;
site!(
    /// `lea rax, [rip+X]`, X = [`PTFX_ASSET_STORE`].
    PTFX_ASSET_STORE_READ, 0x00CB_252F, [0x48 0x8d 0x05 0x62 0x84 0xf0 0x06]);
/// The particle asset store ("PtFxAssetStore"), by name hash.
pub const PTFX_ASSET_STORE: u32 = 0x07BB_A998;
site!(
    /// In `TxdStore_FindSlot`: `mov rax, [rip+X]`, X = [`TXD_STORE`] + [`asset_store::ENTRIES`].
    TXD_STORE_READ, 0x002A_F0CD, [0x48 0x8b 0x05 0x34 0x3e 0x89 0x0a]);
/// The texture dictionary store ("TxdStore"), keyed by 64-bit name hashes (entries of
/// [`asset_store::WIDE_ENTRY_SIZE`]: `u64 hash, u32 slot, u32 next`).
pub const TXD_STORE: u32 = 0x0AB4_2E88;
/// Layout of a named asset store.
pub mod asset_store {
    /// `u32` index of the store's first object in the streaming engine (object = base + slot).
    pub const BASE: usize = 0x08;
    /// Name hash map: entries of `{u32 hash, u32 slot, u32 next}`, a `u32` head index per bucket,
    /// and the bucket count. -1 ends a chain.
    pub const ENTRIES: usize = 0x80;
    pub const ENTRY_SIZE: usize = 12;
    pub const WIDE_ENTRY_SIZE: usize = 16;
    pub const BUCKETS: usize = 0x90;
    pub const BUCKET_COUNT: usize = 0x98;
    pub const SLOT_MASK: u32 = 0x3F_FFFF;
}
site!(
    /// `void ClipDict_ResolveAlias(u32* out, u32 hash)`: animation dictionary names can stand for
    /// others; the anim-dict script commands resolve them first.
    CLIP_DICT_ALIAS, 0x0031_1360, [0x56 0x53 0x85 0xd2 0x74 0x67 0x44 0x8b 0x0d 0xb3 0xe0 0x8c 0x07 0x45 0x85 0xc9 0x74 0x5d 0x48 0x8b 0x05 0xaf 0xe0 0x8c]);
site!(
    /// `void Streaming_Request(u32 object, u16 priority /*40*/, u32 flags /*16*/)`: queues a
    /// streaming object (store base + slot), as the script asset requests do.
    STREAMING_REQUEST, 0x0044_A6F0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x44 0x89 0xc6 0x89 0xd7 0x89 0xcb 0xe8 0x9d 0x46 0x95 0x04 0x48 0x89 0xc1 0x89 0xda]);
site!(
    /// `void Streaming_SetFlags(u32 object, u32 flags)`: marks the object required (16 = held by a
    /// script), so it stays in memory.
    STREAMING_SET_FLAGS, 0x000B_86A0, [0x48 0x83 0xec 0x28 0x81 0xe2 0xf1 0x00 0x00 0x00 0x74 0x0f 0x48 0x8d 0x44 0x24 0x24 0x89 0x08 0x48 0x89 0xc1 0xe8 0x85]);
site!(
    /// `void Streaming_ClearFlags(u32 object, u32 flags)`: the release counterpart.
    STREAMING_CLEAR_FLAGS, 0x04F6_6640, [0x48 0x83 0xec 0x28 0x81 0xe2 0xf1 0x00 0x00 0x00 0x74 0x0e 0x89 0x4c 0x24 0x24 0x48 0x8d 0x4c 0x24 0x24 0xe8 0x06 0x00]);
site!(
    /// `bool Streaming_HasLoaded(const u32* object)`.
    STREAMING_HAS_LOADED, 0x04DA_2360, [0x56 0x57 0x48 0x83 0xec 0x28 0x8b 0x31 0xe8 0x33 0xca 0xff 0xff 0x89 0xf1 0x81 0xe1 0xff 0xff 0xff 0x0f 0x81 0xf9 0xff]);
/// The priority and flags the script asset requests pass.
pub const STREAMING_PRIORITY_SCRIPT: u16 = 40;
pub const STREAMING_FLAG_SCRIPT: u32 = 16;

// --- Streaming: focus and collision around a point --------------------------------------------------

site!(
    /// `void Streaming_SetFocusPosAndVel(const float4* pos, const float4* vel)` (both 16-aligned):
    /// the world streams around this point instead of the player until cleared (focus mode 2).
    /// Its first instruction pins [`FOCUS_STATE`].
    FOCUS_SET_POS, 0x0275_FF60, [0xc7 0x05 0xb6 0x6f 0x3f 0x08 0x02 0x00 0x00 0x00 0xc5 0xf8 0x28 0x01 0xc5 0xf8 0x29 0x05 0xba 0x6f 0x3f 0x08 0xc5 0xf8]);
/// The streaming focus: `u32` mode (0 player, 1 entity, 2 position), `u32` entity handle, then the
/// position and velocity (float4 each) at [`FOCUS_POS`] / [`FOCUS_VEL`]. The game sets it too.
pub const FOCUS_STATE: u32 = 0x0AB5_6F20;
pub const FOCUS_POS: usize = 0x10;
pub const FOCUS_VEL: usize = 0x20;
pub const FOCUS_STATE_SIZE: usize = 0x30;
site!(
    /// `void Streaming_ClearFocus()`: streaming follows the player again (focus mode 0).
    FOCUS_CLEAR, 0x0588_5500, [0xc7 0x05 0x16 0x1a 0x2d 0x05 0x00 0x00 0x00 0x00 0xc3]);
site!(
    /// `void RequestCollisionAt(const float4* pos)` (16-aligned): the request-collision-at-coord
    /// script command; a one-shot request the collision streaming consumes on its next update.
    COLLISION_REQUEST_AT, 0x0446_BD00, [0x48 0x89 0xca 0x48 0x8d 0x0d 0xe6 0xbb 0x98 0x05 0xe9 0xd1 0xfc 0x7a 0xfc 0xcc]);

// --- Peds: creation ----------------------------------------------------------------------------------

site!(
    /// `void PedCreateParams_Init(params*, const u32* modelId, const float4 matrix[4])`: defaults
    /// the params and copies the matrix (rows right, forward, up, position as plain world floats).
    PED_PARAMS_INIT, 0x009A_C2E0, [0x56 0x57 0x48 0x83 0xec 0x38 0xc5 0xf8 0x29 0x74 0x24 0x20 0x31 0xff 0x48 0x89 0xce 0x66 0x89 0x39 0x89 0x79 0x04 0xc6]);
site!(
    /// `CPed* CreatePedFromParams(params*)`: synchronous ped creation (pool, construction, setup,
    /// population registration); null if it can't. The model must be loaded.
    CREATE_PED_FROM_PARAMS, 0x03B6_A750, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x80 0x79 0x08 0x22 0x48 0x89 0xce 0x75 0x4a 0x83 0x7e 0x54 0x00 0x48 0x8d 0x7e 0x54]);
site!(
    /// `void CPed_PostScriptCreate(CPed*, int 0, bool 0)`: what the game's create-ped command runs
    /// right after creation.
    PED_POST_CREATE, 0x0128_AC60, [0x56 0x53 0x48 0x83 0xec 0x58 0x44 0x89 0xc3 0x41 0x89 0xd0 0x8b 0x15 0x7e 0xb1 0x8b 0x09 0x31 0xc0 0x45 0x31 0xc9 0x48]);
site!(
    /// `void StreamingRef_Release(void* obj, void** ref)`: drops the ref a ped params block holds at
    /// [`ped_params::REF`].
    STREAMING_REF_RELEASE, 0x050C_B0E0, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x28 0x48 0x89 0xcf 0x48 0x8d 0x0d 0x56 0x42]);

/// The script owner id the game's script creators register new entities with (a `u32` global;
/// pinned by [`PED_POST_CREATE`], whose `mov edx, [rip+X]` is in its bytes).
pub const SCRIPT_OWNER_DEFAULT: u32 = 0x0AB4_5DF0;

// --- Objects -----------------------------------------------------------------------------------------

site!(
    /// `CObject* Object_CreateAt(u64 modelHash, const float4 matrix[4], u32 enabled, u32 owner)`:
    /// builds object params (rows right, forward, up, position as plain world floats), creates the
    /// object from the object pool, registers its owner ([`SCRIPT_OWNER_DEFAULT`]) and adds it to
    /// the world. Null if it can't (pool full, unknown model). `enabled` sets the object's
    /// "enabled for module 4" bit (an object is only fully active with every such bit set); the
    /// game's own caller passes its parent's state, normally 1.
    OBJECT_CREATE_AT, 0x024E_6B90, [0x41 0x56 0x56 0x57 0x53 0x48 0x81 0xec 0xd8 0x00 0x00 0x00 0x4c 0x8d 0x74 0x24 0x2c 0x44 0x89 0xc3 0x48 0x89 0xd7 0x45]);
site!(
    /// `void Object_Destroy(CObject*)`: detaches and queues the object for removal (null-safe).
    OBJECT_DESTROY, 0x024E_6C40, [0x56 0x48 0x83 0xec 0x20 0x48 0x85 0xc9 0x74 0x17 0x31 0xd2 0x48 0x89 0xce 0xe8 0x7c 0x7f 0xe3 0xfd 0x48 0x89 0xf1 0x48]);

/// Ped creation params, filled the way the game's create-ped-inside-vehicle command fills them.
pub mod ped_params {
    /// The game's block is 0x170 bytes; reserve more.
    pub const SIZE: usize = 0x400;
    pub const KIND: usize = 0x00;
    pub const KIND_VALUE: u16 = 1;
    pub const SOURCE: usize = 0x04;
    pub const SOURCE_VALUE: u32 = 7;
    pub const ENTITY_TYPE: usize = 0x08;
    pub const ENTITY_TYPE_VALUE: u16 = 6;
    /// Bytes the command sets: +0x60 from its caller (0 here), +0x64 and +0x69 to 1.
    pub const FLAG_60: usize = 0x60;
    pub const FLAG_64: usize = 0x64;
    pub const FLAG_69: usize = 0x69;
    /// Cleanup after creation: an object released through its vtable slot 2, and a streaming ref.
    pub const RELEASE_OBJ: usize = 0x110;
    pub const RELEASE_OBJ_VT_SLOT: usize = 0x10;
    pub const REF: usize = 0x130;
}

// =================================================================================================
// Vehicles
// =================================================================================================

site!(
    /// `VehicleCreateParams::VehicleCreateParams(params*)`.
    VEH_PARAMS_CTOR, 0x0528_5AB0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0xc5 0xf8 0x29 0x74 0x24 0x20 0x31 0xc0]);
site!(
    /// `CVehicle* CreateVehicleFromParams(params*)`: the synchronous creation vehicle population
    /// uses. Checks the model and budget, allocates from the vehicle pool, constructs and sets up;
    /// null if it can't.
    CREATE_VEHICLE_FROM_PARAMS, 0x0236_3CB0, [0x56 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0xe8 0xd3 0xff 0xff 0xff 0x84 0xc0 0x74 0x4c]);
site!(
    /// `bool World_RegisterNewEntity(manager, entity, params*, int slot /* -1 = allocate */)`: what
    /// vehicle population calls right after creation. The manager keeps the params pointer until it
    /// has processed the new entity.
    WORLD_REGISTER_NEW_ENTITY, 0x00A7_E7E0, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x4c 0x89 0xc3 0x48 0x89 0xd7 0x48 0x89 0xce]);
site!(
    /// `void Vehicle_PostCreateFinalize(CVehicle*, VehicleCreateParams*)`: what the vehicle spawn
    /// manager (`0x140DCD860`) runs once the world entity manager has finished registering a newly
    /// created vehicle: clears fade/visibility flags, adds the vehicle to the render scene
    /// (`0x14310A6B0`), registers it with the world/physics queues, and removes it from the
    /// world manager's pending-creation set.
    VEHICLE_POST_CREATE, 0x00EE_2BF0, [0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x81 0xec 0x00 0x01 0x00 0x00 0x48 0x89 0xd7 0x48 0x89 0xce 0xe8 0xf8 0x3a 0x60 0x01]);
site!(
    /// `mov rcx, [rip+X]`: X ([`WORLD_ENTITY_MANAGER`]) is the world entity manager.
    WORLD_MANAGER_READ, 0x00C2_FA70, [0x48 0x8b 0x0d 0xb9 0xb2 0xd7 0x08]);
pub const WORLD_ENTITY_MANAGER: u32 = 0x099A_AD30;
site!(
    /// `u64 World_Add(CEntity*, u32 location, u8 a3, u8 skip_notify)`: inserts an entity into the
    /// world scene and (when `skip_notify == 0`) notifies components, including adding its physics
    /// instance to the physics level. No-op if the entity is already in the world.
    WORLD_ADD, 0x0509_C0B0, [0x48 0x83 0xec 0x58 0x31 0xc0 0x44 0x88 0x4c 0x24 0x28 0x45 0x31 0xc9 0x66 0xc7 0x44 0x24 0x30 0xff 0xff 0xc7 0x44 0x24]);
site!(
    /// `mov edx, [rip+X]`: X ([`WORLD_DEFAULT_LOCATION`]) is the default world location passed to
    /// [`WORLD_ADD`].
    WORLD_DEFAULT_LOCATION_READ, 0x0066_E152, [0x8b 0x15 0x98 0x7c 0x4d 0x0a]);
pub const WORLD_DEFAULT_LOCATION: u32 = 0x0AB4_5DF0;
site!(
    /// `void Phys_Wake(CEntity*, void* physics_world)`: wakes a sleeping physics instance (state
    /// 2 -> 1 active collider) so gravity, collisions and velocity take effect.
    PHYS_WAKE, 0x015A_7A10, [0x48 0x83 0xe1 0xf0 0x48 0x8b 0x49 0x38 0x48 0x85 0xc9 0x74 0x16 0x80 0xb9 0x56 0x01 0x00 0x00 0x02 0x0f 0x84 0x46 0x0d]);
site!(
    /// `lea rdx, [rip+X]` in `VehicleComp_OnAddedToWorld`: X ([`PHYSICS_WORLD`]) is the physics
    /// world passed to [`PHYS_WAKE`].
    PHYSICS_WORLD_READ, 0x0080_A8EB, [0x48 0x8d 0x15 0xd6 0x97 0x33 0x0a]);
pub const PHYSICS_WORLD: u32 = 0x0AB4_40C8;
site!(
    /// `mov eax, [rip+X]` in the script vehicle creator: X ([`VEHICLE_COUNTER`]) is the creation
    /// counter stored into each params block.
    VEHICLE_COUNTER_READ, 0x04AB_8BED, [0x8b 0x05 0x5d 0x2b 0x76 0x05]);
pub const VEHICLE_COUNTER: u32 = 0x0A21_B750;
site!(
    /// Destructor of the params sub-object at [`vehicle_params::SUB_OBJECT`] (a `jmp` thunk).
    VEH_PARAMS_SUB_DTOR, 0x0528_58A0, [0xe9 0x2b 0x00 0x00 0x00 0xcc]);
site!(
    /// Releases the object pointer at [`vehicle_params::RESOURCE`] (null-safe).
    VEH_PARAMS_RELEASE, 0x0522_4170, [0x48 0x85 0xc9 0x0f 0x85 0x07 0x00 0x00 0x00 0xc3]);
site!(
    /// The game heap's free (a `jmp` thunk).
    GAME_FREE, 0x04D9_C130, [0xe9 0x1b 0x00 0x00 0x00 0xcc]);

/// `VehicleCreateParams`, filled the way the game's script vehicle creator fills it.
pub mod vehicle_params {
    pub const SIZE: usize = 0x800;
    /// How long a registered params block is kept before it is cleaned up (ms).
    pub const KEEP_MS: u64 = 3000;
    pub const MODEL_ID: usize = 0x630;
    /// u64: creation kind (5) and source (7).
    pub const KIND: usize = 0x634;
    pub const KIND_VALUE: u64 = 0x0000_0007_0000_0005;
    pub const ENTITY_TYPE: usize = 0x644;
    pub const ENTITY_TYPE_VALUE: u16 = 6;
    /// Four float4 rows: right, forward, up, position (plain world floats).
    pub const MATRIX: usize = 0x650;
    /// u32 creation counter (from [`super::VEHICLE_COUNTER`], pre-incremented).
    pub const COUNTER: usize = 0x2D0;
    /// "Has variation data" flag. Left at its default (1) without the data, vehicle setup
    /// dereferences an empty object, so it is cleared.
    pub const HAS_VARIATION: usize = 0x129;

    /// The rest of the script creator's defaults, applied after the constructor.
    pub const DEFAULTS: &[(usize, Value)] = &[
        (0x730, Value::U16(0x10)),
        (0x691, Value::U8(1)),
        (0x693, Value::U8(0)),
        (0x694, Value::U8(0)),
        (0x696, Value::U8(1)),
        (0x6E0, Value::U8(6)),
        (0x2D8, Value::U32(u32::MAX)),
        (0x2DC, Value::U32(0)),
        (0x098, Value::U32(0)),
        (0x09D, Value::U8(0)),
        (0x6C4, Value::U8(0)),
        (0x6C6, Value::U8(1)),
        (0x120, Value::U32(0)),
        (0x0D8, Value::U32(0)),
        (0x0DC, Value::U32(0)),
        (0x6D6, Value::U8(0)),
        (0x6D8, Value::F32(0.0)),
        (0x6D7, Value::U8(0)),
        (0x695, Value::U8(1)),
        (0x277, Value::U8(1)),
    ];

    /// A typed default value.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Value {
        U8(u8),
        U16(u16),
        U32(u32),
        F32(f32),
    }

    // Cleanup, in the script creator's order.
    pub const SUB_OBJECT: usize = 0x280;
    pub const SUB_OBJECT_TAG: usize = 0xD0;
    pub const SUB_OBJECT_TAG_VALUE: u64 = 0x16;
    pub const BUFFER_A_TAG: usize = 0x158;
    pub const BUFFER_A_TAG_VALUE: u64 = 0x10;
    pub const BUFFER_A_LEN: usize = 0x144;
    pub const BUFFER_A_CAP: usize = 0x140;
    pub const BUFFER_A: usize = 0x148;
    pub const RESOURCE: usize = 0x130;
    pub const BUFFER_B_LEN: usize = 0xCC;
    pub const BUFFER_B: usize = 0xD0;
}

// --- Seating a ped -------------------------------------------------------------------------------

site!(
    /// `PedVehicleComponent* GetOrCreate(CPed*)`, as the game's create-ped-inside-vehicle path
    /// calls it before seating.
    PED_VEHICLE_COMPONENT, 0x01B6_1240, [0x56 0x57 0x48 0x83 0xec 0x48 0x8b 0xb9 0x9c 0x00 0x00 0x00 0x48 0x89 0xce 0x89 0xf9]);
site!(
    /// `void SetPedInVehicle(PedVehicleComponent*, CVehicle*, int seat, int flags, float)`.
    SET_PED_IN_VEHICLE, 0x0162_8870, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x81 0xec 0x68 0x03 0x00 0x00]);
site!(
    /// `VehicleSeatComponent* (u32 entityId)`: null until the world entity manager has finished
    /// setting up a newly created vehicle.
    VEHICLE_SEAT_COMPONENT, 0x04EB_3780, [0xb8 0x11 0x05 0x00 0x00 0x48 0x8d 0x15 0x24 0xbc 0xd0 0x05 0xc4 0xe2 0x78 0xf7 0xc1 0x4c 0x69 0xc0 0x38 0x02 0x00 0x00]);
site!(
    /// `bool CanPedSitInVehicleSeat(CPed*, CVehicle*, u32 seat)`: pure check run at the top of
    /// [`SET_PED_IN_VEHICLE`].
    PED_CAN_SEAT_IN_VEHICLE, 0x014E_2040, [0x41 0x57 0x41 0x56 0x41 0x54 0x56 0x57 0x53 0x48 0x83 0xec 0x78 0x48 0x89 0xcb 0x8b 0x8a 0x9c 0x00 0x00 0x00 0x44 0x89]);
site!(
    /// `VehicleComp0D* (u32 entityId)`: +[`VEHICLE_COMP_0D_FLAGS`] bit [`VEHICLE_COMP_0D_NO_SEAT`]
    /// blocks [`SET_PED_IN_VEHICLE`].
    VEHICLE_COMP_0D, 0x04DB_6340, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x04 0x00 0x75 0x3a 0x81 0xe1 0xff 0xff 0x01 0x00 0x0f 0xaf 0x0d 0x89]);
pub const VEHICLE_COMP_0D_FLAGS: usize = 0x6A0;
pub const VEHICLE_COMP_0D_NO_SEAT: u8 = 4;
site!(
    /// `PedMountComponent* (u32 entityId)`: when non-null, [`SET_PED_IN_VEHICLE`] uses
    /// [`VEHICLE_MOUNT_HAS_SEAT`] instead of [`PED_CAN_SEAT_IN_VEHICLE`].
    PED_MOUNT_COMPONENT, 0x051D_B530, [0x48 0x83 0xec 0x28 0xe8 0x67 0x1b 0xe4 0xff 0x48 0x85 0xc0 0x75 0x07 0x31 0xc0 0x48 0x83 0xc4 0x28 0xc3 0x8b 0x90 0x64]);
site!(
    /// `bool VehicleMountHasSeat(CVehicle*, u32 seat)`.
    VEHICLE_MOUNT_HAS_SEAT, 0x050E_1860, [0x56 0x48 0x83 0xec 0x20 0x89 0xd6 0xe8 0x44 0x4a 0xcd 0xff 0x48 0x85 0xc0 0x74 0x16 0x85 0xf6 0x78 0x12 0x0f 0xb6 0x80]);
/// In [`PED_COMPONENT_71`]: pending seat transition (`u32::MAX` when none; any other value blocks
/// [`SET_PED_IN_VEHICLE`]).
pub const PED_VEHCOMP_PENDING_SEAT: usize = 0x910;
/// Seat 0 is the driver.
pub const SEAT_DRIVER: u32 = 0;
/// Flags for an immediate placement (what the create-inside-vehicle path passes).
pub const SET_IN_VEHICLE_WARP: u64 = 0x10;

site!(
    /// `void Ped_SetDamageMultiplier(CPed*, int type, float mult)` (`mult` in xmm2): what the
    /// game's damage-proofs script command runs. Creates the ped's multiplier block (all 1.0) if it
    /// has none, then stores one of the [`damage::TYPES`] values. Every damage event is scaled by
    /// its type's value, and dropped entirely (no health loss, hit reaction or death) below 1e-6.
    PED_SET_DAMAGE_MULTIPLIER, 0x04BE_3640, [0x56 0x48 0x83 0xec 0x30 0xc5 0xf8 0x29 0x74 0x24 0x20 0xc5 0xf8 0x28 0xf2 0x89 0xd6 0xe8 0x5a 0x9f 0xff 0xff 0x48 0x85]);
site!(
    /// `PedComponent32* (u32 entityId)`: +[`damage::MULTIPLIERS`] points at the ped's damage
    /// multiplier block (null until one is set).
    PED_COMPONENT_32, 0x04ED_A820, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x06 0x00 0x75 0x3a 0x81 0xe1 0xff 0xff 0x01 0x00 0x0f 0xaf 0x0d 0x91]);

/// Per-ped damage multipliers.
pub mod damage {
    /// In ped component 32: the multiplier block pointer.
    pub const MULTIPLIERS: usize = 0x110;
    /// In the block: `f32` for type `t` at `FIRST + STRIDE * t`.
    pub const FIRST: usize = 0xE4;
    pub const STRIDE: usize = 12;
    /// How many damage types there are.
    pub const TYPES: usize = 19;
}

site!(
    /// `u8 GetPedDeathState(u32 entityId)`: [`death_state`] values.
    PED_DEATH_STATE, 0x04E2_3950, [0x81 0xe1 0xff 0xff 0x01 0x00 0x81 0xf9 0xff 0xff 0x01 0x00 0x74 0x0c 0x48 0x8b 0x05 0x73 0xf8 0xe0 0x02 0x0f 0xb6 0x04]);
pub mod death_state {
    pub const ALIVE: u8 = 0;
    pub const DOWNED: u8 = 4;
    /// Dying and dead: a heal doesn't help.
    pub const DYING: u8 = 5;
}
site!(
    /// `void PedDowned_RestoreHealth(CPed*)`: the first half of getting a downed ped up (health to
    /// the revive value, downed bits cleared). Reads the health component unchecked: only on a
    /// downed ped.
    PED_REVIVE_DOWNED, 0x02B8_2940, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x8b 0x99 0x9c 0x00 0x00 0x00 0x48 0x89 0xcf 0x89 0xd9 0xe8 0xe9 0x6c 0x4c 0x02 0x48]);
site!(
    /// `void Ped_SetDowned(CPed*, u32 downed)`; with health above 0, 0 makes the ped alive again.
    PED_SET_DOWNED, 0x01FC_7960, [0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x48 0x8b 0x99 0x9c 0x00 0x00 0x00 0x48 0x89 0xce 0x89 0xd7 0x89 0xd9 0xe8 0xc5]);
site!(
    /// `void Ped_SetHealth(CPed*, float health (xmm1), u8)`; creates the health component if missing.
    PED_SET_HEALTH, 0x0191_D9B0, [0x56 0x53 0x48 0x83 0xec 0x38 0xc5 0xf8 0x29 0x74 0x24 0x20 0x48 0x89 0xce 0x8b 0x89 0x9c 0x00 0x00 0x00 0x44 0x89 0xc3]);
site!(
    /// `float Ped_GetMaxHealth(CPed*)`.
    PED_GET_MAX_HEALTH, 0x0088_B860, [0x56 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0x8b 0x89 0x9c 0x00 0x00 0x00 0xe8 0x0d 0xc3 0x52 0x04 0x48 0x85 0xc0 0x74 0x0e]);
site!(
    /// `void Inv_SetInfiniteClip(inv + QUERY, bool)`: shots use no ammo, so weapons never reload.
    INV_SET_INFINITE_CLIP, 0x02EE_5150, [0x8a 0x81 0xbe 0x02 0x00 0x00 0x24 0xfe 0x08 0xd0 0x88 0x81 0xbe 0x02 0x00 0x00 0xc3]);
site!(
    /// `void Inv_SetInfiniteAmmo(inv + QUERY, bool)`: reserve ammo of every type never runs out.
    INV_SET_INFINITE_AMMO, 0x01DB_4130, [0x8a 0x81 0xbd 0x02 0x00 0x00 0xf6 0xd2 0xc0 0xe2 0x04 0x80 0xca 0x0f 0x0f 0xb6 0xd2 0xd0 0xc0 0x41 0x89 0xc0 0x41 0x80]);
site!(
    /// `PedComponent15* GetOrCreate(CPed*)`: +[`PED_COMP15_FLAGS`] bit [`PED_COMP15_INFINITE_CLIP`]
    /// is the ped side of the infinite-clip setting.
    PED_COMPONENT_15, 0x052D_A260, [0x56 0x48 0x83 0xec 0x50 0x48 0x89 0xce 0x8b 0x89 0x9c 0x00 0x00 0x00 0xe8 0x3d 0x15 0xc0 0xff 0x48 0x85 0xc0 0x74 0x06]);
pub const PED_COMP15_FLAGS: usize = 0x15D4;
pub const PED_COMP15_INFINITE_CLIP: u32 = 0x800;
/// In ped component 15: the combat attribute bits (163, in six `u32`s), as
/// `SET_PED_COMBAT_ATTRIBUTES` writes them.
pub const PED_COMP15_COMBAT_ATTRIBUTES: usize = 0x15C8;
pub const COMBAT_ATTRIBUTE_WORDS: usize = 6;
site!(
    /// `void Ped_SetConfigFlag(CPed*, u32 flag, bool)`.
    PED_SET_CONFIG_FLAG, 0x0126_7370, [0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x28 0x8b 0xa9 0x9c 0x00 0x00 0x00 0x48 0x89 0xcf 0x44 0x89 0xc3 0x89 0xd6 0x89 0xe9]);
/// Config flag: the ped's stamina doesn't drain.
pub const CONFIG_FLAG_INFINITE_STAMINA: u32 = 540;
site!(
    /// `bool Ped_HasInfiniteStamina(CPed*)` (tests [`CONFIG_FLAG_INFINITE_STAMINA`]).
    PED_INFINITE_STAMINA, 0x0197_1320, [0x48 0x83 0xec 0x28 0x48 0x83 0xe1 0xf0 0x8b 0x89 0x9c 0x00 0x00 0x00 0xe8 0x4d 0x4f 0x58 0x03 0x48 0x85 0xc0 0x74 0x18]);
/// In the player component ([`PED_COMPONENT_51`]): `f32` sprint multiplier, 0..=[`RUN_MULTIPLIER_MAX`].
pub const PLAYER_RUN_MULTIPLIER: usize = 0x1C0;
pub const RUN_MULTIPLIER_MAX: f32 = 2.0;

// --- World: clock, weather, time scale -------------------------------------------------------------------

site!(
    /// `void Clock_SetTime(i32 hour, i32 minute, i32 second)`: sets the game clock (validated), and pins
    /// the clock struct [`GAME_CLOCK`] (`vmovups ymm0, [rip+X]`).
    CLOCK_SET_TIME, 0x01AB_9B20, [0x56 0x57 0x53 0x48 0x83 0xec 0x50 0xc5 0xfc 0x10 0x05 0x91 0x32 0x0a 0x09 0x45 0x89 0xc1 0x41 0x89 0xd0 0x89 0xca 0x48]);
/// The game clock: `u32` hour at +[`CLOCK_HOUR`], minute at +[`CLOCK_MINUTE`].
pub const GAME_CLOCK: u32 = 0x0AB5_CDC0;
pub const CLOCK_HOUR: usize = 0x10;
pub const CLOCK_MINUTE: usize = 0x14;
site!(
    /// `bool Clock_IsPaused()`: `(byte [rip+X] | byte [rip+Y]) & 1`, X = [`CLOCK_PAUSED_BY_SCRIPT`].
    CLOCK_IS_PAUSED, 0x0301_3890, [0x8a 0x05 0x9b 0xc7 0x2c 0x06 0x0a 0x05 0xc4 0x0c 0xff 0x04 0x24 0x01 0xc3]);
/// `u8`: 1 stops the clock (what the pause-clock script command sets; missions may reset it).
pub const CLOCK_PAUSED_BY_SCRIPT: u32 = 0x092E_0031;

site!(
    /// `i32 Weather_GetTypeIndexFromHash(u32 hash)`: -1 if the game has no such weather type.
    WEATHER_INDEX, 0x01CD_5210, [0x8b 0x05 0xbe 0x0c 0xe7 0x08 0x48 0x85 0xc0 0x74 0x1d 0x48 0x8b 0x15 0xb6 0x0c 0xe7 0x08 0x45 0x31 0xc0 0x42 0x39 0x0c]);
site!(
    /// In the same function: `mov edx, [rip+X] ... mov r9, [rip+Y]`, X = [`WEATHER_COUNT`],
    /// Y = [`WEATHER_TYPES`].
    WEATHER_TYPES_READ, 0x01CD_5238, [0x8b 0x15 0x42 0x0c 0xe7 0x08 0xb8 0xff 0xff 0xff 0xff 0x48 0x85 0xd2 0x74 0x1b 0x4c 0x8b 0x0d 0x69 0x0c 0xe7 0x08]);
/// `u32` number of weather types; `*(u64*)WEATHER_TYPES` = entries of [`WEATHER_TYPE_SIZE`] bytes, the
/// type's name hash (joaat) first.
pub const WEATHER_COUNT: u32 = 0x0AB4_5E80;
pub const WEATHER_TYPES: u32 = 0x0AB4_5EB8;
pub const WEATHER_TYPE_SIZE: usize = 56;
site!(
    /// `void Weather_ResetForcedTransition(u8 1)`.
    WEATHER_RESET_FORCED, 0x0237_0E20, [0x31 0xc0 0x89 0x05 0x98 0x53 0x7d 0x08 0xc6 0x05 0x97 0x53 0x7d 0x08 0x00 0x84 0xc9 0x75 0x06 0x8b 0x05 0x8f 0x53 0x7d]);
site!(
    /// `void Weather_SetNowPersist(u32 index, u8 flags)`: this weather, now, until cleared.
    WEATHER_SET_NOW_PERSIST, 0x0237_1E60, [0x56 0x57 0x48 0x83 0xec 0x28 0x39 0x0d 0x14 0x40 0x7d 0x08 0x76 0x4f 0x89 0xd6 0x89 0xcf 0xe8 0xc9 0xea 0xff 0xff 0x89]);
site!(
    /// `void Weather_ClearPersist()`: back to the natural weather cycle; pins [`WEATHER_PERSIST`]
    /// (`mov dword [rip+X], -1`).
    WEATHER_CLEAR_PERSIST, 0x0237_0E70, [0x48 0x83 0xec 0x28 0xc5 0xf0 0x57 0xc9 0xb9 0xff 0xff 0xff 0xff 0x41 0xb0 0x01 0xc7 0x05 0x42 0x53 0x7d 0x08 0xff 0xff]);
/// `i32` index of the persisting weather type, -1 when the weather cycles.
pub const WEATHER_PERSIST: u32 = 0x0AB4_61CC;
/// Weather type names, by their joaat hash: the names the game's code and weather data use (each
/// matched to a type in the table or its name map; the game maps several to its own variants, so
/// [`WEATHER_INDEX`] may land on another type).
pub const WEATHER_NAMES: [(u32, &str); 15] = [
    (0x614A_1F91, "Sunny"),
    (0x36A8_3D84, "Clear"),
    (0x5974_E8E5, "Misty"),
    (0xD61B_DE01, "Fog"),
    (0x30FD_AF5C, "Clouds"),
    (0xBB89_8D2D, "Overcast"),
    (0x19D4_F1D9, "Dark overcast"),
    (0x995C_7F44, "Drizzle"),
    (0xE726_79D5, "Shower"),
    (0x54A6_9840, "Rain"),
    (0xB677_829F, "Thunder"),
    (0x7C1C_4A13, "Thunderstorm"),
    (0x320D_0951, "Hurricane"),
    (0x75A9_E268, "Hail"),
    (0xB17F_6111, "Sandstorm"),
];

site!(
    /// `void TimeWarp_SetScript(float scale (xmm0))`: the script time scale (1.0 normal, less is
    /// slower); ignored while [`TIME_WARP_BLOCKED`] is set (pinned: `cmp byte [rip+X], 0`).
    TIME_SCALE_SET, 0x03E9_57B0, [0x48 0x83 0xec 0x18 0xc5 0xf8 0x29 0x34 0x24 0x80 0x3d 0xb8 0x2a 0xa6 0x05 0x00 0x75 0x7b 0xc5 0xfa 0x11 0x05 0x2a 0x31]);
pub const TIME_WARP_BLOCKED: u32 = 0x098F_8278;

// --- World: waypoint, ground, clearing the area -------------------------------------------------------

site!(
    /// `WaypointMgr* Waypoint_GetMgr()`: `mov rax, [rip+X]; ret`, X = [`WAYPOINT_MGR`].
    WAYPOINT_MGR_READ, 0x00D8_A760, [0x48 0x8b 0x05 0x01 0x1b 0x77 0x06 0xc3]);
pub const WAYPOINT_MGR: u32 = 0x074F_C268;
pub mod waypoint {
    /// Slot 0 (the player's map waypoint): blip pointer (0 = none), "set" flag, world x and y.
    pub const BLIP: usize = 0x08;
    pub const SET_FLAG: usize = 0x2E;
    pub const X: usize = 0x14;
    pub const Y: usize = 0x18;
}
site!(
    /// `bool GetGroundZAndNormal(const float4* pos (16-aligned), float* outZ, float4* outNormal)`: a
    /// downward probe against loaded collision, from `pos`.
    GROUND_Z, 0x019A_FE80, [0x56 0x57 0x48 0x83 0xec 0x38 0xc5 0xf8 0x28 0x01 0xc4 0xe2 0x79 0x18 0x0d 0xb9 0x70 0x61 0x04 0xc4 0xe2 0x79 0x18 0x15]);
site!(
    /// `float HeightMap_GetHeight(float x (xmm0), float y (xmm1))`: the terrain height map, available
    /// where collision isn't loaded (0 until the map is up).
    HEIGHTMAP_HEIGHT, 0x04E7_8810, [0x56 0x57 0x53 0x48 0x81 0xec 0x80 0x00 0x00 0x00 0xc5 0x78 0x29 0x54 0x24 0x70 0xc5 0x78 0x29 0x4c 0x24 0x60 0xc5 0x78]);

site!(
    /// `void Vehicle_DeleteDeferred(CVehicle*, u32 0)`: queues the vehicle for deletion.
    VEHICLE_DELETE, 0x009E_A7E0, [0x56 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0x8b 0x89 0x9c 0x00 0x00 0x00 0xe8 0x4d 0xbb 0x3c 0x04 0x48 0x85 0xc0 0x74 0x12]);
site!(
    /// `void Ped_DeleteDeferred(CPed*)`: cleans the ped up and queues it for deletion.
    PED_DELETE, 0x0124_D700, [0x56 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0x48 0x85 0xc9 0x74 0x08 0x48 0x89 0xf1 0xe8 0xbb 0x87 0x25 0x01 0x48 0x85 0xf6]);
site!(
    /// `bool Ped_CanBeDeletedFlags(CPed*, 0, 0, 0, 0, 0, 0)`: with all flags 0, only ambient peds
    /// outside the player's group and not tied to a script.
    PED_CAN_BE_DELETED, 0x004C_8910, [0x48 0x83 0xec 0x28 0xc5 0xf9 0x6e 0xc2 0x44 0x8a 0x5c 0x24 0x50 0x8a 0x44 0x24 0x60 0x44 0x8a 0x54 0x24 0x58 0x48 0x8d]);
site!(
    /// `void* Entity_GetScriptOwner(entity)`: non-null if a script (a mission) owns the entity.
    ENTITY_SCRIPT_OWNER, 0x00B8_2E60, [0x48 0x83 0xec 0x28 0xe8 0x37 0x91 0x2b 0x04 0x8b 0x15 0xcd 0x09 0xf6 0x09 0x48 0x89 0xc1 0xe8 0xb9 0xc5 0x30 0x04 0x48]);
site!(
    /// `bool Vehicle_HasNonRandomOccupant(u32 entityId)`.
    VEHICLE_NONRANDOM_OCCUPANT, 0x002F_AE00, [0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x20 0xe8 0x71 0x89 0xbb 0x04 0x31 0xff 0x48 0x85 0xc0 0x74 0x45 0x48 0x8b]);
/// `u32` at +[`ENTITY_POPULATION`]: bits 18..21 are the population type; 1..=5 are ambient.
pub const ENTITY_POPULATION: usize = 0xE8;

// --- On-screen messages ----------------------------------------------------------------------------------

site!(
    /// `UiMsgQueue* GetUiMessageQueue()`: `mov rax, [rip+X]; ret`, X = [`UI_MSG_QUEUE`].
    UI_MSG_QUEUE_READ, 0x0012_68F0, [0x48 0x8b 0x05 0x31 0x86 0x78 0x07 0xc3]);
pub const UI_MSG_QUEUE: u32 = 0x078A_EF28;
site!(
    /// `void UiMsgQueue_ShowText(queue, const char* utf8)`: a short text message on screen; shown for
    /// a time that follows the text's length. The text is copied.
    UI_SHOW_TEXT, 0x0225_CA60, [0x56 0x57 0x48 0x83 0xec 0x28 0x48 0x89 0xcf 0x48 0x89 0xd1 0x48 0x89 0xd6 0xe8 0x2c 0xd5 0x81 0x03 0x89 0xc0 0x48 0x89]);

site!(
    /// `void UiMsgQueue_ShowTextTimed(queue, float seconds (xmm1), const char* utf8)`: like
    /// [`UI_SHOW_TEXT`], shown for that many seconds (checked in game). The text is copied.
    UI_SHOW_TEXT_TIMED, 0x0225_CAA0, [0x41 0x56 0x56 0x57 0x53 0x48 0x81 0xec 0xa8 0x00 0x00 0x00 0xc5 0xf8 0x29 0xb4 0x24 0x90 0x00 0x00 0x00 0x48 0x8d 0x5c]);

site!(
    /// `void UiMsgQueue_ClearKind(queue, u32 kind)`: queues "take down every message of this kind"
    /// (the queue applies it on its next update). Kind [`UI_MSG_KIND_TEXT`] is the hint text.
    UI_CLEAR_KIND, 0x0225_D2C0, [0x48 0x83 0xec 0x38 0x48 0x8d 0x44 0x24 0x20 0x48 0x81 0xc1 0x18 0x14 0x00 0x00 0xc7 0x00 0x03 0x00 0x00 0x00 0x89 0x50]);
/// The message kind of [`UI_SHOW_TEXT`] and [`UI_SHOW_TEXT_TIMED`].
pub const UI_MSG_KIND_TEXT: u32 = 4;

site!(
    /// `Req* UiMsgTitled_ctor(Req* req)`: a titled UI message request (kind 1, 112 bytes): `f32`
    /// [`ui_msg::DURATION`], title and body text pointers at [`ui_msg::TITLE`] / [`ui_msg::BODY`].
    UI_MSG_TITLED_CTOR, 0x0237_E6E0, [0x56 0x48 0x83 0xec 0x20 0xba 0x01 0x00 0x00 0x00 0x48 0x89 0xce 0xe8 0x4e 0xcb 0x4f 0x03 0x48 0x8d 0x05 0xc7 0xb4 0xe4]);
site!(
    /// `u32 UiMsgQueue_PushTitled(queue, const Req*)`: queues a copy (texts copied).
    UI_MSG_TITLED_PUSH, 0x0225_C6F0, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0xb9 0x70 0x00 0x00 0x00 0x48 0x89 0xd7 0xe8 0x29 0xaa 0xd3 0x02 0x48]);
site!(
    /// A titled request's teardown in a game caller: `lea rax, [rip+A]; lea rcx, [rip+B];
    /// mov [rdi], rax; mov [rdi+0x10], rcx`, A = [`UI_MSG_REQ_VT_A`], B = [`UI_MSG_REQ_VT_B`].
    UI_MSG_REQ_TEARDOWN, 0x0295_6FF2, [0x48 0x8d 0x05 0xa7 0xe9 0xcc 0x03 0x48 0x8d 0x0d 0xf8 0xe9 0xcc 0x03 0x48 0x89 0x07 0x48 0x89 0x4f 0x10 0x48 0x8b]);
site!(
    /// The end of it: `lea rax, [rip+X]; mov [rcx], rax; call` the base destructor
    /// [`UI_MSG_REQ_DTOR`], X = [`UI_MSG_REQ_VT_BASE`].
    UI_MSG_REQ_TEARDOWN_END, 0x0295_701A, [0x48 0x8d 0x8c 0x24 0x98 0x00 0x00 0x00 0x48 0x8d 0x05 0xef 0x20 0x8b 0x03 0x48 0x89 0x01 0xe8 0x3f 0x88 0x65 0x02]);
site!(
    /// `void UiMsgReq_BaseDtor(Req*)`.
    UI_MSG_REQ_DTOR, 0x04FA_F870, [0x56 0x57 0x48 0x81 0xec 0x98 0x00 0x00 0x00 0x48 0x8b 0x41 0x08 0x48 0x85 0xc0 0x75 0x0a 0x48 0x81 0xc4 0x98 0x00 0x00]);
pub const UI_MSG_REQ_VT_A: u32 = 0x0662_59A0;
pub const UI_MSG_REQ_VT_B: u32 = 0x0662_59F8;
pub const UI_MSG_REQ_VT_BASE: u32 = 0x0620_9118;
pub mod ui_msg {
    pub const SIZE: usize = 112;
    /// `f32`, seconds (the game's own titled messages use 4).
    pub const DURATION: usize = 0x4C;
    /// Text pointers the request owns; cleared before the teardown when the text is the caller's.
    pub const OWNED_0: usize = 0x58;
    pub const TITLE: usize = 0x60;
    pub const BODY: usize = 0x68;
    /// A sub-object pointer the teardown deletes (vtable slot 0, `(self, 1)`) if set.
    pub const SUB: usize = 0x18;
}

// --- Subtitles -----------------------------------------------------------------------------------------

site!(
    /// `mov rcx, [rip+X]` where X ([`SUBTITLE_MGR`]) holds the subtitle manager.
    SUBTITLE_MGR_READ, 0x0116_F102, [0x48 0x8b 0x0d 0x97 0xfb 0xa0 0x09 0x8b 0x50 0x10 0xe8]);
pub const SUBTITLE_MGR: u32 = 0x0AB7_ECA0;
site!(
    /// `Rec* SubtitleRec_Init(Rec* rec, i32 kind, i32 durationMs, const char* utf8, u32, u32 style)`:
    /// fills a [`subtitle::REC_SIZE`]-byte record (the text in an owned string).
    SUBTITLE_REC_INIT, 0x02A9_1B50, [0x41 0x57 0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x28 0x8b 0xac 0x24 0x88 0x00 0x00 0x00 0x44 0x8b 0xbc 0x24 0x80]);
site!(
    /// `u32 SubtitleMgr_Add(mgr, Rec* rec, bool)`: queues a copy of the record (lock-free, up to 20
    /// a frame), frees the record's string and returns the subtitle's id. The manager shows it for
    /// its duration.
    SUBTITLE_ADD, 0x0141_9460, [0x56 0x57 0x48 0x83 0xec 0x28 0x48 0x89 0xd6 0x45 0x84 0xc0 0x74 0x0e 0x48 0x89 0xcf 0x48 0x89 0xf1 0xe8 0x37 0x00 0x00]);
site!(
    /// `void SubtitleMgr_Remove(mgr, u32 id, u32 0)`: takes a subtitle down early (lock-free queue).
    SUBTITLE_REMOVE, 0x0116_F130, [0x8b 0x41 0x6c 0x44 0x8b 0x49 0x68 0x44 0x39 0xc8 0x74 0x1c 0x44 0x8d 0x50 0x01 0xf0 0x44 0x0f 0xb1 0x51 0x6c 0x75 0xef]);
pub mod subtitle {
    pub const REC_SIZE: usize = 96;
    /// `u32` display mode. The manager keeps each record behind a 16-byte header and draws an
    /// entry only if its mode (record +0x3C) is 1, or the two speaker entity handles (record
    /// +0x2C, +0x30; [`super::SUBTITLE_REC_INIT`] leaves both null, 0x1FFFF) name live entities.
    /// The game's dialogue sets 2 and has speakers; a line with no speaker needs 1 (the init
    /// value 0 and 2 are queued but never drawn; BUG-16, 2026-11-30).
    pub const MODE: usize = 0x3C;
    pub const MODE_SHOWN: u32 = 1;
    /// The kind the game's own scripted lines use.
    pub const KIND: i32 = 7;
    /// The style value the game's scripted-line callers pass. Its spoken (ambient) dialogue
    /// lines carry `0x5F09_CD25` and kind 1 instead; neither made a mod line draw (BUG-16).
    pub const STYLE: u32 = 0xB5EE_7624;
    /// `u32` flags (the init leaves 0). 512 lets a line through the manager's update without
    /// speakers: with the game's Subtitles option "On" its candidate filter keeps only lines with
    /// live speaker entities or this bit, and with the other settings it skips the line's start
    /// delay. The game's own dialogue lines carry 0x4000_1084 (0x400 once shown). Necessary but
    /// not sufficient on its own: see [`FLAG_NO_POSITION`].
    pub const FLAGS: usize = 0x4C;
    pub const FLAG_NO_SPEAKER: u32 = 0x200;
    /// `u32` flag 0x4000: a line with no position (the game's dialogue sets it, with a zero
    /// position, for lines its audio marks as non-positional). With the Subtitles option "On"
    /// the manager gives every line an audibility (record `+0x44`, float): 1.0 for a line with
    /// this bit, else `clamp((35^2 - d^2) / 35^2, 0, 1)` with `d` the camera's distance to the
    /// speaker or, with no speaker, to the record's position (`+0x00`, zero = the world origin).
    /// Only lines above 0.01 get a display handle, so a mod line without this bit is never
    /// drawn away from the origin (BUG-16, 2026-11-30).
    pub const FLAG_NO_POSITION: u32 = 0x4000;
}

// --- Map blips -----------------------------------------------------------------------------------------

site!(
    /// `BlipMgr* Blip_GetMgr()`: `mov rax, [rip+X]; ret`, X = [`BLIP_MGR`].
    BLIP_MGR_READ, 0x00C1_A840, [0x48 0x8b 0x05 0x89 0x03 0xd8 0x08 0xc3]);
pub const BLIP_MGR: u32 = 0x0999_ABD0;
site!(
    /// `Blip* Blip_Create(mgr, u32 typeHash, Provider** where)`: takes a blip from the pool, gives it
    /// the position provider (`*where` becomes 0 once the blip owns it) and its type's look. Null
    /// if the pool is full or the game has no such type. What the map waypoint and the
    /// add-blip script commands run.
    BLIP_CREATE, 0x00C1_C150, [0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x28 0x49 0x83 0x38 0x00 0x0f 0x84 0x01 0x01 0x00 0x00 0x49 0x89 0xc9 0x48 0x8b]);
site!(
    /// In [`BLIP_CREATE`]: `mov rcx, [rip+X]`, X = [`BLIP_POOL`] (the blip pool: `u32` capacity at
    /// +12, used count at +16).
    BLIP_POOL_READ, 0x00C1_C166, [0x48 0x8b 0x0d 0xbb 0xa6 0xfa 0x06]);
pub const BLIP_POOL: u32 = 0x07BC_6828;
site!(
    /// `Blip* Blip_FromId(mgr, u32 id)`: null if no live blip has the id.
    BLIP_FROM_ID, 0x00C1_A850, [0x56 0x48 0x83 0xec 0x30 0x48 0x8d 0x74 0x24 0x28 0x49 0x89 0xf0 0xe8 0x0e 0x00 0x00 0x00 0x48 0x8b 0x06 0x48 0x83 0xc4]);
site!(
    /// `void Blip_Remove(mgr, Blip*)`: marks the blip for removal ([`blip::REMOVING`]); the manager
    /// frees it shortly after.
    BLIP_REMOVE, 0x001F_1400, [0x56 0x48 0x83 0xec 0x20 0x48 0x8b 0x01 0x48 0x89 0xd6 0xff 0x50 0x40 0x48 0x85 0xf6 0x74 0x12 0x0f 0xb6 0x86 0x4a 0x01]);
site!(
    /// In the point-blip script command: `lea rcx, [rip+X]; mov [rax], rcx; mov word [rax+8], 0x168;
    /// vmovaps [rax+0x10], xmm0`, the point provider's construction, X = [`BLIP_POINT_VTABLE`].
    BLIP_POINT_PROVIDER, 0x029E_9980, [0x48 0x8d 0x0d 0x09 0x67 0xcf 0x03 0x48 0x89 0x08 0x66 0xc7 0x40 0x08 0x68 0x01 0xc5 0xf8 0x29 0x40 0x10]);
pub const BLIP_POINT_VTABLE: u32 = 0x066E_0090;
site!(
    /// `u32* Map_WaypointBlipType()`: `mov eax, 0x118; add rax, [rip+X]; ret`; the map state X
    /// ([`MAP_STATE`]) + [`MAP_WAYPOINT_TYPE`] holds the blip type of the player's waypoint.
    MAP_WAYPOINT_TYPE_READ, 0x0584_2DA0, [0xb8 0x18 0x01 0x00 0x00 0x48 0x03 0x05 0xb4 0x94 0xcb 0x01 0xc3]);
pub const MAP_STATE: u32 = 0x074F_C260;
pub const MAP_WAYPOINT_TYPE: usize = 0x118;
site!(
    /// In `Blip_SetTypeFromData`: `movzx edx, word [rip+X]; mov rcx, [rip+Y]`, X =
    /// [`BLIP_TYPE_COUNT`], Y = [`BLIP_TYPES`]: the blip types, [`blip::TYPE_ENTRY`] bytes each,
    /// sorted by their `u32` hash.
    BLIP_TYPES_READ, 0x02A5_75E8, [0x0f 0xb7 0x15 0x19 0x34 0xf4 0x06 0x48 0x8b 0x0d 0x0a 0x34 0xf4 0x06]);
pub const BLIP_TYPES: u32 = 0x0999_AA00;
pub const BLIP_TYPE_COUNT: u32 = 0x0999_AA08;
site!(
    /// `void Blip_SetName(Blip*, const Name* {char* text, u32 label})`: the name the map shows
    /// (copied; queued until the blip is applied).
    BLIP_SET_NAME, 0x00C1_B770, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x8a 0x81 0x4b 0x01 0x00 0x00 0x48 0x89 0xd7 0x48 0x89 0xce 0x3c 0x01 0x74 0x4b 0xb9]);
site!(
    /// `Name* BlipName_FromText(Name* out, const char* utf8, bool 1)`: a name holding its own copy
    /// of a literal text (free it with [`BLIP_NAME_FREE`]).
    BLIP_NAME_FROM_TEXT, 0x0375_E010, [0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x28 0x48 0x89 0xd6 0x48 0x89 0xcf 0x31 0xc9 0xba 0xff 0xff 0xff 0xff 0x44 0x89]);
site!(
    /// `void BlipName_Free(Name*)`.
    BLIP_NAME_FREE, 0x00C1_B950, [0x56 0x48 0x83 0xec 0x20 0x31 0xd2 0x48 0x89 0xce 0xe8 0x11 0x00 0x00 0x00 0x48 0x8b 0x0e 0x48 0x83 0xc4 0x20 0x5e 0xe9]);
site!(
    /// `void Blip_AddStyle(Blip*, u32 typeHash)`: layers another entry of the blip type table over
    /// the blip's look (the game's styles: colours, flashing, size and the like are such entries).
    BLIP_ADD_STYLE, 0x00C1_BB10, [0x56 0x57 0x48 0x83 0xec 0x28 0x8a 0x81 0x4b 0x01 0x00 0x00 0x89 0xd6 0x48 0x89 0xcf 0x3c 0x01 0x75 0x2e 0x0f 0xb7 0x15]);
site!(
    /// `void Blip_RemoveStyle(Blip*, u32 typeHash)`.
    BLIP_REMOVE_STYLE, 0x017F_70E0, [0x56 0x57 0x48 0x83 0xec 0x28 0x8a 0x81 0x4b 0x01 0x00 0x00 0x3c 0x01 0x75 0x0b 0x48 0x83 0xc4 0x28 0x5f 0x5e 0xe9 0xa5]);
site!(
    /// `bool Blip_SetType(Blip*, u32 typeHash)`: replaces the blip's base type.
    BLIP_SET_TYPE, 0x02A5_7580, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x8a 0x81 0x4b 0x01 0x00 0x00 0x89 0xd6 0x48 0x89 0xcf 0x3c 0x01 0x75 0x20 0x8b 0x4f]);
site!(
    /// In the radius-blip script command: `lea rcx, [rip+X]; mov [rax+0x18], bl; mov [rax], rcx;
    /// vmovaps [rax+0x20], xmm1; vmovaps [rax+0x30], xmm0; mov word [rax+0x40], 0x168`, the area
    /// provider (vtable X = [`BLIP_RADIUS_VTABLE`]): a circle of a radius around a point.
    BLIP_RADIUS_PROVIDER, 0x044F_8CAA, [0x48 0x8d 0x0d 0x0f 0xbb 0x12 0x02 0x88 0x58 0x18 0x48 0x89 0x08 0xc5 0xf8 0x29 0x48 0x20 0xc5 0xf8 0x29 0x40 0x30]);
pub const BLIP_RADIUS_VTABLE: u32 = 0x0662_47C0;
site!(
    /// `void Waypoint_Set(WaypointMgr*, const float* xy, float z (xmm2), 0)`: sets the player's map
    /// waypoint (its blip and the route to it), as picking a point on the map does.
    WAYPOINT_SET, 0x022E_06E0, [0x48 0x83 0xec 0x38 0xc5 0xfb 0x10 0x02 0x48 0x8d 0x54 0x24 0x28 0x4d 0x89 0xc8 0xc5 0xfb 0x11 0x02 0xc5 0xfa 0x11 0x52]);
site!(
    /// `void Waypoint_Clear(WaypointMgr*, u32 0)`.
    WAYPOINT_CLEAR, 0x022A_DAA0, [0x41 0x89 0xd1 0x31 0xd2 0x45 0x31 0xc0 0xe9 0x43 0x00 0x00 0x00]);
pub mod blip {
    pub const TYPE_ENTRY: usize = 40;
    /// The area provider: vtable, 0, `u64` [`ENTITY_FLAGS`] at +16, a byte at +24, float4 centre at
    /// +32, the radius in all four lanes at +48, `u16` [`POINT_TAG`] at +64 and the byte 2 at +66.
    pub const RADIUS_SIZE: usize = 80;
    pub const ENTITY_FLAGS_AT: usize = 16;
    pub const ENTITY_FLAGS: u64 = 0x1_0000_0000;
    pub const RADIUS_CENTRE: usize = 32;
    pub const RADIUS_EXTENT: usize = 48;
    pub const RADIUS_TAG_AT: usize = 64;
    pub const RADIUS_MODE_AT: usize = 66;
    pub const RADIUS_MODE: u8 = 2;
    /// The blip name block: text pointer, then the `u32` label.
    pub const NAME_SIZE: usize = 16;
    pub const NAME_LABEL: usize = 8;
    /// In a blip: `u32` count and pointer of its type-table hashes: the base type first, then the
    /// styles layered over it (filled in once the blip manager has taken the blip up).
    pub const STYLE_COUNT: usize = 68;
    pub const STYLES: usize = 72;
    /// The point provider: vtable, `u16` [`POINT_TAG`] at +8, float4 world position at +16.
    pub const POINT_SIZE: usize = 32;
    pub const POINT_TAG_AT: usize = 8;
    pub const POINT_TAG: u16 = 0x168;
    pub const POINT_POS: usize = 16;
    /// Provider vtable slot of its `void Delete(self, bool free)`.
    pub const VT_PROVIDER_DELETE: usize = 32;
    /// In a blip: the type hash (once applied), the position provider, the id, a script
    /// reference count, the removal mark and "applied" (1 once the manager has set the blip up;
    /// until then changes are queued).
    pub const TYPE: usize = 136;
    pub const PROVIDER: usize = 176;
    pub const ID: usize = 320;
    pub const REFS: usize = 329;
    pub const REMOVING: usize = 330;
    pub const APPLIED: usize = 331;
    /// In the pool: capacity and count of blips in use.
    pub const POOL_CAPACITY: usize = 12;
    pub const POOL_USED: usize = 16;
}

// --- Vehicles: repair, upright, speed, invincibility -------------------------------------------------

site!(
    /// `void SetPedIntoVehicle_Impl(CPed*, CVehicle*, bool anySeat, u32 seat)`: what the game's
    /// put-ped-in-vehicle script command runs: it clears the ped's tasks (which can otherwise keep it
    /// where it is), then seats it at once through [`SET_PED_IN_VEHICLE`].
    PED_INTO_VEHICLE, 0x04C0_3280, [0x41 0x57 0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x38 0x44 0x89 0xcd 0x45 0x89 0xc6 0x48 0x89 0xd6 0x49 0x89 0xcf]);

site!(
    /// `void Vehicle_RequestFix(CVehicle*)`: the game's own full repair (what its heal cheat uses).
    /// The repair systems apply it on the next frame.
    VEHICLE_REQUEST_FIX, 0x01D1_B1C0, [0x56 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0x8b 0x89 0x9c 0x00 0x00 0x00 0xe8 0x6d 0xe4 0x32 0x03 0x48 0x85 0xc0 0x74 0x08]);
site!(
    /// `PartHealthComp* (u32 entityId)`: `u32` count at [`VEH_PARTS_COUNT`], 20-byte entries at
    /// `*(+VEH_PARTS)`.
    VEHICLE_PART_HEALTH, 0x0505_72A0, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x04 0x00 0x75 0x3a 0x81 0xe1 0xff 0xff 0x01 0x00 0x0f 0xaf 0x0d 0x29]);
pub const VEH_PARTS_COUNT: usize = 196;
pub const VEH_PARTS: usize = 200;
pub const VEH_PART_SIZE: usize = 20;
site!(
    /// `void PartHealth_RestoreToMax(entry)`.
    VEHICLE_PART_RESTORE, 0x03D2_E580, [0xc5 0xfa 0x10 0x09 0xe9 0xf7 0xc3 0x31 0xfc]);
site!(
    /// `ShaderParams* Entity_GetShaderParams(drawable)`; the drawable is `*(entity + ENTITY_DRAWABLE)`.
    ENTITY_SHADER_PARAMS, 0x04F5_6F90, [0x48 0x83 0xc1 0x18 0xba 0x15 0x00 0x00 0x00 0xe9 0x32 0x96 0x11 0x00]);
pub const ENTITY_DRAWABLE: usize = 0x28;

// --- Native RAGE9 Skeleton, Drawables, Meshlets & Shader Textures -----------------------------------

site!(
    /// `crSkeleton* CPed::GetSkeleton(CEntity*)` (`CPed::vtable[+0xA8]`).
    CPED_GET_SKELETON, 0x04E2_58A0, [0x56 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0xe8 0x43 0x00 0x00 0x00 0x48 0x85 0xc0]);
site!(
    /// `bool crSkeleton::ConvertBoneIdToIndex(crSkeleton*, u32 boneId, i32* outIdx)`.
    SKEL_CONVERT_BONE_ID_TO_IDX, 0x0007_46E0, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x38]);
site!(
    /// `u8 grcEffect::LookupVar(grcEffect*, u32 hash, u8 varType)` (1-based index, 0 = not found).
    GRC_EFFECT_LOOKUP_VAR, 0x04F2_9860, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x44 0x89 0xc3 0x89 0xd6 0x48 0x89 0xcf 0xe8]);
site!(
    /// `grcTextureView* grcInstanceData::GetTextureView(u64* data, u16 slot)`.
    GRC_INSTANCE_GET_TEXTURE_VIEW, 0x04EE_12A0, [0x48 0x8b 0x04 0xd1 0x48 0x85 0xc0 0x79 0x3c 0x48 0xb9 0xff 0xff 0xff 0xff 0xff]);
site!(
    /// `void grmShader::SetTextureBySlot(grmShader*, u16 slot, u8 varType, grcTextureView* view, usize streamingRef)`.
    GRM_SHADER_SET_TEXTURE_BY_SLOT, 0x04F6_6840, [0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x28 0x45 0x84 0xc0 0x0f 0x85 0x86 0x00]);
site!(
    /// `void grmShaderGroup::SetTextureByHash(grmShaderGroup*, u32 varHash, grcTexture* tex)`.
    GRM_SHADER_GROUP_SET_TEXTURE_BY_HASH, 0x0029_3E90, [0x41 0x57 0x41 0x56 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x30 0x0f 0xb7]);
site!(
    /// `void StreamingTexRef_AddRef(usize refPtr, u32 flag /* 0x20 */)`.
    STREAMING_TEX_REF_ADDREF, 0x000E_9BE0, [0x41 0x57 0x41 0x56 0x41 0x54 0x56 0x57 0x53 0x48 0x83 0xec 0x28 0x48 0x89 0xcb]);
site!(
    /// `void StreamingTexRef_ReleaseRef(usize refPtr, u32 flag /* 0x20 */)`.
    STREAMING_TEX_REF_RELEASE, 0x0010_8700, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x48 0x89 0xcf 0x48 0x8d 0x0d 0x2f 0x51 0xb3]);
site!(
    /// `sgaBuffer* sgaBuffer::Create(u32 elemCount, u32 elemStride, u32 memType, const SgaBufferInitData* init, u32 flags, u8 a6, u8 fmt1, u8 fmt2, const char* name)`.
    SGA_BUFFER_CREATE, 0x006E_BAA0, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x58]);

/// Native RAGE9 ped drawable, geometry, meshlet, shader, and skeleton offsets.
pub mod native_mesh {
    // CPedDrawHandler (`*(ped + ENTITY_DRAWABLE)`)
    pub const DH_DRAWABLE: usize = 0x08;
    pub const DH_RENDER_DATA_MAIN: usize = 0x150;
    pub const DH_RENDER_DATA_RENDER: usize = 0x158;
    // CPedRenderData (`*(dh + 0x158)` / `*(dh + 0x150)`)
    pub const RD_META_ARRAY: usize = 0x10;
    pub const RD_COMP_COUNT: usize = 0x1C;
    /// Per-component records (`0x110` bytes each, see `ped_outfit::RDREC_*`).
    pub const RD_COMP_RECORDS: usize = 0x20;
    pub const RD_COMP_ENTRIES: usize = 0x48;
    pub const RD_LOW_LOD_COUNT: usize = 0x170;
    pub const RD_HIDDEN_MASK: usize = 0x38C;
    // CompDrawEntry (`*(rd + 0x48) + i * 0x60`)
    pub const COMP_ENTRY_STRIDE: usize = 0x60;
    pub const COMP_DRW_LOW: usize = 0x00;
    pub const COMP_SG_LOW: usize = 0x08;
    pub const COMP_DRW_MID: usize = 0x18;
    pub const COMP_SG_MID: usize = 0x20;
    pub const COMP_DRW_HD: usize = 0x30;
    pub const COMP_SG_HD: usize = 0x38;
    pub const COMP_FLAGS: usize = 0x4B;
    // crSkeleton (`CPED_GET_SKELETON`)
    pub const SKEL_BUFFER: usize = 0x00;
    pub const SKEL_PARENT_MTX: usize = 0x08;
    pub const SKEL_NUM_SUB_SKELS: usize = 0x14;
    pub const SKEL_DATA_ARRAY: usize = 0x18;
    pub const SKEL_PRIMARY_BONES: usize = 0x1D0;
    pub const SKEL_TOTAL_BONES: usize = 0x1D4;
    pub const SKEL_ACTIVE_BONES: usize = 0x1D8;
    pub const TRANSFORM_V_SIZE: usize = 0x30;
    // crSkeletonData
    pub const SKEL_DATA_BONES: usize = 0x28;
    pub const SKEL_DATA_INV_JOINTS: usize = 0x30;
    pub const SKEL_DATA_PARENTS: usize = 0x40;
    pub const SKEL_DATA_NUM_BONES: usize = 0x6C;
    pub const BONE_DATA_STRIDE: usize = 0x50;
    pub const BONE_DATA_ID_OFF: usize = 0x1C;
    // rmcDrawable
    pub const DRAWABLE_SHADER_GROUP: usize = 0x10;
    pub const DRAWABLE_LODS: usize = 0x50;
    pub const DRAWABLE_BUCKET_MASKS: usize = 0x80;
    // grmShaderGroup
    pub const SG_SHADERS: usize = 0x10;
    pub const SG_COUNT: usize = 0x18;
    // grmShader / grcEffect
    pub const SHADER_TEMPLATE: usize = 0x00;
    pub const SHADER_DATA: usize = 0x10;
    pub const EFFECT_LOCAL_COUNT: usize = 0x04;
    pub const EFFECT_LOCALS: usize = 0x50;
    // grmLod
    pub const LOD_MODELS: usize = 0x00;
    pub const LOD_COUNT: usize = 0x08;
    // grmModel
    pub const MODEL_GEOMS: usize = 0x08;
    pub const MODEL_GEOM_COUNT: usize = 0x10;
    pub const MODEL_MATRIX_COUNT: usize = 0x14;
    pub const MODEL_SHADER_IDX: usize = 0x20;
    pub const MODEL_MASK: usize = 0x34;
    pub const MODEL_FLAGS: usize = 0x35;
    // grmGeometry
    pub const GEOM_VB: usize = 0x08;
    pub const GEOM_IB: usize = 0x10;
    pub const GEOM_VDECL: usize = 0x20;
    pub const GEOM_PRESKIN: usize = 0x38;
    pub const GEOM_MESHLET: usize = 0x40;
    // grcVertexBuffer (`sgaBuffer` subclass)
    pub const VB_VERT_COUNT: usize = 0x08;
    pub const VB_STRIDE: usize = 0x0C;
    pub const VB_GPU_ADDR: usize = 0x18;
    pub const VB_D3D_RES: usize = 0x20;
    pub const VB_VIEW: usize = 0x28;
    pub const VB_GPU_VA: usize = 0x38;
    pub const VB_CHANNEL_LAYOUT: usize = 0x40;
    // VertexChannelLayout (`*(grcVertexBuffer + 0x40)`)
    pub const VCL_OFFSETS: usize = 0x00;
    pub const VCL_STRIDES: usize = 0xD0;
    pub const VCL_PRESENT: usize = 0x104;
    pub const VCL_VERT_COUNT: usize = 0x138;
    // grcIndexBuffer
    pub const IB_INDEX_COUNT: usize = 0x08;
    pub const IB_STRIDE: usize = 0x0C;
    pub const IB_GPU_ADDR: usize = 0x38;
    // grcVertexDeclaration
    pub const VDECL_ATTR_MASK: usize = 0x08;
    pub const VDECL_FORMATS: usize = 0x18;
    pub const VDECL_ELEM_OFFSETS: usize = 0x118;
    // MeshletData (`*(grmGeometry + 0x40)`)
    pub const MD_BUFFER: usize = 0x00;
    pub const MD_HEADER: usize = 0x08;
    // sgaBuffer (`*(MeshletData + 0x00)`)
    pub const SGA_BUF_ELEM_COUNT: usize = 0x08;
    pub const SGA_BUF_STRIDE: usize = 0x0C;
    pub const SGA_BUF_FLAGS: usize = 0x0E;
    pub const SGA_BUF_TYPE_FMT: usize = 0x10;
    pub const SGA_BUF_CPU_PTR: usize = 0x18;
    pub const SGA_BUF_D3D_RES: usize = 0x20;
    pub const SGA_BUF_VIEW: usize = 0x28;
    pub const SGA_BUF_GPU_ADDR: usize = 0x38;
    pub const SGA_VIEW_SRV_DESC: usize = 0x18;
    // Standard sampler JOAAT hashes
    pub const HASH_DIFFUSE_TEX: u32 = 0xC8E8_C282;
    pub const HASH_BUMP_TEX: u32 = 0xD7C3_8241;
    pub const HASH_SPEC_TEX: u32 = 0xC1C0_1CC4;
    // GTA VI 32-bit lowercase JOAAT humanoid body bone IDs
    pub const BONE_ROOT: u32 = 0x6686_685C;
    pub const BONE_PELVIS: u32 = 0x8133_DE19;
    pub const BONE_SPINE0: u32 = 0x41E5_D6A1;
    pub const BONE_SPINE1: u32 = 0xE072_93B0;
    pub const BONE_SPINE2: u32 = 0xF242_374F;
    pub const BONE_SPINE3: u32 = 0x2B3F_A955;
    pub const BONE_SPINE4: u32 = 0xFA0C_C6E4;
    pub const BONE_SPINE5: u32 = 0xA54D_1D66;
    pub const BONE_NECK0: u32 = 0x216B_0232;
    pub const BONE_NECK1: u32 = 0x5F05_7D66;
    pub const BONE_NECK2: u32 = 0x4F97_DE8B;
    pub const BONE_NECK3: u32 = 0x7A87_3469;
    pub const BONE_HEAD: u32 = 0x34C5_3E77;
    pub const BONE_L_CLAVICLE: u32 = 0xFB61_FBB5;
    pub const BONE_L_UPPER_ARM: u32 = 0x3363_E579;
    pub const BONE_L_FOREARM: u32 = 0x052E_A8FA;
    pub const BONE_L_HAND: u32 = 0xA49B_BD43;
    pub const BONE_R_CLAVICLE: u32 = 0xB130_45DC;
    pub const BONE_R_UPPER_ARM: u32 = 0x0295_D8F8;
    pub const BONE_R_FOREARM: u32 = 0xB409_B89D;
    pub const BONE_R_HAND: u32 = 0xB35A_BA83;
    pub const BONE_L_THIGH: u32 = 0x3314_F242;
    pub const BONE_L_CALF: u32 = 0xAF6F_89C0;
    pub const BONE_L_FOOT: u32 = 0x3EC3_BB37;
    pub const BONE_L_TOE0: u32 = 0x7E92_B994;
    pub const BONE_R_THIGH: u32 = 0x364E_7F26;
    pub const BONE_R_CALF: u32 = 0xD1BD_2D01;
    pub const BONE_R_FOOT: u32 = 0xAFCE_3373;
    pub const BONE_R_TOE0: u32 = 0xC5AE_0503;
}
/// Shader params: the vehicle's own dirt level (f32 0..1, what [`SET_VEHICLE_DIRT_LEVEL`] writes).
pub const SHADER_DIRT: usize = 0x678;
site!(
    /// `VehicleDamageComp* (u32 entityId)`: wheels, damage and the top-speed modifier.
    VEHICLE_DAMAGE_COMPONENT, 0x04DB_7A10, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x04 0x00 0x75 0x33 0x81 0xe1 0xff 0xff 0x01 0x00 0x0f 0xaf 0x0d 0xb9]);
/// f32: the top-speed modifier in percent ([`MODIFY_VEHICLE_TOP_SPEED`]).
pub const VEH_TOP_SPEED_PCT: usize = 0x460;
site!(
    /// `void ShaderParams_SetDirt(params, float dirt (xmm1, 0..1), u8 0)`.
    SHADER_SET_DIRT, 0x0120_8100, [0x45 0x84 0xc0 0x74 0x26 0xc5 0xfa 0x11 0x89 0x7c 0x06 0x00 0x00 0xc5 0xf8 0x28 0xc1 0xc5 0xfa 0x10 0x89 0x78 0x06 0x00]);
site!(
    /// `void CVehicle::SetHeading(CVehicle*, float heading (xmm1))`: rebuilds an upright matrix around
    /// the vehicle's position. Reached through vtable slot [`VT_SET_HEADING`].
    CVEHICLE_SET_HEADING, 0x05CA_E750, [0x56 0x57 0x48 0x83 0xec 0x28 0x48 0x89 0xce 0xe8 0x12 0xbf 0xd8 0xfb 0x8b 0xbe 0x9c 0x00 0x00 0x00 0x89 0xf9 0xe8 0xa5]);
site!(
    /// `void Vehicle_PlaceOnGroundProperly(CVehicle*)`: settles the vehicle on its wheels on the ground
    /// (what the spawn cheat runs after placing a car).
    VEHICLE_PLACE_ON_GROUND, 0x01CC_8570, [0x56 0x53 0x48 0x81 0xec 0x18 0x01 0x00 0x00 0xc5 0xfa 0x10 0x05 0x57 0xe9 0x2f 0x04 0xc5 0xfb 0x10 0x0d 0x37 0x16 0x49]);
site!(
    /// `PhysicsComp* (u32 entityId)`.
    PHYSICS_COMPONENT, 0x050B_B780, [0xb8 0x11 0x05 0x00 0x00 0x48 0x8d 0x15 0x24 0x3c 0xb0 0x05 0xc4 0xe2 0x78 0xf7 0xc1 0x4c 0x69 0xc0 0x38 0x02 0x00 0x00]);
site!(
    /// `void PhysComp_SetVelocity(comp, const float4* velocity)` (m/s, world axes).
    PHYSICS_SET_VELOCITY, 0x001E_3B80, [0x56 0x57 0x48 0x83 0xec 0x48 0x48 0x8b 0x41 0x08 0x48 0x89 0xce 0x48 0x89 0xd7 0x48 0x83 0xe0 0xf0 0x48 0x8b 0x48 0x38]);
site!(
    /// `HealthComp* (u32 entityId)` (null if the entity has none yet). For vehicles, byte
    /// [`VEH_DAMAGE_PROOF`] bits [`VEH_DAMAGE_PROOF_ALL`] make the game reject all damage.
    HEALTH_COMPONENT, 0x0504_9640, [0xb8 0x11 0x05 0x00 0x00 0x48 0x8d 0x15 0x64 0x5d 0xb7 0x05 0xc4 0xe2 0x78 0xf7 0xc1 0x4c 0x69 0xc0 0x38 0x02 0x00 0x00]);
pub const VEH_DAMAGE_PROOF: usize = 0x2B0;
site!(
    /// `HealthComp* GetOrCreateHealthComponent(world, CEntity*)`, `world` = `*(u64*)ECS_WORLD`: the
    /// health component, created if the entity has none yet (vehicles get one when first damaged).
    HEALTH_COMPONENT_CREATE, 0x01A6_1C00, [0x56 0x57 0x48 0x83 0xec 0x48 0x48 0x89 0xcf 0x8b 0x8a 0x9c 0x00 0x00 0x00 0x48 0x89 0xd6 0xe8 0x29 0x7a 0x5e 0x03 0x48]);
/// In a health component: the health object; in it, the health attribute: `f32` base max health
/// (before the ped's multipliers and caps), max health, current health (a cache the game rebuilds
/// from its layers: read only).
pub const HEALTH_OBJECT: usize = 0x20;
pub const HEALTH_ATTRIBUTE: usize = 0x68;
pub const HEALTH_BASE_MAX: usize = 0x34;
pub const HEALTH_MAX: usize = 0x38;
pub const HEALTH_CURRENT: usize = 0x40;
site!(
    /// `void Ped_SetBaseMaxHealth(CPed*, f32 base)` (base in `xmm1`): what `SET_PED_MAX_HEALTH`
    /// calls with its integer; rescales the health layers so the base max is `base`.
    PED_SET_BASE_MAX_HEALTH, 0x01A4_48F0, [0x56 0x48 0x83 0xec 0x60 0xc5 0xf8 0x29 0x74 0x24 0x50 0x48 0x89 0xce 0x8b 0x89 0x9c 0x00 0x00 0x00 0xc5 0xf8 0x28 0xf1]);
site!(
    /// `RagdollComp* (u32 entityId)`: the ped's ragdoll component (null if it has none).
    /// Low 2 bits of +[`RAGDOLL_MODE`] are 0 while ragdoll is disabled at all activation gates;
    /// +[`RAGDOLL_BLOCK_FLAGS`] and +[`RAGDOLL_BLOCK_FLAGS_HARD`] are 64-bit cause-specific
    /// blocking bitsets (stored as two `u32` words each, bits 0..=32).
    RAGDOLL_COMPONENT, 0x0531_DDB0, [0x48 0x83 0xec 0x28 0xe8 0x87 0x1c 0xa8 0xff 0x48 0x85 0xc0 0x74 0x56 0x0f 0xb6 0x0d 0xeb 0x5c 0x86 0x05 0x01 0xc9 0x48]);
site!(
    /// `u32 (u32 entityId)`: the ped's default ragdoll mode (1 or 2) for the low 2 bits of
    /// `RagdollComp + RAGDOLL_MODE`.
    RAGDOLL_DEFAULT_MODE, 0x00A1_78A0, [0x48 0x83 0xec 0x28 0xe8 0xa7 0x18 0x44 0x04 0x8a 0x40 0x2b 0xa8 0x02 0x0f 0x94 0xc1 0x08 0xc1 0xb8 0x02 0x00 0x00 0x00]);
pub const RAGDOLL_BLOCK_FLAGS: usize = 0x5AC;
pub const RAGDOLL_BLOCK_FLAGS_HI: usize = 0x5B0;
pub const RAGDOLL_BLOCK_FLAGS_HARD: usize = 0x5B4;
pub const RAGDOLL_BLOCK_FLAGS_HARD_HI: usize = 0x5B8;
pub const RAGDOLL_BLOCK_ALL_LO: u32 = 0xFFFF_FFFF;
pub const RAGDOLL_BLOCK_ALL_HI: u32 = 1;
pub const RAGDOLL_MODE: usize = 0x648;
pub const RAGDOLL_MODE_MASK: u32 = 3;
pub const RAGDOLL_BLOCKED: u32 = 1 << 1;
/// In the shader parameters ([`ENTITY_SHADER_PARAMS`]) of a vehicle: the `f32` r, g, b (0..1) that
/// [`SET_VEHICLE_TINT_RGB`] writes.
pub const VEHICLE_TINT: usize = 0x154;
site!(
    /// `PartsComp* (u32 entityId)`: a vehicle's part state component (null on vehicles the game
    /// didn't set up with one, e.g. VIper-spawned ones): +[`PARTS_COUNT`] `u32` count of the parts
    /// the vehicle has, +[`PARTS_LIST`] their 40-byte entries; an entry's `+8` points at the part's
    /// shared definition, whose `+16` is the part hash [`GET_VEHICLE_PART_STATE`] takes.
    VEHICLE_PARTS_COMPONENT, 0x04E9_DBE0, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x04 0x00 0x75 0x3a 0x81 0xe1 0xff 0xff 0x01 0x00 0x0f 0xaf 0x0d 0xe9]);
pub const PARTS_COUNT: usize = 0x6C;
pub const PARTS_LIST: usize = 0x70;
pub const PART_ENTRY_SIZE: usize = 40;
pub const PART_ENTRY_DEF: usize = 8;
pub const PART_DEF_HASH: usize = 16;
/// More parts than this means the component isn't what VIper expects: it is not read.
pub const PARTS_MAX: u32 = 64;
site!(
    /// `AppearanceComp* (u32 entityId)`: a vehicle's customisation / appearance component (null on
    /// vehicles without one): +[`APPEARANCE_ALLOWED_COUNT`] `u32` count of allowed item definitions,
    /// +[`APPEARANCE_ALLOWED_LIST`] array of `*const ItemDef` pointers. Each definition has a
    /// `usable` flag (`== 1`) at +[`APPEARANCE_ITEM_DEF_USABLE`], its item hash at
    /// +[`APPEARANCE_ITEM_DEF_HASH`], and its slot/type id at +[`APPEARANCE_ITEM_DEF_SLOT`].
    VEHICLE_APPEARANCE_COMPONENT, 0x04E6_8150, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x04 0x00 0x75 0x3a 0x81 0xe1 0xff 0xff 0x01 0x00 0x0f 0xaf 0x0d 0x79]);
pub const APPEARANCE_ALLOWED_COUNT: usize = 772;
pub const APPEARANCE_ALLOWED_LIST: usize = 776;
pub const APPEARANCE_INSTALLED: usize = 656;
pub const APPEARANCE_INSTALLED_COUNT: usize = 12;
pub const APPEARANCE_INSTALLED_LIST: usize = 16;
pub const APPEARANCE_INSTALLED_MAX: u32 = 256;
pub const APPEARANCE_ITEM_DEF_USABLE: usize = 25;
pub const APPEARANCE_ITEM_DEF_HASH: usize = 32;
pub const APPEARANCE_ITEM_DEF_SLOT: usize = 40;
/// More allowed items than this means the component isn't what VIper expects: it is not read.
pub const APPEARANCE_ITEMS_MAX: u32 = 512;
/// The entity-component world the component functions take (a game global; checked for null).
pub const ECS_WORLD: u32 = 0x0AB5_6E30;
pub const VEH_DAMAGE_PROOF_ALL: u8 = 0b111;

site!(
    /// `PedComponent51* (u32 entityId)`: +[`PED_VEHICLE_INFO`] points at the ped's in-vehicle info.
    PED_COMPONENT_51, 0x04DA_6540, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x06 0x00 0x75 0x3a]);
pub const PED_VEHICLE_INFO: usize = 0x1080;
/// In-vehicle info: flags (bit [`VEHICLE_INFO_IN_VEHICLE`]) and the vehicle's entity id.
pub const VEHICLE_INFO_FLAGS: usize = 180;
pub const VEHICLE_INFO_IN_VEHICLE: u8 = 2;
pub const VEHICLE_INFO_VEHICLE_ID: usize = 248;
site!(
    /// `PedVehicleComponent* (u32 entityId)` without creating it. Set synchronously by
    /// [`SET_PED_IN_VEHICLE`]: flags bit 0x20 = seated, +2200 = that `CVehicle*`.
    PED_COMPONENT_71, 0x04DD_7540, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x06 0x00 0x75 0x3a 0x81 0xe1]);
pub const PED_VEHCOMP_FLAGS: usize = 16;
pub const PED_VEHCOMP_IN_VEHICLE: u32 = 0x20;
pub const PED_VEHCOMP_VEHICLE: usize = 2200;

// =================================================================================================
// Weapons
// =================================================================================================

site!(
    /// `void EntityToScriptHandle(CEntity*, Handle16* out, int mode)`; natives use mode 2.
    ENTITY_TO_SCRIPT_HANDLE, 0x002A_6520, [0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x38 0xc5 0xf8 0x57 0xc0 0x48 0x89 0xd6]);
site!(
    /// `Rec* ItemDefRegistry_FindByHash(registry, u32 joaat)`: every item the game defines, loaded
    /// or not. `rec + ITEMDEF_REC_TYPE` is the item type ([`ITEM_TYPE_WEAPON`] for weapons).
    ITEMDEF_FIND, 0x00B1_ED80, [0x56 0x57 0x48 0x83 0xec 0x28 0x89 0xd6 0x48 0x89 0xcf 0xe8 0x80 0xfb 0xe1 0xff]);
site!(
    /// `mov rax, [rip+X]` in `ItemDef_GetPlacementRule`: X ([`ITEMDEF_REGISTRY`]) holds the item
    /// definition registry.
    ITEMDEF_REGISTRY_READ, 0x0333_9ED9, [0x48 0x8b 0x05 0xc0 0xd6 0x87 0x07]);
pub const ITEMDEF_REGISTRY: u32 = 0x0ABB_75A0;
/// The registry's entry array (`*(registry + ITEMDEF_ENTRIES)`, sorted by hash), its `u16` count, and
/// the entry size; the record [`ITEMDEF_FIND`] returns is `entry + ITEMDEF_ENTRY_REC`.
pub const ITEMDEF_ENTRIES: usize = 0x58;
pub const ITEMDEF_COUNT: usize = 0x60;
pub const ITEMDEF_ENTRY_SIZE: usize = 104;
pub const ITEMDEF_ENTRY_REC: usize = 8;
/// Weapon items the game hides from players.
pub const HIDDEN_WEAPONS: [u32; 3] = [0x86C4_F67D, 0x0621_0773, 0x3858_6BE1];
site!(
    /// `bool ItemDef_GetNameLabel(u32 itemHash, u32* outLabel, bool pickupVariant)`: the text label of an
    /// item's display name (for [`TEXT_GET_STRING`]); pass `false` for the name the HUD shows.
    ITEMDEF_NAME_LABEL, 0x0306_1EF0, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x44 0x89 0xc3 0x48 0x89 0xd7 0x89 0xce 0x89 0x0a 0xe8 0x0a 0xca 0x8d 0xfd 0x84 0xc0]);
site!(
    /// `bool Inventory_CanAddWeapon(inv + QUERY, WeaponInfo*, bool 0)`: whether the ped can take the
    /// weapon now (it has an item, fits a slot, isn't owned already).
    INV_CAN_ADD_WEAPON, 0x02EC_72C0, [0x41 0x57 0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x48 0x8b 0x6a 0x20 0x48 0x89 0xce 0x48 0x8b 0x0d 0xc7 0x02 0xcf]);
/// WeaponInfo: `*(info + WEAPON_INFO_DATA) + WEAPON_DATA_GROUP` is the weapon group hash.
pub const WEAPON_INFO_DATA: usize = 0x10;
pub const WEAPON_DATA_GROUP: usize = 0x2C;
site!(
    /// `bool Inventory_HasCarryRoom(inv + QUERY, WeaponInfo*, ItemKey* replacing, bool)`: whether
    /// the ped may carry one more weapon of the weapon's carry kind. [`INV_ADD_WEAPON`] refuses a
    /// weapon without room: this is the limit behind "one weapon per wheel slot".
    INV_CARRY_ROOM, 0x0161_4B50, [0x41 0x57 0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x81 0xec 0xf8 0x01 0x00 0x00 0x48 0x85 0xd2 0x0f 0x84 0x9b 0x00 0x00 0x00]);
site!(
    /// In [`INV_CARRY_ROOM`]: `mov r14, [rdx + WEAPON_INFO_WEAPON]; mov rbx, rdx; test r14, r14`.
    INV_CARRY_WEAPON_READ, 0x0161_4B68, [0x4c 0x8b 0x72 0x28 0x48 0x89 0xd3 0x4d 0x85 0xf6]);
site!(
    /// In [`INV_CARRY_ROOM`]: `mov rax, [r14 + WEAPON_INFO_DATA]; mov edi, -1; mov eax, [rax +
    /// WEAPON_DATA_CARRY_KIND]; cmp eax, 1; je; cmp eax, 2; je`: the carry kind picks the limit;
    /// kinds other than 1, 2 and 3 have none.
    INV_CARRY_KIND_READ, 0x0161_4BC0, [0x49 0x8b 0x46 0x10 0xbf 0xff 0xff 0xff 0xff 0x8b 0x40 0x30 0x83 0xf8 0x01 0x74 0x73 0x83 0xf8 0x02 0x74 0x41]);
site!(
    /// In [`INV_CARRY_ROOM`]: `mov edi, eax; sub edi, [rsi + limit]`, the kind-1 carry limit
    /// ([`inventory::CARRY_LIMITS`]`[0]`); there is room while the kind's count is below it.
    INV_CARRY_LIMIT1_READ, 0x0161_4CD2, [0x89 0xc7 0x2b 0xbe 0x44 0x02 0x00 0x00]);
site!(
    /// As [`INV_CARRY_LIMIT1_READ`], for kind 2 ([`inventory::CARRY_LIMITS`]`[1]`).
    INV_CARRY_LIMIT2_READ, 0x0161_4C37, [0x89 0xc7 0x2b 0xbe 0x38 0x02 0x00 0x00]);
site!(
    /// As [`INV_CARRY_LIMIT1_READ`], for kind 3 ([`inventory::CARRY_LIMITS`]`[2]`).
    INV_CARRY_LIMIT3_READ, 0x0161_4BF6, [0x89 0xc7 0x2b 0xbe 0x34 0x02 0x00 0x00]);
site!(
    /// In the inventory's reset: `mov edx, [rsi + default3]; mov rcx, rsi; call SetCarryLimit3;
    /// mov edx, [rsi + default2]`: the reset sets the kind-3 and kind-2 limits back to
    /// [`inventory::CARRY_DEFAULTS`] (kind 2 through a tail call to `SetCarryLimit2`).
    INV_CARRY_DEFAULTS_READ, 0x01AA_C848, [0x8b 0x96 0x3c 0x02 0x00 0x00 0x48 0x89 0xf1 0xe8 0x7a 0x00 0x00 0x00 0x8b 0x96 0x40 0x02 0x00 0x00]);
site!(
    /// `mov eax, [rcx + max3]; mov rsi, rcx; mov r8b, 1` at +0x14 in `void
    /// Inventory_SetCarryLimit3(inv + QUERY, i32 n)` (0x01AA_C8D0), which sets the kind-3 limit to
    /// `n` clamped to `0..=max` ([`inventory::CARRY_MAXIMA`]`[1]`) and then drops the weapons of
    /// that kind beyond it. A ped script command and the inventory's reset call it.
    INV_CARRY_MAX3_READ, 0x01AA_C8E4, [0x8b 0x81 0x4c 0x02 0x00 0x00 0x48 0x89 0xce 0x41 0xb0 0x01]);
site!(
    /// As [`INV_CARRY_MAX3_READ`], in `Inventory_SetCarryLimit2` (0x01AA_CA00, max
    /// [`inventory::CARRY_MAXIMA`]`[0]`), which only the reset calls.
    INV_CARRY_MAX2_READ, 0x01AA_CA14, [0x8b 0x81 0x50 0x02 0x00 0x00 0x48 0x89 0xce 0x41 0xb0 0x01]);
/// WeaponInfo: `*(info + WEAPON_INFO_WEAPON)` is the weapon's shared info (items that are variants
/// of one weapon share it); `*(that + WEAPON_INFO_DATA) + WEAPON_DATA_CARRY_KIND` is its `u32`
/// carry kind (1, 2 or 3 are limited, see [`inventory::CARRY_LIMITS`]).
pub const WEAPON_INFO_WEAPON: usize = 0x28;
pub const WEAPON_DATA_CARRY_KIND: usize = 0x30;
/// Weapon groups (joaat of the group name), in the weapon wheel's order.
pub const WEAPON_GROUPS: [(u32, &str); 13] = [
    (0x451B_04BC, "Machine gun"),
    (0x18D5_FA97, "Pistol"),
    (0xDC8F_B3E9, ""),
    (0xBE5B_8969, "Revolver"),
    (0x39D5_C192, "Rifle"),
    (0x3343_1399, "Shotgun"),
    (0xC6E9_A5C5, "SMG"),
    (0xB7BB_D827, "Sniper"),
    (0xD493_21D4, "Melee"),
    (0xDCE4_BB7D, ""),
    (0x5C4C_5883, "Thrown"),
    (0xA27A_4F9F, "Heavy"),
    (0x2926_8262, "Stun gun"),
];

/// In an item-definition record: the item's name hash (u32) and its type hash (u32).
pub const ITEMDEF_REC_HASH: usize = 0x08;
pub const ITEMDEF_REC_TYPE: usize = 0x10;
/// `joaat("weapon")`, the item type of weapons.
pub const ITEM_TYPE_WEAPON: u32 = 0xE68A_4A98;
site!(
    /// `WeaponInfo* WeaponInfo_FindByHash(u32 joaat)`. Only weapons whose info has been loaded are
    /// found, so it doesn't tell whether the game has a weapon; use [`ITEMDEF_FIND`] for that.
    WEAPON_INFO_FIND, 0x0008_1790, [0x41 0x57 0x41 0x56 0x41 0x54 0x56 0x57 0x53 0x48 0x83 0xec 0x28 0x85 0xc9 0x0f]);
site!(
    /// `Inventory* Inventory_Get(u32 entityId)`; null if the ped has none.
    INVENTORY_GET, 0x050A_B0D0, [0x48 0x83 0xec 0x28 0xe8 0x17 0x00 0x00 0x00 0x48 0x85 0xc0 0x74 0x09 0x48 0x8b]);
site!(
    /// `void Inventory_AddWeapon(inv+QUERY, u32* outTxn, WeaponGiveReq*, Callback*)`: how pickups add
    /// a weapon item. Queued; `txn == 0` means refused.
    INV_ADD_WEAPON, 0x02EE_4C60, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x81 0xec 0xd8]);
site!(
    /// `void Inventory_AddItemsByHash(inv, u32* outTxnId, u32 hash, i64 count, u32 reason, u8* flags)`
    /// (`inv` = `*(inventory + QUERY + 8)`): adds `count` of a stackable item (an ammo type) as a
    /// queued transaction, placed where the inventory has room.
    INV_ADD_ITEMS, 0x02EC_47E0, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x81 0xec 0x48 0x03 0x00 0x00]);
site!(
    /// `Txn* Inventory_BeginTxn(inv, u32 reason, u8 0)` (`inv` = `*(inventory + QUERY + 8)`): starts an
    /// inventory transaction; ops are added to it, then [`INV_SUBMIT_TXN`] queues it.
    INV_BEGIN_TXN, 0x02EC_2410, [0x48 0x83 0xec 0x28 0x89 0xd0 0x48 0x8d 0x54 0x24 0x27 0x44 0x88 0x02 0x41 0x89 0xc0]);
site!(
    /// `bool InvTxn_AddRemove(Txn*, RemoveOp*, u8 0)`: adds "remove `count` of the item with this key"
    /// to a transaction (copies the op). See [`inventory::REMOVE_OP_SIZE`] for the op's fields.
    INV_TXN_REMOVE, 0x01D8_2990, [0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x68 0x48 0x8d 0x44 0x24 0x2f 0x48 0x89 0xce 0x44 0x88 0x00]);
site!(
    /// `void Inventory_SubmitTxn(inv, u32* outTxnId, Txn** txn)`: queues the transaction (or frees an
    /// empty one); the inventory applies it a moment later.
    INV_SUBMIT_TXN, 0x00DA_ABA0, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x48 0x89 0xd6 0x49 0x8b 0x10]);
site!(
    /// `lea rdi, [rip+X]` in the SET_CAM_ACTIVE handler: X ([`SCRIPT_LOCK`]) is the script lock every
    /// command handler takes (recursive; [`LOCK_ENTER`] / [`LOCK_LEAVE`]).
    SCRIPT_LOCK_READ, 0x03CD_64AF, [0x48 0x8d 0x3d 0x2a 0xe0 0xdf 0x06]);
pub const SCRIPT_LOCK: u32 = 0x0AAD_44E0;
site!(
    /// `camScriptDirector* GetScriptCamDirector()`: the director that owns and renders script
    /// cameras (`mov rax, [rip+X]; ret`).
    CAM_SCRIPT_DIRECTOR, 0x04EE_7630, [0x48 0x8b 0x05 0xb9 0x76 0xb1 0x04 0xc3]);
site!(
    /// `i32 camScriptDirector::CreateCamera(dir, u32 metadata)` -> camera handle, -1 on failure.
    /// It first refuses unless the game is inside its script update (`cmp byte [rip+X], 1; jne`);
    /// VIper enters at [`CAM_SCRIPT_CREATE_BODY`] after building the same frame as this prologue
    /// (`push rsi; push rdi; sub rsp, 0x28`), so the check is skipped and the rest runs unchanged.
    CAM_SCRIPT_CREATE, 0x05A7_34C0, [0x56 0x57 0x48 0x83 0xec 0x28 0x80 0x3d 0xcb 0xc4 0x10 0x05 0x01 0x75 0x66 0x48 0x89 0xcf 0x89 0xd1 0xba 0x88 0xce 0x12]);
/// Offset in [`CAM_SCRIPT_CREATE`] of the code after the check (`mov rdi, rcx; mov ecx, edx; ...`).
pub const CAM_SCRIPT_CREATE_BODY: u32 = 0x0F;
site!(
    /// `void camScriptDirector::DestroyCamera(dir, i32 handle)`: deletes a camera the director owns.
    CAM_SCRIPT_DESTROY, 0x057F_3240, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x48 0x89 0xce 0x89 0xd1 0xe8 0x8f 0x77 0x34 0xfc 0x48 0x85 0xc0 0x74 0x57 0x48 0x8d]);
site!(
    /// `void camBaseDirector::StartRendering(dir, u32 blend_ms, bool)`: the director's cameras take
    /// over the screen, blending in over `blend_ms` (render state +600: 0 blending in, 1 on). The
    /// script director's own override only forwards here inside the game's script update.
    CAM_DIRECTOR_START_RENDERING, 0x05B7_EDC0, [0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x20 0x85 0xd2 0x75 0x15 0xc7 0x81 0x58 0x02 0x00 0x00 0x01 0x00 0x00 0x00]);
site!(
    /// `void camBaseDirector::StopRendering(dir, u32 blend_ms, bool)`: hands the screen back,
    /// blending out over `blend_ms` (render state 2, then 3 = off).
    CAM_DIRECTOR_STOP_RENDERING, 0x018E_DFA0, [0x41 0x57 0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x28 0x85 0xd2 0x75 0x17 0xc7 0x81 0x58 0x02 0x00 0x00 0x03 0x00]);
/// In a director: `u32` render state (0 blending in, 1 rendering, 2 blending out, 3 off).
pub const CAM_DIRECTOR_RENDER_STATE: usize = 600;
/// The metadata of the game's default script camera (joaat "DEFAULT_SCRIPTED_CAMERA").
pub const CAM_DEFAULT_SCRIPTED: u32 = 0x0192_86A9;
site!(
    /// `void Inventory_RemoveItemsByHash(inv + QUERY, u32* outTxn, u32 hash, i64 count, u32 reason, i32)`:
    /// takes up to `count` items of a definition (a weapon, an ammo type) out of the inventory, as a
    /// queued transaction. `reason` must be one of [`AMMO_SET_REASONS`]; others are refused.
    INV_REMOVE_ITEMS, 0x011F_C840, [0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x50 0x4d 0x85 0xc9 0x0f 0x84 0xac 0x00 0x00 0x00 0x8b 0xac 0x24 0xa0 0x00]);
site!(
    /// `void Inventory_AddItemsByHash_Checked(Txn* query2, u32* outTxn, u32 hash, i64 count, u32 reason, u8* flag)`:
    /// adds `count` items of a definition (any item: consumables, ammo, ...) as a queued
    /// transaction; `query2` is `*(inv + QUERY + 8)`. A pickup's non-weapon item goes in this way, with
    /// [`ITEM_ADD_REASON`] and a zero flag. `txn` stays the "none" value when refused.
    INV_ADD_ITEMS_CHECKED, 0x011F_C930, [0x4d 0x85 0xc9 0x0f 0x8f 0xa7 0x7e 0xcc 0x01 0x8b 0x05 0x41 0x04 0x94 0x09 0x89 0x02 0xc3]);
site!(
    /// `i32 Inventory_GetItemCountByHash(inv + QUERY, u32 hash)`: how many items of a definition the
    /// inventory holds (a plain read; 0 for none).
    INV_ITEM_COUNT, 0x00D1_5860, [0x56 0x57 0x48 0x81 0xec 0xf8 0x00 0x00 0x00 0x89 0xd6 0x8b 0x51 0x30 0x48 0x89 0xcf 0x85 0xd2 0x0f 0x84 0x95 0x00 0x00]);
/// The "no transaction" value the inventory writes for a refused request: a global the
/// `mov eax, [rip+X]` in [`INV_ADD_ITEMS_CHECKED`]'s signature reads (so the patcher pins it).
pub const INV_TXN_NONE: u32 = 0x0AB3_CD80;
/// The reason a pickup's item is added with ([`INV_ADD_ITEMS_CHECKED`]).
pub const ITEM_ADD_REASON: u32 = 0xBC94_03C8;
/// The reason the game's own item-count setter removes with (one of [`AMMO_SET_REASONS`]).
pub const ITEM_REMOVE_REASON: u32 = 0x3B8F_078A;
/// "Body Armor", a consumable the player uses from the inventory (found in the item registry).
pub const ITEM_BODY_ARMOR: u32 = 0xA4D3_299C;

// The local player's balances, as the game's own wallet getters read them: each takes the local
// player ped, null-checks it and its inventory (0 without either) and sums the `CURRENCY_CASH`
// items of one or more inventory slots.
site!(
    /// `i64 Wallet_LocalBank()`: the bank account (slots `0x545A_A73A` + `0x3CC9_BCDC`).
    WALLET_LOCAL_BANK, 0x00B7_C910, [0x48 0x83 0xec 0x28 0x48 0x8b 0x05 0x1d 0xa5 0xfd 0x09 0x48]);
site!(
    /// `i64 Wallet_LocalStash()`: the safehouse stash (slot `0xA176_8710`).
    WALLET_LOCAL_STASH, 0x00B7_C990, [0x48 0x83 0xec 0x28 0x48 0x8b 0x05 0x9d 0xa4 0xfd 0x09 0x48]);
site!(
    /// `i64 Wallet_LocalCash()`: the cash carried in the wallet (slot `0x96F2_DE61`).
    WALLET_LOCAL_CASH, 0x00B7_C9E0, [0x48 0x83 0xec 0x28 0x48 0x8b 0x05 0x4d 0xa4 0xfd 0x09 0x48]);
site!(
    /// `i64 Wallet_LocalTotal()`: everything the player owns, all slots together.
    WALLET_LOCAL_TOTAL, 0x00B7_CA30, [0x48 0x83 0xec 0x28 0x48 0x8b 0x05 0xfd 0xa3 0xfd 0x09 0x48]);

site!(
    /// `Item* Inventory_FindItemByDefHash(inv+QUERY, u32* hash, int* slot, int* mode)`.
    INV_FIND_ITEM_BY_DEF, 0x01AE_EB20, [0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x81 0xec 0xd0 0x00 0x00 0x00 0x48 0x89 0xd6]);
site!(
    /// `void Script_EquipPedInventoryWeapon(CPed*, u32 key[4], int, int slot, bool instant, bool force, int mode)`.
    EQUIP_INVENTORY_WEAPON, 0x04AA_3160, [0x41 0x57 0x41 0x56 0x41 0x54 0x56 0x57 0x53 0x48 0x83 0xec 0x48 0x48 0x85 0xc9]);
site!(
    /// `EquipComponent* (u32 entityId)`.
    EQUIP_COMPONENT, 0x050E_1520, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x06 0x00 0x75 0x3a 0x81 0xe1]);
site!(
    /// `bool Equip_Request(equip+0x10, key16*, u32 hand, EquipReq*)`: asks the player's equip logic
    /// to draw an inventory item into a hand.
    EQUIP_REQUEST, 0x0053_2B80, [0x48 0x83 0xec 0x68 0xc4 0xc1 0x7c 0x10 0x01 0x48 0x8d 0x44 0x24 0x30 0xc5 0xfc]);
site!(
    /// `WeaponManager* (u32 entityId)`; null if none.
    PED_WEAPON_MGR_COMPONENT, 0x04F3_A1D0, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x06 0x00 0x75 0x3a 0x81 0xe1]);
site!(
    /// `u32 EquipSlots_GetWeaponHash(slots*, u32 hand)`: what is in a hand (0 = nothing).
    EQUIP_SLOTS_GET_WEAPON_HASH, 0x00C1_73E0, [0x48 0x83 0xec 0x28 0xe8 0x17 0x00 0x00 0x00 0x48 0x89 0xc1 0x31 0xc0 0x48 0x85]);
site!(
    /// `void Script_SetPedWeaponsEnabled(Handle16*, bool)`: sets [`WEAPON_MGR_ENABLED_BIT`], without
    /// which no weapon object is created for an equip.
    PED_SET_WEAPONS_ENABLED, 0x04AA_44C0, [0x53 0x48 0x83 0xec 0x30 0x48 0x8b 0x01 0x48 0x8b 0x49 0x08 0x48 0x89 0x44 0x24]);

/// Weapon manager fields.
pub const WEAPON_MGR_EQUIP_SLOTS: usize = 0x1410;
pub const WEAPON_MGR_ENABLED: usize = 0x1454;
pub const WEAPON_MGR_ENABLED_BIT: u8 = 0x20;
/// `u32` game clock (ms) written by `PedWeaponMgr_OnWeaponFired` (`0x141FDB910`) on every shot.
pub const WEAPON_MGR_LAST_FIRED_MS: usize = 0x1848;
/// Byte whose bit 0x10 picks the equip request's mode (1 if set, else 2).
pub const WEAPON_MGR_EQUIP_MODE: usize = 0x49;

// --- A gun task for any ped (`viper::Ped::hold_gun_task`) --------------------------------------------
//
// `SET_PED_SHOOTS_AT_COORD` only steers a gun task the ped already has. The script command that
// gives one (`0xA94632D29D2D6E90`) goes through the event system, and on script-spawned peds the
// event is never accepted: the task never starts, and giving it again and again uses up a game pool.
// VIper builds the gun parent task the way that command does and sets it straight into the ped's
// task tree at the script priority, as the event system would on accepting it.

site!(
    /// `PedIntelligence* GetPedIntelligenceComponent(u32 entityId)` (ECS component 70).
    PED_INTELLIGENCE, 0x04DA_10F0, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x06 0x00 0x75 0x3a 0x81 0xe1]);
site!(
    /// `Task* TaskTree_FindActiveTaskOfType(tree, u32 type)`.
    TASK_FIND_ACTIVE_OF_TYPE, 0x04F3_EA40, [0x44 0x8b 0x41 0x10 0x41 0x83 0xf8 0xff 0x0f 0x85 0x12 0x00 0x00 0x00 0x31 0xc0]);
site!(
    /// `void Task18Params_Defaults(params* /*TASK18_PARAMS_SIZE, zeroed*/)`.
    TASK18_PARAMS_DEFAULTS, 0x0141_6270, [0x56 0x57 0x48 0x83 0xec 0x38 0xc5 0xf8 0x29 0x74 0x24 0x20 0xc5 0xfa 0x10 0x1d]);
site!(
    /// `void Task18_GunParent_ctor(mem, params*)`.
    TASK18_CTOR, 0x0141_6500, [0x41 0x57 0x41 0x56 0x56 0x57 0x53 0x48 0x81 0xec 0x20 0x01 0x00 0x00 0xc5 0xf8]);
site!(
    /// `mov rcx, [rip+X]` in the give-gun-task command: X ([`TASK_POOL`]) is the shared task pool.
    TASK_POOL_READ, 0x044D_F63A, [0x48 0x8b 0x0d 0x27 0x70 0x67 0x06]);
site!(
    /// `void TaskPool_OnAlloc(pool, mem)`, called by the inline pop when `pool + 0x18` is set.
    TASK_POOL_HOOK, 0x0004_C030, [0x41 0x57 0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x48 0x89 0xd7 0x48 0x2b]);
site!(
    /// `void TaskTree_SetTask(tree, task, u32 priority)`: task-tree vtable `+0x40`.
    TASK_TREE_SET_TASK, 0x0048_1720, [0x41 0x56 0x56 0x57 0x53 0x48 0x81 0xec 0x18 0x01 0x00 0x00 0x4c 0x8d 0x74 0x24]);
site!(
    /// The ped task tree's override of `+0x40` (what peds have live): unless the slot already holds a
    /// protected task at the guarded priority, it tail-jumps to [`TASK_TREE_SET_TASK`]; otherwise
    /// it deletes the new task.
    PED_TASK_TREE_SET_TASK, 0x0112_1D90, [0x48 0x83 0x79 0x08 0x00 0x74 0x55 0x8b 0x81 0x88 0x01 0x00 0x00 0x85 0xc0 0x41]);
site!(
    /// `void TaskTree_ClearSlot(tree, int slot)` (no-op when empty).
    TASK_TREE_CLEAR_SLOT, 0x0112_1D40, [0x89 0xd0 0x48 0x83 0x7c 0xc1 0x20 0x00 0x75 0x01 0xc3 0x48 0x8b 0x01 0x41 0x89]);
site!(
    /// `void CTaskGun_SetWeaponControllerType(CTaskGun*, u32 type)` (1 = aim, 2 = fire).
    GUN_SET_CONTROLLER_TYPE, 0x0079_F3D0, [0x39 0x91 0x00 0x01 0x00 0x00 0x75 0x01 0xc3 0x89 0x91 0x00 0x01 0x00 0x00 0x48]);

/// The shared task pool's pointer (read by [`TASK_POOL_READ`]).
pub const TASK_POOL: u32 = 0x0AB5_6668;

site!(
    /// `char CWeapon_FireFromArgs(CWeapon*, FireArgs*, FireOut*, u32)`: what the player's gun task
    /// calls to fire one round (traces the bullet, queues the shot record the weapon job plays).
    CWEAPON_FIRE_FROM_ARGS, 0x00E0_A0A0, [0x41 0x56 0x56 0x57 0x53 0x48 0x81 0xec 0x38 0x02 0x00 0x00]);
site!(
    /// `CWeapon* EquipSlots_GetCWeapon(slots*, u32 slot)` (slot 0: right hand).
    EQUIP_SLOTS_GET_CWEAPON, 0x0509_75B0, [0x56 0x57 0x48 0x83 0xec 0x28 0x48 0x89 0xce 0xe8 0xc2 0x00 0x00 0x00 0x48 0x85]);
site!(
    /// In `WorldUpdateGraph_WaitAndFinish`: `mov rsi, [rip+X]; cmp byte [rsi+0x480], 1`. X
    /// ([`WORLD_UPDATE_GRAPH`]) is the world-update graph, `+0x480` ([`WORLD_UPDATE_GRAPH_RUNNING`])
    /// its "workers in flight" byte.
    WORLD_UPDATE_GRAPH_READ, 0x0047_0A15, [0x48 0x8b 0x35 0x4c 0x54 0xfe 0x06 0x80 0xbe 0x80 0x04 0x00 0x00 0x01]);
/// `WorldUpdateGraph* g_WorldUpdateGraph` (read by [`WORLD_UPDATE_GRAPH_READ`]).
pub const WORLD_UPDATE_GRAPH: u32 = 0x0745_5E68;
pub const WORLD_UPDATE_GRAPH_RUNNING: usize = 0x480;
/// The right-hand record in the equip component (its `+0x18`: the hand object's handle).
pub const EQUIP_CURRENT_RIGHT: usize = 0x88;

/// Task trees and the shared task pool.
pub mod task_tree {
    /// Primary and secondary task trees in the intelligence component.
    pub const INTEL_TREE: usize = 0x650;
    pub const INTEL_TREE_2: usize = 0x658;
    /// Intelligence sub-object kicked after a tree change (its vtable `+0x28`), as `CLEAR_PED_TASKS` does.
    pub const INTEL_KICK: usize = 0x640;
    pub const VT_KICK: usize = 0x28;
    /// Tree vtable slot of `SetTask`.
    pub const VT_SET_TASK: usize = 0x40;
    /// Active slot (`i32`, -1 none) and the slot tasks (`+0x20 + 8 * slot`, 6 slots).
    pub const ACTIVE_SLOT: usize = 0x10;
    pub const SLOTS: usize = 0x20;
    pub const SLOT_COUNT: usize = 6;
    /// Script tasks' priority slot.
    pub const PRIORITY_SCRIPT: u32 = 3;
    /// Task word: type in bits 0..11, FSM state in bits 18..25.
    pub const TASK_WORD: usize = 0xD0;
    /// The gun parent task (its subtask is CTaskGun) and CTaskGun.
    pub const TYPE_GUN_PARENT: u32 = 18;
    pub const TYPE_GUN: u32 = 338;
    /// Gun parent params: size and the "forced" byte the script command sets.
    pub const GUN_PARAMS_SIZE: usize = 0x3C0;
    pub const GUN_PARAMS_FORCED: usize = 0x240;
    /// Task pool: storage `+0`, `u32` stride `+8`, `u32` count `+0x10`, hook flag `+0x18`, `u64` free
    /// head `+0x20`, `u32 next[]` `+0x28`, `u32` used bits `+0x30`.
    pub const POOL_STORAGE: usize = 0x00;
    pub const POOL_STRIDE: usize = 0x08;
    pub const POOL_COUNT: usize = 0x10;
    pub const POOL_HOOK_FLAG: usize = 0x18;
    pub const POOL_FREE_HEAD: usize = 0x20;
    pub const POOL_NEXT: usize = 0x28;
    pub const POOL_USED_BITS: usize = 0x30;
    /// Free-head value of a full pool.
    pub const POOL_FULL: u32 = 0x1FFFE;
}

/// Inventory fields.
pub mod inventory {
    /// The inventory object transactions run on: `*(inventory + QUERY + 8)`.
    pub const TXN_OBJECT: usize = 0x198;
    /// A remove op ([`super::INV_TXN_REMOVE`]): `u32 reason` at 0x10, the 16-byte item key at 0x18,
    /// `i64 count` at 0x28, `u32 def hash` at 0x30.
    pub const REMOVE_OP_SIZE: usize = 0x40;
    pub const REMOVE_OP_REASON: usize = 0x10;
    pub const REMOVE_OP_KEY: usize = 0x18;
    pub const REMOVE_OP_COUNT: usize = 0x28;
    pub const REMOVE_OP_HASH: usize = 0x30;
    /// The item-query sub-object the add/find functions take.
    pub const QUERY: usize = 0x190;
    /// The weapon carry limits (`i32`, from `QUERY`) of carry kinds 1, 2 and 3
    /// ([`super::INV_CARRY_LIMIT1_READ`] ...): how many weapons of each kind the ped may carry.
    /// The player's are 1, 2 and 2 in the supported build (read in game).
    pub const CARRY_LIMITS: [usize; 3] = [0x244, 0x238, 0x234];
    /// What the inventory's reset sets the kind-2 and kind-3 limits back to
    /// ([`super::INV_CARRY_DEFAULTS_READ`]), and the most they can be set to
    /// ([`super::INV_CARRY_MAX2_READ`], [`super::INV_CARRY_MAX3_READ`]); `i32`, from `QUERY`.
    pub const CARRY_DEFAULTS: [usize; 2] = [0x240, 0x23C];
    pub const CARRY_MAXIMA: [usize; 2] = [0x250, 0x24C];
    /// Item container pointer; its hash map: u32 group count at +0x60, groups at +0x68 (each 16
    /// control bytes, then 16 × `{u64 key0, u64 key1, Item*}`; control byte >= 0x80 = empty).
    pub const CONTAINER: usize = 0x10;
    pub const MAP_GROUP_COUNT: usize = 0x60;
    pub const MAP_GROUPS: usize = 0x68;
    pub const MAP_GROUP_SIZE: usize = 400;
    /// Item: 16-byte key, definition pointer (`def + DEF_HASH` = u32 weapon joaat).
    pub const ITEM_KEY: usize = 0x20;
    pub const ITEM_DEF: usize = 0x38;
    pub const DEF_HASH: usize = 0x08;
    /// `WeaponGiveReq` (zeroed, then these fields).
    pub const GIVE_REQ_SIZE: usize = 0x88;
    pub const GIVE_WEAPON_HASH: usize = 0x64;
    pub const GIVE_REASON: usize = 0x70;
    pub const GIVE_AMMO: usize = 0x74;
    pub const GIVE_SLOT_HINT: usize = 0x78;
    /// "No slot": the game picks the weapon slot.
    pub const SLOT_NONE: u32 = 0xA121_2100;
    /// The reason pickups pass.
    pub const REASON_PICKUP: u32 = 0xBC93_F7C8;
    pub const CALLBACK_SIZE: usize = 0x70;
    /// `EquipReq` block size for [`super::EQUIP_REQUEST`].
    pub const EQUIP_REQ_SIZE: usize = 0x30;
    /// Equip component: the request target is at +0x10.
    pub const EQUIP_TARGET: usize = 0x10;
}

// =================================================================================================
// Wanted level
// =================================================================================================

site!(
    /// `CWantedComp* GetWantedComponent(u32 entityId)` (ECS component 74); null for peds without one
    /// (only players have one).
    WANTED_COMPONENT, 0x00D0_1E10, [0x89 0xc8 0x25 0x00 0x00 0x3e 0x00 0x3d 0x00 0x00 0x06 0x00 0x75 0x23 0x81 0xe1 0xff 0xff 0x01 0x00 0x0f 0xaf 0x0d 0xa1]);
site!(
    /// `void Script_ClearPlayerWantedLevel(CPed*)`: what the clear-wanted script command runs
    /// (clears the level and the incidents, refreshes the HUD for the local player).
    WANTED_CLEAR_FOR_PLAYER, 0x03EB_8530, [0x56 0x57 0x48 0x83 0xec 0x28 0x48 0x85 0xc9 0x74 0x42 0x8b 0xb9 0x9c 0x00 0x00 0x00 0x48 0x89 0xce 0x89 0xf9 0xe8 0x95]);
site!(
    /// `void Wanted_SetLevelForPed(CPed*, int level, bool, bool, bool)`, called as `(ped, n, 1, 1, 1)`
    /// like the set-wanted script command. Takes effect in the same call. 0 clears thoroughly (also
    /// the ped's group and police tasks on it). Raising does nothing while crimes are ignored; a
    /// level above the maximum raises the maximum.
    WANTED_SET_LEVEL, 0x0236_7480, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x81 0xec 0xd8 0x01 0x00 0x00 0x48 0x89 0xce 0x85 0xd2]);
site!(
    /// `void Wanted_SetMaxLevel(int max)`: writes [`WANTED_MAX_LEVEL_GLOBAL`] (its `mov [rip+X], ecx`
    /// is in these bytes) and the matching point cap. 0 = never wanted: every point write clamps to 0.
    WANTED_SET_MAX_LEVEL, 0x0582_F080, [0x56 0x57 0x48 0x83 0xec 0x28 0x89 0x0d 0x40 0x16 0x7f 0x04 0x83 0xf9 0x06 0x7c 0x13 0x8b 0x0d 0x25 0x5c 0x61 0x04 0x89]);
/// `g_WantedMaxLevel` (i32, default [`WANTED_MAX_LEVEL`]).
pub const WANTED_MAX_LEVEL_GLOBAL: u32 = 0x0A02_06CC;
/// `g_WantedMaxPoints` (i32): point ceiling matching [`WANTED_MAX_LEVEL_GLOBAL`].
pub const WANTED_MAX_POINTS_GLOBAL: u32 = 0x0A02_06C8;
site!(
    /// `int Wanted_GetMaxPoints(void)`: `mov eax, [rip+X]; ret` (7 bytes, 16-aligned, `int3`
    /// padded), X = [`WANTED_MAX_POINTS_GLOBAL`]. Called by `Wanted_SetPoints` (`0x01AB_E650`),
    /// `Incident_SetPoints` (`0x0595_D3A0`), `Wanted_Update` (`0x009A_F380`), and
    /// `Incident_Update` (`0x00F4_A270`) to clamp all wanted and APB/incident points.
    WANTED_GET_MAX_POINTS, 0x009A_F480, [0x8b 0x05 0x42 0x12 0x67 0x09 0xc3 0xcc]);
site!(
    /// `int Wanted_GetMaxLevel(void)`: `mov eax, [rip+X]; ret` (7 bytes, 16-aligned, `int3`
    /// padded), X = [`WANTED_MAX_LEVEL_GLOBAL`]. Called by `Wanted_IsEnabled` (`0x00E6_B190`),
    /// `Wanted_SetLevelForPed`, and `GET_MAX_WANTED_LEVEL`.
    WANTED_GET_MAX_LEVEL, 0x00E6_B1B0, [0x8b 0x05 0x16 0x55 0x1b 0x09 0xc3 0xcc]);
site!(
    /// `Wanted_RecomputeLevel`: pins the points (+0x5F28) and level ([`WANTED_CURRENT_LEVEL`]) offsets.
    WANTED_LEVEL_READ, 0x009B_1440, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0x8b 0x89 0x28 0x5f 0x00 0x00 0x89 0xd7 0x8b 0x9e 0x2c 0x5f 0x00 0x00]);
site!(
    /// `Wanted_IgnoresCrimes(CWantedComp*, int crimeFlags)`: pins [`WANTED_FLAGS`] bit
    /// [`WANTED_IGNORE_CRIMES`] (`mov eax, [rcx+0x14]; and eax, 0x20`). Note that `edx != 0`
    /// bypasses the flag at entry (`test edx, edx; jne return_0`), while `+0x21` (`0x000E_A561`)
    /// is the `mov al, 1; jmp ret` epilogue.
    WANTED_IGNORE_READ, 0x000E_A540, [0x85 0xd2 0x75 0x19 0x8b 0x41 0x14 0x83 0xe0 0x20 0x0b 0x81 0x38 0x5f 0x00 0x00 0x75 0x0f 0x83 0xb9 0x40 0x5f 0x00 0x00]);
site!(
    /// `void SetEveryoneIgnoreGlobal(bool toggle)`: writes `g_bEveryoneIgnoresPlayer`
    /// (`0x09E4_0A60`), OR'd into AI perception / target evaluation (`0x00D1_2CE6`, `0x0123_5CC5`).
    SET_EVERYONE_IGNORE_GLOBAL, 0x0067_1020, [0x88 0x0d 0x3a 0xfa 0x7c 0x09 0xc3]);
/// Persistent AI ignore flags (`u32`) in `CWantedComp + 0x10` (not cleared per-frame).
pub const WANTED_PERSISTENT_FLAGS: usize = 0x10;
/// Ignore non-hating peds (`relationship != Hate`) — also catches combat-attribute `0x24` guards.
pub const WANTED_IGNORE_NON_HATING: u32 = 1 << 18;
pub const WANTED_IGNORE_ALL_ALT: u32 = 1 << 19;
/// `SET_EVERYONE_IGNORE_PLAYER` persistent bit (`0x0010_0000`).
pub const WANTED_IGNORE_EVERYONE: u32 = 1 << 20;
pub const WANTED_IGNORE_UNTARGETED: u32 = 1 << 21;
/// Ignore ambient / non-mission peds (`0x0800_0000`).
pub const WANTED_IGNORE_AMBIENT: u32 = 1 << 27;
/// Combined persistent ignore-everyone bitmask (`0x083C_0000`).
pub const WANTED_IGNORE_EVERYONE_MASK: u32 = WANTED_IGNORE_NON_HATING
    | WANTED_IGNORE_ALL_ALT
    | WANTED_IGNORE_EVERYONE
    | WANTED_IGNORE_UNTARGETED
    | WANTED_IGNORE_AMBIENT;
/// Current wanted level (i32, 0..=[`WANTED_MAX_LEVEL`]) in the wanted component.
pub const WANTED_CURRENT_LEVEL: usize = 0x5F2C;
/// Wanted flags (u32). With [`WANTED_IGNORE_CRIMES`] set, crimes add no wanted points: police
/// ignore the player's crimes (this is the bit the matching script command sets).
pub const WANTED_FLAGS: usize = 0x14;
pub const WANTED_IGNORE_CRIMES: u32 = 0x20;
/// The game's highest wanted level.
pub const WANTED_MAX_LEVEL: u32 = 6;

// =================================================================================================
// Cutscenes (animated scenes)
// =================================================================================================

site!(
    /// In the anim scene manager's update: `mov rcx, [rip+X]`, X = [`ANIM_SCENE_MANAGER`].
    ANIM_SCENE_MANAGER_READ, 0x0315_6012, [0x48 0x8b 0x0d 0xaf 0x6a 0x89 0x07]);
/// The anim scene manager: every running animated scene (cutscenes, and scripted or ambient scenes).
pub const ANIM_SCENE_MANAGER: u32 = 0x0A9E_CAC8;
site!(
    /// In the same function: `lea rdx, [rip+X]`, X = [`ANIM_SCENE_MANAGER_LOCK`].
    ANIM_SCENE_MANAGER_LOCK_READ, 0x0315_6001, [0x48 0x8d 0x15 0x10 0xd0 0xea 0x04]);
/// The lock guarding the manager's scene list.
pub const ANIM_SCENE_MANAGER_LOCK: u32 = 0x0800_3018;
site!(
    /// `void ReadLock_Enter(Guard* guard, lock)`: takes a reader lock (what the game's "is a cutscene
    /// running" query takes on the scene manager); the guard holds the lock pointer.
    READ_LOCK_ENTER, 0x0034_7FD0, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x48 0x89 0x11 0x48 0x89 0xd7 0x48 0x89 0xce]);
site!(
    /// `void ReadLock_Leave(lock)`.
    READ_LOCK_LEAVE, 0x002C_59F0, [0x41 0x57 0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x28 0x48 0x8b 0x79 0x18 0x65 0x48 0x8b 0x04 0x25 0x58 0x00 0x00]);
site!(
    /// `bool AnimScene_CanSkipById(const SceneRef* ref)` (`ref + 8` = scene id): the can-skip script
    /// command. Resolves the scene with the manager's locking and checks it under the scene's lock:
    /// the scene's definition is skippable, the script let it be skipped, and it isn't in its last
    /// 2 s.
    ANIM_SCENE_CAN_SKIP, 0x0316_0340, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x08 0x00 0x74 0x5e 0x8b 0x51 0x08 0x48 0x8d 0x74 0x24 0x28 0x41 0xb0 0x01]);
site!(
    /// `void AnimScene_TriggerSkipById(const SceneRef* ref)`: the skip script command, what the
    /// mission scripts run when the player holds the skip button. If the scene can be skipped it
    /// jumps to its skip target and is marked skipped; the mission script then moves on.
    ANIM_SCENE_SKIP, 0x0316_02A0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x08 0x00 0x0f 0x84 0x86 0x00 0x00 0x00 0x8b 0x51 0x08 0x48 0x8d 0x74 0x24 0x20]);

site!(
    /// `camAnimSceneDirector* GetAnimSceneDirector()`: `mov rax, [rip+X]; ret`, X = the first of
    /// [`ANIM_SCENE_DIRECTORS`].
    ANIM_SCENE_DIRECTOR_1_READ, 0x04E7_4840, [0x48 0x8b 0x05 0x69 0xcc 0xa4 0x04 0xc3]);
site!(
    /// The getter of the second one.
    ANIM_SCENE_DIRECTOR_2_READ, 0x04E7_4850, [0x48 0x8b 0x05 0x61 0xcc 0xa4 0x04 0xc3]);
site!(
    /// The getter of the third one.
    ANIM_SCENE_DIRECTOR_3_READ, 0x004F_6210, [0x48 0x8b 0x05 0xa9 0xb2 0x3c 0x09 0xc3]);
/// The three camera directors that show animated scenes (cutscene cameras): globals holding the
/// director pointers. A director renders when `RENDER_STATE != NOT_RENDERING` and it isn't
/// suspended.
pub const ANIM_SCENE_DIRECTORS: [u32; 3] = [0x098C_14B0, 0x098C_14B8, 0x098C_14C0];
pub mod camera_director {
    /// `u32` render state: 0 interpolating in, 1 rendering, 2 interpolating out, 3 not rendering.
    pub const RENDER_STATE: usize = 600;
    pub const NOT_RENDERING: u32 = 3;
    /// `u8` suspended flag.
    pub const SUSPENDED: usize = 606;
}

/// The anim scene manager and its scenes.
pub mod anim_scene {
    /// In the manager: the id -> scene map, SwissTable style: `u32` group count, group array of
    /// [`MGR_GROUP_SIZE`] bytes (16 control bytes, >= 0x80 = empty, then 16 x `{u32 id, pad,
    /// Scene*}`).
    pub const MGR_GROUP_COUNT: usize = 0x08;
    pub const MGR_GROUPS: usize = 0x10;
    pub const MGR_GROUP_SIZE: usize = 272;
    /// A script scene reference: the scene id at +8.
    pub const REF_ID: usize = 8;
    /// In a scene: its definition, name hash, the (u32) state and the flag bytes.
    pub const DEFINITION: usize = 0x08;
    pub const NAME_HASH: usize = 0x5C;
    pub const KIND: usize = 0x78;
    pub const STATE: usize = 0x43C;
    /// `f32` current time and duration (seconds).
    pub const TIME: usize = 0x460;
    pub const DURATION: usize = 0x480;
    /// Flags: byte +0x496 bit 0x20 = the script allows skipping, bit 0x40 = was skipped.
    pub const FLAGS_496: usize = 0x496;
    pub const SKIPPABLE_BY_SCRIPT: u8 = 0x20;
    pub const WAS_SKIPPED: u8 = 0x40;
    /// Byte +0x49: with any of bits 0x18 set the skip commands leave the scene alone.
    pub const FLAGS_49: usize = 0x49;
    pub const NO_SKIP_MASK: u8 = 0x18;
    /// In the definition: flag byte, bit 4 = the scene can be skipped at all (cutscenes).
    pub const DEF_FLAGS: usize = 0x158;
    pub const DEF_SKIPPABLE: u8 = 4;
    /// Bit 6 = a cutscene: the game's "is a cutscene running" query looks for a running scene
    /// (states 6 to 9) whose definition has it.
    pub const DEF_CUTSCENE: u8 = 0x40;
    /// States 6 to 8: starting, lead-in, playing.
    pub const STATE_STARTING: u32 = 6;
    pub const STATE_PLAYING: u32 = 8;
}

// =================================================================================================
// Particle effects
// =================================================================================================

site!(
    /// `void Ptfx_TriggerOneShot(u32 effectHash, CEntity* entity /*0*/, i32 bone /*-1*/,
    /// const float4* pos, const float4* rotRadians, f32 scale, u8 flipX, u8 flipY, u8 flipZ, u32 0)`:
    /// what the one-shot particle effect script commands run (on an entity, `pos`/`rot` are an
    /// offset). Plays the effect once and forgets it; applies (then resets) the pending colour and
    /// alpha overrides ([`PTFX_OVERRIDES`]). Needs the effect's particle asset loaded.
    PTFX_TRIGGER, 0x0298_49E0, [0x56 0x48 0x81 0xec 0xf0 0x00 0x00 0x00 0xc5 0x78 0x29 0x9c 0x24 0xe0 0x00 0x00 0x00 0xc5 0x78 0x29 0x94 0x24 0xd0 0x00]);
site!(
    /// `void Ptfx_ResetOverrides()`: `mov [rip+X], -1.0` ..., X = [`PTFX_OVERRIDES`].
    PTFX_OVERRIDES_RESET, 0x0298_4F40, [0xb8 0x00 0x00 0x80 0xbf 0x89 0x05 0x81 0x7d 0x23 0x05 0x89 0x05 0x7f 0x7d 0x23 0x05]);
/// Pending overrides for the next one-shot effect: `f32` red, green, blue (0..1), alpha; -1 = none.
pub const PTFX_OVERRIDES: u32 = 0x07BB_CCCC;
site!(
    /// In the effect lookup callback: `lea r8, [rip+X]`, X = [`PTFX_LISTS`] - 8.
    PTFX_LISTS_READ, 0x0298_3BD6, [0x4c 0x8d 0x05 0x6b 0x84 0x23 0x05]);
/// Loaded effect lists: `FxList* [slot]` at `PTFX_LISTS + 8 * slot`.
pub const PTFX_LISTS: u32 = 0x07BB_C050;
site!(
    /// In the effect list walk: `mov rax, [rip+X]; andn rbx, rax, [rip+Y]`, X = [`PTFX_LISTS_DISABLED`],
    /// Y = [`PTFX_LISTS_USED`].
    PTFX_LISTS_MASK_READ, 0x055B_39D9, [0x48 0x8b 0x05 0x40 0x82 0x60 0x02 0xc4 0xe2 0xf8 0xf2 0x1d 0x17 0x82 0x60 0x02]);
/// 256-bit masks of used and disabled list entries, and the `u16` slot of each entry.
pub const PTFX_LISTS_USED: u32 = 0x07BB_BC00;
pub const PTFX_LISTS_DISABLED: u32 = 0x07BB_BC20;
site!(
    /// In the same walk: `lea r14, [rip+X]`, X = [`PTFX_LIST_SLOTS`].
    PTFX_LIST_SLOTS_READ, 0x055B_39F3, [0x4c 0x8d 0x35 0xe6 0x7f 0x60 0x02]);
pub const PTFX_LIST_SLOTS: u32 = 0x07BB_B9E0;
pub const PTFX_LIST_ENTRIES: usize = 256;
pub mod ptfx_list {
    /// In an effect list: the effect rule dictionary; in that, sorted `u32` name hashes, their
    /// `u16` count, and the rule pointers.
    pub const RULES: usize = 40;
    pub const RULE_HASHES: usize = 32;
    pub const RULE_COUNT: usize = 40;
    pub const RULE_PTRS: usize = 48;
}
site!(
    /// `u32 Ptfx_StartLooped(u32 effectHash, CEntity* entity /*0*/, i32 bone /*-1*/,
    /// const float4* pos, const float4* rotRadians, f32 scale, u8 flipX, u8 flipY, u8 flipZ,
    /// u32 assetHash /*0*/)`: starts a looping particle effect and returns its handle (0 on failure).
    PTFX_LOOPED_START, 0x0298_5040, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x81 0xec 0xf8 0x00 0x00 0x00 0xc5 0xf8 0x29 0xb4 0x24]);
site!(
    /// `bool Ptfx_StopLooped(u32 handle)`: releases the looped handle so the effect stops emitting
    /// and existing particles fade out.
    PTFX_LOOPED_STOP, 0x0298_5320, [0x56 0x48 0x83 0xec 0x20 0xe8 0x36 0x00 0x00 0x00 0x48 0x89 0xc6 0x48 0x85 0xc0 0x74 0x15 0x48 0x89 0xf1 0xc7 0x46 0x20]);
site!(
    /// `bool Ptfx_RemoveLooped(u32 handle)`: stops and immediately removes the looping effect.
    PTFX_LOOPED_REMOVE, 0x0298_53B0, [0x56 0x48 0x83 0xec 0x30 0x89 0xce 0xe8 0x64 0xff 0xff 0xff 0x84 0xc0 0x74 0x33 0x48 0x8d 0x54 0x24 0x28 0x48 0x63 0xc6]);
site!(
    /// `void* Ptfx_FindLooped(u32 handle)`: returns the active looped effect registration entry
    /// (null if not active).
    PTFX_LOOPED_FIND, 0x0298_5510, [0x56 0x48 0x83 0xec 0x30 0x89 0xce 0xe8 0x44 0xfe 0xff 0xff 0x48 0x85 0xc0 0x74 0x23 0x48 0x8d 0x54 0x24 0x28 0x48 0x63]);
site!(
    /// `void Ptfx_SetLoopedOffsets(u32 handle, const float4* pos, const float4* rotRadians)`.
    PTFX_LOOPED_SET_OFFSETS, 0x0298_54B0, [0x56 0x57 0x53 0x48 0x83 0xec 0x40 0x4c 0x89 0xc6 0x48 0x89 0xd7 0xe8 0x4e 0x00 0x00 0x00 0x48 0x85 0xc0 0x74 0x3a 0x8b]);
site!(
    /// `void Ptfx_SetLoopedEvolution(u32 handle, u32 evoHash, f32 value)`.
    PTFX_LOOPED_SET_EVOLUTION, 0x0298_5550, [0x56 0x48 0x83 0xec 0x30 0xc5 0xf8 0x29 0x74 0x24 0x20 0xc5 0xf8 0x28 0xf2 0x89 0xd6 0xe8 0xaa 0xff 0xff 0xff 0x48 0x85]);
site!(
    /// `void Ptfx_SetLoopedColour(u32 handle, const float4* rgb)`.
    PTFX_LOOPED_SET_COLOUR, 0x0298_55A0, [0x56 0x48 0x83 0xec 0x30 0x48 0x89 0xd6 0xe8 0x63 0xff 0xff 0xff 0x48 0x85 0xc0 0x74 0x22 0x8b 0x48 0x18 0xe8 0x46 0xae]);
site!(
    /// `void Ptfx_SetLoopedAlpha(u32 handle, f32 alpha)`.
    PTFX_LOOPED_SET_ALPHA, 0x0298_55E0, [0x48 0x83 0xec 0x38 0xc5 0xf8 0x29 0x74 0x24 0x20 0xc5 0xf8 0x28 0xf1 0xe8 0x1d 0xff 0xff 0xff 0x48 0x85 0xc0 0x74 0x23]);
site!(
    /// `void Ptfx_SetLoopedScale(u32 handle, f32 scale)`.
    PTFX_LOOPED_SET_SCALE, 0x0298_5630, [0x48 0x83 0xec 0x38 0xc5 0xf8 0x29 0x74 0x24 0x20 0xc5 0xf8 0x28 0xf1 0xe8 0xcd 0xfe 0xff 0xff 0x48 0x85 0xc0 0x74 0x2e]);

// =================================================================================================
// The game's vehicle cheat
// =================================================================================================

site!(
    /// `void Cheat_SpawnVehicle(u64 modelHash)`: the effect behind the game's vehicle cheats. Loads
    /// the model synchronously, removes the previous cheat vehicle, needs 5 free vehicle-pool slots,
    /// and queues the vehicle, which appears next to the player shortly after (no handle is
    /// returned, and the player is not seated). Like every cheat effect it first marks the profile
    /// as having used cheats (a stat that may affect achievements).
    CHEAT_SPAWN_VEHICLE, 0x0301_1D30, [0x56 0x48 0x81 0xec 0xe0 0x07 0x00 0x00 0xc5 0xf8 0x29 0xb4 0x24 0xd0 0x07 0x00 0x00 0x48 0x8d 0x74 0x24 0x2c 0x45 0x31]);
/// The vehicle models the game's cheat effects spawn (64-bit model hashes; their names are not
/// known). The first one is used by two cheats.
pub const CHEAT_VEHICLES: [u64; 8] = [
    0x1D27_91CE_E56C_976B,
    0x3B9B_283A_5603_D341,
    0x4E86_41A5_68EE_2D15,
    0x71C4_65A1_4056_5342,
    0xC39F_87F8_ECBD_A3FB,
    0x76E8_A9BA_E0C0_7D92,
    0x53B4_CEE6_BF57_A0AC,
    0x10D3_23D5_55AC_74DB,
];

// =================================================================================================
// Script threads and their statics
// =================================================================================================

site!(
    /// A loop over the script threads: `movzx eax, word [rip+X] ... mov rcx, [rip+Y]`,
    /// X = [`SCRIPT_THREAD_COUNT`], Y = [`SCRIPT_THREADS`].
    SCRIPT_THREADS_READ, 0x029D_5EB0, [0x0f 0xb7 0x05 0xa9 0x19 0x42 0x07 0x48 0x85 0xc0 0x74 0x27 0x48 0x8b 0x0d 0x95 0x19 0x42 0x07 0x31 0xd2 0x4c 0x8b 0x04]);
/// `GtaThread**`: the script thread slots (`u16` count at [`SCRIPT_THREAD_COUNT`]).
pub const SCRIPT_THREADS: u32 = 0x09DF_7858;
pub const SCRIPT_THREAD_COUNT: u32 = 0x09DF_7860;
site!(
    /// `GetCurrentScriptThreadId(u32* out)`: `mov rax, gs:[58h]; mov rax, [rax]; mov rdx,
    /// [rax+1478h]`: the running script's VM context sits at [`TLS_SCRIPT_CONTEXT`] in the
    /// executable's TLS block (null outside a script); its thread at context +8.
    CURRENT_SCRIPT_READ, 0x04F6_1F00, [0x65 0x48 0x8b 0x04 0x25 0x58 0x00 0x00 0x00 0x48 0x8b 0x00 0x48 0x8b 0x90 0x78 0x14 0x00 0x00 0x31 0xc0 0x48 0x85 0xd2]);
/// Offset of the current script's VM context in the executable's TLS block.
pub const TLS_SCRIPT_CONTEXT: usize = 0x1478;
site!(
    /// `JobChannelGuard* JobChannel_Enter(JobChannelGuard* guard, u32 channel)`: makes `channel`
    /// the calling OS thread's job channel (TLS: channel id, channel object), releasing what the
    /// thread held on its previous one, which `guard` (8 bytes) remembers. Never waits. The game
    /// enters channel [`SCRIPT_JOB_CHANNEL`] around [`PUSH_SCRIPT_CONTEXT`]: script code needs the
    /// channel object.
    JOB_CHANNEL_ENTER, 0x0064_4B10, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x38 0x89 0xd7 0x8b 0x05 0x04 0x40 0x7c 0x06]);
site!(
    /// `void JobChannel_Leave(JobChannelGuard* guard)`: restores the channel [`JOB_CHANNEL_ENTER`]
    /// replaced.
    JOB_CHANNEL_LEAVE, 0x0064_4920, [0x41 0x57 0x41 0x56 0x41 0x54 0x56 0x57 0x53 0x48 0x83 0xec 0x28 0x8b 0x05 0xf9 0x41 0x7c 0x06 0x65 0x48 0x8b 0x14 0x25]);
/// The job channel the game's script code runs in.
pub const SCRIPT_JOB_CHANNEL: u32 = 2;
site!(
    /// `void PushScriptContext(GtaThread* thread, Ctx* ctx_or_null, Saved* saved, bool enter,
    /// u32 id)`: makes `thread` the calling OS thread's current script, as the game does to run
    /// a script's callbacks or another script's command. With no context given it takes the
    /// calling thread's own (pooled) one and binds it to `thread` (thread vtable +0x60); the
    /// previous state goes to `saved` (zeroed, at least [`script_context::SAVED_SIZE`] bytes).
    PUSH_SCRIPT_CONTEXT, 0x0006_6080, [0x41 0x57 0x41 0x56 0x41 0x54 0x56 0x57 0x53 0x48 0x83 0xec 0x28 0x4c 0x8d 0x7c 0x24 0x24 0x49 0x89 0xce 0x44 0x89 0xcb]);
site!(
    /// `void PopScriptContext(Saved* saved)`: undoes [`PUSH_SCRIPT_CONTEXT`] (returns the pooled
    /// context and restores the previous current script).
    POP_SCRIPT_CONTEXT, 0x0006_5FD0, [0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x20 0x65 0x48 0x8b 0x04 0x25 0x58 0x00 0x00 0x00 0x48 0x8b 0x71 0x10 0x48]);
/// The save area [`PUSH_SCRIPT_CONTEXT`] fills, as the game lays it out on its stack.
pub mod script_context {
    pub const SAVED_SIZE: usize = 0x70;
    /// Byte the game sets to 1 before pushing ("pop needed").
    pub const SAVED_ACTIVE: usize = 0x60;
}
/// A script thread.
pub mod script_thread {
    /// `*const Program`.
    pub const PROGRAM: usize = 624;
    /// `*mut VmContext`: the thread's VM context (context +8 points back at the thread).
    pub const CONTEXT: usize = 904;
    pub const CONTEXT_THREAD: usize = 8;
    /// The statics block (`*mut u8`; 0 once the thread is killed). Every module the script links
    /// has its statics inside this one block.
    pub const STATICS: usize = 704;
    /// `u32` name hash of the script.
    pub const NAME_HASH: usize = 0x2B8;
    /// `u8` state: 1 to 3 while it runs (4 to 6: killed or dying, the statics may be freed).
    pub const STATE: usize = 836;
    pub const STATE_LIVE: core::ops::RangeInclusive<u8> = 1..=3;
    /// `u32` thread id (0 for an empty slot).
    pub const ID: usize = 840;
    /// In the program: `u32` module name hash.
    pub const PROGRAM_HASH: usize = 16;
    /// In the program: `*mut u8` bytecode base.
    pub const PROGRAM_CODE: usize = 232;
    /// In the program: `u32` bytecode length in bytes.
    pub const PROGRAM_CODE_LEN: usize = 0xF8;
    /// In the program: `u32` size of the statics block in bytes.
    pub const PROGRAM_STATICS_SIZE: usize = 280;
    /// In the program: `u32` import count and `*const Import` table (24-byte entries, `+0` = `*const Program`).
    pub const PROGRAM_IMPORT_COUNT: usize = 324;
    pub const PROGRAM_IMPORTS: usize = 328;
    pub const PROGRAM_IMPORT_STRIDE: usize = 24;
}

// =================================================================================================
// Files: the game's file devices and data files
// =================================================================================================

site!(
    /// `AssetManager* AssetManager_ForThread(void)`: the calling thread's file-name resolver (made
    /// on first use; one search path, so absolute and `device:/` paths pass through unchanged).
    ASSET_MANAGER, 0x0064_3CD0, [0x56 0x48 0x83 0xec 0x20 0x65 0x48 0x8b 0x04 0x25 0x58 0x00 0x00 0x00 0x48 0x8b 0x00 0x80 0xb8 0xf8 0x07 0x00 0x00 0x00]);
site!(
    /// `bool AssetManager_Exists(AssetManager*, const char* path, const char* ext)`: whether a
    /// file exists, asking the device the path resolves to (for a mount with several devices, the
    /// newest one that has it).
    ASSET_EXISTS, 0x0056_EB10, [0x48 0x81 0xec 0x28 0x01 0x00 0x00 0x4d 0x89 0xc1 0x49 0x89 0xd0 0x48 0x8d 0x54 0x24 0x20 0xe8 0x09 0x00 0x00 0x00 0x90]);
site!(
    /// `Device* fiDevice_GetDevice(const char* path, bool readOnly)`: the device a path resolves to
    /// (`memory:`, mount prefixes such as `common:/`, else the default local device).
    DEVICE_FOR_PATH, 0x0096_8490, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x89 0xd3 0x48 0x89 0xce 0xe8 0x4f 0x83 0x5d 0x05 0x8a 0x0e 0x48 0x83 0xf8 0x0f 0xba]);
site!(
    /// `DeviceRelative* DeviceRelative_ctor(void* mem)`: a device that maps a mount prefix onto a
    /// folder of another device ([`device_relative::SIZE`] bytes, from the game's allocator).
    DEVICE_RELATIVE_CTOR, 0x0165_FA50, [0x56 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0xe8 0x23 0x00 0x00 0x00 0x48 0x8d 0x05 0xac 0xcd 0xc9 0x04 0x48 0x89 0x06 0x48]);
site!(
    /// `void DeviceRelative_Init(DeviceRelative*, const char* folder, bool readOnly, Device* parent)`:
    /// points the device at `folder` (parent 0: the device `folder` itself resolves to).
    DEVICE_RELATIVE_INIT, 0x028C_B210, [0x41 0x56 0x56 0x57 0x53 0x48 0x81 0xec 0x38 0x01 0x00 0x00 0x4c 0x89 0xcf 0x44 0x89 0xc3 0x49 0x89 0xd6 0x48 0x89 0xce]);
site!(
    /// `bool DeviceRelative_MountAs(DeviceRelative*, const char* prefix)`: mounts it under
    /// `prefix` (ending in `/`). A prefix that is already mounted gets the device added in front:
    /// lookups ask the newest device first and fall back to the older ones.
    DEVICE_MOUNT_AS, 0x01FB_2210, [0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x44 0x8a 0x81 0x14 0x01 0x00 0x00 0x48 0x89 0xce 0x48 0x89 0xd7 0x48 0x89 0xd1 0x48]);
site!(
    /// `void fiDevice_Unmount(const char* prefix)`: removes the prefix with every device on it.
    DEVICE_UNMOUNT, 0x028C_B450, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x53 0x48 0x83 0xec 0x20 0x48 0x8d 0x15 0x3a 0xf1 0xea 0x03 0x48 0x89]);
site!(
    /// In `fiDevice_FindMount`: `lea rcx, [rip+X]; mov r12d, edx; call Lock_Enter; movsxd r15,
    /// [rip+Y]`, X = [`MOUNT_LOCK`], Y = [`MOUNT_TABLE`]` + 4`.
    MOUNT_TABLE_READ, 0x028C_8ED3, [0x48 0x8d 0x0d 0xf6 0xcf 0x02 0x05 0x41 0x89 0xd4 0xe8 0x5e 0xbc 0x73 0xfd 0x4c 0x63 0x3d 0xdb 0xcf 0x02 0x05]);
/// The mount table: `u32` capacity, `i32` count, then the entry array (see [`mount`]). Full
/// means the game stops (a debug break), so check before mounting.
pub const MOUNT_TABLE: u32 = 0x078F_5EC0;
/// The mount table's recursive lock (see [`LOCK_ENTER`]).
pub const MOUNT_LOCK: u32 = 0x078F_5ED0;
pub mod mount {
    pub const CAPACITY: usize = 0;
    pub const COUNT: usize = 4;
    pub const ENTRIES: usize = 8;
    /// An entry: `char*` prefix, then the devices (`i32` count at [`ENTRY_DEVICE_COUNT`]).
    pub const ENTRY_SIZE: usize = 32;
    pub const ENTRY_PREFIX: usize = 0;
    pub const ENTRY_DEVICE_COUNT: usize = 20;
    /// Longest prefix the game accepts (bytes, with the `/`).
    pub const PREFIX_MAX: usize = 253;
}
pub mod device_relative {
    pub const SIZE: usize = 280;
    /// `char[256]` the folder it maps to (no trailing `/`).
    pub const FOLDER: usize = 16;
}

site!(
    /// `void DataFile_Load(DataFile*)`: hands a data file to the loader the game registered for
    /// its type, as the content system does when a change set is enabled.
    DATA_FILE_LOAD, 0x019F_2320, [0x8b 0x81 0x90 0x00 0x00 0x00 0x48 0x89 0xca 0x3d 0xaa 0x02 0x00 0x00 0x7d 0x1d 0x48 0x98 0x48 0x8d 0x0d 0xcf 0xac 0xdc]);
site!(
    /// `void DataFile_Unload(DataFile*)`: the opposite, through the same loader.
    DATA_FILE_UNLOAD, 0x0274_B600, [0x8b 0x81 0x90 0x00 0x00 0x00 0x48 0x89 0xca 0x3d 0xaa 0x02 0x00 0x00 0x7c 0x07 0xcc 0x8b 0x82 0x90 0x00 0x00 0x00 0x48]);
/// A content data file record, as the loaders read it.
pub mod data_file {
    /// `char[128]` the file's path.
    pub const PATH: usize = 0;
    pub const PATH_MAX: usize = 128;
    /// `i32` the file type (an index into the game's data file type list, below 682).
    pub const TYPE: usize = 144;
    pub const SIZE: usize = 192;
    /// `TIMECYCLEMOD_FILE`: timecycle modifiers (`<timecycle_modifier_data>` XML). The loader
    /// adds every modifier whose name isn't defined yet; unloading removes the file's modifiers.
    pub const TYPE_TIMECYCLE_MODIFIERS: i32 = 25;
    /// A texture pack (`.ttpf`, the format of the game's `data/ttdb/<group>/*.ttpf`). The loader
    /// (vtable RVA 0x0618_6950, registered for types 491 and 592) adds `.ttpf` to the path unless
    /// it has it, opens the pack and appends it to the texture pack list (at most 255 packs); its
    /// textures resolve by name only after [`TEXTURE_INDEX_REBUILD`]. Returns true when the pack
    /// is mounted (also when it already was). A file name ending in `_<n>_<m>` (digits) makes the
    /// pack shard `n` of mask `m` (`m + 1` a power of two): every key must then have
    /// `key & m == n`, or the pack is taken unsharded.
    pub const TYPE_TEXTURE_PACK: i32 = 491;
}

site!(
    /// `void TexturePacks_RebuildIndex()`: takes the texture pack lock and rebuilds the index
    /// from 64-bit texture name keys to pack entries (4096 buckets by `key & 0xFFF`), which the
    /// game uses when a model's texture names are resolved. Mounting a pack invalidates it; the
    /// game rebuilds it after its own batches of data files.
    TEXTURE_INDEX_REBUILD, 0x01DA_5270, [0x41 0x57 0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x8b 0x05 0x7f 0x7c 0x4f 0x07 0x49 0xbe 0x00 0x00 0x00 0x00 0xff]);

site!(
    /// In `SET_TIMECYCLE_MODIFIER`'s implementation: `lea rcx, [rip+X]; call Timecycle_ModifierIndex`
    /// (`u32 f(Map*, u32 nameHash)`, -1 if not defined), X = [`TIMECYCLE_MODIFIERS`].
    TIMECYCLE_MODIFIERS_READ, 0x03C2_3686, [0x48 0x8d 0x0d 0x33 0x32 0xf2 0x06 0xe8 0xae 0xe9 0xa5 0xfc]);
/// The timecycle modifier map (keyed by the name's hash in namespace 0, see [`HASH32_NS`]).
pub const TIMECYCLE_MODIFIERS: u32 = 0x0AB4_68C0;
site!(
    /// `u32 Timecycle_ModifierIndex(Map*, u32 nameHash)`: the modifier's index, -1 if not defined.
    TIMECYCLE_MODIFIER_INDEX, 0x0068_2040, [0x56 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0xe8 0xd3 0x2c 0xe1 0xff 0x0f 0xb7 0x56 0x78 0x48 0x89 0xc1 0xb8 0xff 0xff 0xff]);

// =================================================================================================
// Frontend sounds (the HUD's own route: no slots, nothing to release)
// =================================================================================================

site!(
    /// `bool SoundSet_Init(SoundSet* set, u32 name)`: looks a sound set up by name hash into a
    /// 24-byte `{meta*, name, index, generation, 0}` (start zeroed, index -1); false if the game
    /// has no such set.
    SOUNDSET_INIT, 0x0132_AD80, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x8b 0x41 0x08 0x48 0x89 0xce 0x89 0xd7 0x85 0xc0 0x0f 0x94 0xc1 0x39 0xd0 0x0f 0x95]);
site!(
    /// `void SoundSet_Find(meta, u32 index, u64* sound_ref, u32 sound)`: a set's sound by name
    /// hash; `*sound_ref` is -1 if the set has no such sound.
    SOUNDSET_FIND, 0x051F_CD00, [0x41 0x57 0x41 0x56 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x20 0x44 0x89 0xcb 0x4c 0x89 0xc6 0x89 0xd7 0x49 0x89]);
site!(
    /// `void Frontend_PlaySound(AudioEntity*, u32 sound, u32 set, bool always, bool, f32 bits)`:
    /// plays a sound of a set on the frontend audio entity, the way the HUD plays its sounds
    /// (fire and forget; the same sound twice in one frame plays once unless `always`).
    FRONTEND_SOUND_PLAY, 0x01D2_8D60, [0x41 0x57 0x41 0x56 0x41 0x55 0x41 0x54 0x56 0x57 0x55 0x53 0x48 0x81 0xec 0x48 0x04 0x00 0x00 0xc5 0xf8 0x29 0xbc 0x24]);
site!(
    /// In the HUD's play-by-name wrapper: `lea rcx, [rip+X]; ...; mov dword [rsp+28h], -100.0`,
    /// X = [`FRONTEND_AUDIO`], the frontend audio entity; the last value is what it passes.
    FRONTEND_AUDIO_READ, 0x043D_D882, [0x48 0x8d 0x0d 0xc7 0x5b 0x76 0x06 0x89 0xf2 0x41 0x89 0xc0 0x41 0x89 0xd9 0xc7 0x44 0x24 0x28 0x00 0x00 0xc8 0xc2]);
/// The frontend audio entity.
pub const FRONTEND_AUDIO: u32 = 0x0AB4_3450;
/// What the HUD passes as [`FRONTEND_SOUND_PLAY`]'s last argument (`-100.0`).
pub const FRONTEND_SOUND_LAST_ARG: u32 = 0xC2C8_0000;

site!(
    /// `OutfitEntry* Outfit_Lookup(u32 outfit)`: the outfit pool entry behind a handle (null if
    /// stale); callers hold [`OUTFIT_LOCK`]. Starts `movzx eax, cx; cmp eax, [rip+count]`.
    OUTFIT_LOOKUP, 0x0277_2490, [0x0f 0xb7 0xc1 0x3b 0x05 0x3b 0x10 0x13 0x05 0x73 0x21 0xc1 0xe0 0x07 0x48 0x8d 0x15 0x2b 0x10 0x13 0x05 0xc1 0xe9 0x10]);
site!(
    /// In an outfit function: `lea rcx, [rip+X]; call Lock_Enter`, X = [`OUTFIT_LOCK`].
    OUTFIT_LOCK_READ, 0x0277_24C7, [0x48 0x8d 0x0d 0xea 0x35 0x12 0x05 0xe8 0x6d 0x26 0x89 0xfd]);
site!(
    /// `bool Outfit_Request(u32 outfit, i32 owner, Functor32* done, Functor32* failed)`: streams
    /// the outfit's items in (the script command wraps it in a script callback, which needs a
    /// script; the game's own apply path passes all-zero functors). Owner 6 is the scripts'.
    OUTFIT_REQUEST, 0x0279_93D0, [0x41 0x56 0x56 0x57 0x53 0x48 0x81 0xec 0x98 0x00 0x00 0x00 0x89 0xce 0x48 0x8d 0x0d 0xd3 0xc6 0x0f 0x05 0x4d 0x89 0xce]);
site!(
    /// `u8* Ped_BuildDefaultOutfitRef(u8 out12[12], u64 modelHash, usize optOverride)`: builds the
    /// 12-byte outfit asset ref for a ped model's default outfit.
    PED_DEFAULT_OUTFIT_REF, 0x027A_A9E0, [0x56 0x57 0x48 0x83 0xec 0x28 0x48 0x89 0xd0 0x4c 0x89 0xc7 0x48 0x89 0xce 0x48 0x8d 0x54 0x24 0x24 0x45 0x31 0xc0 0x48]);
site!(
    /// `u8* Ped_BuildAssetOutfitRef(u8 out12[12], u64 modelHash, u32 assetHash)`: builds the
    /// 12-byte outfit asset ref for one of a ped model's dictionary assets.
    PED_ASSET_OUTFIT_REF, 0x0279_46F0, [0x56 0x48 0x83 0xec 0x20 0x48 0x89 0xce 0x48 0xb8 0x00 0x00 0x00 0x00 0x00 0x00 0x03 0xff 0x44 0x89 0x01 0x48 0x89 0x41]);
site!(
    /// `u8* OutfitRef_Stream(u8 outReq12[12], const u8 ref12[12], u8 owner, const u8 z16[16],
    /// const u8 z32a[32], const u8 z32b[32])`: streams a 12-byte outfit asset ref and writes its
    /// 12-byte request id (poll with `OUTFIT_REQUEST_IS_LOADED`, apply with `PED_APPLY_OUTFIT_REQUEST`).
    OUTFIT_REF_STREAM, 0x007A_0E80, [0x56 0x57 0x48 0x83 0xec 0x78 0x4c 0x89 0xc8 0x4c 0x8b 0x8c 0x24 0xb8 0x00 0x00 0x00 0x48 0x89 0xcf 0x48 0x8b 0x8c 0x24]);
/// The outfit pool's lock (recursive, see [`LOCK_ENTER`]).
pub const OUTFIT_LOCK: u32 = 0x0789_5AB8;
/// An outfit pool entry.
pub mod outfit {
    /// `u32` item count, then `*const [u32; 2]` items (`hash, variant`), at most 255.
    pub const ITEM_COUNT: usize = 76;
    pub const ITEMS: usize = 80;
    pub const MAX_ITEMS: u32 = 255;
    /// Owner kind passed to [`super::OUTFIT_REQUEST`]: the scripts'.
    pub const OWNER_SCRIPT: i32 = 6;
}

// --- Ped outfit presets, outfit containers and the streaming objects behind their drawables --------
//
// How a ped model reaches its outfit drawables (all read-only):
//   archetype + [`ped_outfit::ARCH_TYPE_KEY`] (u32) keys the preset map at [`OUTFIT_PRESET_MAP`]: the
//   model's outfit presets (what `Ped_BuildAssetOutfitRef` names by hash). Each streamed preset
//   becomes an outfit container in the map at [`OUTFIT_CONTAINER_MAP`], keyed by
//   `(preset.asset, archetype type key)`. A container lists one record per outfit component; a
//   record's dependency list names one streaming object per detail level. The render data builder
//   (`0x027B_B3B0`) copies those object ids into the ped's per-component records
//   ([`native_mesh::RD_COMP_RECORDS`]); `0x0046_9440` then writes each entry's LOW/MID/HD drawable
//   from record +0x2C/+0x28/+0x30 through [`DWD_STORE`] (ids are its slots).

site!(
    /// In `PedModel_FindOutfitPresets(u64 modelHash)`: `mov rdi, [rip+X]`, X = [`OUTFIT_PRESET_MAP`].
    OUTFIT_PRESET_MAP_READ, 0x00FB_4C77, [0x48 0x8b 0x3d 0xc2 0x49 0x8f 0x06]);
/// Pointer to the outfit preset map ([`ped_outfit`]): `{u32 capacity (power of two), u32, Entry*}`.
pub const OUTFIT_PRESET_MAP: u32 = 0x078A_9640;
site!(
    /// `OutfitContainer* OutfitContainer_Find(const u8 ref12[12])` (takes [`OUTFIT_CONTAINER_LOCK`]);
    /// its `mov edx, [rip+X]` reads [`OUTFIT_CONTAINER_MAP`].
    OUTFIT_CONTAINER_FIND, 0x0277_8940, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x48 0x8d 0x74 0x24 0x28 0x48 0x89 0xca 0x48 0x89 0xf1 0xe8 0x19 0xe8 0x3c 0xfe 0x8b]);
site!(
    /// In [`OUTFIT_CONTAINER_FIND`]: `lea rcx, [rip+X]` (X = [`OUTFIT_CONTAINER_LOCK`]), then
    /// `call Lock_Enter; mov edx, [rip+Y]` (Y = [`OUTFIT_CONTAINER_MAP`]).
    OUTFIT_CONTAINER_LOCK_READ, 0x0277_8961, [0x48 0x8d 0x0d 0x30 0xd1 0x11 0x05]);
site!(
    /// The `mov edx, [rip+X]` of [`OUTFIT_CONTAINER_FIND`], X = [`OUTFIT_CONTAINER_MAP`].
    OUTFIT_CONTAINER_MAP_READ, 0x0277_896D, [0x8b 0x15 0xad 0xd0 0x11 0x05]);
/// The loaded outfit containers: a flat hash map `{u32 group count, u32, Group*}` (see [`ped_outfit`]).
pub const OUTFIT_CONTAINER_MAP: u32 = 0x0789_5A20;
/// Its recursive lock ([`LOCK_ENTER`] / [`LOCK_LEAVE`]).
pub const OUTFIT_CONTAINER_LOCK: u32 = 0x0789_5A98;
site!(
    /// In `PedRenderData_BindLodDrawables` (`0x0046_9440`, the writer of the component entries'
    /// LOW/MID/HD drawables): `lea rdi, [rip+X]`, X = [`DWD_STORE`].
    DWD_STORE_READ, 0x0046_94DC, [0x48 0x8d 0x3d 0x1d 0x52 0x4c 0x0a]);
/// The drawable dictionary store ("DwdStore"). Outfit drawable ids are its slots: the entry writer
/// does `drawable = **(*GetEntryRaw(&DwdStore, id) + 0x30)` (the dictionary's first drawable).
pub const DWD_STORE: u32 = 0x0A92_E700;

/// Ped outfit presets, outfit containers and the drawable dictionary store.
pub mod ped_outfit {
    /// Archetype: `u32` ped type key (keys the preset map and the containers).
    pub const ARCH_TYPE_KEY: usize = 0x21C;
    /// Archetype: `u16` index of the preset the game last picked at random.
    pub const ARCH_LAST_RANDOM_PRESET: usize = 0x178;
    // Preset map (`*OUTFIT_PRESET_MAP`): open addressing, linear probing from `key & (cap - 1)`;
    // key 0 marks an empty entry.
    pub const PMAP_CAPACITY: usize = 0x00;
    pub const PMAP_ENTRIES: usize = 0x08;
    pub const PMAP_ENTRY_SIZE: usize = 24;
    pub const PMAP_E_KEY: usize = 0x00;
    pub const PMAP_E_COUNT: usize = 0x0C;
    pub const PMAP_E_PRESETS: usize = 0x10;
    // Preset (32 bytes).
    pub const PRESET_SIZE: usize = 32;
    /// `u32` name hash (what `Ped_BuildAssetOutfitRef` takes).
    pub const PRESET_HASH: usize = 0x00;
    /// `u32` asset id (first key of the preset's container).
    pub const PRESET_ASSET: usize = 0x04;
    /// `u8`: nonzero if the game may pick it at random.
    pub const PRESET_RANDOM: usize = 0x18;
    // Container map (`OUTFIT_CONTAINER_MAP`): groups of 16 control bytes (`< 0x80` = used, `0x80` =
    // empty) and 16 entries `{u32 key1 (preset asset), u32 key2 (archetype type key), Container*}`.
    pub const CMAP_GROUP_COUNT: usize = 0x00;
    pub const CMAP_GROUPS: usize = 0x08;
    pub const CMAP_GROUP_SIZE: usize = 272;
    pub const CMAP_GROUP_SLOTS: usize = 16;
    pub const CMAP_SLOT_SIZE: usize = 16;
    // Outfit container.
    /// `u32` item count, `Item**` items.
    pub const CONT_ITEM_COUNT: usize = 140;
    pub const CONT_ITEMS: usize = 144;
    /// `u32` component record count, `Record (*)[3]*`: record `i` is at
    /// `*(groups + 8 * (i / 3)) + RECORD_SIZE * (i % 3)`.
    pub const CONT_RECORD_COUNT: usize = 152;
    pub const CONT_RECORD_GROUPS: usize = 160;
    /// `u8` per item: detail levels streamed in so far (0 none .. 3 all).
    pub const CONT_ITEM_LOD_STATE: usize = 568;
    pub const RECORD_SIZE: usize = 40;
    pub const RECORDS_PER_GROUP: usize = 3;
    /// Record: item definition (`u32` item hash at [`ITEM_DEF_HASH`]); a record counts as a
    /// component only when these four pointers are set and the dependency list is not empty.
    pub const REC_ITEM_DEF: usize = 0x00;
    pub const REC_ITEM_REF: usize = 0x08;
    pub const REC_ASSET: usize = 0x18;
    pub const REC_DEPS: usize = 0x20;
    pub const ITEM_DEF_HASH: usize = 80;
    /// Dependency list: entries `{u32 streaming object, u16 kind, u8 detail}`, `u32` count.
    pub const DEPS_ENTRIES: usize = 0x00;
    pub const DEPS_COUNT: usize = 0x08;
    pub const DEP_SIZE: usize = 8;
    pub const DEP_OBJECT: usize = 0;
    pub const DEP_KIND: usize = 4;
    pub const DEP_DETAIL: usize = 6;
    /// Dependency kinds of the component's drawables: the default set and the alternate set the
    /// builder picks when the record asks for it.
    pub const DEP_KIND_DRAWABLE: u16 = 0;
    pub const DEP_KIND_DRAWABLE_ALT: u16 = 1;
    /// Detail byte: 0 goes to the record's `+0x30` (entry `+0x30`, HD), 1 to `+0x28` (entry `+0x18`,
    /// MID), 2 to `+0x2C` (entry `+0x00`, LOW).
    pub const DETAIL_HD: u8 = 0;
    pub const DETAIL_MID: u8 = 1;
    pub const DETAIL_LOW: u8 = 2;
    /// Outfit drawable ids are [`super::DWD_STORE`] slots (low 22 bits; all ones = none).
    pub const SLOT_MASK: u32 = 0x3F_FFFF;
    // Asset store (the DwdStore): first streaming object, slot array, slot size, slot count and the
    // loaded bitmap (`GetEntryRaw` = `0x0003_B530`).
    pub const STORE_BASE: usize = 0x08;
    pub const STORE_SLOTS: usize = 0x38;
    pub const STORE_SLOT_SIZE: usize = 0x40;
    pub const STORE_SLOT_COUNT: usize = 0x44;
    pub const STORE_LOADED_BITS: usize = 0x60;
    /// Drawable dictionary: values array (the entry writer takes value 0) and `u16` count.
    pub const DWD_VALUES: usize = 0x30;
    pub const DWD_VALUE_COUNT: usize = 0x38;
    // Ped render data per-component record (`*(rd + native_mesh::RD_COMP_RECORDS) + i * 0x110`).
    pub const RDREC_SIZE: usize = 0x110;
    /// `u32` item hash.
    pub const RDREC_ITEM_HASH: usize = 0x10;
    /// `u32` streaming objects of the detail levels (HD, MID, LOW).
    pub const RDREC_OBJ_HD: usize = 0x30;
    pub const RDREC_OBJ_MID: usize = 0x28;
    pub const RDREC_OBJ_LOW: usize = 0x2C;
}

// =================================================================================================
// Texture dictionaries and runtime textures
// =================================================================================================

/// Texture dictionary store layout: slots are 8-byte dictionary pointers (0 while not loaded);
/// a hash map from the dictionary's 64-bit name key ([`HASH64_NS`], namespace 2) to its slot.
pub mod txd_store {
    /// `u32` module id (what the add/remove-ref calls take).
    pub const MODULE: usize = 8;
    pub const SLOTS: usize = 56;
    pub const SLOT_SIZE: usize = 64;
    pub const SLOT_COUNT: usize = 68;
    /// Map entries (16 bytes: `u64 key, u32 slot (low 22 bits), u32 next`), buckets (`u32` first
    /// entry), bucket count.
    pub const MAP_ENTRIES: usize = 0x80;
    pub const MAP_BUCKETS: usize = 0x90;
    pub const MAP_BUCKET_COUNT: usize = 0x98;
    pub const SLOT_MASK: u32 = 0x3F_FFFF;
}
/// A texture dictionary: `u32` texture name hashes (sorted) and the textures in the same order.
pub mod txd {
    pub const KEYS: usize = 0x20;
    pub const KEY_COUNT: usize = 0x28;
    pub const VALUES: usize = 0x30;
    pub const VALUE_COUNT: usize = 0x38;
}
/// A texture: `u16` width and height at +0x38 / +0x3A, `u8` format at +0x3F.
pub mod texture {
    pub const WIDTH: usize = 0x38;
    pub const HEIGHT: usize = 0x3A;
}
site!(
    /// `u64 atHash64_Ns(u32 namespace, const char*)`: the 64-bit name hashes the stores key on
    /// (texture dictionaries use namespace 2).
    HASH64_NS, 0x04F6_6800, [0x89 0xc8 0x48 0x8b 0x0d 0x27 0x85 0xa9 0x04 0x48 0x6b 0xc0 0x58 0x48 0x8b 0x44 0x01 0x28]);
site!(
    /// `void Store_AddRef(u32 module, i32 slot, u32 kind)`: keeps a streamed slot loaded (kind 2).
    STORE_ADD_REF, 0x0528_D8A0, [0x41 0x57 0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x44 0x89 0xc6 0x89 0xd7 0x89 0xcb 0xe8 0xe9]);
site!(
    /// `void Store_RemoveRef(u32 module, i32 slot, u32 kind)`.
    STORE_REMOVE_REF, 0x0528_D980, [0x41 0x57 0x41 0x56 0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x44 0x89 0xc6 0x89 0xd7 0x89 0xcb 0xe8 0x09]);
site!(
    /// `mov rcx, [rip+X]` before a texture request in the gallery code: X ([`TEXTURE_MANAGER`]) is the
    /// downloadable-texture manager, which makes textures from image files in memory (DDS, PNG,
    /// JPEG) and registers each as a texture dictionary.
    TEXTURE_MANAGER_READ, 0x0289_9805, [0x48 0x8b 0x0d 0x44 0xbc 0x03 0x05]);
pub const TEXTURE_MANAGER: u32 = 0x078D_5450;
site!(
    /// `u32 TexMgr_RequestFromMemory(mgr, i32* outId, TexRequest*)`: queues decoding an image file in
    /// memory into a new texture dictionary (the buffer must stay valid until it is done). Returns
    /// 4 when queued.
    TEXTURE_REQUEST, 0x0274_DD60, [0x41 0x57 0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x48 0xc7 0x02 0xff 0xff 0xff 0xff 0x49 0x83]);
site!(
    /// `void TexMgr_Release(mgr, i32 id)`: frees a request and its texture dictionary.
    TEXTURE_RELEASE, 0x0274_D7F0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x48 0x8d 0xb1 0x78 0x7e 0x00 0x00 0x48 0x89 0xcb 0x89 0xd7 0x48]);
/// Texture request (`TexRequest`, 64 bytes) and the manager's records.
pub mod tex_request {
    pub const SIZE: usize = 64;
    /// `u64` dictionary key (HASH64_NS(2, name)).
    pub const KEY: usize = 0;
    /// The game's string (16 bytes; [`super::STRING_ASSIGN`] / [`super::STRING_FREE`]): the name.
    pub const NAME: usize = 8;
    pub const DATA: usize = 24;
    pub const LEN: usize = 32;
    /// `u32` 1 (JPEG down-scale divisor), then `u8` 1, `u8` 0 (no custom decoder).
    pub const SCALE: usize = 36;
    pub const FLAG_A: usize = 40;
    /// In the manager: `u32` record count and the records (`RECORD_SIZE` each; a request id is the
    /// record index), and its lock.
    pub const RECORD_COUNT: usize = 15260;
    pub const RECORDS: usize = 15264;
    pub const RECORD_SIZE: usize = 264;
    /// In a record: `u32` state (9 ready, 6/7 failed, 10 free) and the dictionary slot once ready.
    pub const STATE: usize = 0;
    pub const SLOT: usize = 144;
    pub const STATE_READY: u32 = 9;
    pub const STATE_FREE: u32 = 10;
    pub const LOCK: usize = 32376;
}
site!(
    /// `void String_Assign(String*, const char*, u64 len)`: the game's small string (heap above 14 bytes).
    STRING_ASSIGN, 0x001B_D1F0, [0x41 0x57 0x41 0x56 0x41 0x54 0x56 0x57 0x53 0x48 0x83 0xec 0x28 0xc5 0xf8 0x57 0xc0 0xc5 0xf8 0x11]);
site!(
    /// `void String_Free(String*)`.
    STRING_FREE, 0x003C_9020, [0x56 0x48 0x83 0xec 0x20 0x80 0x79 0x0f 0x00 0x48 0x89 0xce 0x78 0x0d 0x48 0x8b 0x0e 0x48 0x85 0xc9]);

// =================================================================================================
// Script command handlers (generated: hash, handler and its self-identification store)
// =================================================================================================

site!(
    /// The game's own exception table (`.pdata`: `begin, end, unwind` RVA triples, by address):
    /// every function's extent, which is how VIper finds command handlers by hash at run time. The
    /// image's data directories are not relied on (the patcher points them at a merged table, and
    /// not every loader keeps the headers readable); these are its first two entries.
    EXCEPTION_TABLE, 0x0ABC_F000, [0x00 0x10 0x00 0x00 0xec 0x10 0x00 0x00 0x58 0x0d 0x7a 0x06 0xf0 0x10 0x00 0x00 0x34 0x11 0x00 0x00 0xc4 0x0c 0x7a 0x06]);
/// Entries in [`EXCEPTION_TABLE`] (12 bytes each).
pub const EXCEPTION_TABLE_ENTRIES: u32 = 0x0036_CBAC / 12;
/// The code section `[start, end)`: handlers are only decoded inside it.
pub const CODE_START: u32 = 0x0000_1000;
pub const CODE_END: u32 = 0x05F4_0966;

/// Declares a [`Command`]: `name, hash, handler rva, [first bytes], id rva, [movabs bytes]`.
macro_rules! command {
    ($(#[$m:meta])* $name:ident, $hash:literal, $rva:literal, [$($b:literal)*], $id:literal, [$($i:literal)*]) => {
        $(#[$m])*
        pub const $name: Command = Command {
            name: stringify!($name),
            hash: $hash,
            handler: Site { name: stringify!($name), rva: $rva, bytes: &[$($b),*] },
            id: Site { name: concat!(stringify!($name), "_ID"), rva: $id, bytes: &[$($i),*] },
        };
    };
}

/// Call-context layout every handler takes (`rcx`): argument pointer, result pointer, argument
/// count and result count, in 8-byte slots. Vectors take two slots (`x, y, z, 0` as `f32`s),
/// entity handles two (16 bytes), everything else one (the low bytes of the slot).
pub mod command_ctx {
    pub const ARGS: usize = 0x00;
    pub const RESULT: usize = 0x08;
    pub const ARG_COUNT: usize = 0x10;
    pub const RESULT_COUNT: usize = 0x14;
    pub const SIZE: usize = 0x18;
}

command!(
    /// `() -> i32`: milliseconds of game time (the counter the game's timers use).
    GET_GAME_TIMER, 0x582C0998B0981713, 0x03E85810, [0x56 0x48 0x83 0xec 0x20 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x14 0xe8 0xcd], 0x03E85835, [0x48 0xb9 0x13 0x17 0x98 0xb0 0x98 0x09 0x2c 0x58]);
command!(
    /// `() -> f32`: the last frame's duration in seconds. Takes no lock.
    GET_FRAME_TIME, 0xEB31C3C7A18DFDD6, 0x03E85740, [0x56 0x48 0x83 0xec 0x20 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x1e 0xe8 0xcd], 0x03E8576F, [0x48 0xb9 0xd6 0xfd 0x8d 0xa1 0xc7 0xc3 0x31 0xeb]);
command!(
    /// `() -> Handle`: the local player's ped (an all-zero handle while there is none).
    PLAYER_PED_ID, 0x6471F11FF69D8A77, 0x04504480, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x37], 0x045044CA, [0x48 0xb9 0x77 0x8a 0x9d 0xf6 0x1f 0xf1 0x71 0x64]);
command!(
    /// `(Handle entity, bool) -> Vec3`: an entity's world position (zero for no entity). The flag picks the entity itself over its ped facade; pass `false`.
    GET_ENTITY_COORDS, 0x6C660BB25792A0F9, 0x03C09D00, [0x56 0x57 0x53 0x48 0x83 0xec 0x40 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x4f], 0x03C09D62, [0x48 0xb9 0xf9 0xa0 0x92 0x57 0xb2 0x0b 0x66 0x6c]);
command!(
    /// `(Handle entity) -> i32`: health, rounded down (1 while between 0 and 1).
    GET_ENTITY_HEALTH, 0x158C3F087DC97878, 0x03C09F50, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3b 0x48], 0x03C09F9D, [0x48 0xb9 0x78 0x78 0xc9 0x7d 0x08 0x3f 0x8c 0x15]);
command!(
    /// `() -> i32`: the game clock's hour.
    GET_CLOCK_HOURS, 0x3D4E6E6637D30DF7, 0x03CD0E10, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2b 0x48], 0x03CD0E4D, [0x48 0xb9 0xf7 0x0d 0xd3 0x37 0x66 0x6e 0x4e 0x3d]);
command!(
    /// `() -> i32`: the game clock's minute.
    GET_CLOCK_MINUTES, 0x47DC2440B1E9DDCE, 0x03CD0E60, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2b 0x48], 0x03CD0E9D, [0x48 0xb9 0xce 0xdd 0xe9 0xb1 0x40 0x24 0xdc 0x47]);
command!(
    /// `(i32 hour, i32 minute, i32 second, bool)`: sets the game clock. The flag also fires the game's time-changed event; pass `false`.
    SET_CLOCK_TIME, 0x04D21127C5AD3A60, 0x03CD69A0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x36 0x48], 0x03CD69E8, [0x48 0xb9 0x60 0x3a 0xad 0xc5 0x27 0x11 0xd2 0x04]);
command!(
    /// `(u64 model) -> bool`.
    IS_MODEL_A_VEHICLE, 0xD21824F5CAB09D98, 0x04460540, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x32 0x48], 0x04460584, [0x48 0xb9 0x98 0x9d 0xb0 0xca 0xf5 0x24 0x18 0xd2]);
command!(
    /// `(u64 model) -> bool`.
    IS_MODEL_A_PED, 0x292E82253C0F6216, 0x044604E0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x32 0x48], 0x04460524, [0x48 0xb9 0x16 0x62 0x0f 0x3c 0x25 0x82 0x2e 0x29]);
command!(
    /// `(u64 model) -> bool`: whether the game defines the model.
    IS_MODEL_VALID, 0xF848F103C6D37271, 0x0445F9B0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x32 0x48], 0x0445F9F4, [0x48 0xb9 0x71 0x72 0xd3 0xc6 0x03 0xf1 0x48 0xf8]);
command!(
    /// `(Vec3, Vec3) -> f32`: distance between two points. Takes no lock.
    VDIST, 0x4449261FC4102397, 0x04D01FF0, [0x56 0x48 0x83 0xec 0x40 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3c 0x48 0x8b], 0x04D0203D, [0x48 0xb9 0x97 0x23 0x10 0xc4 0x1f 0x26 0x49 0x44]);
command!(
    /// `() -> Handle`: the vehicle the player is in, else the one they last drove (zero for none).
    GET_PLAYER_VEHICLE, 0x4696A1E656B0C1F5, 0x04A83E40, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x37], 0x04A83E8A, [0x48 0xb9 0xf5 0xc1 0xb0 0x56 0xe6 0xa1 0x96 0x46]);
command!(
    /// `(Vec3 from, Vec3 to, i32 flags, Handle ignore, i32 options) -> i32 shape test`: a line probe
    /// run at once (the result is ready for [`GET_SHAPE_TEST_RESULT`] straight away). `flags`
    /// picks what it hits (see `viper::query::Hits`); `options & 3` are probe options.
    START_SHAPE_TEST_LOS_PROBE_SYNC, 0x5CE1AA79C886F927, 0x04462E00, [0x56 0x57 0x48 0x83 0xec 0x68 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x65 0x48], 0x04462E77, [0x48 0xb9 0x27 0xf9 0x86 0xc8 0x79 0xaa 0xe1 0x5c]);
command!(
    /// `(i32 test, bool* hit, Vec3* end, Vec3* normal, Handle* entity, bool onlyDynamic) -> i32`:
    /// 0 no such test, 1 still running, 2 done (the test is then released). Vectors are written as
    /// 16-byte aligned `x, y, z, 0`.
    GET_SHAPE_TEST_RESULT, 0xAEF704E212175383, 0x0445F390, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x4e 0x48], 0x0445F3F0, [0x48 0xb9 0x83 0x53 0x17 0x12 0xe2 0x04 0xf7 0xae]);
command!(
    /// `(Handle e, i32 kind, Vec3 force, Vec3 offset, i32 component, bool dirRelative, bool,
    /// bool forceRelative, bool, bool)`: pushes an entity that has a physics body. Kinds 0..=5 pick
    /// a force or an impulse, with or without rotation (as the game's scripts use them).
    APPLY_FORCE_TO_ENTITY, 0xCCC0F63B0EA170A2, 0x03C05850, [0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x81 0xec 0x80 0x00 0x00 0x00 0x83 0x79 0x10 0x00 0x48 0x89 0xcf 0x0f 0x88 0x99 0x00], 0x03C05906, [0x48 0xb9 0xa2 0x70 0xa1 0x0e 0x3b 0xf6 0xc0 0xcc]);
command!(
    /// `(Handle e)`: wakes a ped's, vehicle's or object's physics body (a resting body ignores
    /// velocity until woken).
    ACTIVATE_PHYSICS, 0x0F1DF8CF8EFCEE52, 0x044FBB70, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x32 0x48], 0x044FBBB4, [0x48 0xb9 0x52 0xee 0xfc 0x8e 0xcf 0xf8 0x1d 0x0f]);
command!(
    /// `(Handle e, i32 alpha 0..=255, bool skin)`: makes an entity see-through. The game keeps up to
    /// 96 such overrides; 255 is opaque, 0 invisible.
    SET_ENTITY_ALPHA, 0xE2618458F20896D4, 0x03C12E30, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3d 0x48], 0x03C12E7F, [0x48 0xb9 0xd4 0x96 0x08 0xf2 0x58 0x84 0x61 0xe2]);
command!(
    /// `(Handle e) -> i32`: the entity's alpha (its override, else its own).
    GET_ENTITY_ALPHA, 0xB050D415E44AFE9D, 0x03C097E0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3b 0x48], 0x03C0982D, [0x48 0xb9 0x9d 0xfe 0x4a 0xe4 0x15 0xd4 0x50 0xb0]);
command!(
    /// `(Handle e)`: removes the entity's alpha override.
    RESET_ENTITY_ALPHA, 0xB88626548BB4610B, 0x03C11D20, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x32 0x48], 0x03C11D64, [0x48 0xb9 0x0b 0x61 0xb4 0x8b 0x54 0x26 0x86 0xb8]);
command!(
    /// `(Vec3 at, f32* height) -> bool`: whether there is water (sea, lake, river) at the point's
    /// x/y, and its surface height. Only answers where the world is loaded.
    GET_WATER_HEIGHT, 0x5D9D3FC0230C96F5, 0x04A87930, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x40 0x48], 0x04A87982, [0x48 0xb9 0xf5 0x96 0x0c 0x23 0xc0 0x3f 0x9d 0x5d]);

command!(
    /// `(Handle entity, i32 health, Handle source, bool, bool as_damage)`: sets health (raising a ped's max health to it if needed). With `as_damage` a lower value is dealt as damage from `source` (a zero handle for none), so 0 kills the way damage does; without it the health is written directly and the ped stays standing even at 0. The first flag only matters at 0 for some protected peds; pass `false`. A negative health does nothing.
    SET_ENTITY_HEALTH, 0x742054EA53D89812, 0x03C13BE0, [0x56 0x57 0x48 0x83 0xec 0x58 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x58 0x48], 0x03C13C4A, [0x48 0xb9 0x12 0x98 0xd8 0x53 0xea 0x54 0x20 0x74]);
command!(
    /// `(Handle ped) -> i32`: the ped's max health.
    GET_PED_MAX_HEALTH, 0x17CDB10CB8FF5BE9, 0x04BCD2C0, [0x56 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x55 0x48 0x8d], 0x04BCD326, [0x48 0xb9 0xe9 0x5b 0xff 0xb8 0x0c 0xb1 0xcd 0x17]);
command!(
    /// `(Handle ped, i32 max)`: sets the ped's max health (current health is kept).
    SET_PED_MAX_HEALTH, 0xB0CBE62C0A09C873, 0x04BD9830, [0x56 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x51 0x48 0x8d], 0x04BD9892, [0x48 0xb9 0x73 0xc8 0x09 0x0a 0x2c 0xe6 0xcb 0xb0]);
command!(
    /// `(Handle ped)`: brings a dying or dead ped back in place, at full health. Does nothing to a ped that is alive or downed.
    RESURRECT_PED, 0x74639FCA8E43717C, 0x04BD5550, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x32 0x48], 0x04BD5594, [0x48 0xb9 0x7c 0x71 0x43 0x8e 0xca 0x9f 0x63 0x74]);
command!(
    /// `(Handle ped, i32 damage, i32 bone, Handle source, bool, u32 weapon)`: damages the ped through the game's full damage path (proofs, reactions, downed and death). Bone -1 is the default, a zero source is none, weapon 0 the generic one (only credited on a kill). The flag picks the damage flags 0xD0 over 0x90; pass `false`.
    APPLY_DAMAGE_TO_PED, 0x29C0E72B968EA831, 0x04BD88B0, [0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x68 0xc5 0xf8 0x29 0x74 0x24 0x50 0x83 0x79 0x10 0x00 0x48 0x89], 0x04BD894E, [0x48 0xb9 0x31 0xa8 0x8e 0x96 0x2b 0xe7 0xc0 0x29]);
command!(
    /// `(Handle ped) -> i32`: 0 alive, 4 downed, 5 dying, 6 dead (6 for no ped).
    GET_PED_DEATH_STATE, 0x7B4746AD264EF619, 0x04BCCC30, [0x56 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x55 0x48 0x8d], 0x04BCCC96, [0x48 0xb9 0x19 0xf6 0x4e 0x26 0xad 0x46 0x47 0x7b]);
command!(
    /// `(Handle ped, i32 flag) -> bool`: one of the ped's config flags (0 to 1115); `false` for no ped or a flag out of range.
    GET_PED_CONFIG_FLAG, 0x376D4AEC811ACEE7, 0x04BCC150, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3f 0x48], 0x04BCC1A1, [0x48 0xb9 0xe7 0xce 0x1a 0x81 0xec 0x4a 0x6d 0x37]);
command!(
    /// `(Handle ped, i32 flag, bool)`: sets or clears a config flag (0 to 1115). The game may refuse some flags for some peds (read it back).
    SET_PED_CONFIG_FLAG, 0x40BE3B9CE6EC01B3, 0x04BD8670, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3d 0x48], 0x04BD86BF, [0x48 0xb9 0xb3 0x01 0xec 0xe6 0x9c 0x3b 0xbe 0x40]);
command!(
    /// `(Handle ped, i32 attribute, bool)`: one of the ped's 163 combat attribute flags (0 to 162). Attribute 107 also gives an infinite clip.
    SET_PED_COMBAT_ATTRIBUTES, 0xF86A1FE660886B8C, 0x03CD7A40, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x5b 0x48], 0x03CD7AAD, [0x48 0xb9 0x8c 0x6b 0x88 0x60 0xe6 0x1f 0x6a 0xf8]);
command!(
    /// `(Handle ped, i32 accuracy)`: shooting accuracy in percent (0 to 100; larger values are ignored).
    SET_PED_ACCURACY, 0xE2B62149851047A3, 0x04BD78E0, [0x56 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x51 0x48 0x8d], 0x04BD7942, [0x48 0xb9 0xa3 0x47 0x10 0x85 0x49 0x21 0xb6 0xe2]);
command!(
    /// `(Handle ped, i32 type, f32 multiplier)`: how much damage of one type (0 to 18) the ped takes; 0 makes it immune to that type.
    SET_PED_DAMAGE_TYPE_MULTIPLIER, 0x3E81CFC1C0233E07, 0x04BD62E0, [0x56 0x48 0x83 0xec 0x40 0xc5 0xf8 0x29 0x74 0x24 0x30 0x83 0x79 0x10 0x00 0x48], 0x04BD6357, [0x48 0xb9 0x07 0x3e 0x23 0xc0 0xc1 0xcf 0x81 0x3e]);
command!(
    /// `(Handle vehicle, i32 seat) -> Handle`: the ped in a seat (-1 = driver, 0.. = passengers), zero if empty or no such seat.
    VEHICLE_SEAT_OCCUPANT, 0x8F49AC9944BF22DD, 0x04A85110, [0x56 0x57 0x53 0x48 0x83 0xec 0x40 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x4b], 0x04A8516E, [0x48 0xb9 0xdd 0x22 0xbf 0x44 0x99 0xac 0x49 0x8f]);
command!(
    /// `(Handle vehicle, i32 seat) -> bool`: whether the seat exists and is empty (-1 = driver, -2 = any seat).
    IS_VEHICLE_SEAT_FREE, 0x355B131B1FAD3E4E, 0x04A8A720, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3f 0x48], 0x04A8A771, [0x48 0xb9 0x4e 0x3e 0xad 0x1f 0x1b 0x13 0x5b 0x35]);
command!(
    /// `(Handle vehicle) -> i32`: seats minus one (the driver's): how many passengers fit.
    GET_VEHICLE_MAX_PASSENGERS, 0xEA19D1F9563AA0E3, 0x04A84370, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3b 0x48], 0x04A843BD, [0x48 0xb9 0xe3 0xa0 0x3a 0x56 0xf9 0xd1 0x19 0xea]);
command!(
    /// `(Handle vehicle, bool on, bool instantly, bool stay_off)`: starts or stops the engine; `stay_off` keeps a driver from restarting it.
    SET_VEHICLE_ENGINE_ON, 0x3465D18749B305EB, 0x04A93160, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x49 0x48], 0x04A931BB, [0x48 0xb9 0xeb 0x05 0xb3 0x49 0x87 0xd1 0x65 0x34]);
command!(
    /// `(Handle vehicle) -> bool`: whether the engine is on.
    IS_VEHICLE_ENGINE_ON, 0xD33613CFE552CF8A, 0x04A839C0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3c 0x48], 0x04A83A0E, [0x48 0xb9 0x8a 0xcf 0x52 0xe5 0xcf 0x13 0x36 0xd3]);
command!(
    /// `(Handle entity) -> i32`: the interior the entity is in, as the interior proxy's id (pool index and generation), 0 outside or for no entity. Reads the entity's interior location; no script thread needed.
    GET_INTERIOR_FROM_ENTITY, 0xA89B909E4BE89767, 0x03E8_5E00, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3b 0x48], 0x03E8_5E4D, [0x48 0xb9 0x67 0x97 0xe8 0x4b 0x9e 0x90 0x9b 0xa8]);
// Weapons (inventory items by name hash, or a `WeaponRef`: the 16-byte item key as four u32s)
// Weapons (inventory items by name hash, or a `WeaponRef`: the 16-byte item key as four u32s)
command!(
    /// `(Handle ped, u32 weapon)`: removes the weapon item from the ped's inventory (a queued inventory request; it is gone a moment later).
    REMOVE_WEAPON_FROM_PED, 0xFF803F19DF75E777, 0x04A8C470, [0x56 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x51 0x48 0x8d], 0x04A8C4D2, [0x48 0xb9 0x77 0xe7 0x75 0xdf 0x19 0x3f 0x80 0xff]);
command!(
    /// `(Handle ped, u32 weapon, bool, i32 slot, bool instant, bool force, i32 mode)`: puts an inventory weapon in a hand slot (0 = right hand). Pass `false, 0, false, true, 0` for a normal draw.
    SET_CURRENT_PED_WEAPON, 0xAB6883F352096D4D, 0x04A8ECA0, [0x41 0x57 0x41 0x56 0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00], 0x04A8ED42, [0x48 0xb9 0x4d 0x6d 0x09 0x52 0xf3 0x83 0x68 0xab]);
command!(
    /// `(Handle ped, u32* out, i32 slot, bool) -> bool`: the name hash of the weapon in a hand slot (0 = right hand). The flag compares against the slot's pending item; pass `false`.
    GET_CURRENT_PED_WEAPON, 0x465FE2ABC5781BB4, 0x04A82950, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x4c 0x48], 0x04A829AE, [0x48 0xb9 0xb4 0x1b 0x78 0xc5 0xab 0xe2 0x5f 0x46]);
command!(
    /// `(Handle ped, i32 flags) -> bool`: whether the ped holds a weapon of the kinds in `flags` (1 melee, 2 guns, 4 thrown).
    IS_PED_ARMED, 0xF5C1568E3496F097, 0x04A89230, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x5c 0x48], 0x04A8929E, [0x48 0xb9 0x97 0xf0 0x96 0x34 0x8e 0x56 0xc1 0xf5]);
command!(
    /// `(Handle ped, WeaponRef* weapon) -> i32`: the ammo the ped carries for the weapon's ammo type.
    GET_AMMO_IN_PED_WEAPON, 0xDE0AE69BB7DC0EC5, 0x04A81C40, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x5d 0x48], 0x04A81CAF, [0x48 0xb9 0xc5 0x0e 0xdc 0xb7 0x9b 0xe6 0x0a 0xde]);
command!(
    /// `(Handle ped, i32* out, WeaponRef* weapon) -> bool`: rounds in the clip (of the held weapon object, else the carried ammo capped at the clip size).
    GET_AMMO_IN_CLIP, 0x767F0AE99870FF7A, 0x04A81CC0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x66], 0x04A81D39, [0x48 0xb9 0x7a 0xff 0x70 0x98 0xe9 0x0a 0x7f 0x76]);
command!(
    /// `(Handle ped, WeaponRef* weapon, i32 rounds) -> bool`: sets the clip, capped at the clip size and the carried ammo.
    SET_AMMO_IN_CLIP, 0x29A34B68232D56CB, 0x04A8E1C0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x65], 0x04A8E238, [0x48 0xb9 0xcb 0x56 0x2d 0x23 0x68 0x4b 0xa3 0x29]);
command!(
    /// `(Handle ped, WeaponRef* weapon) -> bool`: fills the clip from the carried ammo.
    FILL_CLIP, 0xBAC7810A17F0FD26, 0x04A8CD00, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x5e 0x48], 0x04A8CD70, [0x48 0xb9 0x26 0xfd 0xf0 0x17 0x0a 0x81 0xc7 0xba]);
command!(
    /// `(Handle ped, WeaponRef* weapon) -> u32`: the hash of the ammo type the weapon uses (0 for none).
    GET_PED_AMMO_TYPE_FROM_WEAPON, 0xA9A929595062E985, 0x04A825F0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3f 0x48], 0x04A82641, [0x48 0xb9 0x85 0xe9 0x62 0x50 0x59 0x29 0xa9 0xa9]);
command!(
    /// `(Handle ped, u32 ammo_type, i32 count, u32 reason)`: sets the carried count of an ammo item, adding or removing the difference through the inventory. Removing needs one of the reasons in [`AMMO_SET_REASONS`].
    SET_PED_AMMO_BY_TYPE, 0xEE189281A02E1E0F, 0x04A90910, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3d 0x48], 0x04A9095F, [0x48 0xb9 0x0f 0x1e 0x2e 0xa0 0x81 0x92 0x18 0xee]);
command!(
    /// `(Handle ped, i32* out, u32 weapon) -> bool`: the most ammo the ped can carry for the weapon's ammo type.
    GET_MAX_AMMO, 0x85DF36CC23E9EDD3, 0x04A842E0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x65], 0x04A84358, [0x48 0xb9 0xd3 0xed 0xe9 0x23 0xcc 0x36 0xdf 0x85]);
command!(
    /// `(Handle ped, Vec3 at, i32 duration_ms, u32 firing_pattern, bool force)`: makes a ped aim and fire its weapon at a world coordinate (`Native_SetPedShootsAtCoord`).
    SET_PED_SHOOTS_AT_COORD, 0xF3B516B4BECDC0B1, 0x044C59B0, [0x56 0x57 0x53 0x48 0x83 0xec 0x50 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x74], 0x044C5A37, [0x48 0xb9 0xb1 0xc0 0xcd 0xbe 0xb4 0x16 0xb5 0xf3]);
command!(
    /// `(Handle ped, bool, bool animated)`: the ped drops the weapon in its hands: it leaves the inventory and the hands go empty.
    DROP_PED_WEAPON, 0x1ACCEB7BC3D619F5, 0x04A8BBB0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x5e 0x48], 0x04A8BC20, [0x48 0xb9 0xf5 0x19 0xd6 0xc3 0x7b 0xeb 0xcc 0x1a]);

/// Reasons [`SET_PED_AMMO_BY_TYPE`] accepts for removing ammo (any reason adds).
pub const AMMO_SET_REASONS: [u32; 4] = [0x518E_5C1C, 0x3B8F_078A, 0x8C64_6009, 0x9311_19C0];

// Control actions (`joaat("INPUT_...")`, pad 0)
command!(
    /// `(i32 pad, u32 control) -> bool`: whether a control action is held. Controls are `joaat("INPUT_...")`; pad 0 is the player's controls.
    IS_CONTROL_PRESSED, 0x6A8DA5B50C5DE432, 0x04BCF600, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x34 0x48], 0x04BCF646, [0x48 0xb9 0x32 0xe4 0x5d 0x0c 0xb5 0xa5 0x8d 0x6a]);
command!(
    /// `(i32 pad, u32 control) -> bool`: the opposite of [`IS_CONTROL_PRESSED`].
    IS_CONTROL_RELEASED, 0x0C7788229B711C18, 0x04BCF660, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x34 0x48], 0x04BCF6A6, [0x48 0xb9 0x18 0x1c 0x71 0x9b 0x22 0x88 0x77 0x0c]);
command!(
    /// `(i32 pad, u32 control) -> bool`: held now, not in the game's previous input update.
    IS_CONTROL_JUST_PRESSED, 0xE224B6D0A7FBE8EF, 0x04BCF540, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x34 0x48], 0x04BCF586, [0x48 0xb9 0xef 0xe8 0xfb 0xa7 0xd0 0xb6 0x24 0xe2]);
command!(
    /// `(i32 pad, u32 control) -> bool`: not held now, held in the previous input update.
    IS_CONTROL_JUST_RELEASED, 0x62C7BE19AF06BFDA, 0x04BCF5A0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x34 0x48], 0x04BCF5E6, [0x48 0xb9 0xda 0xbf 0x06 0xaf 0x19 0xbe 0xc7 0x62]);
command!(
    /// `(i32 pad, u32 control) -> f32`: the control's value, -1.0 to 1.0 (axes) or 0.0 to 1.0 (buttons, triggers).
    GET_CONTROL_NORMAL, 0xACD84A9C13C36472, 0x04BCA980, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3d 0x48], 0x04BCA9CF, [0x48 0xb9 0x72 0x64 0xc3 0x13 0x9c 0x4a 0xd8 0xac]);
command!(
    /// `(i32 pad, u32 control) -> f32`: the raw value, not clamped to -1.0..1.0 (mouse movement).
    GET_CONTROL_UNBOUND_NORMAL, 0x13ADF63AA47B2F63, 0x04BCA9E0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3d 0x48], 0x04BCAA2F, [0x48 0xb9 0x63 0x2f 0x7b 0xa4 0x3a 0xf6 0xad 0x13]);
command!(
    /// `(i32 pad, u32 control) -> i32`: the value scaled to 0..254 (127 = centre).
    GET_CONTROL_VALUE, 0x9792D3D826A18617, 0x04BCAA40, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x33 0x48], 0x04BCAA85, [0x48 0xb9 0x17 0x86 0xa1 0x26 0xd8 0xd3 0x92 0x97]);
command!(
    /// `(i32 pad, u32 control, bool also_related)`: disables a control action until the game's input update clears it (a frame or so: re-apply to hold it).
    DISABLE_CONTROL_ACTION, 0xF863094301664992, 0x04BC94F0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x32 0x48], 0x04BC9534, [0x48 0xb9 0x92 0x49 0x66 0x01 0x43 0x09 0x63 0xf8]);
command!(
    /// `(i32 pad, u32 control)`: re-enables a disabled control action.
    ENABLE_CONTROL_ACTION, 0xA29B3EAACAEDDFDA, 0x04BC9A60, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2a 0x48], 0x04BC9A9C, [0x48 0xb9 0xda 0xdf 0xed 0xca 0xaa 0x3e 0x9b 0xa2]);

command!(
    /// `(u8 player, Handle ped, bool, bool, bool keep_old) -> bool`: makes `ped` the player's ped (the game moves the player's camera, controls, wanted level and inventory link over; the old ped stays in the world as a ped). Player 0 is the local player. The two middle flags tune the hand-over of tasks and damage state; pass `false`. `keep_old` keeps extra state on the old ped; pass `false`. Returns whether the switch happened.
    CHANGE_PLAYER_PED, 0x0AB768C90340657C, 0x044FCEA0, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x5b 0x48], 0x044FCF0D, [0x48 0xb9 0x7c 0x65 0x40 0x03 0xc9 0x68 0xb7 0x0a]);
command!(
    /// `(Handle ped, bool can)`: lets the ped ragdoll (fall limp from hits, falls, impacts) or blocks it (bit 1 of the ragdoll component's block flags).
    SET_PED_CAN_RAGDOLL, 0xEC4B37BE93C4B292, 0x04BD7EF0, [0x56 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x54 0x48 0x8d], 0x04BD7F55, [0x48 0xb9 0x92 0xb2 0xc4 0x93 0xbe 0x37 0x4b 0xec]);

command!(
    /// `(Handle vehicle, f32 percent)`: top speed and pull change by `percent` (clamped -99..100; 100 doubles them). The game keeps it.
    MODIFY_VEHICLE_TOP_SPEED, 0x8B353295CA526C73, 0x04A8BE20, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x37 0x48], 0x04A8BE69, [0x48 0xb9 0x73 0x6c 0x52 0xca 0x95 0x32 0x35 0x8b]);
command!(
    /// `(Handle vehicle, f32 dirt)`: dirt level 0 (clean) .. 1 (filthy); it builds up again while driving.
    SET_VEHICLE_DIRT_LEVEL, 0xAB0EAE71BC5183FC, 0x04A95500, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x37 0x48], 0x04A95549, [0x48 0xb9 0xfc 0x83 0x51 0xbc 0x71 0xae 0x0e 0xab]);

command!(
    /// `(Handle vehicle) -> i32`: how many doors (hood and trunk included) the vehicle has.
    GET_VEHICLE_DOOR_COUNT, 0x187C68171888220C, 0x04A84E20, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3b 0x48], 0x04A84E6D, [0x48 0xb9 0x0c 0x22 0x88 0x18 0x17 0x68 0x7c 0x18]);
command!(
    /// `(Handle vehicle, i32 door) -> f32`: how far a door is open, 0 (shut) to 1 (0 for no such door). Doors: 0..3 front left, front right, rear left, rear right; 4 hood, 5 trunk.
    GET_VEHICLE_DOOR_ANGLE_RATIO, 0x098A5D55219FEBD4, 0x04A86410, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x48 0x48], 0x04A8646A, [0x48 0xb9 0xd4 0xeb 0x9f 0x21 0x55 0x5d 0x8a 0x09]);

command!(
    /// `(Handle vehicle) -> i32`: how many wheels the vehicle has (0 for boats).
    GET_VEHICLE_WHEEL_COUNT, 0x3FFEBA819F9FD60A, 0x04A87440, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3b 0x48], 0x04A8748D, [0x48 0xb9 0x0a 0xd6 0x9f 0x9f 0x81 0xba 0xfe 0x3f]);
command!(
    /// `(u32 nameHash)`: applies a timecycle modifier (hash in namespace 0) at full strength.
    SET_TIMECYCLE_MODIFIER, 0xDF6B189FEBC2F881, 0x03C16530, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x27 0x48], 0x03C16569, [0x48 0xb9 0x81 0xf8 0xc2 0xeb 0x9f 0x18 0x6b 0xdf]);
command!(
    /// `(f32)`: strength of the applied timecycle modifier (0 to 1).
    SET_TIMECYCLE_MODIFIER_STRENGTH, 0x3AB3C0C80248B363, 0x03C16580, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x29 0x48], 0x03C165BB, [0x48 0xb9 0x63 0xb3 0x48 0x02 0xc8 0xc0 0xb3 0x3a]);
command!(
    /// `()`: removes the applied timecycle modifier.
    CLEAR_TIMECYCLE_MODIFIER, 0x29CB6E04F1C0B50D, 0x03C066F0, [0x56 0x48 0x83 0xec 0x20 0x83 0x79 0x10 0x00 0x78 0x21 0x48 0x8d 0x35 0xde 0xdd], 0x03C0671F, [0x48 0xb9 0x0d 0xb5 0xc0 0xf1 0x04 0x6e 0xcb 0x29]);
command!(
    /// `() -> i32`: index of the applied timecycle modifier, -1 for none.
    GET_TIMECYCLE_MODIFIER_INDEX, 0x6C1D4C2C58FAC6BD, 0x03C0C9D0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2b 0x48], 0x03C0CA0D, [0x48 0xb9 0xbd 0xc6 0xfa 0x58 0x2c 0x4c 0x1d 0x6c]);

// World state.
command!(
    /// `() -> i32`: the game date's day of the month (1 to 31).
    GET_CLOCK_DAY_OF_MONTH, 0x3ABB7F5A20D02869, 0x03CD0D70, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2b 0x48], 0x03CD0DAD, [0x48 0xb9 0x69 0x28 0xd0 0x20 0x5a 0x7f 0xbb 0x3a]);
command!(
    /// `() -> i32`: the game date's day of the week (0 = Sunday).
    GET_CLOCK_DAY_OF_WEEK, 0x804CFF89B22FD2B3, 0x03CD0DC0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2b 0x48], 0x03CD0DFD, [0x48 0xb9 0xb3 0xd2 0x2f 0xb2 0x89 0xff 0x4c 0x80]);
command!(
    /// `() -> i32`: the game date's month (0 = January).
    GET_CLOCK_MONTH, 0x86154E53D2BB1703, 0x03CD0EB0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2b 0x48], 0x03CD0EED, [0x48 0xb9 0x03 0x17 0xbb 0xd2 0x53 0x4e 0x15 0x86]);
command!(
    /// `() -> i32`: the game date's year.
    GET_CLOCK_YEAR, 0x73B5B7451EC9235D, 0x03CD0F50, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2b 0x48], 0x03CD0F8D, [0x48 0xb9 0x5d 0x23 0xc9 0x1e 0x45 0xb7 0xb5 0x73]);
command!(
    /// `() -> i32`: the game clock's second.
    GET_CLOCK_SECONDS, 0x9D4A0F7F49EFE541, 0x03CD0F00, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2b 0x48], 0x03CD0F3D, [0x48 0xb9 0x41 0xe5 0xef 0x49 0x7f 0x0f 0x4a 0x9d]);
command!(
    /// `(i32 day, i32 month, i32 year)`: sets the game date (month 0 to 11, year 1970 to 2499; an invalid date is ignored).
    SET_CLOCK_DATE, 0xA9D6BE1DFD52CF6D, 0x03CD68F0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2e 0x48], 0x03CD6930, [0x48 0xb9 0x6d 0xcf 0x52 0xfd 0x1d 0xbe 0xd6 0xa9]);
command!(
    /// `(i32 hours, i32 minutes, i32 seconds)`: moves the game clock forward (rolling the date over).
    ADD_TO_CLOCK_TIME, 0x88FE2CC95483DAE3, 0x03CCD6D0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2e 0x48], 0x03CCD710, [0x48 0xb9 0xe3 0xda 0x83 0x54 0xc9 0x2c 0xfe 0x88]);
command!(
    /// `(i32 ms)`: how many real milliseconds a game minute lasts (the game's default is 5000; 0 is ignored).
    SET_MILLISECONDS_PER_GAME_MINUTE, 0xB7253097FB1124C7, 0x03CD7780, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x27 0x48], 0x03CD77B9, [0x48 0xb9 0xc7 0x24 0x11 0xfb 0x97 0x30 0x25 0xb7]);
command!(
    /// `()`: back to 5000 ms per game minute.
    RESET_MILLISECONDS_PER_GAME_MINUTE, 0xD20E6BAF34F4CF18, 0x03CD62D0, [0x56 0x48 0x83 0xec 0x20 0x83 0x79 0x10 0x00 0x78 0x21 0x48 0x8d 0x35 0xfe 0xe1], 0x03CD62FF, [0x48 0xb9 0x18 0xcf 0xf4 0x34 0xaf 0x6b 0x0e 0xd2]);
command!(
    /// `(u32 weather, bool now, bool hold, bool blend, f32 blend_seconds, bool, bool)`: the weather by name hash (the game maps some names to its own variants first). `now` changes it at once, `hold` keeps it; with `blend` and a positive time it blends over instead. Pass `false` for the last two flags.
    SET_WEATHER_TYPE, 0x01F6A4A5A6E8B0E5, 0x03E920D0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x5e 0x48], 0x03E92140, [0x48 0xb9 0xe5 0xb0 0xe8 0xa6 0xa5 0xa4 0xf6 0x01]);
command!(
    /// `(u32 weather, f32 seconds, f32)`: blends from the current weather to `weather` over `seconds`. Takes no hold.
    SET_WEATHER_TYPE_OVERTIME, 0xB271E5BC174BBA1F, 0x03E92070, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x31 0x48], 0x03E920B3, [0x48 0xb9 0x1f 0xba 0x4b 0x17 0xbc 0xe5 0x71 0xb2]);
command!(
    /// `(u32 from, u32 to, f32 blend, bool)`: sets the two weathers being blended and how far (0 = `from`, 1 = `to`).
    SET_CURR_WEATHER_STATE, 0x5E2192A205C1C357, 0x03E92010, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x37 0x48], 0x03E92059, [0x48 0xb9 0x57 0xc3 0xc1 0x05 0xa2 0x92 0x21 0x5e]);
command!(
    /// `(*mut u32 from, *mut u32 to, *mut f32 blend)`: the two weathers being blended and how far.
    GET_CURR_WEATHER_STATE, 0xCBD0EB0DF539864D, 0x03E889D0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x30 0x48], 0x03E88A12, [0x48 0xb9 0x4d 0x86 0x39 0xf5 0x0d 0xeb 0xd0 0xcb]);
command!(
    /// `(f32)`: holds the rain at this level (0 to 1) whatever the weather.
    SET_RAIN_LEVEL, 0xA0A82DD5D52BBF6E, 0x03E92150, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x29 0x48], 0x03E9218B, [0x48 0xb9 0x6e 0xbf 0x2b 0xd5 0xd5 0x2d 0xa8 0xa0]);
command!(
    /// `()`: lets the weather decide the rain again.
    CLEAR_RAIN_LEVEL, 0xA117AF47CF2C2E11, 0x03E834B0, [0x56 0x48 0x83 0xec 0x20 0x83 0x79 0x10 0x00 0x78 0x21 0x48 0x8d 0x35 0x1e 0x10], 0x03E834DF, [0x48 0xb9 0x11 0x2e 0x2c 0xcf 0x47 0xaf 0x17 0xa1]);
command!(
    /// `(f32)`: holds the snow on the ground at this level (0 to 1) whatever the weather.
    SET_SNOW_LEVEL, 0x6A9F030D8D984D25, 0x03E913A0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x29 0x48], 0x03E913DB, [0x48 0xb9 0x25 0x4d 0x98 0x8d 0x0d 0x03 0x9f 0x6a]);
command!(
    /// `()`: lets the weather decide the snow again.
    CLEAR_SNOW_LEVEL, 0x3A56D3FE817FF82F, 0x03E831B0, [0x56 0x48 0x83 0xec 0x20 0x83 0x79 0x10 0x00 0x78 0x21 0x48 0x8d 0x35 0x1e 0x13], 0x03E831DF, [0x48 0xb9 0x2f 0xf8 0x7f 0x81 0xfe 0xd3 0x56 0x3a]);



command!(
    /// `(Vec3 at, i32 kind, i32, f32 damage_scale, bool audible, bool invisible, f32 camera_shake)`: an explosion of a kind from the game's explosion table. Pass 0 for the unnamed int.
    ADD_EXPLOSION, 0xC5985661AC45DA60, 0x03C048A0, [0x56 0x57 0x48 0x83 0xec 0x58 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x61 0x48], 0x03C04913, [0x48 0xb9 0x60 0xda 0x45 0xac 0x61 0x56 0x98 0xc5]);
command!(
    /// `(i32 kind, Vec3 center, f32 radius) -> bool`: whether an explosion of that kind (-1 = any) is going off there.
    IS_EXPLOSION_IN_SPHERE, 0x27D3446F29D227B9, 0x03C0E9D0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x44 0x48], 0x03C0EA26, [0x48 0xb9 0xb9 0x27 0xd2 0x29 0x6f 0x44 0xd3 0x27]);

command!(
    /// `(f32)`: caps how much moving traffic the population puts around (1 normal, 0 none). Held until reset.
    SET_RANDOM_VEHICLE_DENSITY, 0xFA3FF61B2CBDA50C, 0x04A8E170, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x29 0x48], 0x04A8E1AB, [0x48 0xb9 0x0c 0xa5 0xbd 0x2c 0x1b 0xf6 0x3f 0xfa]);
command!(
    /// `(f32)`: caps how many parked vehicles it puts around (1 normal, 0 none). Held until reset.
    SET_PARKED_VEHICLE_DENSITY, 0xE0650B81A99AC517, 0x04A90870, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x29 0x48], 0x04A908AB, [0x48 0xb9 0x17 0xc5 0x9a 0xa9 0x81 0x0b 0x65 0xe0]);
command!(
    /// `()`: traffic back to the game's own amount.
    RESET_RANDOM_VEHICLE_DENSITY, 0x3210EACB106ACAB4, 0x04A7F920, [0x56 0x48 0x83 0xec 0x20 0x83 0x79 0x10 0x00 0x78 0x21 0x48 0x8d 0x35 0xae 0x4b], 0x04A7F94F, [0x48 0xb9 0xb4 0xca 0x6a 0x10 0xcb 0xea 0x10 0x32]);
command!(
    /// `()`: parked vehicles back to the game's own amount.
    RESET_PARKED_VEHICLE_DENSITY, 0xEDDCDDDD92A5C845, 0x04A7FB90, [0x56 0x48 0x83 0xec 0x20 0x83 0x79 0x10 0x00 0x78 0x21 0x48 0x8d 0x35 0x3e 0x49], 0x04A7FBBF, [0x48 0xb9 0x45 0xc8 0xa5 0x92 0xdd 0xdd 0xdc 0xed]);
command!(
    /// `()`: the weather's lightning flashes once soon (whatever the weather).
    FORCE_LIGHTNING_FLASH, 0xAEF05F7FC9624A4D, 0x03E84720, [0x56 0x48 0x83 0xec 0x20 0x83 0x79 0x10 0x00 0x78 0x21 0x48 0x8d 0x35 0xae 0xfd], 0x03E8474F, [0x48 0xb9 0x4d 0x4a 0x62 0xc9 0x7f 0x5f 0xf0 0xae]);

command!(
    /// `(u64 name) -> i32`: the first interior of that name (0 for none).
    GET_INTERIOR_FROM_NAME, 0xABBC7BD3B2060572, 0x03E85DA0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x31 0x48], 0x03E85DE3, [0x48 0xb9 0x72 0x05 0x06 0xb2 0xd3 0x7b 0xbc 0xab]);
command!(
    /// `(i32 interior, *mut Vec3, *mut u64 name)`: where an interior is and its name hash (zeros for no interior).
    GET_INTERIOR_LOCATION_AND_NAME, 0xC3D4FD797BAE1782, 0x03E85EB0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2f 0x48], 0x03E85EF1, [0x48 0xb9 0x82 0x17 0xae 0x7b 0x79 0xfd 0xd4 0xc3]);
command!(
    /// `(i32 interior) -> bool`: whether the interior is loaded.
    IS_INTERIOR_READY, 0x2BA240376BEA9F2D, 0x03E8BDF0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x31 0x48], 0x03E8BE33, [0x48 0xb9 0x2d 0x9f 0xea 0x6b 0x37 0x40 0xa2 0x2b]);
command!(
    /// `(i32 interior, u32 set)`: switches an entity set (a group of the interior's props, by name hash) on.
    ACTIVATE_INTERIOR_ENTITY_SET, 0x26FA619ECE2C18F9, 0x03E824A0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2a 0x48], 0x03E824DC, [0x48 0xb9 0xf9 0x18 0x2c 0xce 0x9e 0x61 0xfa 0x26]);
command!(
    /// `(i32 interior, u32 set)`: switches an entity set off.
    DEACTIVATE_INTERIOR_ENTITY_SET, 0x7A3440DE25F038B4, 0x03E93680, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2a 0x48], 0x03E936BC, [0x48 0xb9 0xb4 0x38 0xf0 0x25 0xde 0x40 0x34 0x7a]);
command!(
    /// `(i32 interior, u32 set) -> bool`.
    IS_INTERIOR_ENTITY_SET_ACTIVE, 0xAB6E5C88EE520CAC, 0x03E93570, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x34 0x48], 0x03E935B6, [0x48 0xb9 0xac 0x0c 0x52 0xee 0x88 0x5c 0x6e 0xab]);

// Audio: radio
command!(
    /// `() -> i32`: the index of the station the player listens to (255 for none, e.g. on foot).
    PLAYER_RADIO_STATION_INDEX, 0x3F95236C1750883B, 0x04BF4920, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2b 0x48], 0x04BF495D, [0x48 0xb9 0x3b 0x88 0x50 0x17 0x6c 0x23 0x95 0x3f]);
command!(
    /// `() -> u32`: the name hash of the player's station (0 for none).
    PLAYER_RADIO_STATION_NAME, 0x0329D4DB2FC4C2D5, 0x04BF48C0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3e], 0x04BF4911, [0x48 0xb9 0xd5 0xc2 0xc4 0x2f 0xdb 0xd4 0x29 0x03]);
command!(
    /// `(i32 index) -> u32`: the name hash of the station at that index of the unlocked list.
    RADIO_STATION_NAME, 0xFB9357464D7135EA, 0x04BF4A40, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x43], 0x04BF4A96, [0x48 0xb9 0xea 0x35 0x71 0x4d 0x46 0x57 0x93 0xfb]);
command!(
    /// `() -> i32`: how many stations are unlocked (listed by index).
    UNLOCKED_RADIO_STATION_COUNT, 0xAF1FE2180E9DF134, 0x04BF4630, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2b 0x48], 0x04BF466D, [0x48 0xb9 0x34 0xf1 0x9d 0x0e 0x18 0xe2 0x1f 0xaf]);
command!(
    /// `(u32 name hash)`: hides a station from the list (the list is re-sorted).
    LOCK_RADIO_STATION, 0x4F4A39ADD16BF546, 0x04BF6DC0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x27 0x48], 0x04BF6DF9, [0x48 0xb9 0x46 0xf5 0x6b 0xd1 0xad 0x39 0x4a 0x4f]);
command!(
    /// `(u32 name hash)`: puts a locked station back in the list.
    UNLOCK_RADIO_STATION, 0xEE3CB3E2D33ED8E3, 0x04BFA820, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x27 0x48], 0x04BFA859, [0x48 0xb9 0xe3 0xd8 0x3e 0xd3 0xe2 0xb3 0x3c 0xee]);


// Stats, saving, ped config flags
command!(
    /// `(ptr StatId) -> bool`: whether the game has that stat. `StatId` is `{u32 base, u32 item, u32 scope}` (name hashes; 0 for none).
    STAT_IS_VALID, 0xE368BC003B701E68, 0x04463F40, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x32 0x48], 0x04463F84, [0x48 0xb9 0x68 0x1e 0x70 0x3b 0x00 0xbc 0x68 0xe3]);
command!(
    /// `(ptr StatId, ptr i32 out) -> bool` (false for no such stat).
    STAT_GET_INT, 0x37FD10C1898043D5, 0x04463DE0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x36 0x48], 0x04463E28, [0x48 0xb9 0xd5 0x43 0x80 0x89 0xc1 0x10 0xfd 0x37]);
command!(
    /// `(ptr StatId, ptr f32 out) -> bool`.
    STAT_GET_FLOAT, 0x63953AB228519363, 0x04463D80, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x36 0x48], 0x04463DC8, [0x48 0xb9 0x63 0x93 0x51 0x28 0xb2 0x3a 0x95 0x63]);
command!(
    /// `(ptr StatId, ptr u8 out) -> bool`.
    STAT_GET_BOOL, 0x518C0B70EE4A192D, 0x04463CC0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x36 0x48], 0x04463D08, [0x48 0xb9 0x2d 0x19 0x4a 0xee 0x70 0x0b 0x8c 0x51]);
command!(
    /// `() -> bool`: queues an autosave (false if refused: one is already running, or saving is off).
    DO_AUTOSAVE, 0xC558FB942845F764, 0x04461180, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2c 0x48], 0x044611BE, [0x48 0xb9 0x64 0xf7 0x45 0x28 0x94 0xfb 0x58 0xc5]);
command!(
    /// `() -> bool`.
    IS_AUTOSAVE_IN_PROGRESS, 0xF5B05E48C919637E, 0x044600C0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2c 0x48], 0x044600FE, [0x48 0xb9 0x7e 0x63 0x19 0xc9 0x48 0x5e 0xb0 0xf5]);

// Ped appearance: outfits
command!(
    /// `() -> u32`: a new, empty outfit handle (`slot | generation << 16`; low half 0xFFFF for none).
    OUTFIT_CREATE, 0xF3C87E2F9F2FF6B1, 0x03E8F4A0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x33], 0x03E8F4E6, [0x48 0xb9 0xb1 0xf6 0x2f 0x9f 0x2f 0x7e 0xc8 0xf3]);
command!(
    /// `(u32 outfit)`: gives the handle back.
    OUTFIT_RELEASE, 0x8D7FC24751107432, 0x03E8EE50, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x27 0x48], 0x03E8EE89, [0x48 0xb9 0x32 0x74 0x10 0x51 0x47 0xc2 0x7f 0x8d]);
command!(
    /// `(Handle ped, u32 outfit) -> bool`: fills the outfit with everything the ped wears now.
    OUTFIT_CAPTURE_PED, 0xB50C7619AE6B8700, 0x03E83710, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3f 0x48], 0x03E83761, [0x48 0xb9 0x00 0x87 0x6b 0xae 0x19 0x76 0x0c 0xb5]);
command!(
    /// `(u32 outfit, u64 item)`: adds a clothing item (`hash | variant << 32`), or every item of an outfit by its hash -> bool.
    OUTFIT_ADD_ITEM, 0x702229C7017811F7, 0x03E82810, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x03E82857, [0x48 0xb9 0xf7 0x11 0x78 0x01 0xc7 0x29 0x22 0x70]);
command!(
    /// `(u32 outfit, u32 item hash) -> bool`.
    OUTFIT_REMOVE_ITEM, 0x015459341C6A1F83, 0x03E8F0B0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x34 0x48], 0x03E8F0F6, [0x48 0xb9 0x83 0x1f 0x6a 0x1c 0x34 0x59 0x54 0x01]);
command!(
    /// `(u32 outfit, u64 item) -> bool`: changes the variant of an item already in the outfit.
    OUTFIT_SET_ITEM_VARIANT, 0xE06C2F161AC98A65, 0x03E93010, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x03E93057, [0x48 0xb9 0x65 0x8a 0xc9 0x1a 0x16 0x2f 0x6c 0xe0]);
command!(
    /// `(u32 outfit) -> 12 bytes in 2 slots`: the streaming request behind it (once requested).
    OUTFIT_REQUEST_ID, 0xAFA09F8BEEEE7FB7, 0x03E84BB0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x40], 0x03E84C03, [0x48 0xb9 0xb7 0x7f 0xee 0xee 0x8b 0x9f 0xa0 0xaf]);
command!(
    /// `(12-byte request id in 2 slots) -> bool`.
    OUTFIT_REQUEST_IS_LOADED, 0xFCB8DFE9665755DB, 0x03E89020, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x40 0x48], 0x03E89072, [0x48 0xb9 0xdb 0x55 0x57 0x66 0xe9 0xdf 0xb8 0xfc]);
command!(
    /// `(Handle ped, 12-byte request id in 2 slots, bool) -> bool`: dresses the ped in a loaded outfit; pass `false`.
    PED_APPLY_OUTFIT_REQUEST, 0x33E80177B03DA5B6, 0x03E82A30, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x56 0x48], 0x03E82A98, [0x48 0xb9 0xb6 0xa5 0x3d 0xb0 0x77 0x01 0xe8 0x33]);
command!(
    /// `(Handle ped, u32 item or outfit hash)`: takes that item off the ped.
    PED_STRIP_ITEM, 0xD91AA37E72B91618, 0x03E8F1D0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x03E8F217, [0x48 0xb9 0x18 0x16 0xb9 0x72 0x7e 0xa3 0x1a 0xd9]);
command!(
    /// `(Handle ped, u32 item or outfit hash) -> bool`.
    PED_IS_WEARING, 0xB9548C32BD16DC09, 0x03E8BF70, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3f 0x48], 0x03E8BFC1, [0x48 0xb9 0x09 0xdc 0x16 0xbd 0x32 0x8c 0x54 0xb9]);

// Cameras: gameplay and rendered views, script cameras (i32 handles), shakes, streaming focus
command!(
    /// `() -> Vec3`: the gameplay camera's position.
    GET_GAMEPLAY_CAM_COORD, 0xF467A691A6ACDFDF, 0x03CD1E40, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x37], 0x03CD1E8A, [0x48 0xb9 0xdf 0xdf 0xac 0xa6 0x91 0xa6 0x67 0xf4]);
command!(
    /// `(i32 order) -> Vec3`: its rotation in radians (order 2: x pitch, y roll, z heading).
    GET_GAMEPLAY_CAM_ROT, 0xA7D6A859FDAD2D4A, 0x03CD1FC0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3c], 0x03CD200F, [0x48 0xb9 0x4a 0x2d 0xad 0xfd 0x59 0xa8 0xd6 0xa7]);
command!(
    /// `() -> f32`: its vertical field of view, degrees.
    GET_GAMEPLAY_CAM_FOV, 0x311391AF095691A5, 0x03CD1EA0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x03CD1EE7, [0x48 0xb9 0xa5 0x91 0x56 0x09 0xaf 0x91 0x13 0x31]);
command!(
    /// `() -> Vec3`: the position the last frame was drawn from (gameplay, script or cutscene camera).
    GET_FINAL_RENDERED_CAM_COORD, 0x13D4BE90ACAD1FDA, 0x03CD2F10, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x37], 0x03CD2F5A, [0x48 0xb9 0xda 0x1f 0xad 0xac 0x90 0xbe 0xd4 0x13]);
command!(
    /// `(i32 order) -> Vec3`: its rotation, radians.
    GET_FINAL_RENDERED_CAM_ROT, 0x7A22D9359FD97A42, 0x03CD3090, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3c], 0x03CD30DF, [0x48 0xb9 0x42 0x7a 0xd9 0x9f 0x35 0xd9 0x22 0x7a]);
command!(
    /// `() -> f32`: its field of view, degrees.
    GET_FINAL_RENDERED_CAM_FOV, 0xE1AF7095FB508868, 0x03CD2FD0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x03CD3017, [0x48 0xb9 0x68 0x88 0x50 0xfb 0x95 0x70 0xaf 0xe1]);
command!(
    /// `() -> f32`: its near clip distance.
    GET_FINAL_RENDERED_CAM_NEAR_CLIP, 0x5C1AA3DF0CD60C71, 0x03CD3030, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x03CD3077, [0x48 0xb9 0x71 0x0c 0xd6 0x0c 0xdf 0xa3 0x1a 0x5c]);
command!(
    /// `() -> f32`: its far clip distance.
    GET_FINAL_RENDERED_CAM_FAR_CLIP, 0x8F2AF5909D142522, 0x03CD2F70, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x03CD2FB7, [0x48 0xb9 0x22 0x25 0x14 0x9d 0x90 0xf5 0x2a 0x8f]);
command!(
    /// `() -> bool`: whether the gameplay camera is an aiming camera.
    IS_AIM_CAM_ACTIVE, 0x46F61F889670BA90, 0x03CD4100, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2c 0x48], 0x03CD413E, [0x48 0xb9 0x90 0xba 0x70 0x96 0x88 0x1f 0xf6 0x46]);
command!(
    /// `(i32 cam) -> bool`.
    DOES_CAM_EXIST, 0x89B028FBEAC52BA8, 0x03CD0250, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x31 0x48], 0x03CD0293, [0x48 0xb9 0xa8 0x2b 0xc5 0xea 0xfb 0x28 0xb0 0x89]);
command!(
    /// `(i32 cam, bool)`: makes a script camera the script director's active one.
    SET_CAM_ACTIVE, 0x9EC7FF3778D6A435, 0x03CD64A0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2e 0x48], 0x03CD64E0, [0x48 0xb9 0x35 0xa4 0xd6 0x78 0x37 0xff 0xc7 0x9e]);
command!(
    /// `(i32 cam) -> bool`.
    IS_CAM_ACTIVE, 0xE7EF47199C103381, 0x03CD3AE0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x31 0x48], 0x03CD3B23, [0x48 0xb9 0x81 0x33 0x10 0x9c 0x19 0x47 0xef 0xe7]);
command!(
    /// `(i32 cam) -> bool`: whether the frame is drawn from this camera.
    IS_CAM_RENDERING, 0x3AC92C60BBEA0759, 0x03CD3BA0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x31 0x48], 0x03CD3BE3, [0x48 0xb9 0x59 0x07 0xea 0xbb 0x60 0x2c 0xc9 0x3a]);
command!(
    /// `(i32 cam) -> bool`: whether it is blending in from another camera.
    IS_CAM_INTERPOLATING, 0x55E842D4A87070E3, 0x03CD3B40, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x31 0x48], 0x03CD3B83, [0x48 0xb9 0xe3 0x70 0x70 0xa8 0xd4 0x42 0xe8 0x55]);
command!(
    /// `(i32 cam, Vec3, bool)`.
    SET_CAM_COORD, 0x611B6219061182BE, 0x03CD6540, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3d 0x48], 0x03CD658F, [0x48 0xb9 0xbe 0x82 0x11 0x06 0x19 0x62 0x1b 0x61]);
command!(
    /// `(i32 cam, Vec3 rotation, i32 order, bool) -> bool`: radians.
    SET_CAM_ROT, 0xF52878E69C20597E, 0x03CD67E0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x41 0x48], 0x03CD6833, [0x48 0xb9 0x7e 0x59 0x20 0x9c 0xe6 0x78 0x28 0xf5]);
command!(
    /// `(i32 cam, f32)`: clamped to 1..130 degrees.
    SET_CAM_FOV, 0x77262BD6D89991A6, 0x03CD6640, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2c 0x48], 0x03CD667E, [0x48 0xb9 0xa6 0x91 0x99 0xd8 0xd6 0x2b 0x26 0x77]);
command!(
    /// `(i32 cam, f32)`: at least 0.01.
    SET_CAM_NEAR_CLIP, 0x8D59EC9B56DBFD7D, 0x03CD66E0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2c 0x48], 0x03CD671E, [0x48 0xb9 0x7d 0xfd 0xdb 0x56 0x9b 0xec 0x59 0x8d]);
command!(
    /// `(i32 cam, f32)`.
    SET_CAM_FAR_CLIP, 0x09CFDEEEA1CD7E84, 0x03CD65A0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2c 0x48], 0x03CD65DE, [0x48 0xb9 0x84 0x7e 0xcd 0xa1 0xee 0xde 0xcf 0x09]);
command!(
    /// `(i32 cam, Vec3 pos, Vec3 rot, f32 fov, i32 ms, i32 graph_pos, i32 graph_rot, i32 order, bool, bool)`: with `ms` 0 sets the view at once (with `ms` > 0 it needs the game's script update; nothing happens from a mod).
    SET_CAM_PARAMS, 0x47C2B2F55B844000, 0x03CD6730, [0x56 0x57 0x55 0x53 0x48 0x83 0xec 0x78 0x83 0x79 0x10 0x00 0x48 0x89 0xcf 0x0f], 0x03CD67C9, [0x48 0xb9 0x00 0x40 0x84 0x5b 0xf5 0xb2 0xc2 0x47]);
command!(
    /// `(i32 to, i32 from, i32 ms, i32 graph_pos, i32 graph_rot)`: activates `to`, blending from `from` (graph 0 linear, 1 ease in, 2 ease out, 3 both).
    SET_CAM_ACTIVE_WITH_INTERP, 0x783E537074EA51D6, 0x03CD6440, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3b 0x48], 0x03CD648D, [0x48 0xb9 0xd6 0x51 0xea 0x74 0x70 0x53 0x3e 0x78]);
command!(
    /// `(i32 cam, Handle entity, Vec3 offset, bool relative)`: the camera rides on the entity at `offset` (its own axes when `relative`).
    ATTACH_CAM_TO_ENTITY, 0x904F5A6D023F2080, 0x03CCD8E0, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x4c 0x48], 0x03CCD93E, [0x48 0xb9 0x80 0x20 0x3f 0x02 0x6d 0x5a 0x4f 0x90]);
command!(
    /// `(i32 cam, Handle entity, Vec3 offset, bool relative)`: the camera keeps turning towards the entity.
    POINT_CAM_AT_ENTITY, 0xF8B2C59E03D79819, 0x03CD5560, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x4c 0x48], 0x03CD55BE, [0x48 0xb9 0x19 0x98 0xd7 0x03 0x9e 0xc5 0xb2 0xf8]);
command!(
    /// `(i32 cam)`: undoes ATTACH_CAM_TO_ENTITY.
    DETACH_CAM, 0x14AA6AA9FA4BE224, 0x03CD0130, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x27 0x48], 0x03CD0169, [0x48 0xb9 0x24 0xe2 0x4b 0xfa 0xa9 0x6a 0xaa 0x14]);
command!(
    /// `(i32 cam)`: undoes POINT_CAM_AT_ENTITY (medium confidence).
    STOP_CAM_POINTING, 0xCA838E0E35E4CF5C, 0x03CD9240, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x27 0x48], 0x03CD9279, [0x48 0xb9 0x5c 0xcf 0xe4 0x35 0x0e 0x8e 0x83 0xca]);
command!(
    /// `(i32 cam, u32 shake, f32 amplitude)`: a shake from the camera data, by name hash (e.g. `HAND_SHAKE`).
    SHAKE_CAM, 0x2FAF2B180658430A, 0x03CD8D50, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2f 0x48], 0x03CD8D91, [0x48 0xb9 0x0a 0x43 0x58 0x06 0x18 0x2b 0xaf 0x2f]);
command!(
    /// `(i32 cam, bool immediately)`.
    STOP_CAM_SHAKING, 0x8F99EB4F48733B4B, 0x03CD9290, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2e 0x48], 0x03CD92D0, [0x48 0xb9 0x4b 0x3b 0x73 0x48 0x4f 0xeb 0x99 0x8f]);
command!(
    /// `(i32 cam) -> bool`.
    IS_CAM_SHAKING, 0x28CDFEA6D114BFD4, 0x03CD3C00, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x31 0x48], 0x03CD3C43, [0x48 0xb9 0xd4 0xbf 0x14 0xd1 0xa6 0xfe 0xcd 0x28]);
command!(
    /// `(u32 shake, f32 amplitude)`: shakes every script camera.
    SHAKE_SCRIPT_GLOBAL, 0x3AE90DD31506F196, 0x03CD8E40, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2c 0x48], 0x03CD8E7E, [0x48 0xb9 0x96 0xf1 0x06 0x15 0xd3 0x0d 0xe9 0x3a]);
command!(
    /// `(f32)`: stops SHAKE_SCRIPT_GLOBAL.
    STOP_SCRIPT_GLOBAL_SHAKING, 0xCD53FC8437702511, 0x03CD8860, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x29 0x48], 0x03CD889B, [0x48 0xb9 0x11 0x25 0x70 0x37 0x84 0xfc 0x53 0xcd]);
command!(
    /// `(u32 shake, f32 amplitude)`: shakes the gameplay camera.
    SHAKE_GAMEPLAY_CAM, 0xAFADFAD6264CE4B9, 0x03CD8DF0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2c 0x48], 0x03CD8E2E, [0x48 0xb9 0xb9 0xe4 0x4c 0x26 0xd6 0xfa 0xad 0xaf]);
command!(
    /// `(f32)`: changes the running gameplay shake's amplitude.
    SET_GAMEPLAY_CAM_SHAKE_AMPLITUDE, 0x3B5BB7C7A8F1CA0A, 0x03CD74B0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x29 0x48], 0x03CD74EB, [0x48 0xb9 0x0a 0xca 0xf1 0xa8 0xc7 0xb7 0x5b 0x3b]);
command!(
    /// `(bool immediately)`: stops the gameplay camera's shake.
    STOP_GAMEPLAY_CAM_SHAKING, 0x6F049A061F21BC2D, 0x03CD9380, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2b 0x48], 0x03CD93BD, [0x48 0xb9 0x2d 0xbc 0x21 0x1f 0x06 0x9a 0x04 0x6f]);
command!(
    /// `() -> bool`.
    IS_GAMEPLAY_CAM_SHAKING, 0x5F5B241015B3A0B5, 0x03CD42B0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2c 0x48], 0x03CD42EE, [0x48 0xb9 0xb5 0xa0 0xb3 0x15 0x10 0x24 0x5b 0x5f]);
command!(
    /// `(i32 cam) -> Vec3`.
    GET_CAM_COORD, 0xD560FCBB94ED0EE3, 0x03CD0B80, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3c], 0x03CD0BCF, [0x48 0xb9 0xe3 0x0e 0xed 0x94 0xbb 0xfc 0x60 0xd5]);
command!(
    /// `(i32 cam, i32 order) -> Vec3`: radians.
    GET_CAM_ROT, 0xDAB18776640694A8, 0x03CD0CA0, [0x56 0x57 0x53 0x48 0x83 0xec 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x40], 0x03CD0CF3, [0x48 0xb9 0xa8 0x94 0x06 0x64 0x76 0x87 0xb1 0xda]);
command!(
    /// `(i32 cam) -> f32`.
    GET_CAM_FOV, 0xF594F09F7EFE2CD5, 0x03CD0C40, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3a 0x48], 0x03CD0C8C, [0x48 0xb9 0xd5 0x2c 0xfe 0x7e 0x9f 0xf0 0x94 0xf5]);
command!(
    /// `(i32 cam) -> f32`.
    GET_CAM_FAR_CLIP, 0xA26E871147659F51, 0x03CD0BE0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3a 0x48], 0x03CD0C2C, [0x48 0xb9 0x51 0x9f 0x65 0x47 0x11 0x87 0x6e 0xa2]);
command!(
    /// `(Handle entity)`: the world streams around the entity instead of the player. Takes no lock.
    SET_FOCUS_ENTITY, 0x70B42CF66AA5122A, 0x0446A1C0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x32 0x48], 0x0446A204, [0x48 0xb9 0x2a 0x12 0xa5 0x6a 0xf6 0x2c 0xb4 0x70]);
command!(
    /// `() -> bool`: whether the streaming focus is off the player. Takes no lock.
    IS_FOCUS_OVERRIDDEN, 0x81BF65AC657CD72E, 0x044698A0, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2c 0x48], 0x044698DE, [0x48 0xb9 0x2e 0xd7 0x7c 0x65 0xac 0x65 0xbf 0x81]);

site!(
    /// `RelGroup* RelationshipGroup_Find(u32 hash)`: binary search of the relationship-group table
    /// (16-byte entries {u32 hash, -, RelGroup*}, sorted by hash). The signature pins the two
    /// RIP-relative loads it starts with: the u16 count at [`relationship_groups::COUNT_DISP`] and
    /// the table pointer at [`relationship_groups::TABLE_DISP`]. No locks, no script context.
    RELATIONSHIP_GROUP_FIND, 0x0011_3960, [0x56 0x0f 0xb7 0x15 0x90 0x76 0x1c 0x09 0x48 0x85 0xd2 0x74 0x51 0x4c 0x8b 0x05 0x7c 0x76 0x1c 0x09 0x49 0x89 0xd1 0x4c]);
/// Where [`RELATIONSHIP_GROUP_FIND`]'s loads keep their displacements (from the function start).
pub mod relationship_groups {
    /// `movzx edx, word [rip + disp32]` (the group count): disp32 at +4, next instruction at +8.
    pub const COUNT_DISP: usize = 4;
    pub const COUNT_NEXT: usize = 8;
    /// `mov r8, [rip + disp32]` (the table pointer): disp32 at +16, next instruction at +20.
    pub const TABLE_DISP: usize = 16;
    pub const TABLE_NEXT: usize = 20;
    /// Table entry size; the hash is the first u32, the group pointer at +8.
    pub const ENTRY: usize = 16;
    /// Group object: its hash.
    pub const GROUP_HASH: usize = 16;
}

command!(
    /// `(Handle ped, u32 groupHash)`: puts the ped in a relationship group (only groups that exist; looked up with [`RELATIONSHIP_GROUP_FIND`]).
    SET_PED_RELATIONSHIP_GROUP, 0x7D62226D37F58B53, 0x04BDA5D0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x04BDA617, [0x48 0xb9 0x53 0x8b 0xf5 0x37 0x6d 0x22 0x62 0x7d]);
command!(
    /// `(Handle ped, u32 groupHash)`: sets the group the ped goes back to (its default group).
    SET_PED_DEFAULT_RELATIONSHIP_GROUP, 0xAE786617524C0DF9, 0x04BDA570, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x04BDA5B7, [0x48 0xb9 0xf9 0x0d 0x4c 0x52 0x17 0x66 0x78 0xae]);
command!(
    /// `(u32 relationship 0..=5, u32 groupHash, u32 otherGroupHash)`: how the first group treats the second (0 companion .. 5 hate). One direction only.
    SET_RELATIONSHIP_BETWEEN_GROUPS, 0xC8A5C85240DA1476, 0x04BDB410, [0x56 0x57 0x48 0x83 0xec 0x28 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x2e 0x48], 0x04BDB450, [0x48 0xb9 0x76 0x14 0xda 0x40 0x52 0xc8 0xa5 0xc8]);
// --- Ped tasks -----------------------------------------------------------------------------------

command!(
    /// `(Handle ped, i32 scriptTaskId) -> i32`: 0 waiting, 1 running, 2 paused by an event response, 7 done / no such task (also for no ped).
    GET_SCRIPT_TASK_STATUS, 0x79CD772A880E4147, 0x044BF470, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3e 0x48], 0x044BF4C0, [0x48 0xb9 0x47 0x41 0x0e 0x88 0x2a 0x77 0xcd 0x79]);
command!(
    /// `(Handle ped, bool, -, bool immediately, bool secondary, bool)`: clears the ped's tasks. Only `immediately` (@32) clears the primary tasks (every slot aborted at once); `secondary` (@40) clears the secondary task tree.
    CLEAR_PED_TASKS_EX, 0x73B08EDD443F0130, 0x044BD540, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x55 0x48], 0x044BD5A7, [0x48 0xb9 0x30 0x01 0x3f 0x44 0xdd 0x8e 0xb0 0x73]);
command!(
    /// `(Handle ped, i32 scriptTaskId, bool)`: removes that scripted task if the ped still has it.
    CLEAR_SCRIPT_TASK, 0xA270090D76B26A72, 0x044BD690, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x5b 0x48], 0x044BD6FD, [0x48 0xb9 0x72 0x6a 0xb2 0x76 0x0d 0x09 0x70 0xa2]);
command!(
    /// `(Handle ped, Vec3 target, f32 moveBlendRatio)`: go to a point on the navigation mesh (task type 264, script task id 172).
    TASK_NAV_TO_COORD, 0xE2890029CD45BC3A, 0x044C8290, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x4a 0x48], 0x044C82EC, [0x48 0xb9 0x3a 0xbc 0x45 0xcd 0x29 0x00 0x89 0xe2]);
command!(
    /// `(Handle ped, Handle target, f32 moveBlendRatio, i32)`: go to an entity on the navigation mesh (script task id 173).
    TASK_NAV_TO_ENTITY, 0x42DF04CF8F2D2B40, 0x044C8300, [0x56 0x48 0x83 0xec 0x50 0xc5 0xf8 0x29 0x7c 0x24 0x40 0xc5 0xf8 0x29 0x74 0x24 0x30 0x83 0x79 0x10 0x00 0x48 0x89 0xce], 0x044C8398, [0x48 0xb9 0x40 0x2b 0x2d 0x8f 0xcf 0x04 0xdf 0x42]);
command!(
    /// `(Handle ped, Handle target, Vec3 offset, f32 moveBlendRatio, i32 ms (-1 or > 0), u32 flags)`: follow an entity at an offset; flag bit 0 keeps following after arriving (script task id 79).
    TASK_FOLLOW_OFFSET, 0x1FBF2ED19E1C9F48, 0x044C5B20, [0x56 0x57 0x53 0x48 0x83 0xec 0x60 0xc5 0xf8 0x29 0x74 0x24 0x50 0x83 0x79 0x10 0x00 0x48 0x89 0xce], 0x044C5BC9, [0x48 0xb9 0x48 0x9f 0x1c 0x9e 0xd1 0x2e 0xbf 0x1f]);
command!(
    /// `(Handle ped, f32 heading (out of range: random), u32 flags)`: wander (task type 12, script task id 251).
    TASK_WANDER, 0x503859E25F493741, 0x044CA840, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3b 0x48], 0x044CA88D, [0x48 0xb9 0x41 0x37 0x49 0x5f 0xe2 0x59 0x38 0x50]);
command!(
    /// `(Handle ped, i32 ms (-1 or > 0))`: stand still (`CTaskDoNothing`, task type 33, script task id 180).
    TASK_STAND_STILL, 0x126CE6A66E641EC1, 0x044C84E0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x044C8527, [0x48 0xb9 0xc1 0x1e 0x64 0x6e 0xa6 0xe6 0x6c 0x12]);
command!(
    /// `(Handle ped, i32 ms (-1 or > 0))`: crouch (`CTaskCrouch`, task type 131, script task id 41; sets ped posture mode 1 while active and clears back to 0 when done).
    TASK_CROUCH, 0x679453DC5EB4A040, 0x044C4C30, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x044C4C77, [0x48 0xb9 0x40 0xa0 0xb4 0x5e 0xdc 0x53 0x94 0x67]);
command!(
    /// `(Handle ped, f32 heading, i32 ms)`: turn to a heading, the heading wrapped to -pi..pi (script task id 2).
    TASK_ACHIEVE_HEADING, 0x6780E0C26C46C5C8, 0x044C42E0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3b 0x48], 0x044C432D, [0x48 0xb9 0xc8 0xc5 0x46 0x6c 0xc2 0xe0 0x80 0x67]);
command!(
    /// `(Handle ped, Handle target, i32 ms (-1: no limit), i32, f32)`: turn to face and keep facing an entity (task type 216, script task id 188).
    TASK_TURN_TO_FACE_ENTITY, 0xEEACAC53A52DC2BF, 0x044C87F0, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x49 0x48], 0x044C884B, [0x48 0xb9 0xbf 0xc2 0x2d 0xa5 0x53 0xac 0xac 0xee]);
command!(
    /// `(Handle ped, Handle threat, i32, u64 flags)`: flee from an entity (CTaskFlee, type 207, script task id 55).
    TASK_FLEE_ENTITY, 0x9202831602BAE8A5, 0x044C5260, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x48 0x48], 0x044C52BA, [0x48 0xb9 0xa5 0xe8 0xba 0x02 0x16 0x83 0x02 0x92]);
command!(
    /// `(Handle ped, Vec3 point, i32, u64 flags)`: flee from a point (type 207, script task id 55).
    TASK_FLEE_COORD, 0x40B49B1BA7BD7DB7, 0x044C5010, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x48 0x48], 0x044C506A, [0x48 0xb9 0xb7 0x7d 0xbd 0xa7 0x1b 0x9b 0xb4 0x40]);
command!(
    /// `(Handle ped, Handle target, u32 flags, i32, i32 ms, i32)`: fight a ped (threat-response task type 402, script task id 21).
    TASK_COMBAT_PED, 0xF8453B7B0E991B7B, 0x044C4990, [0x56 0x57 0x48 0x83 0xec 0x58 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x5a 0x48], 0x044C49FC, [0x48 0xb9 0x7b 0x1b 0x99 0x0e 0x7b 0x3b 0x45 0xf8]);
command!(
    /// `(Handle ped, Vec3 center, f32 radius, i32 ms, u32 flags, i32, i32, i32)`: fight hostile peds in an area (task type 341, script task id 21).
    TASK_COMBAT_AREA, 0x5D642A687E7D4A9E, 0x044C4890, [0x56 0x57 0x48 0x83 0xec 0x68 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x6f 0x48], 0x044C4911, [0x48 0xb9 0x9e 0x4a 0x7d 0x7e 0x68 0x2a 0x64 0x5d]);
command!(
    /// `(Handle ped, Handle vehicle, i32 timeout ms, i32 seat (-1 driver), f32 moveBlendRatio, u32 flags)`: walk to and enter a vehicle (script task id 15).
    TASK_ENTER_VEHICLE, 0x7C8340831AC2E852, 0x04BF9CB0, [0x56 0x57 0x48 0x83 0xec 0x58 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x5c 0x48], 0x04BF9D1E, [0x48 0xb9 0x52 0xe8 0xc2 0x1a 0x83 0x40 0x83 0x7c]);
command!(
    /// `(Handle ped, Handle vehicle, u32 flags, Handle entity, f32, i32 delay ms)`: get out of a
    /// vehicle (the game's exit task, task type 2; script task id 53). `flags` are the exit flags
    /// bit for bit (`0x8`: warp out at once, no animation); `entity` none and the `f32` 0 for a
    /// plain exit. The ped's own vehicle is used when `vehicle` is none.
    TASK_LEAVE_VEHICLE, 0x5B6F41FD2C24319E, 0x044C74A0, [0x56 0x57 0x48 0x83 0xec 0x68 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x65 0x48], 0x044C7517, [0x48 0xb9 0x9e 0x31 0x24 0x2c 0xfd 0x41 0x6f 0x5b]);
command!(
    /// `(Handle ped, i32 delay ms, u32 flags)`: get out of whatever vehicle the ped is in (same
    /// exit task as [`TASK_LEAVE_VEHICLE`], script task id 53).
    TASK_LEAVE_ANY_VEHICLE, 0xC090DDB8AFB2AB20, 0x044C7440, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x39 0x48], 0x044C748B, [0x48 0xb9 0x20 0xab 0xb2 0xaf 0xb8 0xdd 0x90 0xc0]);
command!(
    /// `(Handle ped, Handle vehicle, i32 request, i32 ms (-1: no limit))`: a temporary order the
    /// ped (driver) gives its vehicle (ped task type 155, script task id 219). It posts `request`
    /// to the vehicle's own task tree (16: hold heading and brake, with no end of its own) and
    /// waits for that tree to empty. It never takes the ped out of the vehicle: use
    /// [`TASK_LEAVE_VEHICLE`] for that.
    TASK_VEHICLE_TEMP_ACTION, 0x4CC61ED63BD62311, 0x044CA420, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x48 0x48], 0x044CA47A, [0x48 0xb9 0x11 0x23 0xd6 0x3b 0xd6 0x1e 0xc6 0x4c]);
command!(
    /// `(Handle ped, Handle vehicle, Vec3 target, f32 speed, u32 drivingStyle, f32 stopRange)`: drive to a point (vehicle-control task type 153).
    TASK_DRIVE_TO_COORD, 0xC3101D11E6A5114E, 0x044C9870, [0x56 0x57 0x48 0x83 0xec 0x68 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x68 0x48], 0x044C98EA, [0x48 0xb9 0x4e 0x11 0xa5 0xe6 0x11 0x1d 0x10 0xc3]);
command!(
    /// `(Handle ped, Handle vehicle, f32 speed (<= 256), u32 drivingStyle, bool)`: drive around with no destination (type 153).
    TASK_CRUISE, 0x62CC82FFB7FEBD6A, 0x044C9430, [0x56 0x57 0x48 0x83 0xec 0x58 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x55 0x48], 0x044C9497, [0x48 0xb9 0x6a 0xbd 0xfe 0xb7 0xff 0x82 0xcc 0x62]);

// Fires (32-slot static fire pool; start commands need no script context)
site!(
    /// `void StartFire(FireDesc*)`: finds the first slot in [`FIRE_POOL`] with `(+0x9C | +0x9E) == 0`
    /// and copies the 0x60-byte descriptor into it. `lea rax, [rip+X]` at +14 pins [`FIRE_POOL`].
    START_FIRE, 0x057C_4360, [0x8a 0x05 0x28 0xae 0x1e 0x05 0x0a 0x05 0x20 0xae 0x1e 0x05 0x75 0x38 0x48 0x8d 0x05 0x7b 0xad 0x1e 0x05]);
/// Base of the 32-slot static fire pool (`[FireSlot; 32]`, stride [`fire_slot::STRIDE`]).
pub const FIRE_POOL: u32 = 0x0A9A_F0F0;
/// Offsets inside one slot of [`FIRE_POOL`].
pub mod fire_slot {
    pub const COUNT: usize = 32;
    pub const STRIDE: usize = 0xA0;
    /// `u32` entity pool handle (`idx | (flags[idx] & HANDLE_FLAGS_MASK)`), or [`WORLD_ENTITY`] for a world fire.
    pub const ENTITY_HANDLE: usize = 0x00;
    pub const WORLD_ENTITY: u32 = 0x1FFFF;
    pub const HANDLE_INDEX_MASK: u32 = 0x1FFFF;
    pub const HANDLE_FLAGS_MASK: u32 = 0xFFFE_0000;
    /// `vec4` world position (updated each frame from the entity for attached fires).
    pub const POSITION: usize = 0x20;
    /// `f32` duration in seconds.
    pub const DURATION: usize = 0x30;
    /// `u8` non-zero when attached to an entity.
    pub const ATTACHED: usize = 0x54;
    /// `f32` elapsed seconds; the frame update clears [`ACTIVE`] once `elapsed > duration`.
    pub const ELAPSED: usize = 0x98;
    /// `u8` non-zero while active.
    pub const ACTIVE: usize = 0x9C;
    /// `u8` grounded flag (set together with [`PROBE_DONE`]).
    pub const GROUNDED: usize = 0x9D;
    /// `u8` ground-probe done flag.
    pub const PROBE_DONE: usize = 0x9E;
}
command!(
    /// `(Vec3 pos)`: starts a world fire at `pos` with randomised duration and size from the game's tuning.
    START_WORLD_FIRE, 0x59FEB2B005D13387, 0x03C04360, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x32 0x48], 0x03C043A4, [0x48 0xb9 0x87 0x33 0xd1 0x05 0xb0 0xb2 0xfe 0x59]);
command!(
    /// `(Vec3 pos, f32 a, f32 b, f32 c, u64, u64, bool flag)`: starts a 20 s world fire with explicit size/intensity floats (pass 8 slots).
    START_WORLD_FIRE_EX, 0x8A54239508F7D679, 0x03C042F0, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x4b 0x48], 0x03C0434D, [0x48 0xb9 0x79 0xd6 0xf7 0x08 0x95 0x23 0x54 0x8a]);
command!(
    /// `(Handle ped)`: starts a forced fire on `ped` with randomised tuning.
    START_PED_FIRE, 0x0C1416C020317316, 0x03C04430, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x32 0x48], 0x03C04474, [0x48 0xb9 0x16 0x73 0x31 0x20 0xc0 0x16 0x14 0x0c]);
command!(
    /// `(Handle ped, f32 a, f32 b, f32 c, u32 bone_hash)`: starts a 20 s attached fire on `ped` (0 uses default bone `0x6686685C`).
    START_PED_FIRE_EX, 0x9105B6B43CB611E1, 0x03C043C0, [0x56 0x57 0x48 0x83 0xec 0x48 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x48 0x48], 0x03C0441A, [0x48 0xb9 0xe1 0x11 0xb6 0x3c 0xb4 0xb6 0x05 0x91]);
command!(
    /// `(Handle vehicle, i32 r, i32 g, i32 b)`: writes the colour (0..255 each) into the vehicle's shader parameters at [`VEHICLE_TINT`] (as `f32` 0..1). Which painted surface it colours is not confirmed yet.
    SET_VEHICLE_TINT_RGB, 0xF572D40E6E37C972, 0x04A90010, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3d 0x48], 0x04A9005F, [0x48 0xb9 0x72 0xc9 0x37 0x6e 0x0e 0xd4 0x72 0xf5]);
command!(
    /// `(Handle vehicle, u32 part) -> bool`: one of the vehicle's 64 part state flags by its hash (see [`VEHICLE_PARTS_COMPONENT`]); `false` for a part the vehicle doesn't have.
    GET_VEHICLE_PART_STATE, 0x67AB7A0838693A63, 0x04A83F70, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3f 0x48], 0x04A83FC1, [0x48 0xb9 0x63 0x3a 0x69 0x38 0x08 0x7a 0xab 0x67]);
command!(
    /// `(Handle vehicle, u32 item_hash)`: installs an allowed customisation item on the vehicle's appearance component. Caller must verify [`VEHICLE_APPEARANCE_COMPONENT`] is non-null.
    ADD_VEHICLE_CUSTOM_ITEM, 0xBAF45734DD937C4E, 0x04A8CF40, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x04A8CF87, [0x48 0xb9 0x4e 0x7c 0x93 0xdd 0x34 0x57 0xf4 0xba]);
command!(
    /// `(Handle vehicle, u32 item_hash)`: removes a customisation item from the vehicle's appearance component. Caller must verify [`VEHICLE_APPEARANCE_COMPONENT`] is non-null.
    REMOVE_VEHICLE_CUSTOM_ITEM, 0xF8D9720AB9633C40, 0x04A7E390, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x04A7E3D7, [0x48 0xb9 0x40 0x3c 0x63 0xb9 0x0a 0x72 0xd9 0xf8]);
command!(
    /// `(Handle vehicle, u32 wheel, bool on_rim) -> bool`: whether the tyre at `wheel` (0..=5) is burst (or completely on the rim when `on_rim` is true).
    IS_VEHICLE_TYRE_BURST, 0x0522993D57192214, 0x04A8AAF0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x47 0x48], 0x04A8AB49, [0x48 0xb9 0x14 0x22 0x19 0x57 0x3d 0x99 0x22 0x05]);
command!(
    /// `(Handle vehicle, u32 wheel, bool on_rim, f32 damage)`: bursts the tyre at `wheel` (0..=5).
    SET_VEHICLE_TYRE_BURST, 0x7EBEF0D1E7E88C8D, 0x04A94C70, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x42 0x48], 0x04A94CC4, [0x48 0xb9 0x8d 0x8c 0xe8 0xe7 0xd1 0xf0 0xbe 0x7e]);
command!(
    /// `(Handle vehicle, u32 wheel)`: repairs the tyre at `wheel` (0..=5).
    SET_VEHICLE_TYRE_FIXED, 0xE96DF8FD94B93678, 0x04A94CE0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x35 0x48], 0x04A94D27, [0x48 0xb9 0x78 0x36 0xb9 0x94 0xfd 0xf8 0x6d 0xe9]);
command!(
    /// `(Handle vehicle, bool can_burst)`: sets whether the vehicle's tyres can burst (`false` = bulletproof tyres).
    SET_VEHICLE_TYRES_CAN_BURST, 0xCAEF901A142F5B16, 0x04A94D40, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x39 0x48], 0x04A94D8B, [0x48 0xb9 0x16 0x5b 0x2f 0x14 0x1a 0x90 0xef 0xca]);
command!(
    /// `(Handle vehicle) -> bool`: whether the vehicle's tyres can burst (`false` = bulletproof tyres, or no wheels).
    GET_VEHICLE_TYRES_CAN_BURST, 0x04A118052839F2CC, 0x04A872B0, [0x56 0x57 0x48 0x83 0xec 0x38 0x83 0x79 0x10 0x00 0x48 0x89 0xce 0x78 0x3c 0x48], 0x04A872FE, [0x48 0xb9 0xcc 0xf2 0x39 0x28 0x05 0x18 0xa1 0x04]);

/// Every command VIper calls.
pub const COMMANDS: &[Command] = &[
    GET_GAME_TIMER,
    GET_FRAME_TIME,
    PLAYER_PED_ID,
    GET_ENTITY_COORDS,
    GET_ENTITY_HEALTH,
    GET_CLOCK_HOURS,
    GET_CLOCK_MINUTES,
    SET_CLOCK_TIME,
    IS_MODEL_A_VEHICLE,
    IS_MODEL_A_PED,
    IS_MODEL_VALID,
    VDIST,
    GET_PLAYER_VEHICLE,
    SET_ENTITY_HEALTH,
    GET_PED_MAX_HEALTH,
    SET_PED_MAX_HEALTH,
    RESURRECT_PED,
    APPLY_DAMAGE_TO_PED,
    GET_PED_DEATH_STATE,
    GET_PED_CONFIG_FLAG,
    SET_PED_CONFIG_FLAG,
    SET_PED_COMBAT_ATTRIBUTES,
    SET_PED_ACCURACY,
    SET_PED_DAMAGE_TYPE_MULTIPLIER,
    VEHICLE_SEAT_OCCUPANT,
    IS_VEHICLE_SEAT_FREE,
    GET_VEHICLE_MAX_PASSENGERS,
    SET_VEHICLE_ENGINE_ON,
    IS_VEHICLE_ENGINE_ON,
    REMOVE_WEAPON_FROM_PED,
    SET_CURRENT_PED_WEAPON,
    GET_CURRENT_PED_WEAPON,
    IS_PED_ARMED,
    GET_AMMO_IN_PED_WEAPON,
    GET_AMMO_IN_CLIP,
    SET_AMMO_IN_CLIP,
    FILL_CLIP,
    GET_PED_AMMO_TYPE_FROM_WEAPON,
    SET_PED_AMMO_BY_TYPE,
    GET_MAX_AMMO,
    DROP_PED_WEAPON,
    IS_CONTROL_PRESSED,
    IS_CONTROL_RELEASED,
    IS_CONTROL_JUST_PRESSED,
    IS_CONTROL_JUST_RELEASED,
    GET_CONTROL_NORMAL,
    GET_CONTROL_UNBOUND_NORMAL,
    GET_CONTROL_VALUE,
    DISABLE_CONTROL_ACTION,
    ENABLE_CONTROL_ACTION,
    CHANGE_PLAYER_PED,
    SET_PED_CAN_RAGDOLL,
    MODIFY_VEHICLE_TOP_SPEED,
    SET_VEHICLE_DIRT_LEVEL,
    GET_VEHICLE_DOOR_COUNT,
    GET_VEHICLE_DOOR_ANGLE_RATIO,
    GET_VEHICLE_WHEEL_COUNT,
    START_SHAPE_TEST_LOS_PROBE_SYNC,
    GET_SHAPE_TEST_RESULT,
    APPLY_FORCE_TO_ENTITY,
    ACTIVATE_PHYSICS,
    SET_ENTITY_ALPHA,
    GET_ENTITY_ALPHA,
    RESET_ENTITY_ALPHA,
    GET_CLOCK_DAY_OF_MONTH,
    GET_CLOCK_DAY_OF_WEEK,
    GET_CLOCK_MONTH,
    GET_CLOCK_YEAR,
    GET_CLOCK_SECONDS,
    SET_CLOCK_DATE,
    ADD_TO_CLOCK_TIME,
    SET_MILLISECONDS_PER_GAME_MINUTE,
    RESET_MILLISECONDS_PER_GAME_MINUTE,
    SET_WEATHER_TYPE,
    SET_WEATHER_TYPE_OVERTIME,
    SET_CURR_WEATHER_STATE,
    GET_CURR_WEATHER_STATE,
    SET_RAIN_LEVEL,
    CLEAR_RAIN_LEVEL,
    SET_SNOW_LEVEL,
    CLEAR_SNOW_LEVEL,
    SET_TIMECYCLE_MODIFIER,
    SET_TIMECYCLE_MODIFIER_STRENGTH,
    CLEAR_TIMECYCLE_MODIFIER,
    GET_TIMECYCLE_MODIFIER_INDEX,
    ADD_EXPLOSION,
    IS_EXPLOSION_IN_SPHERE,
    SET_RANDOM_VEHICLE_DENSITY,
    SET_PARKED_VEHICLE_DENSITY,
    RESET_RANDOM_VEHICLE_DENSITY,
    RESET_PARKED_VEHICLE_DENSITY,
    FORCE_LIGHTNING_FLASH,
    GET_INTERIOR_FROM_NAME,
    GET_INTERIOR_LOCATION_AND_NAME,
    IS_INTERIOR_READY,
    ACTIVATE_INTERIOR_ENTITY_SET,
    DEACTIVATE_INTERIOR_ENTITY_SET,
    IS_INTERIOR_ENTITY_SET_ACTIVE,
    GET_WATER_HEIGHT,
    PLAYER_RADIO_STATION_INDEX,
    PLAYER_RADIO_STATION_NAME,
    RADIO_STATION_NAME,
    UNLOCKED_RADIO_STATION_COUNT,
    LOCK_RADIO_STATION,
    UNLOCK_RADIO_STATION,
    STAT_IS_VALID,
    STAT_GET_INT,
    STAT_GET_FLOAT,
    STAT_GET_BOOL,
    DO_AUTOSAVE,
    IS_AUTOSAVE_IN_PROGRESS,
    OUTFIT_CREATE,
    OUTFIT_RELEASE,
    OUTFIT_CAPTURE_PED,
    OUTFIT_ADD_ITEM,
    OUTFIT_REMOVE_ITEM,
    OUTFIT_SET_ITEM_VARIANT,
    OUTFIT_REQUEST_ID,
    OUTFIT_REQUEST_IS_LOADED,
    PED_APPLY_OUTFIT_REQUEST,
    PED_STRIP_ITEM,
    PED_IS_WEARING,
    GET_GAMEPLAY_CAM_COORD,
    GET_GAMEPLAY_CAM_ROT,
    GET_GAMEPLAY_CAM_FOV,
    GET_FINAL_RENDERED_CAM_COORD,
    GET_FINAL_RENDERED_CAM_ROT,
    GET_FINAL_RENDERED_CAM_FOV,
    GET_FINAL_RENDERED_CAM_NEAR_CLIP,
    GET_FINAL_RENDERED_CAM_FAR_CLIP,
    IS_AIM_CAM_ACTIVE,
    DOES_CAM_EXIST,
    SET_CAM_ACTIVE,
    IS_CAM_ACTIVE,
    IS_CAM_RENDERING,
    IS_CAM_INTERPOLATING,
    SET_CAM_COORD,
    SET_CAM_ROT,
    SET_CAM_FOV,
    SET_CAM_NEAR_CLIP,
    SET_CAM_FAR_CLIP,
    SET_CAM_PARAMS,
    SET_CAM_ACTIVE_WITH_INTERP,
    ATTACH_CAM_TO_ENTITY,
    POINT_CAM_AT_ENTITY,
    DETACH_CAM,
    STOP_CAM_POINTING,
    SHAKE_CAM,
    STOP_CAM_SHAKING,
    IS_CAM_SHAKING,
    SHAKE_SCRIPT_GLOBAL,
    STOP_SCRIPT_GLOBAL_SHAKING,
    SHAKE_GAMEPLAY_CAM,
    SET_GAMEPLAY_CAM_SHAKE_AMPLITUDE,
    STOP_GAMEPLAY_CAM_SHAKING,
    IS_GAMEPLAY_CAM_SHAKING,
    GET_CAM_COORD,
    GET_CAM_ROT,
    GET_CAM_FOV,
    GET_CAM_FAR_CLIP,
    SET_FOCUS_ENTITY,
    IS_FOCUS_OVERRIDDEN,
    GET_SCRIPT_TASK_STATUS,
    CLEAR_PED_TASKS_EX,
    CLEAR_SCRIPT_TASK,
    TASK_NAV_TO_COORD,
    TASK_NAV_TO_ENTITY,
    TASK_FOLLOW_OFFSET,
    TASK_WANDER,
    TASK_STAND_STILL,
    TASK_CROUCH,
    TASK_ACHIEVE_HEADING,
    TASK_TURN_TO_FACE_ENTITY,
    TASK_FLEE_ENTITY,
    TASK_FLEE_COORD,
    TASK_COMBAT_PED,
    TASK_COMBAT_AREA,
    TASK_ENTER_VEHICLE,
    TASK_LEAVE_VEHICLE,
    TASK_LEAVE_ANY_VEHICLE,
    TASK_VEHICLE_TEMP_ACTION,
    TASK_DRIVE_TO_COORD,
    TASK_CRUISE,
    SET_PED_RELATIONSHIP_GROUP,
    SET_PED_DEFAULT_RELATIONSHIP_GROUP,
    SET_RELATIONSHIP_BETWEEN_GROUPS,
    GET_INTERIOR_FROM_ENTITY,
    START_WORLD_FIRE,
    START_WORLD_FIRE_EX,
    START_PED_FIRE,
    START_PED_FIRE_EX,
    SET_VEHICLE_TINT_RGB,
    GET_VEHICLE_PART_STATE,
    ADD_VEHICLE_CUSTOM_ITEM,
    REMOVE_VEHICLE_CUSTOM_ITEM,
    IS_VEHICLE_TYRE_BURST,
    SET_VEHICLE_TYRE_BURST,
    SET_VEHICLE_TYRE_FIXED,
    SET_VEHICLE_TYRES_CAN_BURST,
    GET_VEHICLE_TYRES_CAN_BURST,
];

// =================================================================================================
// Imports beyond the link block's (files, folders, memory, loading DLLs): see `ImportSlot`
// =================================================================================================

macro_rules! import_slots {
    ($($name:ident = $dll:literal, $rva:literal;)*) => {
        /// The optional imports' slots in this build.
        pub const OPTIONAL_IMPORTS: &[ImportSlot] = &[$(ImportSlot { dll: $dll, name: stringify!($name), rva: $rva }),*];
    };
}

import_slots! {
    GetFileAttributesW = "api-ms-win-core-file-l1-1-0.dll", 0x0679_3950;
    CreateDirectoryW = "api-ms-win-core-file-l1-1-0.dll", 0x0679_38F8;
    DeleteFileW = "api-ms-win-core-file-l1-1-0.dll", 0x0679_3908;
    MoveFileExW = "api-ms-win-core-file-l2-1-0.dll", 0x0679_3D88;
    FindFirstFileW = "api-ms-win-core-file-l1-1-0.dll", 0x0679_3920;
    FindNextFileW = "api-ms-win-core-file-l1-1-0.dll", 0x0679_3928;
    FindClose = "api-ms-win-core-file-l1-1-0.dll", 0x0679_3918;
    VirtualAlloc = "api-ms-win-core-memory-l1-1-0.dll", 0x0679_3A68;
    VirtualQueryEx = "api-ms-win-core-memory-l1-1-0.dll", 0x0679_3A78;
    GetCurrentProcess = "api-ms-win-core-processthreads-l1-1-0.dll", 0x0679_34A8;
    // Hot reload (`viper::hot`): loading a rebuilt mod DLL while the game runs.
    LoadLibraryExW = "api-ms-win-core-libraryloader-l1-2-0.dll", 0x0679_3540;
    LoadLibraryExA = "api-ms-win-core-libraryloader-l1-2-0.dll", 0x0679_3538;
}

/// The optional import slots of the build with this timestamp (none for an unknown build).
pub fn optional_imports(timestamp: u32) -> &'static [ImportSlot] {
    if timestamp == TIMESTAMP {
        OPTIONAL_IMPORTS
    } else {
        &[]
    }
}

// =================================================================================================

/// The supported build.
pub const SUPPORTED: Build = Build {
    name: "Xbox Series game_scarlett_master.exe 1.0.2.1",
    timestamp: TIMESTAMP,
    size_of_image: SIZE_OF_IMAGE,
    preferred_base: PREFERRED_BASE,
    input_dispatch: INPUT_DISPATCH,
    early_dispatch: EARLY_DISPATCH,
    sites: &[
        FIND_PLAYER_PED,
        PED_FROM_ID,
        VEHICLE_FROM_ID,
        OBJECT_POOL_READ,
        BUILDING_POOL_READ,
        ENTITY_TYPE_POOLS_READ,
        SCRIPT_HANDLE_TO_ENTITY,
        ENTITY_HEALTH_AND_MAX,
        PHYSICS_GET_VELOCITY,
        PICKUP_COMPONENT,
        GET_ARCHETYPE_FROM_HASH,
        HAS_MODEL_LOADED,
        MODEL_REQUEST,
        MODEL_REQUEST_DEFAULTS_READ,
        MODEL_REQUEST_LOADED,
        MODEL_REQUEST_RELEASE,
        PED_PARAMS_INIT,
        CREATE_PED_FROM_PARAMS,
        PED_POST_CREATE,
        STREAMING_REF_RELEASE,
        FOCUS_SET_POS,
        FOCUS_CLEAR,
        COLLISION_REQUEST_AT,
        CLIP_STORE_READ,
        PTFX_ASSET_STORE_READ,
        TXD_STORE_READ,
        CLIP_DICT_ALIAS,
        STREAMING_REQUEST,
        STREAMING_SET_FLAGS,
        STREAMING_CLEAR_FLAGS,
        STREAMING_HAS_LOADED,
        OBJECT_CREATE_AT,
        OBJECT_DESTROY,
        VEH_PARAMS_CTOR,
        CREATE_VEHICLE_FROM_PARAMS,
        WORLD_REGISTER_NEW_ENTITY,
        VEHICLE_POST_CREATE,
        WORLD_MANAGER_READ,
        WORLD_ADD,
        WORLD_DEFAULT_LOCATION_READ,
        PHYS_WAKE,
        PHYSICS_WORLD_READ,
        VEHICLE_COUNTER_READ,
        VEH_PARAMS_SUB_DTOR,
        VEH_PARAMS_RELEASE,
        GAME_FREE,
        PED_VEHICLE_COMPONENT,
        SET_PED_IN_VEHICLE,
        VEHICLE_SEAT_COMPONENT,
        PED_CAN_SEAT_IN_VEHICLE,
        VEHICLE_COMP_0D,
        PED_MOUNT_COMPONENT,
        VEHICLE_MOUNT_HAS_SEAT,
        PED_COMPONENT_51,
        PED_COMPONENT_71,
        PED_SET_DAMAGE_MULTIPLIER,
        PED_COMPONENT_32,
        PED_DEATH_STATE,
        PED_REVIVE_DOWNED,
        PED_SET_DOWNED,
        PED_SET_HEALTH,
        PED_GET_MAX_HEALTH,
        INV_SET_INFINITE_CLIP,
        INV_SET_INFINITE_AMMO,
        PED_COMPONENT_15,
        PED_SET_CONFIG_FLAG,
        PED_INFINITE_STAMINA,
        PED_INTO_VEHICLE,
        VEHICLE_REQUEST_FIX,
        VEHICLE_PART_HEALTH,
        VEHICLE_PART_RESTORE,
        ENTITY_SHADER_PARAMS,
        CPED_GET_SKELETON,
        SKEL_CONVERT_BONE_ID_TO_IDX,
        GRC_EFFECT_LOOKUP_VAR,
        GRC_INSTANCE_GET_TEXTURE_VIEW,
        GRM_SHADER_SET_TEXTURE_BY_SLOT,
        GRM_SHADER_GROUP_SET_TEXTURE_BY_HASH,
        STREAMING_TEX_REF_ADDREF,
        STREAMING_TEX_REF_RELEASE,
        SHADER_SET_DIRT,
        CVEHICLE_SET_HEADING,
        ENTITY_SET_POSITION,
        VEHICLE_SET_POSITION,
        ENTITY_SET_HEADING,
        VEHICLE_PLACE_ON_GROUND,
        PHYSICS_COMPONENT,
        PHYSICS_SET_VELOCITY,
        HEALTH_COMPONENT,
        HEALTH_COMPONENT_CREATE,
        PED_SET_BASE_MAX_HEALTH,
        RAGDOLL_COMPONENT,
        ITEMDEF_NAME_LABEL,
        INV_CAN_ADD_WEAPON,
        INV_CARRY_ROOM,
        INV_CARRY_WEAPON_READ,
        INV_CARRY_KIND_READ,
        INV_CARRY_LIMIT1_READ,
        INV_CARRY_LIMIT2_READ,
        INV_CARRY_LIMIT3_READ,
        INV_CARRY_DEFAULTS_READ,
        INV_CARRY_MAX3_READ,
        INV_CARRY_MAX2_READ,
        UI_MSG_QUEUE_READ,
        UI_SHOW_TEXT,
        UI_SHOW_TEXT_TIMED,
        UI_CLEAR_KIND,
        UI_MSG_TITLED_CTOR,
        UI_MSG_TITLED_PUSH,
        UI_MSG_REQ_TEARDOWN,
        UI_MSG_REQ_TEARDOWN_END,
        UI_MSG_REQ_DTOR,
        SUBTITLE_MGR_READ,
        SUBTITLE_REC_INIT,
        SUBTITLE_ADD,
        SUBTITLE_REMOVE,
        BLIP_MGR_READ,
        BLIP_CREATE,
        BLIP_POOL_READ,
        BLIP_FROM_ID,
        BLIP_REMOVE,
        BLIP_POINT_PROVIDER,
        MAP_WAYPOINT_TYPE_READ,
        BLIP_TYPES_READ,
        BLIP_SET_NAME,
        BLIP_NAME_FROM_TEXT,
        BLIP_NAME_FREE,
        BLIP_ADD_STYLE,
        BLIP_REMOVE_STYLE,
        BLIP_SET_TYPE,
        BLIP_RADIUS_PROVIDER,
        WAYPOINT_SET,
        WAYPOINT_CLEAR,
        CLOCK_SET_TIME,
        CLOCK_IS_PAUSED,
        WEATHER_INDEX,
        WEATHER_TYPES_READ,
        WEATHER_RESET_FORCED,
        WEATHER_SET_NOW_PERSIST,
        WEATHER_CLEAR_PERSIST,
        TIME_SCALE_SET,
        WAYPOINT_MGR_READ,
        GROUND_Z,
        HEIGHTMAP_HEIGHT,
        VEHICLE_DELETE,
        PED_DELETE,
        PED_CAN_BE_DELETED,
        ENTITY_SCRIPT_OWNER,
        VEHICLE_NONRANDOM_OCCUPANT,
        ENTITY_TO_SCRIPT_HANDLE,
        WEAPON_INFO_FIND,
        ITEMDEF_FIND,
        ITEMDEF_REGISTRY_READ,
        INVENTORY_GET,
        INV_ADD_WEAPON,
        INV_ADD_ITEMS,
        SCRIPT_LOCK_READ,
        CAM_SCRIPT_DIRECTOR,
        CAM_SCRIPT_CREATE,
        CAM_SCRIPT_DESTROY,
        CAM_DIRECTOR_START_RENDERING,
        CAM_DIRECTOR_STOP_RENDERING,
        INV_BEGIN_TXN,
        INV_TXN_REMOVE,
        INV_SUBMIT_TXN,
        INV_REMOVE_ITEMS,
        INV_ADD_ITEMS_CHECKED,
        INV_ITEM_COUNT,
        WALLET_LOCAL_BANK,
        WALLET_LOCAL_STASH,
        WALLET_LOCAL_CASH,
        WALLET_LOCAL_TOTAL,
        INV_FIND_ITEM_BY_DEF,
        EQUIP_INVENTORY_WEAPON,
        EQUIP_COMPONENT,
        EQUIP_REQUEST,
        PED_WEAPON_MGR_COMPONENT,
        PED_INTELLIGENCE,
        TASK_FIND_ACTIVE_OF_TYPE,
        PLAYER_CONTROLS,
        CONTROLS_DISABLE_ALL_FOR,
        TASK18_PARAMS_DEFAULTS,
        TASK18_CTOR,
        TASK_POOL_READ,
        TASK_POOL_HOOK,
        TASK_TREE_SET_TASK,
        PED_TASK_TREE_SET_TASK,
        TASK_TREE_CLEAR_SLOT,
        GUN_SET_CONTROLLER_TYPE,
        CWEAPON_FIRE_FROM_ARGS,
        EQUIP_SLOTS_GET_CWEAPON,
        WORLD_UPDATE_GRAPH_READ,
        EQUIP_SLOTS_GET_WEAPON_HASH,
        PED_SET_WEAPONS_ENABLED,
        KEYBOARD_STATE_READ,
        WANTED_COMPONENT,
        WANTED_CLEAR_FOR_PLAYER,
        WANTED_SET_LEVEL,
        WANTED_SET_MAX_LEVEL,
        WANTED_GET_MAX_POINTS,
        WANTED_GET_MAX_LEVEL,
        WANTED_LEVEL_READ,
        WANTED_IGNORE_READ,
        SET_EVERYONE_IGNORE_GLOBAL,
        CHEAT_SPAWN_VEHICLE,
        ANIM_SCENE_MANAGER_READ,
        ANIM_SCENE_MANAGER_LOCK_READ,
        READ_LOCK_ENTER,
        READ_LOCK_LEAVE,
        ANIM_SCENE_CAN_SKIP,
        ANIM_SCENE_SKIP,
        ANIM_SCENE_DIRECTOR_1_READ,
        ANIM_SCENE_DIRECTOR_2_READ,
        ANIM_SCENE_DIRECTOR_3_READ,
        VEHICLE_MODEL_HASH_AT,
        TEXT_GET_STRING,
        GFX_CREATE_MOVIE,
        MEMORY_URL,
        SCALEFORM_STORE_ADD_SLOT,
        SCALEFORM_STORE_ENTRY,
        HASH32_NS,
        GAME_ALLOC,
        SF_MOVIE_VIEW_CTOR,
        UI_SCENE_CTOR,
        UI_SCENE_ADD,
        UI_SCENE_FIND,
        UI_SCENE_SET_VIEW,
        UI_SCENE_DESTROY,
        MOVIE_COMPONENT_CTOR,
        MOVIE_DRAW_REGISTER,
        MOVIE_DRAW_UNREGISTER,
        MOVIE_MGR_READ,
        MOVIE_VIEW_REQUEST,
        GFX_VALUE_RELEASE,
        LOCK_ENTER,
        HASH64_NS,
        STORE_ADD_REF,
        STORE_REMOVE_REF,
        TEXTURE_MANAGER_READ,
        TEXTURE_REQUEST,
        TEXTURE_RELEASE,
        STRING_ASSIGN,
        STRING_FREE,
        LOCK_LEAVE,
        SCRIPT_THREADS_READ,
        EXCEPTION_TABLE,
        RAGDOLL_DEFAULT_MODE,
        GET_GAME_TIMER.handler,
        GET_GAME_TIMER.id,
        GET_FRAME_TIME.handler,
        GET_FRAME_TIME.id,
        PLAYER_PED_ID.handler,
        PLAYER_PED_ID.id,
        GET_ENTITY_COORDS.handler,
        GET_ENTITY_COORDS.id,
        GET_ENTITY_HEALTH.handler,
        GET_ENTITY_HEALTH.id,
        GET_CLOCK_HOURS.handler,
        GET_CLOCK_HOURS.id,
        GET_CLOCK_MINUTES.handler,
        GET_CLOCK_MINUTES.id,
        SET_CLOCK_TIME.handler,
        SET_CLOCK_TIME.id,
        IS_MODEL_A_VEHICLE.handler,
        IS_MODEL_A_VEHICLE.id,
        IS_MODEL_A_PED.handler,
        IS_MODEL_A_PED.id,
        IS_MODEL_VALID.handler,
        IS_MODEL_VALID.id,
        VDIST.handler,
        VDIST.id,
        GET_PLAYER_VEHICLE.handler,
        GET_PLAYER_VEHICLE.id,
        SET_ENTITY_HEALTH.handler,
        SET_ENTITY_HEALTH.id,
        GET_PED_MAX_HEALTH.handler,
        GET_PED_MAX_HEALTH.id,
        SET_PED_MAX_HEALTH.handler,
        SET_PED_MAX_HEALTH.id,
        RESURRECT_PED.handler,
        RESURRECT_PED.id,
        APPLY_DAMAGE_TO_PED.handler,
        APPLY_DAMAGE_TO_PED.id,
        GET_PED_DEATH_STATE.handler,
        GET_PED_DEATH_STATE.id,
        PLAYER_RADIO_STATION_INDEX.handler,
        PLAYER_RADIO_STATION_INDEX.id,
        PLAYER_RADIO_STATION_NAME.handler,
        PLAYER_RADIO_STATION_NAME.id,
        RADIO_STATION_NAME.handler,
        RADIO_STATION_NAME.id,
        UNLOCKED_RADIO_STATION_COUNT.handler,
        UNLOCKED_RADIO_STATION_COUNT.id,
        LOCK_RADIO_STATION.handler,
        LOCK_RADIO_STATION.id,
        UNLOCK_RADIO_STATION.handler,
        UNLOCK_RADIO_STATION.id,
        STAT_IS_VALID.handler,
        STAT_IS_VALID.id,
        STAT_GET_INT.handler,
        STAT_GET_INT.id,
        STAT_GET_FLOAT.handler,
        STAT_GET_FLOAT.id,
        STAT_GET_BOOL.handler,
        STAT_GET_BOOL.id,
        DO_AUTOSAVE.handler,
        DO_AUTOSAVE.id,
        IS_AUTOSAVE_IN_PROGRESS.handler,
        IS_AUTOSAVE_IN_PROGRESS.id,
        GET_PED_CONFIG_FLAG.handler,
        GET_PED_CONFIG_FLAG.id,
        SET_PED_CONFIG_FLAG.handler,
        SET_PED_CONFIG_FLAG.id,
        SET_PED_COMBAT_ATTRIBUTES.handler,
        SET_PED_COMBAT_ATTRIBUTES.id,
        SET_PED_ACCURACY.handler,
        SET_PED_ACCURACY.id,
        SET_PED_DAMAGE_TYPE_MULTIPLIER.handler,
        SET_PED_DAMAGE_TYPE_MULTIPLIER.id,
        VEHICLE_SEAT_OCCUPANT.handler,
        VEHICLE_SEAT_OCCUPANT.id,
        IS_VEHICLE_SEAT_FREE.handler,
        IS_VEHICLE_SEAT_FREE.id,
        GET_VEHICLE_MAX_PASSENGERS.handler,
        GET_VEHICLE_MAX_PASSENGERS.id,
        SET_VEHICLE_ENGINE_ON.handler,
        SET_VEHICLE_ENGINE_ON.id,
        IS_VEHICLE_ENGINE_ON.handler,
        IS_VEHICLE_ENGINE_ON.id,
        REMOVE_WEAPON_FROM_PED.handler,
        REMOVE_WEAPON_FROM_PED.id,
        SET_CURRENT_PED_WEAPON.handler,
        SET_CURRENT_PED_WEAPON.id,
        GET_CURRENT_PED_WEAPON.handler,
        GET_CURRENT_PED_WEAPON.id,
        IS_PED_ARMED.handler,
        IS_PED_ARMED.id,
        GET_AMMO_IN_PED_WEAPON.handler,
        GET_AMMO_IN_PED_WEAPON.id,
        GET_AMMO_IN_CLIP.handler,
        GET_AMMO_IN_CLIP.id,
        SET_AMMO_IN_CLIP.handler,
        SET_AMMO_IN_CLIP.id,
        FILL_CLIP.handler,
        FILL_CLIP.id,
        GET_PED_AMMO_TYPE_FROM_WEAPON.handler,
        GET_PED_AMMO_TYPE_FROM_WEAPON.id,
        SET_PED_AMMO_BY_TYPE.handler,
        SET_PED_AMMO_BY_TYPE.id,
        GET_MAX_AMMO.handler,
        GET_MAX_AMMO.id,
        DROP_PED_WEAPON.handler,
        DROP_PED_WEAPON.id,
        IS_CONTROL_PRESSED.handler,
        IS_CONTROL_PRESSED.id,
        IS_CONTROL_RELEASED.handler,
        IS_CONTROL_RELEASED.id,
        IS_CONTROL_JUST_PRESSED.handler,
        IS_CONTROL_JUST_PRESSED.id,
        IS_CONTROL_JUST_RELEASED.handler,
        IS_CONTROL_JUST_RELEASED.id,
        GET_CONTROL_NORMAL.handler,
        GET_CONTROL_NORMAL.id,
        GET_CONTROL_UNBOUND_NORMAL.handler,
        GET_CONTROL_UNBOUND_NORMAL.id,
        GET_CONTROL_VALUE.handler,
        GET_CONTROL_VALUE.id,
        DISABLE_CONTROL_ACTION.handler,
        DISABLE_CONTROL_ACTION.id,
        ENABLE_CONTROL_ACTION.handler,
        ENABLE_CONTROL_ACTION.id,
        CHANGE_PLAYER_PED.handler,
        CHANGE_PLAYER_PED.id,
        SET_PED_CAN_RAGDOLL.handler,
        SET_PED_CAN_RAGDOLL.id,
        MODIFY_VEHICLE_TOP_SPEED.handler,
        MODIFY_VEHICLE_TOP_SPEED.id,
        SET_VEHICLE_DIRT_LEVEL.handler,
        SET_VEHICLE_DIRT_LEVEL.id,
        VEHICLE_DAMAGE_COMPONENT,
        GET_VEHICLE_DOOR_COUNT.handler,
        GET_VEHICLE_DOOR_COUNT.id,
        GET_VEHICLE_DOOR_ANGLE_RATIO.handler,
        GET_VEHICLE_DOOR_ANGLE_RATIO.id,
        GET_VEHICLE_WHEEL_COUNT.handler,
        GET_VEHICLE_WHEEL_COUNT.id,
        START_SHAPE_TEST_LOS_PROBE_SYNC.handler,
        START_SHAPE_TEST_LOS_PROBE_SYNC.id,
        GET_SHAPE_TEST_RESULT.handler,
        GET_SHAPE_TEST_RESULT.id,
        APPLY_FORCE_TO_ENTITY.handler,
        APPLY_FORCE_TO_ENTITY.id,
        ACTIVATE_PHYSICS.handler,
        ACTIVATE_PHYSICS.id,
        SET_ENTITY_ALPHA.handler,
        SET_ENTITY_ALPHA.id,
        GET_ENTITY_ALPHA.handler,
        GET_ENTITY_ALPHA.id,
        RESET_ENTITY_ALPHA.handler,
        RESET_ENTITY_ALPHA.id,
        ASSET_MANAGER,
        ASSET_EXISTS,
        DEVICE_FOR_PATH,
        DEVICE_RELATIVE_CTOR,
        DEVICE_RELATIVE_INIT,
        DEVICE_MOUNT_AS,
        DEVICE_UNMOUNT,
        MOUNT_TABLE_READ,
        DATA_FILE_LOAD,
        DATA_FILE_UNLOAD,
        TEXTURE_INDEX_REBUILD,
        TIMECYCLE_MODIFIERS_READ,
        TIMECYCLE_MODIFIER_INDEX,
        GET_CLOCK_DAY_OF_MONTH.handler,
        GET_CLOCK_DAY_OF_MONTH.id,
        GET_CLOCK_DAY_OF_WEEK.handler,
        GET_CLOCK_DAY_OF_WEEK.id,
        GET_CLOCK_MONTH.handler,
        GET_CLOCK_MONTH.id,
        GET_CLOCK_YEAR.handler,
        GET_CLOCK_YEAR.id,
        GET_CLOCK_SECONDS.handler,
        GET_CLOCK_SECONDS.id,
        SET_CLOCK_DATE.handler,
        SET_CLOCK_DATE.id,
        ADD_TO_CLOCK_TIME.handler,
        ADD_TO_CLOCK_TIME.id,
        SET_MILLISECONDS_PER_GAME_MINUTE.handler,
        SET_MILLISECONDS_PER_GAME_MINUTE.id,
        RESET_MILLISECONDS_PER_GAME_MINUTE.handler,
        RESET_MILLISECONDS_PER_GAME_MINUTE.id,
        SET_WEATHER_TYPE.handler,
        SET_WEATHER_TYPE.id,
        SET_WEATHER_TYPE_OVERTIME.handler,
        SET_WEATHER_TYPE_OVERTIME.id,
        SET_CURR_WEATHER_STATE.handler,
        SET_CURR_WEATHER_STATE.id,
        GET_CURR_WEATHER_STATE.handler,
        GET_CURR_WEATHER_STATE.id,
        SET_RAIN_LEVEL.handler,
        SET_RAIN_LEVEL.id,
        CLEAR_RAIN_LEVEL.handler,
        CLEAR_RAIN_LEVEL.id,
        SET_SNOW_LEVEL.handler,
        SET_SNOW_LEVEL.id,
        CLEAR_SNOW_LEVEL.handler,
        CLEAR_SNOW_LEVEL.id,
        SET_TIMECYCLE_MODIFIER.handler,
        SET_TIMECYCLE_MODIFIER.id,
        SET_TIMECYCLE_MODIFIER_STRENGTH.handler,
        SET_TIMECYCLE_MODIFIER_STRENGTH.id,
        CLEAR_TIMECYCLE_MODIFIER.handler,
        CLEAR_TIMECYCLE_MODIFIER.id,
        GET_TIMECYCLE_MODIFIER_INDEX.handler,
        GET_TIMECYCLE_MODIFIER_INDEX.id,
        ADD_EXPLOSION.handler,
        ADD_EXPLOSION.id,
        IS_EXPLOSION_IN_SPHERE.handler,
        IS_EXPLOSION_IN_SPHERE.id,
        SET_RANDOM_VEHICLE_DENSITY.handler,
        SET_RANDOM_VEHICLE_DENSITY.id,
        SET_PARKED_VEHICLE_DENSITY.handler,
        SET_PARKED_VEHICLE_DENSITY.id,
        RESET_RANDOM_VEHICLE_DENSITY.handler,
        RESET_RANDOM_VEHICLE_DENSITY.id,
        RESET_PARKED_VEHICLE_DENSITY.handler,
        RESET_PARKED_VEHICLE_DENSITY.id,
        FORCE_LIGHTNING_FLASH.handler,
        FORCE_LIGHTNING_FLASH.id,
        GET_INTERIOR_FROM_NAME.handler,
        GET_INTERIOR_FROM_NAME.id,
        GET_INTERIOR_LOCATION_AND_NAME.handler,
        GET_INTERIOR_LOCATION_AND_NAME.id,
        IS_INTERIOR_READY.handler,
        IS_INTERIOR_READY.id,
        ACTIVATE_INTERIOR_ENTITY_SET.handler,
        ACTIVATE_INTERIOR_ENTITY_SET.id,
        DEACTIVATE_INTERIOR_ENTITY_SET.handler,
        DEACTIVATE_INTERIOR_ENTITY_SET.id,
        IS_INTERIOR_ENTITY_SET_ACTIVE.handler,
        IS_INTERIOR_ENTITY_SET_ACTIVE.id,
        GET_WATER_HEIGHT.handler,
        GET_WATER_HEIGHT.id,
        OUTFIT_CREATE.handler,
        OUTFIT_CREATE.id,
        OUTFIT_RELEASE.handler,
        OUTFIT_RELEASE.id,
        OUTFIT_CAPTURE_PED.handler,
        OUTFIT_CAPTURE_PED.id,
        OUTFIT_ADD_ITEM.handler,
        OUTFIT_ADD_ITEM.id,
        OUTFIT_REMOVE_ITEM.handler,
        OUTFIT_REMOVE_ITEM.id,
        OUTFIT_SET_ITEM_VARIANT.handler,
        OUTFIT_SET_ITEM_VARIANT.id,
        OUTFIT_REQUEST_ID.handler,
        OUTFIT_REQUEST_ID.id,
        OUTFIT_REQUEST_IS_LOADED.handler,
        OUTFIT_REQUEST_IS_LOADED.id,
        PED_APPLY_OUTFIT_REQUEST.handler,
        PED_APPLY_OUTFIT_REQUEST.id,
        PED_STRIP_ITEM.handler,
        PED_STRIP_ITEM.id,
        PED_IS_WEARING.handler,
        PED_IS_WEARING.id,
        OUTFIT_LOOKUP,
        OUTFIT_LOCK_READ,
        OUTFIT_REQUEST,
        PED_DEFAULT_OUTFIT_REF,
        PED_ASSET_OUTFIT_REF,
        OUTFIT_REF_STREAM,
        OUTFIT_PRESET_MAP_READ,
        OUTFIT_CONTAINER_FIND,
        OUTFIT_CONTAINER_LOCK_READ,
        OUTFIT_CONTAINER_MAP_READ,
        DWD_STORE_READ,
        SOUNDSET_INIT,
        SOUNDSET_FIND,
        FRONTEND_SOUND_PLAY,
        FRONTEND_AUDIO_READ,
        GET_GAMEPLAY_CAM_COORD.handler,
        GET_GAMEPLAY_CAM_COORD.id,
        GET_GAMEPLAY_CAM_ROT.handler,
        GET_GAMEPLAY_CAM_ROT.id,
        GET_GAMEPLAY_CAM_FOV.handler,
        GET_GAMEPLAY_CAM_FOV.id,
        GET_FINAL_RENDERED_CAM_COORD.handler,
        GET_FINAL_RENDERED_CAM_COORD.id,
        GET_FINAL_RENDERED_CAM_ROT.handler,
        GET_FINAL_RENDERED_CAM_ROT.id,
        GET_FINAL_RENDERED_CAM_FOV.handler,
        GET_FINAL_RENDERED_CAM_FOV.id,
        GET_FINAL_RENDERED_CAM_NEAR_CLIP.handler,
        GET_FINAL_RENDERED_CAM_NEAR_CLIP.id,
        GET_FINAL_RENDERED_CAM_FAR_CLIP.handler,
        GET_FINAL_RENDERED_CAM_FAR_CLIP.id,
        IS_AIM_CAM_ACTIVE.handler,
        IS_AIM_CAM_ACTIVE.id,
        DOES_CAM_EXIST.handler,
        DOES_CAM_EXIST.id,
        SET_CAM_ACTIVE.handler,
        SET_CAM_ACTIVE.id,
        IS_CAM_ACTIVE.handler,
        IS_CAM_ACTIVE.id,
        IS_CAM_RENDERING.handler,
        IS_CAM_RENDERING.id,
        IS_CAM_INTERPOLATING.handler,
        IS_CAM_INTERPOLATING.id,
        SET_CAM_COORD.handler,
        SET_CAM_COORD.id,
        SET_CAM_ROT.handler,
        SET_CAM_ROT.id,
        SET_CAM_FOV.handler,
        SET_CAM_FOV.id,
        SET_CAM_NEAR_CLIP.handler,
        SET_CAM_NEAR_CLIP.id,
        SET_CAM_FAR_CLIP.handler,
        SET_CAM_FAR_CLIP.id,
        SET_CAM_PARAMS.handler,
        SET_CAM_PARAMS.id,
        SET_CAM_ACTIVE_WITH_INTERP.handler,
        SET_CAM_ACTIVE_WITH_INTERP.id,
        ATTACH_CAM_TO_ENTITY.handler,
        ATTACH_CAM_TO_ENTITY.id,
        POINT_CAM_AT_ENTITY.handler,
        POINT_CAM_AT_ENTITY.id,
        DETACH_CAM.handler,
        DETACH_CAM.id,
        STOP_CAM_POINTING.handler,
        STOP_CAM_POINTING.id,
        SHAKE_CAM.handler,
        SHAKE_CAM.id,
        STOP_CAM_SHAKING.handler,
        STOP_CAM_SHAKING.id,
        IS_CAM_SHAKING.handler,
        IS_CAM_SHAKING.id,
        SHAKE_SCRIPT_GLOBAL.handler,
        SHAKE_SCRIPT_GLOBAL.id,
        STOP_SCRIPT_GLOBAL_SHAKING.handler,
        STOP_SCRIPT_GLOBAL_SHAKING.id,
        SHAKE_GAMEPLAY_CAM.handler,
        SHAKE_GAMEPLAY_CAM.id,
        SET_GAMEPLAY_CAM_SHAKE_AMPLITUDE.handler,
        SET_GAMEPLAY_CAM_SHAKE_AMPLITUDE.id,
        STOP_GAMEPLAY_CAM_SHAKING.handler,
        STOP_GAMEPLAY_CAM_SHAKING.id,
        IS_GAMEPLAY_CAM_SHAKING.handler,
        IS_GAMEPLAY_CAM_SHAKING.id,
        GET_CAM_COORD.handler,
        GET_CAM_COORD.id,
        GET_CAM_ROT.handler,
        GET_CAM_ROT.id,
        GET_CAM_FOV.handler,
        GET_CAM_FOV.id,
        GET_CAM_FAR_CLIP.handler,
        GET_CAM_FAR_CLIP.id,
        SET_FOCUS_ENTITY.handler,
        SET_FOCUS_ENTITY.id,
        IS_FOCUS_OVERRIDDEN.handler,
        IS_FOCUS_OVERRIDDEN.id,
        RELATIONSHIP_GROUP_FIND,
        SET_PED_RELATIONSHIP_GROUP.handler,
        SET_PED_RELATIONSHIP_GROUP.id,
        SET_PED_DEFAULT_RELATIONSHIP_GROUP.handler,
        SET_PED_DEFAULT_RELATIONSHIP_GROUP.id,
        SET_RELATIONSHIP_BETWEEN_GROUPS.handler,
        SET_RELATIONSHIP_BETWEEN_GROUPS.id,
        GET_SCRIPT_TASK_STATUS.handler,
        GET_SCRIPT_TASK_STATUS.id,
        CLEAR_PED_TASKS_EX.handler,
        CLEAR_PED_TASKS_EX.id,
        CLEAR_SCRIPT_TASK.handler,
        CLEAR_SCRIPT_TASK.id,
        TASK_NAV_TO_COORD.handler,
        TASK_NAV_TO_COORD.id,
        TASK_NAV_TO_ENTITY.handler,
        TASK_NAV_TO_ENTITY.id,
        TASK_FOLLOW_OFFSET.handler,
        TASK_FOLLOW_OFFSET.id,
        TASK_WANDER.handler,
        TASK_WANDER.id,
        TASK_STAND_STILL.handler,
        TASK_STAND_STILL.id,
        TASK_CROUCH.handler,
        TASK_CROUCH.id,
        TASK_ACHIEVE_HEADING.handler,
        TASK_ACHIEVE_HEADING.id,
        TASK_TURN_TO_FACE_ENTITY.handler,
        TASK_TURN_TO_FACE_ENTITY.id,
        TASK_FLEE_ENTITY.handler,
        TASK_FLEE_ENTITY.id,
        TASK_FLEE_COORD.handler,
        TASK_FLEE_COORD.id,
        TASK_COMBAT_PED.handler,
        TASK_COMBAT_PED.id,
        TASK_COMBAT_AREA.handler,
        TASK_COMBAT_AREA.id,
        TASK_ENTER_VEHICLE.handler,
        TASK_ENTER_VEHICLE.id,
        TASK_LEAVE_VEHICLE.handler,
        TASK_LEAVE_VEHICLE.id,
        TASK_LEAVE_ANY_VEHICLE.handler,
        TASK_LEAVE_ANY_VEHICLE.id,
        TASK_VEHICLE_TEMP_ACTION.handler,
        TASK_VEHICLE_TEMP_ACTION.id,
        TASK_DRIVE_TO_COORD.handler,
        TASK_DRIVE_TO_COORD.id,
        TASK_CRUISE.handler,
        TASK_CRUISE.id,
        GET_INTERIOR_FROM_ENTITY.handler,
        GET_INTERIOR_FROM_ENTITY.id,
        CURRENT_SCRIPT_READ,
        PUSH_SCRIPT_CONTEXT,
        POP_SCRIPT_CONTEXT,
        JOB_CHANNEL_ENTER,
        JOB_CHANNEL_LEAVE,
        START_FIRE,
        START_WORLD_FIRE.handler,
        START_WORLD_FIRE.id,
        START_WORLD_FIRE_EX.handler,
        START_WORLD_FIRE_EX.id,
        START_PED_FIRE.handler,
        START_PED_FIRE.id,
        START_PED_FIRE_EX.handler,
        START_PED_FIRE_EX.id,
        SET_VEHICLE_TINT_RGB.handler,
        SET_VEHICLE_TINT_RGB.id,
        GET_VEHICLE_PART_STATE.handler,
        GET_VEHICLE_PART_STATE.id,
        VEHICLE_PARTS_COMPONENT,
        VEHICLE_APPEARANCE_COMPONENT,
        ADD_VEHICLE_CUSTOM_ITEM.handler,
        ADD_VEHICLE_CUSTOM_ITEM.id,
        REMOVE_VEHICLE_CUSTOM_ITEM.handler,
        REMOVE_VEHICLE_CUSTOM_ITEM.id,
        IS_VEHICLE_TYRE_BURST.handler,
        IS_VEHICLE_TYRE_BURST.id,
        SET_VEHICLE_TYRE_BURST.handler,
        SET_VEHICLE_TYRE_BURST.id,
        SET_VEHICLE_TYRE_FIXED.handler,
        SET_VEHICLE_TYRE_FIXED.id,
        SET_VEHICLE_TYRES_CAN_BURST.handler,
        SET_VEHICLE_TYRES_CAN_BURST.id,
        GET_VEHICLE_TYRES_CAN_BURST.handler,
        GET_VEHICLE_TYRES_CAN_BURST.id,
        PTFX_TRIGGER,
        PTFX_OVERRIDES_RESET,
        PTFX_LISTS_READ,
        PTFX_LISTS_MASK_READ,
        PTFX_LIST_SLOTS_READ,
        PTFX_LOOPED_START,
        PTFX_LOOPED_STOP,
        PTFX_LOOPED_REMOVE,
        PTFX_LOOPED_FIND,
        PTFX_LOOPED_SET_OFFSETS,
        PTFX_LOOPED_SET_EVOLUTION,
        PTFX_LOOPED_SET_COLOUR,
        PTFX_LOOPED_SET_ALPHA,
        PTFX_LOOPED_SET_SCALE,
    ],
    vtable_slots: &[
        VtableSlot {
            name: "AS3MovieRoot::SetVariable",
            vtable: AS3_ROOT_VTABLE,
            slot: movie_view::VT_SET_VARIABLE as u32,
            target: AS3_ROOT_SET_VARIABLE,
        },
        VtableSlot {
            name: "AS3MovieRoot::GetVariable",
            vtable: AS3_ROOT_VTABLE,
            slot: movie_view::VT_GET_VARIABLE as u32,
            target: AS3_ROOT_GET_VARIABLE,
        },
        VtableSlot {
            name: "AS3MovieRoot::Invoke",
            vtable: AS3_ROOT_VTABLE,
            slot: movie_view::VT_INVOKE as u32,
            target: AS3_ROOT_INVOKE,
        },
        VtableSlot {
            name: "SfMovieView::Delete",
            vtable: MOVIE_VIEW_VTABLE,
            slot: 0,
            target: MOVIE_VIEW_DELETE,
        },
        VtableSlot {
            name: "ScaleformStore::ReleaseSlot",
            vtable: SCALEFORM_STORE_VTABLE,
            slot: VT_STORE_RELEASE_SLOT,
            target: SCALEFORM_STORE_RELEASE_SLOT,
        },
        VtableSlot {
            name: "CPed::SetPosition",
            vtable: CPED_VTABLE,
            slot: VT_SET_POSITION,
            target: CPED_SET_POSITION,
        },
        VtableSlot {
            name: "CPed::SetHeading",
            vtable: CPED_VTABLE,
            slot: VT_SET_HEADING,
            target: CPED_SET_HEADING,
        },
    ],
};
