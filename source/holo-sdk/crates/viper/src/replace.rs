//! Unified model replacement architecture for both in-game model redirection and external `.glb`
//! 3D mesh overlays.
//!
//! Any VIper mod can build on [`ModelReplacer`] to replace peds, vehicles, or objects with either:
//! - **In-game models** ([`Replacement::InGame`]): redirects archetype-map lookups
//!   ([`Game::redirect_model`] / [`Game::redirect_all_peds`]), swaps the live player ped when
//!   matched, and optionally enforces a [`ForcedClothing`] preset or streamed [`ModelOutfit`].
//! - **External `.glb` meshes** ([`Replacement::ExternalMesh`] / [`Replacement::ExternalMeshPool`]):
//!   renders glTF 2.0 meshes via [`crate::scene3d`] with automatic entity alpha hiding & restore,
//!   in-vehicle skip, line-of-sight occlusion culling, procedural skeletal animation, and soft
//!   ground contact shadows.
//!
//! Mods that also submit their own procedural 3D instances (e.g. projectiles or airborne props)
//! can call [`ModelReplacer::collect_instances`] to append rule-driven instances into a shared
//! `Vec<Instance>` before calling [`crate::scene3d::submit`] once per frame.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper_rt::sys;

use crate::appearance::{Item, ModelOutfit, Outfit};
use crate::bone_rig::{BoneRig, SegmentPiece};
use crate::glb::GlbAsset;
use crate::query::Hits;
use crate::scene3d::{self, AnimRig, Instance, SceneCamera, MAX_INSTANCES, MAX_SLOTS};
use crate::{Entity, EntityKind, Error, Game, Model, Ped, Result, ScriptHandle, Vec3};

/// Maximum `.glb` / `.vrm` file size read from disk (256 MiB). The whole file stays in memory
/// while it is parsed and its embedded images are copied out once more before they are decoded
/// (each down to at most 512 px), so a file at the limit costs about twice its size for a moment.
/// VRChat-style avatars with embedded textures are often 50-200 MB.
pub const MAX_GLB_BYTES: usize = 256 * 1024 * 1024;

/// Reads a whole `.glb` / `.vrm` file (a full path, see [`resolve_glb_path`]) of at most
/// [`MAX_GLB_BYTES`]. A longer file is [`sys::ReadError::TooBig`] (shown as "is 300 MB; the limit
/// is 256 MB"), never a cut-off copy.
pub fn read_glb(full: &str) -> core::result::Result<Vec<u8>, sys::ReadError> {
    sys::read_file_checked(&utf16_path(full), MAX_GLB_BYTES)
}

/// [`read_glb`] as a [`Result`], logging why a file can't be used.
fn read_glb_logged(full: &str) -> Result<Vec<u8>> {
    read_glb(full).map_err(|e| {
        crate::log!("replace: '{full}' {e}");
        match e {
            sys::ReadError::NotFound => Error::NotFound,
            sys::ReadError::TooBig { .. } => Error::Refused("the .glb file is too big"),
        }
    })
}

/// Default base `scene3d` slot used by [`ModelReplacer::new`] (`32..64`), leaving lower slots
/// free for dedicated scene mods.
pub const DEFAULT_BASE_SLOT: u32 = 32;

/// What entities or models a replacement [`Rule`] applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A single ped, vehicle, or object model.
    Model(Model),
    /// A set of specific models (e.g. all fighter jet models).
    Models(Vec<Model>),
    /// Every ped model in the game except those listed in `exclude`.
    AllPeds { exclude: Vec<Model> },
    /// Every vehicle model in the game except those listed in `exclude`.
    AllVehicles { exclude: Vec<Model> },
    /// One specific live entity by script handle.
    Entity(ScriptHandle),
}

impl Target {
    /// Returns `true` if `model` (of `kind`) matches this target, excluding `skip_model` when set.
    pub fn matches_model(&self, model: Model, kind: EntityKind, skip_model: Option<Model>) -> bool {
        if skip_model == Some(model) {
            return false;
        }
        match self {
            Target::Model(m) => *m == model,
            Target::Models(list) => list.contains(&model),
            Target::AllPeds { exclude } => kind == EntityKind::Ped && !exclude.contains(&model),
            Target::AllVehicles { exclude } => {
                kind == EntityKind::Vehicle && !exclude.contains(&model)
            }
            Target::Entity(_) => false,
        }
    }

    /// Returns `true` if an entity with `(handle, model, kind)` matches this target.
    pub fn matches_entity(
        &self,
        handle: ScriptHandle,
        model: Model,
        kind: EntityKind,
        skip_model: Option<Model>,
    ) -> bool {
        match self {
            Target::Entity(h) => *h == handle,
            _ => self.matches_model(model, kind, skip_model),
        }
    }

    /// Returns `true` if this target can match peds.
    pub fn targets_peds(&self) -> bool {
        matches!(
            self,
            Target::Model(_) | Target::Models(_) | Target::AllPeds { .. } | Target::Entity(_)
        )
    }

    /// Returns `true` if this target can match vehicles.
    pub fn targets_vehicles(&self) -> bool {
        matches!(
            self,
            Target::Model(_) | Target::Models(_) | Target::AllVehicles { .. } | Target::Entity(_)
        )
    }

    /// Returns `true` if this target can match world objects/props.
    pub fn targets_objects(&self) -> bool {
        matches!(self, Target::Model(_) | Target::Models(_) | Target::Entity(_))
    }
}

/// Optional forced clothing specification for an in-game ped replacement.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum ForcedClothing {
    #[default]
    None,
    /// A ped model's streamed default outfit (uses zero script outfit pool slots).
    ModelDefault(Model),
    /// A specific per-model dictionary outfit asset by 32-bit hash.
    ModelAsset(Model, u32),
    /// A single outfit or clothing item hash + variant.
    OutfitHash(Item),
    /// An explicit list of clothing items.
    Items(Vec<Item>),
}

impl ForcedClothing {
    pub fn is_none(&self) -> bool {
        matches!(self, ForcedClothing::None)
    }
}

/// Configuration for replacing an entity with an external `.glb` mesh via [`crate::scene3d`].
///
/// Follows `scene3d`'s glTF Y-up convention: feet at `y = 0`, facing `+Z` forward, `+X` right,
/// `+Y` up. For peds, [`MeshSpec::ped`] defaults to a `-1.0m` pelvis-to-feet offset,
/// [`AnimRig::Humanoid6Bone`], a `0.62m` ground shadow disc, in-vehicle skip, and LOS occlusion
/// culling.
#[derive(Clone, Debug)]
pub struct MeshSpec {
    /// Registered `scene3d` mesh slot (`0..64`).
    pub slot: u32,
    /// Uniform world scale multiplier.
    pub scale: f32,
    /// Local `(right, forward, up)` offset applied in the entity's orthonormal basis.
    pub offset: Vec3,
    /// Procedural vertex-shader animation rig.
    pub rig: AnimRig,
    /// Optional soft ground contact shadow disc radius (metres).
    pub shadow_radius: Option<f32>,
    /// Skip replacing a ped while seated inside a vehicle (restoring its alpha to 255).
    pub skip_in_vehicle: bool,
    /// Skip drawing when a static map surface or vehicle blocks line-of-sight from the camera.
    pub occlusion_cull: bool,
    /// Hide the underlying GTA entity with `set_alpha(0)` while replaced, restoring `255` on exit.
    pub hide_original: bool,
    /// Maximum distance from the player (metres) at which entities are replaced.
    pub max_distance: f32,
    /// Skeleton-driven rig index from [`ModelReplacer::register_bone_rig_file`] (peds only), or
    /// [`NO_BONE_RIG`]. When set, the mesh follows the ped's live skeleton bone by bone.
    pub bone_rig: u32,
}

/// [`MeshSpec::bone_rig`] value for "no skeleton-driven rig".
pub const NO_BONE_RIG: u32 = u32::MAX;

impl MeshSpec {
    /// Generic rigid mesh replacement (suitable for vehicles or props).
    pub const fn new(slot: u32) -> Self {
        Self {
            slot,
            scale: 1.0,
            offset: Vec3::ZERO,
            rig: AnimRig::None,
            shadow_radius: None,
            skip_in_vehicle: false,
            occlusion_cull: true,
            hide_original: true,
            max_distance: 160.0,
            bone_rig: NO_BONE_RIG,
        }
    }

    /// Ped-tuned mesh replacement following `scene3d`'s conventions (`-1.0m` feet offset,
    /// `Humanoid6Bone` rig, `0.62m` ground shadow, in-vehicle skip, LOS occlusion culling).
    pub const fn ped(slot: u32) -> Self {
        Self {
            slot,
            scale: 1.0,
            offset: Vec3::new(0.0, 0.0, -1.0),
            rig: AnimRig::Humanoid6Bone,
            shadow_radius: Some(0.62),
            skip_in_vehicle: true,
            occlusion_cull: true,
            hide_original: true,
            max_distance: 75.0,
            bone_rig: NO_BONE_RIG,
        }
    }

    /// Vehicle-tuned mesh replacement (rigid by default, 240m range, no in-vehicle skip).
    pub const fn vehicle(slot: u32) -> Self {
        Self {
            slot,
            scale: 1.0,
            offset: Vec3::ZERO,
            rig: AnimRig::None,
            shadow_radius: None,
            skip_in_vehicle: false,
            occlusion_cull: false,
            hide_original: true,
            max_distance: 240.0,
            bone_rig: NO_BONE_RIG,
        }
    }

    pub const fn with_scale(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }

    pub const fn with_offset(mut self, offset: Vec3) -> Self {
        self.offset = offset;
        self
    }

    pub const fn with_rig(mut self, rig: AnimRig) -> Self {
        self.rig = rig;
        self
    }

    pub const fn with_shadow(mut self, radius: Option<f32>) -> Self {
        self.shadow_radius = radius;
        self
    }

    pub const fn with_skip_in_vehicle(mut self, skip: bool) -> Self {
        self.skip_in_vehicle = skip;
        self
    }

    pub const fn with_occlusion_cull(mut self, cull: bool) -> Self {
        self.occlusion_cull = cull;
        self
    }

    pub const fn with_hide_original(mut self, hide: bool) -> Self {
        self.hide_original = hide;
        self
    }

    pub const fn with_max_distance(mut self, max_distance: f32) -> Self {
        self.max_distance = max_distance;
        self
    }

    /// Drives the mesh with a skeleton rig from [`ModelReplacer::register_bone_rig_file`].
    pub const fn with_bone_rig(mut self, rig: u32) -> Self {
        self.bone_rig = rig;
        self
    }
}

/// What a matched [`Target`] is replaced with.
#[derive(Clone, Debug)]
pub enum Replacement {
    /// Replace with another in-game model via archetype redirection (+ optional forced clothing).
    InGame {
        model: Model,
        clothing: ForcedClothing,
    },
    /// Replace with a single external `.glb` mesh rendered via [`crate::scene3d`].
    ExternalMesh(MeshSpec),
    /// Replace with one of several external `.glb` meshes, deterministically chosen per entity.
    ExternalMeshPool(Vec<MeshSpec>),
}

impl Replacement {
    pub fn is_in_game(&self) -> bool {
        matches!(self, Replacement::InGame { .. })
    }

    pub fn is_external(&self) -> bool {
        matches!(
            self,
            Replacement::ExternalMesh(_) | Replacement::ExternalMeshPool(_)
        )
    }

    fn pick_mesh(&self, seed: usize) -> Option<&MeshSpec> {
        match self {
            Replacement::ExternalMesh(spec) => Some(spec),
            Replacement::ExternalMeshPool(pool) if !pool.is_empty() => {
                Some(&pool[seed % pool.len()])
            }
            _ => None,
        }
    }
}

/// A single model replacement rule pairing a [`Target`] with a [`Replacement`].
#[derive(Clone, Debug)]
pub struct Rule {
    pub target: Target,
    pub replacement: Replacement,
}

impl Rule {
    pub fn in_game(target: Target, model: Model, clothing: ForcedClothing) -> Self {
        Self {
            target,
            replacement: Replacement::InGame { model, clothing },
        }
    }

    pub fn external_mesh(target: Target, spec: MeshSpec) -> Self {
        Self {
            target,
            replacement: Replacement::ExternalMesh(spec),
        }
    }

    pub fn external_mesh_pool(target: Target, specs: Vec<MeshSpec>) -> Self {
        Self {
            target,
            replacement: Replacement::ExternalMeshPool(specs),
        }
    }
}

/// Returns the conventional external `.glb` models folder: `<game>/mods/models/`.
pub fn models_folder() -> String {
    let mut base = crate::files::game_folder();
    if !base.is_empty() && !base.ends_with('\\') && !base.ends_with('/') {
        base.push('\\');
    }
    base.push_str("mods\\models\\");
    base
}

/// Lists `.glb` filenames found inside `<game>/mods/models/`, sorted alphabetically.
pub fn discover_glb_files() -> Vec<String> {
    let folder = models_folder();
    let wide = utf16_path(&folder);
    let Some(entries) = sys::list_dir(&wide) else {
        return Vec::new();
    };
    let mut out: Vec<String> = entries
        .into_iter()
        .filter(|e| !e.is_dir && has_glb_extension(&e.name))
        .map(|e| e.name)
        .collect();
    out.sort();
    out
}

/// Resolves a `.glb` path: absolute paths (`C:\...`, `\\...`, `/...`) are kept as-is;
/// relative paths are resolved under `<game>/mods/models/` (or `<game>/mods/` if prefixed
/// with `mods/` or `mods\`).
pub fn resolve_glb_path(path: &str) -> String {
    let p = path.trim();
    if is_absolute_path(p) {
        return String::from(p);
    }
    let clean = p.trim_start_matches(['/', '\\']);
    if clean.starts_with("mods/") || clean.starts_with("mods\\") {
        let mut base = crate::files::game_folder();
        if !base.is_empty() && !base.ends_with('\\') && !base.ends_with('/') {
            base.push('\\');
        }
        base.push_str(&clean.replace('/', "\\"));
        base
    } else {
        let mut base = models_folder();
        base.push_str(&clean.replace('/', "\\"));
        base
    }
}

/// Reads a `.glb` file from disk (relative to `<game>/mods/models/` or absolute) and uploads it
/// to `scene3d` slot `slot`.
pub fn load_glb_file(path: &str, slot: u32) -> Result<()> {
    let full = resolve_glb_path(path);
    let bytes = read_glb_logged(&full)?;
    scene3d::register_glb(slot, &bytes)
}

#[derive(Default)]
struct ClothingState {
    gen: u32,
    applying: Vec<ScriptHandle>,
    dressed: Vec<(ScriptHandle, u32)>,
    failed: Vec<(ScriptHandle, u32)>,
    /// NPC-model peds already dressed in their model's default outfit `(handle, gen, at_ms)` before
    /// custom items are layered on top (without it a forced outfit can leave the face or body
    /// missing on a non-protagonist model).
    primed: Vec<(ScriptHandle, u32, u64)>,
    model_outfits: Vec<(Model, Option<u32>, ModelOutfit)>,
    /// A cutscene was playing on the last enforcement (everyone is re-dressed once it ends).
    in_cutscene: bool,
}

impl ClothingState {
    fn bump(&mut self) {
        self.gen = self.gen.wrapping_add(1).max(1);
        self.dressed.clear();
        self.failed.clear();
        self.primed.clear();
    }
}

/// How long a primed NPC-model ped keeps its default outfit before custom items go on.
const PRIME_SETTLE_MS: u64 = 400;

/// Shared model replacement engine handling both in-game archetype/outfit swaps and external
/// `.glb` mesh overlays.
pub struct ModelReplacer {
    enabled: bool,
    base_slot: u32,
    next_slot: u32,
    loaded_meshes: Vec<(String, u32)>,
    rules: Vec<Rule>,
    swapped_player: bool,
    redirected_count: usize,
    submitted_external: bool,
    last_instance_count: usize,
    hidden_entities: Vec<ScriptHandle>,
    clothing: Rc<RefCell<ClothingState>>,
    time: f32,
    in_game_timer: f32,
    instances: Vec<Instance>,
    bone_rigs: Vec<(String, BoneRig)>,
}

impl Default for ModelReplacer {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelReplacer {
    /// Creates a new replacer allocating `.glb` slots starting at [`DEFAULT_BASE_SLOT`] (`32`).
    pub fn new() -> Self {
        Self::with_base_slot(DEFAULT_BASE_SLOT)
    }

    /// Creates a new replacer allocating `.glb` slots starting at `base_slot` (`0..64`).
    pub fn with_base_slot(base_slot: u32) -> Self {
        let clamped = base_slot.min(MAX_SLOTS.saturating_sub(1));
        Self {
            enabled: false,
            base_slot: clamped,
            next_slot: clamped,
            loaded_meshes: Vec::new(),
            rules: Vec::new(),
            swapped_player: false,
            redirected_count: 0,
            submitted_external: false,
            last_instance_count: 0,
            hidden_entities: Vec::new(),
            clothing: Rc::new(RefCell::new(ClothingState {
                gen: 1,
                ..ClothingState::default()
            })),
            time: 0.0,
            in_game_timer: 0.0,
            instances: Vec::with_capacity(64),
            bone_rigs: Vec::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    pub fn rules_mut(&mut self) -> &mut Vec<Rule> {
        &mut self.rules
    }

    pub fn redirected_count(&self) -> usize {
        self.redirected_count
    }

    pub fn dressed_count(&self) -> usize {
        self.clothing.borrow().dressed.len()
    }

    pub fn active_mesh_instances(&self) -> usize {
        self.last_instance_count
    }

    pub fn has_external_rules(&self) -> bool {
        self.rules.iter().any(|r| r.replacement.is_external())
    }

    pub fn has_in_game_rules(&self) -> bool {
        self.rules.iter().any(|r| r.replacement.is_in_game())
    }

    /// Registers an in-memory `.glb` under `key`, reusing its slot if already registered.
    pub fn register_glb_bytes(&mut self, key: &str, bytes: &[u8]) -> Result<u32> {
        if let Some(&(_, slot)) = self.loaded_meshes.iter().find(|(k, _)| k == key) {
            return Ok(slot);
        }
        if self.next_slot >= MAX_SLOTS {
            return Err(Error::Refused("no free scene3d mesh slots remaining"));
        }
        let slot = self.next_slot;
        scene3d::register_glb(slot, bytes)?;
        self.next_slot += 1;
        self.loaded_meshes.push((String::from(key), slot));
        Ok(slot)
    }

    /// Loads a `.glb` file from disk (relative to `<game>/mods/models/` or absolute) and caches
    /// its allocated `scene3d` slot.
    pub fn register_glb_file(&mut self, path: &str) -> Result<u32> {
        let key = resolve_glb_path(path);
        if let Some(&(_, slot)) = self.loaded_meshes.iter().find(|(k, _)| k == &key) {
            return Ok(slot);
        }
        if self.next_slot >= MAX_SLOTS {
            return Err(Error::Refused("no free scene3d mesh slots remaining"));
        }
        let slot = self.next_slot;
        load_glb_file(&key, slot)?;
        self.next_slot += 1;
        self.loaded_meshes.push((key, slot));
        Ok(slot)
    }

    /// Resets the dynamic slot cursor back to `base_slot` (clears cached path→slot mappings).
    pub fn reset_mesh_slots(&mut self) {
        self.next_slot = self.base_slot;
        self.loaded_meshes.clear();
        self.bone_rigs.clear();
    }

    /// Loads a skinned `.glb` (relative to `<game>/mods/models/` or absolute), splits it into
    /// bone-driven segments ([`BoneRig`]) registered in consecutive `scene3d` slots, and returns
    /// the rig index for [`MeshSpec::with_bone_rig`]. Cached per `(path, scale)`.
    pub fn register_bone_rig_file(&mut self, path: &str, scale: f32) -> Result<u32> {
        let mut next = self.next_slot;
        let rig = self.register_bone_rig_file_with(path, scale, &mut |asset: &GlbAsset, piece: &SegmentPiece| {
            if next >= MAX_SLOTS {
                return Err(Error::Refused("no free scene3d mesh slots remaining"));
            }
            scene3d::register_glb(next, &crate::bone_rig::segment_glb(asset, piece))?;
            next += 1;
            Ok(next - 1)
        })?;
        self.next_slot = next;
        if let Some((_, r)) = self.bone_rigs.get_mut(rig as usize) {
            if r.axes_slot == u32::MAX
                && self.next_slot < MAX_SLOTS
                && scene3d::register_glb(self.next_slot, &crate::bone_rig::axes_glb()).is_ok()
            {
                r.axes_slot = self.next_slot;
                self.next_slot += 1;
            }
        }
        Ok(rig)
    }

    /// Like [`Self::register_bone_rig_file`], with each segment mesh registered by `register`
    /// (given the parsed file and the segment's piece of it; returns the mesh id it used), e.g.
    /// into a mod's own renderer. Logs which joints were recognised and which extra bones follow
    /// which bone.
    pub fn register_bone_rig_file_with(
        &mut self,
        path: &str,
        scale: f32,
        register: &mut dyn FnMut(&GlbAsset, &SegmentPiece) -> Result<u32>,
    ) -> Result<u32> {
        let key = alloc::format!("{}@{:.4}", resolve_glb_path(path), scale);
        if let Some(i) = self.bone_rigs.iter().position(|(k, _)| *k == key) {
            return Ok(i as u32);
        }
        let full = resolve_glb_path(path);
        let bytes = read_glb_logged(&full)?;
        let asset = GlbAsset::from_bytes_with_coords(&bytes, crate::glb::CoordSystem::GltfYUp).map_err(|e| {
            crate::log!("bone_rig: '{full}' can't be read: {e}");
            Error::InvalidArgument("invalid .glb / .vrm mesh")
        })?;
        drop(bytes);
        let (mut rig, pieces) = BoneRig::build_pieces(&asset, scale).map_err(|e| {
            crate::log!("bone_rig: '{full}' can't be rigged: {e:?}");
            Error::Refused("the .glb has no usable skin")
        })?;
        crate::log!("bone_rig: '{full}' rig {}", rig.report);
        for (seg, piece) in rig.segments.iter_mut().zip(pieces.iter()) {
            seg.slot = register(&asset, piece)?;
        }
        crate::log!(
            "bone_rig: '{full}' -> {} segments ({})",
            rig.segments.len(),
            rig.segments
                .iter()
                .map(|s| alloc::format!("{}:{}v@{}", crate::glb::body_bone_name(s.bone_id).unwrap_or("?"), s.verts, s.slot))
                .collect::<Vec<_>>()
                .join(" ")
        );
        self.bone_rigs.push((key, rig));
        Ok((self.bone_rigs.len() - 1) as u32)
    }

    /// Forces all peds to re-evaluate forced clothing on the next tick.
    pub fn bump_clothing(&mut self) {
        self.clothing.borrow_mut().bump();
    }

    /// Enables or disables replacement, applying or restoring redirects and hidden entities.
    pub fn set_enabled(&mut self, g: &Game<'_>, enabled: bool) {
        self.enabled = enabled;
        if enabled {
            self.apply_redirects(g);
            self.in_game_timer = 0.0;
            self.enforce_in_game(g);
        } else {
            self.restore(g);
        }
    }

    /// Replaces the entire rule list and re-applies if enabled.
    pub fn set_rules(&mut self, g: &Game<'_>, rules: Vec<Rule>) {
        let was_enabled = self.enabled;
        if was_enabled {
            self.restore(g);
        }
        self.rules = rules;
        self.bump_clothing();
        if was_enabled {
            self.enabled = true;
            self.apply_redirects(g);
            self.in_game_timer = 0.0;
            self.enforce_in_game(g);
        }
    }

    /// Applies all in-game archetype redirects defined by the current rules.
    pub fn apply_redirects(&mut self, g: &Game<'_>) {
        let mut total = 0usize;
        for rule in &self.rules {
            let Replacement::InGame { model: to, .. } = rule.replacement else {
                continue;
            };
            let _ = g.request_model(to);
            match &rule.target {
                Target::Model(from) if *from != to => match g.redirect_model(*from, to) {
                    Ok(()) => total += 1,
                    Err(e) => crate::log!("replace: redirect {from} -> {to} failed: {e}"),
                },
                Target::Models(list) => {
                    for &from in list {
                        if from != to && g.redirect_model(from, to).is_ok() {
                            total += 1;
                        }
                    }
                }
                Target::AllPeds { exclude } => match g.redirect_all_peds(to, exclude) {
                    Ok(n) => total += n,
                    Err(e) => crate::log!("replace: redirect_all_peds -> {to} failed: {e}"),
                },
                Target::AllVehicles { exclude } => {
                    for v in g.vehicle_models() {
                        if v.model != to
                            && !exclude.contains(&v.model)
                            && g.redirect_model(v.model, to).is_ok()
                        {
                            total += 1;
                        }
                    }
                }
                Target::Entity(_) | Target::Model(_) => {}
            }
        }
        self.redirected_count = total;
    }

    /// Undoes all redirects, restores the player model if swapped, restores alpha on all entities
    /// hidden by external mesh rules, and clears `scene3d` if this replacer submitted instances.
    pub fn restore(&mut self, g: &Game<'_>) {
        {
            let mut cs = self.clothing.borrow_mut();
            cs.dressed.clear();
            cs.failed.clear();
            cs.primed.clear();
        }
        self.redirected_count = 0;
        g.restore_all_models();
        if self.swapped_player {
            self.swapped_player = false;
            if g.player_model_changed() {
                let _ = g.restore_player_model();
            }
        }
        for handle in self.hidden_entities.drain(..) {
            if let Ok(ent) = g.entity_from_handle(handle) {
                let _ = ent.reset_alpha();
            }
        }
        self.last_instance_count = 0;
        if self.submitted_external {
            self.submitted_external = false;
            scene3d::clear();
        }
    }

    /// Advances both in-game and external `.glb` replacements. Call once per frame (`g.every(0, ...)`
    /// when external meshes are used, or at any cadence for in-game-only rules).
    pub fn tick(&mut self, g: &Game<'_>, dt: f32) {
        if !self.enabled {
            return;
        }
        self.time += dt;

        // Throttle in-game redirect / live player / outfit enforcement to ~10 Hz.
        self.in_game_timer -= dt;
        if self.in_game_timer <= 0.0 {
            self.in_game_timer = 0.10;
            if self.has_in_game_rules() {
                self.enforce_in_game(g);
            }
        }

        if self.has_external_rules() {
            self.instances.clear();
            let mut buf = core::mem::take(&mut self.instances);
            self.collect_instances_inner(g, &mut buf);
            self.last_instance_count = buf.len();
            let cam = SceneCamera::from_game(g);
            scene3d::submit(&cam, &buf);
            self.submitted_external = true;
            self.instances = buf;
        } else if self.submitted_external {
            self.submitted_external = false;
            self.last_instance_count = 0;
            scene3d::clear();
        }
    }

    /// Runs in-game enforcement and appends external `.glb` [`Instance`]s into `out` without
    /// calling [`crate::scene3d::submit`]. Useful when a mod combines rule-based replacements with
    /// custom procedural 3D instances in a single `scene3d::submit` call.
    pub fn collect_instances(&mut self, g: &Game<'_>, dt: f32, out: &mut Vec<Instance>) {
        if !self.enabled {
            return;
        }
        self.time += dt;
        self.in_game_timer -= dt;
        if self.in_game_timer <= 0.0 {
            self.in_game_timer = 0.10;
            if self.has_in_game_rules() {
                self.enforce_in_game(g);
            }
        }
        if self.has_external_rules() {
            let before = out.len();
            self.collect_instances_inner(g, out);
            self.last_instance_count = out.len().saturating_sub(before);
        }
    }

    fn enforce_in_game(&mut self, g: &Game<'_>) {
        if self.redirected_count == 0 && self.has_in_game_rules() {
            self.apply_redirects(g);
        }
        if g.cutscene_active() {
            self.clothing.borrow_mut().in_cutscene = true;
            return;
        }
        {
            // A cutscene dresses its actors itself: put the forced clothing back afterwards.
            let mut cs = self.clothing.borrow_mut();
            if cs.in_cutscene {
                cs.in_cutscene = false;
                cs.dressed.clear();
                cs.failed.clear();
                cs.primed.clear();
            }
        }

        let gen = self.clothing.borrow().gen;

        if let Ok(me) = g.player() {
            if let Ok(cur) = me.model() {
                if let Some(to) = self.rules.iter().find_map(|r| match &r.replacement {
                    Replacement::InGame { model: to, .. }
                        if r.target.matches_model(cur, EntityKind::Ped, Some(*to)) =>
                    {
                        Some(*to)
                    }
                    _ => None,
                }) {
                    if me.vehicle().ok().flatten().is_none() {
                        match g.set_player_model(to) {
                            Ok(()) => {
                                self.swapped_player = true;
                                let mut cs = self.clothing.borrow_mut();
                                cs.dressed.clear();
                                cs.primed.clear();
                                crate::log!("replace: swapped live player {cur} -> {to}");
                            }
                            Err(Error::ModelStreaming) => {}
                            Err(e) => crate::log!("replace: live player swap failed: {e}"),
                        }
                    }
                    return;
                }

                if let Some(clothing) = self.rules.iter().find_map(|r| match &r.replacement {
                    Replacement::InGame { model: to, clothing }
                        if *to == cur && !clothing.is_none() =>
                    {
                        Some(clothing.clone())
                    }
                    _ => None,
                }) {
                    enforce_clothing_on_ped(g, &self.clothing, &me, &clothing, gen);
                }
            }
        }

        let any_clothing = self.rules.iter().any(|r| {
            matches!(&r.replacement, Replacement::InGame { clothing, .. } if !clothing.is_none())
        });
        if any_clothing {
            if let Ok(peds) = g.nearby_peds(60.0) {
                for p in peds {
                    let Ok(m) = p.entity().model() else { continue };
                    if let Some(clothing) = self.rules.iter().find_map(|r| match &r.replacement {
                        Replacement::InGame { model: to, clothing }
                            if *to == m && !clothing.is_none() =>
                        {
                            Some(clothing.clone())
                        }
                        _ => None,
                    }) {
                        enforce_clothing_on_ped(g, &self.clothing, &p, &clothing, gen);
                    }
                }
            }
        }
    }

    fn collect_instances_inner(&mut self, g: &Game<'_>, out: &mut Vec<Instance>) {
        if g.cutscene_active() {
            return;
        }
        let Ok(me) = g.player() else { return };
        let Ok(my_pos) = me.position() else { return };
        let cam_pos = g.rendered_camera().position;
        let me_ent: &Entity<'_> = &me;

        // Maximum entities we hide at once (GTA's entity-alpha table holds 96 entries total).
        const MAX_HIDDEN_ALPHA: usize = 80;

        let mut still_hidden: Vec<ScriptHandle> = Vec::new();
        let mut max_ped_dist = 0.0f32;
        let mut max_veh_dist = 0.0f32;
        let mut max_obj_dist = 0.0f32;

        // 0. Direct entity-handle rules (O(1), no pool scanning or extra handle allocation).
        for rule in &self.rules {
            let Target::Entity(target_handle) = rule.target else {
                continue;
            };
            let seed = (target_handle.0[0] as usize).wrapping_mul(2654435761) >> 16;
            let Some(spec) = rule.replacement.pick_mesh(seed) else {
                continue;
            };
            if out.len() >= MAX_INSTANCES {
                break;
            }
            if let Some(ped) = g.ped_from_handle(target_handle) {
                if ped.health().is_ok_and(|hp| hp <= 0)
                    || (spec.skip_in_vehicle && ped.vehicle().ok().flatten().is_some())
                {
                    let _ = ped.reset_alpha();
                    continue;
                }
                if spec.hide_original && still_hidden.len() < MAX_HIDDEN_ALPHA {
                    let _ = ped.set_alpha(0);
                    still_hidden.push(target_handle);
                }
                let (Ok(pos), Ok([right, fwd, up])) = (ped.position(), ped.basis()) else {
                    continue;
                };
                if pos.distance(my_pos) > spec.max_distance {
                    continue;
                }
                if spec.occlusion_cull
                    && is_occluded(g, cam_pos, pos + Vec3::new(0.0, 0.0, 0.45), me_ent)
                {
                    continue;
                }
                let speed = ped.speed().unwrap_or(0.0);
                let world_pos = apply_local_offset(pos, right, fwd, up, spec.offset);
                push_mesh_instance(
                    out, spec, world_pos, right, fwd, up, speed, self.time, seed,
                );
            } else if let Ok(ent) = g.entity_from_handle(target_handle) {
                if spec.hide_original && still_hidden.len() < MAX_HIDDEN_ALPHA {
                    let _ = ent.set_alpha(0);
                    still_hidden.push(target_handle);
                }
                let (Ok(pos), Ok([right, fwd, up])) = (ent.position(), ent.basis()) else {
                    continue;
                };
                if pos.distance(my_pos) > spec.max_distance {
                    continue;
                }
                if spec.occlusion_cull && is_occluded(g, cam_pos, pos, me_ent) {
                    continue;
                }
                let speed = ent.speed().unwrap_or(0.0);
                let world_pos = apply_local_offset(pos, right, fwd, up, spec.offset);
                push_mesh_instance(
                    out, spec, world_pos, right, fwd, up, speed, self.time, seed,
                );
            }
        }

        for rule in &self.rules {
            if matches!(rule.target, Target::Entity(_)) {
                continue;
            }
            let Some(spec) = rule.replacement.pick_mesh(0) else {
                continue;
            };
            if rule.target.targets_peds() {
                max_ped_dist = max_ped_dist.max(spec.max_distance);
            }
            if rule.target.targets_vehicles() {
                max_veh_dist = max_veh_dist.max(spec.max_distance);
            }
            if rule.target.targets_objects() {
                max_obj_dist = max_obj_dist.max(spec.max_distance);
            }
        }

        // 1. Peds (including the player ped if matched by a rule).
        // IMPORTANT: Check `model()` (a pure memory read) BEFORE calling `handle()`, because
        // `Entity::handle()` allocates a script GUID in GTA's 4096-slot handle table.
        if max_ped_dist > 0.0 {
            let mut peds = g.peds_near(my_pos, max_ped_dist);
            if let Ok(my_model) = me.model() {
                if self.find_external_spec_for_model(my_model, EntityKind::Ped, 0).is_some() {
                    if let Ok(my_handle) = me.handle() {
                        if !peds.iter().any(|p| p.model().ok() == Some(my_model) && p.handle().ok() == Some(my_handle)) {
                            if let Some(p) = g.ped_from_handle(my_handle) {
                                peds.push(p);
                            }
                        }
                    }
                }
            }
            for (idx, ped) in peds.into_iter().enumerate() {
                if out.len() >= MAX_INSTANCES {
                    break;
                }
                let Ok(model) = ped.model() else { continue };
                if self.find_external_spec_for_model(model, EntityKind::Ped, 0).is_none() {
                    continue;
                }
                let Ok(handle) = ped.handle() else { continue };
                let seed = (handle.0[0] as usize).wrapping_mul(2654435761) >> 16;
                let Some(spec) = self.find_external_spec_for_model(model, EntityKind::Ped, seed) else {
                    continue;
                };
                if ped.health().is_ok_and(|hp| hp <= 0) {
                    if self.hidden_entities.contains(&handle) {
                        let _ = ped.reset_alpha();
                    }
                    continue;
                }
                if spec.skip_in_vehicle && ped.vehicle().ok().flatten().is_some() {
                    if self.hidden_entities.contains(&handle) {
                        let _ = ped.reset_alpha();
                    }
                    continue;
                }
                if spec.hide_original && still_hidden.len() < MAX_HIDDEN_ALPHA {
                    let _ = ped.set_alpha(0);
                    still_hidden.push(handle);
                }
                let (Ok(pos), Ok([right, fwd, up])) = (ped.position(), ped.basis()) else {
                    continue;
                };
                if pos.distance(my_pos) > spec.max_distance {
                    continue;
                }
                if spec.occlusion_cull
                    && is_occluded(g, cam_pos, pos + Vec3::new(0.0, 0.0, 0.45), me_ent)
                {
                    continue;
                }
                let speed = ped.speed().unwrap_or(0.0);
                let world_pos = apply_local_offset(pos, right, fwd, up, spec.offset);
                let rig_idx = spec.bone_rig as usize;
                if rig_idx < self.bone_rigs.len() {
                    let spec = spec.clone();
                    if let Some(radius) = spec.shadow_radius {
                        if radius > 0.0 && out.len() + 1 < MAX_INSTANCES {
                            out.push(Instance::ground_shadow(world_pos, radius).with_basis(right, fwd, up));
                        }
                    }
                    if self.bone_rigs[rig_idx].1.push_instances(out, &ped, MAX_INSTANCES) > 0 {
                        continue;
                    }
                    push_mesh_instance(out, &spec, world_pos, right, fwd, up, speed, self.time, seed ^ idx);
                    continue;
                }
                push_mesh_instance(
                    out,
                    spec,
                    world_pos,
                    right,
                    fwd,
                    up,
                    speed,
                    self.time,
                    seed ^ idx,
                );
            }
        }

        // 2. Vehicles
        if max_veh_dist > 0.0 {
            if let Ok(vehs) = g.entities_near(EntityKind::Vehicle, my_pos, max_veh_dist) {
                for ent in vehs {
                    if out.len() >= MAX_INSTANCES {
                        break;
                    }
                    let Ok(model) = ent.model() else { continue };
                    if self.find_external_spec_for_model(model, EntityKind::Vehicle, 0).is_none() {
                        continue;
                    }
                    let Ok(handle) = ent.handle() else { continue };
                    let seed = (handle.0[0] as usize).wrapping_mul(2654435761) >> 16;
                    let Some(spec) = self.find_external_spec_for_model(model, EntityKind::Vehicle, seed)
                    else {
                        continue;
                    };
                    if spec.hide_original && still_hidden.len() < MAX_HIDDEN_ALPHA {
                        let _ = ent.set_alpha(0);
                        still_hidden.push(handle);
                    }
                    let (Ok(pos), Ok([right, fwd, up])) = (ent.position(), ent.basis()) else {
                        continue;
                    };
                    if pos.distance(my_pos) > spec.max_distance {
                        continue;
                    }
                    if spec.occlusion_cull && is_occluded(g, cam_pos, pos, me_ent) {
                        continue;
                    }
                    let speed = ent.speed().unwrap_or(0.0);
                    let world_pos = apply_local_offset(pos, right, fwd, up, spec.offset);
                    push_mesh_instance(
                        out, spec, world_pos, right, fwd, up, speed, self.time, seed,
                    );
                }
            }
        }

        // 3. Objects / Props
        if max_obj_dist > 0.0 {
            for obj in g.objects_near(my_pos, max_obj_dist) {
                if out.len() >= MAX_INSTANCES {
                    break;
                }
                let Ok(model) = obj.model() else { continue };
                if self.find_external_spec_for_model(model, EntityKind::Object, 0).is_none() {
                    continue;
                }
                let Ok(handle) = obj.handle() else { continue };
                let seed = (handle.0[0] as usize).wrapping_mul(2654435761) >> 16;
                let Some(spec) = self.find_external_spec_for_model(model, EntityKind::Object, seed)
                else {
                    continue;
                };
                if spec.hide_original && still_hidden.len() < MAX_HIDDEN_ALPHA {
                    let _ = obj.set_alpha(0);
                    still_hidden.push(handle);
                }
                let (Ok(pos), Ok([right, fwd, up])) = (obj.position(), obj.basis()) else {
                    continue;
                };
                if pos.distance(my_pos) > spec.max_distance {
                    continue;
                }
                if spec.occlusion_cull && is_occluded(g, cam_pos, pos, me_ent) {
                    continue;
                }
                let world_pos = apply_local_offset(pos, right, fwd, up, spec.offset);
                push_mesh_instance(out, spec, world_pos, right, fwd, up, 0.0, self.time, seed);
            }
        }

        // Restore alpha on any entity that was hidden last frame but is no longer matched.
        for prev in &self.hidden_entities {
            if !still_hidden.contains(prev) {
                if let Ok(ent) = g.entity_from_handle(*prev) {
                    let _ = ent.reset_alpha();
                }
            }
        }
        self.hidden_entities = still_hidden;
    }

    fn find_external_spec_for_model(
        &self,
        model: Model,
        kind: EntityKind,
        seed: usize,
    ) -> Option<&MeshSpec> {
        for rule in &self.rules {
            if !rule.replacement.is_external() {
                continue;
            }
            if rule.target.matches_model(model, kind, None) {
                return rule.replacement.pick_mesh(seed);
            }
        }
        None
    }
}

fn apply_local_offset(pos: Vec3, right: Vec3, fwd: Vec3, up: Vec3, offset: Vec3) -> Vec3 {
    pos + right * offset.x + fwd * offset.y + up * offset.z
}

fn push_mesh_instance(
    out: &mut Vec<Instance>,
    spec: &MeshSpec,
    pos: Vec3,
    right: Vec3,
    fwd: Vec3,
    up: Vec3,
    speed: f32,
    time: f32,
    seed: usize,
) {
    if let Some(radius) = spec.shadow_radius {
        if radius > 0.0 && out.len() + 1 < MAX_INSTANCES {
            out.push(Instance::ground_shadow(pos, radius).with_basis(right, fwd, up));
        }
    }
    if out.len() >= MAX_INSTANCES {
        return;
    }
    let phase_seed = (seed & 0xFF) as f32 * 0.37;
    let (phase, amp) = match spec.rig {
        AnimRig::None => (0.0, 0.0),
        AnimRig::Humanoid6Bone => {
            let amp = (speed / 4.5).clamp(0.0, 1.0);
            let phase = if speed > 0.25 {
                time * (5.2 + speed * 1.35) + phase_seed
            } else {
                0.0
            };
            (phase, amp)
        }
        AnimRig::QuadrupedGallop => {
            let phase = if speed > 0.35 {
                time * (3.5 + speed * 0.85) + phase_seed
            } else {
                time * 1.6 + phase_seed
            };
            (phase, 1.0)
        }
    };
    let inst = Instance::new(spec.slot, pos, spec.scale)
        .with_basis(right, fwd, up)
        .with_anim(spec.rig, phase, amp);
    out.push(inst);
}

/// Returns `true` if a static map surface or vehicle blocks line-of-sight from `cam_pos` to `target`.
pub fn is_occluded(g: &Game<'_>, cam_pos: Vec3, target: Vec3, ignore: &Entity<'_>) -> bool {
    let dist = cam_pos.distance(target);
    if dist < 1.2 {
        return false;
    }
    let hits = Hits::MAP | Hits::VEHICLES;
    match g.raycast(cam_pos, target, hits, Some(ignore)) {
        Ok(Some(hit)) => cam_pos.distance(hit.position) + 0.65 < dist,
        _ => false,
    }
}

fn get_or_stream_model_outfit(
    g: &Game<'_>,
    cs: &Rc<RefCell<ClothingState>>,
    model: Model,
    asset: Option<u32>,
) -> Option<ModelOutfit> {
    if let Some(&(_, _, mo)) = cs
        .borrow()
        .model_outfits
        .iter()
        .find(|&&(m, a, _)| m == model && a == asset)
    {
        return Some(mo);
    }
    let res = match asset {
        None => ModelOutfit::default_for(g, model),
        Some(h) => ModelOutfit::asset_for(g, model, h),
    };
    match res {
        Ok(mo) => {
            cs.borrow_mut().model_outfits.push((model, asset, mo));
            Some(mo)
        }
        Err(e) => {
            crate::log!("replace: model outfit stream failed for {model}: {e}");
            None
        }
    }
}

fn enforce_clothing_on_ped(
    g: &Game<'_>,
    cs: &Rc<RefCell<ClothingState>>,
    ped: &Ped<'_>,
    clothing: &ForcedClothing,
    gen: u32,
) {
    let Ok(handle) = ped.entity().handle() else { return };
    {
        let s = cs.borrow();
        if s.applying.contains(&handle) || s.failed.contains(&(handle, gen)) {
            return;
        }
        if s.dressed.contains(&(handle, gen)) {
            if matches!(
                clothing,
                ForcedClothing::ModelDefault(_) | ForcedClothing::ModelAsset(_, _)
            ) {
                return;
            }
            let is_player =
                g.player().ok().and_then(|p| p.entity().handle().ok()) == Some(handle);
            if !is_player || ped_matches_clothing(g, ped, clothing) {
                return;
            }
        }
    }

    if let ForcedClothing::ModelDefault(model) | ForcedClothing::ModelAsset(model, _) = clothing {
        // A model's own outfit only fits that model.
        if ped.entity().model().ok() != Some(*model) {
            return;
        }
        let asset = match clothing {
            ForcedClothing::ModelAsset(_, h) => Some(*h),
            _ => None,
        };
        let Some(mo) = get_or_stream_model_outfit(g, cs, *model, asset) else {
            let mut s = cs.borrow_mut();
            s.failed.retain(|&(h, _)| h != handle);
            s.failed.push((handle, gen));
            return;
        };
        if !mo.is_loaded() {
            return;
        }
        if matches!(mo.apply_now(ped), Ok(true)) {
            let mut s = cs.borrow_mut();
            s.dressed.retain(|&(h, _)| h != handle);
            s.dressed.push((handle, gen));
        }
        return;
    }

    // Custom items on a non-protagonist model: dress the ped in its model's default outfit first so
    // the base face, head and body load, let it settle, then layer the items on top.
    if let Ok(ped_model) = ped.entity().model() {
        if !is_protagonist(ped_model) {
            let primed_at = cs
                .borrow()
                .primed
                .iter()
                .find(|&&(h, g_id, _)| h == handle && g_id == gen)
                .map(|&(_, _, at)| at);
            match primed_at {
                None => {
                    if let Some(mo) = get_or_stream_model_outfit(g, cs, ped_model, None) {
                        if mo.is_loaded() && matches!(mo.apply_now(ped), Ok(true)) {
                            let now = g.now_ms();
                            let mut s = cs.borrow_mut();
                            s.primed.retain(|&(h, _, _)| h != handle);
                            s.primed.push((handle, gen, now));
                        }
                        return;
                    }
                }
                Some(at) if g.now_ms().saturating_sub(at) < PRIME_SETTLE_MS => return,
                Some(_) => {}
            }
        }
    }

    if ped_matches_clothing(g, ped, clothing) {
        let mut s = cs.borrow_mut();
        s.dressed.retain(|&(h, _)| h != handle);
        s.dressed.push((handle, gen));
        return;
    }

    // The player is retried (a wardrobe, mission or load can briefly refuse an outfit); an NPC
    // that refuses it is left alone.
    let is_player = g.player().ok().and_then(|p| p.entity().handle().ok()) == Some(handle);
    let Ok(outfit) = Outfit::new(g) else { return };
    let added_ok = match clothing {
        ForcedClothing::None
        | ForcedClothing::ModelDefault(_)
        | ForcedClothing::ModelAsset(_, _) => false,
        ForcedClothing::OutfitHash(item) => outfit.add(g, *item).is_ok(),
        ForcedClothing::Items(items) => {
            let mut count = 0usize;
            for &it in items {
                if outfit.add(g, it).is_ok() {
                    count += 1;
                }
            }
            count > 0
        }
    };
    if !added_ok {
        outfit.release(g);
        if !is_player {
            let mut s = cs.borrow_mut();
            s.failed.retain(|&(h, _)| h != handle);
            s.failed.push((handle, gen));
        }
        return;
    }

    cs.borrow_mut().applying.push(handle);
    let cs_done = cs.clone();
    let res = outfit.apply(g, ped, move |g, r| {
        outfit.release(g);
        let mut s = cs_done.borrow_mut();
        s.applying.retain(|&h| h != handle);
        match r {
            Ok(()) => {
                s.dressed.retain(|&(h, _)| h != handle);
                s.dressed.push((handle, gen));
            }
            Err(_) => {
                if !is_player {
                    s.failed.retain(|&(h, _)| h != handle);
                    s.failed.push((handle, gen));
                }
            }
        }
        Ok(())
    });
    if res.is_err() {
        outfit.release(g);
        cs.borrow_mut().applying.retain(|&h| h != handle);
    }
}

/// Jason and Lucia: their clothing system dresses them from scratch, no default outfit needed first.
fn is_protagonist(model: Model) -> bool {
    const JASON: u64 = 0xFBF1_DAE4_1545_B75D;
    const LUCIA: u64 = 0x6B13_B6B4_3F95_9856;
    matches!(model.hash(), JASON | LUCIA)
}

fn ped_matches_clothing(g: &Game<'_>, ped: &Ped<'_>, clothing: &ForcedClothing) -> bool {
    match clothing {
        ForcedClothing::None
        | ForcedClothing::ModelDefault(_)
        | ForcedClothing::ModelAsset(_, _) => true,
        ForcedClothing::OutfitHash(item) => ped.is_wearing(item.hash).unwrap_or(false),
        ForcedClothing::Items(want) => {
            let Ok(now) = Outfit::of(g, ped) else { return false };
            let have = now.items(g);
            now.release(g);
            if have.len() != want.len() {
                return false;
            }
            want.iter()
                .all(|w| have.iter().any(|h| h.hash == w.hash && h.variant == w.variant))
        }
    }
}

fn has_glb_extension(name: &str) -> bool {
    name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".glb")
}

fn is_absolute_path(p: &str) -> bool {
    let b = p.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || p.starts_with("\\\\")
        || p.starts_with('/')
}

fn utf16_path(s: &str) -> sys::WidePath {
    let wide: Vec<u16> = s.encode_utf16().collect();
    sys::WidePath::join(&[&wide], "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn target_matching() {
        let a = Model::from_hash(0x1111);
        let b = Model::from_hash(0x2222);
        let c = Model::from_hash(0x3333);

        let t_one = Target::Model(a);
        assert!(t_one.matches_model(a, EntityKind::Ped, None));
        assert!(!t_one.matches_model(a, EntityKind::Ped, Some(a)));
        assert!(!t_one.matches_model(b, EntityKind::Ped, None));

        let t_all = Target::AllPeds { exclude: vec![b] };
        assert!(t_all.matches_model(a, EntityKind::Ped, Some(c)));
        assert!(!t_all.matches_model(b, EntityKind::Ped, Some(c)));
        assert!(!t_all.matches_model(c, EntityKind::Ped, Some(c)));
        assert!(!t_all.matches_model(a, EntityKind::Vehicle, Some(c)));

        let t_vehs = Target::AllVehicles { exclude: vec![] };
        assert!(t_vehs.matches_model(a, EntityKind::Vehicle, None));
        assert!(!t_vehs.matches_model(a, EntityKind::Ped, None));
    }

    #[test]
    fn external_mesh_pool_picks_deterministically() {
        let rep = Replacement::ExternalMeshPool(vec![
            MeshSpec::ped(32),
            MeshSpec::ped(33),
            MeshSpec::ped(34),
        ]);
        assert_eq!(rep.pick_mesh(0).unwrap().slot, 32);
        assert_eq!(rep.pick_mesh(1).unwrap().slot, 33);
        assert_eq!(rep.pick_mesh(2).unwrap().slot, 34);
        assert_eq!(rep.pick_mesh(3).unwrap().slot, 32);
    }

    #[test]
    fn glb_extension_and_paths() {
        assert!(has_glb_extension("horse.glb"));
        assert!(has_glb_extension("HORSE.GLB"));
        assert!(!has_glb_extension("horse.gltf"));
        assert!(is_absolute_path("C:\\models\\horse.glb"));
        assert!(is_absolute_path("/tmp/horse.glb"));
        assert!(!is_absolute_path("horse.glb"));
    }
}
