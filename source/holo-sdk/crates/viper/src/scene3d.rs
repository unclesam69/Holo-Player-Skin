//! Custom 3D `.glb` mesh overlay & replacement API.
//!
//! Renders glTF 2.0 (`.glb`) 3D meshes directly inside VIctory's D3D12 `Present` pass with
//! Cook-Torrance PBR lighting synced to GTA VI's live time-of-day, procedural skeletal
//! animation rigs, and soft ground contact shadows.
//!
//! Any freestanding VIper mod can embed `.glb` meshes with `include_bytes!` (or load them
//! from disk), register them into slots `0..MAX_SLOTS` via [`register_glb`], and submit
//! per-frame instances via [`submit`].
//!
//! ```ignore
//! use viper::scene3d::{self, AnimRig, Instance, SceneCamera};
//!
//! const MESH_CUSTOM: u32 = 0;
//! scene3d::register_glb(MESH_CUSTOM, include_bytes!("../assets/my_mesh.glb"))?;
//!
//! let cam = SceneCamera::from_game(g)?;
//! let inst = Instance::new(MESH_CUSTOM, pos, 1.0)
//!     .with_heading(heading)
//!     .with_anim(AnimRig::Humanoid6Bone, phase, 0.8);
//! scene3d::submit(&cam, &[inst]);
//! ```

use core::sync::atomic::{AtomicUsize, Ordering};

use viper_rt::math::Vec3;

use crate::{Error, Game, Result};

/// Maximum number of `.glb` mesh slots (`0..64`).
pub const MAX_SLOTS: u32 = 64;

/// Maximum number of instances rendered per frame.
pub const MAX_INSTANCES: usize = 256;

/// Reserved `mesh_id` for the procedural soft ground contact shadow disc.
pub const SHADOW_MESH_ID: u32 = 0xFFFF_FFFE;

/// Procedural vertex-shader animation rig applied to a mesh instance.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnimRig {
    /// Rigid mesh (no skeletal deformation).
    #[default]
    None = 1,
    /// Quadruped galloping leg & torso heave cycle (e.g. horse).
    QuadrupedGallop = 2,
    /// 6-bone humanoid articulation (hips, knees, torso twist/lean, counter-swinging shoulders).
    Humanoid6Bone = 3,
}

/// Camera & environment lighting parameters for a 3D overlay frame.
///
/// Layout matches `victory_gpu::scene3d::Scene3DCamera` byte-for-byte.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SceneCamera {
    pub pos: [f32; 3],
    pub fov_deg: f32,
    pub right: [f32; 3],
    pub time_hr: f32,
    pub forward: [f32; 3],
    pub fog_density: f32,
    pub up: [f32; 3],
    pub sun_elev: f32,
}

impl SceneCamera {
    /// Builds a [`SceneCamera`] from the live GTA VI gameplay/scripted camera and in-game clock.
    pub fn from_game(g: &Game<'_>) -> Self {
        let view = g.rendered_camera();
        let [right, fwd, up] = viper_rt::math::basis_of(view.rotation);
        let (hr, min, _) = g.clock_time();
        let time_hr = hr as f32 + min as f32 / 60.0;
        let fov_deg = if view.fov.is_finite() && view.fov > 1.0 {
            view.fov
        } else {
            50.0
        };
        Self {
            pos: [view.position.x, view.position.y, view.position.z],
            fov_deg,
            right: [right.x, right.y, right.z],
            time_hr,
            forward: [fwd.x, fwd.y, fwd.z],
            fog_density: 0.0,
            up: [up.x, up.y, up.z],
            sun_elev: 0.0,
        }
    }
}

/// A single 3D mesh instance to draw in world space (GTA Z-up coordinates).
///
/// Layout matches `victory_gpu::scene3d::Scene3DInstance` byte-for-byte.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Instance {
    pub mesh_id: u32,
    pub flags: u32,
    pub pos: [f32; 3],
    pub scale: f32,
    pub right: [f32; 3],
    pub anim_phase: f32,
    pub forward: [f32; 3],
    pub _pad0: f32,
    pub up: [f32; 3],
    pub _pad1: f32,
}

impl Instance {
    /// Creates an upright instance at `pos` with uniform `scale` and no animation.
    pub fn new(mesh_id: u32, pos: Vec3, scale: f32) -> Self {
        Self {
            mesh_id,
            flags: (AnimRig::None as u32) << 8,
            pos: [pos.x, pos.y, pos.z],
            scale,
            right: [1.0, 0.0, 0.0],
            anim_phase: 0.0,
            forward: [0.0, 1.0, 0.0],
            _pad0: 0.0,
            up: [0.0, 0.0, 1.0],
            _pad1: 0.0,
        }
    }

    /// Sets the world-space orientation from an orthonormal `(right, forward, up)` basis.
    pub fn with_basis(mut self, right: Vec3, forward: Vec3, up: Vec3) -> Self {
        self.right = [right.x, right.y, right.z];
        self.forward = [forward.x, forward.y, forward.z];
        self.up = [up.x, up.y, up.z];
        self
    }

    /// Sets the horizontal orientation from a GTA heading angle in radians (`0` = +Y north).
    pub fn with_heading(mut self, heading_rad: f32) -> Self {
        let fwd = viper_rt::math::forward(heading_rad);
        let right = Vec3::new(fwd.y, -fwd.x, 0.0);
        self.right = [right.x, right.y, right.z];
        self.forward = [fwd.x, fwd.y, fwd.z];
        self.up = [0.0, 0.0, 1.0];
        self
    }

    /// Configures procedural skeletal animation (`amplitude` in `0.0..=1.0`).
    pub fn with_anim(mut self, rig: AnimRig, phase: f32, amplitude: f32) -> Self {
        let amp_u32 = (amplitude.clamp(0.0, 1.0) * 100.0 + 0.5) as u32;
        self.flags = ((rig as u32) << 8) | (amp_u32 & 0xFF);
        self.anim_phase = phase;
        self
    }

    /// Creates a soft procedural ground contact shadow disc at `pos` with `radius` (metres).
    pub fn ground_shadow(pos: Vec3, radius: f32) -> Self {
        Self::new(SHADOW_MESH_ID, pos, radius)
    }
}

type SubmitFn = unsafe extern "C" fn(*const SceneCamera, *const Instance, u32);
type RegisterGlbFn = unsafe extern "C" fn(u32, *const u8, usize) -> i32;
type ClearFn = unsafe extern "C" fn();

// Sentinel 1 = already resolved and absent; 0 = unresolved; >1 = function pointer.
static SUBMIT_PTR: AtomicUsize = AtomicUsize::new(0);
static REGISTER_PTR: AtomicUsize = AtomicUsize::new(0);
static CLEAR_PTR: AtomicUsize = AtomicUsize::new(0);

fn resolve_cached(slot: &AtomicUsize, symbol: &str) -> Option<usize> {
    let cur = slot.load(Ordering::Acquire);
    if cur > 1 {
        return Some(cur);
    }
    if cur == 1 {
        return None;
    }
    // SAFETY: PEB lookup inside the host process; returns None on non-Windows targets.
    let resolved = unsafe { viper_rt::win32::resolve_proc("default_emulator.dll", symbol) }
        .map(|p| p as usize)
        .unwrap_or(1);
    slot.store(resolved, Ordering::Release);
    (resolved > 1).then_some(resolved)
}

/// Returns `true` if the host emulator exposes the `scene3d` renderer.
pub fn is_available() -> bool {
    resolve_cached(&SUBMIT_PTR, "viper_scene3d_submit").is_some()
}

/// Registers (or replaces) a `.glb` mesh in `slot` (`0..MAX_SLOTS`) from an in-memory byte slice.
pub fn register_glb(slot: u32, glb_bytes: &[u8]) -> Result<()> {
    if slot >= MAX_SLOTS {
        return Err(Error::InvalidArgument("mesh slot out of range (0..64)"));
    }
    if glb_bytes.len() < 20 || &glb_bytes[0..4] != b"glTF" {
        return Err(Error::InvalidArgument("not a valid binary glTF (.glb)"));
    }
    let Some(raw) = resolve_cached(&REGISTER_PTR, "viper_scene3d_register_glb") else {
        return Err(Error::Unsupported("emulator does not expose viper_scene3d_register_glb"));
    };
    // SAFETY: resolved `viper_scene3d_register_glb` from `default_emulator.dll`.
    let f: RegisterGlbFn = unsafe { core::mem::transmute(raw) };
    let rc = unsafe { f(slot, glb_bytes.as_ptr(), glb_bytes.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(Error::InvalidArgument("scene3d rejected GLB payload"))
    }
}

/// Submits the current frame's camera and 3D mesh instances to the renderer.
pub fn submit(camera: &SceneCamera, instances: &[Instance]) {
    let Some(raw) = resolve_cached(&SUBMIT_PTR, "viper_scene3d_submit") else {
        return;
    };
    let count = instances.len().min(MAX_INSTANCES) as u32;
    // SAFETY: resolved `viper_scene3d_submit` from `default_emulator.dll`.
    let f: SubmitFn = unsafe { core::mem::transmute(raw) };
    unsafe { f(camera, instances.as_ptr(), count) };
}

/// Clears all rendered 3D mesh instances.
pub fn clear() {
    if let Some(raw) = resolve_cached(&CLEAR_PTR, "viper_scene3d_clear") {
        // SAFETY: resolved `viper_scene3d_clear` from `default_emulator.dll`.
        let f: ClearFn = unsafe { core::mem::transmute(raw) };
        unsafe { f() };
    } else {
        submit(&SceneCamera::default(), &[]);
    }
}
