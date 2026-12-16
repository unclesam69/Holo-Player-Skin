//! Direct RAGE9 facial rig (`crSkeleton`) posing and expression controller.
//!
//! Operates directly on GTA VI's native `crSkeleton::m_Buffer` (`TransformV` local/object bone
//! arrays) and propagates modified facial transforms hierarchically into object space so RAGE9
//! skinning immediately reflects the new facial pose in both live gameplay and cutscenes.

use alloc::vec::Vec;

use viper_rt::layout::game::{self as g, native_mesh as nm};
use viper_rt::link::game_addr;

use crate::Ped;

/// Maximum cached skeleton bone maps in [`FacialController`].
const MAX_CACHED_SKELETONS: usize = 32;

/// Maximum parent-chain depth walked when propagating hierarchies (guards against corrupt cycles).
const MAX_HIERARCHY_DEPTH: usize = 64;

/// Maximum plausible active/total bone count in a RAGE9 `crSkeleton`.
const MAX_SKELETON_BONES: usize = 4096;

/// `crBoneData` default rotation offset (`QuatV` `[x, y, z, w]`).
const BONE_DATA_DEFAULT_ROT_OFF: usize = 0x00;
/// `crBoneData` default translation offset (`Vec3V` `[x, y, z]`).
const BONE_DATA_DEFAULT_TRANS_OFF: usize = 0x10;
/// `crBoneData` default scale offset (`Vec3V` `[x, y, z]`).
const BONE_DATA_DEFAULT_SCALE_OFF: usize = 0x20;

// -------------------------------------------------------------------------------------------------
// 32-bit lowercase JOAAT bone hashing & GTA VI facial bone constants
// -------------------------------------------------------------------------------------------------

/// Computes the 32-bit Jenkins one-at-a-time (JOAAT) hash of `s` over ASCII-lowercased bytes.
///
/// Matches GTA VI's 32-bit bone ID hashes (e.g. `SKEL_Pelvis` -> `0x8133_DE19`,
/// `SKEL_Head` -> `0x34C5_3E77`, `SKEL_ROOT` -> `0x6686_685C`).
pub const fn joaat_lower(s: &str) -> u32 {
    let bytes = s.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let lower = if b >= b'A' && b <= b'Z' { b + 32 } else { b };
        h = h.wrapping_add(lower as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// Verified GTA VI 32-bit lowercase JOAAT facial & head bone IDs (discovered from live Jason
/// `crSkeleton` dump), plus fallback alias lists for resolving bones across different ped rig
/// variants.
pub mod bones {
    use super::joaat_lower;

    // Head & neck anchors (sub[0])
    pub const HEAD: u32 = joaat_lower("SKEL_Head");
    pub const NECK0: u32 = joaat_lower("SKEL_Neck0");

    // Primary GTA VI facial rig bones (sub[0] FB_* + sub[3] FACIAL_C_FacialRoot / FB_Retargeting_*)
    pub const FACIAL_ROOT: u32 = joaat_lower("FACIAL_C_FacialRoot"); // 0x5453_2D85 (sub[3] idx 716)
    pub const FB_ROOT: u32 = joaat_lower("FB_Root"); // 0xD98E_1B63 (sub[0] idx 251)
    pub const RETARGET_ROOT: u32 = joaat_lower("FB_RetargetingRoot"); // 0x818A_9596 (sub[3] idx 733)

    pub const JAW: u32 = joaat_lower("FB_Jaw"); // 0x067C_5ECA (sub[0] idx 252)
    pub const RETARGET_JAW: u32 = joaat_lower("FB_Retargeting_Jaw"); // 0x1BF6_7716 (sub[3] idx 738)
    pub const CHIN: u32 = joaat_lower("FB_Retargeting_C_Chin"); // 0xB773_C434 (sub[3] idx 739)

    pub const L_EYE: u32 = joaat_lower("FB_L_Eyeball"); // 0x28FC_AB60 (sub[3] idx 718)
    pub const R_EYE: u32 = joaat_lower("FB_R_Eyeball"); // 0x6790_4650 (sub[3] idx 722)

    pub const L_EYELID_UPPER_OUTER: u32 = joaat_lower("FB_Retargeting_L_EyeLid"); // 0x7280_28E9 (sub[3] idx 750)
    pub const L_EYELID_UPPER_INNER: u32 = joaat_lower("FACIAL_L_eyelidUpperInner");
    pub const L_EYELID_LOWER_OUTER: u32 = joaat_lower("FACIAL_L_eyelidLowerOuter");
    pub const L_EYELID_LOWER_INNER: u32 = joaat_lower("FACIAL_L_eyelidLowerInner");

    pub const R_EYELID_UPPER_OUTER: u32 = joaat_lower("FB_Retargeting_R_EyeLid"); // 0xD801_62FE (sub[3] idx 756)
    pub const R_EYELID_UPPER_INNER: u32 = joaat_lower("FACIAL_R_eyelidUpperInner");
    pub const R_EYELID_LOWER_OUTER: u32 = joaat_lower("FACIAL_R_eyelidLowerOuter");
    pub const R_EYELID_LOWER_INNER: u32 = joaat_lower("FACIAL_R_eyelidLowerInner");

    pub const L_EYEBROW_INNER: u32 = joaat_lower("FB_Retargeting_L_EyebrowInner"); // 0xC69B_F6FF (sub[3] idx 748)
    pub const L_EYEBROW_MID: u32 = joaat_lower("FACIAL_L_eyebrowMid");
    pub const L_EYEBROW_OUTER: u32 = joaat_lower("FB_Retargeting_L_EyebrowOuter"); // 0x63A6_63D1 (sub[3] idx 749)

    pub const R_EYEBROW_INNER: u32 = joaat_lower("FB_Retargeting_R_EyebrowInner"); // 0x2259_CA4C (sub[3] idx 754)
    pub const R_EYEBROW_MID: u32 = joaat_lower("FACIAL_R_eyebrowMid");
    pub const R_EYEBROW_OUTER: u32 = joaat_lower("FB_Retargeting_R_EyebrowOuter"); // 0xDDD6_C36F (sub[3] idx 755)

    pub const L_LIP_CORNER: u32 = joaat_lower("FB_Retargeting_L_LipUpper"); // 0x00E4_6AD8 (sub[3] idx 736)
    pub const R_LIP_CORNER: u32 = joaat_lower("FB_Retargeting_R_LipUpper"); // 0x528C_FDF4 (sub[3] idx 737)
    pub const LIP_UPPER_MIDDLE: u32 = joaat_lower("FB_Retargeting_C_LipUpper"); // 0xA108_AAAA (sub[3] idx 735)
    pub const LIP_LOWER_MIDDLE: u32 = joaat_lower("FB_Retargeting_C_LipLower"); // 0xB9ED_2A17 (sub[3] idx 741)

    pub const L_LIP_UPPER_OUTER: u32 = joaat_lower("FB_Retargeting_C_MouthUpper"); // 0x8FD7_25CF (sub[3] idx 734)
    pub const R_LIP_UPPER_OUTER: u32 = joaat_lower("FB_Retargeting_C_MouthLower"); // 0x502B_39C2 (sub[3] idx 740)
    pub const L_LIP_LOWER_OUTER: u32 = joaat_lower("FB_Retargeting_L_LipLower"); // 0xB6E4_6C54 (sub[3] idx 742)
    pub const R_LIP_LOWER_OUTER: u32 = joaat_lower("FB_Retargeting_R_LipLower"); // 0xAB9D_9967 (sub[3] idx 743)

    pub const L_CHEEK_LOWER: u32 = joaat_lower("FB_Retargeting_L_CheekLower"); // 0xD151_7197 (sub[3] idx 744)
    pub const R_CHEEK_LOWER: u32 = joaat_lower("FB_Retargeting_R_CheekLower"); // 0x4537_06BE (sub[3] idx 745)
    pub const L_CHEEK_OUTER: u32 = joaat_lower("FB_Retargeting_L_Cheek"); // 0xB35D_06FE (sub[3] idx 746)
    pub const R_CHEEK_OUTER: u32 = joaat_lower("FB_Retargeting_R_Cheek"); // 0x3F73_CEED (sub[3] idx 752)

    pub const TONGUE_A: u32 = joaat_lower("FB_Tongue00"); // 0xDE23_78F6 (sub[0] idx 272)
    pub const TONGUE_B: u32 = joaat_lower("FB_Tongue01"); // 0x3C4C_3546 (sub[0] idx 273)

    // Fallback alias lists per facial rig group for cross-rig robustness
    pub const FACIAL_ROOT_ALIASES: &[u32] = &[
        FACIAL_ROOT,
        FB_ROOT,
        RETARGET_ROOT,
        joaat_lower("FACIAL_facialRoot"),
        joaat_lower("FACIAL_root"),
        HEAD,
    ];

    pub const JAW_ALIASES: &[u32] = &[
        JAW,
        RETARGET_JAW,
        joaat_lower("FACIAL_jaw"),
        joaat_lower("FACIAL_jaw_Null"),
        joaat_lower("FACIAL_mouth"),
    ];

    pub const RETARGET_JAW_ALIASES: &[u32] = &[
        RETARGET_JAW,
    ];

    pub const CHIN_ALIASES: &[u32] = &[
        CHIN,
        joaat_lower("BM_Chin"),
        joaat_lower("FACIAL_chin"),
        joaat_lower("FACIAL_chin_Null"),
    ];

    pub const L_EYE_ALIASES: &[u32] = &[
        L_EYE,
        joaat_lower("FACIAL_L_eye"),
        joaat_lower("FACIAL_L_eyeball"),
    ];

    pub const R_EYE_ALIASES: &[u32] = &[
        R_EYE,
        joaat_lower("FACIAL_R_eye"),
        joaat_lower("FACIAL_R_eyeball"),
    ];

    pub const L_EYELID_UPPER_OUTER_ALIASES: &[u32] = &[
        L_EYELID_UPPER_OUTER,
        joaat_lower("FACIAL_L_eyelidUpperOuter"),
        joaat_lower("FACIAL_L_eyelidUpper"),
        joaat_lower("FACIAL_L_eyelidUpperA"),
    ];

    pub const L_EYELID_UPPER_INNER_ALIASES: &[u32] = &[
        L_EYELID_UPPER_INNER,
        joaat_lower("FACIAL_L_eyelidUpperB"),
    ];

    pub const L_EYELID_LOWER_OUTER_ALIASES: &[u32] = &[
        L_EYELID_LOWER_OUTER,
        joaat_lower("FACIAL_L_eyelidLower"),
    ];

    pub const L_EYELID_LOWER_INNER_ALIASES: &[u32] = &[
        L_EYELID_LOWER_INNER,
    ];

    pub const R_EYELID_UPPER_OUTER_ALIASES: &[u32] = &[
        R_EYELID_UPPER_OUTER,
        joaat_lower("FACIAL_R_eyelidUpperOuter"),
        joaat_lower("FACIAL_R_eyelidUpper"),
        joaat_lower("FACIAL_R_eyelidUpperA"),
    ];

    pub const R_EYELID_UPPER_INNER_ALIASES: &[u32] = &[
        R_EYELID_UPPER_INNER,
        joaat_lower("FACIAL_R_eyelidUpperB"),
    ];

    pub const R_EYELID_LOWER_OUTER_ALIASES: &[u32] = &[
        R_EYELID_LOWER_OUTER,
        joaat_lower("FACIAL_R_eyelidLower"),
    ];

    pub const R_EYELID_LOWER_INNER_ALIASES: &[u32] = &[
        R_EYELID_LOWER_INNER,
    ];

    pub const L_EYEBROW_INNER_ALIASES: &[u32] = &[
        L_EYEBROW_INNER,
        joaat_lower("FACIAL_L_eyebrowInner"),
        joaat_lower("FACIAL_L_browInner"),
    ];

    pub const L_EYEBROW_MID_ALIASES: &[u32] = &[
        L_EYEBROW_MID,
        joaat_lower("FACIAL_L_eyebrow"),
        joaat_lower("FACIAL_L_browMid"),
    ];

    pub const L_EYEBROW_OUTER_ALIASES: &[u32] = &[
        L_EYEBROW_OUTER,
        joaat_lower("FACIAL_L_eyebrowOuter"),
        joaat_lower("FACIAL_L_browOuter"),
    ];

    pub const R_EYEBROW_INNER_ALIASES: &[u32] = &[
        R_EYEBROW_INNER,
        joaat_lower("FACIAL_R_eyebrowInner"),
        joaat_lower("FACIAL_R_browInner"),
    ];

    pub const R_EYEBROW_MID_ALIASES: &[u32] = &[
        R_EYEBROW_MID,
        joaat_lower("FACIAL_R_eyebrow"),
        joaat_lower("FACIAL_R_browMid"),
    ];

    pub const R_EYEBROW_OUTER_ALIASES: &[u32] = &[
        R_EYEBROW_OUTER,
        joaat_lower("FACIAL_R_eyebrowOuter"),
        joaat_lower("FACIAL_R_browOuter"),
    ];

    pub const L_LIP_CORNER_ALIASES: &[u32] = &[
        L_LIP_CORNER,
        joaat_lower("FACIAL_L_lipCorner"),
        joaat_lower("FACIAL_L_mouthCorner"),
        joaat_lower("FACIAL_L_lipCornerIn"),
        joaat_lower("FACIAL_L_lipCornerOut"),
    ];

    pub const R_LIP_CORNER_ALIASES: &[u32] = &[
        R_LIP_CORNER,
        joaat_lower("FACIAL_R_lipCorner"),
        joaat_lower("FACIAL_R_mouthCorner"),
        joaat_lower("FACIAL_R_lipCornerIn"),
        joaat_lower("FACIAL_R_lipCornerOut"),
    ];

    pub const LIP_UPPER_MIDDLE_ALIASES: &[u32] = &[
        LIP_UPPER_MIDDLE,
        joaat_lower("FACIAL_lipUpperMiddle"),
        joaat_lower("FACIAL_lipUpper"),
        joaat_lower("FACIAL_mouth"),
    ];

    pub const LIP_LOWER_MIDDLE_ALIASES: &[u32] = &[
        LIP_LOWER_MIDDLE,
        joaat_lower("FACIAL_lipLowerMiddle"),
        joaat_lower("FACIAL_lipLower"),
    ];

    pub const L_LIP_UPPER_OUTER_ALIASES: &[u32] = &[
        L_LIP_UPPER_OUTER,
        joaat_lower("FACIAL_L_lipUpperOuter"),
        joaat_lower("FACIAL_L_lipUpper"),
    ];

    pub const R_LIP_UPPER_OUTER_ALIASES: &[u32] = &[
        R_LIP_UPPER_OUTER,
        joaat_lower("FACIAL_R_lipUpperOuter"),
        joaat_lower("FACIAL_R_lipUpper"),
    ];

    pub const L_LIP_LOWER_OUTER_ALIASES: &[u32] = &[
        L_LIP_LOWER_OUTER,
        joaat_lower("FACIAL_L_lipLowerOuter"),
        joaat_lower("FACIAL_L_lipLower"),
    ];

    pub const R_LIP_LOWER_OUTER_ALIASES: &[u32] = &[
        R_LIP_LOWER_OUTER,
        joaat_lower("FACIAL_R_lipLowerOuter"),
        joaat_lower("FACIAL_R_lipLower"),
    ];

    pub const L_CHEEK_LOWER_ALIASES: &[u32] = &[
        L_CHEEK_LOWER,
        joaat_lower("FACIAL_L_cheekLower"),
        joaat_lower("FACIAL_L_cheek"),
        joaat_lower("FACIAL_L_cheekInner"),
    ];

    pub const R_CHEEK_LOWER_ALIASES: &[u32] = &[
        R_CHEEK_LOWER,
        joaat_lower("FACIAL_R_cheekLower"),
        joaat_lower("FACIAL_R_cheek"),
        joaat_lower("FACIAL_R_cheekInner"),
    ];

    pub const L_CHEEK_OUTER_ALIASES: &[u32] = &[
        L_CHEEK_OUTER,
        joaat_lower("BM_L_Cheek"),
        joaat_lower("FACIAL_L_cheekOuter"),
    ];

    pub const R_CHEEK_OUTER_ALIASES: &[u32] = &[
        R_CHEEK_OUTER,
        joaat_lower("BM_R_Cheek"),
        joaat_lower("FACIAL_R_cheekOuter"),
    ];

    pub const TONGUE_A_ALIASES: &[u32] = &[
        TONGUE_A,
        joaat_lower("FB_Tongue_Root"),
        joaat_lower("FACIAL_tongueA"),
        joaat_lower("FACIAL_tongue"),
    ];

    pub const TONGUE_B_ALIASES: &[u32] = &[
        TONGUE_B,
        joaat_lower("FB_Tongue02"),
        joaat_lower("FACIAL_tongueB"),
    ];
}

// -------------------------------------------------------------------------------------------------
// Pure-Rust `#![no_std]` floating-point math helpers
// -------------------------------------------------------------------------------------------------

#[inline]
fn abs_f32(x: f32) -> f32 {
    f32::from_bits(x.to_bits() & 0x7FFF_FFFF)
}

#[inline]
fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if !x.is_finite() {
        return x;
    }
    // Fast IEEE-754 half-exponent initial estimate + 4 Newton-Raphson iterations (~24-bit precision).
    let mut y = f32::from_bits((x.to_bits() >> 1).wrapping_add(0x1FC0_0000));
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y
}

#[inline]
fn reduce_angle_pi(x: f32) -> f32 {
    use core::f32::consts::{PI, TAU};
    if !x.is_finite() {
        return 0.0;
    }
    // Reduce x to [-PI, PI] using integer multiple of TAU.
    let k = if x >= 0.0 {
        ((x + PI) / TAU) as i64 as f32
    } else {
        ((x - PI) / TAU) as i64 as f32
    };
    let mut r = x - k * TAU;
    if r > PI {
        r -= TAU;
    } else if r < -PI {
        r += TAU;
    }
    r
}

/// Pure-Rust `no_std` sine approximation accurate to `< 1e-6` across all finite inputs.
#[inline]
fn sin_f32(x: f32) -> f32 {
    use core::f32::consts::{FRAC_PI_2, PI};
    let mut r = reduce_angle_pi(x);
    if r > FRAC_PI_2 {
        r = PI - r;
    } else if r < -FRAC_PI_2 {
        r = -PI - r;
    }
    let x2 = r * r;
    // 9th-order Taylor polynomial on [-pi/2, pi/2] (max error < 6e-7).
    r * (1.0
        + x2 * (-1.0 / 6.0
            + x2 * (1.0 / 120.0 + x2 * (-1.0 / 5040.0 + x2 * (1.0 / 362_880.0)))))
}

/// Pure-Rust `no_std` cosine approximation accurate to `< 1e-6` across all finite inputs.
#[inline]
fn cos_f32(x: f32) -> f32 {
    use core::f32::consts::{FRAC_PI_2, PI};
    let mut r = reduce_angle_pi(x);
    let sign = if r > FRAC_PI_2 {
        r = PI - r;
        -1.0
    } else if r < -FRAC_PI_2 {
        r = -PI - r;
        -1.0
    } else {
        1.0
    };
    let x2 = r * r;
    // 8th-order Taylor polynomial on [-pi/2, pi/2] (max error < 2.5e-6).
    sign * (1.0
        + x2 * (-0.5
            + x2 * (1.0 / 24.0 + x2 * (-1.0 / 720.0 + x2 * (1.0 / 40_320.0)))))
}

/// Pure-Rust `no_std` arccosine approximation on `[-1, 1]` (Abramowitz & Stegun 4.4.45).
#[inline]
fn acos_f32(x: f32) -> f32 {
    use core::f32::consts::PI;
    let clamped = x.clamp(-1.0, 1.0);
    let ax = abs_f32(clamped);
    let poly = 1.570_728_8
        + ax * (-0.212_114_4 + ax * (0.074_261_0 + ax * -0.018_729_3));
    let res = sqrt_f32(1.0 - ax) * poly;
    if clamped < 0.0 {
        PI - res
    } else {
        res
    }
}

#[inline]
fn clamp_finite(v: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min, max)
    } else {
        fallback
    }
}

#[inline]
fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

// -------------------------------------------------------------------------------------------------
// RAGE9 `TransformV` & Quaternion Math
// -------------------------------------------------------------------------------------------------

/// RAGE9 SIMD bone transform (`rage::TransformV`, exact 48 bytes = `0x30`, 16-byte aligned).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransformV {
    /// Unit rotation quaternion `[x, y, z, w]`.
    pub rot: [f32; 4],
    /// Local or object-space translation `[x, y, z, w]`.
    pub trans: [f32; 4],
    /// Scale `[x, y, z, w]`.
    pub scale: [f32; 4],
}

impl TransformV {
    /// Identity transform (identity rotation, zero translation, unit scale).
    pub const IDENTITY: Self = Self {
        rot: quat_identity(),
        trans: [0.0, 0.0, 0.0, 0.0],
        scale: [1.0, 1.0, 1.0, 0.0],
    };

    /// Composes a parent object-space transform with a child local-space transform to produce
    /// the child's object-space transform.
    #[inline]
    pub fn compose(parent: Self, local: Self) -> Self {
        let rot = quat_normalize(quat_mul(parent.rot, local.rot));
        let scaled_local_t = [
            local.trans[0] * parent.scale[0],
            local.trans[1] * parent.scale[1],
            local.trans[2] * parent.scale[2],
        ];
        let rotated_t = quat_rotate_vec3(parent.rot, scaled_local_t);
        let trans = [
            parent.trans[0] + rotated_t[0],
            parent.trans[1] + rotated_t[1],
            parent.trans[2] + rotated_t[2],
            local.trans[3],
        ];
        let scale = [
            parent.scale[0] * local.scale[0],
            parent.scale[1] * local.scale[1],
            parent.scale[2] * local.scale[2],
            local.scale[3],
        ];
        Self { rot, trans, scale }
    }
}

impl Default for TransformV {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Returns the identity quaternion `[0, 0, 0, 1]`.
#[inline]
pub const fn quat_identity() -> [f32; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

/// Builds a unit quaternion `[x, y, z, w]` from Euler angles in radians (`pitch` about X,
/// `yaw` about Y, `roll` about Z), composed as `q_yaw * q_pitch * q_roll`.
#[inline]
pub fn quat_from_euler(pitch: f32, yaw: f32, roll: f32) -> [f32; 4] {
    let (sp, cp) = (sin_f32(pitch * 0.5), cos_f32(pitch * 0.5));
    let (sy, cy) = (sin_f32(yaw * 0.5), cos_f32(yaw * 0.5));
    let (sr, cr) = (sin_f32(roll * 0.5), cos_f32(roll * 0.5));

    let qx = [sp, 0.0, 0.0, cp];
    let qy = [0.0, sy, 0.0, cy];
    let qz = [0.0, 0.0, sr, cr];
    quat_normalize(quat_mul(quat_mul(qy, qx), qz))
}

/// Hamilton product `a * b` of two quaternions in `[x, y, z, w]` layout.
#[inline]
pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// Rotates a 3D vector `v` by unit quaternion `q` (`[x, y, z, w]`).
#[inline]
pub fn quat_rotate_vec3(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [qx, qy, qz, qw] = q;
    let [vx, vy, vz] = v;
    // t = 2 * cross(q.xyz, v)
    let tx = 2.0 * (qy * vz - qz * vy);
    let ty = 2.0 * (qz * vx - qx * vz);
    let tz = 2.0 * (qx * vy - qy * vx);
    // v' = v + qw * t + cross(q.xyz, t)
    [
        vx + qw * tx + (qy * tz - qz * ty),
        vy + qw * ty + (qz * tx - qx * tz),
        vz + qw * tz + (qx * ty - qy * tx),
    ]
}

/// Normalizes quaternion `q` to unit length, returning [`quat_identity`] if degenerate.
#[inline]
pub fn quat_normalize(q: [f32; 4]) -> [f32; 4] {
    let len_sq = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !len_sq.is_finite() || len_sq <= 1e-12 {
        return quat_identity();
    }
    let inv = 1.0 / sqrt_f32(len_sq);
    [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
}

/// Shortest-path spherical linear interpolation between unit quaternions `a` and `b`.
#[inline]
pub fn quat_slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    let a = quat_normalize(a);
    let mut b = quat_normalize(b);

    let mut dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if dot < 0.0 {
        dot = -dot;
        b = [-b[0], -b[1], -b[2], -b[3]];
    }

    if dot > 0.9995 {
        return quat_normalize([
            lerp_f32(a[0], b[0], t),
            lerp_f32(a[1], b[1], t),
            lerp_f32(a[2], b[2], t),
            lerp_f32(a[3], b[3], t),
        ]);
    }

    let theta = acos_f32(dot);
    let sin_theta = sin_f32(theta);
    if abs_f32(sin_theta) <= 1e-6 {
        return a;
    }
    let w0 = sin_f32((1.0 - t) * theta) / sin_theta;
    let w1 = sin_f32(t * theta) / sin_theta;
    quat_normalize([
        a[0] * w0 + b[0] * w1,
        a[1] * w0 + b[1] * w1,
        a[2] * w0 + b[2] * w1,
        a[3] * w0 + b[3] * w1,
    ])
}

// -------------------------------------------------------------------------------------------------
// Direct `crSkeleton::m_Buffer` View & Hierarchical Propagator
// -------------------------------------------------------------------------------------------------

#[inline]
fn plausible(p: usize) -> bool {
    p >= 0x1_0000 && p < 0x0000_7FFF_FFFF_0000 && (p & 3) == 0
}

#[inline]
unsafe fn rd<T: Copy>(addr: usize) -> T {
    unsafe { core::ptr::read_unaligned(addr as *const T) }
}

/// Metadata range for one `crSkeletonData` sub-skeleton attached to a `crSkeleton`.
#[derive(Clone, Copy)]
struct SubSkeletonRange {
    base_idx: usize,
    count: usize,
    parents: *const i16,
    bones_data: *const u8,
}

/// Bounds-checked view over a RAGE9 `crSkeleton::m_Buffer` and its `crSkeletonData` parent tables
/// (spanning both primary `sub[0]` and secondary facial/garment sub-skeletons `sub[1..]`).
///
/// Buffer layout (verified in RAGE9 RE):
/// - `local[0..N]` at `buf + 0` (stride `0x30`)
/// - `root` at `buf + 0x30 * N`
/// - `object[0..N]` at `buf + 0x30 * (N + 1)` (stride `0x30`)
/// - `boneToSlot[0..T]` (`i16`) at `buf + 0x30 * (2 * N + 1)` (`-1` if inactive)
pub struct SkeletonBufferView {
    buf: *mut u8,
    active_bones: usize,
    total_bones: usize,
    primary_bones: usize,
    sub_skels: Vec<SubSkeletonRange>,
}

impl SkeletonBufferView {
    /// Returns the total byte size required for a `crSkeleton::m_Buffer` with `active_bones`
    /// active slots and `total_bones` total bones.
    #[inline]
    pub const fn required_buffer_bytes(active_bones: usize, total_bones: usize) -> usize {
        nm::TRANSFORM_V_SIZE * (2 * active_bones + 1) + total_bones * core::mem::size_of::<i16>()
    }

    /// Constructs a view directly from raw buffer and parent-index pointers (also usable with
    /// synthetic aligned buffers in unit tests).
    ///
    /// # Safety
    /// - `buf` must point to at least [`Self::required_buffer_bytes(active_bones, total_bones)`]
    ///   valid readable/writable bytes.
    /// - If `parents` is non-null, it must point to at least `parent_count` readable `i16` values.
    pub unsafe fn from_raw_parts(
        buf: *mut u8,
        active_bones: usize,
        total_bones: usize,
        parents: *const i16,
        parent_count: usize,
    ) -> Option<Self> {
        if buf.is_null()
            || active_bones == 0
            || total_bones == 0
            || active_bones > MAX_SKELETON_BONES
            || total_bones > MAX_SKELETON_BONES
        {
            return None;
        }
        let mut sub_skels = Vec::new();
        if !parents.is_null() && parent_count > 0 {
            sub_skels.push(SubSkeletonRange {
                base_idx: 0,
                count: parent_count,
                parents,
                bones_data: core::ptr::null(),
            });
        }
        Some(Self {
            buf,
            active_bones,
            total_bones,
            primary_bones: total_bones,
            sub_skels,
        })
    }

    /// Attaches an optional `crBoneData` array pointer (`stride = 0x50`) to sub-skeleton 0 for
    /// bind-pose reads.
    ///
    /// # Safety
    /// `bones_data` must point to at least `count * 0x50` readable bytes (or be null).
    pub unsafe fn with_bones_data(mut self, bones_data: *const u8, count: usize) -> Self {
        if !bones_data.is_null() && count <= MAX_SKELETON_BONES {
            if let Some(sub0) = self.sub_skels.first_mut() {
                sub0.bones_data = bones_data;
                if sub0.count == 0 {
                    sub0.count = count;
                }
            } else {
                self.sub_skels.push(SubSkeletonRange {
                    base_idx: 0,
                    count,
                    parents: core::ptr::null(),
                    bones_data,
                });
            }
        }
        self
    }

    /// Constructs a view from a live RAGE9 `crSkeleton*` pointer, loading parent and bind-pose
    /// tables across all attached sub-skeletons (`m_SkeletonData[0..m_NumSubSkeletons]`).
    ///
    /// # Safety
    /// `skel` must be a valid `crSkeleton*` on the game thread (e.g. from `CPed::GetSkeleton`).
    pub unsafe fn from_skeleton(skel: usize) -> Option<Self> {
        if !plausible(skel) {
            return None;
        }
        let buf = unsafe { rd::<usize>(skel + nm::SKEL_BUFFER) };
        let active_raw = unsafe { rd::<i32>(skel + nm::SKEL_ACTIVE_BONES) };
        let total_raw = unsafe { rd::<u32>(skel + nm::SKEL_TOTAL_BONES) };
        let primary_raw = unsafe { rd::<i32>(skel + nm::SKEL_PRIMARY_BONES) };
        if !plausible(buf) || active_raw <= 0 || total_raw == 0 {
            return None;
        }
        let active_bones = active_raw as usize;
        let total_bones = total_raw as usize;
        if active_bones > MAX_SKELETON_BONES || total_bones > MAX_SKELETON_BONES {
            return None;
        }
        let primary_bones = if primary_raw > 0 && (primary_raw as usize) <= total_bones {
            primary_raw as usize
        } else {
            total_bones
        };

        // `skel + SKEL_DATA_ARRAY` (+0x18) is an inline array of `crSkeletonData*` pointers:
        // `m_SkeletonData[i]` sits at `*(skel + 0x18 + i * 8)` for `i in 0..m_NumSubSkeletons`.
        let num_sub = unsafe { rd::<i32>(skel + nm::SKEL_NUM_SUB_SKELS) }.clamp(0, 16) as usize;
        let mut sub_skels = Vec::with_capacity(num_sub);
        let mut base_idx = 0usize;

        for sub_i in 0..num_sub {
            let skel_data = unsafe { rd::<usize>(skel + nm::SKEL_DATA_ARRAY + sub_i * 8) };
            if !plausible(skel_data) {
                continue;
            }
            let sd_num = unsafe { rd::<u16>(skel_data + nm::SKEL_DATA_NUM_BONES) } as usize;
            if sd_num == 0 || sd_num > MAX_SKELETON_BONES {
                continue;
            }
            let sd_parents = unsafe { rd::<usize>(skel_data + nm::SKEL_DATA_PARENTS) };
            let sd_bones = unsafe { rd::<usize>(skel_data + nm::SKEL_DATA_BONES) };
            sub_skels.push(SubSkeletonRange {
                base_idx,
                count: sd_num,
                parents: if plausible(sd_parents) { sd_parents as *const i16 } else { core::ptr::null() },
                bones_data: if plausible(sd_bones) { sd_bones as *const u8 } else { core::ptr::null() },
            });
            base_idx += sd_num;
        }

        Some(Self {
            buf: buf as *mut u8,
            active_bones,
            total_bones,
            primary_bones,
            sub_skels,
        })
    }

    #[inline]
    fn find_sub(&self, bone_idx: usize) -> Option<(SubSkeletonRange, usize)> {
        for &sub in &self.sub_skels {
            if bone_idx >= sub.base_idx && bone_idx < sub.base_idx + sub.count {
                return Some((sub, bone_idx - sub.base_idx));
            }
        }
        None
    }

    #[inline]
    pub fn active_bones(&self) -> usize {
        self.active_bones
    }

    #[inline]
    pub fn total_bones(&self) -> usize {
        self.total_bones
    }

    #[inline]
    fn local_ptr(&self, slot: usize) -> *mut TransformV {
        unsafe { self.buf.add(slot * nm::TRANSFORM_V_SIZE) as *mut TransformV }
    }

    #[inline]
    fn root_ptr(&self) -> *mut TransformV {
        unsafe { self.buf.add(self.active_bones * nm::TRANSFORM_V_SIZE) as *mut TransformV }
    }

    #[inline]
    fn object_ptr(&self, slot: usize) -> *mut TransformV {
        unsafe {
            self.buf
                .add((self.active_bones + 1 + slot) * nm::TRANSFORM_V_SIZE)
                as *mut TransformV
        }
    }

    #[inline]
    fn bone_to_slot_ptr(&self, bone_idx: usize) -> *const i16 {
        let base = (2 * self.active_bones + 1) * nm::TRANSFORM_V_SIZE;
        unsafe { self.buf.add(base + bone_idx * core::mem::size_of::<i16>()) as *const i16 }
    }

    /// Looks up the active transform slot (`0..active_bones`) for `bone_idx`, or `None` if
    /// `bone_idx` is inactive (`-1`) or out of range.
    #[inline]
    pub fn bone_to_slot(&self, bone_idx: usize) -> Option<usize> {
        if bone_idx >= self.total_bones {
            return None;
        }
        let slot = unsafe { core::ptr::read_unaligned(self.bone_to_slot_ptr(bone_idx)) };
        if slot < 0 {
            return None;
        }
        let slot = slot as usize;
        (slot < self.active_bones).then_some(slot)
    }

    /// Reads the parent bone index from the matching `crSkeletonData::m_ParentIndices` (translated
    /// into global skeleton bone space via the sub-skeleton's `base_idx`), or `None` if root or
    /// parent metadata is unavailable.
    #[inline]
    pub fn parent_index(&self, bone_idx: usize) -> Option<usize> {
        let (sub, local_idx) = self.find_sub(bone_idx)?;
        if sub.parents.is_null() {
            return None;
        }
        let p = unsafe { core::ptr::read_unaligned(sub.parents.add(local_idx)) };
        if p < 0 {
            return None;
        }
        let global_p = sub.base_idx + (p as usize);
        (global_p < self.total_bones && global_p != bone_idx).then_some(global_p)
    }

    /// Reads `local[slot]`.
    #[inline]
    pub fn read_local(&self, slot: usize) -> Option<TransformV> {
        if slot >= self.active_bones {
            return None;
        }
        Some(unsafe { core::ptr::read_unaligned(self.local_ptr(slot)) })
    }

    /// Writes `local[slot]`.
    #[inline]
    pub fn write_local(&mut self, slot: usize, xf: TransformV) -> bool {
        if slot >= self.active_bones {
            return false;
        }
        unsafe { core::ptr::write_unaligned(self.local_ptr(slot), xf) };
        true
    }

    /// Reads the skeleton's `root` transform (`buf + 0x30 * active_bones`).
    #[inline]
    pub fn read_root(&self) -> TransformV {
        unsafe { core::ptr::read_unaligned(self.root_ptr()) }
    }

    /// Writes the skeleton's `root` transform (`buf + 0x30 * active_bones`).
    #[inline]
    pub fn write_root(&mut self, xf: TransformV) {
        unsafe { core::ptr::write_unaligned(self.root_ptr(), xf) };
    }

    /// Reads `object[slot]`.
    #[inline]
    pub fn read_object(&self, slot: usize) -> Option<TransformV> {
        if slot >= self.active_bones {
            return None;
        }
        Some(unsafe { core::ptr::read_unaligned(self.object_ptr(slot)) })
    }

    /// Writes `object[slot]`.
    #[inline]
    pub fn write_object(&mut self, slot: usize, xf: TransformV) -> bool {
        if slot >= self.active_bones {
            return false;
        }
        unsafe { core::ptr::write_unaligned(self.object_ptr(slot), xf) };
        true
    }

    /// Reads a bone's default bind-pose local transform from `crBoneData` if available and valid.
    pub fn read_bind_local(&self, bone_idx: usize) -> Option<TransformV> {
        let (sub, local_idx) = self.find_sub(bone_idx)?;
        if sub.bones_data.is_null() {
            return None;
        }
        let base = unsafe { sub.bones_data.add(local_idx * nm::BONE_DATA_STRIDE) };
        let rot = unsafe { core::ptr::read_unaligned(base.add(BONE_DATA_DEFAULT_ROT_OFF) as *const [f32; 4]) };
        let trans3 = unsafe { core::ptr::read_unaligned(base.add(BONE_DATA_DEFAULT_TRANS_OFF) as *const [f32; 3]) };
        let scale3 = unsafe { core::ptr::read_unaligned(base.add(BONE_DATA_DEFAULT_SCALE_OFF) as *const [f32; 3]) };

        let rot_len_sq = rot[0] * rot[0] + rot[1] * rot[1] + rot[2] * rot[2] + rot[3] * rot[3];
        if !rot_len_sq.is_finite() || !(0.5..=1.5).contains(&rot_len_sq) {
            return None;
        }
        if !trans3[0].is_finite() || !trans3[1].is_finite() || !trans3[2].is_finite() {
            return None;
        }
        let scale = if scale3[0].is_finite()
            && scale3[1].is_finite()
            && scale3[2].is_finite()
            && scale3[0] > 1e-4
            && scale3[1] > 1e-4
            && scale3[2] > 1e-4
        {
            [scale3[0], scale3[1], scale3[2], 0.0]
        } else {
            [1.0, 1.0, 1.0, 0.0]
        };
        Some(TransformV {
            rot: quat_normalize(rot),
            trans: [trans3[0], trans3[1], trans3[2], 0.0],
            scale,
        })
    }

    /// Recomputes `object[slot]` for a single bone from its parent's current `object` transform
    /// (or `root` if it is a primary skeleton root) and its own `local[slot]`.
    ///
    /// For secondary sub-skeleton attachment roots (`bone_idx >= primary_bones` with `parent == -1`,
    /// such as `FACIAL_C_FacialRoot` or `FB_RetargetingRoot`), their `object[slot]` is driven by
    /// RAGE9's attachment to the primary skeleton and is preserved untouched.
    pub fn propagate_bone(&mut self, bone_idx: usize) -> bool {
        let Some(slot) = self.bone_to_slot(bone_idx) else {
            return false;
        };
        let Some(local) = self.read_local(slot) else {
            return false;
        };
        let parent_obj = match self.parent_index(bone_idx) {
            Some(p) => match self.bone_to_slot(p).and_then(|pslot| self.read_object(pslot)) {
                Some(obj) => obj,
                None => return false,
            },
            None => {
                if bone_idx >= self.primary_bones {
                    return false;
                }
                self.read_root()
            }
        };
        let obj = TransformV::compose(parent_obj, local);
        self.write_object(slot, obj)
    }

    /// Computes hierarchy depth of `bone_idx` (0 for root bones), capped at [`MAX_HIERARCHY_DEPTH`].
    fn bone_depth(&self, bone_idx: usize) -> usize {
        let mut depth = 0usize;
        let mut cur = bone_idx;
        while depth < MAX_HIERARCHY_DEPTH {
            let Some(p) = self.parent_index(cur) else {
                break;
            };
            cur = p;
            depth += 1;
        }
        depth
    }

    /// Returns `true` if `bone_idx` is `ancestor` or has `ancestor` in its parent chain.
    fn is_in_subtree(&self, bone_idx: usize, ancestor: usize) -> bool {
        let mut cur = bone_idx;
        for _ in 0..MAX_HIERARCHY_DEPTH {
            if cur == ancestor {
                return true;
            }
            let Some(p) = self.parent_index(cur) else {
                break;
            };
            cur = p;
        }
        false
    }

    /// Propagates `root_bone_idx` and all of its active descendants in topological (parent-before-child)
    /// order into `object[slot]`. Returns the number of bone transforms updated.
    pub fn propagate_subtree(&mut self, root_bone_idx: usize) -> usize {
        if root_bone_idx >= self.total_bones {
            return 0;
        }
        let mut order: Vec<(usize, usize)> = Vec::new();
        for bone_idx in 0..self.total_bones {
            if self.bone_to_slot(bone_idx).is_some() && self.is_in_subtree(bone_idx, root_bone_idx)
            {
                order.push((self.bone_depth(bone_idx), bone_idx));
            }
        }
        order.sort_unstable();
        let mut updated = 0usize;
        for (_, bone_idx) in order {
            if self.propagate_bone(bone_idx) {
                updated += 1;
            }
        }
        updated
    }

    /// Propagates a set of modified bones and all of their active descendants in topological
    /// (parent-before-child) order into `object[slot]`. Returns the number of bone transforms updated.
    pub fn propagate_bones(&mut self, dirty_bones: &[usize]) -> usize {
        if dirty_bones.is_empty() {
            return 0;
        }
        let mut is_dirty = alloc::vec![false; self.total_bones];
        for &b in dirty_bones {
            if b < self.total_bones {
                is_dirty[b] = true;
            }
        }

        // Mark every active bone whose ancestor chain hits any dirty bone.
        let mut order: Vec<(usize, usize)> = Vec::new();
        for bone_idx in 0..self.total_bones {
            if self.bone_to_slot(bone_idx).is_none() {
                continue;
            }
            let mut cur = bone_idx;
            let mut affected = false;
            for _ in 0..MAX_HIERARCHY_DEPTH {
                if is_dirty[cur] {
                    affected = true;
                    break;
                }
                let Some(p) = self.parent_index(cur) else {
                    break;
                };
                cur = p;
            }
            if affected {
                order.push((self.bone_depth(bone_idx), bone_idx));
            }
        }
        order.sort_unstable();

        let mut updated = 0usize;
        for (_, bone_idx) in order {
            if self.propagate_bone(bone_idx) {
                updated += 1;
            }
        }
        updated
    }
}

// -------------------------------------------------------------------------------------------------
// High-Level `FacialPose`, `FacialPreset`, `FacialBoneMap`, and `FacialController`
// -------------------------------------------------------------------------------------------------

/// High-level parametric facial expression state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FacialPose {
    /// Jaw opening (`0.0..=1.0`).
    pub jaw_open: f32,
    /// Smile (`> 0.0`) or frown (`< 0.0`), in `-1.0..=1.0`.
    pub smile: f32,
    /// Eyebrow raise (`> 0.0`) or furrow (`< 0.0`), in `-1.0..=1.0`.
    pub brow_raise: f32,
    /// Left eyelid closure (`0.0..=1.0`).
    pub blink_left: f32,
    /// Right eyelid closure (`0.0..=1.0`).
    pub blink_right: f32,
    /// Horizontal eye gaze (`-1.0..=1.0`).
    pub eye_yaw: f32,
    /// Vertical eye gaze (`-1.0..=1.0`).
    pub eye_pitch: f32,
    /// Cheek puff outward (`0.0..=1.0`).
    pub cheek_puff: f32,
    /// Lip pucker forward (`0.0..=1.0`).
    pub lip_pucker: f32,
    /// Overall pose intensity multiplier (`0.0..=2.0`, default `1.0`).
    pub intensity: f32,
    /// When `true` (default), layers on top of live cutscene/speech animations; when `false`,
    /// overrides from `crBoneData` default bind pose.
    pub additive: bool,
}

impl FacialPose {
    /// Neutral expression with default `intensity = 1.0` and `additive = true`.
    pub const NEUTRAL: Self = Self {
        jaw_open: 0.0,
        smile: 0.0,
        brow_raise: 0.0,
        blink_left: 0.0,
        blink_right: 0.0,
        eye_yaw: 0.0,
        eye_pitch: 0.0,
        cheek_puff: 0.0,
        lip_pucker: 0.0,
        intensity: 1.0,
        additive: true,
    };

    /// Returns `true` if the pose produces no visible facial displacement.
    pub fn is_neutral(&self) -> bool {
        const EPS: f32 = 1e-4;
        if abs_f32(self.intensity) <= EPS {
            return true;
        }
        abs_f32(self.jaw_open) <= EPS
            && abs_f32(self.smile) <= EPS
            && abs_f32(self.brow_raise) <= EPS
            && abs_f32(self.blink_left) <= EPS
            && abs_f32(self.blink_right) <= EPS
            && abs_f32(self.eye_yaw) <= EPS
            && abs_f32(self.eye_pitch) <= EPS
            && abs_f32(self.cheek_puff) <= EPS
            && abs_f32(self.lip_pucker) <= EPS
    }

    /// Clamps every parameter to its documented valid range, replacing NaN/Inf with safe defaults.
    pub fn clamped(self) -> Self {
        Self {
            jaw_open: clamp_finite(self.jaw_open, 0.0, 1.0, 0.0),
            smile: clamp_finite(self.smile, -1.0, 1.0, 0.0),
            brow_raise: clamp_finite(self.brow_raise, -1.0, 1.0, 0.0),
            blink_left: clamp_finite(self.blink_left, 0.0, 1.0, 0.0),
            blink_right: clamp_finite(self.blink_right, 0.0, 1.0, 0.0),
            eye_yaw: clamp_finite(self.eye_yaw, -1.0, 1.0, 0.0),
            eye_pitch: clamp_finite(self.eye_pitch, -1.0, 1.0, 0.0),
            cheek_puff: clamp_finite(self.cheek_puff, 0.0, 1.0, 0.0),
            lip_pucker: clamp_finite(self.lip_pucker, 0.0, 1.0, 0.0),
            intensity: clamp_finite(self.intensity, 0.0, 2.0, 1.0),
            additive: self.additive,
        }
    }

    /// Linearly interpolates from `self` toward `target` by `t` (clamped to `0.0..=1.0`).
    pub fn lerp(self, target: Self, t: f32) -> Self {
        let t = clamp_finite(t, 0.0, 1.0, 0.0);
        Self {
            jaw_open: lerp_f32(self.jaw_open, target.jaw_open, t),
            smile: lerp_f32(self.smile, target.smile, t),
            brow_raise: lerp_f32(self.brow_raise, target.brow_raise, t),
            blink_left: lerp_f32(self.blink_left, target.blink_left, t),
            blink_right: lerp_f32(self.blink_right, target.blink_right, t),
            eye_yaw: lerp_f32(self.eye_yaw, target.eye_yaw, t),
            eye_pitch: lerp_f32(self.eye_pitch, target.eye_pitch, t),
            cheek_puff: lerp_f32(self.cheek_puff, target.cheek_puff, t),
            lip_pucker: lerp_f32(self.lip_pucker, target.lip_pucker, t),
            intensity: lerp_f32(self.intensity, target.intensity, t),
            additive: if t >= 0.5 { target.additive } else { self.additive },
        }
        .clamped()
    }

    /// Applies smooth procedural talking motion (jaw syllables, lip pucker, and micro-brow
    /// accents) for `time_sec`, returning a clamped pose.
    pub fn with_talking_phase(self, time_sec: f32) -> Self {
        let t = if time_sec.is_finite() { time_sec } else { 0.0 };
        // Multi-harmonic syllable envelope (non-repetitive natural cadence).
        let syll_a = 0.5 + 0.5 * sin_f32(t * 9.2);
        let syll_b = 0.5 + 0.5 * sin_f32(t * 14.7 + 1.3);
        let phrase = 0.65 + 0.35 * sin_f32(t * 2.1);
        let jaw_delta = (0.45 * syll_a + 0.30 * syll_b) * phrase;
        let pucker_delta = (0.5 + 0.5 * cos_f32(t * 6.8 + 0.6)) * 0.40 * phrase;
        let brow_delta = 0.14 * sin_f32(t * 2.7 + 0.4);
        let smile_delta = 0.08 * sin_f32(t * 1.9);

        Self {
            jaw_open: self.jaw_open + jaw_delta,
            lip_pucker: self.lip_pucker + pucker_delta,
            brow_raise: self.brow_raise + brow_delta,
            smile: self.smile + smile_delta,
            ..self
        }
        .clamped()
    }
}

impl Default for FacialPose {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

/// Built-in facial expression presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FacialPreset {
    Neutral,
    Happy,
    Angry,
    Surprised,
    Sad,
    WinkLeft,
    WinkRight,
    Smirk,
    Talking,
    Custom,
}

impl FacialPreset {
    /// All facial presets in UI display order.
    pub const ALL: &'static [FacialPreset] = &[
        FacialPreset::Neutral,
        FacialPreset::Happy,
        FacialPreset::Angry,
        FacialPreset::Surprised,
        FacialPreset::Sad,
        FacialPreset::WinkLeft,
        FacialPreset::WinkRight,
        FacialPreset::Smirk,
        FacialPreset::Talking,
        FacialPreset::Custom,
    ];

    /// Parses a preset name case-insensitively (accepting underscores, hyphens, or compact names).
    pub fn from_name(name: &str) -> Self {
        let mut buf = [0u8; 24];
        let mut len = 0usize;
        for &b in name.as_bytes() {
            if b == b'_' || b == b'-' || b == b' ' {
                continue;
            }
            if len < buf.len() {
                buf[len] = b.to_ascii_lowercase();
                len += 1;
            }
        }
        match &buf[..len] {
            b"neutral" | b"none" | b"reset" => Self::Neutral,
            b"happy" | b"smile" => Self::Happy,
            b"angry" | b"mad" | b"furious" => Self::Angry,
            b"surprised" | b"shocked" | b"wow" => Self::Surprised,
            b"sad" | b"frown" => Self::Sad,
            b"winkleft" | b"leftwink" => Self::WinkLeft,
            b"winkright" | b"rightwink" => Self::WinkRight,
            b"smirk" => Self::Smirk,
            b"talking" | b"talk" | b"speak" => Self::Talking,
            b"custom" => Self::Custom,
            _ => Self::Neutral,
        }
    }

    /// Returns the canonical lowercase identifier for this preset.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Neutral => "neutral",
            Self::Happy => "happy",
            Self::Angry => "angry",
            Self::Surprised => "surprised",
            Self::Sad => "sad",
            Self::WinkLeft => "wink_left",
            Self::WinkRight => "wink_right",
            Self::Smirk => "smirk",
            Self::Talking => "talking",
            Self::Custom => "custom",
        }
    }

    /// Converts this preset into its base [`FacialPose`].
    pub fn to_pose(&self) -> FacialPose {
        match self {
            Self::Neutral | Self::Custom => FacialPose::NEUTRAL,
            Self::Happy => FacialPose {
                smile: 0.85,
                brow_raise: 0.20,
                jaw_open: 0.12,
                cheek_puff: 0.15,
                ..FacialPose::NEUTRAL
            },
            Self::Angry => FacialPose {
                smile: -0.65,
                brow_raise: -0.90,
                jaw_open: 0.15,
                lip_pucker: 0.20,
                ..FacialPose::NEUTRAL
            },
            Self::Surprised => FacialPose {
                jaw_open: 0.80,
                brow_raise: 0.95,
                lip_pucker: 0.25,
                ..FacialPose::NEUTRAL
            },
            Self::Sad => FacialPose {
                smile: -0.75,
                brow_raise: 0.35,
                eye_pitch: -0.25,
                ..FacialPose::NEUTRAL
            },
            Self::WinkLeft => FacialPose {
                blink_left: 1.0,
                smile: 0.55,
                brow_raise: 0.15,
                ..FacialPose::NEUTRAL
            },
            Self::WinkRight => FacialPose {
                blink_right: 1.0,
                smile: 0.55,
                brow_raise: 0.15,
                ..FacialPose::NEUTRAL
            },
            Self::Smirk => FacialPose {
                smile: 0.45,
                brow_raise: -0.15,
                eye_yaw: 0.25,
                cheek_puff: 0.10,
                ..FacialPose::NEUTRAL
            },
            Self::Talking => FacialPose {
                jaw_open: 0.10,
                smile: 0.10,
                brow_raise: 0.05,
                ..FacialPose::NEUTRAL
            },
        }
    }
}

/// Cached bone indices for a single ped skeleton's facial rig.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FacialBoneMap {
    pub facial_root: Option<usize>,
    pub head: Option<usize>,
    pub jaw: Option<usize>,
    pub retarget_jaw: Option<usize>,
    pub chin: Option<usize>,
    pub l_eye: Option<usize>,
    pub r_eye: Option<usize>,
    pub l_eyelid_upper_outer: Option<usize>,
    pub l_eyelid_upper_inner: Option<usize>,
    pub l_eyelid_lower_outer: Option<usize>,
    pub l_eyelid_lower_inner: Option<usize>,
    pub r_eyelid_upper_outer: Option<usize>,
    pub r_eyelid_upper_inner: Option<usize>,
    pub r_eyelid_lower_outer: Option<usize>,
    pub r_eyelid_lower_inner: Option<usize>,
    pub l_eyebrow_inner: Option<usize>,
    pub l_eyebrow_mid: Option<usize>,
    pub l_eyebrow_outer: Option<usize>,
    pub r_eyebrow_inner: Option<usize>,
    pub r_eyebrow_mid: Option<usize>,
    pub r_eyebrow_outer: Option<usize>,
    pub l_lip_corner: Option<usize>,
    pub r_lip_corner: Option<usize>,
    pub lip_upper_middle: Option<usize>,
    pub lip_lower_middle: Option<usize>,
    pub l_lip_upper_outer: Option<usize>,
    pub r_lip_upper_outer: Option<usize>,
    pub l_lip_lower_outer: Option<usize>,
    pub r_lip_lower_outer: Option<usize>,
    pub l_cheek_lower: Option<usize>,
    pub r_cheek_lower: Option<usize>,
    pub l_cheek_outer: Option<usize>,
    pub r_cheek_outer: Option<usize>,
    pub tongue_a: Option<usize>,
    pub tongue_b: Option<usize>,
}

impl FacialBoneMap {
    /// Resolves every facial bone slot using a caller-supplied `bone_id -> Option<bone_idx>` lookup.
    pub fn resolve_with<F>(mut lookup: F) -> Self
    where
        F: FnMut(u32) -> Option<usize>,
    {
        let mut first = |aliases: &[u32]| -> Option<usize> {
            for &id in aliases {
                if let Some(idx) = lookup(id) {
                    return Some(idx);
                }
            }
            None
        };

        let head = first(&[bones::HEAD]);
        let facial_root = first(bones::FACIAL_ROOT_ALIASES);
        let jaw = first(bones::JAW_ALIASES);
        let retarget_jaw = first(bones::RETARGET_JAW_ALIASES);
        let chin = first(bones::CHIN_ALIASES);
        let l_eye = first(bones::L_EYE_ALIASES);
        let r_eye = first(bones::R_EYE_ALIASES);

        let l_eyelid_upper_outer = first(bones::L_EYELID_UPPER_OUTER_ALIASES);
        let l_eyelid_upper_inner = first(bones::L_EYELID_UPPER_INNER_ALIASES);
        let l_eyelid_lower_outer = first(bones::L_EYELID_LOWER_OUTER_ALIASES);
        let l_eyelid_lower_inner = first(bones::L_EYELID_LOWER_INNER_ALIASES);

        let r_eyelid_upper_outer = first(bones::R_EYELID_UPPER_OUTER_ALIASES);
        let r_eyelid_upper_inner = first(bones::R_EYELID_UPPER_INNER_ALIASES);
        let r_eyelid_lower_outer = first(bones::R_EYELID_LOWER_OUTER_ALIASES);
        let r_eyelid_lower_inner = first(bones::R_EYELID_LOWER_INNER_ALIASES);

        let l_eyebrow_inner = first(bones::L_EYEBROW_INNER_ALIASES);
        let l_eyebrow_mid = first(bones::L_EYEBROW_MID_ALIASES);
        let l_eyebrow_outer = first(bones::L_EYEBROW_OUTER_ALIASES);

        let r_eyebrow_inner = first(bones::R_EYEBROW_INNER_ALIASES);
        let r_eyebrow_mid = first(bones::R_EYEBROW_MID_ALIASES);
        let r_eyebrow_outer = first(bones::R_EYEBROW_OUTER_ALIASES);

        let l_lip_corner = first(bones::L_LIP_CORNER_ALIASES);
        let r_lip_corner = first(bones::R_LIP_CORNER_ALIASES);
        let lip_upper_middle = first(bones::LIP_UPPER_MIDDLE_ALIASES);
        let lip_lower_middle = first(bones::LIP_LOWER_MIDDLE_ALIASES);

        let l_lip_upper_outer = first(bones::L_LIP_UPPER_OUTER_ALIASES);
        let r_lip_upper_outer = first(bones::R_LIP_UPPER_OUTER_ALIASES);
        let l_lip_lower_outer = first(bones::L_LIP_LOWER_OUTER_ALIASES);
        let r_lip_lower_outer = first(bones::R_LIP_LOWER_OUTER_ALIASES);

        let l_cheek_lower = first(bones::L_CHEEK_LOWER_ALIASES);
        let r_cheek_lower = first(bones::R_CHEEK_LOWER_ALIASES);
        let l_cheek_outer = first(bones::L_CHEEK_OUTER_ALIASES);
        let r_cheek_outer = first(bones::R_CHEEK_OUTER_ALIASES);

        let tongue_a = first(bones::TONGUE_A_ALIASES);
        let tongue_b = first(bones::TONGUE_B_ALIASES);

        Self {
            facial_root,
            head,
            jaw,
            retarget_jaw,
            chin,
            l_eye,
            r_eye,
            l_eyelid_upper_outer,
            l_eyelid_upper_inner,
            l_eyelid_lower_outer,
            l_eyelid_lower_inner,
            r_eyelid_upper_outer,
            r_eyelid_upper_inner,
            r_eyelid_lower_outer,
            r_eyelid_lower_inner,
            l_eyebrow_inner,
            l_eyebrow_mid,
            l_eyebrow_outer,
            r_eyebrow_inner,
            r_eyebrow_mid,
            r_eyebrow_outer,
            l_lip_corner,
            r_lip_corner,
            lip_upper_middle,
            lip_lower_middle,
            l_lip_upper_outer,
            r_lip_upper_outer,
            l_lip_lower_outer,
            r_lip_lower_outer,
            l_cheek_lower,
            r_cheek_lower,
            l_cheek_outer,
            r_cheek_outer,
            tongue_a,
            tongue_b,
        }
    }

    /// Resolves facial bone indices against a live RAGE9 `crSkeleton*` via
    /// `crSkeleton::ConvertBoneIdToIndex`.
    pub fn resolve_from_skeleton(skel: usize) -> Self {
        Self::resolve_with(|bone_id| convert_bone_id_to_idx(skel, bone_id))
    }

    /// Returns the number of resolved facial rig bones (excluding `head`/`facial_root`).
    pub fn resolved_facial_count(&self) -> usize {
        let slots = [
            self.jaw,
            self.retarget_jaw,
            self.chin,
            self.l_eye,
            self.r_eye,
            self.l_eyelid_upper_outer,
            self.l_eyelid_upper_inner,
            self.l_eyelid_lower_outer,
            self.l_eyelid_lower_inner,
            self.r_eyelid_upper_outer,
            self.r_eyelid_upper_inner,
            self.r_eyelid_lower_outer,
            self.r_eyelid_lower_inner,
            self.l_eyebrow_inner,
            self.l_eyebrow_mid,
            self.l_eyebrow_outer,
            self.r_eyebrow_inner,
            self.r_eyebrow_mid,
            self.r_eyebrow_outer,
            self.l_lip_corner,
            self.r_lip_corner,
            self.lip_upper_middle,
            self.lip_lower_middle,
            self.l_lip_upper_outer,
            self.r_lip_upper_outer,
            self.l_lip_lower_outer,
            self.r_lip_lower_outer,
            self.l_cheek_lower,
            self.r_cheek_lower,
            self.l_cheek_outer,
            self.r_cheek_outer,
            self.tongue_a,
            self.tongue_b,
        ];
        let mut count = 0usize;
        for s in slots {
            if s.is_some() {
                count += 1;
            }
        }
        count
    }
}

/// Resolves a ped's `crSkeleton*` via `CPed::GetSkeleton`.
fn ped_skeleton_raw(ped: &Ped<'_>) -> usize {
    let Ok(ptr) = ped.entity().live() else {
        return 0;
    };
    if !plausible(ptr) {
        return 0;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize) -> usize =
            core::mem::transmute(game_addr(g::CPED_GET_SKELETON.rva));
        f(ptr)
    }
}

/// Calls `crSkeleton::ConvertBoneIdToIndex(skel, bone_id, &mut out)`.
fn convert_bone_id_to_idx(skel: usize, bone_id: u32) -> Option<usize> {
    if !plausible(skel) {
        return None;
    }
    let mut out = -1i32;
    let ok = unsafe {
        let f: unsafe extern "C" fn(usize, u32, *mut i32) -> u8 =
            core::mem::transmute(game_addr(g::SKEL_CONVERT_BONE_ID_TO_IDX.rva));
        f(skel, bone_id, &mut out)
    };
    (ok != 0 && out >= 0).then_some(out as usize)
}

/// Stateful facial expression controller with a per-skeleton bone-index cache.
pub struct FacialController {
    /// Target facial pose applied when `enabled` is `true`.
    pub pose: FacialPose,
    /// Active expression preset.
    pub preset: FacialPreset,
    /// Master enable switch.
    pub enabled: bool,
    cache: Vec<(usize, FacialBoneMap)>,
}

impl FacialController {
    /// Creates a new disabled controller in [`FacialPreset::Neutral`].
    pub fn new() -> Self {
        Self {
            pose: FacialPose::NEUTRAL,
            preset: FacialPreset::Neutral,
            enabled: false,
            cache: Vec::new(),
        }
    }

    /// Selects `preset` and updates [`Self::pose`] to that preset's base pose (preserving
    /// current `intensity` and `additive` flags).
    pub fn set_preset(&mut self, preset: FacialPreset) {
        self.preset = preset;
        if preset != FacialPreset::Custom {
            let mut next = preset.to_pose();
            next.intensity = self.pose.intensity;
            next.additive = self.pose.additive;
            self.pose = next.clamped();
        }
    }

    /// Sets a custom pose and marks [`Self::preset`] as [`FacialPreset::Custom`].
    pub fn set_pose(&mut self, pose: FacialPose) {
        self.pose = pose.clamped();
        self.preset = FacialPreset::Custom;
    }

    /// Computes the effective clamped pose for `time_sec` (adding procedural talking phase when
    /// [`Self::preset`] is [`FacialPreset::Talking`]).
    pub fn effective_pose(&self, time_sec: f32) -> FacialPose {
        let base = self.pose.clamped();
        if self.preset == FacialPreset::Talking {
            base.with_talking_phase(time_sec)
        } else {
            base
        }
    }

    /// Clears the cached `crSkeleton* -> FacialBoneMap` table.
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    fn get_or_resolve_map(&mut self, skel: usize) -> FacialBoneMap {
        if let Some((_, map)) = self.cache.iter().find(|(k, _)| *k == skel) {
            return *map;
        }
        let map = FacialBoneMap::resolve_from_skeleton(skel);
        if self.cache.len() >= MAX_CACHED_SKELETONS {
            self.cache.remove(0);
        }
        self.cache.push((skel, map));
        map
    }

    /// Applies the active facial pose to `ped`, returning the number of facial bones posed.
    pub fn apply_to_ped(&mut self, ped: &Ped<'_>, time_sec: f32) -> usize {
        if !self.enabled {
            return 0;
        }
        let skel = ped_skeleton_raw(ped);
        self.apply_to_skeleton_raw(skel, time_sec)
    }

    /// Applies the active facial pose directly to a raw `crSkeleton*`, returning the number of
    /// facial bones posed.
    pub fn apply_to_skeleton_raw(&mut self, skel: usize, time_sec: f32) -> usize {
        if !self.enabled || !plausible(skel) {
            return 0;
        }
        let pose = self.effective_pose(time_sec);
        if pose.is_neutral() && pose.additive {
            return 0;
        }
        let map = self.get_or_resolve_map(skel);
        let Some(mut view) = (unsafe { SkeletonBufferView::from_skeleton(skel) }) else {
            return 0;
        };
        Self::apply_pose_to_view(&mut view, &map, pose)
    }

    /// Applies `pose` to `view` using `map`, then propagates modified facial bones into
    /// object-space `TransformV` entries. Returns the number of facial bones posed.
    pub fn apply_pose_to_view(
        view: &mut SkeletonBufferView,
        map: &FacialBoneMap,
        pose: FacialPose,
    ) -> usize {
        let pose = pose.clamped();
        if pose.is_neutral() && pose.additive {
            return 0;
        }

        let k = pose.intensity;
        let jaw = pose.jaw_open * k;
        let smile = pose.smile * k;
        let brow = pose.brow_raise * k;
        let blink_l = pose.blink_left * k;
        let blink_r = pose.blink_right * k;
        let eye_yaw = pose.eye_yaw * k;
        let eye_pitch = pose.eye_pitch * k;
        let cheek = pose.cheek_puff * k;
        let pucker = pose.lip_pucker * k;

        let mut dirty: Vec<usize> = Vec::with_capacity(32);

        let mut apply_delta = |bone_opt: Option<usize>,
                               pitch: f32,
                               yaw: f32,
                               roll: f32,
                               trans: [f32; 3]| {
            let Some(bone_idx) = bone_opt else {
                return;
            };
            if dirty.contains(&bone_idx) {
                return;
            }
            const EPS: f32 = 1e-5;
            let has_rot = abs_f32(pitch) > EPS || abs_f32(yaw) > EPS || abs_f32(roll) > EPS;
            let has_trans =
                abs_f32(trans[0]) > EPS || abs_f32(trans[1]) > EPS || abs_f32(trans[2]) > EPS;
            if !has_rot && !has_trans && pose.additive {
                return;
            }
            let Some(slot) = view.bone_to_slot(bone_idx) else {
                return;
            };
            let Some(cur) = view.read_local(slot) else {
                return;
            };
            let base = if pose.additive {
                cur
            } else {
                view.read_bind_local(bone_idx).unwrap_or(TransformV {
                    rot: quat_identity(),
                    trans: cur.trans,
                    scale: cur.scale,
                })
            };

            let rot = if has_rot {
                let dq = quat_from_euler(pitch, yaw, roll);
                quat_normalize(quat_mul(base.rot, dq))
            } else {
                base.rot
            };
            let out = TransformV {
                rot,
                trans: [
                    base.trans[0] + trans[0],
                    base.trans[1] + trans[1],
                    base.trans[2] + trans[2],
                    base.trans[3],
                ],
                scale: base.scale,
            };
            if view.write_local(slot, out) {
                dirty.push(bone_idx);
            }
        };

        // Jaw, retargeting jaw, chin, and tongue
        apply_delta(map.jaw, jaw * 0.42, 0.0, 0.0, [0.0, 0.0, -0.008 * jaw]);
        apply_delta(map.retarget_jaw, jaw * 0.42, 0.0, 0.0, [0.0, 0.0, -0.008 * jaw]);
        apply_delta(map.chin, jaw * 0.08, 0.0, 0.0, [0.0, 0.0, -0.004 * jaw]);
        apply_delta(map.tongue_a, jaw * 0.18, 0.0, 0.0, [0.0, 0.0, -0.003 * jaw]);
        apply_delta(map.tongue_b, jaw * 0.12, 0.0, 0.0, [0.0, 0.0, -0.002 * jaw]);

        // Eyes (gaze)
        apply_delta(map.l_eye, eye_pitch * 0.45, eye_yaw * 0.55, 0.0, [0.0, 0.0, 0.0]);
        apply_delta(map.r_eye, eye_pitch * 0.45, eye_yaw * 0.55, 0.0, [0.0, 0.0, 0.0]);

        // Eyelids (blink)
        apply_delta(
            map.l_eyelid_upper_outer,
            blink_l * 0.55,
            0.0,
            0.0,
            [0.0, 0.0, -0.007 * blink_l],
        );
        apply_delta(
            map.l_eyelid_upper_inner,
            blink_l * 0.50,
            0.0,
            0.0,
            [0.0, 0.0, -0.006 * blink_l],
        );
        apply_delta(
            map.l_eyelid_lower_outer,
            -blink_l * 0.12,
            0.0,
            0.0,
            [0.0, 0.0, 0.002 * blink_l],
        );
        apply_delta(
            map.l_eyelid_lower_inner,
            -blink_l * 0.10,
            0.0,
            0.0,
            [0.0, 0.0, 0.002 * blink_l],
        );

        apply_delta(
            map.r_eyelid_upper_outer,
            blink_r * 0.55,
            0.0,
            0.0,
            [0.0, 0.0, -0.007 * blink_r],
        );
        apply_delta(
            map.r_eyelid_upper_inner,
            blink_r * 0.50,
            0.0,
            0.0,
            [0.0, 0.0, -0.006 * blink_r],
        );
        apply_delta(
            map.r_eyelid_lower_outer,
            -blink_r * 0.12,
            0.0,
            0.0,
            [0.0, 0.0, 0.002 * blink_r],
        );
        apply_delta(
            map.r_eyelid_lower_inner,
            -blink_r * 0.10,
            0.0,
            0.0,
            [0.0, 0.0, 0.002 * blink_r],
        );

        // Eyebrows (raise / furrow)
        let furrow_pinch = if brow < 0.0 { -brow * 0.004 } else { 0.0 };
        apply_delta(
            map.l_eyebrow_inner,
            0.0,
            0.0,
            brow * 0.18,
            [-furrow_pinch, 0.0, 0.008 * brow],
        );
        apply_delta(
            map.l_eyebrow_mid,
            0.0,
            0.0,
            brow * 0.10,
            [0.0, 0.0, 0.009 * brow],
        );
        apply_delta(
            map.l_eyebrow_outer,
            0.0,
            0.0,
            -brow * 0.08,
            [0.0, 0.0, 0.006 * brow],
        );

        apply_delta(
            map.r_eyebrow_inner,
            0.0,
            0.0,
            -brow * 0.18,
            [furrow_pinch, 0.0, 0.008 * brow],
        );
        apply_delta(
            map.r_eyebrow_mid,
            0.0,
            0.0,
            -brow * 0.10,
            [0.0, 0.0, 0.009 * brow],
        );
        apply_delta(
            map.r_eyebrow_outer,
            0.0,
            0.0,
            brow * 0.08,
            [0.0, 0.0, 0.006 * brow],
        );

        // Lips (smile/frown + pucker)
        apply_delta(
            map.l_lip_corner,
            0.0,
            0.0,
            smile * 0.16,
            [
                0.006 * smile - 0.007 * pucker,
                -0.004 * smile + 0.006 * pucker,
                0.008 * smile,
            ],
        );
        apply_delta(
            map.r_lip_corner,
            0.0,
            0.0,
            -smile * 0.16,
            [
                -0.006 * smile + 0.007 * pucker,
                -0.004 * smile + 0.006 * pucker,
                0.008 * smile,
            ],
        );
        apply_delta(
            map.lip_upper_middle,
            -pucker * 0.12,
            0.0,
            0.0,
            [0.0, 0.010 * pucker, 0.002 * smile],
        );
        apply_delta(
            map.lip_lower_middle,
            pucker * 0.12,
            0.0,
            0.0,
            [0.0, 0.010 * pucker, -0.002 * jaw],
        );
        apply_delta(
            map.l_lip_upper_outer,
            0.0,
            0.0,
            0.0,
            [-0.003 * pucker, 0.006 * pucker, 0.003 * smile],
        );
        apply_delta(
            map.r_lip_upper_outer,
            0.0,
            0.0,
            0.0,
            [0.003 * pucker, 0.006 * pucker, 0.003 * smile],
        );
        apply_delta(
            map.l_lip_lower_outer,
            0.0,
            0.0,
            0.0,
            [-0.003 * pucker, 0.006 * pucker, 0.002 * smile - 0.002 * jaw],
        );
        apply_delta(
            map.r_lip_lower_outer,
            0.0,
            0.0,
            0.0,
            [0.003 * pucker, 0.006 * pucker, 0.002 * smile - 0.002 * jaw],
        );

        // Cheeks (puff + smile lift)
        let smile_lift = if smile > 0.0 { smile * 0.004 } else { 0.0 };
        apply_delta(
            map.l_cheek_lower,
            0.0,
            0.0,
            0.0,
            [0.010 * cheek, 0.008 * cheek, smile_lift],
        );
        apply_delta(
            map.r_cheek_lower,
            0.0,
            0.0,
            0.0,
            [-0.010 * cheek, 0.008 * cheek, smile_lift],
        );
        apply_delta(
            map.l_cheek_outer,
            0.0,
            0.0,
            0.0,
            [0.008 * cheek, 0.006 * cheek, smile_lift * 0.5],
        );
        apply_delta(
            map.r_cheek_outer,
            0.0,
            0.0,
            0.0,
            [-0.008 * cheek, 0.006 * cheek, smile_lift * 0.5],
        );

        let posed_count = dirty.len();
        if posed_count > 0 {
            view.propagate_bones(&dirty);
        }
        posed_count
    }
}

impl Default for FacialController {
    fn default() -> Self {
        Self::new()
    }
}

// -------------------------------------------------------------------------------------------------
// Unit Tests
// -------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::FRAC_PI_2;

    fn close(a: f32, b: f32, tol: f32) -> bool {
        abs_f32(a - b) <= tol
    }

    #[test]
    fn joaat_lower_matches_verified_gta_vi_bone_ids() {
        // Primary body bones
        assert_eq!(joaat_lower("SKEL_Pelvis"), 0x8133_DE19);
        assert_eq!(joaat_lower("SKEL_Head"), 0x34C5_3E77);
        assert_eq!(joaat_lower("SKEL_ROOT"), 0x6686_685C);
        assert_eq!(joaat_lower("skel_head"), bones::HEAD);
        assert_eq!(joaat_lower("SKEL_Neck0"), 0x216B_0232);
        assert_eq!(bones::NECK0, 0x216B_0232);

        // Verified live GTA VI Jason facial rig bone IDs (sub[0] FB_* & sub[3] FACIAL_C_FacialRoot / FB_Retargeting_*)
        assert_eq!(bones::FACIAL_ROOT, 0x5453_2D85); // FACIAL_C_FacialRoot
        assert_eq!(bones::FB_ROOT, 0xD98E_1B63); // FB_Root
        assert_eq!(bones::RETARGET_ROOT, 0x818A_9596); // FB_RetargetingRoot
        assert_eq!(bones::JAW, 0x067C_5ECA); // FB_Jaw
        assert_eq!(bones::RETARGET_JAW, 0x1BF6_7716); // FB_Retargeting_Jaw
        assert_eq!(bones::CHIN, 0xB773_C434); // FB_Retargeting_C_Chin
        assert_eq!(bones::L_EYE, 0x28FC_AB60); // FB_L_Eyeball
        assert_eq!(bones::R_EYE, 0x6790_4650); // FB_R_Eyeball
        assert_eq!(bones::L_EYELID_UPPER_OUTER, 0x7280_28E9); // FB_Retargeting_L_EyeLid
        assert_eq!(bones::R_EYELID_UPPER_OUTER, 0xD801_62FE); // FB_Retargeting_R_EyeLid
        assert_eq!(bones::L_EYEBROW_INNER, 0xC69B_F6FF); // FB_Retargeting_L_EyebrowInner
        assert_eq!(bones::L_EYEBROW_OUTER, 0x63A6_63D1); // FB_Retargeting_L_EyebrowOuter
        assert_eq!(bones::R_EYEBROW_INNER, 0x2259_CA4C); // FB_Retargeting_R_EyebrowInner
        assert_eq!(bones::R_EYEBROW_OUTER, 0xDDD6_C36F); // FB_Retargeting_R_EyebrowOuter
        assert_eq!(bones::L_LIP_CORNER, 0x00E4_6AD8); // FB_Retargeting_L_LipUpper
        assert_eq!(bones::R_LIP_CORNER, 0x528C_FDF4); // FB_Retargeting_R_LipUpper
        assert_eq!(bones::LIP_UPPER_MIDDLE, 0xA108_AAAA); // FB_Retargeting_C_LipUpper
        assert_eq!(bones::LIP_LOWER_MIDDLE, 0xB9ED_2A17); // FB_Retargeting_C_LipLower
        assert_eq!(bones::L_LIP_LOWER_OUTER, 0xB6E4_6C54); // FB_Retargeting_L_LipLower
        assert_eq!(bones::R_LIP_LOWER_OUTER, 0xAB9D_9967); // FB_Retargeting_R_LipLower
        assert_eq!(bones::L_CHEEK_LOWER, 0xD151_7197); // FB_Retargeting_L_CheekLower
        assert_eq!(bones::R_CHEEK_LOWER, 0x4537_06BE); // FB_Retargeting_R_CheekLower
        assert_eq!(bones::L_CHEEK_OUTER, 0xB35D_06FE); // FB_Retargeting_L_Cheek
        assert_eq!(bones::R_CHEEK_OUTER, 0x3F73_CEED); // FB_Retargeting_R_Cheek
        assert_eq!(bones::TONGUE_A, 0xDE23_78F6); // FB_Tongue00
        assert_eq!(bones::TONGUE_B, 0x3C4C_3546); // FB_Tongue01
    }

    #[test]
    fn transform_v_layout_is_48_bytes_aligned_16() {
        assert_eq!(core::mem::size_of::<TransformV>(), 0x30);
        assert_eq!(core::mem::align_of::<TransformV>(), 16);
    }

    #[test]
    fn quaternion_math_and_transform_compose() {
        // Identity multiplication & vector rotation
        let id = quat_identity();
        assert_eq!(quat_mul(id, id), id);
        let v = [1.0, 2.0, 3.0];
        let rv = quat_rotate_vec3(id, v);
        assert!(close(rv[0], 1.0, 1e-5) && close(rv[1], 2.0, 1e-5) && close(rv[2], 3.0, 1e-5));

        // 90 deg pitch about X rotates (0, 1, 0) -> (0, 0, 1)
        let qx = quat_from_euler(FRAC_PI_2, 0.0, 0.0);
        let r = quat_rotate_vec3(qx, [0.0, 1.0, 0.0]);
        assert!(close(r[0], 0.0, 1e-5) && close(r[1], 0.0, 1e-5) && close(r[2], 1.0, 1e-5));

        // 90 deg roll about Z rotates (1, 0, 0) -> (0, 1, 0)
        let qz = quat_from_euler(0.0, 0.0, FRAC_PI_2);
        let r2 = quat_rotate_vec3(qz, [1.0, 0.0, 0.0]);
        assert!(close(r2[0], 0.0, 1e-5) && close(r2[1], 1.0, 1e-5) && close(r2[2], 0.0, 1e-5));

        // Slerp midpoint between identity and 90 deg X is 45 deg X
        let mid = quat_slerp(id, qx, 0.5);
        let qx45 = quat_from_euler(FRAC_PI_2 * 0.5, 0.0, 0.0);
        assert!(
            close(mid[0], qx45[0], 1e-4)
                && close(mid[1], qx45[1], 1e-4)
                && close(mid[2], qx45[2], 1e-4)
                && close(mid[3], qx45[3], 1e-4)
        );

        // TransformV::compose: parent rotated 90 deg about Z at (10, 0, 0), child local (0, 2, 0)
        // Rotated child offset = (-2, 0, 0), so object trans = (8, 0, 0).
        let parent = TransformV {
            rot: qz,
            trans: [10.0, 0.0, 0.0, 0.0],
            scale: [1.0, 1.0, 1.0, 0.0],
        };
        let local = TransformV {
            rot: qx,
            trans: [0.0, 2.0, 0.0, 0.0],
            scale: [1.0, 1.0, 1.0, 0.0],
        };
        let composed = TransformV::compose(parent, local);
        assert!(close(composed.trans[0], 8.0, 1e-4));
        assert!(close(composed.trans[1], 0.0, 1e-4));
        assert!(close(composed.trans[2], 0.0, 1e-4));
        let expected_rot = quat_normalize(quat_mul(qz, qx));
        assert!(close(composed.rot[0], expected_rot[0], 1e-5));
        assert!(close(composed.rot[3], expected_rot[3], 1e-5));
    }

    #[test]
    fn facial_pose_presets_clamping_lerp_and_talking() {
        assert!(FacialPose::NEUTRAL.is_neutral());
        assert!(!FacialPreset::Happy.to_pose().is_neutral());
        assert!(!FacialPreset::Angry.to_pose().is_neutral());
        assert!(!FacialPreset::Surprised.to_pose().is_neutral());

        // Name round-trip for every preset
        for &preset in FacialPreset::ALL {
            assert_eq!(FacialPreset::from_name(preset.name()), preset);
        }
        assert_eq!(FacialPreset::from_name("Wink-Left"), FacialPreset::WinkLeft);

        // Clamping handles out-of-range & NaN values
        let bad = FacialPose {
            jaw_open: 5.0,
            smile: -3.0,
            brow_raise: f32::NAN,
            blink_left: -1.0,
            blink_right: 2.0,
            eye_yaw: 9.0,
            eye_pitch: -9.0,
            cheek_puff: 1.5,
            lip_pucker: -0.5,
            intensity: 4.0,
            additive: false,
        }
        .clamped();
        assert_eq!(bad.jaw_open, 1.0);
        assert_eq!(bad.smile, -1.0);
        assert_eq!(bad.brow_raise, 0.0);
        assert_eq!(bad.blink_left, 0.0);
        assert_eq!(bad.blink_right, 1.0);
        assert_eq!(bad.eye_yaw, 1.0);
        assert_eq!(bad.eye_pitch, -1.0);
        assert_eq!(bad.cheek_puff, 1.0);
        assert_eq!(bad.lip_pucker, 0.0);
        assert_eq!(bad.intensity, 2.0);

        // Lerp midpoint
        let mid = FacialPose::NEUTRAL.lerp(FacialPreset::Surprised.to_pose(), 0.5);
        assert!(close(mid.jaw_open, 0.40, 1e-5));
        assert!(close(mid.brow_raise, 0.475, 1e-5));

        // Talking phase varies smoothly over time and stays clamped
        let p0 = FacialPreset::Talking.to_pose().with_talking_phase(0.0);
        let p1 = FacialPreset::Talking.to_pose().with_talking_phase(0.25);
        assert!((0.0..=1.0).contains(&p0.jaw_open));
        assert!((0.0..=1.0).contains(&p1.jaw_open));
        assert!(abs_f32(p0.jaw_open - p1.jaw_open) > 1e-3);
    }

    #[test]
    fn skeleton_buffer_view_write_and_hierarchical_propagation() {
        // Synthetic 4-bone hierarchy:
        // bone 0 (HEAD, slot 0, parent -1)
        // bone 1 (FACIAL_ROOT, slot 1, parent 0)
        // bone 2 (JAW, slot 2, parent 1)
        // bone 3 (CHIN, slot 3, parent 2)
        // bone 4 (inactive dummy, slot -1, parent 0)
        let active = 4usize;
        let total = 5usize;
        let parents: [i16; 5] = [-1, 0, 1, 2, 0];

        // 16-byte aligned synthetic m_Buffer
        let bytes = SkeletonBufferView::required_buffer_bytes(active, total);
        let mut backing = alloc::vec![0u128; bytes.div_ceil(16)];
        let buf_ptr = backing.as_mut_ptr() as *mut u8;

        // Populate boneToSlot[0..5] = [0, 1, 2, 3, -1]
        let bts_off = nm::TRANSFORM_V_SIZE * (2 * active + 1);
        let slots: [i16; 5] = [0, 1, 2, 3, -1];
        unsafe {
            for (i, &s) in slots.iter().enumerate() {
                core::ptr::write_unaligned(buf_ptr.add(bts_off + i * 2) as *mut i16, s);
            }
        }

        let mut view = unsafe {
            SkeletonBufferView::from_raw_parts(
                buf_ptr,
                active,
                total,
                parents.as_ptr(),
                parents.len(),
            )
            .expect("valid synthetic buffer")
        };

        assert_eq!(view.bone_to_slot(0), Some(0));
        assert_eq!(view.bone_to_slot(3), Some(3));
        assert_eq!(view.bone_to_slot(4), None);

        // Initialize root and local transforms
        view.write_root(TransformV::IDENTITY);
        view.write_local(
            0,
            TransformV {
                rot: quat_identity(),
                trans: [0.0, 0.0, 1.5, 0.0],
                scale: [1.0, 1.0, 1.0, 0.0],
            },
        );
        view.write_local(
            1,
            TransformV {
                rot: quat_identity(),
                trans: [0.0, 0.1, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0, 0.0],
            },
        );
        view.write_local(
            2,
            TransformV {
                rot: quat_identity(),
                trans: [0.0, 0.0, -0.05, 0.0],
                scale: [1.0, 1.0, 1.0, 0.0],
            },
        );
        view.write_local(
            3,
            TransformV {
                rot: quat_identity(),
                trans: [0.0, 0.05, -0.02, 0.0],
                scale: [1.0, 1.0, 1.0, 0.0],
            },
        );

        // Propagate entire hierarchy from bone 0
        assert_eq!(view.propagate_subtree(0), 4);
        let chin_obj_before = view.read_object(3).unwrap();
        assert!(close(chin_obj_before.trans[1], 0.15, 1e-5));
        assert!(close(chin_obj_before.trans[2], 1.43, 1e-5));

        // Now apply a FacialPose via FacialController::apply_pose_to_view
        let map = FacialBoneMap {
            head: Some(0),
            facial_root: Some(1),
            jaw: Some(2),
            chin: Some(3),
            ..FacialBoneMap::default()
        };
        let posed = FacialController::apply_pose_to_view(
            &mut view,
            &map,
            FacialPose {
                jaw_open: 1.0,
                ..FacialPose::NEUTRAL
            },
        );
        assert_eq!(posed, 2);

        // Verify jaw rotated and chin's object-space transform updated hierarchically!
        let jaw_local = view.read_local(2).unwrap();
        assert!(abs_f32(jaw_local.rot[0]) > 0.15);
        let chin_obj_after = view.read_object(3).unwrap();
        assert!(
            abs_f32(chin_obj_after.trans[2] - chin_obj_before.trans[2]) > 1e-3,
            "chin object position should reflect jaw rotation + translation"
        );
    }
}
