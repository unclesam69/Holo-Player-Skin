//! Model Replacement (and character swap) mod built on `viper::replace`.
//!
//! Replaces any ped, vehicle, or object model with either:
//! - **Another in-game model**: character swaps (Jason, Lucia, Mandy, Vickie, any ped or vehicle
//!   model), archetype redirection, live player swap, and optional forced clothing (the target's
//!   default outfit, a captured outfit, presets, or explicit outfit/item hashes), or
//! - **An external `.glb` / `.vrm` 3D mesh** loaded from `<game>/mods/models/` via `viper::scene3d`
//!   (with live scale, Z-offset, procedural skeletal animation rig, ground contact shadow,
//!   in-vehicle skip, and line-of-sight occlusion culling).
//!
//! A character picked nearby (Pick nearby character) is replaced where it stands: a new character
//! of the replacement model takes its place and its clothes, since a model redirect only changes
//! the characters the game makes afterwards.
//!
//! **F8** opens the in-game Model Replacement menu. Besides picking a target and a replacement it
//! can copy the nearest NPC (model and clothes), put a look saved with the Appearance Menu mod on
//! the replaced character (its character, clothes and body, read from that mod's
//! `mods\viper_appearance_menu\presets\` folder, read only), and save the swap so it loads on
//! startup.
//!
//! This mod replaces the older Character Swap mod: its `mods\viper_character_swap.toml` and its
//! saved swap are read when this mod has none of its own.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::appearance::{Item, Outfit};
use viper::facial::{FacialController, FacialPose, FacialPreset};
use viper::menu::{Event, Menu, MenuHandler, Page, Row};
use viper::replace::{
    self, ForcedClothing, MeshSpec, ModelReplacer, Replacement, Rule, Target, DEFAULT_BASE_SLOT,
};
use viper::scene3d::{self, AnimRig};
use viper::schedule::Flow;
use saved::SavedSwap;
use viper::{Blip, BlipType, Error, Game, Key, Mod, Model, Ped, Result, ScriptHandle, Vec3};

mod activity;
mod body_shape;
mod draw_spy;
mod hair;
#[allow(dead_code)]
mod drawable_guard;
mod fallback_d3d12;
mod fallback_raster;
mod lipsync;
mod model_file;
mod ped_names;
mod ped_tex;
mod saved;
mod photo;
mod soldiers;
mod tex_decode;

pub const MOD_VERSION: &str = "0.3.22";

/// The mod's player-visible text, one table per language (`i18n/*.toml`, English first).
pub(crate) static TR: viper::i18n::Strings = viper::i18n::Strings::new(&[
    ("en", include_str!("../i18n/en.toml")),
    ("es", include_str!("../i18n/es.toml")),
    ("pt-BR", include_str!("../i18n/pt-BR.toml")),
    ("fr", include_str!("../i18n/fr.toml")),
    ("de", include_str!("../i18n/de.toml")),
    ("it", include_str!("../i18n/it.toml")),
    ("ru", include_str!("../i18n/ru.toml")),
    ("pl", include_str!("../i18n/pl.toml")),
    ("tr", include_str!("../i18n/tr.toml")),
    ("uk", include_str!("../i18n/uk.toml")),
    ("nl", include_str!("../i18n/nl.toml")),
    ("cs", include_str!("../i18n/cs.toml")),
    ("sv", include_str!("../i18n/sv.toml")),
    ("da", include_str!("../i18n/da.toml")),
    ("nb", include_str!("../i18n/nb.toml")),
    ("fi", include_str!("../i18n/fi.toml")),
    ("ro", include_str!("../i18n/ro.toml")),
    ("hu", include_str!("../i18n/hu.toml")),
    ("el", include_str!("../i18n/el.toml")),
    ("id", include_str!("../i18n/id.toml")),
    ("vi", include_str!("../i18n/vi.toml")),
]);

/// A plural count for [`TR`]`.n`.
fn cnt(n: usize) -> u64 {
    n as u64
}

// Linked on its own, this crate is a mod; inside the private bundle the bundle registers it.
#[cfg(all(not(feature = "model_replacement"), not(test)))]
viper::register!(register);

const JASON: Model = Model::from_hash(0xFBF1_DAE4_1545_B75D);
const LUCIA: Model = Model::from_hash(0x6B13_B6B4_3F95_9856);
const MANDY: Model = Model::from_hash(0x9546_0BFD_B390_7738);
const VICKIE: Model = Model::from_hash(0x6307_3D1E_E4A0_783A);

const DEFAULT_VARIANT: u32 = 0x44E2_1C90;

const PRESETS: &[(&str, Model)] = &[
    ("Jason", JASON),
    ("Lucia", LUCIA),
    ("Mandy", MANDY),
    ("Vickie", VICKIE),
];

const SCALE_STEPS: &[f32] = &[0.50, 0.75, 0.85, 1.00, 1.25, 1.50, 2.00, 3.00, 3.60, 4.20];
const Z_OFFSET_STEPS: &[f32] = &[-1.20, -1.00, -0.95, -0.50, 0.00, 0.50];
const SHADOW_STEPS: &[Option<f32>] = &[None, Some(0.62), Some(1.35)];

fn female_preset_items() -> Vec<Item> {
    const FEMALE_OUTFIT: &[(u32, u32)] = &[
        (0xA1D9_59D6, 0x44E2_1C90),
        (0xADB2_06B7, 0x44E2_1C90),
        (0x9B09_8D4E, 0x44E2_1C90),
        (0x144E_6EE3, 0x44E2_1C90),
        (0x9A20_772D, 0x44E2_1C90),
        (0x343C_3D48, 0x44E2_1C90),
        (0x07D2_7AF3, 0x44E2_1C90),
        (0x492E_EE75, 0x44E2_1C90),
        (0x2E50_B2E8, 0x44E2_1C90),
        (0x20B0_FCC8, 0x44E2_1C90),
        (0x117D_2B10, 0x44E2_1C90),
        (0x09EE_558B, 0x44E2_1C90),
        (0x3556_A951, 0x44E2_1C90),
        (0xC59B_1098, 0x44E2_1C90),
        (0x5305_781B, 0x44E2_1C90),
        (0x9D40_F390, 0x44E2_1C90),
        (0x776B_20B8, 0x44E2_1C90),
        (0x72C8_3830, 0x44E2_1C90),
        (0x9DF0_6B83, 0x44E2_1C90),
        (0xC4A5_0FF5, 0x44E2_1C90),
        (0x1058_A252, 0x44E2_1C90),
        (0x5BA5_864B, 0x44E2_1C90),
        (0x4940_0CA6, 0x44E2_1C90),
        (0x446B_58A5, 0x44E2_1C90),
        (0xAFA8_B4C2, 0x44E2_1C90),
        (0x375A_F2F1, 0x44E2_1C90),
        (0xF4D3_656B, 0x44E2_1C90),
        (0x208B_D7C4, 0x44E2_1C90),
        (0xE569_0C42, 0x2B48_7652),
        (0xFC2E_F652, 0x44E2_1C90),
    ];
    FEMALE_OUTFIT
        .iter()
        .map(|&(hash, variant)| Item { hash, variant })
        .collect()
}

fn jason_preset_items() -> Vec<Item> {
    const JASON_OUTFIT: &[(u32, u32)] = &[
        (0x41BC_0FED, 0x502D_63B8),
        (0x025F_155A, 0x44E2_1C90),
        (0x0A10_293E, 0x44E2_1C90),
        (0x1AA4_451F, 0x44E2_1C90),
        (0x1FFA_54DC, 0x44E2_1C90),
        (0x2578_9079, 0x44E2_1C90),
        (0x32FE_9E34, 0x44E2_1C90),
        (0x38C9_2BD2, 0x44E2_1C90),
        (0x4043_69B4, 0x44E2_1C90),
        (0x4763_F298, 0x44E2_1C90),
        (0x55A0_8B23, 0x44E2_1C90),
        (0x5D08_BCE5, 0x44E2_1C90),
        (0x6F26_D753, 0x44E2_1C90),
        (0x7697_8833, 0x44E2_1C90),
        (0x7D49_E472, 0x339E_BDBA),
        (0x8797_57F2, 0x44E2_1C90),
        (0x9035_5D25, 0x44E2_1C90),
        (0x97CE_A2B6, 0x44E2_1C90),
        (0x9B35_5F82, 0x44E2_1C90),
        (0x9BB2_92B4, 0x44E2_1C90),
        (0xAF03_009B, 0x44E2_1C90),
        (0xAF85_056D, 0x44E2_1C90),
        (0xB0D5_2151, 0x44E2_1C90),
        (0xB202_4167, 0x44E2_1C90),
        (0xB543_C553, 0x44E2_1C90),
        (0xB9BA_B173, 0x44E2_1C90),
        (0xBB79_5106, 0x44E2_1C90),
        (0xBDBF_EF4D, 0x44E2_1C90),
        (0xBF43_D9DD, 0x44E2_1C90),
        (0xC8C7_3DA0, 0x44E2_1C90),
        (0xCA00_E972, 0x44E2_1C90),
        (0x8595_C4C1, 0x44E2_1C90),
        (0x6BFB_DC1A, 0x44E2_1C90),
        (0x6550_0366, 0x44E2_1C90),
    ];
    JASON_OUTFIT
        .iter()
        .map(|&(hash, variant)| Item { hash, variant })
        .collect()
}

/// Configurable external `.glb` mesh options parsed from `viper.toml` or edited in the F8 menu.
#[derive(Clone, Debug)]
struct GlbDefaults {
    scale: f32,
    z_offset: f32,
    rig: AnimRig,
    shadow_radius: Option<f32>,
    hide_original: bool,
    skip_in_vehicle: bool,
    occlusion_cull: bool,
    max_distance: Option<f32>,
    /// Drive the mesh with the ped's live skeleton (`rig = "skeleton"`), bone by bone.
    skeleton: bool,
}

/// How an external mesh on the player is drawn.
#[derive(Clone, Debug, PartialEq)]
enum RenderStatus {
    /// Not tried yet (or no external mesh on the player).
    Pending,
    /// Built into the character's own mesh: game lighting, depth and animation.
    InGame,
    /// Drawn by the overlay renderer, and why the in-game swap could not take it.
    Overlay(String),
}

impl Default for GlbDefaults {
    fn default() -> Self {
        Self {
            scale: 1.0,
            z_offset: -1.0,
            rig: AnimRig::Humanoid6Bone,
            shadow_radius: Some(0.62),
            hide_original: true,
            skip_in_vehicle: true,
            occlusion_cull: true,
            max_distance: None,
            skeleton: false,
        }
    }
}

impl GlbDefaults {
    fn to_spec(&self, slot: u32, for_vehicle: bool) -> MeshSpec {
        let mut spec = if for_vehicle {
            MeshSpec::vehicle(slot)
        } else {
            MeshSpec::ped(slot)
        };
        spec.scale = self.scale;
        spec.offset = Vec3::new(0.0, 0.0, self.z_offset);
        spec.rig = self.rig;
        spec.shadow_radius = self.shadow_radius;
        spec.hide_original = self.hide_original;
        spec.skip_in_vehicle = if for_vehicle { false } else { self.skip_in_vehicle };
        spec.occlusion_cull = self.occlusion_cull;
        if let Some(d) = self.max_distance {
            spec.max_distance = d;
        }
        spec
    }
}

/// Deferred rule parsed at registration time (before `.glb` files are loaded into `scene3d`).
#[derive(Clone, Debug)]
enum ConfigRule {
    InGame {
        target: Target,
        model: Model,
        clothing: ForcedClothing,
    },
    ExternalGlb {
        target: Target,
        paths: Vec<String>,
        opts: GlbDefaults,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FacialTarget {
    Off,
    Player,
    AllPeds,
}

impl FacialTarget {
    fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "all" | "all_peds" | "everyone" | "*" => Self::AllPeds,
            "off" | "none" | "disabled" => Self::Off,
            _ => Self::Player,
        }
    }

    fn label(self) -> String {
        TR.t(match self {
            Self::Off => "label.off",
            Self::Player => "label.player",
            Self::AllPeds => "label.all_peds",
        })
    }

    fn next(self) -> Self {
        match self {
            Self::Off => Self::Player,
            Self::Player => Self::AllPeds,
            Self::AllPeds => Self::Off,
        }
    }
}

/// Who gets the body shape (muscle and weight) from the "Body shape" page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyTarget {
    Off,
    Player,
    /// The character picked with Pick nearby character.
    Picked,
    /// Every ped near the player.
    NearbyPeds,
}

impl BodyTarget {
    fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "player" | "me" => Self::Player,
            "picked" | "pick" | "character" => Self::Picked,
            "all" | "all_peds" | "everyone" | "nearby" | "*" => Self::NearbyPeds,
            _ => Self::Off,
        }
    }

    fn label(self) -> String {
        TR.t(match self {
            Self::Off => "label.off",
            Self::Player => "label.player",
            Self::Picked => "label.picked_character",
            Self::NearbyPeds => "label.peds_near_me",
        })
    }

    fn next(self) -> Self {
        match self {
            Self::Off => Self::Player,
            Self::Player => Self::Picked,
            Self::Picked => Self::NearbyPeds,
            Self::NearbyPeds => Self::Off,
        }
    }
}

/// How far from the player "Peds near me" shapes characters, in metres.
const BODY_RADIUS: f32 = 40.0;
/// Seconds between asking the game again for the models the rules change to.
const MODEL_POLL: f32 = 0.5;
/// Seconds between checks for the player's own ped (hidden while they play as another model),
/// how long after a swap to look for it, and how close it stands.
const PARK_POLL: f32 = 0.25;
const PARK_SCAN: f32 = 3.0;
const PARK_RADIUS: f32 = 4.0;
/// Seconds between looks for a character that still needs its body shape.
const BODY_POLL: f32 = 1.0;
/// Characters remembered as already shaped (the oldest are forgotten first).
const BODY_REMEMBER: usize = 256;

impl VehicleTest {
    /// Puts back the mesh, shaders and textures, but only while the model is still resident:
    /// a streamed-out model's memory may already be reused, and its texture slots are gone.
    fn restore_all(&mut self) {
        let live: Vec<usize> = self.swaps.iter().filter(|s| s.is_live()).map(|s| s.drawable()).collect();
        for mut sw in self.swaps.drain(..) {
            sw.restore();
        }
        for (drw, b) in self.tex_backups.drain(..) {
            if live.contains(&drw) {
                b.restore();
            }
        }
        for (drw, mi, gi, old) in self.shader_restore.drain(..) {
            if live.contains(&drw) {
                let _ = viper::native_vehicle::set_geometry_shader(drw, mi, gi, old);
            }
        }
        self.body_drawables.clear();
        self.installed_on = None;
        for (_, saved) in self.alt_hidden.drain(..) {
            viper::native_vehicle::unhide_geometries(&saved);
        }
    }

    /// Hides the alternate drawables (index 1..) of fragType `ft` once.
    fn hide_alt_of(&mut self, ft: usize) {
        // A fragType that streamed out and back in (same address) has its headers back.
        self.alt_hidden.retain(|(f, saved)| *f != ft || viper::native_vehicle::still_hidden(saved));
        if !self.hide_alt || ft == 0 || self.alt_hidden.iter().any(|(f, _)| *f == ft) {
            return;
        }
        let drws = viper::native_vehicle::frag_type_drawables(ft);
        let mut saved = Vec::new();
        for &d in drws.iter().skip(1) {
            saved.extend(viper::native_vehicle::hide_geometries(d));
        }
        viper::dlog!("model-replacement: fragType {ft:#x}: hid {} alternate drawable(s) ({} geometries)", drws.len().saturating_sub(1), saved.len());
        self.alt_hidden.push((ft, saved));
    }

    /// Drops (without touching their memory) swaps whose model streamed out.
    fn prune_dead(&mut self) {
        let dead: Vec<usize> = self.swaps.iter().filter(|s| !s.is_live()).map(|s| s.drawable()).collect();
        if dead.is_empty() {
            return;
        }
        for sw in self.swaps.iter().filter(|s| !s.is_live()) {
            viper::dlog!("model-replacement: drawable {:#x} not live: {}", sw.drawable(), sw.liveness_report());
        }
        viper::dlog!("model-replacement: {} vehicle drawable(s) streamed out: {dead:#x?}", dead.len());
        self.swaps.retain(|s| !dead.contains(&s.drawable()));
        self.tex_backups.retain(|(d, _)| !dead.contains(d));
        self.shader_restore.retain(|(d, ..)| !dead.contains(d));
        self.body_drawables.retain(|d| !dead.contains(d));
    }
}

#[derive(Default)]
struct VehicleTest {
    go_base: bool,
    /// `go_to = "x,y,z"`: where the next `go_base` goes instead of the base.
    go_to: Option<Vec3>,
    go_retry: f32,
    /// Teleport attempts so far for the current `go_base` / `go_to`.
    go_tries: u32,
    invincible: bool,
    probe_pending: bool,
    glb: Option<String>,
    timer: f32,
    lazer_models: Vec<u64>,
    swaps: Vec<viper::native_vehicle::VehicleMeshSwap>,
    installed_on: Option<usize>,
    /// The player's outfit before the first `strip_item` (for `restore_outfit`).
    saved_outfit: Option<viper::appearance::Outfit>,
    /// Spawn a Lazer in front of the player (retried while the model streams in).
    spawn_pending: bool,
    lazer_model: Option<viper::Model>,
    /// Camera framing the installed Lazer: 0 off, 1 side, 2 front-quarter, 3 top-front.
    cam_mode: u32,
    /// `lazer_cam_fwd = metres`: shifts the camera and its target along the vehicle's forward axis.
    cam_fwd: f32,
    cam: Option<viper::Camera>,
    lazer_pos: Option<(Vec3, [Vec3; 3])>,
    /// Extra drawables to install into: `*( *(veh + a) + b)` for each `(a, b)`.
    extra_paths: Vec<(usize, usize)>,
    /// The Lazer this mod spawned (preferred over the nearest one).
    spawned: Option<usize>,
    /// Baked texture for the vehicle mesh, bound as `DiffuseTex` once streamed in.
    tex: Option<viper::textures::RuntimeTexture>,
    /// Memory scan for drawables sharing the frag drawable's shader group (`vehicle_probe`).
    scan: Option<viper::native_vehicle::PtrScan>,
    scan_log_at: f32,
    /// `vehicle_scan`: the probe also runs the shader-group memory scan.
    scan_requested: bool,
    /// Views of the patched pages found elsewhere (`vehicle_alias`), and whether to touch them.
    alias: Option<viper::native_vehicle::AliasScan>,
    alias_touch: bool,
    /// `vehicle_abs = "0x..,0x.."`: install into these drawables instead of the fragment's.
    abs_drawables: Vec<usize>,
    /// `vehicle_ft_path = "0x40,0x40,0x108,0x8"`: a drawable reached from the fragType.
    ft_path: Vec<usize>,
    /// Per drawable: the texture slots it had before our texture was bound.
    tex_backups: Vec<(usize, viper::native_mesh::ShaderTextureBackup)>,
    /// The parsed vehicle GLB (kept to install into high-detail fragments as they stream in).
    asset: Option<viper::glb::GlbAsset>,
    /// Bone count of the vehicle's fragment skeleton (identifies its high-detail fragments).
    base_bones: usize,
    effects_logged: bool,
    /// `veh_hide_alt`: hide the alternate drawables of each Lazer fragment (drawn in some
    /// passes); (fragType, saved headers).
    hide_alt: bool,
    alt_hidden: Vec<(usize, Vec<(usize, u64)>)>,
    /// `veh_tex_flip_v` / `veh_tex_swap_rb`: texture orientation / channel-order experiments.
    tex_flip_v: bool,
    /// The `.glb` has a baked texture sidecar (`.tex`): keep its own UVs instead of palette UVs.
    tex_sidecar: bool,
    /// `veh_tex_keep = "hash,..."`: samplers of the chosen shader left alone (default: BumpTex).
    tex_keep: Vec<u32>,
    tex_swap_rb: bool,
    /// `veh_shader = N`: the DiffuseTex shader host geometries are pointed at.
    veh_shader: Option<u16>,
    /// `lazer_tint = "r,g,b"`: the vehicle's tint (paint shaders multiply the diffuse by it).
    tint: Option<(u8, u8, u8)>,
    /// `veh_tex_alpha = 0..255`: overrides the baked texture's alpha (vehicle paint masks).
    tex_alpha: Option<u8>,
    /// Geometry shader indices changed to a textured shader: (drawable, model, geom, old index).
    shader_restore: Vec<(usize, usize, usize, u16)>,
    body_drawables: Vec<usize>,
    /// Hide test: drawables whose bucket masks we zeroed, with the originals.
    hidden: Vec<(usize, [u32; 4])>,
    hide_paths: Vec<(usize, usize)>,
    silenced: Vec<(usize, u64)>,
}

struct FrontendState {
    auto_enable: bool,
    replacer: ModelReplacer,
    config_rules: Vec<ConfigRule>,
    /// Label of the currently selected `.glb` file(s) for the primary rule (for UI display).
    primary_glb_label: String,
    glb_opts: GlbDefaults,
    prefer_native_mesh: bool,
    /// One-shot request (toml `native_dump = true`) to dump the host geometry buffers.
    native_dump: bool,
    /// Vehicle test (toml `vehicle_glb`, `vehicle_probe`, `go_base`): Lazer jets near the player.
    veh: VehicleTest,
    /// NPCs around the player wear these models (toml `npc_glbs`).
    npcs: soldiers::Npcs,
    /// toml `play_as = "jason"` / `"lucia"` / any model: switch the player to that model (retried
    /// while the model streams).
    play_as: Option<Model>,
    /// The `play_as` character is put in its model's default outfit (the same outfit parts every
    /// time, so the native mesh layout holds), before the mesh swap goes on: the ped dressed, and
    /// the outfit streaming for the one being dressed (with when it started).
    play_as_dressed: Option<ScriptHandle>,
    play_as_dress: Option<(ScriptHandle, viper::appearance::ModelOutfit, u64)>,
    /// The `play_as` character was dressed again for the mesh swap about to go on.
    play_as_redressed: bool,
    /// Install tries left over after the outfit wasn't ready, and when to try next.
    native_swap_retries: u32,
    native_swap_retry_at: u64,
    /// Frames the character has been drawn invisible before an install, and frames left until
    /// it's shown again after one.
    install_hold: u32,
    /// Frames the character has been held invisible before taking the model out of render data
    /// the game replaced (GPU frames in flight must finish with our buffers first).
    follow_hold: u32,
    unhide_in: u32,
    /// toml `no_ragdoll`: the player never ragdolls (kept applied to whichever ped is the player).
    no_ragdoll: bool,
    keep_timer: u32,
    native_swap: Option<viper::native_mesh::NativePedMeshSwap>,
    native_swap_key: Option<(usize, String)>,
    native_swap_failed_ped: Option<usize>,
    native_tex_seq: u32,
    facial: FacialController,
    facial_target: FacialTarget,
    facial_time: f32,
    last_facial_log_key: (u8, u8, usize),
    body_target: BodyTarget,
    body: body_shape::Shape,
    /// The next tick takes every body-shape piece off the target instead.
    body_reset: bool,
    /// Characters already given a shape: `(who, shape, reset)`.
    body_done: Vec<(ScriptHandle, body_shape::Shape, bool)>,
    /// A body shape is being applied (the game dresses a character over several frames).
    body_busy: Rc<core::cell::Cell<bool>>,
    body_timer: f32,
    /// The player's own ped, drawn invisible while the player plays as another model, and for how
    /// much longer to look for it after a swap (seconds).
    parked: Vec<ScriptHandle>,
    park_scan: f32,
    park_was: bool,
    park_timer: f32,
    /// Seconds until the replacement models of the rules are asked for again.
    model_poll: f32,
    /// FNV-1a hash of the last `mods/viper_model_replacement.toml` seen on disk (for live Apply).
    last_toml_hash: u64,
    toml_poll_timer: f32,
    /// Diagnostic camera looking at the player (`debug_camera = "front" | "side" | "back"`).
    debug_cam_mode: u8,
    /// `cam_npc`: which ped the "npc" debug camera frames (0 = nearest).
    cam_npc: usize,
    debug_cam: Option<viper::Camera>,
    /// Reproducible photo session (`photo = true`).
    photo: photo::PhotoSession,
    #[allow(dead_code)]
    debug_cam_lost: u32,
    /// `true` when host `viper_scene3d_*` is unavailable and we render via built-in D3D12 fallback.
    using_fallback_renderer: bool,
    /// Whether the overlay renderer's mesh follows the skeleton ([`FrontendState::attach_bone_rig`]).
    overlay_rigged: bool,
    /// How the external mesh is drawn right now (menu + log).
    render_status: RenderStatus,
    /// The file the overlay notice was last shown for (shown once per file).
    overlay_notified: Option<String>,
    fallback_next_slot: u32,
    fallback_loaded: Vec<(String, u32)>,
    fallback_instances: Vec<scene3d::Instance>,
    /// The swap saved with "Save settings" (or Character Swap's), put back after the first
    /// config poll so it wins over the config file like it does at startup.
    saved: Option<SavedSwap>,
    first_toml_poll: bool,
    /// "Remember rules between sessions" (`remember` in the config file, default on): load the
    /// rule saved with Save settings at startup.
    remember: bool,
    /// The picked character changed in place ([`FrontendState::tick_entity_swap`]) that still
    /// gets its forced clothes, and when (game ms, after its own outfit has gone on).
    entity_dress: Option<(ScriptHandle, u64)>,
    /// The picked character and the forced clothes it was last dressed in.
    entity_dressed: Option<(ScriptHandle, ForcedClothing)>,
    /// The picked character (and model) that couldn't be changed: not tried again.
    swap_failed: Option<(ScriptHandle, Model)>,
    /// Frames until the next in-place check.
    swap_timer: u32,
    /// Every character changed in place (the original, its replacement), until Restore all.
    swaps: Vec<InPlaceSwap>,
    /// Game time (ms) of the next look at [`Self::swaps`].
    swaps_next: u64,
    /// The Appearance Menu preset the primary rule was made from: its path, model and pieces
    /// (shown as the current preset while the rule still is exactly that).
    preset_used: Option<(String, Model, Vec<Item>)>,
    /// Test builds: log who speaks near the player until this game time.
    #[cfg(feature = "selftest")]
    talk_scan: (u64, Vec<(usize, usize)>),
}

/// One character changed in place ([`FrontendState::tick_entity_swap`]).
struct InPlaceSwap {
    /// The character that was there.
    original: ScriptHandle,
    /// The game wouldn't remove the original: it is still in the world, hidden, and shown again
    /// by Restore all.
    kept: bool,
    /// A kept original a script holds (a club's dancer): left as it is, hidden, and the new
    /// character copies whatever the script gives it next and goes where it goes.
    mirror: bool,
    /// A kept original that isn't script-held: tried to remove until this game time.
    remove_until: u64,
    /// The character standing in.
    replacement: ScriptHandle,
    /// What the original was doing (task chains of slots 3-5).
    was: activity::Activity,
    /// The `(slot, task type)`s the new character was given.
    given: Vec<(usize, u32)>,
    /// The original's root tasks when last copied (a mirror copies again when they change).
    roots: [usize; 6],
    /// When to check the copy took (game ms).
    check_at: Option<u64>,
    /// The original stood still (speed under [`STILL_SPEED`]).
    still: bool,
    /// The original's facial idle clip the stand-in was given ([`lipsync::follow_idle`]).
    idle_given: lipsync::IdleGiven,
}

impl FrontendState {
    /// Keeps the diagnostic camera 4.8 m from the player (front, side or back), looking at the
    /// pelvis, or removes it when off.
    /// Teleports to Mile Zero Air Station (invincible), probes the nearest Lazer, and installs the
    /// configured `.glb` on it in place.
    /// Plays as Jason (once) and keeps the player invincible and ragdoll-free.
    fn tick_player_keep(&mut self, g: &Game<'_>) {
        // Kept on: loading a save (or a story switch) puts the story character back, so the
        // player is switched again whenever it isn't the chosen model, outside cutscenes.
        if let Some(want) = self.play_as.filter(|_| self.keep_timer % 20 == 0 && !g.cutscene_active()) {
            match g.player().and_then(|me| me.entity().model()) {
                Ok(m) if m.hash() == want.hash() => {}
                Ok(_) => match g.set_player_model(want) {
                    Ok(()) => {
                        viper::log!("model-replacement: playing as {}", model_label(want));
                    }
                    Err(viper::Error::ModelStreaming) => {}
                    Err(e) => {
                        viper::log!("model-replacement: play as {}: {e}", model_label(want));
                        self.play_as = None;
                    }
                },
                Err(_) => {}
            }
        }
        self.tick_play_as_dress(g);
        self.keep_timer = self.keep_timer.wrapping_add(1);
        if self.keep_timer % 30 != 0 {
            return;
        }
        if let Ok(me) = g.player() {
            if self.veh.invincible {
                let _ = me.set_invincible(true);
            }
            if self.no_ragdoll {
                let _ = me.set_can_ragdoll(false);
            }
        }
    }

    /// Puts the `play_as` character in its model's default outfit once per ped.
    fn tick_play_as_dress(&mut self, g: &Game<'_>) {
        let Some(want) = self.play_as else { return };
        let Ok(me) = g.player() else { return };
        let (Ok(m), Ok(h)) = (me.entity().model(), me.entity().handle()) else { return };
        if m.hash() != want.hash() || self.play_as_dressed == Some(h) || g.cutscene_active() {
            return;
        }
        let now = viper_rt::sys::now_ms();
        match self.play_as_dress {
            Some((dh, mo, started)) if dh == h => {
                if matches!(mo.apply_now(&me), Ok(true)) {
                    viper::log!("model-replacement: {} put in the model's default outfit", model_label(want));
                    self.play_as_dressed = Some(h);
                    self.play_as_dress = None;
                } else if now.saturating_sub(started) > 15_000 {
                    viper::log!("model-replacement: {}'s default outfit didn't load; left as is", model_label(want));
                    self.play_as_dressed = Some(h);
                    self.play_as_dress = None;
                }
            }
            _ => match viper::appearance::ModelOutfit::default_for(g, want) {
                Ok(mo) => self.play_as_dress = Some((h, mo, now)),
                Err(e) => {
                    viper::log!("model-replacement: {}'s default outfit: {e}", model_label(want));
                    self.play_as_dressed = Some(h);
                }
            },
        }
    }

    /// Whether the player is still being dressed for `play_as` (the mesh swap waits for it).
    fn play_as_dressing(&self, g: &Game<'_>) -> bool {
        let Some(want) = self.play_as else { return false };
        let Ok(me) = g.player() else { return false };
        let (Ok(m), Ok(h)) = (me.entity().model(), me.entity().handle()) else { return false };
        m.hash() == want.hash() && self.play_as_dressed != Some(h)
    }

    /// While the player plays as another model, the game leaves their own ped standing beside
    /// them as an ordinary character, where it can end up overlapping the new one. Draws it
    /// invisible for the length of the swap, and normally again once the player is back.
    fn tick_parked(&mut self, g: &Game<'_>, dt: f32) {
        self.park_timer -= dt;
        if self.park_timer > 0.0 {
            return;
        }
        self.park_timer = PARK_POLL;
        let changed = g.player_model_changed();
        if changed && !self.park_was {
            self.park_scan = PARK_SCAN;
        }
        self.park_was = changed;
        if !changed {
            if !self.parked.is_empty() {
                for h in core::mem::take(&mut self.parked) {
                    if let Ok(e) = g.entity_from_handle(h) {
                        let _ = e.reset_alpha();
                    }
                }
            }
            return;
        }
        if self.park_scan <= 0.0 {
            return;
        }
        self.park_scan -= PARK_POLL;
        let Ok(me) = g.player() else { return };
        let Ok(my_handle) = me.entity().handle() else { return };
        for p in g.peds().iter() {
            let e = p.entity();
            let Ok(h) = e.handle() else { continue };
            if h == my_handle || self.parked.contains(&h) {
                continue;
            }
            // Only the two playable characters can be the player's own ped, standing right beside.
            let is_lead = e.model().map(|m| m.hash() == JASON.hash() || m.hash() == LUCIA.hash());
            if !matches!(is_lead, Ok(true)) {
                continue;
            }
            if !matches!(e.distance_to(&me.entity()), Ok(d) if d <= PARK_RADIUS) {
                continue;
            }
            if e.set_alpha(0).is_ok() {
                self.parked.push(h);
                viper::dlog!("model-replacement: hid the player's own ped while playing as another model");
            }
        }
    }

    /// Keeps asking the game for the models the rules change to, while the mod is on. A rule
    /// loaded at startup asks for its model once; the change to it then waits for the model to be
    /// in and never gets a second look, where Apply (which asks again) works at once. Asking
    /// again also holds the request, and logs when the model is in.
    fn tick_rule_models(&mut self, g: &Game<'_>, dt: f32) {
        self.model_poll -= dt;
        if self.model_poll > 0.0 {
            return;
        }
        self.model_poll = MODEL_POLL;
        if !self.replacer.is_enabled() {
            return;
        }
        for rule in self.replacer.rules() {
            if let Replacement::InGame { model, .. } = &rule.replacement {
                let _ = g.request_model(*model);
            }
        }
    }

    fn tick_vehicle(&mut self, g: &Game<'_>) {
        // With a native mesh swap wanted, the teleport waits for it: before that the save may
        // still be loading and would put the player back.
        let swap_wait = self.prefer_native_mesh && self.native_swap.is_none() && self.native_swap_failed_ped.is_none();
        let v = &mut self.veh;
        v.timer -= 1.0 / 60.0;
        // Retried every ~2 s until the player is actually there (a scripted scene, e.g. sitting
        // at the TV, undoes or blocks a teleport).
        if v.go_base && !swap_wait {
            v.go_retry -= 1.0 / 60.0;
            if let (Ok(me), true) = (g.player(), v.go_retry <= 0.0) {
                v.go_retry = 2.0;
                let dest = *v.go_to.get_or_insert(Vec3::new(-6956.0, -6403.0, 24.0));
                if me.position().map(|p| (p - dest).length() < 150.0).unwrap_or(false) {
                    v.go_base = false;
                    v.go_to = None;
                    v.go_tries = 0;
                    viper::dlog!("model-replacement: arrived");
                } else {
                    let _ = me.set_invincible(true);
                    // A scripted scene (sitting, a cutscene idle) undoes the teleport: from the
                    // second try on, drop the player's tasks first.
                    if v.go_tries > 0 {
                        let _ = me.clear_tasks();
                    }
                    v.go_tries = v.go_tries.saturating_add(1);
                    let _ = g.set_streaming_focus(Some(dest), 8000);
                    let _ = me.teleport(dest);
                    viper::dlog!("model-replacement: teleporting to Mile Zero Air Station (invincible)");
                }
            }
        }
        // Bind the baked texture once it has streamed in: point the host geometry at a textured
        // shader if its own has no DiffuseTex, then bind it on every DiffuseTex slot.
        let unbound: Vec<usize> =
            v.body_drawables.iter().copied().filter(|d| !v.tex_backups.iter().any(|(b, _)| b == d)).collect();
        if let (Some(rt), false) = (v.tex, unbound.is_empty()) {
            if rt.is_ready(g) {
                if let Some(tp) = viper::native_mesh::resolve_runtime_texture_ptr(g, rt) {
                    for drw in unbound {
                        if !viper::native_vehicle::geometry_has_diffuse(drw, 0, 0) {
                            if let Some(s) = viper::native_vehicle::first_diffuse_shader(drw) {
                                if let Some(old) = viper::native_vehicle::set_geometry_shader(drw, 0, 0, s) {
                                    v.shader_restore.push((drw, 0, 0, old));
                                }
                            }
                        }
                        if let Some(sg) = viper::native_vehicle::drawable_shader_group(drw) {
                            let b = viper::native_mesh::TextureBindings { diffuse: Some(tp), bump: None, spec: None };
                            let mut backup = viper::native_mesh::ShaderTextureBackup::default();
                            let mut n = viper::native_mesh::bind_shader_group_textures(sg, b, &mut backup);
                            if let Some(si) = v.veh_shader {
                                // Every sampler of the chosen shader but the normal map.
                                let hs: Vec<u32> = viper::native_vehicle::shader_sampler_hashes(drw, si)
                                    .into_iter()
                                    .filter(|&h| !v.tex_keep.contains(&h))
                                    .collect();
                                viper::dlog!("model-replacement: shader {si} samplers bound: {hs:08x?}");
                                n += viper::native_mesh::bind_shader_group_texture_hashes(sg, &hs, tp, &mut backup);
                            }
                            v.tex_backups.push((drw, backup));
                            viper::dlog!("model-replacement: vehicle texture bound on {drw:#x} ({n} slots)");
                        } else {
                            v.tex_backups.push((drw, Default::default()));
                        }
                    }
                }
            }
        }
        // Lazer camera (every frame).
        if v.cam_mode == 0 {
            if let Some(cam) = v.cam.take() {
                let _ = g.stop_rendering_cameras(0);
                cam.destroy();
            }
        } else if let Some((lp, [r, f, u])) = v.lazer_pos {
            let from = match v.cam_mode {
                1 => lp + r * 18.0 + u * 3.0,
                2 => lp + f * 16.0 + r * 10.0 + u * 4.0,
                4 => lp + f * 40.0 + r * 38.0 + u * 14.0,
                5 => lp + r * 60.0 + f * v.cam_fwd + u * 6.0,
                _ => lp + f * 10.0 + u * 14.0,
            };
            let fov = if v.cam_mode >= 4 { 16.0 } else { 50.0 };
            if v.cam.is_none() {
                if let Ok(cam) = g.create_camera(from, g.rendered_camera().rotation, fov) {
                    let _ = g.render_cameras(&cam, 0);
                    v.cam = Some(cam);
                }
            }
            if let Some(cam) = v.cam {
                let _ = cam.set_position(from);
                let _ = cam.look_at(from, lp + f * v.cam_fwd + u * 1.5);
            }
        }
        // High-detail fragments: the draw hook reports every fragType drawn; adopt the ones whose
        // skeleton is the vehicle's (they stream in near the camera and out again).
        v.prune_dead();
        let seen = draw_spy::take();
        let mut hd_alt: Vec<usize> = Vec::new();
        if let (Some(asset), true) = (v.asset.as_ref(), v.base_bones > 0) {
            for (_, ft, _) in seen {
                let Some(d) = viper::native_vehicle::frag_type_drawable(ft) else { continue };
                if v.body_drawables.contains(&d) || viper::native_vehicle::drawable_bone_count(d) != v.base_bones {
                    continue;
                }
                if viper::native_vehicle::drawable_lod0_verts(d) < 5000 {
                    continue;
                }
                let opts = viper::native_vehicle::VehicleMeshOptions {
                    collapse_lods: true,
                    palette_uvs: !v.tex_sidecar,
                    ..Default::default()
                };
                if !v.effects_logged {
                    v.effects_logged = true;
                    viper::native_vehicle::log_shader_effects(d);
                    viper::native_vehicle::log_shader_slots(d);
                }
                let (sws, hosts) = viper::native_vehicle::install_vehicle_mesh_every_model(d, asset, &opts);
                // Host geometries on a paint shader without DiffuseTex: point them at one with it.
                let ds = viper::native_vehicle::diffuse_shaders(d);
                let pick = v.veh_shader.filter(|s| ds.contains(s)).or_else(|| ds.first().copied());
                for &(mi, gi) in &hosts {
                    if viper::native_vehicle::geometry_shader_has_diffuse(d, mi, gi) && v.veh_shader.is_none() {
                        continue;
                    }
                    if let Some(sidx) = pick {
                        if let Some(old) = viper::native_vehicle::set_geometry_shader(d, mi, gi, sidx) {
                            v.shader_restore.push((d, mi, gi, old));
                            viper::dlog!("model-replacement:   m{mi} g{gi}: shader {old} -> {sidx}");
                        }
                    }
                }
                if !sws.is_empty() {
                    viper::dlog!("model-replacement: high-detail fragment {ft:#x} drawable {d:#x} adopted ({} hosts)", sws.len());
                    hd_alt.push(ft);
                    // Restored last-first (the first carries the hidden headers and LOD folds).
                    v.swaps.extend(sws.into_iter().rev());
                    v.body_drawables.push(d);
                }
            }
        }
        for ft in hd_alt {
            v.hide_alt_of(ft);
        }
        if v.timer > 0.0 {
            return;
        }
        v.timer = 2.0;
        if v.spawn_pending {
            if v.lazer_model.is_none() {
                v.lazer_model = g
                    .vehicle_models()
                    .into_iter()
                    .find(|m| m.label().to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "lazer"))
                    .map(|m| m.model);
            }
            if let (Some(model), Ok(me)) = (v.lazer_model, g.player()) {
                if let (Ok(pos), Ok([_r, f, _u])) = (me.position(), me.entity().basis()) {
                    let at = pos + f * 25.0 + Vec3::new(0.0, 0.0, 1.0);
                    let heading = me.heading().unwrap_or(0.0);
                    match g.spawn_vehicle(model, at, heading) {
                        Ok(veh) => {
                            let _ = veh.set_invincible(true);
                            v.spawned = viper::native_vehicle::vehicle_ptr(&veh);
                            v.spawn_pending = false;
                            viper::dlog!("model-replacement: spawned a lazer at ({:.0},{:.0},{:.0})", at.x, at.y, at.z);
                        }
                        Err(e) => viper::log!("model-replacement: lazer spawn: {e}"),
                    }
                }
            }
        }
        if v.invincible {
            if let Ok(me) = g.player() {
                let _ = me.set_invincible(true);
            }
        }
        if !v.probe_pending && v.glb.is_none() && v.swaps.is_empty() {
            return;
        }
        if v.lazer_models.is_empty() {
            for m in g.vehicle_models() {
                let l = m.label().to_ascii_lowercase();
                // Whole word: "Street Blazer" is a quad bike.
                if l.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "lazer") {
                    v.lazer_models.push(m.model.hash());
                    viper::dlog!("model-replacement: lazer model '{}' {:#x}", m.label(), m.model.hash());
                }
            }
            viper::dlog!("model-replacement: {} lazer model(s) in the catalog", v.lazer_models.len());
        }
        let Ok(me) = g.player() else { return };
        let Ok(pos) = me.position() else { return };
        let Ok(near) = g.entities_near(viper::EntityKind::Vehicle, pos, 400.0) else { return };
        let mut best: Option<(f32, viper::Entity<'_>)> = None;
        for e in near {
            let Ok(m) = e.model() else { continue };
            if !v.lazer_models.contains(&m.hash()) {
                continue;
            }
            let mut d = e.position().map(|p| (p - pos).length()).unwrap_or(f32::MAX);
            if e.as_vehicle().and_then(|x| viper::native_vehicle::vehicle_ptr(&x)) == v.spawned && v.spawned.is_some() {
                d = -1.0;
            }
            if best.as_ref().is_none_or(|b| d < b.0) {
                best = Some((d, e));
            }
        }
        let Some((dist, lazer)) = best else {
            if v.probe_pending || v.glb.is_some() {
                viper::dlog!("model-replacement: no lazer within 400 m");
            }
            return;
        };
        if let (Ok(p), Ok(b)) = (lazer.position(), lazer.basis()) {
            v.lazer_pos = Some((p, b));
        }
        let Some(lv) = lazer.as_vehicle() else { return };
        let _ = lv.set_invincible(true);
        if let Some((r, gg, b)) = v.tint {
            let _ = lv.set_tint(r, gg, b);
        }
        let Some(lp) = viper::native_vehicle::vehicle_ptr(&lv) else { return };
        if !v.hide_paths.is_empty() {
            let paths = core::mem::take(&mut v.hide_paths);
            for (a, b) in paths {
                let p1 = unsafe { core::ptr::read_unaligned((lp + a) as *const usize) };
                if p1 < 0x10000 {
                    continue;
                }
                let drw = unsafe { core::ptr::read_unaligned((p1 + b) as *const usize) };
                if viper::native_vehicle::looks_like_drawable(drw) {
                    let m = drw + 0x80;
                    let orig = unsafe { core::ptr::read_unaligned(m as *const [u32; 4]) };
                    unsafe { core::ptr::write_unaligned(m as *mut [u32; 4], [0; 4]) };
                    v.hidden.push((drw, orig));
                    viper::dlog!("model-replacement: hid veh+{a:#x}->+{b:#x} = {drw:#x} (buckets {orig:x?})");
                } else {
                    viper::dlog!("model-replacement: veh+{a:#x}->+{b:#x} = {drw:#x} not a drawable");
                }
            }
        }
        if let Some(al) = v.alias.as_mut() {
            if al.step(400_000) {
                viper::dlog!("model-replacement: alias scan done ({} blocks): {:#x?}", al.blocks, al.found);
                let found = al.found.clone();
                v.alias = None;
                for sw in &v.swaps {
                    let ranges = sw.patched_ranges();
                    let Some(&(base, _)) = ranges.first() else { continue };
                    for &a in &found {
                        let delta = a.wrapping_sub(base);
                        for &(r, len) in &ranges {
                            let q = viper_rt::sys::query(r.wrapping_add(delta));
                            viper::dlog!("model-replacement:   alias of {r:#x} at {:#x}: {:x?}", r.wrapping_add(delta), q.map(|q| (q.base, q.size, q.protect)));
                            if v.alias_touch {
                                let n = viper::native_vehicle::touch_pages(r.wrapping_add(delta), len);
                                viper::dlog!("model-replacement:   touched {n} pages");
                            }
                        }
                    }
                    if v.alias_touch {
                        for &(r, len) in &ranges {
                            let _ = viper::native_vehicle::touch_pages(r, len);
                        }
                    }
                }
            }
        }
        if let Some(sc) = v.scan.as_mut() {
            v.scan_log_at += 1.0;
            if v.scan_log_at as u32 % 4 == 0 {
                viper::dlog!("model-replacement: scan at {:#x} ({} MB, {} hits)", sc.cursor(), sc.scanned >> 20, sc.hits.len());
            }
            if sc.step(192 << 20) {
                viper::dlog!("model-replacement: scan done ({} MB, {} hits)", sc.scanned >> 20, sc.hits.len());
                for &(a, t) in sc.hits.iter().take(200) {
                    let d = a - 0x10;
                    let dr = viper::native_vehicle::looks_like_drawable(d);
                    let verts = if dr { viper::native_vehicle::drawable_lod0_verts(d) } else { 0 };
                    viper::dlog!("model-replacement: hit {a:#x} = {t:#x} drawable={dr} verts={verts}");
                }
                v.scan = None;
            }
        }
        if v.probe_pending {
            v.probe_pending = false;
            viper::dlog!("model-replacement: probing lazer at {dist:.0} m ({lp:#x})");
            viper::native_vehicle::probe_vehicle(lp);
            let frag = viper::native_vehicle::frag_drawable(lp).unwrap_or(0);
            viper::native_vehicle::log_buffer_addresses(frag);
            let _ = viper::native_vehicle::handler_frag_types(lp);
            let (arr, alt) = viper::native_vehicle::frag_drawable_array(lp);
            viper::dlog!("model-replacement: frag drawable array n={} alt(+0xD8)={alt:#x}", arr.len());
            for (i, &d) in arr.iter().enumerate() {
                let ok = viper::native_vehicle::looks_like_drawable(d);
                let verts = if ok { viper::native_vehicle::drawable_lod0_verts(d) } else { 0 };
                let rad = unsafe { core::ptr::read_unaligned((d + 0x2C) as *const f32) };
                viper::dlog!("model-replacement:   [{i}] {d:#x} drawable={ok} verts={verts} radius={rad:.2}");
                if ok && i > 0 && verts > 200 {
                    viper::native_vehicle::probe_vehicle_drawable("arr", d, false);
                }
            }
            if !v.ft_path.is_empty() {
                let d = viper::native_vehicle::resolve_ft_path(lp, &v.ft_path);
                viper::dlog!("model-replacement: ft path {:x?} -> {d:#x?}", v.ft_path);
                if let Some(d) = d {
                    viper::native_vehicle::probe_vehicle_drawable("ftpath", d, false);
                    viper::native_vehicle::log_buffer_addresses(d);
                }
            }
            if let Ok(me) = g.player() {
                let dh = viper::native_mesh::ped_draw_handler(&me);
                for rdp in viper::native_mesh::render_data_ptrs(dh).into_iter().take(1) {
                    let hair = unsafe { core::ptr::read_unaligned((rdp + 0x150) as *const usize) };
                    viper::dlog!("model-replacement: ped hair drawable {hair:#x}");
                    if viper::native_vehicle::looks_like_drawable(hair) {
                        viper::native_vehicle::log_buffer_addresses(hair);
                    }
                }
            }
            if !v.scan_requested {
                return;
            }
            let sg = viper::native_vehicle::shader_group_of(frag);
            viper::dlog!("model-replacement: scanning memory for shader group {sg:#x} (frag {frag:#x})");
            let inst = viper::native_vehicle::vehicle_frag_inst(lp).unwrap_or(0);
            let cache = if inst != 0 { unsafe { core::ptr::read_unaligned(inst as *const usize) } } else { 0 };
            let _ = cache;
            let win = |a: usize| (a.saturating_sub(1 << 30) & !0xFFFF, a.saturating_add(1 << 30));
            let ranges = alloc::vec![win(lp), win(inst), win(frag), win(sg)];
            viper::dlog!("model-replacement: scan windows {ranges:#x?}");
            let mut targets = alloc::vec![sg, frag];
            targets.extend(viper::native_vehicle::shader_group_shaders(sg));
            viper::dlog!("model-replacement: scan targets {targets:#x?}");
            v.scan = Some(viper::native_vehicle::PtrScan::with_ranges(targets, ranges));
            v.scan_log_at = 0.0;
            for &(a, b) in &v.extra_paths {
                let p1 = unsafe { core::ptr::read_unaligned((lp + a) as *const usize) };
                if p1 > 0x10000 {
                    let drw = unsafe { core::ptr::read_unaligned((p1 + b) as *const usize) };
                    viper::native_vehicle::probe_vehicle_drawable("extra", drw, true);
                    viper::native_vehicle::log_shader_slots(drw);
                }
            }
        }
        if let Some(path) = v.glb.clone() {
            if v.installed_on == Some(lp) {
                return;
            }
            if v.extra_paths.is_empty()
                && !viper::native_vehicle::frag_drawable(lp).is_some_and(viper::native_vehicle::looks_like_drawable)
            {
                // Freshly spawned: its fragment isn't streamed in yet; try again next tick.
                return;
            }
            // Another Lazer of the same model: its fragment is shared and already patched.
            if let Some(fd) = viper::native_vehicle::frag_drawable(lp) {
                if v.abs_drawables.is_empty() && v.swaps.iter().any(|s| s.drawable() == fd && s.is_live()) {
                    viper::dlog!("model-replacement: target lazer now {lp:#x} (same model, already patched)");
                    v.installed_on = Some(lp);
                    return;
                }
            }
            v.restore_all();
            let full = replace::resolve_glb_path(&path);
            let Ok(bytes) = model_file::read(&full, "vehicle glb") else {
                v.glb = None;
                return;
            };
            let asset = match viper::glb::GlbAsset::from_bytes_with_coords(&bytes, viper::glb::CoordSystem::GltfYUp) {
                Ok(a) => a,
                Err(e) => {
                    viper::log!("model-replacement: vehicle glb parse failed: {e}");
                    v.glb = None;
                    return;
                }
            };
            // A baked texture sidecar goes with the .glb's own UVs (else UVs index a colour palette).
            v.tex_sidecar = {
                let tp = match full.rfind('.') {
                    Some(i) => alloc::format!("{}.tex", &full[..i]),
                    None => alloc::format!("{full}.tex"),
                };
                let tw: Vec<u16> = tp.encode_utf16().collect();
                viper_rt::sys::file_attributes(&viper_rt::sys::WidePath::join(&[&tw], "")).is_some()
            };
            let opts = viper::native_vehicle::VehicleMeshOptions { collapse_lods: true, palette_uvs: !v.tex_sidecar, ..Default::default() };
            v.swaps = if !v.abs_drawables.is_empty() {
                let mut out = Vec::new();
                v.body_drawables.clear();
                for &drw in &v.abs_drawables.clone() {
                    if !viper::native_vehicle::looks_like_drawable(drw) {
                        viper::dlog!("model-replacement: {drw:#x} is not a drawable");
                        continue;
                    }
                    viper::native_vehicle::probe_vehicle_drawable("abs", drw, false);
                    if let Some(sw) = viper::native_vehicle::install_vehicle_mesh(drw, &asset, &opts) {
                        out.push(sw);
                        v.body_drawables.push(drw);
                    }
                }
                out
            } else if v.extra_paths.is_empty() {
                // Every drawable sharing the fragment's skeleton (base + high-detail).
                // The fragment drawable is the body (wider searches stalled the frame long enough
                // to trip the game's hang watchdog).
                let drws: Vec<usize> = viper::native_vehicle::frag_drawable(lp).into_iter().collect();
                viper::dlog!("model-replacement: lazer body drawables {drws:#x?}");
                v.body_drawables = drws.clone();
                let mut out = Vec::new();
                for drw in drws {
                    viper::native_vehicle::log_shader_slots(drw);
                    if let Some(sw) = viper::native_vehicle::install_vehicle_mesh(drw, &asset, &opts) {
                        out.push(sw);
                    }
                }
                out
            } else {
                let mut out = Vec::new();
                v.body_drawables.clear();
                for &(a, b) in &v.extra_paths {
                    let p1 = unsafe { core::ptr::read_unaligned((lp + a) as *const usize) };
                    if p1 < 0x10000 {
                        continue;
                    }
                    let drw = unsafe { core::ptr::read_unaligned((p1 + b) as *const usize) };
                    if !viper::native_vehicle::looks_like_drawable(drw) {
                        viper::dlog!("model-replacement: veh+{a:#x}->+{b:#x} = {drw:#x} is not a drawable");
                        continue;
                    }
                    viper::dlog!("model-replacement: installing into veh+{a:#x}->+{b:#x} = {drw:#x}");
                    viper::native_vehicle::log_shader_slots(drw);
                    if let Some(sw) = viper::native_vehicle::install_vehicle_mesh(drw, &asset, &opts) {
                        out.push(sw);
                        v.body_drawables.push(drw);
                    }
                }
                out
            };
            v.installed_on = Some(lp);
            viper::dlog!("model-replacement: vehicle install on lazer {lp:#x}: {} swap(s)", v.swaps.len());
            v.base_bones = v.body_drawables.first().map_or(0, |&d| viper::native_vehicle::drawable_bone_count(d));
            if let Some(ft) = viper::native_vehicle::vehicle_frag_type(lp) {
                v.hide_alt_of(ft);
            }
            v.asset = Some(asset);
            // Near the camera the vehicle draws a high-detail fragment instead; watch the draws.
            draw_spy::WATCH.store(0, core::sync::atomic::Ordering::Relaxed);
            match draw_spy::install() {
                Ok(()) => {}
                Err(e) => viper::log!("model-replacement: fragment draw hook: {e}"),
            }
            // Baked texture sidecar.
            let tex_path = match full.rfind('.') {
                Some(i) => alloc::format!("{}.tex", &full[..i]),
                None => alloc::format!("{full}.tex"),
            };
            let tw: Vec<u16> = tex_path.encode_utf16().collect();
            if let Some(b) = viper_rt::sys::read_file(&viper_rt::sys::WidePath::join(&[&tw], ""), 4096 * 4096 * 4 + 8) {
                if b.len() >= 8 {
                    let w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                    let h = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
                    if b.len() == 8 + (w as usize) * (h as usize) * 4 {
                        let name = alloc::format!("viper_veh_{:x}", viper_rt::sys::now_ms() & 0xFFFF_FFFF);
                        let mut px = b[8..].to_vec();
                        if v.tex_swap_rb {
                            for q in px.chunks_exact_mut(4) {
                                q.swap(0, 2);
                            }
                        }
                        if v.tex_flip_v {
                            let row = (w as usize) * 4;
                            let hh = h as usize;
                            for y in 0..hh / 2 {
                                let (a, b) = px.split_at_mut((hh - 1 - y) * row);
                                a[y * row..(y + 1) * row].swap_with_slice(&mut b[..row]);
                            }
                        }
                        if let Some(a) = v.tex_alpha {
                            for q in px.chunks_exact_mut(4) {
                                q[3] = a;
                            }
                        }
                        v.tex = g.create_texture(&name, w, h, &px).ok();
                        viper::dlog!("model-replacement: vehicle texture {tex_path} {w}x{h} queued");
                    }
                }
            }
        }
    }

    fn tick_debug_camera(&mut self, g: &Game<'_>) {
        if self.debug_cam_mode == 0 {
            if let Some(cam) = self.debug_cam.take() {
                let _ = g.stop_rendering_cameras(0);
                cam.destroy();
            }
            return;
        }
        let Ok(me) = g.player() else { return };
        let ent = me.entity();
        let (Ok(pos), Ok([r, f, _u])) = (ent.position(), ent.basis()) else { return };
        let (from, to) = if self.debug_cam_mode == 4 {
            // `debug_camera = "npc"`: frame the Nth nearest ped (`cam_npc`, 0 = nearest) full
            // body, from the player's side of it.
            let mut near: Vec<(f32, Vec3)> = g
                .peds_near(pos, 80.0)
                .into_iter()
                .filter_map(|p| p.position().ok())
                .map(|p| ((p - pos).length(), p))
                .filter(|(d, _)| *d > 1.5)
                .collect();
            near.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal));
            // cam_npc >= 100: the same ped (n - 100) seen from its far side.
            let (idx, flip) = if self.cam_npc >= 100 { (self.cam_npc - 100, -1.0) } else { (self.cam_npc, 1.0) };
            let Some(&(_, np)) = near.get(idx.min(near.len().saturating_sub(1))) else { return };
            let mut away = (pos - np) * flip;
            away.z = 0.0;
            let away = if away.length() > 0.01 { away * (1.0 / away.length()) } else { f };
            // Behind the player, looking past them at the ped.
            if flip < 0.0 {
                (np + away * 5.0 + Vec3::new(0.0, 0.0, 1.2), np + Vec3::new(0.0, 0.0, -0.1))
            } else {
                (pos + away * 3.5 + Vec3::new(0.0, 0.0, 1.4), np + Vec3::new(0.0, 0.0, -0.1))
            }
        } else {
            let dir = match self.debug_cam_mode {
                1 => f,
                2 => r,
                _ => f * -1.0,
            };
            // Far enough and aimed low enough to frame the whole body, feet included.
            (pos + dir * 4.8 + Vec3::new(0.0, 0.0, 0.1), pos + Vec3::new(0.0, 0.0, -0.35))
        };
        if self.debug_cam.is_none() {
            let view = g.rendered_camera();
            match g.create_camera(from, view.rotation, 50.0) {
                Ok(cam) => {
                    let r = g.render_cameras(&cam, 0);
                    viper::log!("model-replacement: debug camera {} -> render {:?}", self.debug_cam_mode, r.err());
                    self.debug_cam = Some(cam);
                }
                Err(e) => {
                    viper::log!("model-replacement: debug camera failed: {e}");
                    self.debug_cam_mode = 0;
                }
            }
        }
        if let Some(cam) = self.debug_cam {
            let _ = cam.set_position(from);
            let _ = cam.look_at(from, to);
            // Loading a save or switching character puts the game camera back: take over again.
            if self.keep_timer % 90 == 45 {
                let _ = g.render_cameras(&cam, 0);
            }
        }
    }

    fn primary_target(&self) -> Target {
        self.replacer
            .rules()
            .first()
            .map(|r| r.target.clone())
            .unwrap_or_else(|| Target::AllPeds { exclude: vec![JASON] })
    }

    fn primary_clothing(&self) -> ForcedClothing {
        match self.replacer.rules().first().map(|r| &r.replacement) {
            Some(Replacement::InGame { clothing, .. }) => clothing.clone(),
            _ => ForcedClothing::None,
        }
    }

    fn primary_summary(&self) -> (String, String, String) {
        let Some(r) = self.replacer.rules().first() else {
            return (TR.t("label.none"), TR.t("label.none"), TR.t("label.default"));
        };
        let from_lbl = target_label(&r.target);
        match &r.replacement {
            Replacement::InGame { model, clothing } => (
                from_lbl,
                TR.f("label.in_game", &[("model", &model_label(*model))]),
                clothing_summary(clothing),
            ),
            Replacement::ExternalMesh(spec) => {
                let name = if self.primary_glb_label.is_empty() {
                    TR.f("label.glb_slot", &[("slot", &format!("{}", spec.slot))])
                } else {
                    self.primary_glb_label.clone()
                };
                (
                    from_lbl,
                    TR.f("label.glb", &[("file", &name)]),
                    format!("{:.2}x / {}", spec.scale, rig_label(spec.rig)),
                )
            }
            Replacement::ExternalMeshPool(specs) => (
                from_lbl,
                TR.n("label.glb_pool", cnt(specs.len()), &[]),
                format!("{:.2}x / {}", self.glb_opts.scale, rig_label(self.glb_opts.rig)),
            ),
        }
    }

    fn register_external_mesh(&mut self, path: &str) -> Result<u32> {
        if fallback_raster::select_backend(scene3d::is_available())
            == fallback_raster::RendererBackend::HostScene3d
        {
            match self.replacer.register_glb_file(path) {
                Ok(slot) => return Ok(slot),
                Err(viper::Error::Unsupported(_)) => {
                    // Host emulator does not expose viper_scene3d_register_glb â€” fall through.
                }
                Err(e) => return Err(e),
            }
        }

        let key = replace::resolve_glb_path(path);
        if let Some(&(_, slot)) = self.fallback_loaded.iter().find(|(k, _)| k == &key) {
            self.using_fallback_renderer = true;
            return Ok(slot);
        }
        if self.fallback_next_slot >= scene3d::MAX_SLOTS {
            return Err(viper::Error::Refused("no free fallback mesh slots remaining"));
        }

        if let Err(err) = fallback_d3d12::install_hooks() {
            viper::log!("model-replacement: D3D12 fallback hook install failed: {err}");
            return Err(viper::Error::Unsupported("D3D12 fallback hook install failed"));
        }

        let bytes = model_file::read(&key, "D3D12 fallback").map_err(|e| match e {
            viper_rt::sys::ReadError::NotFound => viper::Error::NotFound,
            viper_rt::sys::ReadError::TooBig { .. } => viper::Error::Refused("the .glb file is too big"),
        })?;

        let slot = self.fallback_next_slot;
        let (verts, tris, textures) = fallback_d3d12::register_glb_bytes(slot, &bytes).map_err(|e| {
            viper::log!("model-replacement: failed to parse '{path}' for D3D12 fallback: {e}");
            viper::Error::InvalidArgument("invalid .glb / .vrm mesh")
        })?;

        self.fallback_next_slot += 1;
        self.fallback_loaded.push((key, slot));
        self.using_fallback_renderer = true;
        viper::log!(
            "model-replacement: '{path}' loaded for the built-in overlay renderer (slot={slot}, verts={verts}, tris={tris}, textures={textures}); it is drawn there only while the in-game mesh swap can't take it (this runtime has no scene3d renderer of its own, only the VIctory-NVIDIA one built into viper.exe does)"
        );
        Ok(slot)
    }

    /// Drives a ped mesh with the character's animated skeleton, bone by bone: with
    /// `rig = "skeleton"` on the runtime's renderer, and always on the built-in overlay renderer
    /// (it has no animation of its own: without the rig the model would stand in its bind pose).
    /// `rig = "none"` (rigid) keeps the mesh in one piece.
    fn attach_bone_rig(&mut self, path: &str, opts: &GlbDefaults, spec: MeshSpec) -> MeshSpec {
        let wanted = opts.skeleton || (self.using_fallback_renderer && opts.rig != AnimRig::None);
        if !wanted {
            return spec;
        }
        let res = if self.using_fallback_renderer {
            let key = replace::resolve_glb_path(path);
            let Some(whole) = self.fallback_loaded.iter().find(|(k, _)| *k == key).map(|&(_, slot)| slot) else {
                return spec;
            };
            let next = &mut self.fallback_next_slot;
            self.replacer.register_bone_rig_file_with(path, opts.scale, &mut |asset, piece| {
                if *next >= scene3d::MAX_SLOTS {
                    return Err(viper::Error::Refused("no free overlay mesh slots for the rig"));
                }
                fallback_d3d12::register_segment(*next, whole, asset, piece)
                    .map_err(|_| viper::Error::InvalidArgument("a rig segment could not be built"))?;
                *next += 1;
                Ok(*next - 1)
            })
        } else {
            self.replacer.register_bone_rig_file(path, opts.scale)
        };
        match res {
            Ok(rig) => {
                self.overlay_rigged = true;
                spec.with_bone_rig(rig)
            }
            Err(e) => {
                viper::log!("model-replacement: '{path}' can't follow the skeleton ({e}); it is drawn in its bind pose");
                self.overlay_rigged = false;
                spec
            }
        }
    }

    fn build_runtime_rules(&mut self) -> Vec<Rule> {
        let mut out = Vec::new();
        for cr in self.config_rules.clone() {
            match cr {
                ConfigRule::InGame { target, model, clothing } => {
                    out.push(Rule::in_game(target, model, clothing));
                }
                ConfigRule::ExternalGlb { target, paths, opts } => {
                    let for_vehicle = matches!(target, Target::AllVehicles { .. });
                    let mut specs = Vec::new();
                    for p in &paths {
                        match self.register_external_mesh(p) {
                            Ok(slot) => {
                                let spec = opts.to_spec(slot, for_vehicle);
                                let spec = if for_vehicle { spec } else { self.attach_bone_rig(p, &opts, spec) };
                                specs.push(spec);
                            }
                            Err(e) => viper::log!("model-replacement: failed to load '{p}': {e}"),
                        }
                    }
                    if specs.len() == 1 {
                        if let Some(p) = paths.first() {
                            self.primary_glb_label = p.clone();
                        }
                        out.push(Rule::external_mesh(target, specs.remove(0)));
                    } else if specs.len() > 1 {
                        self.primary_glb_label = paths.join("|");
                        out.push(Rule::external_mesh_pool(target, specs));
                    }
                }
            }
        }
        out
    }

    fn sync_glb_opts_to_primary(&mut self) {
        if let Some(rule) = self.replacer.rules_mut().first_mut() {
            let for_vehicle = matches!(rule.target, Target::AllVehicles { .. });
            match &mut rule.replacement {
                Replacement::ExternalMesh(spec) => {
                    let slot = spec.slot;
                    *spec = self.glb_opts.to_spec(slot, for_vehicle);
                }
                Replacement::ExternalMeshPool(specs) => {
                    for spec in specs.iter_mut() {
                        let slot = spec.slot;
                        *spec = self.glb_opts.to_spec(slot, for_vehicle);
                    }
                }
                Replacement::InGame { .. } => {}
            }
        }
    }

    fn restore_native_swap(&mut self, g: &Game<'_>) {
        if let Some(mut swap) = self.native_swap.take() {
            swap.restore(g);
        }
        self.native_swap_key = None;
        self.native_swap_failed_ped = None;
    }

    /// Records (and logs and shows once per file) that `path` is drawn by the overlay renderer.
    fn note_overlay(&mut self, g: &Game<'_>, path: &str, why: &str) {
        let anim = if self.overlay_rigged {
            "its pieces follow the character's bones"
        } else {
            "it stands in its bind pose"
        };
        viper::log!(
            "model-replacement: '{path}' can't be built into the character ({why}); drawn by the overlay renderer instead: over the game image, without the game's lighting or depth, {anim}"
        );
        self.render_status = RenderStatus::Overlay(String::from(why));
        if self.overlay_notified.as_deref() != Some(path) {
            self.overlay_notified = Some(String::from(path));
            let _ = g.notify(&TR.f("notify.overlay", &[("file", path), ("why", why)]));
        }
    }

    fn tick_native_mesh(&mut self, g: &Game<'_>) -> bool {
        if !self.prefer_native_mesh || !self.replacer.is_enabled() {
            if self.native_swap.is_some() {
                self.restore_native_swap(g);
            }
            return false;
        }
        if g.cutscene_active() {
            return self.native_swap.is_some();
        }

        let (target, glb_path, scale, z_offset) = match self.config_rules.first() {
            Some(ConfigRule::ExternalGlb { target, paths, opts })
                if target.targets_peds() && !paths.is_empty() =>
            {
                (target.clone(), paths[0].clone(), opts.scale, opts.z_offset)
            }
            _ => {
                if self.native_swap.is_some() {
                    self.restore_native_swap(g);
                }
                return false;
            }
        };

        let Ok(me) = g.player() else {
            return false;
        };
        let Ok(cur_model) = me.model() else {
            return false;
        };
        if !target.matches_model(cur_model, viper::EntityKind::Ped, None) {
            if self.native_swap.is_some() {
                self.restore_native_swap(g);
            }
            return false;
        }
        let dh = viper::native_mesh::ped_draw_handler(&me);
        if dh == 0 {
            return false;
        }
        let ped_ptr = dh;

        if let Some(swap)=self.native_swap.as_mut() {
            if self.native_swap_key.as_ref().is_some_and(|(_,path)|*path==glb_path) &&
                (swap.render_data_moved() || self.native_swap_key.as_ref().is_some_and(|(p,_)|*p!=dh)) {
                if self.unhide_in>0 {let _=me.reset_alpha(); self.unhide_in=0;}
                self.follow_hold=self.follow_hold.saturating_add(1);
                if self.follow_hold==1 || self.follow_hold%300==0 {
                    viper::log!("Holo waiting for matching outfit, frame {}",self.follow_hold);
                }
                if self.follow_hold<3 || (self.follow_hold>30 && self.follow_hold%15!=0) {return true;}
                if swap.rebind_outfit(&me).is_none(){return true;}
                self.native_swap_key=Some((dh,glb_path.clone()));
            }
            self.follow_hold=0;
        }
        if let Some(ref mut swap) = self.native_swap {
            if self.native_swap_key.as_ref().is_some_and(|(p, path)| *p == ped_ptr && *path == glb_path) {
                // Installed: the next install dresses the character again.
                self.play_as_redressed = false;
                self.install_hold = 0;
                if self.unhide_in > 0 {
                    self.unhide_in -= 1;
                    if self.unhide_in == 0 {
                        let _ = me.reset_alpha();
                    }
                }
                swap.tick_texture(g);
                swap.tick_flex(&me,viper_rt::sys::now_ms() as u64);
                return true;
            }
            self.restore_native_swap(g);
        }

        if self.native_swap_failed_ped == Some(ped_ptr) {
            return false;
        }
        if viper_rt::sys::now_ms() < self.native_swap_retry_at {
            return false;
        }
        // Dress the character again right before each install: a loaded save puts its own
        // outfit back on a ped the game may hand the same handle.
        if self.play_as.is_some() && !self.play_as_redressed {
            self.play_as_dressed = None;
            self.play_as_dress = None;
            self.play_as_redressed = true;
            return false;
        }
        if self.play_as_dressing(g) {
            return false;
        }
        // The original's hair strands (grooms) draw on the head bones whatever mesh is there:
        // take the hair pieces off first and give the game a moment to redo the character.
        if hair::strip(g, &me) > 0 {
            return false;
        }
        if viper_rt::sys::now_ms().saturating_sub(hair::STRIPPED_AT.load(core::sync::atomic::Ordering::Relaxed)) < 1500 {
            return false;
        }
        // The install rewrites the character's buffers in place while the game may have frames
        // of it in flight on the GPU (old counts with new data read past the buffers: a GPU page
        // fault and the game closing). Draw nothing of the character for a few frames first.
        if self.install_hold < INSTALL_HOLD_FRAMES {
            let _ = me.set_alpha(0);
            self.install_hold += 1;
            return false;
        }

        viper::log!("native_mesh: player is {} ({})", model_label(cur_model), cur_model);
        let full = replace::resolve_glb_path(&glb_path);
        let Ok(bytes) = model_file::read(&full, "native_mesh") else {
            self.native_swap_failed_ped = Some(ped_ptr);
            return false;
        };
        let mut asset = match viper::glb::GlbAsset::from_bytes_with_coords(&bytes, viper::glb::CoordSystem::GltfYUp) {
            Ok(a) => a,
            Err(e) => {
                self.note_overlay(g, &glb_path, &alloc::format!("the file can't be read as a mesh ({e})"));
                self.native_swap_failed_ped = Some(ped_ptr);
                return false;
            }
        };
        if !asset.has_skin_weights() {
            asset.auto_skin_humanoid();
        }
        self.native_tex_seq = self.native_tex_seq.wrapping_add(1);
        // Unique per load: a dictionary name that is still loaded (e.g. from a previous hot-reload
        // generation) is refused, which would leave the old texture bound.
        let tex_name = format!("viper_nm_{:x}_{}", viper_rt::sys::now_ms() & 0xFFFF_FFFF, self.native_tex_seq);
        // Baked colour texture next to the model: `<stem>.tex` = u32 width, u32 height, RGBA8.
        let tex_path = match full.rfind('.') {
            Some(i) => alloc::format!("{}.tex", &full[..i]),
            None => alloc::format!("{full}.tex"),
        };
        let tex_wide: Vec<u16> = tex_path.encode_utf16().collect();
        let tex_bytes = viper_rt::sys::read_file(&viper_rt::sys::WidePath::join(&[&tex_wide], ""), 4096 * 4096 * 4 + 8);
        let sidecar_baked = tex_bytes.as_ref().and_then(|b| {
            if b.len() < 8 {
                return None;
            }
            let w = u32::from_le_bytes(b[0..4].try_into().ok()?);
            let h = u32::from_le_bytes(b[4..8].try_into().ok()?);
            (b.len() == 8 + (w as usize) * (h as usize) * 4).then(|| (w, h, &b[8..]))
        });
        let mut embedded_rgba: Option<(u32, u32, Vec<u8>)> = None;
        if sidecar_baked.is_some() {
            viper::dlog!("model-replacement: using baked texture {tex_path}");
        } else if !asset.materials.is_empty() {
            // No `<stem>.tex` sidecar: decode the embedded `.glb` base-color texture from the
            // material that covers the most triangles so the model keeps its UVs and texture
            // instead of falling back to a flat vertex-colour palette.
            let mut mat_tris = alloc::vec![0usize; asset.materials.len()];
            for &mi in &asset.triangle_materials {
                if let Some(slot) = mat_tris.get_mut(mi as usize) {
                    *slot += 1;
                }
            }
            let mut order: Vec<usize> = (0..asset.materials.len())
                .filter(|&mi| asset.materials[mi].base_color_image.is_some())
                .collect();
            order.sort_by(|&a, &b| mat_tris[b].cmp(&mat_tris[a]).then_with(|| a.cmp(&b)));
            for mi in order {
                if let Some(ref img) = asset.materials[mi].base_color_image {
                    if let Some(dec) = tex_decode::decode_image_rgba8(&img.bytes) {
                        let mut rgba = Vec::with_capacity(dec.pixels.len() * 4);
                        for px in &dec.pixels {
                            rgba.extend_from_slice(px);
                        }
                        viper::log!(
                            "model-replacement: decoded embedded texture {}x{} (material #{mi}, {} tris) for native_mesh",
                            dec.width,
                            dec.height,
                            mat_tris[mi]
                        );
                        embedded_rgba = Some((dec.width, dec.height, rgba));
                        break;
                    }
                }
            }
        }
        let baked = sidecar_baked.or_else(|| embedded_rgba.as_ref().map(|(w, h, px)| (*w, *h, px.as_slice())));
        let installed = if viper::native_mesh::NATIVE_MULTI.load(core::sync::atomic::Ordering::Relaxed) {
            viper::native_mesh::NativePedMeshSwap::install_multi(g, &me, &asset, &tex_name, baked)
        } else {
            viper::native_mesh::NativePedMeshSwap::install(g, &me, &asset, &tex_name, scale, z_offset, baked)
        };
        match installed {
            Some(swap) => {
                // Ensure the ped isn't alpha-hidden by a prior scene3d pass.
                // Shown again a few frames from now (see `install_hold`).
                self.unhide_in = INSTALL_HOLD_FRAMES;
                scene3d::clear();
                let note = viper::native_mesh::last_install_note();
                viper::log!(
                    "model-replacement: '{glb_path}' is built into the character's own mesh and follows the game's animation{}",
                    if note.is_empty() { String::new() } else { alloc::format!(" ({note})") }
                );
                self.render_status = RenderStatus::InGame;
                self.native_swap_retries = 0;
                self.native_swap = Some(swap);
                self.native_swap_key = Some((ped_ptr, glb_path));
                true
            }
            None => {
                let _ = me.reset_alpha();
                self.install_hold = 0;
                let note = viper::native_mesh::last_install_note();
                let why = if note.is_empty() { String::from("the in-game mesh swap was refused") } else { note };
                // Right after a save loads or an outfit change the parts may not be in yet:
                // try again for a while before settling on the overlay.
                if why.contains("no skinned outfit part") && self.native_swap_retries < 20 {
                    self.native_swap_retries += 1;
                    self.native_swap_retry_at = viper_rt::sys::now_ms() + 3000;
                    viper::log!("model-replacement: outfit parts not ready; trying again ({}/20)", self.native_swap_retries);
                    return false;
                }
                self.note_overlay(g, &glb_path, &why);
                self.native_swap_failed_ped = Some(ped_ptr);
                false
            }
        }
    }

    fn tick_facial(&mut self, g: &Game<'_>, dt: f32) {
        self.facial_time += dt;
        if self.facial_target == FacialTarget::Off || !self.facial.enabled {
            return;
        }
        let eff = self.facial.effective_pose(self.facial_time);
        if eff.is_neutral() {
            return;
        }
        let mut posed_total = 0usize;
        match self.facial_target {
            FacialTarget::Off => {}
            FacialTarget::Player => {
                if let Ok(me) = g.player() {
                    posed_total = self.facial.apply_to_ped(&me, self.facial_time);
                }
            }
            FacialTarget::AllPeds => {
                if let Ok(me) = g.player() {
                    posed_total = self.facial.apply_to_ped(&me, self.facial_time);
                    if let Ok(pos) = me.position() {
                        let nearby = g.peds_near(pos, 40.0);
                        for ped in nearby.iter().take(24) {
                            self.facial.apply_to_ped(ped, self.facial_time);
                        }
                    }
                }
            }
        }
        let log_key = (self.facial_target as u8, self.facial.preset as u8, posed_total);
        if log_key != self.last_facial_log_key {
            self.last_facial_log_key = log_key;
            viper::dlog!(
                "model-replacement: facial posed={} bones (target={}, preset={}, intensity={:.2})",
                posed_total,
                self.facial_target.label(),
                self.facial.preset.name(),
                self.facial.pose.intensity,
            );
        }
    }

    fn body_summary(&self) -> String {
        if self.body_target == BodyTarget::Off {
            return TR.t("label.off");
        }
        let b = self.body;
        if b.is_none() {
            return TR.f("body.summary_unchanged", &[("target", &self.body_target.label())]);
        }
        TR.f(
            "body.summary",
            &[
                ("target", &self.body_target.label()),
                ("muscle", &format!("{}", b.muscle)),
                ("weight", &format!("{}", b.weight)),
            ],
        )
    }

    /// The characters the body shape is for right now.
    fn body_candidates(&self, g: &Game<'_>) -> Vec<ScriptHandle> {
        match self.body_target {
            BodyTarget::Off => Vec::new(),
            BodyTarget::Player => g.player().ok().and_then(|me| me.entity().handle().ok()).into_iter().collect(),
            BodyTarget::Picked => match self.primary_target() {
                Target::Entity(h) => vec![h],
                _ => Vec::new(),
            },
            BodyTarget::NearbyPeds => {
                let Ok(me) = g.player() else { return Vec::new() };
                let mut list: Vec<(f32, ScriptHandle)> = g
                    .peds()
                    .iter()
                    .filter(|p| p.is_alive())
                    .filter_map(|p| {
                        let d = p.entity().distance_to(&me.entity()).ok()?;
                        (d <= BODY_RADIUS).then_some((d, p.entity().handle().ok()?))
                    })
                    .collect();
                list.sort_by(|a, b| a.0.total_cmp(&b.0));
                list.into_iter().map(|(_, h)| h).collect()
            }
        }
    }

    /// Gives one character at a time the body shape (or takes it off, after "Reset body").
    fn tick_body(&mut self, g: &Game<'_>, dt: f32) {
        self.body_timer -= dt;
        if self.body_timer > 0.0 || self.body_busy.get() || self.body_target == BodyTarget::Off {
            return;
        }
        self.body_timer = BODY_POLL;
        if self.body.is_none() && !self.body_reset {
            return;
        }
        let (shape, reset) = (self.body, self.body_reset);
        let todo = self
            .body_candidates(g)
            .into_iter()
            .find(|h| !self.body_done.iter().any(|d| d.0 == *h && d.1 == shape && d.2 == reset));
        let Some(who) = todo else {
            // Everyone has it: a reset is finished.
            self.body_reset = false;
            return;
        };
        self.body_done.retain(|d| d.0 != who);
        if self.body_done.len() >= BODY_REMEMBER {
            self.body_done.remove(0);
        }
        self.body_done.push((who, shape, reset));
        let Some(ped) = g.ped_from_handle(who) else { return };
        apply_body_shape(g, &ped, shape, reset, self.body_busy.clone());
    }

    fn facial_summary(&self) -> String {
        if self.facial_target == FacialTarget::Off || !self.facial.enabled {
            return TR.t("label.off");
        }
        let preset = facial_preset_label(self.facial.preset);
        let pct = (self.facial.pose.intensity * 100.0) as i32;
        TR.f(
            "facial.summary",
            &[("target", &self.facial_target.label()), ("preset", &preset), ("percent", &format!("{pct}"))],
        )
    }
}

/// The body shape set in the config: `body_target` ("off", "player", "picked" or "all"),
/// `body_muscle` and `body_weight` (a step, 0 for unchanged).
fn parse_body_from_mod(m: &mut Mod) -> (BodyTarget, body_shape::Shape) {
    let target = m.setting("body_target").map(BodyTarget::parse).unwrap_or(BodyTarget::Off);
    let step = |v: Option<&str>| v.and_then(|t| t.trim().parse::<u8>().ok()).unwrap_or(0);
    let shape = body_shape::Shape { muscle: step(m.setting("body_muscle")), weight: step(m.setting("body_weight")) };
    (target, shape.clamped())
}

fn parse_facial_from_mod(m: &mut Mod) -> (FacialTarget, FacialController) {
    let target = m
        .setting("facial_target")
        .map(FacialTarget::parse)
        .unwrap_or(FacialTarget::Player);
    let preset = m
        .setting("facial_preset")
        .map(FacialPreset::from_name)
        .unwrap_or(FacialPreset::Neutral);
    let mut pose = if preset == FacialPreset::Custom {
        FacialPose::NEUTRAL
    } else {
        preset.to_pose()
    };
    if let Some(v) = m.setting("facial_jaw").and_then(parse_f32) {
        pose.jaw_open = v;
    }
    if let Some(v) = m.setting("facial_smile").and_then(parse_f32) {
        pose.smile = v;
    }
    if let Some(v) = m.setting("facial_brow").and_then(parse_f32) {
        pose.brow_raise = v;
    }
    if let Some(v) = m.setting("facial_blink_l").and_then(parse_f32) {
        pose.blink_left = v;
    }
    if let Some(v) = m.setting("facial_blink_r").and_then(parse_f32) {
        pose.blink_right = v;
    }
    if let Some(v) = m.setting("facial_eye_yaw").and_then(parse_f32) {
        pose.eye_yaw = v;
    }
    if let Some(v) = m.setting("facial_eye_pitch").and_then(parse_f32) {
        pose.eye_pitch = v;
    }
    if let Some(v) = m.setting("facial_cheek").and_then(parse_f32) {
        pose.cheek_puff = v;
    }
    if let Some(v) = m.setting("facial_pucker").and_then(parse_f32) {
        pose.lip_pucker = v;
    }
    if let Some(v) = m.setting("facial_intensity").and_then(parse_f32) {
        pose.intensity = v;
    }
    if let Some(b) = m.setting_bool("facial_additive") {
        pose.additive = b;
    }
    let mut ctrl = FacialController::new();
    ctrl.preset = preset;
    ctrl.pose = pose.clamped();
    ctrl.enabled = target != FacialTarget::Off;
    (target, ctrl)
}

pub fn register(m: &mut Mod) {
    m.author("VIper").description(
        "Model Replacement and character swap: replace any ped, vehicle, or object with another in-game model (forced outfits, Appearance Menu presets, copy the nearest NPC) or an external .glb / .vrm 3D mesh, plus native facial expression control.",
    );

    let auto_enable = m.setting_bool("enabled").unwrap_or(false);
    let base_slot = m
        .setting_u64("base_slot")
        .map(|v| v as u32)
        .unwrap_or(DEFAULT_BASE_SLOT);
    let glb_opts = parse_glb_defaults(m);
    let config_rules = parse_config_rules(m, &glb_opts);
    let prefer_native_mesh = m.setting_bool("native_mesh").unwrap_or(true);
    let (facial_target, facial) = parse_facial_from_mod(m);
    let (body_target, body) = parse_body_from_mod(m);

    let shared = Rc::new(RefCell::new(FrontendState {
        auto_enable,
        replacer: ModelReplacer::with_base_slot(base_slot),
        config_rules,
        primary_glb_label: String::new(),
        glb_opts,
        prefer_native_mesh,
        native_dump: false,
        veh: VehicleTest::default(),
        npcs: Default::default(),
        play_as: None,
        play_as_dressed: None,
        play_as_dress: None,
        play_as_redressed: false,
        native_swap_retries: 0,
        native_swap_retry_at: 0,
        install_hold: 0,
        follow_hold: 0,
        unhide_in: 0,
        no_ragdoll: false,
        keep_timer: 0,
        native_swap: None,
        native_swap_key: None,
        native_swap_failed_ped: None,
        native_tex_seq: 0,
        facial,
        facial_target,
        facial_time: 0.0,
        preset_used: None,
        #[cfg(feature = "selftest")]
        talk_scan: (0, Vec::new()),
        last_facial_log_key: (0, 0, 0),
        body_target,
        body,
        body_reset: false,
        body_done: Vec::new(),
        body_busy: Rc::new(core::cell::Cell::new(false)),
        body_timer: 0.0,
        parked: Vec::new(),
        park_scan: 0.0,
        park_was: false,
        park_timer: 0.0,
        model_poll: 0.0,
        // 0: the first poll applies mods/viper_model_replacement.toml (inside the private bundle,
        // `m.setting` reads the shared viper.toml instead).
        last_toml_hash: 0,
        toml_poll_timer: 0.5,
        debug_cam_mode: 0,
        cam_npc: 0,
        debug_cam: None,
        photo: photo::PhotoSession::default(),
        debug_cam_lost: 0,
        using_fallback_renderer: false,
        overlay_rigged: false,
        render_status: RenderStatus::Pending,
        overlay_notified: None,
        fallback_next_slot: 1,
        fallback_loaded: Vec::new(),
        fallback_instances: Vec::new(),
        saved: None,
        first_toml_poll: true,
        remember: m.setting_bool(saved::REMEMBER_KEY).unwrap_or(true),
        entity_dress: None,
        entity_dressed: None,
        swap_failed: None,
        swap_timer: 0,
        swaps: Vec::new(),
        swaps_next: 0,
    }));

    let st = shared.clone();
    m.on_start(move |g| {
        {
            let mut s = st.borrow_mut();
            if let Some(text) = read_config_toml().and_then(|b| String::from_utf8(b).ok()) {
                s.remember = toml_remember(&text);
            }
            if migrate_saved(g) {
                let _ = g.notify(&TR.t("notify.legacy_preset_removed"));
            }
            let saved = if s.remember { read_saved_swap(g) } else { None };
            if !s.remember {
                viper::log!("model-replacement: Remember rules between sessions is off: saved rule not loaded");
            }
            if let Some(saved) = saved {
                s.config_rules = vec![s.saved_config_rule(&saved)];
                s.auto_enable = saved.enabled;
                s.saved = Some(saved);
            }
            let rules = s.build_runtime_rules();
            s.replacer.set_rules(g, rules);
            if s.auto_enable {
                s.replacer.set_enabled(g, true);
            }
        }
        let tick = st.clone();
        let mut probed_native = false;
        let mut probe_delay = 3.0f32;
        g.every(0, move |g| {
            let mut s = tick.borrow_mut();
            let dt = 1.0 / 60.0;
            if probed_native && viper::debug::enabled() {
                probe_delay -= dt;
                if probe_delay <= -20.0 {
                    probe_delay = 0.0;
                    if let Ok(me) = g.player() {
                        viper::bone_rig::BoneRig::log_skeleton(&me);
                    }
                }
            }
            if !probed_native {
                probe_delay -= dt;
                if probe_delay <= 0.0 {
                    probed_native = true;
                    if let Ok(me) = g.player() {
                        viper::bone_rig::BoneRig::log_skeleton(&me);
                        if s.prefer_native_mesh {
                            viper::native_mesh::probe_ped(g, &me);
                        }
                    }
                }
            }
            s.tick_vehicle(g);
            s.tick_player_keep(g);
            s.tick_parked(g, dt);
            s.tick_rule_models(g, dt);
            s.tick_entity_swap(g);
            s.tick_swaps(g);
            s.tick_lipsync(g);
            s.npcs.tick(g);
            for note in model_file::take_notes() {
                let _ = g.notify(&note);
            }
            if s.native_dump {
                s.native_dump = false;
                if let Ok(me) = g.player() {
                    viper::native_mesh::dump_host_geometry(&me);
                }
            }
            s.toml_poll_timer -= dt;
            if s.toml_poll_timer <= 0.0 {
                s.toml_poll_timer = 0.5;
                if let Some(bytes) = read_config_toml() {
                    let h = fnv1a_64(&bytes);
                    if h != s.last_toml_hash {
                        s.last_toml_hash = h;
                        if let Ok(text) = core::str::from_utf8(&bytes) {
                            apply_live_toml(&mut s, g, text);
                            if s.first_toml_poll {
                                if let Some(saved) = s.saved.clone() {
                                    let rule = s.saved_config_rule(&saved);
                                    s.rebuild_rules(g, vec![rule], saved.enabled);
                                }
                            }
                        }
                    }
                }
                s.first_toml_poll = false;
            }
            let native_active = if probed_native {
                s.tick_native_mesh(g)
            } else {
                false
            };
            // With the native swap on, the overlay is only the fallback for a swap that failed:
            // drawing it while the swap is still pending (loading) was followed by host GPU
            // losses during loads.
            let native_pending = probed_native && s.native_swap_failed_ped.is_none();
            if !native_active && native_pending {
                if s.using_fallback_renderer {
                    fallback_d3d12::clear();
                }
            } else if !native_active {
                if s.using_fallback_renderer {
                    s.fallback_instances.clear();
                    let mut buf = core::mem::take(&mut s.fallback_instances);
                    s.replacer.collect_instances(g, dt, &mut buf);
                    if !buf.is_empty() {
                        let cam = scene3d::SceneCamera::from_game(g);
                        fallback_d3d12::submit(&cam, &buf);
                    } else {
                        fallback_d3d12::clear();
                    }
                    s.fallback_instances = buf;
                } else {
                    s.replacer.tick(g, dt);
                }
            } else if s.using_fallback_renderer {
                fallback_d3d12::clear();
            }
            s.tick_facial(g, dt);
            s.tick_body(g, dt);
            s.tick_debug_camera(g);
            if s.debug_cam_mode == 0 {
                s.photo.tick(g, dt);
            }
            Ok(Flow::Continue)
        });
        Ok(())
    });

    let st = shared.clone();
    m.on_unload(move |g| {
        draw_spy::uninstall();
        let mut s = st.borrow_mut();
        s.restore_entity_swaps(g);
        s.npcs.restore(g);
        ped_tex::uninstall();
        drawable_guard::uninstall();
        s.debug_cam_mode = 0;
        s.tick_debug_camera(g);
        s.photo.release(g);
        s.restore_native_swap(g);
        s.veh.restore_all();
        if let Some(cam) = s.veh.cam.take() {
            let _ = g.stop_rendering_cameras(0);
            cam.destroy();
        }
        viper::native_vehicle::unsilence(&s.veh.silenced);
        s.veh.silenced.clear();
        for (d, orig) in s.veh.hidden.drain(..) {
            unsafe { core::ptr::write_unaligned((d + 0x80) as *mut [u32; 4], orig) };
        }
        s.replacer.set_enabled(g, false);
        fallback_d3d12::uninstall();
        Ok(())
    });

    m.menu(Key::F8, ReplaceMenu::new(shared.clone()));

    let st = shared.clone();
    m.unbound_action("toggle", move |g| {
        let on = {
            let mut s = st.borrow_mut();
            let next = !s.replacer.is_enabled();
            if !next {
                s.restore_native_swap(g);
                fallback_d3d12::clear();
            }
            s.replacer.set_enabled(g, next);
            next
        };
        g.notify(&TR.t(if on { "notify.on" } else { "notify.off" }))
    });

    let st = shared.clone();
    m.unbound_action("photo", move |g| {
        st.borrow_mut().photo.start_now(g);
        Ok(())
    });

    let st = shared.clone();
    m.unbound_action("restore_all", move |g| {
        let mut s = st.borrow_mut();
        s.restore_native_swap(g);
        s.restore_entity_swaps(g);
        fallback_d3d12::clear();
        s.replacer.set_enabled(g, false);
        g.notify(&TR.t("notify.restored"))
    });

    let st = shared.clone();
    m.unbound_action("everyone_but_jason_mandy", move |g| {
        let mut s = st.borrow_mut();
        s.primary_glb_label.clear();
        let rule = Rule::in_game(
            Target::AllPeds { exclude: vec![JASON] },
            MANDY,
            ForcedClothing::ModelDefault(MANDY),
        );
        s.replacer.set_rules(g, vec![rule]);
        s.replacer.set_enabled(g, true);
        g.notify(&TR.t("notify.everyone_but_jason_mandy"))
    });

    let st = shared.clone();
    m.unbound_action("status", move |g| {
        let s = st.borrow();
        let (from, to, detail) = s.primary_summary();
        viper::dlog!(
            "model-replacement: v={} enabled={} rules={} redirected={} dressed={} glb_instances={} scene3d={} fallback_d3d12={} primary=({} -> {} [{}])",
            MOD_VERSION,
            s.replacer.is_enabled(),
            s.replacer.rules().len(),
            s.replacer.redirected_count(),
            s.replacer.dressed_count(),
            s.replacer.active_mesh_instances(),
            scene3d::is_available(),
            fallback_d3d12::is_installed(),
            from,
            to,
            detail,
        );
        let _ = g.notify(&TR.f("notify.status", &[("target", &from), ("replacement", &to)]));
        Ok(())
    });

    m.unbound_action("probe_native_mesh", |g| {
        let me = g.player()?;
        viper::native_mesh::probe_ped(g, &me);
        g.notify(&TR.t("notify.probe_written"))
    });

    register_character_swap_actions(m, &shared);
}

/// The actions the Character Swap mod had (bindable under `[keys]`), kept for its users.
fn register_character_swap_actions(m: &mut Mod, shared: &Rc<RefCell<FrontendState>>) {
    let st = shared.clone();
    m.unbound_action("copy_nearest", move |g| copy_nearest_npc(g, &st));

    let st = shared.clone();
    m.unbound_action("save_settings", move |g| {
        save_explicitly(g, &st)?;
        g.notify(&TR.t("notify.saved"))
    });

    let st = shared.clone();
    m.unbound_action("clear_saved", move |g| {
        clear_saved_state(g)?;
        st.borrow_mut().saved = None;
        g.notify(&TR.t("notify.saved_cleared"))
    });

    for (name, from, to) in [
        ("swap_jason_mandy", JASON, MANDY),
        ("swap_jason_lucia", JASON, LUCIA),
        ("swap_lucia_jason", LUCIA, JASON),
        ("swap_lucia_mandy", LUCIA, MANDY),
    ] {
        let st = shared.clone();
        m.unbound_action(name, move |g| set_single_rule(g, &st, Target::Model(from), to));
    }

    m.unbound_action("tp_city", |g| {
        // Vice Beach / Ocean Drive strip (high pedestrian density).
        g.set_waypoint(Vec3::new(1600.0, -300.0, 0.0))?;
        g.player()?.teleport_to_waypoint()?;
        g.set_clock(14, 0)?;
        Ok(())
    });

    m.unbound_action("gather_mandys", |g| {
        let me = g.player()?;
        let pos = me.entity().position()?;
        let heading = me.heading()?;
        let mut moved = 0usize;
        // Up to 6 Mandys in a ring 3.2 m around the player, all facing the player.
        for p in g.nearby_peds(120.0)? {
            if moved >= 6 {
                break;
            }
            if p.entity().model().ok() == Some(MANDY) {
                let angle = heading + (moved as f32) * (core::f32::consts::TAU / 6.0);
                let spot = Vec3::new(pos.x - libm_sin(angle) * 3.2, pos.y + libm_cos(angle) * 3.2, pos.z);
                let _ = p.entity().set_position(spot);
                let _ = p.entity().set_heading(angle + core::f32::consts::PI);
                let _ = p.stand_still(Some(30_000));
                moved += 1;
            }
        }
        viper::log!("gather_mandys: placed {moved} Mandy ped(s) in a ring around the player");
        Ok(())
    });

    let st = shared.clone();
    m.unbound_action("spawn_from", move |g| {
        let from = match st.borrow().primary_target() {
            Target::Model(m) => m,
            _ => LUCIA,
        };
        let me = g.player()?;
        let pos = me.ahead(2.5)?;
        let heading = me.heading()? + core::f32::consts::PI;
        let ped = g.spawn_ped(from, pos, heading)?;
        let actual = ped.entity().model()?;
        viper::log!(
            "spawn_from: requested {} ({}) -> spawned {} ({})",
            from,
            model_label(from),
            actual,
            model_label(actual),
        );
        Ok(())
    });

    m.unbound_action("dump_outfit", |g| {
        let me = g.player()?;
        let o = Outfit::of(g, &me)?;
        let items = o.items(g);
        o.release(g);
        viper::log!("dump_outfit: player {:?} has {} item(s)", me.model(), items.len());
        for (i, it) in items.iter().enumerate() {
            viper::log!("  item[{i}]: {:08x}:{:08x}", it.hash, it.variant);
        }
        Ok(())
    });

    let st = shared.clone();
    m.unbound_action("force_outfit_test", move |g| {
        // The player's current outfit minus its first item, or a known outfit hash if the player
        // has at most one item.
        let me = g.player()?;
        let o = Outfit::of(g, &me)?;
        let mut items = o.items(g);
        o.release(g);
        let clothing = if items.len() > 1 {
            let removed = items.remove(0);
            viper::log!(
                "force_outfit_test: forcing {} items (removed {:08x}:{:08x})",
                items.len(),
                removed.hash,
                removed.variant
            );
            ForcedClothing::Items(items)
        } else {
            viper::log!("force_outfit_test: forcing outfit hash 0xd83caffb");
            ForcedClothing::OutfitHash(Item { hash: 0xD83C_AFFB, variant: DEFAULT_VARIANT })
        };
        force_clothing(&st, g, clothing);
        Ok(())
    });

    let st = shared.clone();
    m.unbound_action("force_outfit_hash", move |g| {
        force_clothing(&st, g, ForcedClothing::Items(jason_preset_items()));
        Ok(())
    });

    let st = shared.clone();
    m.unbound_action("force_female_outfit", move |g| {
        force_clothing(&st, g, ForcedClothing::Items(female_preset_items()));
        Ok(())
    });

    let st = shared.clone();
    m.unbound_action("force_mandy_default", move |g| {
        force_clothing(&st, g, ForcedClothing::ModelDefault(MANDY));
        Ok(())
    });

    for (name, hash) in [
        ("force_mandy_efe7", 0xEFE7_506Bu32),
        ("force_mandy_ed9e", 0xED9E_CA8Eu32),
        ("force_mandy_a63d", 0xA63D_B1FAu32),
    ] {
        let st = shared.clone();
        m.unbound_action(name, move |g| {
            force_clothing(&st, g, ForcedClothing::ModelAsset(MANDY, hash));
            Ok(())
        });
    }

    let st = shared.clone();
    m.unbound_action("clear_clothing", move |g| {
        force_clothing(&st, g, ForcedClothing::None);
        g.notify(&TR.t("notify.clothing_cleared"))
    });
}

// =================================================================================================
// Character swap: saved swap, copy the nearest NPC, Appearance Menu presets
// =================================================================================================

impl FrontendState {
    /// The Appearance Menu preset the primary rule is, if it still is exactly one: the path.
    fn current_preset(&self) -> Option<&str> {
        if !self.replacer.is_enabled() {
            return None;
        }
        let (path, model, items) = self.preset_used.as_ref()?;
        let Some(Replacement::InGame { model: m, clothing }) = self.replacer.rules().first().map(|r| &r.replacement) else {
            return None;
        };
        let same = match clothing {
            ForcedClothing::Items(x) => same_pieces(x, items),
            ForcedClothing::ModelDefault(d) => items.is_empty() && d == model,
            _ => false,
        };
        (m == model && same).then_some(path.as_str())
    }

    /// A saved rule made from a preset (after a restart): finds which preset it is.
    fn find_preset_used(&mut self, g: &Game<'_>) {
        if self.current_preset().is_some() {
            return;
        }
        let Some(Replacement::InGame { model, clothing: ForcedClothing::Items(x) }) =
            self.replacer.rules().first().map(|r| r.replacement.clone())
        else {
            return;
        };
        let found = list_am_presets(g)
            .into_iter()
            .find(|p| (p.model == model.hash() || p.model == 0) && same_pieces(&p.items, &x));
        if let Some(p) = found {
            self.preset_used = Some((p.path, model, p.items));
        }
    }

    /// What a newly picked in-game character wears. An Appearance Menu preset's pieces belong to
    /// that preset (its character and look): another character picked after it (even after Restore
    /// all) wears its own clothes, not the preset's. Only clothes picked on their own (the clothing
    /// page) stay on across a character change.
    fn clothing_for_new_model(&mut self, model: Model) -> ForcedClothing {
        let now = self.primary_clothing();
        let from_preset = self
            .preset_used
            .as_ref()
            .is_some_and(|(_, _, items)| matches!(&now, ForcedClothing::Items(x) if same_pieces(x, items)));
        if from_preset {
            self.preset_used = None;
        }
        match now {
            ForcedClothing::ModelDefault(_) => ForcedClothing::ModelDefault(model),
            _ if from_preset => ForcedClothing::ModelDefault(model),
            other => other,
        }
    }

    /// The in-game model the primary rule replaces with (`None` for a `.glb` / `.vrm` mesh).
    fn primary_in_game_model(&self) -> Option<Model> {
        match self.replacer.rules().first().map(|r| &r.replacement) {
            Some(Replacement::InGame { model, .. }) => Some(*model),
            _ => None,
        }
    }

    /// Makes `rule` the only rule and turns replacement on.
    fn set_primary(&mut self, g: &Game<'_>, rule: Rule) {
        if rule.replacement.is_in_game() {
            self.restore_native_swap(g);
            fallback_d3d12::clear();
            self.primary_glb_label.clear();
        }
        self.replacer.set_rules(g, vec![rule]);
        self.replacer.set_enabled(g, true);
    }

    /// Forces `clothing` on the primary rule (an in-game model rule; a mesh rule has no clothes).
    fn set_primary_clothing(&mut self, g: &Game<'_>, clothing: ForcedClothing) {
        if let Some(rule) = self.replacer.rules_mut().first_mut() {
            if let Replacement::InGame { clothing: ref mut c, .. } = rule.replacement {
                *c = clothing;
            }
        }
        self.replacer.bump_clothing();
        if self.replacer.is_enabled() {
            self.replacer.tick(g, 0.11);
        }
    }

    /// Replaces the config rules, loads their meshes again and applies them.
    fn rebuild_rules(&mut self, g: &Game<'_>, rules: Vec<ConfigRule>, enabled: bool) {
        self.restore_native_swap(g);
        fallback_d3d12::clear();
        self.config_rules = rules;
        self.primary_glb_label.clear();
        // Reuse the slot range: a reload registers every mesh (and skeleton rig segment) again.
        self.replacer.reset_mesh_slots();
        self.fallback_loaded.clear();
        self.fallback_next_slot = 1;
        self.using_fallback_renderer = false;
        let runtime_rules = self.build_runtime_rules();
        self.replacer.set_rules(g, runtime_rules);
        self.replacer.set_enabled(g, enabled);
    }

    /// The rule a saved swap describes (missing parts default to the current primary rule).
    fn saved_config_rule(&self, saved: &SavedSwap) -> ConfigRule {
        let target = saved
            .from
            .as_deref()
            .and_then(deserialize_target)
            .map(both_leads)
            .unwrap_or_else(|| self.primary_target());
        let to_raw = saved.to.as_deref().unwrap_or("mandy");
        if let Some(paths) = parse_glb_target(to_raw) {
            return ConfigRule::ExternalGlb { target, paths, opts: self.glb_opts.clone() };
        }
        let model = parse_model_token(to_raw).unwrap_or(MANDY);
        let val = saved.clothing_val.as_deref();
        let clothing = match saved.clothing_kind.as_deref() {
            Some("none") => ForcedClothing::None,
            Some("model_asset") => val
                .and_then(parse_hex_or_dec_u64)
                .map(|h| ForcedClothing::ModelAsset(model, h as u32))
                .unwrap_or(ForcedClothing::ModelDefault(model)),
            Some("outfit_hash") => val
                .and_then(parse_item_token)
                .map(ForcedClothing::OutfitHash)
                .unwrap_or(ForcedClothing::None),
            Some("items") => {
                let items = val.map(parse_items_list).unwrap_or_default();
                if items.is_empty() {
                    ForcedClothing::None
                } else {
                    ForcedClothing::Items(items)
                }
            }
            _ => ForcedClothing::ModelDefault(model),
        };
        ConfigRule::InGame { target, model, clothing }
    }
}

/// How long a character changed in place wears its model's own outfit before the forced clothes.
const ENTITY_DRESS_MS: u64 = 1_500;

impl FrontendState {
    /// Changes the picked character (a [`Target::Entity`] rule with an in-game model) in place: a
    /// redirect only changes the characters the game makes from then on, so the one standing there
    /// is replaced by a new character of the model at its spot, which then wears the forced
    /// clothes. The rule follows the new character, so picking another model changes it again.
    fn tick_entity_swap(&mut self, g: &Game<'_>) {
        self.swap_timer = self.swap_timer.saturating_sub(1);
        if self.swap_timer > 0 || !self.replacer.is_enabled() {
            return;
        }
        self.swap_timer = 6;
        let Some(Rule { target: Target::Entity(h), replacement: Replacement::InGame { model: to, clothing } }) =
            self.replacer.rules().first()
        else {
            self.entity_dress = None;
            return;
        };
        let (h, to, clothing) = (*h, *to, clothing.clone());
        let Some(old) = g.ped_from_handle(h) else { return };
        if old.model().ok() == Some(to) {
            // Dressed once its own outfit is on (a new character), or at once when only the
            // clothes changed (e.g. a preset of the model it already is).
            let due = match self.entity_dress {
                Some((dh, at)) if dh == h => g.now_ms() >= at,
                _ => true,
            };
            let dressable = matches!(clothing, ForcedClothing::Items(_) | ForcedClothing::OutfitHash(_));
            if due && dressable && self.entity_dressed.as_ref() != Some(&(h, clothing.clone())) {
                self.entity_dress = None;
                dress_ped(g, &old, &clothing);
                self.entity_dressed = Some((h, clothing));
            }
            return;
        }
        if self.swap_failed == Some((h, to)) {
            return;
        }
        let fail = |s: &mut Self, why: &str, shown: &str| {
            s.swap_failed = Some((h, to));
            viper::log!("model-replacement: picked character not changed: {why}");
            let _ = g.notify(&TR.f("notify.cant_change", &[("reason", shown)]));
        };
        if g.player().ok().and_then(|p| p.entity().handle().ok()) == Some(h) {
            return fail(self, "it's you (use Current player model as the target)", &TR.t("reason.is_player"));
        }
        if old.vehicle().ok().flatten().is_some() {
            return fail(self, "they're in a vehicle; pick them again once they're on foot", &TR.t("reason.in_vehicle"));
        }
        let (Ok(pos), Ok(heading)) = (old.position(), old.heading()) else { return };
        // The task tree is changed between the world update's jobs only.
        if viper_rt::engine::gun::world_busy() {
            return;
        }
        // What the original is doing (a script's dance clip, an activity spot, a wait, a walk):
        // the new character gets a copy of the same tasks.
        let was = activity::Activity::of(&old);
        let still = old.entity().speed().is_ok_and(|v| v < STILL_SPEED);
        let new = match g.spawn_ped(to, pos, heading) {
            Ok(p) => p,
            Err(Error::ModelStreaming) => return,
            Err(e) => return fail(self, &format!("{e}"), &e.localized()),
        };
        let Ok(new_h) = new.entity().handle() else {
            let _ = new.entity().delete();
            return fail(self, "the new character has no handle", &TR.t("reason.no_handle"));
        };
        let roots = activity::roots(&old);
        // Copied before the original goes: its tasks go with it.
        let copied = activity::copy(&old, &new);
        // Changing a character this mod put there already (another model picked): the record
        // keeps the first original.
        let prior = self.swaps.iter().position(|w| w.replacement == h);
        let old_h = old.entity().handle().ok();
        let mut kept = false;
        let mut mirror = false;
        if let Err(e) = old.entity().delete() {
            // The game keeps a character it still needs (a script's, e.g. a club's dancer, or
            // one at an activity spot next to you): hide it. A script-held one is left to its
            // script (the new character follows it); any other walks off so it lets go of its
            // spot, and is removed once the game lets us.
            kept = true;
            mirror = was.has_script_task();
            viper::log!(
                "model-replacement: original character hidden until it can be removed ({e}){}",
                if mirror { "; a script holds it: left in place, the new character copies it" } else { "" }
            );
            let _ = old.set_alpha(0);
            if !mirror {
                let _ = old.wander();
            }
        }
        let done = match &copied {
            Ok(given) => format!("copied {given:?}"),
            Err(e) => {
                // No copy (an unknown game build, a full task pool): the old way. Never walk a
                // character off what it was doing.
                let resumed = (was.is_activity() || still) && use_nearest_activity(g, &new, pos);
                if !resumed {
                    if was.is_activity() || still {
                        let _ = new.stand_still(None);
                    } else {
                        let _ = new.wander();
                    }
                }
                format!("not copied ({e}), back to the spot {resumed}")
            }
        };
        let check_at = Some(g.now_ms() + ACTIVITY_CHECK_MS);
        let given = copied.clone().unwrap_or_default();
        match prior {
            Some(i) => {
                let w = &mut self.swaps[i];
                w.replacement = new_h;
                w.check_at = check_at;
                w.given = given;
                w.idle_given = lipsync::IdleGiven::default();
                if !w.kept {
                    w.was = was.clone();
                    w.still = still;
                }
            }
            None => {
                if let Some(oh) = old_h {
                    self.swaps.push(InPlaceSwap {
                        original: oh,
                        kept,
                        mirror,
                        remove_until: g.now_ms() + LEFTOVER_MS,
                        replacement: new_h,
                        was: was.clone(),
                        given,
                        roots,
                        check_at,
                        still,
                        idle_given: lipsync::IdleGiven::default(),
                    });
                }
            }
        }
        if let Some(rule) = self.replacer.rules_mut().first_mut() {
            rule.target = Target::Entity(new_h);
        }
        self.entity_dress = Some((new_h, g.now_ms() + ENTITY_DRESS_MS));
        viper::log!(
            "model-replacement: picked character changed in place -> {} (doing {}, still {still}, activity {}, kept {kept}): {done}",
            model_label(to),
            was.describe(),
            was.is_activity()
        );
    }

    /// Keeps every change in place as it should be: a kept original hidden (and a script-held
    /// one copied: its next task and place), the copy checked, and a replacement whose original
    /// the game removed (you left) removed with it.
    fn tick_swaps(&mut self, g: &Game<'_>) {
        if self.swaps.is_empty() {
            return;
        }
        let now = g.now_ms();
        if now < self.swaps_next {
            return;
        }
        self.swaps_next = now + SWAPS_TICK_MS;
        if viper_rt::engine::gun::world_busy() {
            return;
        }
        let me = g.player().ok().and_then(|p| p.position().ok());
        self.swaps.retain_mut(|w| {
            let Some(repl) = g.ped_from_handle(w.replacement) else {
                // The new character is gone (killed and cleaned up): show the original again.
                if w.kept {
                    if let Some(o) = g.ped_from_handle(w.original) {
                        let _ = o.reset_alpha();
                    }
                }
                viper::log!("model-replacement: changed character gone; record dropped");
                return false;
            };
            if w.kept {
                match g.ped_from_handle(w.original) {
                    None => {
                        // The game removed the original (you went away, its script ended): the
                        // one standing in for it goes too, so no one is left over.
                        viper::log!("model-replacement: the game removed the original; its replacement removed too");
                        let _ = repl.entity().delete();
                        return false;
                    }
                    Some(o) => {
                        if o.entity().alpha().ok() != Some(0) {
                            let _ = o.set_alpha(0);
                        }
                        if w.mirror {
                            let r = activity::roots(&o);
                            if r[3..] != w.roots[3..] {
                                // Its script gave it something else (another dance, another
                                // spot): the same for the new character, at its place.
                                if let (Ok(op), Ok(rp)) = (o.position(), repl.position()) {
                                    if op.distance(rp) > MIRROR_MOVE_M {
                                        let _ = repl.entity().set_position(op);
                                        if let Ok(hd) = o.heading() {
                                            let _ = repl.entity().set_heading(hd);
                                        }
                                    }
                                }
                                match activity::copy(&o, &repl) {
                                    Ok(given) => {
                                        w.roots = r;
                                        w.was = activity::Activity::of(&o);
                                        w.given = given.clone();
                                        viper::log!("model-replacement: the original's script changed its task: copied again {given:?}");
                                    }
                                    Err("busy") => {}
                                    Err(e) => {
                                        w.roots = r;
                                        viper::log!("model-replacement: the original's script changed its task: not copied ({e})");
                                    }
                                }
                            }
                        } else if now < w.remove_until && o.entity().delete().is_ok() {
                            viper::log!("model-replacement: hidden original character removed");
                            w.kept = false;
                        }
                    }
                }
            } else if let (Some(at), Ok(rp)) = (me, repl.position()) {
                // The original is gone for good: once you are far away, where the game would have
                // removed it, its stand-in goes too (no one left over when you come back).
                if at.distance(rp) > STANDIN_FAR_M {
                    viper::log!("model-replacement: you left; the changed character removed");
                    let _ = repl.entity().delete();
                    return false;
                }
            }
            if let Some(at) = w.check_at {
                if now >= at {
                    w.check_at = None;
                    let has = activity::Activity::of(&repl);
                    let ok = !w.given.is_empty() && w.given.iter().all(|gv| has.root_types().contains(gv));
                    viper::log!(
                        "model-replacement: changed character doing {} (original: {}, given {:?}), same: {ok}, clip shared: {}",
                        has.describe(),
                        w.was.describe(),
                        w.given,
                        w.kept && w.mirror && g.ped_from_handle(w.original).is_some_and(|o| {
                            let c = activity::clip_ref(&o);
                            c != 0 && c == activity::clip_ref(&repl)
                        })
                    );
                    if !ok && (w.was.is_activity() || w.still) && !has.is_activity() {
                        // Never walk off: stay where the original was.
                        let _ = repl.stand_still(None);
                    }
                }
            }
            true
        });
    }

    /// A hidden original's lines move its stand-in's face ([`lipsync`]); every frame, between
    /// world updates.
    fn tick_lipsync(&mut self, g: &Game<'_>) {
        #[cfg(feature = "selftest")]
        if g.now_ms() < self.talk_scan.0 && !viper_rt::engine::gun::world_busy() {
            let me = g.player().ok().and_then(|p| p.position().ok());
            for p in g.peds() {
                let a = p.entity().address();
                let near = match (me, p.position().ok()) {
                    (Some(m), Some(q)) => m.distance(q) < 25.0,
                    _ => false,
                };
                if !near {
                    continue;
                }
                if let Some((snd, mark, fl)) = lipsync::speech_of(a) {
                    let seen = self.talk_scan.1.iter().any(|&(x, y)| x == a && y == snd);
                    if snd != 0 && !seen {
                        self.talk_scan.1.push((a, snd));
                        viper::log!("selftest: speaks {:#x} sound {:#x} mark {:#x} flags {:#x} alpha {:?}", a, snd, mark, fl, p.entity().alpha().ok());
                    }
                }
            }
        }
        if self.swaps.iter().all(|w| !w.kept) || viper_rt::engine::gun::world_busy() {
            return;
        }
        let now = g.now_ms();
        for w in self.swaps.iter_mut().filter(|w| w.kept) {
            let (Some(o), Some(r)) = (g.ped_from_handle(w.original), g.ped_from_handle(w.replacement)) else {
                continue;
            };
            let idle = lipsync::follow_idle(o.entity().address(), r.entity().address(), w.idle_given, now);
            if idle.clip != w.idle_given.clip {
                if w.idle_given.clip == 0 {
                    viper::log!("model-replacement: the hidden original's face between lines plays on the stand-in");
                }
                viper::dlog!("model-replacement: stand-in idle face clip {:#x}", idle.clip);
            }
            w.idle_given = idle;
            #[cfg(feature = "selftest")]
            {
                let st = (lipsync::idle_state(o.entity().address()), lipsync::idle_state(r.entity().address()));
                static LAST_IDLE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
                let key = st.0.unwrap_or(1) ^ st.1.unwrap_or(1).rotate_left(29);
                if LAST_IDLE.swap(key, core::sync::atomic::Ordering::Relaxed) != key {
                    viper::log!("selftest: idle face {:#x}/{:#x}: {:x?}", o.entity().address(), r.entity().address(), st);
                }
            }
            #[cfg(feature = "selftest")]
            {
                let p = lipsync::probe(o.entity().address(), r.entity().address());
                static LAST: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
                let key = p.map_or(1, |(a, b, c, d, e, f, h)| a ^ d.rotate_left(17) ^ (b as usize) << 56 ^ (c as usize) << 48 ^ (e as usize) << 40 ^ f.rotate_left(5) ^ h.rotate_left(29));
                if LAST.swap(key, core::sync::atomic::Ordering::Relaxed) != key {
                    viper::log!("selftest: lipsync {:#x}/{:#x}: {:x?}", o.entity().address(), r.entity().address(), p);
                }
            }
            if lipsync::follow(o.entity().address(), r.entity().address()) == lipsync::Follow::Started {
                viper::log!(
                    "model-replacement: the hidden original speaks: its line moves the stand-in's face (talking: {})",
                    lipsync::talking(r.entity().address())
                );
            }
        }
    }

    /// Restore all: every character changed in place is put back. The new character is removed;
    /// an original the game kept is shown again, back where the new one stood and doing what it
    /// does (one removed for good is left to the game, which fills the place again).
    fn restore_entity_swaps(&mut self, g: &Game<'_>) -> usize {
        let mut n = 0;
        for w in self.swaps.drain(..) {
            let repl = g.ped_from_handle(w.replacement);
            if w.kept {
                if let Some(o) = g.ped_from_handle(w.original) {
                    let _ = o.reset_alpha();
                    if let (false, Some(r)) = (w.mirror, repl.as_ref()) {
                        if let (Ok(rp), Ok(rh)) = (r.position(), r.heading()) {
                            let _ = o.entity().set_position(rp);
                            let _ = o.entity().set_heading(rh);
                        }
                        // Off the walk-off it was given, back to what it was doing.
                        activity::clear_script_task(&o);
                        let _ = activity::copy(r, &o);
                    }
                }
            }
            if let Some(r) = repl {
                let _ = r.entity().delete();
            }
            // The rule's target was the new character (gone now): it is the original again, so
            // Apply after Restore all changes that character, not no one.
            if w.kept {
                if let Some(rule) = self.replacer.rules_mut().first_mut() {
                    if rule.target == Target::Entity(w.replacement) {
                        rule.target = Target::Entity(w.original);
                    }
                }
            }
            n += 1;
        }
        self.entity_dress = None;
        self.entity_dressed = None;
        self.swap_failed = None;
        if n > 0 {
            viper::log!("model-replacement: restore: {n} character(s) changed in place put back");
        }
        n
    }

    /// A kept original this mod hid (not listed as a character to pick).
    fn is_hidden_original(&self, h: ScriptHandle) -> bool {
        self.swaps.iter().any(|w| w.kept && w.original == h)
    }
}

/// How long to keep trying to remove a hidden original (ms).
const LEFTOVER_MS: u64 = 120_000;
/// Speed (m/s) under which a character counts as standing still.
const STILL_SPEED: f32 = 0.3;
/// How far (m) from where the character stood its activity spot may be.
const ACTIVITY_RADIUS: f32 = 2.0;
/// How long after the change to check that the character took up the copied tasks.
const ACTIVITY_CHECK_MS: u64 = 3_000;
/// How often the changes in place are looked after (ms).
const SWAPS_TICK_MS: u64 = 250;
/// How far (m) from you a changed character whose original is gone is removed.
const STANDIN_FAR_M: f32 = 200.0;
/// How far (m) a script-held original may move before the new character is put at its place.
const MIRROR_MOVE_M: f32 = 1.5;
/// The game's "use the nearest scenario point to a coordinate" command (walks there, no warp):
/// `(Handle ped, Vec3 at, f32 radius, i32 ms (0: stay), bool, bool, bool)`. Its handler builds
/// task type 115 (use a point near a coordinate) and gives it as script task 191.
const USE_NEAREST_SCENARIO: u64 = 0x818F_D74C_6025_E4C2;

/// Sends `ped` to the activity spot (scenario point) nearest `at`, as the game's own scripts do.
/// False if the game has no such command.
fn use_nearest_activity(g: &Game<'_>, ped: &Ped<'_>, at: Vec3) -> bool {
    let Ok(h) = ped.entity().handle() else { return false };
    let mut a = viper_rt::command::Args::new();
    a.handle(h).vec3(at).f32(ACTIVITY_RADIUS).i32(0).bool(false).bool(false).bool(false);
    // SAFETY: the argument layout its handler reads (slots 0-8, see USE_NEAREST_SCENARIO); it
    // only gives the ped a task.
    unsafe { g.call_by_hash(USE_NEAREST_SCENARIO, &a, 0) }.is_some()
}

/// Gives one character the body `shape` (or, with `reset`, takes the body-shape pieces off): it
/// keeps what it wears and swaps only the muscle and weight pieces. The game dresses the
/// character over the next frames; `busy` is true until that is done.
fn apply_body_shape(g: &Game<'_>, ped: &Ped<'_>, shape: body_shape::Shape, reset: bool, busy: Rc<core::cell::Cell<bool>>) {
    let Ok(now) = Outfit::of(g, ped) else { return };
    let current = now.items(g);
    now.release(g);
    // Which pieces this character accepts (they only fit some rigs): try each on an empty outfit.
    let Ok(scratch) = Outfit::new(g) else { return };
    let planned = body_shape::plan(&current, shape, reset, |hash| {
        for variant in body_shape::VARIANTS {
            let item = Item { hash, variant };
            if scratch.add(g, item).is_ok() {
                let _ = scratch.remove(g, hash);
                return Some(item);
            }
        }
        None
    });
    scratch.release(g);
    let Some(items) = planned else {
        viper::log!("model-replacement: body shape: nothing to change (or no piece fits this character)");
        return;
    };
    let Ok(outfit) = Outfit::new(g) else { return };
    let added = items.iter().filter(|&&i| outfit.add(g, i).is_ok()).count();
    if added == 0 {
        outfit.release(g);
        return;
    }
    busy.set(true);
    let flag = busy.clone();
    let res = outfit.apply(g, ped, move |g, r| {
        outfit.release(g);
        flag.set(false);
        match r {
            Ok(()) => viper::log!("model-replacement: body shape applied ({added} pieces)"),
            Err(e) => viper::log!("model-replacement: body shape failed: {e}"),
        }
        Ok(())
    });
    if let Err(e) = res {
        outfit.release(g);
        busy.set(false);
        viper::log!("model-replacement: body shape failed: {e}");
    }
}

/// Dresses one character in forced clothes (items or an outfit); a model's own outfit is already on.
fn dress_ped(g: &Game<'_>, ped: &Ped<'_>, clothing: &ForcedClothing) {
    let items: Vec<Item> = match clothing {
        ForcedClothing::Items(v) => v.clone(),
        ForcedClothing::OutfitHash(i) => vec![*i],
        _ => return,
    };
    let Ok(outfit) = Outfit::new(g) else { return };
    let added = items.iter().filter(|&&i| outfit.add(g, i).is_ok()).count();
    if added == 0 {
        outfit.release(g);
        viper::log!("model-replacement: none of the {} pieces fit the picked character", items.len());
        return;
    }
    let res = outfit.apply(g, ped, move |g, r| {
        outfit.release(g);
        match r {
            Ok(()) => viper::log!("model-replacement: picked character dressed ({added} pieces)"),
            Err(e) => viper::log!("model-replacement: dressing the picked character failed: {e}"),
        }
        Ok(())
    });
    if let Err(e) = res {
        outfit.release(g);
        viper::log!("model-replacement: dressing the picked character failed: {e}");
    }
}

const SAVED_KEYS: &[&str] = &[
    "swap.saved",
    "swap.source",
    "swap.enabled",
    "swap.from",
    "swap.to",
    "swap.clothing_kind",
    "swap.clothing_val",
];

/// This mod's saved swap, or (when it has none) the one the Character Swap mod saved.
fn read_saved_swap(g: &Game<'_>) -> Option<SavedSwap> {
    let store = g.store();
    match saved::saved_origin(store.get_bool("swap.saved")) {
        saved::SavedOrigin::Ours => return Some(read_own_saved_swap(g)),
        saved::SavedOrigin::Nothing => return None,
        saved::SavedOrigin::CharacterSwap => {}
    }
    let text = g.read_other_mod_text(LEGACY_PACKAGE, viper::storage::STORE_FILE).ok()?;
    let saved = parse_legacy_store(&text)?;
    viper::log!("model-replacement: using the swap saved by Character Swap");
    Some(saved)
}

/// The rule in this mod's store (whether or not `swap.saved` is set).
fn read_own_saved_swap(g: &Game<'_>) -> SavedSwap {
    let store = g.store();
    SavedSwap {
        enabled: store.get_bool("swap.enabled").unwrap_or(true),
        from: store.get("swap.from"),
        to: store.get("swap.to"),
        clothing_kind: store.get("swap.clothing_kind"),
        clothing_val: store.get("swap.clothing_val"),
        source: store.get(saved::SOURCE_KEY),
    }
}

/// Once per install: forgets a rule that 0.3.3 to 0.3.6 saved by themselves when an Appearance
/// Menu preset was picked (it put the preset on every character at each start). Rules saved with
/// Save settings or Copy nearest NPC record who saved them and are kept.
fn migrate_saved(g: &Game<'_>) -> bool {
    let store = g.store();
    if store.get(saved::MIGRATED_KEY).is_some() {
        return false;
    }
    let mut dropped = false;
    if store.get_bool("swap.saved") == Some(true) {
        let swap = read_own_saved_swap(g);
        let presets: Vec<(u64, Vec<(u32, u32)>)> = list_am_presets(g)
            .into_iter()
            .map(|p| (p.model, p.items.iter().map(|i| (i.hash, i.variant)).collect()))
            .collect();
        if saved::is_preset_autosave(&swap, &presets) {
            viper::log!(
                "model-replacement: dropped a rule an older version saved by itself (from={:?} to={:?})",
                swap.from,
                swap.to
            );
            let _ = clear_saved_state(g);
            dropped = true;
        }
    }
    let _ = store.set(saved::MIGRATED_KEY, MOD_VERSION);
    let _ = store.save();
    dropped
}

/// Character Swap's `store.txt` (`key<TAB>value` lines): its saved swap, if it saved one.
fn parse_legacy_store(text: &str) -> Option<SavedSwap> {
    let get = |key: &str| {
        text.lines()
            .filter_map(|l| l.trim_end_matches('\r').split_once('\t'))
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| String::from(v))
            .last()
    };
    let truthy = |v: Option<String>| v.map(|v| matches!(v.trim(), "true" | "1" | "yes" | "on"));
    if truthy(get("swap.saved")) != Some(true) {
        return None;
    }
    Some(SavedSwap {
        enabled: truthy(get("swap.enabled")).unwrap_or(true),
        from: get("swap.from"),
        to: get("swap.to"),
        clothing_kind: get("swap.clothing_kind"),
        clothing_val: get("swap.clothing_val"),
        source: None,
    })
}

/// Saves the primary rule (target, replacement and forced clothing) to load on startup. `source`
/// says who saved it ("save", "copy_nearest"); only those two ever save.
fn save_saved_state(g: &Game<'_>, s: &FrontendState, source: &str) -> Result<()> {
    let Some(rule) = s.replacer.rules().first() else {
        return Err(Error::InvalidArgument("no replacement rule to save"));
    };
    let Some(from) = serialize_target(&rule.target) else {
        return Err(Error::InvalidArgument("a single entity can't be saved as a target"));
    };
    let store = g.store();
    match &rule.replacement {
        Replacement::InGame { model, clothing } => {
            store.set("swap.to", format!("0x{:016X}", model.hash()))?;
            let (kind, val) = match clothing {
                ForcedClothing::None => ("none", None),
                ForcedClothing::ModelDefault(_) => ("model_default", None),
                ForcedClothing::ModelAsset(_, h) => ("model_asset", Some(format!("0x{h:08X}"))),
                ForcedClothing::OutfitHash(i) => {
                    ("outfit_hash", Some(format!("0x{:08X}:0x{:08X}", i.hash, i.variant)))
                }
                ForcedClothing::Items(items) => {
                    let parts: Vec<String> =
                        items.iter().map(|i| format!("0x{:08X}:0x{:08X}", i.hash, i.variant)).collect();
                    ("items", Some(parts.join(",")))
                }
            };
            store.set("swap.clothing_kind", kind)?;
            match val {
                Some(v) => store.set("swap.clothing_val", v)?,
                None => {
                    store.remove("swap.clothing_val");
                }
            }
        }
        _ if !s.primary_glb_label.is_empty() => {
            store.set("swap.to", format!("glb:{}", s.primary_glb_label))?;
            store.remove("swap.clothing_kind");
            store.remove("swap.clothing_val");
        }
        _ => return Err(Error::InvalidArgument("this mesh replacement has no file name to save")),
    }
    store.set("swap.from", from)?;
    store.set("swap.enabled", s.replacer.is_enabled())?;
    store.set(saved::SOURCE_KEY, source)?;
    store.set("swap.saved", true)?;
    store.save()
}

/// Forgets the saved rule. `swap.saved` stays, as `false`, so Character Swap's old save isn't
/// picked up instead.
fn clear_saved_state(g: &Game<'_>) -> Result<()> {
    let store = g.store();
    for k in SAVED_KEYS {
        store.remove(k);
    }
    store.set("swap.saved", false)?;
    store.save()
}

/// `one:0x..`, `all:0x..,0x..` (every ped except those), `vehicles:..`, `models:..`; `None` for a
/// single entity (its handle means nothing after a restart).
fn serialize_target(t: &Target) -> Option<String> {
    let list = |v: &[Model]| {
        let parts: Vec<String> = v.iter().map(|m| format!("0x{:016X}", m.hash())).collect();
        parts.join(",")
    };
    match t {
        Target::Model(m) => Some(format!("one:0x{:016X}", m.hash())),
        Target::Models(v) => Some(format!("models:{}", list(v))),
        Target::AllPeds { exclude } => Some(format!("all:{}", list(exclude))),
        Target::AllVehicles { exclude } => Some(format!("vehicles:{}", list(exclude))),
        Target::Entity(_) => None,
    }
}

/// A saved rule for Jason or for Lucia is loaded for both: the game starts a save as one or the
/// other, and the rule should take hold whichever the player is.
fn both_leads(t: Target) -> Target {
    match t {
        Target::Model(m) if m == JASON || m == LUCIA => Target::Models(vec![JASON, LUCIA]),
        other => other,
    }
}

fn deserialize_target(s: &str) -> Option<Target> {
    let list = |rest: &str| -> Vec<Model> {
        rest.split(',').filter_map(|p| parse_model_token(p.trim())).collect()
    };
    let s = s.trim();
    if let Some(rest) = s.strip_prefix("one:") {
        parse_model_token(rest.trim()).map(Target::Model)
    } else if let Some(rest) = s.strip_prefix("models:") {
        Some(Target::Models(list(rest)))
    } else if let Some(rest) = s.strip_prefix("all:") {
        Some(Target::AllPeds { exclude: list(rest) })
    } else if let Some(rest) = s.strip_prefix("vehicles:") {
        Some(Target::AllVehicles { exclude: list(rest) })
    } else {
        parse_target_token(s)
    }
}

/// Makes the player (and everyone of the player's character) the nearest NPC: its model wearing
/// its exact clothes. Saved to load on startup.
fn copy_nearest_npc(g: &Game<'_>, st: &Rc<RefCell<FrontendState>>) -> Result<()> {
    let me = g.player()?;
    let my_handle = me.entity().handle().ok();
    let my_pos = me.position()?;
    let mut best: Option<(f32, Ped<'_>)> = None;
    for p in g.nearby_peds(30.0)? {
        if my_handle.is_some() && p.entity().handle().ok() == my_handle {
            continue;
        }
        let Ok(pos) = p.position() else { continue };
        let d2 = (pos - my_pos).length();
        if best.as_ref().is_none_or(|(bd, _)| d2 < *bd) {
            best = Some((d2, p));
        }
    }
    let Some((_, nearest)) = best else {
        return g.notify(&TR.t("notify.no_nearby_npc"));
    };
    let target_model = nearest.entity().model()?;
    let items = Outfit::of(g, &nearest)
        .map(|o| {
            let items = o.items(g);
            o.release(g);
            items
        })
        .unwrap_or_default();
    let item_count = items.len();
    let my_model = me.model().unwrap_or(LUCIA);
    let mut s = st.borrow_mut();
    let source = match s.primary_target() {
        Target::Model(m) if m == JASON || m == LUCIA => m,
        _ if my_model == JASON => JASON,
        _ => LUCIA,
    };
    let clothing = if items.is_empty() {
        ForcedClothing::ModelDefault(target_model)
    } else {
        ForcedClothing::Items(items)
    };
    s.set_primary(g, Rule::in_game(Target::Model(source), target_model, clothing));
    let saved = save_saved_state(g, &s, "copy_nearest");
    drop(s);
    if let Err(e) = saved {
        viper::log!("model-replacement: saving the copied NPC failed: {e}");
    }
    let what = if item_count > 0 {
        TR.n("notify.copied_items", cnt(item_count), &[])
    } else {
        TR.t("notify.copied_default_outfit")
    };
    g.notify(&TR.f("notify.copied_nearest", &[("model", &model_label(target_model)), ("outfit", &what)]))
}

/// Replaces `from` with `to` (keeping the kind of forced clothing) and turns replacement on.
fn set_single_rule(g: &Game<'_>, st: &Rc<RefCell<FrontendState>>, from: Target, to: Model) -> Result<()> {
    let label = target_label(&from);
    {
        let mut s = st.borrow_mut();
        let clothing = match s.primary_clothing() {
            ForcedClothing::None if s.primary_in_game_model().is_some() => ForcedClothing::None,
            ForcedClothing::Items(v) => ForcedClothing::Items(v),
            ForcedClothing::OutfitHash(i) => ForcedClothing::OutfitHash(i),
            _ => ForcedClothing::ModelDefault(to),
        };
        s.set_primary(g, Rule::in_game(from, to, clothing));
    }
    viper::log!("model-replacement: {label} -> {}", model_label(to));
    g.notify(&TR.f("notify.swap", &[("target", &label), ("model", &model_label(to))]))
}

/// Forces `clothing` on the primary rule and re-dresses at once.
fn force_clothing(st: &Rc<RefCell<FrontendState>>, g: &Game<'_>, clothing: ForcedClothing) {
    st.borrow_mut().set_primary_clothing(g, clothing);
}

/// The Appearance Menu mod's package (its folder under `mods\`) and its presets folder.
const AM_PACKAGE: &str = "viper_appearance_menu";
const AM_PRESETS: &str = "presets";
/// Where the Appearance Menu kept its presets before they were files of their own.
const AM_OLD_PRESETS: &str = "presets.txt";
/// How deep to look into the preset folders, and how many presets to list.
const AM_DEPTH: usize = 8;
const AM_MAX: usize = 500;

/// A preset saved by the Appearance Menu: its path under `presets` (without `.txt`), the model it
/// was saved on (0: clothes only, any character) and its pieces.
#[derive(Clone)]
struct AmPreset {
    path: String,
    model: u64,
    items: Vec<Item>,
}

/// One preset line: `name|MODEL|HASH:STYLE,HASH:STYLE[,NPC]` (the Appearance Menu's format).
fn parse_am_preset(line: &str) -> Option<(u64, Vec<Item>)> {
    let mut p = line.trim().splitn(3, '|');
    let (_name, model, list) = (p.next()?, p.next()?, p.next()?);
    let model = u64::from_str_radix(model.trim(), 16).ok()?;
    let hex = |s: &str| {
        u32::from_str_radix(s.trim().trim_start_matches("0x").trim_start_matches("0X"), 16).ok()
    };
    let items: Vec<Item> = list
        .split(',')
        .filter_map(|i| {
            let (h, v) = i.split_once(':')?;
            Some(Item { hash: hex(h)?, variant: hex(v)? })
        })
        .collect();
    (model != 0 || !items.is_empty()).then_some((model, items))
}

/// The same pieces in any order.
fn same_pieces(a: &[Item], b: &[Item]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut x: Vec<(u32, u32)> = a.iter().map(|i| (i.hash, i.variant)).collect();
    let mut y: Vec<(u32, u32)> = b.iter().map(|i| (i.hash, i.variant)).collect();
    x.sort_unstable();
    y.sort_unstable();
    x == y
}

/// Every preset file in the Appearance Menu's presets folder (sorted by path).
fn list_am_presets(g: &Game<'_>) -> Vec<AmPreset> {
    fn walk(g: &Game<'_>, rel: &str, depth: usize, out: &mut Vec<AmPreset>) {
        let dir = if rel.is_empty() { String::from(AM_PRESETS) } else { format!("{AM_PRESETS}/{rel}") };
        for e in g.other_mod_files(AM_PACKAGE, &dir).unwrap_or_default() {
            if out.len() >= AM_MAX || e.name.starts_with('_') {
                continue;
            }
            let at = if rel.is_empty() { e.name.clone() } else { format!("{rel}/{}", e.name) };
            if e.is_dir {
                if depth < AM_DEPTH {
                    walk(g, &at, depth + 1, out);
                }
            } else if let Some(path) = at.strip_suffix(".txt") {
                let Ok(text) = g.read_other_mod_text(AM_PACKAGE, &format!("{AM_PRESETS}/{at}")) else {
                    continue;
                };
                if let Some((model, items)) = text.trim_start_matches('\u{FEFF}').lines().find_map(parse_am_preset) {
                    out.push(AmPreset { path: String::from(path), model, items });
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(g, "", 0, &mut out);
    // An Appearance Menu older than its preset folders (or not opened since) keeps them in one file.
    if out.is_empty() {
        if let Ok(text) = g.read_other_mod_text(AM_PACKAGE, AM_OLD_PRESETS) {
            out.extend(parse_am_preset_list(&text));
        }
    }
    out.sort_by_key(|p| p.path.to_lowercase());
    out
}

/// The presets of the Appearance Menu's old one-file list, named by their names.
fn parse_am_preset_list(text: &str) -> Vec<AmPreset> {
    text.trim_start_matches('\u{FEFF}')
        .lines()
        .filter_map(|l| {
            let name = l.trim().split('|').next()?.trim();
            let (model, items) = parse_am_preset(l)?;
            (!name.is_empty()).then(|| AmPreset { path: String::from(name), model, items })
        })
        .take(AM_MAX)
        .collect()
}

/// Puts an Appearance Menu preset on the replaced character: the replacement becomes the preset's
/// character (kept for a clothes-only preset) wearing its pieces. Turns replacement on; it is NOT
/// saved (0.3.3 to 0.3.6 saved it, which put the preset on everyone at each start): Save settings
/// keeps it. Returns the model and whether the target is one picked character.
fn use_am_preset(g: &Game<'_>, st: &Rc<RefCell<FrontendState>>, p: &AmPreset, target: Target) -> Result<(Model, bool)> {
    Ok(st.borrow_mut().use_preset(g, p, target))
}

impl FrontendState {
    /// [`use_am_preset`] on the state.
    fn use_preset(&mut self, g: &Game<'_>, p: &AmPreset, target: Target) -> (Model, bool) {
        self.swap_failed = None;
        let target = match target {
            // A character can't replace vehicles: fall back to the default ped target.
            t if t.targets_vehicles() && !t.targets_peds() => Target::AllPeds { exclude: vec![JASON] },
            t => t,
        };
        let to = if p.model != 0 {
            Model::from_hash(p.model)
        } else {
            self.primary_in_game_model().unwrap_or(MANDY)
        };
        let clothing = if p.items.is_empty() {
            ForcedClothing::ModelDefault(to)
        } else {
            ForcedClothing::Items(p.items.clone())
        };
        // A picked character is changed in place (it's gone after a restart, nothing to save).
        let picked = matches!(target, Target::Entity(_));
        self.set_primary(g, Rule::in_game(target, to, clothing));
        self.preset_used = Some((p.path.clone(), to, p.items.clone()));
        viper::log!(
            "model-replacement: appearance preset '{}' -> {:016X}, {} pieces",
            p.path,
            to.hash(),
            p.items.len()
        );
        (to, picked)
    }
}

fn libm_sin(mut x: f32) -> f32 {
    while x > core::f32::consts::PI {
        x -= core::f32::consts::TAU;
    }
    while x < -core::f32::consts::PI {
        x += core::f32::consts::TAU;
    }
    let x2 = x * x;
    let mut t = x;
    let mut s = x;
    for n in 1..8 {
        t *= -x2 / ((2 * n) as f32 * (2 * n + 1) as f32);
        s += t;
    }
    s
}

fn libm_cos(x: f32) -> f32 {
    libm_sin(x + core::f32::consts::FRAC_PI_2)
}

// =================================================================================================
// Config parsing
// =================================================================================================

fn parse_glb_defaults(m: &mut Mod) -> GlbDefaults {
    let mut opts = GlbDefaults::default();
    if let Some(v) = m.setting("scale").and_then(parse_f32) {
        opts.scale = v.clamp(0.05, 50.0);
    }
    if let Some(v) = m.setting("z_offset").and_then(parse_f32) {
        opts.z_offset = v.clamp(-10.0, 10.0);
    }
    if let Some(r) = m.setting("rig") {
        opts.rig = parse_rig(r);
        opts.skeleton = is_skeleton_rig(r);
    }
    if let Some(sh) = m.setting("shadow") {
        let t = sh.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("off") {
            opts.shadow_radius = None;
        } else if let Some(r) = parse_f32(t) {
            opts.shadow_radius = if r > 0.0 { Some(r) } else { None };
        }
    }
    if let Some(b) = m.setting_bool("hide_original") {
        opts.hide_original = b;
    }
    if let Some(b) = m.setting_bool("skip_in_vehicle") {
        opts.skip_in_vehicle = b;
    }
    if let Some(b) = m.setting_bool("occlusion_cull") {
        opts.occlusion_cull = b;
    }
    if let Some(v) = m.setting("max_distance").and_then(parse_f32) {
        opts.max_distance = Some(v.clamp(5.0, 500.0));
    }
    opts
}

fn parse_config_rules(m: &mut Mod, glb_opts: &GlbDefaults) -> Vec<ConfigRule> {
    let mut out = Vec::new();
    if let Some(rules_str) = m.setting("rules") {
        for part in rules_str.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if let Some(rule) = parse_rule_spec(part, glb_opts) {
                out.push(rule);
            }
        }
    }
    if !out.is_empty() {
        return out;
    }

    let explicit_models = m.setting("from").is_some() || m.setting("to").is_some();
    let mut target = m
        .setting("from")
        .and_then(parse_target_token)
        .unwrap_or_else(|| Target::AllPeds { exclude: vec![JASON] });

    if let Some(excl_str) = m.setting("exclude") {
        let extra: Vec<Model> = excl_str
            .split(',')
            .filter_map(|p| parse_model_token(p.trim()))
            .collect();
        match &mut target {
            Target::AllPeds { exclude } | Target::AllVehicles { exclude } => {
                for e in extra {
                    if !exclude.contains(&e) {
                        exclude.push(e);
                    }
                }
            }
            _ => {}
        }
    }

    let to_raw = m.setting("to").map(str::trim).unwrap_or("mandy");
    if let Some(paths) = parse_glb_target(to_raw) {
        return vec![ConfigRule::ExternalGlb {
            target,
            paths,
            opts: glb_opts.clone(),
        }];
    }

    let to = parse_model_token(to_raw).unwrap_or(MANDY);
    let clothing = if let Some(items_str) = m.setting("items") {
        let items = parse_items_list(items_str);
        if items.is_empty() {
            ForcedClothing::None
        } else {
            ForcedClothing::Items(items)
        }
    } else if let Some(mo_str) = m.setting("model_outfit") {
        let mo_str = mo_str.trim();
        if mo_str.eq_ignore_ascii_case("default") {
            ForcedClothing::ModelDefault(to)
        } else if mo_str.eq_ignore_ascii_case("preset:jason") {
            ForcedClothing::Items(jason_preset_items())
        } else if mo_str.eq_ignore_ascii_case("preset:female") {
            ForcedClothing::Items(female_preset_items())
        } else if let Some(h) = parse_hex_or_dec_u64(mo_str) {
            ForcedClothing::ModelAsset(to, h as u32)
        } else {
            ForcedClothing::None
        }
    } else if let Some(outfit_hash) = m.setting_u64("outfit") {
        let variant = m.setting_u64("variant").unwrap_or(DEFAULT_VARIANT as u64) as u32;
        ForcedClothing::OutfitHash(Item {
            hash: outfit_hash as u32,
            variant,
        })
    } else if !explicit_models {
        ForcedClothing::ModelDefault(to)
    } else {
        ForcedClothing::None
    };

    vec![ConfigRule::InGame {
        target,
        model: to,
        clothing,
    }]
}

fn parse_rule_spec(spec: &str, glb_opts: &GlbDefaults) -> Option<ConfigRule> {
    let (models_part, cloth_part) = match spec.split_once('@') {
        Some((a, b)) => (a.trim(), Some(b.trim())),
        None => (spec.trim(), None),
    };
    let (from_s, to_s) = models_part.split_once("->")?;
    let target = parse_target_token(from_s.trim())?;
    if let Some(paths) = parse_glb_target(to_s.trim()) {
        return Some(ConfigRule::ExternalGlb {
            target,
            paths,
            opts: glb_opts.clone(),
        });
    }
    let model = parse_model_token(to_s.trim())?;
    let clothing = match cloth_part {
        Some(c) if c.eq_ignore_ascii_case("default") => ForcedClothing::ModelDefault(model),
        Some(c) if c.eq_ignore_ascii_case("preset:jason") => {
            ForcedClothing::Items(jason_preset_items())
        }
        Some(c) if c.eq_ignore_ascii_case("preset:female") => {
            ForcedClothing::Items(female_preset_items())
        }
        Some(c) if !c.is_empty() => parse_item_token(c)
            .map(ForcedClothing::OutfitHash)
            .unwrap_or(ForcedClothing::None),
        _ => ForcedClothing::None,
    };
    Some(ConfigRule::InGame {
        target,
        model,
        clothing,
    })
}

fn parse_glb_target(s: &str) -> Option<Vec<String>> {
    let s = s.trim();
    let body = if let Some(rest) = s
        .strip_prefix("glb:")
        .or_else(|| s.strip_prefix("GLB:"))
        .or_else(|| s.strip_prefix("vrm:"))
        .or_else(|| s.strip_prefix("VRM:"))
    {
        rest.trim()
    } else if fallback_raster::has_external_mesh_extension(s) {
        s
    } else {
        return None;
    };
    let paths: Vec<String> = body
        .split('|')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();
    if paths.is_empty() {
        None
    } else {
        Some(paths)
    }
}

fn discover_external_mesh_files() -> Vec<String> {
    let mut folder = viper::files::game_folder();
    if !folder.is_empty() && !folder.ends_with('\\') && !folder.ends_with('/') {
        folder.push('\\');
    }
    folder.push_str("mods\\models\\");
    let wide: Vec<u16> = folder.encode_utf16().collect();
    let wp = viper_rt::sys::WidePath::join(&[&wide], "");
    let Some(entries) = viper_rt::sys::list_dir(&wp) else {
        return Vec::new();
    };
    let mut out: Vec<String> = entries
        .into_iter()
        .filter(|e| !e.is_dir && fallback_raster::has_external_mesh_extension(&e.name))
        .map(|e| e.name)
        .collect();
    out.sort();
    out
}

fn parse_target_token(s: &str) -> Option<Target> {
    let s = s.trim();
    if s == "*" || s.eq_ignore_ascii_case("all") || s.eq_ignore_ascii_case("everyone") {
        return Some(Target::AllPeds { exclude: Vec::new() });
    }
    if s.eq_ignore_ascii_case("vehicles") || s.eq_ignore_ascii_case("all_vehicles") {
        return Some(Target::AllVehicles { exclude: Vec::new() });
    }
    if let Some(rest) = s.strip_prefix("*-") {
        let excl: Vec<Model> = rest
            .split('-')
            .filter_map(|p| parse_model_token(p.trim()))
            .collect();
        return Some(Target::AllPeds { exclude: excl });
    }
    parse_model_token(s).map(Target::Model)
}

/// Frames the character stays undrawn before and after a native mesh install (GPU frames in
/// flight finish meanwhile).
const INSTALL_HOLD_FRAMES: u32 = 8;

fn parse_model_token(s: &str) -> Option<Model> {
    if s.eq_ignore_ascii_case("jason") {
        return Some(JASON);
    }
    if s.eq_ignore_ascii_case("lucia") {
        return Some(LUCIA);
    }
    if s.eq_ignore_ascii_case("mandy") {
        return Some(MANDY);
    }
    if s.eq_ignore_ascii_case("vickie") || s.eq_ignore_ascii_case("vicky") {
        return Some(VICKIE);
    }
    parse_hex_or_dec_u64(s).map(Model::from_hash)
}

fn parse_items_list(s: &str) -> Vec<Item> {
    s.split(',')
        .filter_map(|p| parse_item_token(p.trim()))
        .collect()
}

fn parse_item_token(s: &str) -> Option<Item> {
    if s.is_empty() {
        return None;
    }
    let (h, v) = match s.split_once(':') {
        Some((a, b)) => (a.trim(), Some(b.trim())),
        None => (s.trim(), None),
    };
    let hash = parse_hex_or_dec_u64(h)? as u32;
    let variant = v
        .and_then(parse_hex_or_dec_u64)
        .map(|x| x as u32)
        .unwrap_or(DEFAULT_VARIANT);
    Some(Item { hash, variant })
}

fn parse_hex_or_dec_u64(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

fn parse_f32(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// This mod's config file, `mods\viper_model_replacement.toml`, or (when it has none yet) the one
/// the Character Swap mod it replaces left behind, `mods\viper_character_swap.toml`.
fn read_config_toml() -> Option<Vec<u8>> {
    let base = mods_folder()?;
    [CONFIG_FILE, LEGACY_CONFIG_FILE].iter().find_map(|name| {
        let wp = wide_path(&format!("{base}{name}"));
        viper_rt::sys::read_file(&wp, 64 * 1024)
    })
}

/// Test-only commands (`selftest = "..."` in the config file; built with `--features selftest`):
/// `swap <ped addr hex> <model token>` changes that character in place, `restore` is Restore all,
/// `dump <ped addr hex>` logs what it is doing.
#[cfg(feature = "selftest")]
fn selftest(s: &mut FrontendState, g: &Game<'_>, cmd: &str) {
    let mut it = cmd.split_whitespace();
    let verb = it.next().unwrap_or("");
    let ped_at = |a: &str| -> Option<Ped<'_>> {
        let addr = usize::from_str_radix(a.trim_start_matches("0x"), 16).ok()?;
        g.peds().into_iter().find(|p| p.entity().address() == addr)
    };
    match verb {
        "swap" => {
            let (Some(p), Some(m)) = (it.next().and_then(ped_at), it.next().and_then(parse_model_token)) else {
                viper::log!("selftest: swap <addr> <model>: bad arguments");
                return;
            };
            let Ok(h) = p.entity().handle() else { return };
            s.replacer.set_rules(g, vec![Rule::in_game(Target::Entity(h), m, ForcedClothing::ModelDefault(m))]);
            s.replacer.set_enabled(g, true);
            s.swap_failed = None;
            viper::log!("selftest: swap {:#x} -> {}", p.entity().address(), model_label(m));
        }
        "preset" => {
            // preset <addr> <preset path>: that Appearance Menu preset on that character (Apply).
            let (Some(p), Some(path)) = (it.next().and_then(ped_at), it.next()) else { return };
            let Ok(h) = p.entity().handle() else { return };
            match list_am_presets(g).into_iter().find(|x| x.path == path) {
                Some(pr) => {
                    let (m, _) = s.use_preset(g, &pr, Target::Entity(h));
                    viper::log!("selftest: preset {} on {:#x} -> {}", pr.path, p.entity().address(), model_label(m));
                }
                None => viper::log!("selftest: preset {path}: no such preset"),
            }
        }
        "to" => {
            // to <model> [addr]: a character picked as the replacement (and that character as the
            // target, picked again) and Apply; without addr the target is kept.
            let Some(m) = it.next().and_then(parse_model_token) else { return };
            let picked = it.next().and_then(ped_at).and_then(|p| p.entity().handle().ok());
            s.swap_failed = None;
            let clothing = s.clothing_for_new_model(m);
            viper::log!("selftest: to {} wears {:?}", model_label(m), clothing);
            let target = picked.map_or_else(|| s.primary_target(), Target::Entity);
            s.replacer.set_rules(g, vec![Rule::in_game(target, m, clothing)]);
            s.replacer.set_enabled(g, true);
        }
        "swaps" => {
            // swaps: each character changed in place, and what its replacement wears.
            viper::log!(
                "selftest: enabled {}, rule {:?}, failed {:?}, {} swap(s)",
                s.replacer.is_enabled(),
                s.replacer.rules().first().map(|r| (&r.target, s.primary_in_game_model())),
                s.swap_failed,
                s.swaps.len()
            );
            for w in &s.swaps {
                let Some(r) = g.ped_from_handle(w.replacement) else { continue };
                let items = Outfit::of(g, &r).map(|o| {
                    let i = o.items(g);
                    o.release(g);
                    i
                });
                let items: Vec<(u32, u32)> = items.unwrap_or_default().iter().map(|i| (i.hash, i.variant)).collect();
                viper::log!(
                    "selftest: swap {:#x} model {:?}: {} pieces {:x?}",
                    r.entity().address(),
                    r.model().ok().map(|m| model_label(m)),
                    items.len(),
                    items
                );
            }
        }
        "copysub" => {
            // copysub <from addr> <to addr> <type>: the default slot's task from that type down.
            let (Some(a), Some(b), Some(t)) = (it.next().and_then(ped_at), it.next().and_then(ped_at), it.next().and_then(|t| t.parse().ok())) else {
                return;
            };
            viper::log!("selftest: copysub -> {:?}", activity::copy_as(&a, &b, Some(t)));
        }
        "lipsync" => {
            let off = it.next() == Some("off");
            lipsync::TEST_OFF.store(off, core::sync::atomic::Ordering::Relaxed);
            viper::log!("selftest: lipsync hand-over {}", if off { "off" } else { "on" });
            if let Some(rest) = it.next() {
                if rest == "swap" {
                    let rest: Vec<&str> = it.collect();
                    selftest(s, g, &format!("swap {}", rest.join(" ")));
                }
            }
        }
        "talkscan" => {
            let secs: u64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(120);
            s.talk_scan = (g.now_ms() + secs * 1000, Vec::new());
            viper::log!("selftest: talkscan {secs} s");
        }
        "restore" => {
            s.restore_native_swap(g);
            let n = s.restore_entity_swaps(g);
            fallback_d3d12::clear();
            s.replacer.set_enabled(g, false);
            viper::log!("selftest: restore ({n})");
        }
        "dump" => {
            if let Some(p) = it.next().and_then(ped_at) {
                let a = activity::Activity::of(&p);
                viper::log!(
                    "selftest: {:#x} doing {} (active slot {}), clip {:#x}, alpha {:?}, pos {:?}",
                    p.entity().address(),
                    a.describe(),
                    a.active,
                    activity::clip_ref(&p),
                    p.entity().alpha().ok(),
                    p.position().ok()
                );
            }
        }
        _ => viper::log!("selftest: unknown command {cmd}"),
    }
}

/// `<game>\mods\`.
fn mods_folder() -> Option<String> {
    let mut base = viper::files::game_folder();
    if base.is_empty() {
        return None;
    }
    if !base.ends_with('\\') && !base.ends_with('/') {
        base.push('\\');
    }
    base.push_str("mods\\");
    Some(base)
}

fn wide_path(path: &str) -> viper_rt::sys::WidePath {
    let wide: Vec<u16> = path.encode_utf16().collect();
    viper_rt::sys::WidePath::join(&[&wide], "")
}

/// Writes `mods\viper_model_replacement.toml` (the file the launcher page edits).
fn write_config_toml(bytes: &[u8]) -> bool {
    let Some(base) = mods_folder() else { return false };
    viper_rt::sys::write_file_atomic(&wide_path(&format!("{base}{CONFIG_FILE}")), bytes)
}

/// The "Remember rules between sessions" switch in a config file's `[mod]` table (default on).
fn toml_remember(text: &str) -> bool {
    parse_toml_mod_table(text)
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(saved::REMEMBER_KEY))
        .and_then(|(_, v)| match v.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        })
        .unwrap_or(true)
}

/// Turns "Remember rules between sessions" on or off: written to the config file (where the
/// launcher page shows it too) without reloading the rules from it.
fn set_remember(s: &mut FrontendState, on: bool) -> Result<()> {
    s.remember = on;
    let text = read_config_toml().and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
    let new = saved::set_mod_key(&text, saved::REMEMBER_KEY, if on { "true" } else { "false" });
    if !write_config_toml(new.as_bytes()) {
        return Err(Error::InvalidArgument("could not write mods/viper_model_replacement.toml"));
    }
    // The poll sees its own write as unchanged (no reload of the config rules).
    s.last_toml_hash = fnv1a_64(new.as_bytes());
    Ok(())
}

/// Save settings: saves the primary rule, and turns "Remember rules between sessions" on (a
/// saved rule only loads while it is on).
fn save_explicitly(g: &Game<'_>, st: &Rc<RefCell<FrontendState>>) -> Result<()> {
    save_saved_state(g, &st.borrow(), "save")?;
    let mut s = st.borrow_mut();
    if !s.remember {
        set_remember(&mut s, true)?;
    }
    Ok(())
}

const CONFIG_FILE: &str = "viper_model_replacement.toml";
/// The config file of the Character Swap mod (merged into this one in 0.3.0).
const LEGACY_CONFIG_FILE: &str = "viper_character_swap.toml";
/// The Character Swap mod's package name (its folder under `mods\`, where its saved swap lives).
const LEGACY_PACKAGE: &str = "viper-character-swap";

fn parse_toml_mod_table(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut in_mod = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim();
            in_mod = sec.eq_ignore_ascii_case("mod");
            continue;
        }
        if !in_mod {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let key = k.trim();
        let mut val = v.trim();
        if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            val = &val[1..val.len() - 1];
        }
        out.push((String::from(key), String::from(val)));
    }
    out
}

fn apply_live_toml(s: &mut FrontendState, g: &Game<'_>, text: &str) {
    let kv = parse_toml_mod_table(text);
    let get = |name: &str| -> Option<&str> {
        kv.iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    let get_bool = |name: &str| -> Option<bool> {
        match get(name)?.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        }
    };
    // Master debug switch: verbose logging, hook counters and the debug tools below
    // (`debug_camera`, `debug_axes`, `npc_debug_red`) only work with `debug = true`.
    let debug = get_bool("debug").unwrap_or(false);
    viper::debug::set(debug);

    let mut opts = GlbDefaults::default();
    if let Some(v) = get("scale").and_then(parse_f32) {
        opts.scale = v.clamp(0.05, 50.0);
    }
    if let Some(v) = get("z_offset").and_then(parse_f32) {
        opts.z_offset = v.clamp(-10.0, 10.0);
    }
    if let Some(r) = get("rig") {
        opts.rig = parse_rig(r);
        opts.skeleton = is_skeleton_rig(r);
    }
    if let Some(sh) = get("shadow") {
        let t = sh.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("off") {
            opts.shadow_radius = None;
        } else if let Some(r) = parse_f32(t) {
            opts.shadow_radius = if r > 0.0 { Some(r) } else { None };
        }
    }
    if let Some(b) = get_bool("hide_original") {
        opts.hide_original = b;
    }
    if let Some(b) = get_bool("skip_in_vehicle") {
        opts.skip_in_vehicle = b;
    }
    if let Some(b) = get_bool("occlusion_cull") {
        opts.occlusion_cull = b;
    }
    if let Some(v) = get("max_distance").and_then(parse_f32) {
        opts.max_distance = Some(v.clamp(5.0, 500.0));
    }

    let mut new_config_rules = Vec::new();
    if let Some(rules_str) = get("rules") {
        for part in rules_str.split(',') {
            let part = part.trim();
            if !part.is_empty() {
                if let Some(rule) = parse_rule_spec(part, &opts) {
                    new_config_rules.push(rule);
                }
            }
        }
    }
    if new_config_rules.is_empty() {
        let mut target = get("from")
            .and_then(parse_target_token)
            .unwrap_or_else(|| Target::AllPeds { exclude: vec![JASON] });
        if let Some(excl_str) = get("exclude") {
            let extra: Vec<Model> = excl_str
                .split(',')
                .filter_map(|p| parse_model_token(p.trim()))
                .collect();
            match &mut target {
                Target::AllPeds { exclude } | Target::AllVehicles { exclude } => {
                    for e in extra {
                        if !exclude.contains(&e) {
                            exclude.push(e);
                        }
                    }
                }
                _ => {}
            }
        }
        let to_raw = get("to").map(str::trim).unwrap_or("mandy");
        if let Some(paths) = parse_glb_target(to_raw) {
            new_config_rules.push(ConfigRule::ExternalGlb {
                target,
                paths,
                opts: opts.clone(),
            });
        } else {
            let to = parse_model_token(to_raw).unwrap_or(MANDY);
            let clothing = if let Some(items_str) = get("items") {
                let items = parse_items_list(items_str);
                if items.is_empty() {
                    ForcedClothing::None
                } else {
                    ForcedClothing::Items(items)
                }
            } else if let Some(mo_str) = get("model_outfit") {
                let mo_str = mo_str.trim();
                if mo_str.eq_ignore_ascii_case("default") {
                    ForcedClothing::ModelDefault(to)
                } else if mo_str.eq_ignore_ascii_case("preset:jason") {
                    ForcedClothing::Items(jason_preset_items())
                } else if mo_str.eq_ignore_ascii_case("preset:female") {
                    ForcedClothing::Items(female_preset_items())
                } else if let Some(h) = parse_hex_or_dec_u64(mo_str) {
                    ForcedClothing::ModelAsset(to, h as u32)
                } else {
                    ForcedClothing::None
                }
            } else {
                ForcedClothing::None
            };
            new_config_rules.push(ConfigRule::InGame {
                target,
                model: to,
                clothing,
            });
        }
    }

    let enabled = get_bool("enabled").unwrap_or(s.replacer.is_enabled());
    s.remember = get_bool(saved::REMEMBER_KEY).unwrap_or(true);
    if let Some(b) = get_bool("native_mesh") {
        s.prefer_native_mesh = b;
    }
    if let Some(b) = get_bool("native_hide_direct") {
        viper::native_mesh::NATIVE_HIDE_DIRECT.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_skip_md") {
        viper::native_mesh::NATIVE_SKIP_MD.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(v) = get("native_host") {
        let v = v.trim().trim_matches('"');
        let r = if v == "auto" { u32::MAX } else { v.parse::<u32>().unwrap_or(u32::MAX) };
        viper::native_mesh::NATIVE_HOST.store(r, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(v) = get("native_force_index") {
        let v = v.trim().trim_matches('"');
        let r = if v == "off" { u32::MAX } else { v.parse::<u32>().unwrap_or(u32::MAX) };
        viper::native_mesh::NATIVE_FORCE_INDEX.store(r, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(v) = get("native_region") {
        let v = v.trim().trim_matches('"');
        let r = if v == "off" { u32::MAX } else { v.parse::<u32>().unwrap_or(u32::MAX) };
        viper::native_mesh::NATIVE_REGION.store(r, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(v) = get("go_to") {
        let p: Vec<f32> = v.trim().trim_matches('"').split(',').filter_map(|t| t.trim().parse().ok()).collect();
        if p.len() == 3 {
            s.veh.go_to = Some(Vec3::new(p[0], p[1], p[2]));
            s.veh.go_base = true;
        }
    }
    if get_bool("go_base") == Some(true) {
        s.veh.go_base = true;
        s.veh.invincible = true;
    }
    if let Some(b) = get_bool("invincible") {
        s.veh.invincible = b;
    }
    if let Some(v) = get("vehicle_drawables") {
        let parse = |t: &str| usize::from_str_radix(t.trim().trim_start_matches("0x"), 16).ok();
        s.veh.extra_paths = v
            .trim()
            .trim_matches('"')
            .split(',')
            .filter_map(|p| p.split_once("->").and_then(|(a, b)| Some((parse(a)?, parse(b)?))))
            .collect();
        s.veh.restore_all();
        s.veh.installed_on = None;
    }
    if let Some(v) = get("silence_abs") {
        viper::native_vehicle::unsilence(&s.veh.silenced);
        s.veh.silenced.clear();
        for t in v.trim().trim_matches('"').split(',') {
            if let Ok(d) = usize::from_str_radix(t.trim().trim_start_matches("0x"), 16) {
                if viper::native_vehicle::looks_like_drawable(d) {
                    let saved = viper::native_vehicle::silence_drawable(d);
                    viper::dlog!("model-replacement: silenced {d:#x} ({} geometries)", saved.len());
                    s.veh.silenced.extend(saved);
                }
            }
        }
    }
    if let Some(v) = get("hide_abs") {
        for (d, orig) in s.veh.hidden.drain(..) {
            unsafe { core::ptr::write_unaligned((d + 0x80) as *mut [u32; 4], orig) };
        }
        for t in v.trim().trim_matches('"').split(',') {
            if let Ok(d) = usize::from_str_radix(t.trim().trim_start_matches("0x"), 16) {
                if viper::native_vehicle::looks_like_drawable(d) {
                    let orig = unsafe { core::ptr::read_unaligned((d + 0x80) as *const [u32; 4]) };
                    unsafe { core::ptr::write_unaligned((d + 0x80) as *mut [u32; 4], [0; 4]) };
                    s.veh.hidden.push((d, orig));
                    viper::dlog!("model-replacement: hid {d:#x}");
                }
            }
        }
    }
    if let Some(v) = get("md_zero") {
        // Debug: zero the meshlet count of each listed geometry (`md_zero = 0xgeom,...`).
        for t in v.trim().trim_matches('"').split(',') {
            if let Ok(geom) = usize::from_str_radix(t.trim().trim_start_matches("0x"), 16) {
                let md = unsafe { core::ptr::read_unaligned((geom + 0x40) as *const usize) };
                if md > 0x10000 && viper::native_vehicle::is_readable(md + 8, 8) {
                    let h = unsafe { core::ptr::read_unaligned((md + 8) as *const u64) };
                    unsafe { core::ptr::write_unaligned((md + 8) as *mut u64, h & !0x7FFF) };
                    viper::dlog!("model-replacement: md_zero geom {geom:#x} md {md:#x} header {h:#x}");
                }
            }
        }
    }
    if let Some(v) = get("hide_test") {
        for (d, orig) in s.veh.hidden.drain(..) {
            unsafe { core::ptr::write_unaligned((d + 0x80) as *mut [u32; 4], orig) };
        }
        let parse = |t: &str| usize::from_str_radix(t.trim().trim_start_matches("0x"), 16).ok();
        s.veh.hide_paths = v
            .trim()
            .trim_matches('"')
            .split(',')
            .filter_map(|p| p.split_once("->").and_then(|(a, b)| Some((parse(a)?, parse(b)?))))
            .collect();
        s.veh.timer = 0.0;
    }
    if let Some(v) = get("lazer_cam") {
        let v = v.trim().trim_matches('"');
        s.veh.cam_mode = match v {
            "side" => 1,
            "front" => 2,
            "top" => 3,
            "far" => 4,
            "farside" => 5,
            _ => 0,
        };
        // Stop every scripted camera (also ones left by an earlier hot-reload generation).
        let _ = g.stop_rendering_cameras(0);
        if let Some(cam) = s.veh.cam.take() {
            cam.destroy();
        }
    }
    if let Some(v) = get("clock") {
        if let Ok(h) = v.trim().trim_matches('"').parse::<u32>() {
            let _ = g.set_clock(h.min(23), 0);
        }
    }
    if get_bool("spawn_lazer") == Some(true) {
        s.veh.spawn_pending = true;
    }
    if get_bool("vehicle_probe") == Some(true) {
        s.veh.probe_pending = true;
    }
    s.veh.scan_requested = get_bool("vehicle_scan") == Some(true);
    if let Some(v) = get("vehicle_ft_path") {
        s.veh.ft_path = v
            .trim()
            .trim_matches('"')
            .split(',')
            .filter_map(|t| usize::from_str_radix(t.trim().trim_start_matches("0x"), 16).ok())
            .collect();
    }
    if let Some(v) = get("lazer_tint") {
        let p: Vec<u8> = v.trim().trim_matches('"').split(',').filter_map(|t| t.trim().parse().ok()).collect();
        s.veh.tint = (p.len() == 3).then(|| (p[0], p[1], p[2]));
    }
    if let Some(v) = get("wanted") {
        // `wanted = N`: drop never-wanted and set the wanted level (soldiers respond at the base).
        if let (Ok(n), Ok(me)) = (v.trim().trim_matches('"').parse::<u32>(), g.player()) {
            let _ = me.never_wanted(false);
            let _ = me.set_wanted_level(n.min(5));
            viper::dlog!("model-replacement: wanted level {n}");
        }
    }
    if get_bool("unstick") == Some(true) {
        // Clear the player's tasks and lift them a little (stuck after a teleport).
        if let Ok(me) = g.player() {
            let _ = me.clear_tasks();
            if let Ok(p) = me.position() {
                let _ = me.teleport(p + Vec3::new(0.0, 0.0, 1.0));
            }
            viper::dlog!("model-replacement: unstick");
        }
    }
    if let Some(v) = get("player_glb") {
        let v = v.trim().trim_matches('"').trim_start_matches("glb:");
        s.npcs.player_glb = (!v.is_empty() && v != "off").then(|| String::from(v));
    }
    if let Some(v) = get("npc_glbs") {
        let files: Vec<String> = v
            .trim()
            .trim_matches('"')
            .split(',')
            .map(|t| String::from(t.trim().trim_start_matches("glb:")))
            .filter(|t| !t.is_empty() && t != "off")
            .collect();
        s.npcs.skip_models = alloc::vec![JASON.hash(), LUCIA.hash()];
        s.npcs.set_models(g, &files);
        if !files.is_empty() {
            match ped_tex::install() {
                Ok(()) => {}
                Err(e) => viper::log!("model-replacement: per-draw ped textures not hooked: {e}"),
            }
        }
    }
    if let Some(v) = get("npc_radius") {
        s.npcs.radius = v.trim().trim_matches('"').parse().unwrap_or(150.0);
    }
    if let Some(v) = get("play_as") {
        s.play_as = parse_model_token(v.trim().trim_matches('"'));
    }
    if let Some(b) = get_bool("no_ragdoll") {
        s.no_ragdoll = b;
    }
    if let Some(v) = get("lazer_cam_fwd") {
        s.veh.cam_fwd = v.trim().trim_matches('"').parse().unwrap_or(0.0);
    }
    s.veh.tex_flip_v = get_bool("veh_tex_flip_v") == Some(true);
    s.veh.tex_keep = match get("veh_tex_keep") {
        Some(v) => v.trim().trim_matches('"').split(',').filter_map(|t| u32::from_str_radix(t.trim(), 16).ok()).collect(),
        None => alloc::vec![0xD7C3_8241],
    };
    s.veh.tex_swap_rb = get_bool("veh_tex_swap_rb") == Some(true);
    s.veh.hide_alt = get_bool("veh_hide_alt") == Some(true);
    if let Some(v) = get("veh_shader") {
        s.veh.veh_shader = v.trim().trim_matches('"').parse().ok();
    }
    if let Some(v) = get("veh_tex_alpha") {
        s.veh.tex_alpha = v.trim().trim_matches('"').parse().ok();
    }
    if let Some(v) = get("vehicle_abs") {
        let list: Vec<usize> = v
            .trim()
            .trim_matches('"')
            .split(',')
            .filter_map(|t| usize::from_str_radix(t.trim().trim_start_matches("0x"), 16).ok())
            .collect();
        if list != s.veh.abs_drawables {
            s.veh.restore_all();
            s.veh.abs_drawables = list;
        }
    }
    s.veh.alias_touch = get_bool("vehicle_touch") == Some(true);
    if get_bool("vehicle_alias") == Some(true) {
        let start = s.veh.swaps.first().and_then(|sw| sw.patched_ranges().first().copied());
        if let Some((a, _)) = start {
            viper::dlog!("model-replacement: alias scan for {a:#x}");
            s.veh.alias = viper::native_vehicle::AliasScan::new(a);
        }
    }
    if let Some(v) = get("vehicle_glb") {
        let v = v.trim().trim_matches('"');
        let new = (!v.is_empty() && v != "off").then(|| alloc::string::String::from(v.trim_start_matches("glb:")));
        if new != s.veh.glb {
            s.veh.restore_all();
            s.veh.installed_on = None;
            s.veh.glb = new;
        }
    }
    if let Some(b) = get_bool("native_multi") {
        viper::native_mesh::NATIVE_MULTI.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if get_bool("list_items") == Some(true) {
        if let Ok(me) = g.player() {
            if let Ok(o) = viper::appearance::Outfit::of(g, &me) {
                let items = o.items(g);
                let mut line = alloc::string::String::new();
                for (i, it) in items.iter().enumerate() {
                    let _ = core::fmt::Write::write_fmt(&mut line, format_args!("{i}:{:08x}/{} ", it.hash, it.variant));
                }
                viper::dlog!("model-replacement: outfit items {line}");
                o.release(g);
            }
        }
    }
    if let Some(v) = get("strip_item") {
        // "N" or "A-B" (indices into the player's current outfit items).
        let v = v.trim().trim_matches('"');
        let (a, b) = match v.split_once('-') {
            Some((x, y)) => (x.trim().parse::<usize>().unwrap_or(1), y.trim().parse::<usize>().unwrap_or(0)),
            None => {
                let n = v.parse::<usize>().unwrap_or(usize::MAX);
                (n, n)
            }
        };
        if let Ok(me) = g.player() {
            if s.veh.saved_outfit.is_none() {
                s.veh.saved_outfit = viper::appearance::Outfit::of(g, &me).ok();
            }
            if let Ok(o) = viper::appearance::Outfit::of(g, &me) {
                let items = o.items(g);
                for idx in a..=b.min(items.len().saturating_sub(1)) {
                    let it = items[idx];
                    let _ = me.take_off(it.hash);
                    viper::dlog!("model-replacement: took off item {idx} {:08x}", it.hash);
                }
                o.release(g);
            }
        }
    }
    if let Some(v) = get("strip_hash") {
        if let (Ok(me), Ok(h)) = (g.player(), u32::from_str_radix(v.trim().trim_matches('"'), 16)) {
            let _ = me.take_off(h);
            viper::dlog!("model-replacement: took off hash {h:08x}");
        }
    }
    if get_bool("restore_outfit") == Some(true) {
        if let (Ok(me), Some(o)) = (g.player(), s.veh.saved_outfit) {
            let r = o.apply(g, &me, |_, r| {
                viper::dlog!("model-replacement: outfit restored: {r:?}");
                Ok(())
            });
            viper::dlog!("model-replacement: restoring outfit: {r:?}");
        }
    }
    if let Some(v) = get("native_bone_override") {
        let list: Vec<(String, u32)> = v
            .trim()
            .trim_matches('"')
            .split(',')
            .filter_map(|p| {
                let (n, b) = p.split_once('=')?;
                Some((String::from(n.trim()), u32::from_str_radix(b.trim().trim_start_matches("0x"), 16).ok()?))
            })
            .collect();
        *viper::native_mesh::NATIVE_BONE_OVERRIDE.lock() = list;
    }
    if let Some(v) = get("native_pin") {
        let pairs: Vec<(String, String)> = v
            .trim()
            .trim_matches('"')
            .split(',')
            .filter_map(|p| {
                let (n, c) = p.split_once('=')?;
                Some((String::from(n.trim()), String::from(c.trim())))
            })
            .collect();
        *viper::native_mesh::NATIVE_PIN.lock() =
            pairs.iter().filter_map(|(n, c)| Some((n.clone(), c.parse().ok()?))).collect();
        *viper::native_mesh::NATIVE_PIN_AT.lock() = pairs
            .iter()
            .filter_map(|(n, c)| Some((n.clone(), String::from(c.strip_prefix('@')?))))
            .collect();
    }
    if let Some(v) = get("native_hide_drawables") {
        let parse = |t: &str| usize::from_str_radix(t.trim().trim_start_matches("0x"), 16).ok();
        let paths: Vec<(usize, usize)> = v
            .trim()
            .trim_matches('"')
            .split(',')
            .filter_map(|p| match p.split_once('+') {
                Some((a, b)) => Some((parse(a)?, parse(b)?)),
                None => Some((parse(p)?, usize::MAX)),
            })
            .collect();
        viper::native_mesh::NATIVE_HIDE_PATHS.set(&paths);
    }
    if let Some(v) = get("native_kill_comps") {
        let mut m = 0u64;
        for part in v.trim().trim_matches('"').split(',') {
            if let Ok(i) = part.trim().parse::<u32>() {
                if i < 64 {
                    m |= 1 << i;
                }
            }
        }
        viper::native_mesh::NATIVE_KILL_MASK.store(m, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(v) = get("native_hosts") {
        let mut m = 0u64;
        for part in v.trim().trim_matches('"').split(',') {
            if let Ok(i) = part.trim().parse::<u32>() {
                if i < 64 {
                    m |= 1 << i;
                }
            }
        }
        viper::native_mesh::NATIVE_HOSTS_MASK.store(m, core::sync::atomic::Ordering::Relaxed);
    }
    {
        let mut hs = [0u32; 16];
        if let Some(v) = get("native_extra_tex") {
            for (i, part) in v.trim().trim_matches('"').split(',').filter(|p| !p.trim().is_empty()).take(16).enumerate() {
                let t = part.trim().trim_start_matches("0x").trim_start_matches("0X");
                hs[i] = u32::from_str_radix(t, 16).unwrap_or(0);
            }
        }
        for (slot, h) in viper::native_mesh::NATIVE_EXTRA_TEX.iter().zip(hs) {
            slot.store(h, core::sync::atomic::Ordering::Relaxed);
        }
    }
    if let Some(m) = get("native_neutral").and_then(|v| v.trim().parse::<u32>().ok()) {
        viper::native_mesh::NATIVE_NEUTRAL_MASK.store(m & 7, core::sync::atomic::Ordering::Relaxed);
    }
    {
        let raw = get("native_face_comp").map(|v| String::from(v.trim().trim_matches('"'))).unwrap_or_default();
        let v = raw.parse::<u32>().unwrap_or(u32::MAX);
        viper::native_mesh::NATIVE_FACE_COMP.store(v, core::sync::atomic::Ordering::Relaxed);
        *viper::native_mesh::NATIVE_FACE_AT.lock() = if raw.starts_with('@') { raw } else { String::new() };
    }
    {
        let v = get("native_ch31").and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
        viper::native_mesh::NATIVE_CH31_MODE.store(v, core::sync::atomic::Ordering::Relaxed);
    }
    {
        let raw = get("native_arm_comp").map(|v| String::from(v.trim().trim_matches('"'))).unwrap_or_default();
        let v = raw.parse::<u32>().unwrap_or(u32::MAX);
        viper::native_mesh::NATIVE_ARM_COMP.store(v, core::sync::atomic::Ordering::Relaxed);
        *viper::native_mesh::NATIVE_ARM_AT.lock() = if raw.starts_with('@') { raw } else { String::new() };
    }
    {
        let v = get("native_spare_slots").and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
        viper::native_mesh::NATIVE_SPARE_SLOTS.store(v, core::sync::atomic::Ordering::Relaxed);
    }
    {
        let v = get("native_avoid").and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
        viper::native_mesh::NATIVE_AVOID_MASK.store(v, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_spare_all") {
        viper::native_mesh::NATIVE_SPARE_ALL.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    {
        let v = get("native_flat").and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
        viper::native_mesh::NATIVE_FLAT_MASK.store(v, core::sync::atomic::Ordering::Relaxed);
    }
    {
        let v = get("native_color_mask").and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(7);
        viper::native_mesh::NATIVE_COLOR_MASK.store(v, core::sync::atomic::Ordering::Relaxed);
    }
    {
        let v = get("native_shared_detail_flat").and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
        viper::native_mesh::NATIVE_SHARED_DETAIL_FLAT.store(v & 15, core::sync::atomic::Ordering::Relaxed);
    }
    {
        let v = get("native_lower_mirror").and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
        viper::native_mesh::NATIVE_LOWER_MIRROR.store(v.min(2), core::sync::atomic::Ordering::Relaxed);
    }
    viper::native_mesh::NATIVE_LINK_INSTANCE.store(get_bool("native_link_instance").unwrap_or(false), core::sync::atomic::Ordering::Relaxed);
    viper::native_mesh::NATIVE_STICKY_LINK.store(get_bool("native_sticky_link").unwrap_or(false), core::sync::atomic::Ordering::Relaxed);
    {
        // A comma list of channel numbers, e.g. "17,25,26".
        let mut m = 0u64;
        for c in get("native_lower_fill").unwrap_or("").trim().trim_matches('"').split(',') {
            if let Ok(c) = c.trim().parse::<u32>() {
                if c < 52 {
                    m |= 1 << c;
                }
            }
        }
        viper::native_mesh::NATIVE_LOWER_FILL.store(m, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_mips") {
        viper::textures::DDS_MIPS.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_slot_fix_inv") {
        viper::native_mesh::NATIVE_SLOT_FIX_INV.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_slot_fix") {
        viper::native_mesh::NATIVE_SLOT_FIX.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_spare_low") {
        viper::native_mesh::NATIVE_SPARE_LOW.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    viper::native_mesh::NATIVE_KEEP_PALETTE.store(get_bool("native_keep_palette").unwrap_or(false), core::sync::atomic::Ordering::Relaxed);
    viper::native_mesh::NATIVE_SPARE_REST.store(get_bool("native_spare_rest").unwrap_or(false), core::sync::atomic::Ordering::Relaxed);
    if let Some(b) = get_bool("native_fit_all") {
        viper::native_mesh::NATIVE_FIT_ALL.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_face_fit") {
        viper::native_mesh::NATIVE_FACE_FIT.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_spare_face") {
        viper::native_mesh::NATIVE_SPARE_FACE.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_repose") {
        viper::native_mesh::NATIVE_REPOSE.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_head_all_body") {
        viper::native_mesh::NATIVE_HEAD_ALL_BODY.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_slot_shift") {
        viper::native_mesh::NATIVE_SLOT_SHIFT.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_face_same_bone") {
        viper::native_mesh::NATIVE_FACE_SAME_BONE.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_helper_slots") {
        viper::native_mesh::NATIVE_HELPER_SLOTS.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_forearm_blend") {
        viper::native_mesh::NATIVE_FOREARM_BLEND.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_exact_bones") {
        viper::native_mesh::NATIVE_EXACT_BONES.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_retarget") {
        viper::native_mesh::NATIVE_RETARGET.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_retarget_arms") {
        viper::native_mesh::NATIVE_RETARGET_ARMS.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_linear_tex") {
        viper::native_mesh::NATIVE_LINEAR_TEX.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_head_on_body") {
        viper::native_mesh::NATIVE_HEAD_ON_BODY.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_minimal") {
        viper::native_mesh::NATIVE_MINIMAL.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_hide_others") {
        viper::native_mesh::NATIVE_HIDE_OTHERS.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_in_place") {
        viper::native_mesh::NATIVE_IN_PLACE.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_own_palette") {
        viper::native_mesh::NATIVE_OWN_PALETTE.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = get_bool("native_flip_winding") {
        viper::native_mesh::NATIVE_FLIP_WINDING.store(b, core::sync::atomic::Ordering::Relaxed);
    }
    if let Some(v) = get("native_vb_test") {
        if let (Ok(me), Ok(stage)) = (g.player(), v.trim().trim_matches('"').parse::<u32>()) {
            viper::native_mesh::vb_reencode_test(&me, stage);
        }
    }
    if let Some(b) = get_bool("native_meshlet_test") {
        if let Ok(me) = g.player() {
            viper::native_mesh::meshlet_rebuild_test(&me, !b);
        }
    }
    if get_bool("native_dump") == Some(true) {
        s.native_dump = true;
    }
    if let Some(bt) = get("body_target") {
        s.body_target = BodyTarget::parse(bt);
    }
    let body_step = |k: &str| get(k).and_then(|v| v.trim().parse::<u8>().ok());
    if body_step("body_muscle").is_some() || body_step("body_weight").is_some() {
        s.body = body_shape::Shape {
            muscle: body_step("body_muscle").unwrap_or(s.body.muscle),
            weight: body_step("body_weight").unwrap_or(s.body.weight),
        }
        .clamped();
        s.body_done.clear();
    }
    if let Some(ft) = get("facial_target") {
        s.facial_target = FacialTarget::parse(ft);
        s.facial.enabled = s.facial_target != FacialTarget::Off;
    }
    if let Some(fp) = get("facial_preset") {
        let preset = FacialPreset::from_name(fp);
        s.facial.preset = preset;
        if preset != FacialPreset::Custom {
            s.facial.pose = preset.to_pose();
        }
    }
    if let Some(v) = get("facial_jaw").and_then(parse_f32) {
        s.facial.pose.jaw_open = v;
    }
    if let Some(v) = get("facial_smile").and_then(parse_f32) {
        s.facial.pose.smile = v;
    }
    if let Some(v) = get("facial_brow").and_then(parse_f32) {
        s.facial.pose.brow_raise = v;
    }
    if let Some(v) = get("facial_blink_l").and_then(parse_f32) {
        s.facial.pose.blink_left = v;
    }
    if let Some(v) = get("facial_blink_r").and_then(parse_f32) {
        s.facial.pose.blink_right = v;
    }
    if let Some(v) = get("facial_eye_yaw").and_then(parse_f32) {
        s.facial.pose.eye_yaw = v;
    }
    if let Some(v) = get("facial_eye_pitch").and_then(parse_f32) {
        s.facial.pose.eye_pitch = v;
    }
    if let Some(v) = get("facial_cheek").and_then(parse_f32) {
        s.facial.pose.cheek_puff = v;
    }
    if let Some(v) = get("facial_pucker").and_then(parse_f32) {
        s.facial.pose.lip_pucker = v;
    }
    if let Some(v) = get("facial_intensity").and_then(parse_f32) {
        s.facial.pose.intensity = v;
    }
    viper::bone_rig::DEBUG_AXES.store(debug && get_bool("debug_axes").unwrap_or(false), core::sync::atomic::Ordering::Relaxed);
    viper::bone_rig::USE_SKEL_PARENT.store(get_bool("rig_skel_parent").unwrap_or(false), core::sync::atomic::Ordering::Relaxed);
    viper::bone_rig::POSE_FROM_LOCALS.store(
        get("rig_source").is_some_and(|v| v.trim().eq_ignore_ascii_case("locals")),
        core::sync::atomic::Ordering::Relaxed,
    );
    s.debug_cam_mode = match get("debug_camera").filter(|_| debug).map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if v == "front" => 1,
        Some(v) if v == "side" => 2,
        Some(v) if v == "back" => 3,
        Some(v) if v == "npc" => 4,
        _ => 0,
    };
    s.cam_npc = get("cam_npc").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    {
        let p = &mut s.photo;
        let was = p.enabled;
        p.enabled = get_bool("photo").unwrap_or(false);
        if let Some((h, m)) = get("photo_time").and_then(photo::parse_time) {
            p.hour = h;
            p.minute = m;
        }
        if let Some(v) = get("photo_weather") {
            p.weather = photo::parse_weather(v);
        }
        p.at = get("photo_at").and_then(photo::parse_at);
        p.heading = get("photo_heading").and_then(parse_f32);
        if let Some(v) = get("photo_delay").and_then(parse_f32) {
            p.delay = v.max(0.0);
        }
        if let Some(v) = get("photo_hold").and_then(parse_f32) {
            p.hold = v.max(1.0);
        }
        if p.enabled && !was {
            p.arm();
        }
    }
    s.npcs.borrow_mid = get_bool("npc_borrow_mid").unwrap_or(true);
    s.npcs.debug_red = debug && get_bool("npc_debug_red").unwrap_or(false);
    s.npcs.hold_hd = get_bool("npc_hold_hd").unwrap_or(false);
    viper::native_mesh::NATIVE_MID_CH25.store(get_bool("npc_mid_ch25").unwrap_or(false), core::sync::atomic::Ordering::Relaxed);
    if let Some(b) = get_bool("facial_additive") {
        s.facial.pose.additive = b;
    }
    s.facial.pose = s.facial.pose.clamped();
    s.facial.clear_cache();

    s.glb_opts = opts;
    // Test builds: a selftest command works on the rules it made before (a reload doesn't reset them).
    #[cfg(feature = "selftest")]
    let keep_rules = get("selftest").is_some();
    #[cfg(not(feature = "selftest"))]
    let keep_rules = false;
    if !keep_rules {
        s.rebuild_rules(g, new_config_rules, enabled);
    }
    viper::log!(
        "model-replacement: live reloaded from the config file (enabled={enabled}, rules={}, native_mesh={}, facial={})",
        s.replacer.rules().len(),
        s.prefer_native_mesh,
        s.facial_summary(),
    );
    let _ = g.notify(&TR.t(if enabled { "notify.reloaded_on" } else { "notify.reloaded_off" }));
    #[cfg(feature = "selftest")]
    if let Some(c) = get("selftest") {
        selftest(s, g, c);
    }
}

fn is_skeleton_rig(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "skeleton" | "bones" | "native_skeleton")
}

fn parse_rig(s: &str) -> AnimRig {
    match s.trim().to_ascii_lowercase().as_str() {
        "humanoid" | "humanoid6bone" | "ped" | "skeleton" | "bones" | "native_skeleton" => {
            AnimRig::Humanoid6Bone
        }
        "quadruped" | "quadrupedgallop" | "horse" => AnimRig::QuadrupedGallop,
        _ => AnimRig::None,
    }
}

fn rig_label(rig: AnimRig) -> String {
    TR.t(match rig {
        AnimRig::None => "rig.rigid",
        AnimRig::Humanoid6Bone => "rig.humanoid",
        AnimRig::QuadrupedGallop => "rig.quadruped",
    })
}

/// A facial expression preset as the menu shows it (the config keeps the lowercase id).
fn facial_preset_label(p: FacialPreset) -> String {
    let mut key = String::from("facial_preset.");
    key.push_str(p.name());
    TR.t(&key)
}

fn model_label(m: Model) -> String {
    for &(name, model) in PRESETS {
        if model == m {
            return String::from(name);
        }
    }
    let is_ped = viper_rt::engine::lookup_model(m.hash())
        .is_some_and(|i| i.kind == viper_rt::layout::game::archetype::TYPE_PED);
    if is_ped {
        return ped_model_label(m);
    }
    format!("{:016X}", m.hash())
}

fn target_label(t: &Target) -> String {
    match t {
        Target::Model(m) => model_label(*m),
        Target::Models(list) => TR.n("target.models", cnt(list.len()), &[]),
        Target::AllPeds { exclude } if exclude.is_empty() => TR.t("target.everyone"),
        Target::AllPeds { exclude } => {
            let mut s = String::new();
            for (i, &m) in exclude.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                s.push_str(&model_label(m));
            }
            TR.f("target.everyone_except", &[("models", &s)])
        }
        Target::AllVehicles { exclude } if exclude.is_empty() => TR.t("target.all_vehicles"),
        Target::AllVehicles { exclude } => {
            TR.f("target.all_vehicles_except", &[("count", &format!("{}", exclude.len()))])
        }
        Target::Entity(_) => TR.t("label.picked_character"),
    }
}

fn clothing_summary(c: &ForcedClothing) -> String {
    match c {
        ForcedClothing::None => TR.t("label.default"),
        ForcedClothing::ModelDefault(m) => TR.f("clothing.model_default", &[("model", &model_label(*m))]),
        ForcedClothing::ModelAsset(m, h) => format!("{} {:08X}", model_label(*m), h),
        ForcedClothing::OutfitHash(i) => TR.f("clothing.outfit", &[("outfit", &format!("{:08X}", i.hash))]),
        ForcedClothing::Items(v) => TR.n("clothing.items", cnt(v.len()), &[]),
    }
}

// =================================================================================================
// In-game Menu (F8)
// =================================================================================================

const PAGE_MAIN: u32 = 0;
const PAGE_TARGET: u32 = 1;
const PAGE_TO_INGAME: u32 = 2;
const PAGE_TO_GLB: u32 = 3;
const PAGE_ALL_PEDS_FROM: u32 = 4;
const PAGE_ALL_PEDS_TO: u32 = 5;
const PAGE_ALL_VEHS_FROM: u32 = 6;
const PAGE_ALL_VEHS_TO: u32 = 7;
const PAGE_CLOTHING: u32 = 8;
const PAGE_CLOTHING_ITEMS: u32 = 9;
const PAGE_GLB_OPTS: u32 = 10;
const PAGE_FACIAL: u32 = 11;
const PAGE_AM_PRESETS: u32 = 12;
const PAGE_NEARBY: u32 = 13;
const PAGE_BODY: u32 = 14;

/// How far "Pick nearby character" looks, in metres.
const NEARBY_RADIUS: f32 = 30.0;

const MAIN_ENABLED: usize = 0;
const MAIN_TARGET: usize = 1;
const MAIN_TO_INGAME: usize = 2;
const MAIN_TO_GLB: usize = 3;
const MAIN_CLOTHING: usize = 4;
const MAIN_GLB_OPTS: usize = 5;
const MAIN_FACIAL: usize = 6;
const MAIN_BODY: usize = 7;
const MAIN_APPLY: usize = 8;
const MAIN_RESTORE: usize = 9;
const MAIN_COPY_NEAREST: usize = 10;
const MAIN_AM_PRESET: usize = 11;
const MAIN_SAVE: usize = 12;
const MAIN_REMEMBER: usize = 13;
const MAIN_CLEAR_SAVED: usize = 14;

/// Forced clothing page rows.
const CLOTHING_SAVE: usize = 6;

struct ReplaceMenu {
    shared: Rc<RefCell<FrontendState>>,
    /// Every ped model with its label ([`ped_model_label`]).
    all_peds: Vec<(String, Model)>,
    all_vehs: Vec<(String, Model)>,
    /// The ped / vehicle models listed on the browse pages (narrowed by their search field).
    shown_peds: Vec<(String, Model)>,
    shown_vehs: Vec<(String, Model)>,
    glb_files: Vec<String>,
    /// The Appearance Menu presets listed on [`PAGE_AM_PRESETS`].
    am_presets: Vec<AmPreset>,
    /// The characters found by [`PAGE_NEARBY`], closest first, and those shown (its search).
    nearby_all: Vec<NearbyPed>,
    nearby: Vec<NearbyPed>,
    /// The character highlighted while [`PAGE_NEARBY`] is browsed.
    highlight: Option<Highlight>,
    /// Frames since the highlight moved (drives the see-through pulse).
    pulse: u32,
    /// The replace target picked in the menu and not applied yet (Apply applies it).
    staged_target: Option<(Target, String)>,
    /// The replacement picked in the menu and not applied yet.
    staged_to: Option<StagedTo>,
}

/// A replacement picked in the menu, applied only by Apply (picking one side never swaps anyone).
#[derive(Clone)]
enum StagedTo {
    InGame(Model),
    Preset(AmPreset),
    Glb(String),
}

impl StagedTo {
    fn label(&self) -> String {
        match self {
            StagedTo::InGame(m) => TR.f("label.in_game", &[("model", &model_label(*m))]),
            StagedTo::Preset(p) => TR.f("label.preset", &[("preset", &p.path)]),
            StagedTo::Glb(f) => TR.f("label.glb", &[("file", f)]),
        }
    }
}

/// A character found around the player by "Pick nearby character".
#[derive(Clone)]
struct NearbyPed {
    handle: ScriptHandle,
    model: Model,
    name: String,
    /// The page row (label, detail, description) and the tags searched along with the name.
    row: (String, String, String),
    tags: String,
}

impl NearbyPed {
    fn to_row(&self) -> Row {
        Row::action(self.row.0.clone()).detail(self.row.1.clone()).description(self.row.2.clone())
    }
}

fn nearby_rows(list: &[NearbyPed]) -> Vec<Row> {
    if list.is_empty() {
        return vec![Row::action(TR.t("nearby.nobody")).description(TR.t("nearby.nobody_desc"))];
    }
    list.iter().map(NearbyPed::to_row).collect()
}

/// The highlighted nearby character: a flashing map blip that follows it, and a see-through pulse
/// on the character itself (only when nothing else had changed its alpha).
struct Highlight {
    handle: ScriptHandle,
    blip: Option<Blip>,
    pulsing: bool,
}

/// Whether a ped model is a man (`Some(false)`) or a woman (`Some(true)`), read from the skeleton
/// rig of the model's archetype (the same four grown-up rigs the Appearance Menu mod tells apart).
/// `None` for anything else (children, animals) or when the archetype can't be read.
fn ped_model_is_female(m: Model) -> Option<bool> {
    const MODEL_RIG: usize = 0x128;
    let arch = viper_rt::engine::archetype_ptr(m.hash());
    if !viper_rt::engine::plausible(arch) {
        return None;
    }
    let at = arch + MODEL_RIG;
    let r = viper_rt::sys::query(at)?;
    if !r.readable() || at + 4 > r.base + r.size {
        return None;
    }
    // SAFETY: the 4 bytes were just checked to be committed and readable.
    match unsafe { viper_rt::engine::rd::<u32>(at) } {
        0xB0EC_E884 | 0xB8BD_4666 => Some(false),
        0x3AB4_ABB3 | 0xDF83_B9AF => Some(true),
        _ => None,
    }
}

/// What [`ped_names`] knows about a ped model: the kind of character (worker, story character,
/// pedestrian, bird, ...), and for a named model its label and the game's own name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PedInfo {
    kind: &'static str,
    /// The readable label and the game's name (e.g. "Local, rich, swimwear",
    /// "a_m_x_aa_local_swim_mixed_high_00"); `None` for a model whose name isn't known.
    name: Option<(&'static str, &'static str)>,
}

fn ped_info(m: Model) -> Option<PedInfo> {
    let h = m.hash();
    let kind = |k: u8| ped_names::KINDS.get(k as usize).copied().unwrap_or("");
    if let Ok(i) = ped_names::NAMED.binary_search_by_key(&h, |e| e.0) {
        let (_, game, k, label) = ped_names::NAMED[i];
        return Some(PedInfo { kind: kind(k), name: Some((label, game)) });
    }
    let i = ped_names::UNNAMED.binary_search_by_key(&h, |e| e.0).ok()?;
    Some(PedInfo { kind: kind(ped_names::UNNAMED[i].1), name: None })
}

/// Whether a character of this kind is a person whose label should say woman or man.
fn kind_is_person(kind: &str) -> bool {
    matches!(kind, "pedestrian" | "worker" | "gang" | "extra" | "mission" | "other" | "")
}

/// A ped model's label: Jason, Lucia, Mandy, Vickie; else the model's label from [`ped_names`]
/// ("Mario The Dancer", "Local, rich, swimwear (woman)", "Barista cuban (woman)", "Golden eagle");
/// else "Woman", "Man" or "Ped" (from the model's skeleton) and a short tag of the model hash, plus
/// the kind when the game's data gives one ("Woman 3F959856 (worker)").
fn ped_model_label(m: Model) -> String {
    if let Some(&(name, _)) = PRESETS.iter().find(|&&(_, model)| model == m) {
        return String::from(name);
    }
    let info = ped_info(m);
    let female = ped_model_is_female(m);
    match info {
        Some(PedInfo { kind, name: Some((label, _)) }) => match female {
            Some(f) if kind_is_person(kind) => format!("{label} ({})", if f { "woman" } else { "man" }),
            _ => String::from(label),
        },
        _ => {
            let who = match female {
                Some(true) => "Woman",
                Some(false) => "Man",
                None => "Ped",
            };
            match info {
                Some(i) => format!("{who} {:08X} ({})", m.hash() as u32, i.kind),
                None => format!("{who} {:08X}", m.hash() as u32),
            }
        }
    }
}

/// The ped's population type: how it came into the world (bits 18..21 of the entity's population
/// word). The game's code treats 1..=5 as its own ambient population; 4 is a ped created at an
/// activity spot (a scenario point: someone dancing, smoking, sitting, working there), turned into 5
/// (an ordinary passer-by) once the spot lets go of it; 6 and 7 are kept for a script, and become 5
/// when the script releases them.
const POP_SCENARIO: u32 = 4;

fn ped_population(p: &Ped<'_>) -> Option<u32> {
    let at = p.entity().address().checked_add(viper_rt::layout::game::ENTITY_POPULATION)?;
    if !viper_rt::engine::plausible(at) {
        return None;
    }
    let r = viper_rt::sys::query(at)?;
    if !r.readable() || at + 4 > r.base + r.size {
        return None;
    }
    // SAFETY: the 4 bytes were just checked to be committed and readable.
    Some((unsafe { viper_rt::engine::rd::<u32>(at) } >> 18) & 0xF)
}

/// Where `pos` is seen from someone at `from` facing along `fwd` with `right` to the right.
fn direction_word(from: Vec3, fwd: Vec3, right: Vec3, pos: Vec3) -> &'static str {
    let d = pos - from;
    let (f, r) = (d.dot(fwd), d.dot(right));
    let (af, ar) = (if f < 0.0 { -f } else { f }, if r < 0.0 { -r } else { r });
    if af >= 2.0 * ar {
        if f >= 0.0 { "ahead" } else { "behind" }
    } else if ar >= 2.0 * af {
        if r >= 0.0 { "right" } else { "left" }
    } else {
        match (f >= 0.0, r >= 0.0) {
            (true, true) => "ahead-right",
            (true, false) => "ahead-left",
            (false, true) => "behind-right",
            (false, false) => "behind-left",
        }
    }
}

/// A [`direction_word`] as the menu shows it.
fn direction_label(word: &str) -> String {
    let mut key = String::from("direction.");
    key.push_str(&word.replace('-', "_"));
    TR.t(&key)
}

/// Whether a ped matches the search. The text searched is the label, the kind of character and
/// the game's name for the model (so "dancer", "local", "worker", "bird" or "cs_" find them),
/// and `extra` (the nearby page adds its tags). A word of that text starting with the query
/// matches (so "man" finds men, not women); a query with a space or an underscore must appear as
/// it is; and the model hash matches.
fn ped_matches(m: Model, label: &str, extra: &str, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    let info = ped_info(m);
    let mut text = label.to_ascii_lowercase();
    for s in [info.map_or("", |i| i.kind), info.and_then(|i| i.name).map_or("", |n| n.1), extra] {
        text.push(' ');
        text.push_str(&s.to_ascii_lowercase());
    }
    let word_hit = if q.contains(' ') || q.contains('_') {
        text.contains(&q)
    } else {
        text.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w.starts_with(&q))
    };
    let q_hex = q.strip_prefix("0x").unwrap_or(&q);
    word_hit || (!q_hex.is_empty() && format!("{:016x}", m.hash()).contains(q_hex))
}

/// Whether a model's label or hash contains the search text.
fn model_matches(m: Model, label: &str, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    let q_hex = q.strip_prefix("0x").unwrap_or(&q);
    label.to_ascii_lowercase().contains(&q)
        || (!q_hex.is_empty() && format!("{:016x}", m.hash()).contains(q_hex))
}

fn ped_rows(models: &[(String, Model)]) -> Vec<Row> {
    models
        .iter()
        .map(|(name, m)| Row::action(name.clone()).detail(format!("{:016X}", m.hash())))
        .collect()
}

fn veh_rows(models: &[(String, Model)]) -> Vec<Row> {
    models
        .iter()
        .map(|(name, m)| Row::action(name.clone()).detail(format!("{:016X}", m.hash())))
        .collect()
}

fn am_preset_rows(presets: &[AmPreset]) -> Vec<Row> {
    if presets.is_empty() {
        return vec![Row::action(TR.t("presets.none")).description(TR.t("presets.none_desc"))];
    }
    presets
        .iter()
        .map(|p| {
            let who = if p.model == 0 {
                TR.t("presets.clothes_only")
            } else {
                model_label(Model::from_hash(p.model))
            };
            Row::action(p.path.replace('/', " / "))
                .detail(TR.n("presets.detail", cnt(p.items.len()), &[("who", &who)]))
                .description(TR.t("presets.desc"))
        })
        .collect()
}

impl ReplaceMenu {
    fn new(shared: Rc<RefCell<FrontendState>>) -> Self {
        Self {
            shared,
            all_peds: Vec::new(),
            all_vehs: Vec::new(),
            shown_peds: Vec::new(),
            shown_vehs: Vec::new(),
            glb_files: Vec::new(),
            am_presets: Vec::new(),
            nearby_all: Vec::new(),
            nearby: Vec::new(),
            highlight: None,
            pulse: 0,
            staged_target: None,
            staged_to: None,
        }
    }

    /// Leaves the sub-pages for the main page, which shows what was picked and Apply.
    fn back_to_main(&self, menu: &mut Menu) {
        for _ in 0..8 {
            match menu.page() {
                Some(p) if p.id != PAGE_MAIN => {
                    menu.input(viper::menu::Input::Back);
                }
                _ => break,
            }
        }
        self.refresh_main(menu);
    }

    /// Picks the replace target without applying it.
    fn stage_target(&mut self, g: &Game<'_>, menu: &mut Menu, target: Target, label: &str) {
        viper::log!("model-replacement: target picked, not applied yet: {label}");
        self.staged_target = Some((target, String::from(label)));
        self.back_to_main(menu);
        let _ = g.notify(&TR.f("notify.target_staged", &[("target", label)]));
    }

    /// Picks the replacement without applying it.
    fn stage_to(&mut self, g: &Game<'_>, menu: &mut Menu, to: StagedTo) {
        let label = to.label();
        viper::log!("model-replacement: replacement picked, not applied yet: {label}");
        self.staged_to = Some(to);
        self.back_to_main(menu);
        let _ = g.notify(&TR.f("notify.replacement_staged", &[("replacement", &label)]));
    }

    /// Apply: the picked target and replacement become the rule, once. A side not picked keeps
    /// the current rule's. Nothing happens (but a hint) when one side is missing altogether.
    fn apply_staged(&mut self, g: &Game<'_>, menu: &mut Menu) -> Result<()> {
        let (target, to) = (self.staged_target.take(), self.staged_to.take());
        if target.is_none() && to.is_none() {
            {
                let mut s = self.shared.borrow_mut();
                s.replacer.bump_clothing();
                s.replacer.set_enabled(g, true);
            }
            self.refresh_main(menu);
            return g.notify(&TR.t("notify.applied"));
        }
        let has_rule = !self.shared.borrow().replacer.rules().is_empty();
        if !has_rule && (target.is_none() || to.is_none()) {
            self.staged_target = target;
            self.staged_to = to;
            return g.notify(&TR.t("notify.pick_both"));
        }
        viper::log!(
            "model-replacement: Apply: target {:?}, replacement {:?}",
            target.as_ref().map(|t| t.1.as_str()),
            to.as_ref().map(StagedTo::label)
        );
        let target = target.map_or_else(|| self.shared.borrow().primary_target(), |(t, _)| t);
        self.shared.borrow_mut().swap_failed = None;
        let res = match to {
            Some(StagedTo::InGame(m)) => self.set_in_game_to(g, menu, target, m),
            Some(StagedTo::Preset(p)) => {
                let (m, picked) = use_am_preset(g, &self.shared, &p, target)?;
                self.refresh_main(menu);
                let key = if picked { "notify.preset_on_picked" } else { "notify.preset_on_saved" };
                g.notify(&TR.f(key, &[("preset", &p.path), ("model", &model_label(m))]))
            }
            Some(StagedTo::Glb(f)) => self.set_glb_to(g, menu, target, &f)
                .or_else(|e| g.notify(&TR.f("notify.load_failed", &[("file", &f), ("error", &e.localized())]))),
            None => self.set_target(g, menu, target),
        };
        self.refresh_main(menu);
        res
    }

    /// Lists the characters within [`NEARBY_RADIUS`] of the player, closest first, each with what
    /// tells them apart: name (the model's name from [`ped_names`], or woman / man), the kind of
    /// character, distance and direction, whether they were placed at an activity spot, whether a
    /// mission or the story placed them, the car they're in, and how many nearby share their model.
    fn nearby_page(&mut self, g: &Game<'_>) -> Page {
        self.clear_highlight(g);
        self.nearby_all.clear();
        let me = g.player().ok();
        let my_pos = me.as_ref().and_then(|p| p.position().ok());
        let my_basis = me.as_ref().and_then(|p| p.basis().ok());
        let my_handle = me.as_ref().and_then(|p| p.entity().handle().ok());
        let peds = g.nearby_peds(NEARBY_RADIUS).unwrap_or_default();
        let models: Vec<Option<Model>> = peds.iter().map(|p| p.model().ok()).collect();
        if self.all_vehs.is_empty() && peds.iter().any(|p| p.vehicle().ok().flatten().is_some()) {
            self.all_vehs = g.vehicle_models().into_iter().map(|v| (v.label(), v.model)).collect();
        }
        for (i, p) in peds.iter().enumerate() {
            let (Some(model), Ok(handle), Ok(pos)) = (models[i], p.entity().handle(), p.position()) else {
                continue;
            };
            if Some(handle) == my_handle || self.shared.borrow().is_hidden_original(handle) {
                continue;
            }
            let name = ped_model_label(model);
            let info = ped_info(model);
            let (dist, dir) = match (my_pos, my_basis) {
                (Some(at), Some([right, fwd, _])) => (pos.distance(at), direction_label(direction_word(at, fwd, right, pos))),
                (Some(at), None) => (pos.distance(at), String::new()),
                _ => (0.0, String::new()),
            };
            let mut tags: Vec<String> = Vec::new();
            if let Some(i) = info {
                tags.push(String::from(i.kind));
            }
            if p.health().is_ok_and(|hp| hp <= 0) {
                tags.push(TR.t("nearby.tag_dead"));
            }
            let at_activity = ped_population(p) == Some(POP_SCENARIO) || activity::Activity::of(p).is_activity();
            if at_activity {
                tags.push(TR.t("nearby.tag_activity"));
            }
            if p.entity().is_ambient().ok() == Some(false) {
                tags.push(TR.t("nearby.tag_story"));
            }
            if let Ok(Some(v)) = p.vehicle() {
                let vm = v.entity().model().ok();
                let vname = vm
                    .and_then(|vm| self.all_vehs.iter().find(|(_, m)| *m == vm).map(|(n, _)| n.clone()))
                    .unwrap_or_else(|| TR.t("nearby.a_vehicle"));
                tags.push(TR.f("nearby.tag_in_vehicle", &[("vehicle", &vname)]));
            }
            let same = models.iter().filter(|&&m| m == Some(model)).count().saturating_sub(1);
            let dist_s = format!("{dist:.0}");
            let mut desc = TR.f("nearby.where", &[("name", &name), ("distance", &dist_s), ("direction", &dir)]);
            if dir.is_empty() {
                desc = String::from(desc.trim_end());
            }
            for t in &tags {
                desc.push_str(", ");
                desc.push_str(t);
            }
            if same > 0 {
                desc.push_str(". ");
                desc.push_str(&TR.n("nearby.same_model", cnt(same), &[]));
            }
            if at_activity {
                desc.push_str(". ");
                desc.push_str(&TR.t("nearby.activity_note"));
            }
            match info.and_then(|i| i.name) {
                // Some labels have no game name (it isn't known): don't print an empty one.
                Some((_, game)) if !game.is_empty() => {
                    desc.push_str(". ");
                    desc.push_str(&TR.f("nearby.game_name", &[("game", game), ("hash", &format!("{:016X}", model.hash()))]));
                }
                _ => {
                    desc.push_str(". ");
                    desc.push_str(&TR.f("nearby.model", &[("hash", &format!("{:016X}", model.hash()))]));
                }
            }
            desc.push_str(". ");
            desc.push_str(&TR.t("nearby.select_hint"));
            let mut detail = tags.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
            if same > 0 {
                if !detail.is_empty() {
                    detail.push_str(", ");
                }
                detail.push_str(&format!("x{}", same + 1));
            }
            let label = if dir.is_empty() {
                TR.f("nearby.row_no_direction", &[("name", &name), ("distance", &dist_s)])
            } else {
                TR.f("nearby.row", &[("name", &name), ("distance", &dist_s), ("direction", &dir)])
            };
            self.nearby_all.push(NearbyPed { handle, model, name, row: (label, detail, desc), tags: tags.join(" ") });
        }
        self.nearby = self.nearby_all.clone();
        if self.nearby.is_empty() {
            let rows = vec![Row::action(TR.t("nearby.nobody_within")).description(TR.t("nearby.nobody_within_desc"))];
            return Page::new(PAGE_NEARBY, TR.t("nearby.title"), rows);
        }
        Page::new(PAGE_NEARBY, TR.t("nearby.title"), nearby_rows(&self.nearby)).with_search()
    }

    /// Takes the highlight off the character it is on (blip removed, alpha back to normal).
    fn clear_highlight(&mut self, g: &Game<'_>) {
        let Some(h) = self.highlight.take() else { return };
        if let Some(b) = h.blip {
            let _ = g.remove_blip(b);
        }
        if h.pulsing {
            if let Some(p) = g.ped_from_handle(h.handle) {
                let _ = p.reset_alpha();
            }
        }
    }

    /// Puts the highlight on the nearby character `row` (or on nobody for `None`), and pulses it.
    fn update_highlight(&mut self, g: &Game<'_>, row: Option<usize>) {
        let want = row.and_then(|r| self.nearby.get(r)).map(|n| (n.handle, n.name.clone()));
        if self.highlight.as_ref().map(|h| h.handle) != want.as_ref().map(|w| w.0) {
            self.clear_highlight(g);
            if let Some((handle, name)) = want {
                if let Some(p) = g.ped_from_handle(handle) {
                    let blip = g.add_blip_on_ped(BlipType::LOCATION, &p).ok();
                    if let Some(b) = blip {
                        let _ = g.set_blip_style(b, BlipType::YELLOW, true);
                        let _ = g.set_blip_style(b, BlipType::FLASH, true);
                        let _ = g.set_blip_name(b, &name);
                    }
                    // Leave a character alone whose alpha something else set (a hidden one).
                    let pulsing = p.entity().alpha().ok() == Some(255);
                    self.highlight = Some(Highlight { handle, blip, pulsing });
                    self.pulse = 0;
                }
            }
        }
        if let Some(h) = &self.highlight {
            if h.pulsing {
                if let Some(p) = g.ped_from_handle(h.handle) {
                    self.pulse = self.pulse.wrapping_add(1);
                    let _ = p.set_alpha(if (self.pulse / 12) % 2 == 0 { 110 } else { 255 });
                }
            }
        }
    }

    fn am_presets_page(&mut self, g: &Game<'_>) -> Page {
        self.am_presets = list_am_presets(g);
        Page::new(PAGE_AM_PRESETS, TR.t("presets.title"), am_preset_rows(&self.am_presets)).with_search()
    }

    fn main_rows(&self) -> Vec<Row> {
        let s = self.shared.borrow();
        #[cfg(feature = "selftest")]
        viper::log!("selftest: main page, preset row detail {:?}", s.current_preset().map(|p| p.replace('/', " / ")));
        let (mut from_lbl, mut to_lbl, detail_lbl) = s.primary_summary();
        if let Some((_, label)) = &self.staged_target {
            from_lbl = TR.f("label.not_applied", &[("label", label)]);
        }
        if let Some(t) = &self.staged_to {
            to_lbl = TR.f("label.not_applied", &[("label", &t.label())]);
        }
        let pending = self.staged_target.is_some() || self.staged_to.is_some();
        let cloth_lbl = clothing_summary(&s.primary_clothing());
        let glb_detail = format!(
            "{:.2}x | z={:+.2} | {}",
            s.glb_opts.scale,
            s.glb_opts.z_offset,
            rig_label(s.glb_opts.rig)
        );
        let active_tag = if s.replacer.active_mesh_instances() > 0 {
            TR.n("label.mesh_instances", cnt(s.replacer.active_mesh_instances()), &[])
        } else if s.replacer.redirected_count() > 0 {
            TR.n("label.redirected", cnt(s.replacer.redirected_count()), &[])
        } else {
            detail_lbl
        };
        vec![
            Row::toggle(TR.t("main.enabled"), s.replacer.is_enabled())
                .detail(active_tag)
                .description(TR.t("main.enabled_desc")),
            Row::submenu(TR.t("main.target")).detail(from_lbl).description(TR.t("main.target_desc")),
            Row::submenu(TR.t("main.in_game")).detail(to_lbl.clone()).description(TR.t("main.in_game_desc")),
            Row::submenu(TR.t("main.glb"))
                .detail(if s.primary_glb_label.is_empty() {
                    TR.t("label.browse_models")
                } else {
                    s.primary_glb_label.clone()
                })
                .description(TR.t("main.glb_desc")),
            Row::submenu(TR.t("main.clothing")).detail(cloth_lbl).description(TR.t("main.clothing_desc")),
            Row::submenu(TR.t("main.glb_opts")).detail(glb_detail).description(TR.t("main.glb_opts_desc")),
            Row::submenu(TR.t("main.facial")).detail(s.facial_summary()).description(TR.t("main.facial_desc")),
            Row::submenu(TR.t("main.body")).detail(s.body_summary()).description(TR.t("main.body_desc")),
            if pending {
                Row::action(TR.t("main.apply")).detail(TR.t("label.pending")).description(TR.t("main.apply_desc"))
            } else {
                Row::action(TR.t("main.apply_now")).description(TR.t("main.apply_now_desc"))
            },
            Row::action(TR.t("main.restore")).description(TR.t("main.restore_desc")),
            Row::action(TR.t("main.copy_nearest")).description(TR.t("main.copy_nearest_desc")),
            Row::submenu(TR.t("main.am_preset"))
                .detail(s.current_preset().map(|p| p.replace('/', " / ")).unwrap_or_default())
                .description(TR.t("main.am_preset_desc")),
            Row::action(TR.t("main.save")).description(TR.t("main.save_desc")),
            Row::toggle(TR.t("main.remember"), s.remember).description(TR.t("main.remember_desc")),
            Row::action(TR.t("main.clear_saved")).description(TR.t("main.clear_saved_desc")),
        ]
    }

    fn refresh_main(&self, menu: &mut Menu) {
        if let Some(p) = menu.page_mut() {
            if p.id == PAGE_MAIN {
                p.set_rows(self.main_rows());
            }
        }
    }

    fn target_page(&self) -> Page {
        let mut rows = Vec::new();
        for &(name, model) in PRESETS {
            rows.push(Row::action(name).detail(format!("{:016X}", model.hash())));
        }
        rows.push(Row::action(TR.t("target_page.everyone")).description(TR.t("target_page.everyone_desc")));
        rows.push(
            Row::action(TR.t("target_page.everyone_but_jason")).description(TR.t("target_page.everyone_but_jason_desc")),
        );
        rows.push(Row::action(TR.t("target_page.all_vehicles")).description(TR.t("target_page.all_vehicles_desc")));
        rows.push(Row::action(TR.t("target_page.player")).description(TR.t("target_page.player_desc")));
        rows.push(Row::submenu(TR.t("pick.browse_peds")).description(TR.t("pick.browse_peds_desc")));
        rows.push(Row::submenu(TR.t("pick.browse_vehicles")).description(TR.t("pick.browse_vehicles_desc")));
        rows.push(Row::submenu(TR.t("target_page.nearby")).description(TR.t("target_page.nearby_desc")));
        Page::new(PAGE_TARGET, TR.t("target_page.title"), rows)
    }

    fn to_ingame_page(&self) -> Page {
        let mut rows = Vec::new();
        for &(name, model) in PRESETS {
            rows.push(Row::action(name).detail(format!("{:016X}", model.hash())));
        }
        rows.push(Row::submenu(TR.t("pick.browse_peds")).description(TR.t("pick.browse_peds_desc")));
        rows.push(Row::submenu(TR.t("pick.browse_vehicles")).description(TR.t("pick.browse_vehicles_desc")));
        rows.push(Row::submenu(TR.t("to_page.am_preset")).description(TR.t("to_page.am_preset_desc")));
        Page::new(PAGE_TO_INGAME, TR.t("to_page.title"), rows)
    }

    fn to_glb_page(&mut self) -> Page {
        self.glb_files = discover_external_mesh_files();
        let backend_badge = match &self.shared.borrow().render_status {
            RenderStatus::InGame => TR.t("glb.backend_ingame"),
            RenderStatus::Overlay(_) => TR.t("glb.backend_overlay"),
            RenderStatus::Pending => TR.t("glb.backend_pending"),
        };
        let backend_badge = backend_badge.as_str();
        let mut rows = vec![Row::action(TR.t("glb.rescan"))
            .detail(TR.n("glb.files", cnt(self.glb_files.len()), &[("backend", backend_badge)]))
            .description(TR.t("glb.rescan_desc"))];
        if self.glb_files.is_empty() {
            rows.push(Row::action(TR.t("glb.none")).description(TR.t("glb.none_desc")));
        } else {
            for name in &self.glb_files {
                let kind = if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".vrm") {
                    "VRM"
                } else {
                    "GLB"
                };
                rows.push(
                    Row::action(name.clone())
                        .detail(format!("{kind} ({backend_badge})"))
                        .description(TR.t("glb.file_desc")),
                );
            }
        }
        Page::new(PAGE_TO_GLB, TR.t("glb.title"), rows).with_search()
    }

    fn all_peds_page(&mut self, g: &Game<'_>, page_id: u32, title: String) -> Page {
        if self.all_peds.is_empty() {
            self.all_peds = g.ped_models().into_iter().map(|m| (ped_model_label(m), m)).collect();
        }
        self.shown_peds = self.all_peds.clone();
        Page::new(page_id, title, ped_rows(&self.shown_peds)).with_search()
    }

    fn all_vehs_page(&mut self, g: &Game<'_>, page_id: u32, title: String) -> Page {
        if self.all_vehs.is_empty() {
            self.all_vehs = g
                .vehicle_models()
                .into_iter()
                .map(|v| (String::from(v.label()), v.model))
                .collect();
        }
        self.shown_vehs = self.all_vehs.clone();
        Page::new(page_id, title, veh_rows(&self.shown_vehs)).with_search()
    }

    fn clothing_page(&self) -> Page {
        let cloth = self.shared.borrow().primary_clothing();
        Page::new(
            PAGE_CLOTHING,
            TR.t("clothing_page.title"),
            vec![
                Row::action(TR.t("clothing_page.default"))
                    .detail(clothing_summary(&cloth))
                    .description(TR.t("clothing_page.default_desc")),
                Row::action(TR.t("clothing_page.capture")).description(TR.t("clothing_page.capture_desc")),
                Row::action(TR.t("clothing_page.jason")).description(TR.t("clothing_page.jason_desc")),
                Row::action(TR.t("clothing_page.female")).description(TR.t("clothing_page.female_desc")),
                Row::submenu(TR.t("clothing_page.edit")).description(TR.t("clothing_page.edit_desc")),
                Row::action(TR.t("clothing_page.clear")).description(TR.t("clothing_page.clear_desc")),
                Row::action(TR.t("main.save")).description(TR.t("clothing_page.save_desc")),
            ],
        )
    }

    fn clothing_items_page(&self) -> Page {
        let items = match self.shared.borrow().primary_clothing() {
            ForcedClothing::Items(v) => v,
            ForcedClothing::OutfitHash(i) => vec![i],
            _ => Vec::new(),
        };
        let rows = if items.is_empty() {
            vec![Row::action(TR.t("items.none")).description(TR.t("items.none_desc"))]
        } else {
            items
                .iter()
                .map(|i| {
                    Row::action(TR.f("items.item", &[("item", &format!("{:08X}", i.hash))]))
                        .detail(format!("var {:08X}", i.variant))
                        .description(TR.t("items.item_desc"))
                })
                .collect()
        };
        Page::new(PAGE_CLOTHING_ITEMS, TR.t("items.title"), rows)
    }

    fn glb_opts_page(&self) -> Page {
        let o = self.shared.borrow().glb_opts.clone();
        let shadow_lbl = match o.shadow_radius {
            None => TR.t("label.off"),
            Some(r) => format!("{r:.2}m"),
        };
        Page::new(
            PAGE_GLB_OPTS,
            TR.t("glb_opts.title"),
            vec![
                Row::action(TR.t("glb_opts.scale"))
                    .detail(format!("{:.2}x", o.scale))
                    .description(TR.t("glb_opts.scale_desc")),
                Row::action(TR.t("glb_opts.z_offset"))
                    .detail(format!("{:+.2}m", o.z_offset))
                    .description(TR.t("glb_opts.z_offset_desc")),
                Row::action(TR.t("glb_opts.rig")).detail(rig_label(o.rig)).description(TR.t("glb_opts.rig_desc")),
                Row::action(TR.t("glb_opts.shadow")).detail(shadow_lbl).description(TR.t("glb_opts.shadow_desc")),
                Row::toggle(TR.t("glb_opts.hide_original"), o.hide_original)
                    .description(TR.t("glb_opts.hide_original_desc")),
                Row::toggle(TR.t("glb_opts.skip_in_vehicle"), o.skip_in_vehicle)
                    .description(TR.t("glb_opts.skip_in_vehicle_desc")),
                Row::toggle(TR.t("glb_opts.occlusion"), o.occlusion_cull).description(TR.t("glb_opts.occlusion_desc")),
            ],
        )
    }

    fn body_page(&self) -> Page {
        let s = self.shared.borrow();
        let b = s.body;
        Page::new(
            PAGE_BODY,
            TR.t("body_page.title"),
            vec![
                Row::action(TR.t("body_page.target"))
                    .detail(s.body_target.label())
                    .description(TR.t("body_page.target_desc")),
                Row::action(TR.t("body_page.muscle"))
                    .detail(body_shape::label(body_shape::Axis::Muscle, b.muscle))
                    .description(TR.t("body_page.muscle_desc")),
                Row::action(TR.t("body_page.weight"))
                    .detail(body_shape::label(body_shape::Axis::Weight, b.weight))
                    .description(TR.t("body_page.weight_desc")),
                Row::action(TR.t("body_page.reset")).description(TR.t("body_page.reset_desc")),
            ],
        )
    }

    fn facial_page(&self) -> Page {
        let s = self.shared.borrow();
        let p = s.facial.pose;
        Page::new(
            PAGE_FACIAL,
            TR.t("facial_page.title"),
            vec![
                Row::action(TR.t("facial_page.target"))
                    .detail(s.facial_target.label())
                    .description(TR.t("facial_page.target_desc")),
                Row::action(TR.t("facial_page.preset"))
                    .detail(facial_preset_label(s.facial.preset))
                    .description(TR.t("facial_page.preset_desc")),
                Row::action(TR.t("facial_page.jaw"))
                    .detail(format!("{}%", (p.jaw_open * 100.0) as i32))
                    .description(TR.t("facial_page.jaw_desc")),
                Row::action(TR.t("facial_page.smile"))
                    .detail(format!("{:+}%", (p.smile * 100.0) as i32))
                    .description(TR.t("facial_page.smile_desc")),
                Row::action(TR.t("facial_page.brow"))
                    .detail(format!("{:+}%", (p.brow_raise * 100.0) as i32))
                    .description(TR.t("facial_page.brow_desc")),
                Row::action(TR.t("facial_page.blink"))
                    .detail(format!("L:{}% R:{}%", (p.blink_left * 100.0) as i32, (p.blink_right * 100.0) as i32))
                    .description(TR.t("facial_page.blink_desc")),
                Row::action(TR.t("facial_page.intensity"))
                    .detail(format!("{}%", (p.intensity * 100.0) as i32))
                    .description(TR.t("facial_page.intensity_desc")),
                Row::toggle(TR.t("facial_page.additive"), p.additive).description(TR.t("facial_page.additive_desc")),
                Row::action(TR.t("facial_page.reset")).description(TR.t("facial_page.reset_desc")),
            ],
        )
    }

    fn set_target(&mut self, g: &Game<'_>, menu: &mut Menu, target: Target) -> Result<()> {
        let label = target_label(&target);
        {
            let mut s = self.shared.borrow_mut();
            let replacement = s
                .replacer
                .rules()
                .first()
                .map(|r| r.replacement.clone())
                .unwrap_or_else(|| Replacement::InGame {
                    model: MANDY,
                    clothing: ForcedClothing::ModelDefault(MANDY),
                });
            s.replacer.set_rules(g, vec![Rule { target, replacement }]);
            s.replacer.set_enabled(g, true);
        }
        self.refresh_main(menu);
        g.notify(&TR.f("notify.target_set", &[("target", &label)]))
    }

    fn set_in_game_to(&mut self, g: &Game<'_>, menu: &mut Menu, target: Target, model: Model) -> Result<()> {
        {
            let mut s = self.shared.borrow_mut();
            s.primary_glb_label.clear();
            // A picked character (a single entity) is changed in place by `tick_entity_swap`.
            s.swap_failed = None;
            let clothing = s.clothing_for_new_model(model);
            s.replacer
                .set_rules(g, vec![Rule::in_game(target, model, clothing)]);
            s.replacer.set_enabled(g, true);
        }
        self.refresh_main(menu);
        g.notify(&TR.f("notify.in_game_model", &[("model", &model_label(model))]))
    }

    fn set_glb_to(&mut self, g: &Game<'_>, menu: &mut Menu, target: Target, file: &str) -> Result<()> {
        let mut s = self.shared.borrow_mut();
        s.restore_native_swap(g);
        let slot = s.register_external_mesh(file)?;
        let for_vehicle = matches!(target, Target::AllVehicles { .. });
        let mut spec = s.glb_opts.to_spec(slot, for_vehicle);
        if !for_vehicle {
            let opts = s.glb_opts.clone();
            spec = s.attach_bone_rig(file, &opts, spec);
        }
        s.primary_glb_label = String::from(file);
        let glb_opts = s.glb_opts.clone();
        s.config_rules = vec![ConfigRule::ExternalGlb {
            target: target.clone(),
            paths: vec![String::from(file)],
            opts: glb_opts,
        }];
        s.replacer.set_rules(g, vec![Rule::external_mesh(target, spec)]);
        s.replacer.set_enabled(g, true);
        drop(s);
        self.refresh_main(menu);
        g.notify(&TR.f("notify.external_mesh", &[("file", file)]))
    }

    fn set_clothing(&mut self, g: &Game<'_>, clothing: ForcedClothing) {
        self.shared.borrow_mut().set_primary_clothing(g, clothing);
    }

    fn save(&self, g: &Game<'_>) {
        let msg = match save_explicitly(g, &self.shared) {
            Ok(()) => TR.t("notify.saved"),
            Err(e) => TR.f("notify.save_failed", &[("error", &e.localized())]),
        };
        let _ = g.notify(&msg);
    }
}

impl MenuHandler for ReplaceMenu {
    fn open(&mut self, g: &Game<'_>) -> Result<Page> {
        self.shared.borrow_mut().find_preset_used(g);
        Ok(Page::new(PAGE_MAIN, TR.t("main.title"), self.main_rows()))
    }

    fn closed(&mut self, g: &Game<'_>) {
        self.clear_highlight(g);
    }

    fn tick(&mut self, g: &Game<'_>, menu: &mut Menu) {
        let row = menu.page().filter(|p| p.id == PAGE_NEARBY).map(|p| p.selected());
        if row.is_some() || self.highlight.is_some() {
            self.update_highlight(g, row);
        }
    }

    fn event(&mut self, g: &Game<'_>, menu: &mut Menu, event: Event) -> Result<()> {
        match event {
            Event::Toggled { page: PAGE_MAIN, row: MAIN_ENABLED, on } => {
                if !on {
                    fallback_d3d12::clear();
                }
                self.shared.borrow_mut().replacer.set_enabled(g, on);
                self.refresh_main(menu);
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_TARGET } => {
                menu.push(self.target_page());
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_TO_INGAME } => {
                menu.push(self.to_ingame_page());
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_TO_GLB } => {
                let p = self.to_glb_page();
                menu.push(p);
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_CLOTHING } => {
                menu.push(self.clothing_page());
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_GLB_OPTS } => {
                menu.push(self.glb_opts_page());
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_FACIAL } => {
                menu.push(self.facial_page());
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_BODY } => {
                menu.push(self.body_page());
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_APPLY } => {
                self.apply_staged(g, menu)?;
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_RESTORE } => {
                let mut s = self.shared.borrow_mut();
                s.restore_native_swap(g);
                s.restore_entity_swaps(g);
                fallback_d3d12::clear();
                s.replacer.set_enabled(g, false);
                drop(s);
                self.refresh_main(menu);
                let _ = g.notify(&TR.t("notify.restored"));
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_COPY_NEAREST } => {
                copy_nearest_npc(g, &self.shared)?;
                self.refresh_main(menu);
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_AM_PRESET } => {
                let p = self.am_presets_page(g);
                menu.push(p);
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_SAVE } => self.save(g),
            Event::Toggled { page: PAGE_MAIN, row: MAIN_REMEMBER, on } => {
                let res = set_remember(&mut self.shared.borrow_mut(), on);
                self.refresh_main(menu);
                let _ = g.notify(&match res {
                    Ok(()) if on => TR.t("notify.remember_on"),
                    Ok(()) => TR.t("notify.remember_off"),
                    Err(e) => TR.f("notify.remember_failed", &[("error", &e.localized())]),
                });
            }
            Event::Selected { page: PAGE_MAIN, row: MAIN_CLEAR_SAVED } => {
                clear_saved_state(g)?;
                self.shared.borrow_mut().saved = None;
                let _ = g.notify(&TR.t("notify.saved_cleared"));
            }

            // Appearance Menu presets
            Event::Search { page: PAGE_AM_PRESETS, text } => {
                let q = text.trim().to_lowercase();
                self.am_presets = list_am_presets(g)
                    .into_iter()
                    .filter(|p| q.is_empty() || p.path.to_lowercase().contains(&q))
                    .collect();
                if let Some(pg) = menu.page_mut() {
                    pg.set_rows(am_preset_rows(&self.am_presets));
                }
            }
            Event::Selected { page: PAGE_AM_PRESETS, row } => {
                if let Some(p) = self.am_presets.get(row).cloned() {
                    self.stage_to(g, menu, StagedTo::Preset(p));
                }
            }

            // Browse pages: search by name or hash
            Event::Search { page: PAGE_ALL_PEDS_FROM | PAGE_ALL_PEDS_TO, text } => {
                self.shown_peds = self
                    .all_peds
                    .iter()
                    .filter(|(label, m)| ped_matches(*m, label, "", &text))
                    .cloned()
                    .collect();
                if let Some(p) = menu.page_mut() {
                    p.set_rows(ped_rows(&self.shown_peds));
                }
            }
            Event::Search { page: PAGE_NEARBY, text } => {
                self.clear_highlight(g);
                self.nearby = self
                    .nearby_all
                    .iter()
                    .filter(|n| ped_matches(n.model, &n.name, &n.tags, &text))
                    .cloned()
                    .collect();
                if let Some(p) = menu.page_mut() {
                    p.set_rows(nearby_rows(&self.nearby));
                }
            }
            Event::Search { page: PAGE_ALL_VEHS_FROM | PAGE_ALL_VEHS_TO, text } => {
                self.shown_vehs = self
                    .all_vehs
                    .iter()
                    .filter(|(name, m)| model_matches(*m, name, &text))
                    .cloned()
                    .collect();
                if let Some(p) = menu.page_mut() {
                    p.set_rows(veh_rows(&self.shown_vehs));
                }
            }

            // Target picker
            Event::Selected { page: PAGE_TARGET, row } => {
                let n = PRESETS.len();
                let pick = if let Some(&(_, model)) = PRESETS.get(row) {
                    Some(Target::Model(model))
                } else if row == n {
                    Some(Target::AllPeds { exclude: Vec::new() })
                } else if row == n + 1 {
                    Some(Target::AllPeds { exclude: vec![JASON] })
                } else if row == n + 2 {
                    Some(Target::AllVehicles { exclude: Vec::new() })
                } else if row == n + 3 {
                    Some(Target::Model(g.player()?.model()?))
                } else {
                    None
                };
                if let Some(t) = pick {
                    let label = target_label(&t);
                    self.stage_target(g, menu, t, &label);
                } else if row == n + 4 {
                    let p = self.all_peds_page(g, PAGE_ALL_PEDS_FROM, TR.t("target_page.all_peds_title"));
                    menu.push(p);
                } else if row == n + 6 {
                    let p = self.nearby_page(g);
                    menu.push(p);
                } else {
                    let p = self.all_vehs_page(g, PAGE_ALL_VEHS_FROM, TR.t("target_page.all_vehicles_title"));
                    menu.push(p);
                }
            }

            // In-game model picker
            Event::Selected { page: PAGE_TO_INGAME, row } => {
                let n = PRESETS.len();
                if let Some(&(_, model)) = PRESETS.get(row) {
                    self.stage_to(g, menu, StagedTo::InGame(model));
                } else if row == n {
                    let p = self.all_peds_page(g, PAGE_ALL_PEDS_TO, TR.t("to_page.all_peds_title"));
                    menu.push(p);
                } else if row == n + 1 {
                    let p = self.all_vehs_page(g, PAGE_ALL_VEHS_TO, TR.t("to_page.all_vehicles_title"));
                    menu.push(p);
                } else if row == n + 2 {
                    let p = self.am_presets_page(g);
                    menu.push(p);
                }
            }

            // External .glb / .vrm picker
            Event::Selected { page: PAGE_TO_GLB, row } => {
                if row == 0 {
                    let p = self.to_glb_page();
                    if let Some(cur) = menu.page_mut() {
                        *cur = p;
                    }
                } else if let Some(file) = self.glb_files.get(row - 1).cloned() {
                    self.stage_to(g, menu, StagedTo::Glb(file));
                }
            }

            Event::Selected { page: PAGE_ALL_PEDS_FROM, row } => {
                if let Some((label, model)) = self.shown_peds.get(row).cloned() {
                    self.stage_target(g, menu, Target::Model(model), &label);
                }
            }
            Event::Selected { page: PAGE_NEARBY, row } => {
                if let Some(n) = self.nearby.get(row).cloned() {
                    self.clear_highlight(g);
                    // Only this character: on Apply an in-game model replaces it where it
                    // stands, an external mesh goes on it.
                    self.stage_target(g, menu, Target::Entity(n.handle), &n.name);
                }
            }
            Event::Selected { page: PAGE_ALL_PEDS_TO, row } => {
                if let Some(&(_, model)) = self.shown_peds.get(row) {
                    self.stage_to(g, menu, StagedTo::InGame(model));
                }
            }
            Event::Selected { page: PAGE_ALL_VEHS_FROM, row } => {
                if let Some((label, model)) = self.shown_vehs.get(row).cloned() {
                    self.stage_target(g, menu, Target::Model(model), &label);
                }
            }
            Event::Selected { page: PAGE_ALL_VEHS_TO, row } => {
                if let Some(&(_, model)) = self.shown_vehs.get(row) {
                    self.stage_to(g, menu, StagedTo::InGame(model));
                }
            }

            // Forced clothing submenu
            Event::Selected { page: PAGE_CLOTHING, row: 0 } => {
                let to = match self.shared.borrow().replacer.rules().first().map(|r| &r.replacement) {
                    Some(Replacement::InGame { model, .. }) => *model,
                    _ => MANDY,
                };
                self.set_clothing(g, ForcedClothing::ModelDefault(to));
                let _ = g.notify(&TR.f("notify.forcing_default", &[("model", &model_label(to))]));
            }
            Event::Selected { page: PAGE_CLOTHING, row: 1 } => {
                let me = g.player()?;
                let o = Outfit::of(g, &me)?;
                let items = o.items(g);
                o.release(g);
                if items.is_empty() {
                    let _ = g.notify(&TR.t("notify.no_outfit_items"));
                } else {
                    let n = items.len();
                    self.set_clothing(g, ForcedClothing::Items(items));
                    let _ = g.notify(&TR.n("notify.forcing_items", cnt(n), &[]));
                }
            }
            Event::Selected { page: PAGE_CLOTHING, row: 2 } => {
                self.set_clothing(g, ForcedClothing::Items(jason_preset_items()));
                let _ = g.notify(&TR.t("notify.forcing_jason"));
            }
            Event::Selected { page: PAGE_CLOTHING, row: 3 } => {
                self.set_clothing(g, ForcedClothing::Items(female_preset_items()));
                let _ = g.notify(&TR.t("notify.forcing_female"));
            }
            Event::Selected { page: PAGE_CLOTHING, row: 4 } => {
                // Nothing forced yet: start from what the player wears.
                let needs_capture =
                    !matches!(self.shared.borrow().primary_clothing(), ForcedClothing::Items(_));
                if needs_capture {
                    if let Ok(me) = g.player() {
                        if let Ok(o) = Outfit::of(g, &me) {
                            let items = o.items(g);
                            o.release(g);
                            if !items.is_empty() {
                                self.set_clothing(g, ForcedClothing::Items(items));
                            }
                        }
                    }
                }
                menu.push(self.clothing_items_page());
            }
            Event::Selected { page: PAGE_CLOTHING, row: 5 } => {
                self.set_clothing(g, ForcedClothing::None);
                let _ = g.notify(&TR.t("notify.clothing_cleared"));
            }
            Event::Selected { page: PAGE_CLOTHING, row: CLOTHING_SAVE } => self.save(g),
            Event::Selected { page: PAGE_CLOTHING_ITEMS, row } => {
                let removed = {
                    let mut s = self.shared.borrow_mut();
                    let r = match s.replacer.rules_mut().first_mut().map(|r| &mut r.replacement) {
                        Some(Replacement::InGame {
                            clothing: ForcedClothing::Items(v),
                            ..
                        }) if row < v.len() => Some(v.remove(row)),
                        _ => None,
                    };
                    if r.is_some() {
                        s.replacer.bump_clothing();
                    }
                    r
                };
                if let Some(it) = removed {
                    if let Some(p) = menu.page_mut() {
                        *p = self.clothing_items_page();
                    }
                    let _ = g.notify(&TR.f("notify.item_removed", &[("item", &format!("{:08X}", it.hash))]));
                }
            }

            // External mesh options submenu
            Event::Selected { page: PAGE_GLB_OPTS, row } => {
                {
                    let mut s = self.shared.borrow_mut();
                    match row {
                        0 => {
                            let idx = SCALE_STEPS
                                .iter()
                                .position(|&v| (v - s.glb_opts.scale).abs() < 0.01)
                                .map(|i| (i + 1) % SCALE_STEPS.len())
                                .unwrap_or(3);
                            s.glb_opts.scale = SCALE_STEPS[idx];
                        }
                        1 => {
                            let idx = Z_OFFSET_STEPS
                                .iter()
                                .position(|&v| (v - s.glb_opts.z_offset).abs() < 0.01)
                                .map(|i| (i + 1) % Z_OFFSET_STEPS.len())
                                .unwrap_or(1);
                            s.glb_opts.z_offset = Z_OFFSET_STEPS[idx];
                        }
                        2 => {
                            s.glb_opts.rig = match s.glb_opts.rig {
                                AnimRig::None => AnimRig::Humanoid6Bone,
                                AnimRig::Humanoid6Bone => AnimRig::QuadrupedGallop,
                                AnimRig::QuadrupedGallop => AnimRig::None,
                            };
                        }
                        3 => {
                            let idx = SHADOW_STEPS
                                .iter()
                                .position(|&v| v == s.glb_opts.shadow_radius)
                                .map(|i| (i + 1) % SHADOW_STEPS.len())
                                .unwrap_or(1);
                            s.glb_opts.shadow_radius = SHADOW_STEPS[idx];
                        }
                        _ => {}
                    }
                    s.sync_glb_opts_to_primary();
                }
                if let Some(p) = menu.page_mut() {
                    *p = self.glb_opts_page();
                }
            }
            Event::Toggled { page: PAGE_GLB_OPTS, row, on } => {
                {
                    let mut s = self.shared.borrow_mut();
                    match row {
                        4 => s.glb_opts.hide_original = on,
                        5 => s.glb_opts.skip_in_vehicle = on,
                        6 => s.glb_opts.occlusion_cull = on,
                        _ => {}
                    }
                    s.sync_glb_opts_to_primary();
                }
                if let Some(p) = menu.page_mut() {
                    *p = self.glb_opts_page();
                }
            }

            // Body shape submenu
            Event::Selected { page: PAGE_BODY, row } => {
                {
                    let mut s = self.shared.borrow_mut();
                    match row {
                        0 => s.body_target = s.body_target.next(),
                        1 => s.body = s.body.next(body_shape::Axis::Muscle),
                        2 => s.body = s.body.next(body_shape::Axis::Weight),
                        3 => {
                            s.body = body_shape::Shape::NONE;
                            s.body_reset = true;
                            if s.body_target == BodyTarget::Off {
                                s.body_target = BodyTarget::Player;
                            }
                        }
                        _ => {}
                    }
                    if row != 3 {
                        s.body_reset = false;
                    }
                    // A change reaches everyone again (and gets another look right away).
                    s.body_timer = 0.0;
                }
                if let Some(p) = menu.page_mut() {
                    *p = self.body_page();
                }
            }

            // Facial expressions submenu
            Event::Selected { page: PAGE_FACIAL, row } => {
                {
                    let mut s = self.shared.borrow_mut();
                    match row {
                        0 => {
                            s.facial_target = s.facial_target.next();
                            s.facial.enabled = s.facial_target != FacialTarget::Off;
                        }
                        1 => {
                            let cur = s.facial.preset;
                            let idx = FacialPreset::ALL
                                .iter()
                                .position(|&p| p == cur)
                                .map(|i| (i + 1) % FacialPreset::ALL.len())
                                .unwrap_or(0);
                            let next = FacialPreset::ALL[idx];
                            s.facial.set_preset(next);
                        }
                        2 => {
                            const STEPS: &[f32] = &[0.0, 0.25, 0.5, 0.75, 1.0];
                            let cur = s.facial.pose.jaw_open;
                            let idx = STEPS.iter().position(|&v| (v - cur).abs() < 0.05).map(|i| (i + 1) % STEPS.len()).unwrap_or(1);
                            s.facial.pose.jaw_open = STEPS[idx];
                            s.facial.preset = FacialPreset::Custom;
                        }
                        3 => {
                            const STEPS: &[f32] = &[-1.0, -0.5, 0.0, 0.5, 1.0];
                            let cur = s.facial.pose.smile;
                            let idx = STEPS.iter().position(|&v| (v - cur).abs() < 0.05).map(|i| (i + 1) % STEPS.len()).unwrap_or(3);
                            s.facial.pose.smile = STEPS[idx];
                            s.facial.preset = FacialPreset::Custom;
                        }
                        4 => {
                            const STEPS: &[f32] = &[-1.0, -0.5, 0.0, 0.5, 1.0];
                            let cur = s.facial.pose.brow_raise;
                            let idx = STEPS.iter().position(|&v| (v - cur).abs() < 0.05).map(|i| (i + 1) % STEPS.len()).unwrap_or(3);
                            s.facial.pose.brow_raise = STEPS[idx];
                            s.facial.preset = FacialPreset::Custom;
                        }
                        5 => {
                            let (bl, br) = (s.facial.pose.blink_left, s.facial.pose.blink_right);
                            let (nl, nr) = if bl < 0.5 && br < 0.5 {
                                (1.0, 0.0)
                            } else if bl >= 0.5 && br < 0.5 {
                                (0.0, 1.0)
                            } else if bl < 0.5 && br >= 0.5 {
                                (1.0, 1.0)
                            } else {
                                (0.0, 0.0)
                            };
                            s.facial.pose.blink_left = nl;
                            s.facial.pose.blink_right = nr;
                            s.facial.preset = FacialPreset::Custom;
                        }
                        6 => {
                            const STEPS: &[f32] = &[0.5, 1.0, 1.5, 2.0];
                            let cur = s.facial.pose.intensity;
                            let idx = STEPS.iter().position(|&v| (v - cur).abs() < 0.05).map(|i| (i + 1) % STEPS.len()).unwrap_or(1);
                            s.facial.pose.intensity = STEPS[idx];
                        }
                        8 => {
                            s.facial.set_preset(FacialPreset::Neutral);
                        }
                        _ => {}
                    }
                }
                if let Some(p) = menu.page_mut() {
                    *p = self.facial_page();
                }
            }
            Event::Toggled { page: PAGE_FACIAL, row: 7, on } => {
                self.shared.borrow_mut().facial.pose.additive = on;
                if let Some(p) = menu.page_mut() {
                    *p = self.facial_page();
                }
            }

            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_version_matches_the_package() {
        assert_eq!(MOD_VERSION, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn nearby_direction_words() {
        let (o, f, r) = (Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(1.0, 0.0, 0.0));
        assert_eq!(direction_word(o, f, r, Vec3::new(0.0, 5.0, 0.0)), "ahead");
        assert_eq!(direction_word(o, f, r, Vec3::new(0.0, -5.0, 0.0)), "behind");
        assert_eq!(direction_word(o, f, r, Vec3::new(-5.0, 0.5, 0.0)), "left");
        assert_eq!(direction_word(o, f, r, Vec3::new(4.0, 4.0, 0.0)), "ahead-right");
    }

    #[test]
    fn ped_search_matches_words_and_hashes() {
        let m = Model::from_hash(0x6B13_B6B4_3F95_9856);
        assert!(ped_matches(m, "Man 3F959856", "", "man"));
        assert!(!ped_matches(m, "Woman 3F959856", "", "man"));
        assert!(ped_matches(m, "Woman 3F959856", "", "wom"));
        assert!(ped_matches(m, "Woman 3F959856", "", "3f95"));
        assert!(ped_matches(m, "Lucia", "", "0x6b13"));
        assert!(ped_matches(m, "Lucia", "", ""));
        assert!(ped_matches(m, "Woman 3F959856", "activity spot", "activ"));
        // "(woman)" is a word: "man" doesn't find it, "woman" does.
        assert!(!ped_matches(m, "Local, swimwear (woman)", "", "man"));
        assert!(ped_matches(m, "Local, swimwear (woman)", "", "woman"));
    }

    #[test]
    fn ped_names_are_sorted_and_searchable() {
        assert!(ped_names::NAMED.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(ped_names::UNNAMED.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(ped_names::NAMED.iter().all(|e| (e.2 as usize) < ped_names::KINDS.len() && !e.3.is_empty()));
        // A hash is either named or kind-only, never both, and search only reads ASCII.
        assert!(ped_names::UNNAMED.iter().all(|u| ped_names::NAMED.binary_search_by_key(&u.0, |e| e.0).is_err()));
        assert!(ped_names::NAMED.iter().all(|e| e.3.is_ascii() && e.3.trim() == e.3));
        assert_eq!(ped_info(Model::from_hash(0)), None);
        let find = |game: &str| ped_names::NAMED.iter().find(|e| e.1 == game).map(|e| Model::from_hash(e.0)).unwrap();
        let mario = find("cs_mario_the_dancer");
        assert_eq!(ped_info(mario).unwrap().kind, "story character");
        assert!(ped_matches(mario, "Mario The Dancer", "", "dancer"));
        let local = find("a_m_x_aa_local_swim_mixed_high_00");
        let i = ped_info(local).unwrap();
        assert_eq!((i.kind, i.name.unwrap().0), ("pedestrian", "Local, rich, swimwear"));
        assert!(ped_matches(local, "Local, rich, swimwear (man)", "", "local"));
        assert!(ped_matches(local, "Local, rich, swimwear (man)", "", "pedes"));
        assert!(ped_matches(local, "Local, rich, swimwear (man)", "", "a_m_x_aa_local"));
        let bird = find("crb_eagle_golden_m_00");
        assert!(ped_matches(bird, "Golden eagle", "", "bird"));
    }

    #[test]
    fn parse_glb_target_accepts_glb_and_vrm() {
        assert_eq!(
            parse_glb_target("the Black Beast of Argh.glb"),
            Some(vec![String::from("the Black Beast of Argh.glb")])
        );
        assert_eq!(
            parse_glb_target("glb:the Black Beast of Argh.glb"),
            Some(vec![String::from("the Black Beast of Argh.glb")])
        );
        assert_eq!(
            parse_glb_target("avatar.vrm"),
            Some(vec![String::from("avatar.vrm")])
        );
        assert_eq!(
            parse_glb_target("vrm:hero.VRM|sidekick.glb"),
            Some(vec![String::from("hero.VRM"), String::from("sidekick.glb")])
        );
        assert_eq!(parse_glb_target("mandy"), None);
    }

    #[test]
    fn parses_appearance_menu_presets() {
        // Underscores are not hex: such a line is not a preset.
        assert!(parse_am_preset("Beach|9546_0BFD_B390_7738|A1D959D6:44E21C90").is_none());
        let (model, items) = parse_am_preset("Beach|95460BFDB3907738|A1D959D6:44E21C90,0x025F155A:44E21C90,NPC").unwrap();
        assert_eq!(model, MANDY.hash());
        assert_eq!(items, vec![Item { hash: 0xA1D9_59D6, variant: 0x44E2_1C90 }, Item { hash: 0x025F_155A, variant: 0x44E2_1C90 }]);
        let (model, items) = parse_am_preset("Clothes|0|A1D959D6:44E21C90").unwrap();
        assert_eq!((model, items.len()), (0, 1));
        assert!(parse_am_preset("Empty|0|").is_none());
        assert!(parse_am_preset("no pipes").is_none());
        let old_list = "\u{FEFF}Beach|95460BFDB3907738|A1D959D6:44E21C90\r\n|0|A1D959D6:44E21C90\nbroken\nClothes|0|025F155A:44E21C90\n";
        let list = parse_am_preset_list(old_list);
        assert_eq!(list.iter().map(|p| p.path.as_str()).collect::<Vec<_>>(), ["Beach", "Clothes"]);
        assert_eq!(list[0].model, 0x9546_0BFD_B390_7738);
        assert_eq!(list[1].items.len(), 1);
    }

    #[test]
    fn saved_lead_rules_load_for_both_leads() {
        assert_eq!(both_leads(Target::Model(JASON)), Target::Models(vec![JASON, LUCIA]));
        assert_eq!(both_leads(Target::Model(LUCIA)), Target::Models(vec![JASON, LUCIA]));
        assert_eq!(both_leads(Target::Model(MANDY)), Target::Model(MANDY));
        let all = Target::AllPeds { exclude: vec![JASON] };
        assert_eq!(both_leads(all.clone()), all);
    }

    #[test]
    fn saved_targets_round_trip() {
        for t in [
            Target::Model(JASON),
            Target::Models(vec![LUCIA, MANDY]),
            Target::AllPeds { exclude: Vec::new() },
            Target::AllPeds { exclude: vec![JASON, VICKIE] },
            Target::AllVehicles { exclude: Vec::new() },
        ] {
            let s = serialize_target(&t).unwrap();
            assert_eq!(deserialize_target(&s), Some(t), "{s}");
        }
        // Character Swap wrote `one:` / `all:` the same way.
        assert_eq!(deserialize_target("all:0xFBF1DAE41545B75D"), Some(Target::AllPeds { exclude: vec![JASON] }));
        assert_eq!(deserialize_target("*-jason"), Some(Target::AllPeds { exclude: vec![JASON] }));
        assert_eq!(parse_model_token("Vicky"), Some(VICKIE));
    }

    #[test]
    fn reads_character_swap_saved_swap() {
        let text = "# VIper store\nswap.saved\ttrue\nswap.enabled\tfalse\nswap.from\tone:0xFBF1DAE41545B75D\nswap.to\t0x95460BFDB3907738\nswap.clothing_kind\titems\nswap.clothing_val\t0xA1D959D6:0x44E21C90\n";
        let s = parse_legacy_store(text).unwrap();
        assert!(!s.enabled);
        assert_eq!(s.from.as_deref(), Some("one:0xFBF1DAE41545B75D"));
        assert_eq!(s.to.as_deref(), Some("0x95460BFDB3907738"));
        assert_eq!(s.clothing_kind.as_deref(), Some("items"));
        assert!(parse_legacy_store("swap.saved\tfalse\n").is_none());
        assert!(parse_legacy_store("").is_none());
    }
}
