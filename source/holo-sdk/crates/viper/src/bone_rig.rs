//! Skeleton-driven `.glb` overlay: renders a skinned `.glb` through [`crate::scene3d`] so every
//! joint follows the live ped's own animated skeleton.
//!
//! [`BoneRig::build`] cuts a skinned `.glb` into one rigid segment per game bone (each vertex goes
//! to its strongest joint) and returns one small `.glb` per segment, positioned around its joint
//! pivot. Each frame [`BoneRig::push_instances`] reads the ped's `crSkeleton` object transforms
//! and places each segment on its bone:
//!
//! ```text
//! world = entity_matrix * object[bone](t) * inverse(bind_object[bone]) * align[bone] * frame
//! ```
//!
//! - `frame` turns the `.glb` rest pose (right `+X`, forward `+Y`, up `+Z` after the `scene3d`
//!   axis mapping) into the skeleton's object frame, measured from the bind pose (pelvis to head
//!   is up, right thigh minus left thigh is right).
//! - `align` is the shortest rotation that turns the `.glb` bone direction (joint to child joint)
//!   into the game's bind-pose bone direction, so an A-pose `.glb` lines up with the game's rest
//!   pose limb by limb.
//! - Each segment is scaled by `game bone length / glb bone length` (clamped), so the segment's
//!   joint at the far end lands on the game's child joint too.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::facial::{quat_mul, quat_normalize, quat_rotate_vec3, SkeletonBufferView, TransformV};
use crate::glb::{self, bones, CoordSystem, GlbAsset};
use crate::native_mesh;
use crate::scene3d::Instance;
use crate::Ped;

/// Where per-frame bone poses come from: `false` reads the skeleton's object transforms, `true`
/// composes them from the local transforms up the parent chain (from the skeleton root).
pub static POSE_FROM_LOCALS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Object-space pose of `bone_idx` composed from local transforms (memoized in `memo`).
fn composed_object(
    view: &SkeletonBufferView,
    bone_idx: usize,
    memo: &mut Vec<Option<TransformV>>,
    depth: usize,
) -> Option<TransformV> {
    if bone_idx >= memo.len() || depth > 64 {
        return None;
    }
    if let Some(t) = memo[bone_idx] {
        return Some(t);
    }
    let slot = view.bone_to_slot(bone_idx)?;
    let local = view.read_local(slot)?;
    let obj = match view.parent_index(bone_idx) {
        Some(p) => TransformV::compose(composed_object(view, p, memo, depth + 1)?, local),
        None => match view.read_object(slot) {
            // Sub-skeleton roots are attached by the game: keep their object pose.
            Some(o) if bone_idx != 0 => o,
            _ => TransformV::compose(view.read_root(), local),
        },
    };
    memo[bone_idx] = Some(obj);
    Some(obj)
}

/// Bind-pose object-space positions of every bone of `skel` (composed from bind locals up the
/// parent chain); `None` for bones whose chain can't be read.
pub fn bind_object_positions(skel: usize) -> Vec<Option<[f32; 3]>> {
    let Some(view) = (unsafe { SkeletonBufferView::from_skeleton(skel) }) else {
        return Vec::new();
    };
    let total = view.total_bones();
    let mut memo: Vec<Option<TransformV>> = vec![None; total];
    fn go(view: &SkeletonBufferView, idx: usize, memo: &mut Vec<Option<TransformV>>, depth: usize) -> Option<TransformV> {
        if idx >= memo.len() || depth > 64 {
            return None;
        }
        if let Some(t) = memo[idx] {
            return Some(t);
        }
        let local = view.read_bind_local(idx)?;
        let obj = match view.parent_index(idx) {
            Some(p) => TransformV::compose(go(view, p, memo, depth + 1)?, local),
            None => local,
        };
        memo[idx] = Some(obj);
        Some(obj)
    }
    (0..total).map(|i| go(&view, i, &mut memo, 0).map(|t| [t.trans[0], t.trans[1], t.trans[2]])).collect()
}

/// Bind-pose object-space rotation (unit quaternion `[x, y, z, w]`) of every bone of `skel`.
pub fn bind_object_rotations(skel: usize) -> Vec<Option<[f32; 4]>> {
    let Some(view) = (unsafe { SkeletonBufferView::from_skeleton(skel) }) else {
        return Vec::new();
    };
    let total = view.total_bones();
    let mut memo: Vec<Option<TransformV>> = vec![None; total];
    fn go(view: &SkeletonBufferView, idx: usize, memo: &mut Vec<Option<TransformV>>, depth: usize) -> Option<TransformV> {
        if idx >= memo.len() || depth > 64 {
            return None;
        }
        if let Some(t) = memo[idx] {
            return Some(t);
        }
        let local = view.read_bind_local(idx)?;
        let obj = match view.parent_index(idx) {
            Some(p) => TransformV::compose(go(view, p, memo, depth + 1)?, local),
            None => local,
        };
        memo[idx] = Some(obj);
        Some(obj)
    }
    (0..total).map(|i| go(&view, i, &mut memo, 0).map(|t| t.rot)).collect()
}

/// Parent index of each bone of `skel` (`None` for roots).
pub fn skeleton_parents(skel: usize) -> Vec<Option<usize>> {
    let Some(view) = (unsafe { SkeletonBufferView::from_skeleton(skel) }) else {
        return Vec::new();
    };
    (0..view.total_bones()).map(|i| view.parent_index(i)).collect()
}

/// Draws an axis marker 0.9 m in front of each rigged ped (glTF `+X` red 0.45 m, `+Y` green
/// 0.30 m, `+Z` blue 0.15 m) with the ped's own basis, to check the `scene3d` axis mapping.
pub static DEBUG_AXES: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The axis-marker `.glb` for [`DEBUG_AXES`] (three boxes along glTF `+X`, `+Y`, `+Z`).
pub fn axes_glb() -> Vec<u8> {
    let mut pos = Vec::new();
    let mut nrm = Vec::new();
    let mut col = Vec::new();
    let mut tris: Vec<u16> = Vec::new();
    let mut mn = [f32::MAX; 3];
    let mut mx = [f32::MIN; 3];
    let boxes: [([f32; 3], [f32; 3], [f32; 4]); 4] = [
        ([0.0, -0.02, -0.02], [0.45, 0.02, 0.02], [1.0, 0.0, 0.0, 1.0]),
        ([-0.02, 0.0, -0.02], [0.02, 0.30, 0.02], [0.0, 1.0, 0.0, 1.0]),
        ([-0.02, -0.02, 0.0], [0.02, 0.02, 0.15], [0.0, 0.0, 1.0, 1.0]),
        ([-0.035, -0.035, -0.035], [0.035, 0.035, 0.035], [1.0, 1.0, 1.0, 1.0]),
    ];
    for (lo, hi, c) in boxes {
        // 6 faces x 4 verts, outward normals.
        let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
            ([1.0, 0.0, 0.0], [[hi[0], lo[1], lo[2]], [hi[0], hi[1], lo[2]], [hi[0], hi[1], hi[2]], [hi[0], lo[1], hi[2]]]),
            ([-1.0, 0.0, 0.0], [[lo[0], lo[1], lo[2]], [lo[0], lo[1], hi[2]], [lo[0], hi[1], hi[2]], [lo[0], hi[1], lo[2]]]),
            ([0.0, 1.0, 0.0], [[lo[0], hi[1], lo[2]], [lo[0], hi[1], hi[2]], [hi[0], hi[1], hi[2]], [hi[0], hi[1], lo[2]]]),
            ([0.0, -1.0, 0.0], [[lo[0], lo[1], lo[2]], [hi[0], lo[1], lo[2]], [hi[0], lo[1], hi[2]], [lo[0], lo[1], hi[2]]]),
            ([0.0, 0.0, 1.0], [[lo[0], lo[1], hi[2]], [hi[0], lo[1], hi[2]], [hi[0], hi[1], hi[2]], [lo[0], hi[1], hi[2]]]),
            ([0.0, 0.0, -1.0], [[lo[0], lo[1], lo[2]], [lo[0], hi[1], lo[2]], [hi[0], hi[1], lo[2]], [hi[0], lo[1], lo[2]]]),
        ];
        for (fnrm, quad) in faces {
            let base = (pos.len() / 12) as u16;
            for v in quad {
                for k in 0..3 {
                    mn[k] = mn[k].min(v[k]);
                    mx[k] = mx[k].max(v[k]);
                    pos.extend_from_slice(&v[k].to_le_bytes());
                    nrm.extend_from_slice(&fnrm[k].to_le_bytes());
                }
                for k in 0..4 {
                    col.extend_from_slice(&c[k].to_le_bytes());
                }
            }
            tris.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
    }
    let n = pos.len() / 12;
    write_glb(&pos, &nrm, &col, &tris, n, mn, mx, [1.0; 4], 0.0, 0.5)
}

/// Use the skeleton's own parent matrix (`crSkeleton + 0x08`) instead of the entity matrix to
/// place bones in the world.
pub static USE_SKEL_PARENT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Reads the skeleton's parent (world) matrix: rows right, forward, up, position.
fn skel_parent_matrix(skel: usize) -> Option<[[f32; 4]; 4]> {
    let p = unsafe { core::ptr::read_unaligned((skel + viper_rt::layout::game::native_mesh::SKEL_PARENT_MTX) as *const usize) };
    if !native_mesh::plausible(p) || (p & 0xF) != 0 {
        return None;
    }
    let m = unsafe { core::ptr::read_unaligned(p as *const [[f32; 4]; 4]) };
    let ok = m.iter().all(|r| r[0].is_finite() && r[1].is_finite() && r[2].is_finite())
        && (len([m[0][0], m[0][1], m[0][2]]) - 1.0).abs() < 0.05
        && (len([m[2][0], m[2][1], m[2][2]]) - 1.0).abs() < 0.05;
    ok.then_some(m)
}

/// Maximum number of rigid segments (game bones) one rig may use.
pub const MAX_SEGMENTS: usize = 56;

/// Clamp applied to the per-segment length fit (`game length / glb length`).
const LENGTH_FIT_MIN: f32 = 0.6;
const LENGTH_FIT_MAX: f32 = 1.6;

/// Why a `.glb` could not be turned into a [`BoneRig`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RigError {
    /// The `.glb` failed to parse.
    Parse(String),
    /// The `.glb` has no skin (joints, weights and inverse bind matrices).
    NoSkin,
    /// None of the `.glb` joints map to a game bone.
    NoMappedJoints,
}

/// One rigid piece of the mesh, driven by one game bone.
#[derive(Clone, Debug)]
pub struct RigSegment {
    /// 32-bit lowercase JOAAT GTA VI bone ID that drives this segment.
    pub bone_id: u32,
    /// The `.glb` joint pivot in rest-pose model space (GTA axes, scaled).
    pub pivot: [f32; 3],
    /// Game bone whose pivot is this segment's far joint (`None` for leaves).
    pub child_bone: Option<u32>,
    /// Rest-pose vector from `pivot` to the child segment's pivot (`None` for leaves).
    pub glb_dir: Option<[f32; 3]>,
    /// `scene3d` slot the segment mesh is registered in (set by the caller).
    pub slot: u32,
    /// Vertex count (for logs).
    pub verts: usize,
}

/// Per-skeleton binding (bone transform slots and rest corrections), rebuilt when the ped's
/// `crSkeleton` changes.
#[derive(Clone, Debug, Default)]
struct Binding {
    skel: usize,
    /// Per segment: (transform slot, correction quaternion, length scale).
    seg: Vec<Option<(usize, [f32; 4], f32, usize)>>,
}

/// A skinned `.glb` split into bone-driven rigid segments.
#[derive(Clone, Debug)]
pub struct BoneRig {
    pub segments: Vec<RigSegment>,
    /// Which joints were recognised and which extra bones follow which bone (for the log).
    pub report: String,
    /// `scene3d` slot of the [`axes_glb`] marker (set by the caller), or `u32::MAX`.
    pub axes_slot: u32,
    binding: Binding,
    logged_bind: bool,
    check_countdown: u32,
}

/// Game bones, in preference order, whose pivot ends each bone (the bone's "child joint").
fn child_candidates(bone: u32) -> &'static [u32] {
    use bones::*;
    match bone {
        SKEL_SPINE0 => &[SKEL_SPINE1, SKEL_SPINE2, SKEL_SPINE3, SKEL_NECK0, SKEL_HEAD],
        SKEL_SPINE1 => &[SKEL_SPINE2, SKEL_SPINE3, SKEL_NECK0, SKEL_HEAD],
        SKEL_SPINE2 => &[SKEL_SPINE3, SKEL_NECK0, SKEL_HEAD],
        SKEL_SPINE3 => &[SKEL_NECK0, SKEL_HEAD],
        SKEL_NECK0 => &[SKEL_HEAD],
        SKEL_L_CLAVICLE => &[SKEL_L_UPPER_ARM],
        SKEL_R_CLAVICLE => &[SKEL_R_UPPER_ARM],
        SKEL_L_UPPER_ARM => &[SKEL_L_FOREARM],
        SKEL_R_UPPER_ARM => &[SKEL_R_FOREARM],
        SKEL_L_FOREARM => &[SKEL_L_HAND],
        SKEL_R_FOREARM => &[SKEL_R_HAND],
        SKEL_L_THIGH => &[SKEL_L_CALF],
        SKEL_R_THIGH => &[SKEL_R_CALF],
        SKEL_L_CALF => &[SKEL_L_FOOT],
        SKEL_R_CALF => &[SKEL_R_FOOT],
        SKEL_L_FOOT => &[SKEL_L_TOE0],
        SKEL_R_FOOT => &[SKEL_R_TOE0],
        _ => &[],
    }
}

fn is_limb(bone: u32) -> bool {
    use bones::*;
    matches!(
        bone,
        SKEL_L_UPPER_ARM | SKEL_R_UPPER_ARM | SKEL_L_FOREARM | SKEL_R_FOREARM | SKEL_L_THIGH | SKEL_R_THIGH
            | SKEL_L_CALF | SKEL_R_CALF | SKEL_L_FOOT | SKEL_R_FOOT
    )
}

/// Source `.glb` point -> rest model space `(right, forward, up)`. VIper's brainrot `.glb`s face
/// glTF `+Z` with the character's left at `-X` and `+Y` up, so this is a plain axis swap.
#[inline]
fn gltf_to_model(p: [f32; 3]) -> [f32; 3] {
    [p[0], p[2], p[1]]
}

/// Segment model point -> the glTF axes `scene3d` expects. Measured in game with [`axes_glb`]:
/// `scene3d` draws glTF `+X` along the instance's right, `+Y` along up and `+Z` along forward.
#[inline]
fn model_to_gltf(p: [f32; 3]) -> [f32; 3] {
    [p[0], p[2], p[1]]
}

#[inline]
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

#[inline]
fn len(a: [f32; 3]) -> f32 {
    glb::sqrt_f32(dot(a, a))
}

#[inline]
fn norm(a: [f32; 3]) -> Option<[f32; 3]> {
    let l = len(a);
    (l.is_finite() && l > 1e-6).then(|| [a[0] / l, a[1] / l, a[2] / l])
}

#[inline]
fn quat_conj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

/// Shortest-arc rotation taking unit vector `a` onto unit vector `b`.
fn quat_between(a: [f32; 3], b: [f32; 3]) -> [f32; 4] {
    let d = dot(a, b);
    if d < -0.9999 {
        // Opposite: rotate 180 degrees about any axis perpendicular to `a`.
        let axis = norm(cross([1.0, 0.0, 0.0], a))
            .or_else(|| norm(cross([0.0, 1.0, 0.0], a)))
            .unwrap_or([0.0, 0.0, 1.0]);
        return [axis[0], axis[1], axis[2], 0.0];
    }
    let c = cross(a, b);
    quat_normalize([c[0], c[1], c[2], 1.0 + d])
}

/// Rotation quaternion whose columns are the orthonormal basis `(x, y, z)`.
fn quat_from_basis(x: [f32; 3], y: [f32; 3], z: [f32; 3]) -> [f32; 4] {
    let (m00, m11, m22) = (x[0], y[1], z[2]);
    let tr = m00 + m11 + m22;
    let q = if tr > 0.0 {
        let s = glb::sqrt_f32(tr + 1.0) * 2.0;
        [(y[2] - z[1]) / s, (z[0] - x[2]) / s, (x[1] - y[0]) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = glb::sqrt_f32(1.0 + m00 - m11 - m22) * 2.0;
        [0.25 * s, (y[0] + x[1]) / s, (z[0] + x[2]) / s, (y[2] - z[1]) / s]
    } else if m11 > m22 {
        let s = glb::sqrt_f32(1.0 + m11 - m00 - m22) * 2.0;
        [(y[0] + x[1]) / s, 0.25 * s, (z[1] + y[2]) / s, (z[0] - x[2]) / s]
    } else {
        let s = glb::sqrt_f32(1.0 + m22 - m00 - m11) * 2.0;
        [(z[0] + x[2]) / s, (z[1] + y[2]) / s, 0.25 * s, (x[1] - y[0]) / s]
    };
    quat_normalize(q)
}

/// Inverse of an affine column-major 4x4 matrix (rotation/scale + translation).
/// Uses `f64` internally so sub-millimetre Armature scales (e.g. `0.001` or `0.0001`) invert cleanly.
pub(crate) fn affine_inverse(m: &[f32; 16]) -> [f32; 16] {
    let (a, b, c) = (m[0] as f64, m[4] as f64, m[8] as f64);
    let (d, e, f) = (m[1] as f64, m[5] as f64, m[9] as f64);
    let (g, h, i) = (m[2] as f64, m[6] as f64, m[10] as f64);
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if !det.is_finite() || det.abs() < 1e-30 {
        return [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
    }
    let inv = 1.0 / det;
    let r = [
        (e * i - f * h) * inv,
        (c * h - b * i) * inv,
        (b * f - c * e) * inv,
        (f * g - d * i) * inv,
        (a * i - c * g) * inv,
        (c * d - a * f) * inv,
        (d * h - e * g) * inv,
        (b * g - a * h) * inv,
        (a * e - b * d) * inv,
    ];
    let t = [m[12] as f64, m[13] as f64, m[14] as f64];
    let it = [
        -(r[0] * t[0] + r[1] * t[1] + r[2] * t[2]),
        -(r[3] * t[0] + r[4] * t[1] + r[5] * t[2]),
        -(r[6] * t[0] + r[7] * t[1] + r[8] * t[2]),
    ];
    // Row-major r -> column-major output.
    [
        r[0] as f32, r[3] as f32, r[6] as f32, 0.0,
        r[1] as f32, r[4] as f32, r[7] as f32, 0.0,
        r[2] as f32, r[5] as f32, r[8] as f32, 0.0,
        it[0] as f32, it[1] as f32, it[2] as f32, 1.0,
    ]
}

/// Maps each `.glb` joint to a game bone. `shoulder` joints become upper arms when the skin has no
/// separate upper-arm joint (Humanoid14: `L_Shoulder` -> `L_Elbow` -> `L_Wrist`).
/// Body bone a rig segment can be driven by: facial bones ride on the head, the root on the
/// pelvis.
fn rig_bone(b: u32) -> u32 {
    if b == bones::SKEL_ROOT {
        bones::SKEL_PELVIS
    } else if glb::body_bone_name(b).is_some() {
        b
    } else {
        bones::SKEL_HEAD
    }
}

/// Per joint: the body bone recognised from its own name, and the body bone it follows (extra
/// bones ride their nearest recognised ancestor, keeping their bind pose relative to it).
fn map_joints(asset_names: &[String], parents: &[Option<u16>], pivots: &[[f32; 3]]) -> (Vec<Option<u32>>, Vec<Option<u32>>, String) {
    let jm = glb::JointMap::build(asset_names, parents, pivots);
    let mut own: Vec<_> = jm.own.iter().map(|b| b.map(rig_bone)).collect();
    let mut follow: Vec<_> = jm.follow.iter().map(|b| b.map(rig_bone)).collect();
    for (i,name) in asset_names.iter().enumerate() {
        if name.starts_with("SKEL_L_Finger") || name.starts_with("SKEL_R_Finger") {
            let tag=bones::joaat_lower(name);
            own[i]=Some(tag); follow[i]=Some(tag);
        }
    }
    let report=if own.len()==51 {alloc::format!("{} matched body and finger joints",own.iter().flatten().count())} else {jm.report(asset_names)};
    (own,follow,report)
}

struct SegBuild {
    bone: u32,
    pivot: [f32; 3],
    verts: Vec<u32>,
    remap: Vec<u32>,
    tris: Vec<u16>,
    /// Source triangle of each triangle in `tris`.
    src: Vec<u32>,
}

/// The mesh of one rig segment, for renderers that build their own meshes: the source vertices
/// and triangles it takes from the asset, with positions relative to the segment's pivot (glTF
/// axes, scaled), in the same order as [`BoneRig::segments`].
#[derive(Clone, Debug, Default)]
pub struct SegmentPiece {
    /// Source vertex index of each vertex.
    pub verts: Vec<u32>,
    /// Vertex positions relative to the pivot (glTF axes, scaled).
    pub positions: Vec<[f32; 3]>,
    /// Triangles (indices into `verts`).
    pub indices: Vec<u32>,
    /// Source triangle index of each triangle (for its material).
    pub src_tris: Vec<u32>,
}

impl BoneRig {
    /// Splits skinned `.glb` bytes into bone-driven segments. Returns the rig and one `.glb` per
    /// segment (same order as [`BoneRig::segments`]); register each into a `scene3d` slot and set
    /// [`RigSegment::slot`].
    pub fn build(glb_bytes: &[u8], scale: f32) -> Result<(Self, Vec<Vec<u8>>), RigError> {
        let asset = GlbAsset::from_bytes_with_coords(glb_bytes, CoordSystem::GltfYUp)
            .map_err(|e| RigError::Parse(alloc::format!("{e}")))?;
        Self::build_from_asset(&asset, scale)
    }

    /// Like [`BoneRig::build`], from a parsed asset (must use [`CoordSystem::GltfYUp`]).
    pub fn build_from_asset(asset: &GlbAsset, scale: f32) -> Result<(Self, Vec<Vec<u8>>), RigError> {
        let (rig, pieces) = Self::build_pieces(asset, scale)?;
        let glbs = pieces.iter().map(|p| segment_glb(asset, p)).collect();
        Ok((rig, glbs))
    }

    /// Like [`BoneRig::build_from_asset`], returning each segment's mesh as a [`SegmentPiece`]
    /// (for a renderer that keeps the asset's UVs, materials and textures).
    pub fn build_pieces(asset: &GlbAsset, scale: f32) -> Result<(Self, Vec<SegmentPiece>), RigError> {
        let user_scale = if scale.is_finite() && scale > 0.01 { scale } else { 1.0 };
        // Auto-normalize extreme centimetre/millimetre exports that lack an Armature scale node,
        // matching `RasterMesh::from_glb_asset`.
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &p in &asset.positions {
            if p[1].is_finite() {
                min_y = min_y.min(p[1]);
                max_y = max_y.max(p[1]);
            }
        }
        let height = if min_y.is_finite() && max_y.is_finite() { (max_y - min_y).max(0.0) } else { 0.0 };
        let auto_scale = if height > 1e-4 && (height > 8.0 || height < 0.25) {
            1.75 / height
        } else {
            1.0
        };
        let scale = user_scale * auto_scale;
        let nj = asset.joint_names.len();
        if nj == 0
            || asset.inverse_bind_matrices.len() < nj
            || asset.joints.len() != asset.positions.len()
            || asset.weights.len() != asset.positions.len()
            || !asset.has_skin_weights()
        {
            return Err(RigError::NoSkin);
        }
        // Joint pivots in rest model space.
        let pivots: Vec<[f32; 3]> = asset
            .inverse_bind_matrices
            .iter()
            .take(nj)
            .map(|ibm| {
                let w = affine_inverse(ibm);
                let p = gltf_to_model([w[12], w[13], w[14]]);
                [p[0] * scale, p[1] * scale, p[2] * scale]
            })
            .collect();

        let (mapped, follow, report) = map_joints(&asset.joint_names, &asset.joint_parents, &pivots);
        if mapped.iter().all(Option::is_none) {
            return Err(RigError::NoMappedJoints);
        }
        let joint_bone: Vec<u32> = follow.iter().map(|b| b.unwrap_or(bones::SKEL_PELVIS)).collect();

        // Segment per distinct bone; the pivot is that of the first joint mapped to it.
        let mut segs: Vec<SegBuild> = Vec::new();
        let mut joint_seg = vec![0usize; nj];
        let recognised_first: Vec<usize> =
            (0..nj).filter(|&j| mapped[j].is_some()).chain((0..nj).filter(|&j| mapped[j].is_none())).collect();
        for j in recognised_first {
            let b = joint_bone[j];
            let si = match segs.iter().position(|s| s.bone == b) {
                Some(i) => i,
                None => {
                    if segs.len() >= MAX_SEGMENTS {
                        0
                    } else {
                        let pivot = if mapped[j].is_some() { pivots[j] } else { [0.0; 3] };
                        segs.push(SegBuild {
                            bone: b,
                            pivot,
                            verts: Vec::new(),
                            remap: Vec::new(),
                            tris: Vec::new(),
                            src: Vec::new(),
                        });
                        segs.len() - 1
                    }
                }
            };
            joint_seg[j] = si;
        }
        for s in segs.iter_mut() {
            s.remap = vec![u32::MAX; asset.positions.len()];
        }

        // Each vertex's strongest joint picks its segment.
        let vert_seg: Vec<usize> = (0..asset.positions.len())
            .map(|i| {
                let (j, w) = (asset.joints[i], asset.weights[i]);
                let mut best = 0usize;
                for k in 1..4 {
                    if w[k] > w[best] {
                        best = k;
                    }
                }
                let ji = j[best] as usize;
                if ji < nj { joint_seg[ji] } else { 0 }
            })
            .collect();

        // Each triangle goes to the segment most of its vertices belong to (else the first's).
        for (ti, tri) in asset.indices.chunks_exact(3).enumerate() {
            let (a, b, c) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if a >= vert_seg.len() || b >= vert_seg.len() || c >= vert_seg.len() {
                continue;
            }
            let (sa, sb, sc) = (vert_seg[a], vert_seg[b], vert_seg[c]);
            let si = if sb == sc { sb } else { sa };
            let seg = &mut segs[si];
            if seg.verts.len() + 3 > u16::MAX as usize {
                continue;
            }
            // Reading and writing are the same axis swap, so the winding is kept.
            for &v in &[a, b, c] {
                let mut local = seg.remap[v];
                if local == u32::MAX {
                    local = seg.verts.len() as u32;
                    seg.remap[v] = local;
                    seg.verts.push(v as u32);
                }
                seg.tris.push(local as u16);
            }
            seg.src.push(ti as u32);
        }

        // Child joints and rest bone directions.
        let seg_bones: Vec<u32> = segs.iter().map(|s| s.bone).collect();
        let mut segments = Vec::new();
        let mut pieces = Vec::new();
        for s in &segs {
            if s.tris.is_empty() {
                continue;
            }
            let child = child_candidates(s.bone).iter().copied().find(|c| seg_bones.contains(c));
            let glb_dir = child.and_then(|c| {
                let cs = segs.iter().find(|x| x.bone == c)?;
                let d = sub(cs.pivot, s.pivot);
                (len(d) > 1e-4).then_some(d)
            });
            let piece = SegmentPiece {
                verts: s.verts.clone(),
                positions: s
                    .verts
                    .iter()
                    .map(|&vi| {
                        let m = gltf_to_model(asset.positions[vi as usize]);
                        model_to_gltf([m[0] * scale - s.pivot[0], m[1] * scale - s.pivot[1], m[2] * scale - s.pivot[2]])
                    })
                    .collect(),
                indices: s.tris.iter().map(|&t| t as u32).collect(),
                src_tris: s.src.clone(),
            };
            segments.push(RigSegment {
                bone_id: s.bone,
                pivot: s.pivot,
                child_bone: if glb_dir.is_some() { child } else { None },
                glb_dir,
                slot: u32::MAX,
                verts: s.verts.len(),
            });
            pieces.push(piece);
        }
        if segments.is_empty() {
            return Err(RigError::NoMappedJoints);
        }
        Ok((Self { segments, report, axes_slot: u32::MAX, binding: Binding::default(), logged_bind: false, check_countdown: 30 }, pieces))
    }

    /// Binds the rig to `skel` (a live `crSkeleton*`), computing per-segment rest corrections.
    fn bind(&mut self, skel: usize) -> bool {
        let Some(view) = (unsafe { SkeletonBufferView::from_skeleton(skel) }) else {
            return false;
        };
        let idx_of = |id: u32| native_mesh::skeleton_bone_index(skel, id).map(|i| i as usize);

        // Bind-pose object transforms by composing bind locals up the parent chain.
        let total = view.total_bones();
        let mut memo: Vec<Option<TransformV>> = vec![None; total];
        fn bind_obj(
            view: &SkeletonBufferView,
            idx: usize,
            memo: &mut Vec<Option<TransformV>>,
            depth: usize,
        ) -> Option<TransformV> {
            if idx >= memo.len() || depth > 64 {
                return None;
            }
            if let Some(t) = memo[idx] {
                return Some(t);
            }
            let local = view.read_bind_local(idx)?;
            let obj = match view.parent_index(idx) {
                Some(p) => TransformV::compose(bind_obj(view, p, memo, depth + 1)?, local),
                None => local,
            };
            memo[idx] = Some(obj);
            Some(obj)
        }
        let mut bind_of = |id: u32| idx_of(id).and_then(|i| bind_obj(&view, i, &mut memo, 0));

        // Skeleton object frame from the bind pose.
        let p = |t: TransformV| [t.trans[0], t.trans[1], t.trans[2]];
        let frame = match (
            bind_of(bones::SKEL_PELVIS),
            bind_of(bones::SKEL_HEAD),
            bind_of(bones::SKEL_L_THIGH),
            bind_of(bones::SKEL_R_THIGH),
        ) {
            (Some(pel), Some(head), Some(lt), Some(rt)) => {
                let up = norm(sub(p(head), p(pel)));
                let right_raw = sub(p(rt), p(lt));
                match up {
                    Some(up) => {
                        let r = sub(right_raw, [up[0] * dot(right_raw, up), up[1] * dot(right_raw, up), up[2] * dot(right_raw, up)]);
                        match norm(r) {
                            Some(right) => {
                                let fwd = cross(up, right);
                                quat_from_basis(right, fwd, up)
                            }
                            None => [0.0, 0.0, 0.0, 1.0],
                        }
                    }
                    None => [0.0, 0.0, 0.0, 1.0],
                }
            }
            _ => [0.0, 0.0, 0.0, 1.0],
        };

        let mut seg = Vec::with_capacity(self.segments.len());
        let mut log = String::new();
        for s in &self.segments {
            let Some(bi) = idx_of(s.bone_id) else {
                seg.push(None);
                continue;
            };
            let Some(slot) = view.bone_to_slot(bi) else {
                seg.push(None);
                continue;
            };
            let bind = bind_of(s.bone_id);
            let (mut corr, mut fit) = (frame, 1.0f32);
            if let Some(b) = bind {
                // align: glb dir (in skeleton frame) -> game bind dir.
                let mut align = [0.0, 0.0, 0.0, 1.0];
                if let (Some(gd), Some(cb)) = (s.glb_dir, s.child_bone) {
                    if let Some(cbt) = bind_of(cb) {
                        let game_d = sub(p(cbt), p(b));
                        let glb_d = quat_rotate_vec3(frame, gd);
                        if let (Some(a), Some(bn)) = (norm(glb_d), norm(game_d)) {
                            align = quat_between(a, bn);
                            let (lg, ll) = (len(game_d), len(gd));
                            // Limbs stretch so both of their joints land on the game's; torso
                            // pieces keep their shape (the joints still sit on the game's).
                            if ll > 1e-4 && is_limb(s.bone_id) {
                                fit = (lg / ll).clamp(LENGTH_FIT_MIN, LENGTH_FIT_MAX);
                            }
                        }
                    }
                }
                corr = quat_normalize(quat_mul(quat_conj(b.rot), quat_mul(align, frame)));
                if !self.logged_bind {
                    use core::fmt::Write;
                    let _ = write!(
                        log,
                        " {:08x}@({:.3},{:.3},{:.3})x{:.2}",
                        s.bone_id, b.trans[0], b.trans[1], b.trans[2], fit
                    );
                }
            }
            seg.push(Some((slot, corr, fit, bi)));
        }
        if !self.logged_bind {
            self.logged_bind = true;
            crate::log!(
                "bone_rig: bound skel={skel:#x} bones={} frame=({:.3},{:.3},{:.3},{:.3}) bind:{log}",
                total, frame[0], frame[1], frame[2], frame[3]
            );
        }
        self.binding = Binding { skel, seg };
        true
    }

    /// Logs every named body bone's bind-pose and current object-space position of `ped`'s
    /// skeleton (for fitting meshes to the game's proportions).
    pub fn log_skeleton(ped: &Ped<'_>) {
        let skel = native_mesh::ped_skeleton(ped);
        let Some(view) = (unsafe { SkeletonBufferView::from_skeleton(skel) }) else {
            crate::log!("bone_rig: no skeleton");
            return;
        };
        const NAMED: [(&str, u32); 24] = [
            ("SKEL_ROOT", bones::SKEL_ROOT),
            ("SKEL_Pelvis", bones::SKEL_PELVIS),
            ("SKEL_Spine0", bones::SKEL_SPINE0),
            ("SKEL_Spine1", bones::SKEL_SPINE1),
            ("SKEL_Spine2", bones::SKEL_SPINE2),
            ("SKEL_Spine3", bones::SKEL_SPINE3),
            ("SKEL_Neck0", bones::SKEL_NECK0),
            ("SKEL_Head", bones::SKEL_HEAD),
            ("SKEL_L_Clavicle", bones::SKEL_L_CLAVICLE),
            ("SKEL_L_UpperArm", bones::SKEL_L_UPPER_ARM),
            ("SKEL_L_Forearm", bones::SKEL_L_FOREARM),
            ("SKEL_L_Hand", bones::SKEL_L_HAND),
            ("SKEL_R_Clavicle", bones::SKEL_R_CLAVICLE),
            ("SKEL_R_UpperArm", bones::SKEL_R_UPPER_ARM),
            ("SKEL_R_Forearm", bones::SKEL_R_FOREARM),
            ("SKEL_R_Hand", bones::SKEL_R_HAND),
            ("SKEL_L_Thigh", bones::SKEL_L_THIGH),
            ("SKEL_L_Calf", bones::SKEL_L_CALF),
            ("SKEL_L_Foot", bones::SKEL_L_FOOT),
            ("SKEL_L_Toe0", bones::SKEL_L_TOE0),
            ("SKEL_R_Thigh", bones::SKEL_R_THIGH),
            ("SKEL_R_Calf", bones::SKEL_R_CALF),
            ("SKEL_R_Foot", bones::SKEL_R_FOOT),
            ("SKEL_R_Toe0", bones::SKEL_R_TOE0),
        ];
        let mut memo: Vec<Option<TransformV>> = vec![None; view.total_bones()];
        for (name, id) in NAMED {
            let Some(bi) = native_mesh::skeleton_bone_index(skel, id).map(|i| i as usize) else {
                crate::log!("bone_rig: skel {name} missing");
                continue;
            };
            // Bind object position (walk the chain).
            let mut chain = Vec::new();
            let mut cur = Some(bi);
            while let Some(c) = cur {
                if chain.len() > 64 {
                    break;
                }
                chain.push(c);
                cur = view.parent_index(c);
            }
            let mut acc = TransformV::IDENTITY;
            let mut ok = true;
            for &c in chain.iter().rev() {
                if let Some(t) = memo.get(c).copied().flatten() {
                    acc = t;
                    continue;
                }
                match view.read_bind_local(c) {
                    Some(l) => {
                        acc = TransformV::compose(acc, l);
                        if c < memo.len() {
                            memo[c] = Some(acc);
                        }
                    }
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            let cur_obj = view.bone_to_slot(bi).and_then(|s| view.read_object(s));
            crate::log!(
                "bone_rig: skel {name} idx={bi} parent={:?} bind={} obj={}",
                view.parent_index(bi),
                if ok {
                    alloc::format!(
                        "({:.4},{:.4},{:.4}) q=({:.3},{:.3},{:.3},{:.3})",
                        acc.trans[0], acc.trans[1], acc.trans[2], acc.rot[0], acc.rot[1], acc.rot[2], acc.rot[3]
                    )
                } else {
                    String::from("?")
                },
                match cur_obj {
                    Some(o) => alloc::format!(
                        "({:.4},{:.4},{:.4}) q=({:.3},{:.3},{:.3},{:.3})",
                        o.trans[0], o.trans[1], o.trans[2], o.rot[0], o.rot[1], o.rot[2], o.rot[3]
                    ),
                    None => String::from("?"),
                }
            );
        }
    }

    /// Appends one instance per segment for `ped`, placed on its live skeleton. Returns the number
    /// of instances pushed (0 when the skeleton is unavailable, so the caller can fall back).
    pub fn push_instances(&mut self, out: &mut Vec<Instance>, ped: &Ped<'_>, max: usize) -> usize {
        let skel = native_mesh::ped_skeleton(ped);
        if !native_mesh::plausible(skel) {
            return 0;
        }
        if self.binding.skel != skel && !self.bind(skel) {
            return 0;
        }
        let Some(view) = (unsafe { SkeletonBufferView::from_skeleton(skel) }) else {
            return 0;
        };
        let (Ok(epos), Ok([eer, eef, eeu])) = (ped.entity().position(), ped.entity().basis()) else {
            return 0;
        };
        let pm = skel_parent_matrix(skel);
        let (pos, er, ef, eu) = match pm {
            Some(m) if USE_SKEL_PARENT.load(core::sync::atomic::Ordering::Relaxed) => (
                crate::Vec3::new(m[3][0], m[3][1], m[3][2]),
                crate::Vec3::new(m[0][0], m[0][1], m[0][2]),
                crate::Vec3::new(m[1][0], m[1][1], m[1][2]),
                crate::Vec3::new(m[2][0], m[2][1], m[2][2]),
            ),
            _ => (epos, eer, eef, eeu),
        };
        let to_world = |v: [f32; 3]| er * v[0] + ef * v[1] + eu * v[2];
        let mut pushed = 0;
        // Log a joint check 30 frames after binding, then every ~600 frames.
        let check_now = self.check_countdown == 0;
        self.check_countdown = if check_now { 600 } else { self.check_countdown - 1 };
        let mut check = String::new();
        let mut srcdiff = String::new();
        let use_locals = POSE_FROM_LOCALS.load(core::sync::atomic::Ordering::Relaxed);
        let mut memo: Vec<Option<TransformV>> = vec![None; view.total_bones()];
        for (i, s) in self.segments.iter().enumerate() {
            if out.len() >= max {
                break;
            }
            let Some(Some((slot, corr, fit, bi))) = self.binding.seg.get(i).copied() else {
                continue;
            };
            let read_obj = view.read_object(slot);
            let comp_obj = composed_object(&view, bi, &mut memo, 0);
            if check_now {
                if let (Some(a), Some(b)) = (read_obj, comp_obj) {
                    use core::fmt::Write;
                    let dp = len(sub([a.trans[0], a.trans[1], a.trans[2]], [b.trans[0], b.trans[1], b.trans[2]]));
                    let dq = (a.rot[0] * b.rot[0] + a.rot[1] * b.rot[1] + a.rot[2] * b.rot[2] + a.rot[3] * b.rot[3]).abs();
                    let _ = write!(
                        srcdiff,
                        " {:08x}:dp={:.3}/dot={:.3}@({:.2},{:.2},{:.2})",
                        s.bone_id, dp, dq, a.trans[0], a.trans[1], a.trans[2]
                    );
                }
            }
            let Some(obj) = (if use_locals { comp_obj } else { read_obj }) else { continue };
            if !obj.trans[0].is_finite() || !obj.rot[3].is_finite() {
                continue;
            }
            let q = quat_normalize(quat_mul(obj.rot, corr));
            let r = to_world(quat_rotate_vec3(q, [1.0, 0.0, 0.0]));
            let f = to_world(quat_rotate_vec3(q, [0.0, 1.0, 0.0]));
            let u = to_world(quat_rotate_vec3(q, [0.0, 0.0, 1.0]));
            let wp = pos + to_world([obj.trans[0], obj.trans[1], obj.trans[2]]);
            out.push(Instance::new(s.slot, wp, fit).with_basis(r, f, u));
            pushed += 1;
            if check_now {
                // Where this segment's far joint lands vs the live child bone.
                if let (Some(d), Some(cb)) = (s.glb_dir, s.child_bone) {
                    let child = native_mesh::skeleton_bone_index(skel, cb).and_then(|ci| {
                        if use_locals {
                            composed_object(&view, ci as usize, &mut memo, 0)
                        } else {
                            view.bone_to_slot(ci as usize).and_then(|cs| view.read_object(cs))
                        }
                    });
                    if let Some(c) = child {
                        let pred = wp + (r * d[0] + f * d[1] + u * d[2]) * fit;
                        let act = pos + to_world([c.trans[0], c.trans[1], c.trans[2]]);
                        use core::fmt::Write;
                        let _ = write!(check, " {:08x}->{:08x} err={:.3}m", s.bone_id, cb, pred.distance(act));
                    }
                }
                let _ = (&mut check, i);
            }
        }
        if DEBUG_AXES.load(core::sync::atomic::Ordering::Relaxed) && self.axes_slot != u32::MAX && out.len() < max {
            out.push(Instance::new(self.axes_slot, pos + ef * 0.9 + eu * 0.3, 1.0).with_basis(er, ef, eu));
        }
        if check_now {
            if let Some(m) = pm {
                let mp = crate::Vec3::new(m[3][0], m[3][1], m[3][2]);
                let d = mp - epos;
                crate::log!(
                    "bone_rig: skel parent vs entity: dpos=({:.3},{:.3},{:.3}) local(r,f,u)=({:.3},{:.3},{:.3}) fwd.fwd={:.4} up.up={:.4}",
                    d.x, d.y, d.z,
                    d.x * eer.x + d.y * eer.y + d.z * eer.z,
                    d.x * eef.x + d.y * eef.y + d.z * eef.z,
                    d.x * eeu.x + d.y * eeu.y + d.z * eeu.z,
                    m[1][0] * eef.x + m[1][1] * eef.y + m[1][2] * eef.z,
                    m[2][0] * eeu.x + m[2][1] * eeu.y + m[2][2] * eeu.z
                );
            } else {
                crate::log!("bone_rig: skel parent matrix unreadable");
            }
            crate::log!("bone_rig: joint check (locals={use_locals}):{check}");
            crate::log!("bone_rig: object vs composed-locals (pos = object space: +x right, +y forward, +z up):{srcdiff}");
        }
        pushed
    }

    /// Drops the current skeleton binding (rebinds on the next frame).
    pub fn reset_binding(&mut self) {
        self.binding = Binding::default();
    }
}

/// Writes one segment as a minimal `.glb` (positions around the segment pivot, in the `scene3d`
/// glTF axis convention).
/// A minimal `.glb` of one rig segment (positions, normals, vertex colours and the first
/// material's factors), for `scene3d`.
pub fn segment_glb(asset: &GlbAsset, p: &SegmentPiece) -> Vec<u8> {
    let base_color = asset.materials.first().map(|m| m.base_color_factor).unwrap_or([1.0; 4]);
    let (metal, rough) = asset.materials.first().map(|m| (m.metallic_factor, m.roughness_factor)).unwrap_or((0.0, 0.6));
    let n = p.verts.len();
    let mut pos = Vec::with_capacity(n * 12);
    let mut nrm = Vec::with_capacity(n * 12);
    let mut col = Vec::with_capacity(n * 16);
    let mut mn = [f32::MAX; 3];
    let mut mx = [f32::MIN; 3];
    for (k_v, &vi) in p.verts.iter().enumerate() {
        let vi = vi as usize;
        let local = p.positions[k_v];
        for k in 0..3 {
            mn[k] = mn[k].min(local[k]);
            mx[k] = mx[k].max(local[k]);
            pos.extend_from_slice(&local[k].to_le_bytes());
        }
        let nn = model_to_gltf(gltf_to_model(asset.normals.get(vi).copied().unwrap_or([0.0, 1.0, 0.0])));
        for k in 0..3 {
            nrm.extend_from_slice(&nn[k].to_le_bytes());
        }
        let c = asset.colors.get(vi).copied().unwrap_or([255, 255, 255, 255]);
        for k in 0..4 {
            col.extend_from_slice(&(c[k] as f32 / 255.0).to_le_bytes());
        }
    }
    let tris: Vec<u16> = p.indices.iter().map(|&t| t as u16).collect();
    write_glb(&pos, &nrm, &col, &tris, n, mn, mx, base_color, metal, rough)
}

/// Writes a minimal single-primitive `.glb` from packed little-endian f32 attributes.
#[allow(clippy::too_many_arguments)]
fn write_glb(
    pos: &[u8],
    nrm: &[u8],
    col: &[u8],
    tris: &[u16],
    n: usize,
    mn: [f32; 3],
    mx: [f32; 3],
    base_color: [f32; 4],
    metal: f32,
    rough: f32,
) -> Vec<u8> {
    let mut idx = Vec::with_capacity(tris.len() * 2);
    for &t in tris {
        idx.extend_from_slice(&t.to_le_bytes());
    }
    while idx.len() % 4 != 0 {
        idx.push(0);
    }

    let mut bin = Vec::new();
    let off_idx = 0usize;
    bin.extend_from_slice(&idx);
    let off_pos = bin.len();
    bin.extend_from_slice(pos);
    let off_nrm = bin.len();
    bin.extend_from_slice(nrm);
    let off_col = bin.len();
    bin.extend_from_slice(col);

    let json = alloc::format!(
        concat!(
            r#"{{"asset":{{"version":"2.0","generator":"viper bone_rig"}},"scene":0,"scenes":[{{"nodes":[0]}}],"#,
            r#""nodes":[{{"mesh":0}}],"#,
            r#""meshes":[{{"primitives":[{{"attributes":{{"POSITION":1,"NORMAL":2,"COLOR_0":3}},"indices":0,"material":0,"mode":4}}]}}],"#,
            r#""materials":[{{"pbrMetallicRoughness":{{"baseColorFactor":[{},{},{},{}],"metallicFactor":{},"roughnessFactor":{}}},"doubleSided":false}}],"#,
            r#""buffers":[{{"byteLength":{}}}],"#,
            r#""bufferViews":[{{"buffer":0,"byteOffset":{},"byteLength":{},"target":34963}},{{"buffer":0,"byteOffset":{},"byteLength":{},"target":34962}},{{"buffer":0,"byteOffset":{},"byteLength":{},"target":34962}},{{"buffer":0,"byteOffset":{},"byteLength":{},"target":34962}}],"#,
            r#""accessors":[{{"bufferView":0,"componentType":5123,"count":{},"type":"SCALAR"}},{{"bufferView":1,"componentType":5126,"count":{},"type":"VEC3","min":[{},{},{}],"max":[{},{},{}]}},{{"bufferView":2,"componentType":5126,"count":{},"type":"VEC3"}},{{"bufferView":3,"componentType":5126,"count":{},"type":"VEC4"}}]}}"#
        ),
        base_color[0], base_color[1], base_color[2], base_color[3], metal, rough,
        bin.len(),
        off_idx, tris.len() * 2,
        off_pos, pos.len(),
        off_nrm, nrm.len(),
        off_col, col.len(),
        tris.len(),
        n, mn[0], mn[1], mn[2], mx[0], mx[1], mx[2],
        n,
        n
    );
    let mut jb = json.into_bytes();
    while jb.len() % 4 != 0 {
        jb.push(b' ');
    }
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let total = 12 + 8 + jb.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(jb.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&jb);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affine_inverse_roundtrip() {
        let m = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -0.1, -0.9, 0.2, 1.0];
        let w = affine_inverse(&m);
        assert!((w[12] - 0.1).abs() < 1e-6 && (w[13] - 0.9).abs() < 1e-6 && (w[14] + 0.2).abs() < 1e-6);
    }

    #[test]
    fn quat_between_maps_vectors() {
        let a = norm([0.3, -0.2, -0.9]).unwrap();
        let b = norm([1.0, 0.0, 0.0]).unwrap();
        let q = quat_between(a, b);
        let r = quat_rotate_vec3(q, a);
        assert!(len(sub(r, b)) < 1e-4, "{r:?}");
    }

    #[test]
    fn quat_from_basis_identity_and_turn() {
        let q = quat_from_basis([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
        assert!((q[3] - 1.0).abs() < 1e-5);
        // 90 degrees about Z: x -> y.
        let q = quat_from_basis([0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
        let r = quat_rotate_vec3(q, [1.0, 0.0, 0.0]);
        assert!(len(sub(r, [0.0, 1.0, 0.0])) < 1e-4, "{r:?}");
    }

    #[test]
    fn ballerina_splits_into_humanoid_segments() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/brainrot/ballerina_cappuccina.glb");
        let Ok(bytes) = std::fs::read(path) else { return };
        let (rig, glbs) = BoneRig::build(&bytes, 1.0).expect("rig");
        assert_eq!(rig.segments.len(), glbs.len());
        assert!(rig.segments.len() >= 12, "{}", rig.segments.len());
        let ids: Vec<u32> = rig.segments.iter().map(|s| s.bone_id).collect();
        for b in [
            bones::SKEL_PELVIS,
            bones::SKEL_HEAD,
            bones::SKEL_L_UPPER_ARM,
            bones::SKEL_R_FOREARM,
            bones::SKEL_L_THIGH,
            bones::SKEL_R_CALF,
        ] {
            assert!(ids.contains(&b), "missing {b:08x}");
        }
        let ua = rig.segments.iter().find(|s| s.bone_id == bones::SKEL_L_UPPER_ARM).unwrap();
        assert_eq!(ua.child_bone, Some(bones::SKEL_L_FOREARM));
        // Left is -X, and the pelvis sits ~0.92 m up.
        assert!(ua.pivot[0] < 0.0);
        let pel = rig.segments.iter().find(|s| s.bone_id == bones::SKEL_PELVIS).unwrap();
        assert!((pel.pivot[2] - 0.92).abs() < 0.05, "{:?}", pel.pivot);
        for g in &glbs {
            let a = GlbAsset::from_bytes_with_coords(g, CoordSystem::GltfYUp).expect("segment glb parses");
            assert!(!a.positions.is_empty());
        }
        let total: usize = rig.segments.iter().map(|s| s.verts).sum();
        assert!(total >= 21773, "{total}");
    }

    #[test]
    fn fitted_ballerina_rig() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/brainrot/ballerina_cappuccina_fit.glb");
        let Ok(bytes) = std::fs::read(path) else { return };
        let (rig, _) = BoneRig::build(&bytes, 1.0).expect("rig");
        let ids: Vec<u32> = rig.segments.iter().map(|s| s.bone_id).collect();
        std::println!("{:?}", rig.segments.iter().map(|s| (s.bone_id, s.verts, s.child_bone)).collect::<Vec<_>>());
        for b in [bones::SKEL_NECK0, bones::SKEL_L_CLAVICLE, bones::SKEL_L_UPPER_ARM, bones::SKEL_L_FOOT, bones::SKEL_R_HAND] {
            assert!(ids.contains(&b), "missing {b:08x}");
        }
        let sp = rig.segments.iter().find(|s| s.bone_id == bones::SKEL_SPINE2).unwrap();
        assert_eq!(sp.child_bone, Some(bones::SKEL_NECK0));
    }

    #[test]
    fn clavicle_and_shoulder_both_present() {
        let names: Vec<String> = ["L_Clavicle", "L_Shoulder", "L_Elbow", "R_Shoulder"].iter().map(|s| String::from(*s)).collect();
        let (m, _, _) = map_joints(&names, &[], &[]);
        assert_eq!(m[0], Some(bones::SKEL_L_CLAVICLE));
        assert_eq!(m[1], Some(bones::SKEL_L_UPPER_ARM));
        assert_eq!(m[2], Some(bones::SKEL_L_FOREARM));
        assert_eq!(m[3], Some(bones::SKEL_R_UPPER_ARM));
    }
}
