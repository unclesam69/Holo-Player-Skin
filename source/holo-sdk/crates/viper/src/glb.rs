//! `#![no_std]` glTF 2.0 `.glb` parser, humanoid + facial bone retargeter, auto-skinner,
//! and RAGE9-ready native meshlet packer.
//!
//! Pure `core` + `alloc` with zero external crate dependencies so mods compiled for
//! `x86_64-pc-windows-msvc` (`#![no_std]`) can load embedded or disk `.glb` models directly
//! into RAGE9 vertex/index/meshlet buffers.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

/// Maximum unique vertices per GPU meshlet (standard D3D12 / RAGE9 bound).
pub const MESHLET_MAX_VERTICES: usize = 128;
/// Maximum triangles per GPU meshlet (standard D3D12 / RAGE9 bound).
pub const MESHLET_MAX_TRIANGLES: usize = 128;

const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const GLB_CHUNK_JSON: u32 = 0x4E4F_534A; // "JSON"
const GLB_CHUNK_BIN: u32 = 0x004E_4942; // "BIN\0"

// glTF 2.0 component types
const COMP_BYTE: u32 = 5120;
const COMP_UBYTE: u32 = 5121;
const COMP_SHORT: u32 = 5122;
const COMP_USHORT: u32 = 5123;
const COMP_UINT: u32 = 5125;
const COMP_FLOAT: u32 = 5126;

/// Errors returned while parsing a binary `.glb` container or extracting glTF 2.0 geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlbError {
    /// Input buffer is shorter than the 12-byte GLB header or a declared chunk length.
    TooShort,
    /// Header magic does not equal `0x46546C67` ("glTF").
    BadMagic,
    /// GLB version is not 2.
    UnsupportedVersion,
    /// Container has no JSON chunk (`0x4E4F534A`).
    MissingJsonChunk,
    /// JSON chunk is not valid UTF-8 or failed to parse.
    InvalidJson,
    /// An accessor or embedded image references the BIN chunk (`0x004E4942`), which is absent.
    MissingBinChunk,
    /// An accessor, buffer view, or component type is out of bounds or unsupported.
    InvalidAccessor,
    /// The glTF scene contained no triangle geometry.
    EmptyMesh,
}

impl fmt::Display for GlbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => f.write_str("GLB data is truncated"),
            Self::BadMagic => f.write_str("invalid GLB magic (expected 'glTF')"),
            Self::UnsupportedVersion => f.write_str("unsupported GLB version (expected 2)"),
            Self::MissingJsonChunk => f.write_str("GLB is missing the JSON chunk"),
            Self::InvalidJson => f.write_str("GLB JSON chunk is invalid"),
            Self::MissingBinChunk => f.write_str("GLB is missing the BIN chunk"),
            Self::InvalidAccessor => f.write_str("invalid glTF accessor or bufferView"),
            Self::EmptyMesh => f.write_str("GLB contains no triangle geometry"),
        }
    }
}

/// Target coordinate system for extracted mesh positions, normals, and tangents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoordSystem {
    /// GTA VI / RAGE9 right-handed Z-up: `(x, -z, y)` (proper +90° rotation around X).
    #[default]
    GtaZUp,
    /// Native glTF 2.0 right-handed Y-up: `(x, y, z)`.
    GltfYUp,
}

/// Embedded PBR texture bytes sliced from the GLB BIN chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedImage {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// Extracted glTF 2.0 PBR metallic-roughness material.
#[derive(Debug, Clone, PartialEq)]
pub struct GlbMaterial {
    pub name: String,
    pub base_color_factor: [f32; 4],
    pub metallic_factor: f32,
    pub roughness_factor: f32,
    pub base_color_image: Option<EmbeddedImage>,
    pub normal_image: Option<EmbeddedImage>,
    pub metallic_roughness_image: Option<EmbeddedImage>,
}

impl Default for GlbMaterial {
    fn default() -> Self {
        Self {
            name: String::new(),
            base_color_factor: [1.0, 1.0, 1.0, 1.0],
            metallic_factor: 1.0,
            roughness_factor: 1.0,
            base_color_image: None,
            normal_image: None,
            metallic_roughness_image: None,
        }
    }
}

/// Extracted mesh, skin, and material data from a `.glb` asset.
#[derive(Debug, Clone)]
pub struct GlbAsset {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 4]>,
    pub uvs: Vec<[f32; 2]>,
    pub colors: Vec<[u8; 4]>,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    /// Per-triangle material index into [`Self::materials`] (`u16::MAX` if no material).
    /// Length matches `indices.len() / 3`.
    pub triangle_materials: Vec<u16>,
    pub joint_names: Vec<String>,
    /// Per joint: the index of its parent joint (`None` for a root, or when the file has no
    /// joint hierarchy). Same length as [`Self::joint_names`] when read from a `.glb`.
    pub joint_parents: Vec<Option<u16>>,
    pub inverse_bind_matrices: Vec<[f32; 16]>,
    pub materials: Vec<GlbMaterial>,
    pub coord_system: CoordSystem,
}

/// GTA VI 32-bit lowercase JOAAT humanoid body and facial bone IDs.
pub mod bones {
    /// Computes the 32-bit lowercase Jenkins one-at-a-time (JOAAT) hash used by RAGE9.
    pub const fn joaat_lower(s: &str) -> u32 {
        let bytes = s.as_bytes();
        let mut h: u32 = 0;
        let mut i = 0;
        while i < bytes.len() {
            let mut b = bytes[i];
            if b >= b'A' && b <= b'Z' {
                b += 32;
            }
            h = h.wrapping_add(b as u32);
            h = h.wrapping_add(h << 10);
            h ^= h >> 6;
            i += 1;
        }
        h = h.wrapping_add(h << 3);
        h ^= h >> 11;
        h = h.wrapping_add(h << 15);
        h
    }

    // Humanoid body bones (matching crates/viper-layout/src/game.rs::native_mesh::BONE_*)
    pub const SKEL_ROOT: u32 = 0x6686_685C;
    pub const SKEL_PELVIS: u32 = 0x8133_DE19;
    pub const SKEL_SPINE0: u32 = 0x41E5_D6A1;
    pub const SKEL_SPINE1: u32 = 0xE072_93B0;
    pub const SKEL_SPINE2: u32 = 0xF242_374F;
    pub const SKEL_SPINE3: u32 = 0x2B3F_A955;
    pub const SKEL_SPINE4: u32 = 0xFA0C_C6E4;
    pub const SKEL_SPINE5: u32 = 0xA54D_1D66;
    pub const SKEL_NECK0: u32 = 0x216B_0232;
    pub const SKEL_NECK1: u32 = 0x5F05_7D66;
    pub const SKEL_NECK2: u32 = 0x4F97_DE8B;
    pub const SKEL_NECK3: u32 = 0x7A87_3469;
    pub const SKEL_HEAD: u32 = 0x34C5_3E77;

    pub const SKEL_L_CLAVICLE: u32 = 0xFB61_FBB5;
    pub const SKEL_L_UPPER_ARM: u32 = 0x3363_E579;
    pub const SKEL_L_FOREARM: u32 = 0x052E_A8FA;
    pub const SKEL_L_HAND: u32 = 0xA49B_BD43;

    pub const SKEL_R_CLAVICLE: u32 = 0xB130_45DC;
    pub const SKEL_R_UPPER_ARM: u32 = 0x0295_D8F8;
    pub const SKEL_R_FOREARM: u32 = 0xB409_B89D;
    pub const SKEL_R_HAND: u32 = 0xB35A_BA83;

    pub const SKEL_L_THIGH: u32 = 0x3314_F242;
    pub const SKEL_L_CALF: u32 = 0xAF6F_89C0;
    pub const SKEL_L_FOOT: u32 = 0x3EC3_BB37;
    pub const SKEL_L_TOE0: u32 = 0x7E92_B994;

    pub const SKEL_R_THIGH: u32 = 0x364E_7F26;
    pub const SKEL_R_CALF: u32 = 0xD1BD_2D01;
    pub const SKEL_R_FOOT: u32 = 0xAFCE_3373;
    pub const SKEL_R_TOE0: u32 = 0xC5AE_0503;

    // Facial rig bones (32-bit lowercase JOAAT)
    pub const FACIAL_JAW: u32 = joaat_lower("FACIAL_jaw");
    pub const FACIAL_CHIN: u32 = joaat_lower("FACIAL_chin");
    pub const FACIAL_L_EYE: u32 = joaat_lower("FACIAL_L_eye");
    pub const FACIAL_R_EYE: u32 = joaat_lower("FACIAL_R_eye");
    pub const FACIAL_L_EYEBROW: u32 = joaat_lower("FACIAL_L_eyebrow");
    pub const FACIAL_R_EYEBROW: u32 = joaat_lower("FACIAL_R_eyebrow");
    pub const FACIAL_L_EYELID_UPPER: u32 = joaat_lower("FACIAL_L_eyelidUpper");
    pub const FACIAL_R_EYELID_UPPER: u32 = joaat_lower("FACIAL_R_eyelidUpper");
    pub const FACIAL_L_EYELID_LOWER: u32 = joaat_lower("FACIAL_L_eyelidLower");
    pub const FACIAL_R_EYELID_LOWER: u32 = joaat_lower("FACIAL_R_eyelidLower");
    pub const FACIAL_LIP_UPPER: u32 = joaat_lower("FACIAL_lipUpper");
    pub const FACIAL_LIP_LOWER: u32 = joaat_lower("FACIAL_lipLower");
    pub const FACIAL_L_LIP_CORNER: u32 = joaat_lower("FACIAL_L_lipCorner");
    pub const FACIAL_R_LIP_CORNER: u32 = joaat_lower("FACIAL_R_lipCorner");
    pub const FACIAL_L_CHEEK: u32 = joaat_lower("FACIAL_L_cheek");
    pub const FACIAL_R_CHEEK: u32 = joaat_lower("FACIAL_R_cheek");
    pub const FACIAL_TONGUE: u32 = joaat_lower("FACIAL_tongue");
}

// ============================================================================
// no_std math helpers
// ============================================================================

#[inline]
fn abs_f32(x: f32) -> f32 {
    f32::from_bits(x.to_bits() & 0x7FFF_FFFF)
}

#[inline]
fn clamp_f32(x: f32, lo: f32, hi: f32) -> f32 {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

/// Pure `no_std` Newton-Raphson `sqrt(x)` for `f32`.
#[inline]
pub fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 || !x.is_finite() {
        return 0.0;
    }
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1FC0_0000);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn normalize3(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len_sq = dot3(v, v);
    if len_sq > 1e-12 {
        let inv = 1.0 / sqrt_f32(len_sq);
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

#[inline]
fn convert_vec3(v: [f32; 3], coords: CoordSystem) -> [f32; 3] {
    match coords {
        CoordSystem::GtaZUp => [v[0], -v[2], v[1]],
        CoordSystem::GltfYUp => v,
    }
}

#[inline]
fn mat4_identity() -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, //
    ]
}

/// Column-major 4x4 matrix multiplication (`a * b`).
fn mat4_mul(a: [f32; 16], b: [f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            out[col * 4 + row] = a[row] * b[col * 4]
                + a[4 + row] * b[col * 4 + 1]
                + a[8 + row] * b[col * 4 + 2]
                + a[12 + row] * b[col * 4 + 3];
        }
    }
    out
}

/// Builds a column-major 4x4 TRS matrix from glTF translation, quaternion `[x,y,z,w]`, and scale.
fn mat4_from_trs(t: [f32; 3], q: [f32; 4], s: [f32; 3]) -> [f32; 16] {
    let len_sq = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    let inv = if len_sq > 1e-12 {
        1.0 / sqrt_f32(len_sq)
    } else {
        1.0
    };
    let (x, y, z, w) = (q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv);
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);

    [
        (1.0 - 2.0 * (yy + zz)) * s[0],
        (2.0 * (xy + wz)) * s[0],
        (2.0 * (xz - wy)) * s[0],
        0.0,
        (2.0 * (xy - wz)) * s[1],
        (1.0 - 2.0 * (xx + zz)) * s[1],
        (2.0 * (yz + wx)) * s[1],
        0.0,
        (2.0 * (xz + wy)) * s[2],
        (2.0 * (yz - wx)) * s[2],
        (1.0 - 2.0 * (xx + yy)) * s[2],
        0.0,
        t[0],
        t[1],
        t[2],
        1.0,
    ]
}

#[inline]
fn mat4_transform_point(m: &[f32; 16], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

/// Determinant of the upper-3x3 submatrix of a column-major 4x4 matrix.
#[inline]
fn mat4_det3(m: &[f32; 16]) -> f32 {
    let (a, b, c) = (m[0], m[4], m[8]);
    let (d, e, f) = (m[1], m[5], m[9]);
    let (g, h, i) = (m[2], m[6], m[10]);
    a * (e * i - f * h) + b * (f * g - d * i) + c * (d * h - e * g)
}

/// Column-major upper-3x3 cofactor matrix (`det(M) * (M^-1)^T`) for transforming normals.
/// When `det(M) < 0` (mirrored node), negates the cofactor so outward normals stay outward.
fn mat3_cofactor(m: &[f32; 16]) -> [f32; 9] {
    let (a, b, c) = (m[0], m[4], m[8]);
    let (d, e, f) = (m[1], m[5], m[9]);
    let (g, h, i) = (m[2], m[6], m[10]);
    let sign = if a * (e * i - f * h) + b * (f * g - d * i) + c * (d * h - e * g) < 0.0 {
        -1.0
    } else {
        1.0
    };
    // Stored column-major: col 0 = [C00, C10, C20], col 1 = [C01, C11, C21], col 2 = [C02, C12, C22]
    [
        (e * i - f * h) * sign,
        (c * h - b * i) * sign,
        (b * f - c * e) * sign,
        (f * g - d * i) * sign,
        (a * i - c * g) * sign,
        (c * d - a * f) * sign,
        (d * h - e * g) * sign,
        (b * g - a * h) * sign,
        (a * e - b * d) * sign,
    ]
}

#[inline]
fn mat3_transform_vec(m: &[f32; 9], v: [f32; 3]) -> [f32; 3] {
    [
        m[0] * v[0] + m[3] * v[1] + m[6] * v[2],
        m[1] * v[0] + m[4] * v[1] + m[7] * v[2],
        m[2] * v[0] + m[5] * v[1] + m[8] * v[2],
    ]
}

// ============================================================================
// 1. Minimal no_std recursive-descent JSON parser
// ============================================================================

/// Minimal JSON value tree for glTF 2.0 metadata.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    pub fn get(&self, key: &str) -> Option<&JsonVal> {
        match self {
            JsonVal::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            JsonVal::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_f32(&self) -> Option<f32> {
        self.as_f64().map(|n| n as f32)
    }

    pub fn as_usize(&self) -> Option<usize> {
        match self {
            JsonVal::Num(n) if *n >= 0.0 => Some(*n as usize),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match self {
            JsonVal::Num(n) if *n >= 0.0 => Some(*n as u32),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            JsonVal::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    const MAX_DEPTH: usize = 64;

    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn eat(&mut self, expected: u8) -> Result<(), GlbError> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(GlbError::InvalidJson)
        }
    }

    fn parse_value(&mut self) -> Result<JsonVal, GlbError> {
        self.skip_ws();
        let b = self.peek().ok_or(GlbError::InvalidJson)?;
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonVal::Str),
            b't' => self.parse_literal(b"true", JsonVal::Bool(true)),
            b'f' => self.parse_literal(b"false", JsonVal::Bool(false)),
            b'n' => self.parse_literal(b"null", JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(GlbError::InvalidJson),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], val: JsonVal) -> Result<JsonVal, GlbError> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(GlbError::InvalidJson)
        }
    }

    fn parse_number(&mut self) -> Result<JsonVal, GlbError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err(GlbError::InvalidJson);
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(GlbError::InvalidJson);
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(GlbError::InvalidJson);
            }
        }
        let s = core::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| GlbError::InvalidJson)?;
        let n = s.parse::<f64>().map_err(|_| GlbError::InvalidJson)?;
        Ok(JsonVal::Num(n))
    }

    fn parse_hex4(&mut self) -> Result<u16, GlbError> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or(GlbError::InvalidJson)?;
        self.pos += 4;
        let mut v: u16 = 0;
        for &b in slice {
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return Err(GlbError::InvalidJson),
            };
            v = (v << 4) | d;
        }
        Ok(v)
    }

    fn parse_string(&mut self) -> Result<String, GlbError> {
        self.eat(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos).ok_or(GlbError::InvalidJson)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if let Some(ch) = char::from_u32(code as u32) {
                                out.push(ch);
                            } else {
                                out.push('\u{FFFD}');
                            }
                        }
                        _ => return Err(GlbError::InvalidJson),
                    }
                }
                0..=0x1F => return Err(GlbError::InvalidJson),
                _ => {
                    // Decode UTF-8 sequence starting at `self.pos - 1`.
                    let start = self.pos - 1;
                    while self.pos < self.bytes.len()
                        && self.bytes[self.pos] != b'"'
                        && self.bytes[self.pos] != b'\\'
                        && self.bytes[self.pos] >= 0x20
                    {
                        self.pos += 1;
                    }
                    let chunk = core::str::from_utf8(&self.bytes[start..self.pos])
                        .map_err(|_| GlbError::InvalidJson)?;
                    out.push_str(chunk);
                }
            }
        }
        Err(GlbError::InvalidJson)
    }

    fn parse_array(&mut self) -> Result<JsonVal, GlbError> {
        if self.depth >= Self::MAX_DEPTH {
            return Err(GlbError::InvalidJson);
        }
        self.depth += 1;
        self.eat(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(GlbError::InvalidJson),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, GlbError> {
        if self.depth >= Self::MAX_DEPTH {
            return Err(GlbError::InvalidJson);
        }
        self.depth += 1;
        self.eat(b'{')?;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonVal::Obj(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.eat(b':')?;
            let val = self.parse_value()?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonVal::Obj(entries));
                }
                _ => return Err(GlbError::InvalidJson),
            }
        }
    }
}

/// Parses a JSON string into a [`JsonVal`] tree.
pub fn parse_json(src: &str) -> Result<JsonVal, GlbError> {
    let mut p = JsonParser::new(src);
    let v = p.parse_value()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        // GLB JSON chunks are padded with trailing spaces (0x20) which skip_ws handles,
        // or occasionally NUL bytes; tolerate trailing NUL padding.
        if p.bytes[p.pos..].iter().any(|&b| b != 0 && b != b' ') {
            return Err(GlbError::InvalidJson);
        }
    }
    Ok(v)
}

// ============================================================================
// 2. Binary GLB container & glTF 2.0 accessor / mesh / skin / material reader
// ============================================================================

#[inline]
fn rd_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
fn rd_u16_le(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

#[inline]
fn rd_i16_le(data: &[u8], off: usize) -> Option<i16> {
    let b = data.get(off..off + 2)?;
    Some(i16::from_le_bytes([b[0], b[1]]))
}

#[inline]
fn rd_f32_le(data: &[u8], off: usize) -> Option<f32> {
    let b = data.get(off..off + 4)?;
    Some(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

struct GlbChunks<'a> {
    json: &'a [u8],
    bin: Option<&'a [u8]>,
}

fn parse_glb_chunks(data: &[u8]) -> Result<GlbChunks<'_>, GlbError> {
    if data.len() < 12 {
        return Err(GlbError::TooShort);
    }
    let magic = rd_u32_le(data, 0).ok_or(GlbError::TooShort)?;
    if magic != GLB_MAGIC {
        return Err(GlbError::BadMagic);
    }
    let version = rd_u32_le(data, 4).ok_or(GlbError::TooShort)?;
    if version != 2 {
        return Err(GlbError::UnsupportedVersion);
    }
    let total_len = rd_u32_le(data, 8).ok_or(GlbError::TooShort)? as usize;
    if total_len < 12 || total_len > data.len() {
        return Err(GlbError::TooShort);
    }

    let mut pos = 12usize;
    let mut json: Option<&[u8]> = None;
    let mut bin: Option<&[u8]> = None;

    while pos + 8 <= total_len {
        let chunk_len = rd_u32_le(data, pos).ok_or(GlbError::TooShort)? as usize;
        let chunk_type = rd_u32_le(data, pos + 4).ok_or(GlbError::TooShort)?;
        pos += 8;
        let end = pos.checked_add(chunk_len).ok_or(GlbError::TooShort)?;
        if end > total_len {
            return Err(GlbError::TooShort);
        }
        let slice = &data[pos..end];
        match chunk_type {
            GLB_CHUNK_JSON if json.is_none() => json = Some(slice),
            GLB_CHUNK_BIN if bin.is_none() => bin = Some(slice),
            _ => {}
        }
        pos = end;
    }

    Ok(GlbChunks {
        json: json.ok_or(GlbError::MissingJsonChunk)?,
        bin,
    })
}

struct AccessorView<'a> {
    data: &'a [u8],
    count: usize,
    stride: usize,
    component_type: u32,
    num_components: usize,
    normalized: bool,
}

fn component_size(comp_type: u32) -> Option<usize> {
    match comp_type {
        COMP_BYTE | COMP_UBYTE => Some(1),
        COMP_SHORT | COMP_USHORT => Some(2),
        COMP_UINT | COMP_FLOAT => Some(4),
        _ => None,
    }
}

fn type_components(ty: &str) -> Option<usize> {
    match ty {
        "SCALAR" => Some(1),
        "VEC2" => Some(2),
        "VEC3" => Some(3),
        "VEC4" => Some(4),
        "MAT2" => Some(4),
        "MAT3" => Some(9),
        "MAT4" => Some(16),
        _ => None,
    }
}

fn resolve_accessor<'a>(
    root: &JsonVal,
    bin: Option<&'a [u8]>,
    acc_idx: usize,
) -> Result<AccessorView<'a>, GlbError> {
    let bin = bin.ok_or(GlbError::MissingBinChunk)?;
    let accessors = root
        .get("accessors")
        .and_then(JsonVal::as_arr)
        .ok_or(GlbError::InvalidAccessor)?;
    let acc = accessors.get(acc_idx).ok_or(GlbError::InvalidAccessor)?;

    let bv_idx = acc
        .get("bufferView")
        .and_then(JsonVal::as_usize)
        .ok_or(GlbError::InvalidAccessor)?;
    let count = acc
        .get("count")
        .and_then(JsonVal::as_usize)
        .ok_or(GlbError::InvalidAccessor)?;
    let component_type = acc
        .get("componentType")
        .and_then(JsonVal::as_u32)
        .ok_or(GlbError::InvalidAccessor)?;
    let ty = acc
        .get("type")
        .and_then(JsonVal::as_str)
        .ok_or(GlbError::InvalidAccessor)?;
    let acc_off = acc.get("byteOffset").and_then(JsonVal::as_usize).unwrap_or(0);
    let normalized = matches!(acc.get("normalized"), Some(JsonVal::Bool(true)));

    let num_components = type_components(ty).ok_or(GlbError::InvalidAccessor)?;
    let comp_sz = component_size(component_type).ok_or(GlbError::InvalidAccessor)?;
    let elem_sz = num_components
        .checked_mul(comp_sz)
        .ok_or(GlbError::InvalidAccessor)?;

    let bvs = root
        .get("bufferViews")
        .and_then(JsonVal::as_arr)
        .ok_or(GlbError::InvalidAccessor)?;
    let bv = bvs.get(bv_idx).ok_or(GlbError::InvalidAccessor)?;
    let bv_off = bv.get("byteOffset").and_then(JsonVal::as_usize).unwrap_or(0);
    let bv_len = bv
        .get("byteLength")
        .and_then(JsonVal::as_usize)
        .ok_or(GlbError::InvalidAccessor)?;
    let stride = bv
        .get("byteStride")
        .and_then(JsonVal::as_usize)
        .filter(|&s| s > 0)
        .unwrap_or(elem_sz);

    if stride < elem_sz {
        return Err(GlbError::InvalidAccessor);
    }

    let start = bv_off
        .checked_add(acc_off)
        .ok_or(GlbError::InvalidAccessor)?;
    let bv_end = bv_off.checked_add(bv_len).ok_or(GlbError::InvalidAccessor)?;
    if bv_end > bin.len() || start > bv_end {
        return Err(GlbError::InvalidAccessor);
    }
    if count > 0 {
        let needed = (count - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(elem_sz))
            .ok_or(GlbError::InvalidAccessor)?;
        if start.checked_add(needed).ok_or(GlbError::InvalidAccessor)? > bv_end {
            return Err(GlbError::InvalidAccessor);
        }
    }

    Ok(AccessorView {
        data: &bin[start..bv_end],
        count,
        stride,
        component_type,
        num_components,
        normalized,
    })
}

impl AccessorView<'_> {
    fn read_f32(&self, elem: usize, comp: usize) -> Option<f32> {
        let comp_sz = component_size(self.component_type)?;
        let off = elem * self.stride + comp * comp_sz;
        match self.component_type {
            COMP_FLOAT => rd_f32_le(self.data, off),
            COMP_UBYTE => {
                let v = *self.data.get(off)? as f32;
                Some(if self.normalized { v / 255.0 } else { v })
            }
            COMP_USHORT => {
                let v = rd_u16_le(self.data, off)? as f32;
                Some(if self.normalized { v / 65535.0 } else { v })
            }
            COMP_BYTE => {
                let v = *self.data.get(off)? as i8 as f32;
                Some(if self.normalized {
                    clamp_f32(v / 127.0, -1.0, 1.0)
                } else {
                    v
                })
            }
            COMP_SHORT => {
                let v = rd_i16_le(self.data, off)? as f32;
                Some(if self.normalized {
                    clamp_f32(v / 32767.0, -1.0, 1.0)
                } else {
                    v
                })
            }
            COMP_UINT => rd_u32_le(self.data, off).map(|v| v as f32),
            _ => None,
        }
    }

    fn read_u32(&self, elem: usize, comp: usize) -> Option<u32> {
        let comp_sz = component_size(self.component_type)?;
        let off = elem * self.stride + comp * comp_sz;
        match self.component_type {
            COMP_UBYTE => self.data.get(off).map(|&v| v as u32),
            COMP_USHORT => rd_u16_le(self.data, off).map(|v| v as u32),
            COMP_UINT => rd_u32_le(self.data, off),
            _ => None,
        }
    }

    fn read_u8_color(&self, elem: usize, comp: usize) -> Option<u8> {
        let comp_sz = component_size(self.component_type)?;
        let off = elem * self.stride + comp * comp_sz;
        match self.component_type {
            COMP_UBYTE => self.data.get(off).copied(),
            COMP_USHORT => rd_u16_le(self.data, off).map(|v| (v >> 8) as u8),
            COMP_FLOAT => {
                let f = rd_f32_le(self.data, off)?;
                Some((clamp_f32(f, 0.0, 1.0) * 255.0 + 0.5) as u8)
            }
            _ => None,
        }
    }
}

fn read_f32_array<const N: usize>(val: Option<&JsonVal>, default: [f32; N]) -> [f32; N] {
    let Some(arr) = val.and_then(JsonVal::as_arr) else {
        return default;
    };
    if arr.len() < N {
        return default;
    }
    let mut out = default;
    for i in 0..N {
        if let Some(f) = arr[i].as_f32() {
            out[i] = f;
        }
    }
    out
}

fn node_local_matrix(node: &JsonVal) -> [f32; 16] {
    if let Some(mat_arr) = node.get("matrix").and_then(JsonVal::as_arr) {
        if mat_arr.len() == 16 {
            let mut m = mat4_identity();
            for i in 0..16 {
                m[i] = mat_arr[i].as_f32().unwrap_or(m[i]);
            }
            return m;
        }
        return mat4_identity();
    }
    let t = read_f32_array(node.get("translation"), [0.0, 0.0, 0.0]);
    let r = read_f32_array(node.get("rotation"), [0.0, 0.0, 0.0, 1.0]);
    let s = read_f32_array(node.get("scale"), [1.0, 1.0, 1.0]);
    mat4_from_trs(t, r, s)
}

struct SceneMeshInstance {
    mesh_idx: usize,
    node_idx: Option<usize>,
    world: [f32; 16],
    skin_idx: Option<usize>,
}

struct SceneGraph {
    node_parent: Vec<Option<usize>>,
    node_worlds: Vec<[f32; 16]>,
    instances: Vec<SceneMeshInstance>,
}

fn build_scene_graph(
    root: &JsonVal,
    nodes: &[JsonVal],
    mesh_count: usize,
) -> SceneGraph {
    let n = nodes.len();
    let locals: Vec<[f32; 16]> = nodes.iter().map(node_local_matrix).collect();
    let mut node_parent: Vec<Option<usize>> = vec![None; n];
    for (idx, node) in nodes.iter().enumerate() {
        if let Some(children) = node.get("children").and_then(JsonVal::as_arr) {
            for ch in children {
                if let Some(ci) = ch.as_usize() {
                    if ci < n {
                        node_parent[ci] = Some(idx);
                    }
                }
            }
        }
    }

    // Compute world transform for every node from its parent chain (covers joint nodes even if
    // not directly traversed from the active scene's mesh branches).
    let mut node_worlds: Vec<[f32; 16]> = vec![mat4_identity(); n];
    let mut computed = vec![false; n];
    for ni in 0..n {
        if computed[ni] {
            continue;
        }
        let mut chain = Vec::new();
        let mut cur = Some(ni);
        let mut guard = 0usize;
        while let Some(c) = cur {
            if computed[c] {
                break;
            }
            chain.push(c);
            cur = node_parent[c];
            guard += 1;
            if guard > n {
                break;
            }
        }
        let mut world = cur.filter(|&c| computed[c]).map_or_else(mat4_identity, |c| node_worlds[c]);
        for &idx in chain.iter().rev() {
            world = mat4_mul(world, locals[idx]);
            node_worlds[idx] = world;
            computed[idx] = true;
        }
    }

    let mut instances = Vec::new();

    // Prefer traversing the active scene's node hierarchy when `scenes` is present.
    let active_roots: Option<&[JsonVal]> = root
        .get("scenes")
        .and_then(JsonVal::as_arr)
        .and_then(|scenes| {
            let scene_idx = root.get("scene").and_then(JsonVal::as_usize).unwrap_or(0);
            scenes.get(scene_idx).or_else(|| scenes.first())
        })
        .and_then(|scene| scene.get("nodes"))
        .and_then(JsonVal::as_arr);

    if let Some(roots) = active_roots {
        let mut stack: Vec<(usize, [f32; 16], usize)> = Vec::new();
        for r in roots.iter().rev() {
            if let Some(ni) = r.as_usize() {
                if ni < n {
                    stack.push((ni, mat4_identity(), 0));
                }
            }
        }
        while let Some((ni, parent_world, depth)) = stack.pop() {
            if depth > n {
                continue;
            }
            let world = mat4_mul(parent_world, locals[ni]);
            node_worlds[ni] = world;
            let node = &nodes[ni];
            if let Some(mi) = node.get("mesh").and_then(JsonVal::as_usize) {
                if mi < mesh_count {
                    instances.push(SceneMeshInstance {
                        mesh_idx: mi,
                        node_idx: Some(ni),
                        world,
                        skin_idx: node.get("skin").and_then(JsonVal::as_usize),
                    });
                }
            }
            if let Some(children) = node.get("children").and_then(JsonVal::as_arr) {
                for ch in children.iter().rev() {
                    if let Some(ci) = ch.as_usize() {
                        if ci < n {
                            stack.push((ci, world, depth + 1));
                        }
                    }
                }
            }
        }
        if !instances.is_empty() {
            return SceneGraph {
                node_parent,
                node_worlds,
                instances,
            };
        }
    }

    // Fallback: collect all mesh nodes using parent-chain world transforms.
    for (ni, node) in nodes.iter().enumerate() {
        if let Some(mi) = node.get("mesh").and_then(JsonVal::as_usize) {
            if mi < mesh_count {
                instances.push(SceneMeshInstance {
                    mesh_idx: mi,
                    node_idx: Some(ni),
                    world: node_worlds[ni],
                    skin_idx: node.get("skin").and_then(JsonVal::as_usize),
                });
            }
        }
    }
    SceneGraph {
        node_parent,
        node_worlds,
        instances,
    }
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() / 4) * 3);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in input.as_bytes() {
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn extract_embedded_image(
    root: &JsonVal,
    bin: Option<&[u8]>,
    tex_info: Option<&JsonVal>,
) -> Option<EmbeddedImage> {
    let tex_idx = tex_info?.get("index")?.as_usize()?;
    let textures = root.get("textures")?.as_arr()?;
    let img_idx = textures.get(tex_idx)?.get("source")?.as_usize()?;
    let images = root.get("images")?.as_arr()?;
    let img = images.get(img_idx)?;

    if let Some(bv_idx) = img.get("bufferView").and_then(JsonVal::as_usize) {
        let bin = bin?;
        let bvs = root.get("bufferViews")?.as_arr()?;
        let bv = bvs.get(bv_idx)?;
        let off = bv.get("byteOffset").and_then(JsonVal::as_usize).unwrap_or(0);
        let len = bv.get("byteLength")?.as_usize()?;
        let end = off.checked_add(len)?;
        let slice = bin.get(off..end)?;
        let mime_type = img
            .get("mimeType")
            .and_then(JsonVal::as_str)
            .unwrap_or("application/octet-stream")
            .to_string();
        return Some(EmbeddedImage {
            mime_type,
            bytes: slice.to_vec(),
        });
    }

    // Fallback: embedded data URI ("data:image/png;base64,..." or "data:image/jpeg;base64,...")
    let uri = img.get("uri").and_then(JsonVal::as_str)?;
    let rest = uri.strip_prefix("data:")?;
    let (header, payload) = rest.split_once(',')?;
    if !header.ends_with(";base64") {
        return None;
    }
    let mime_type = header
        .strip_suffix(";base64")
        .unwrap_or("application/octet-stream")
        .to_string();
    let bytes = decode_base64(payload)?;
    Some(EmbeddedImage { mime_type, bytes })
}

fn extract_materials(root: &JsonVal, bin: Option<&[u8]>) -> Vec<GlbMaterial> {
    let Some(mats) = root.get("materials").and_then(JsonVal::as_arr) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(mats.len());
    for mat in mats {
        let name = mat
            .get("name")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_string();
        let pbr = mat.get("pbrMetallicRoughness");
        let spec_gloss = mat
            .get("extensions")
            .and_then(|e| e.get("KHR_materials_pbrSpecularGlossiness"));
        let base_color_factor = if pbr.and_then(|p| p.get("baseColorFactor")).is_some() {
            read_f32_array(
                pbr.and_then(|p| p.get("baseColorFactor")),
                [1.0, 1.0, 1.0, 1.0],
            )
        } else {
            read_f32_array(
                spec_gloss.and_then(|sg| sg.get("diffuseFactor")),
                [1.0, 1.0, 1.0, 1.0],
            )
        };
        let metallic_factor = pbr
            .and_then(|p| p.get("metallicFactor"))
            .and_then(JsonVal::as_f32)
            .unwrap_or(1.0);
        let roughness_factor = pbr
            .and_then(|p| p.get("roughnessFactor"))
            .and_then(JsonVal::as_f32)
            .unwrap_or(1.0);

        let base_color_image = extract_embedded_image(
            root,
            bin,
            pbr.and_then(|p| p.get("baseColorTexture")),
        )
        .or_else(|| {
            extract_embedded_image(
                root,
                bin,
                spec_gloss.and_then(|sg| sg.get("diffuseTexture")),
            )
        });
        let normal_image = extract_embedded_image(root, bin, mat.get("normalTexture"));
        let metallic_roughness_image = extract_embedded_image(
            root,
            bin,
            pbr.and_then(|p| p.get("metallicRoughnessTexture")),
        );

        out.push(GlbMaterial {
            name,
            base_color_factor,
            metallic_factor,
            roughness_factor,
            base_color_image,
            normal_image,
            metallic_roughness_image,
        });
    }
    out
}

/// Per-skin mapping and rest-pose skinning matrices (`node_world[j] * IBM[j]`).
struct SkinData {
    /// Local skin joint index -> unified joint index.
    remap: Vec<u16>,
    /// Per local skin joint: `node_world[joint_node] * IBM[j]` (transforms mesh-local vertices
    /// into glTF scene world space in the rest pose).
    rest_mats: Vec<[f32; 16]>,
    /// Fallback rest-pose matrix for unweighted vertices in a skinned mesh (`rest_mats[0]`).
    default_rest: [f32; 16],
    /// Whether the joint nodes carry non-degenerate scene world transforms (false only for
    /// synthetic files whose nodes omit transforms and store bind pose solely in IBMs).
    use_rest_skin: bool,
}

/// Unified skin table across all `skins[0..]` in a glTF file.
struct UnifiedSkins {
    joint_names: Vec<String>,
    joint_parents: Vec<Option<u16>>,
    inverse_bind_matrices: Vec<[f32; 16]>,
    skins: Vec<SkinData>,
    /// For every scene node: its unified joint index (if it is a joint) or nearest ancestor joint.
    node_to_joint: Vec<Option<u16>>,
}

/// Returns the max pairwise axis extent across a set of 3D points.
fn point_spread(pts: &[[f32; 3]]) -> f32 {
    if pts.len() < 2 {
        return 0.0;
    }
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in pts {
        for a in 0..3 {
            if p[a].is_finite() {
                lo[a] = lo[a].min(p[a]);
                hi[a] = hi[a].max(p[a]);
            }
        }
    }
    let dx = (hi[0] - lo[0]).max(0.0);
    let dy = (hi[1] - lo[1]).max(0.0);
    let dz = (hi[2] - lo[2]).max(0.0);
    dx.max(dy).max(dz)
}

fn extract_unified_skins(
    root: &JsonVal,
    bin: Option<&[u8]>,
    nodes: &[JsonVal],
    graph: &SceneGraph,
) -> Result<UnifiedSkins, GlbError> {
    let Some(skins_arr) = root.get("skins").and_then(JsonVal::as_arr) else {
        return Ok(UnifiedSkins {
            joint_names: Vec::new(),
            joint_parents: Vec::new(),
            inverse_bind_matrices: Vec::new(),
            skins: Vec::new(),
            node_to_joint: vec![None; nodes.len()],
        });
    };
    if skins_arr.is_empty() {
        return Ok(UnifiedSkins {
            joint_names: Vec::new(),
            joint_parents: Vec::new(),
            inverse_bind_matrices: Vec::new(),
            skins: Vec::new(),
            node_to_joint: vec![None; nodes.len()],
        });
    }

    let mut unified_nodes: Vec<Option<usize>> = Vec::new();
    let mut unified_ibms: Vec<[f32; 16]> = Vec::new();
    let mut unified_use_world: Vec<bool> = Vec::new();
    let mut skins_out: Vec<SkinData> = Vec::with_capacity(skins_arr.len());

    for skin in skins_arr {
        let joint_nodes: Vec<Option<usize>> = skin
            .get("joints")
            .and_then(JsonVal::as_arr)
            .map(|js| js.iter().map(JsonVal::as_usize).collect())
            .unwrap_or_default();

        let mut ibms = Vec::new();
        if let Some(ibm_idx) = skin.get("inverseBindMatrices").and_then(JsonVal::as_usize) {
            let acc = resolve_accessor(root, bin, ibm_idx)?;
            if acc.num_components != 16 {
                return Err(GlbError::InvalidAccessor);
            }
            ibms.reserve(acc.count);
            for i in 0..acc.count {
                let mut m = mat4_identity();
                for c in 0..16 {
                    m[c] = acc.read_f32(i, c).ok_or(GlbError::InvalidAccessor)?;
                }
                ibms.push(m);
            }
        }

        // Check whether the joint nodes have non-degenerate world transforms. If a synthetic file
        // left all joint nodes at the origin while putting real bind positions in IBMs, skip
        // rest-pose skinning and preserve the original IBMs.
        let world_pts: Vec<[f32; 3]> = joint_nodes
            .iter()
            .filter_map(|jn| {
                let ni = (*jn)?;
                let w = graph.node_worlds.get(ni)?;
                Some([w[12], w[13], w[14]])
            })
            .collect();
        let ibm_pts: Vec<[f32; 3]> = ibms
            .iter()
            .map(|m| {
                let w = crate::bone_rig::affine_inverse(m);
                [w[12], w[13], w[14]]
            })
            .collect();
        let world_spread = point_spread(&world_pts);
        let ibm_spread = point_spread(&ibm_pts);
        let use_rest_skin = if joint_nodes.len() >= 2 && world_spread < 1e-4 && ibm_spread >= 1e-4 {
            false
        } else {
            joint_nodes.iter().any(|jn| jn.is_some_and(|ni| ni < graph.node_worlds.len()))
        };

        let mut remap = Vec::with_capacity(joint_nodes.len());
        let mut rest_mats = Vec::with_capacity(joint_nodes.len());

        for (lj, &jn) in joint_nodes.iter().enumerate() {
            let jw = jn
                .and_then(|ni| graph.node_worlds.get(ni).copied())
                .unwrap_or_else(mat4_identity);
            let ibm = ibms.get(lj).copied().unwrap_or_else(mat4_identity);
            let rest = if use_rest_skin {
                mat4_mul(jw, ibm)
            } else {
                mat4_identity()
            };
            rest_mats.push(rest);

            let unified_idx = if let Some(ni) = jn {
                if let Some(existing) = unified_nodes.iter().position(|&x| x == Some(ni)) {
                    existing
                } else {
                    let idx = unified_nodes.len();
                    unified_nodes.push(Some(ni));
                    let u_ibm = if use_rest_skin {
                        crate::bone_rig::affine_inverse(&jw)
                    } else {
                        ibm
                    };
                    unified_ibms.push(u_ibm);
                    unified_use_world.push(use_rest_skin);
                    idx
                }
            } else {
                let idx = unified_nodes.len();
                unified_nodes.push(None);
                unified_ibms.push(ibm);
                unified_use_world.push(false);
                idx
            };
            remap.push(u16::try_from(unified_idx).unwrap_or(0));
        }

        let default_rest = rest_mats.first().copied().unwrap_or_else(mat4_identity);
        skins_out.push(SkinData {
            remap,
            rest_mats,
            default_rest,
            use_rest_skin,
        });
    }

    let joint_names: Vec<String> = unified_nodes
        .iter()
        .enumerate()
        .map(|(ji, jn)| {
            jn.and_then(|ni| nodes.get(ni))
                .and_then(|n| n.get("name"))
                .and_then(JsonVal::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("joint_{ji}"))
        })
        .collect();

    let joint_parents: Vec<Option<u16>> = unified_nodes
        .iter()
        .map(|jn| {
            let mut cur = graph.node_parent.get((*jn)?).copied().flatten();
            for _ in 0..nodes.len() {
                let n = cur?;
                if let Some(j) = unified_nodes.iter().position(|x| *x == Some(n)) {
                    return u16::try_from(j).ok();
                }
                cur = graph.node_parent[n];
            }
            None
        })
        .collect();

    // Map every scene node to itself (if it is a joint) or its nearest ancestor joint,
    // so unskinned accessory meshes parented under a bone node (e.g. Eyes under Head) follow it.
    let node_to_joint: Vec<Option<u16>> = (0..nodes.len())
        .map(|ni| {
            let mut cur = Some(ni);
            for _ in 0..=nodes.len() {
                let c = cur?;
                if let Some(j) = unified_nodes.iter().position(|x| *x == Some(c)) {
                    return u16::try_from(j).ok();
                }
                cur = graph.node_parent[c];
            }
            None
        })
        .collect();

    let _ = unified_use_world;
    Ok(UnifiedSkins {
        joint_names,
        joint_parents,
        inverse_bind_matrices: unified_ibms,
        skins: skins_out,
        node_to_joint,
    })
}

/// Computes smooth area-weighted vertex normals for a triangle mesh.
fn compute_smooth_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut accum = vec![[0.0f32; 3]; positions.len()];
    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
            continue;
        }
        let e1 = sub3(positions[i1], positions[i0]);
        let e2 = sub3(positions[i2], positions[i0]);
        let face_n = cross3(e1, e2); // magnitude == 2 * triangle area
        for &idx in &[i0, i1, i2] {
            accum[idx][0] += face_n[0];
            accum[idx][1] += face_n[1];
            accum[idx][2] += face_n[2];
        }
    }
    accum
        .into_iter()
        .map(|n| normalize3(n, [0.0, 0.0, 1.0]))
        .collect()
}

/// Computes per-vertex tangents + handedness (`[tx, ty, tz, w]`) from positions, normals, and UVs.
/// Falls back to an orthonormal basis perpendicular to the normal when UVs are degenerate.
fn compute_tangents(
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    indices: &[u32],
) -> Vec<[f32; 4]> {
    let n = positions.len();
    let mut tan1 = vec![[0.0f32; 3]; n];
    let mut tan2 = vec![[0.0f32; 3]; n];

    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= n || i1 >= n || i2 >= n {
            continue;
        }
        let e1 = sub3(positions[i1], positions[i0]);
        let e2 = sub3(positions[i2], positions[i0]);
        let du1 = uvs[i1][0] - uvs[i0][0];
        let dv1 = uvs[i1][1] - uvs[i0][1];
        let du2 = uvs[i2][0] - uvs[i0][0];
        let dv2 = uvs[i2][1] - uvs[i0][1];

        let det = du1 * dv2 - du2 * dv1;
        if abs_f32(det) < 1e-12 {
            continue;
        }
        let inv_det = 1.0 / det;
        let sdir = [
            (dv2 * e1[0] - dv1 * e2[0]) * inv_det,
            (dv2 * e1[1] - dv1 * e2[1]) * inv_det,
            (dv2 * e1[2] - dv1 * e2[2]) * inv_det,
        ];
        let tdir = [
            (du1 * e2[0] - du2 * e1[0]) * inv_det,
            (du1 * e2[1] - du2 * e1[1]) * inv_det,
            (du1 * e2[2] - du2 * e1[2]) * inv_det,
        ];
        for &idx in &[i0, i1, i2] {
            tan1[idx][0] += sdir[0];
            tan1[idx][1] += sdir[1];
            tan1[idx][2] += sdir[2];
            tan2[idx][0] += tdir[0];
            tan2[idx][1] += tdir[1];
            tan2[idx][2] += tdir[2];
        }
    }

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let nrm = normals[i];
        let t = tan1[i];
        // Gram-Schmidt orthogonalize: t' = normalize(t - n * dot(n, t))
        let ndt = dot3(nrm, t);
        let ortho = [t[0] - nrm[0] * ndt, t[1] - nrm[1] * ndt, t[2] - nrm[2] * ndt];
        let len_sq = dot3(ortho, ortho);
        if len_sq > 1e-12 {
            let inv = 1.0 / sqrt_f32(len_sq);
            let tx = [ortho[0] * inv, ortho[1] * inv, ortho[2] * inv];
            let w = if dot3(cross3(nrm, t), tan2[i]) < 0.0 {
                -1.0
            } else {
                1.0
            };
            out.push([tx[0], tx[1], tx[2], w]);
        } else {
            // Degenerate / missing UVs: build a deterministic orthonormal tangent.
            let ref_axis = if abs_f32(nrm[2]) < 0.9 {
                [0.0, 0.0, 1.0]
            } else {
                [1.0, 0.0, 0.0]
            };
            let tx = normalize3(cross3(ref_axis, nrm), [1.0, 0.0, 0.0]);
            out.push([tx[0], tx[1], tx[2], 1.0]);
        }
    }
    out
}

impl GlbAsset {
    /// Parses a binary `.glb` buffer using GTA VI Z-up coordinates (`CoordSystem::GtaZUp`).
    pub fn from_bytes(data: &[u8]) -> Result<Self, GlbError> {
        Self::from_bytes_with_coords(data, CoordSystem::GtaZUp)
    }

    /// Parses a binary `.glb` buffer with an explicit target coordinate system.
    pub fn from_bytes_with_coords(data: &[u8], coord_system: CoordSystem) -> Result<Self, GlbError> {
        let chunks = parse_glb_chunks(data)?;
        let json_str = core::str::from_utf8(chunks.json).map_err(|_| GlbError::InvalidJson)?;
        let root = parse_json(json_str)?;

        let meshes = root
            .get("meshes")
            .and_then(JsonVal::as_arr)
            .ok_or(GlbError::EmptyMesh)?;
        if meshes.is_empty() {
            return Err(GlbError::EmptyMesh);
        }

        let nodes = root.get("nodes").and_then(JsonVal::as_arr).unwrap_or(&[]);
        let mut graph = build_scene_graph(&root, nodes, meshes.len());
        if graph.instances.is_empty() {
            for mi in 0..meshes.len() {
                graph.instances.push(SceneMeshInstance {
                    mesh_idx: mi,
                    node_idx: None,
                    world: mat4_identity(),
                    skin_idx: None,
                });
            }
        }
        let unified_skins = extract_unified_skins(&root, chunks.bin, nodes, &graph)?;

        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut tangents = Vec::new();
        let mut uvs = Vec::new();
        let mut colors = Vec::new();
        let mut joints = Vec::new();
        let mut weights = Vec::new();
        let mut indices = Vec::new();
        let mut triangle_materials = Vec::new();

        let mut any_missing_normals = false;
        let mut any_missing_tangents = false;

        for inst in &graph.instances {
            let mesh_idx = inst.mesh_idx;
            let world = inst.world;
            let skin_data = inst.skin_idx.and_then(|si| unified_skins.skins.get(si));
            let Some(prims) = meshes[mesh_idx]
                .get("primitives")
                .and_then(JsonVal::as_arr)
            else {
                continue;
            };

            for prim in prims {
                // Default primitive mode is 4 (TRIANGLES); also support 5 (TRIANGLE_STRIP) and 6 (TRIANGLE_FAN).
                let mode = prim.get("mode").and_then(JsonVal::as_u32).unwrap_or(4);
                if mode != 4 && mode != 5 && mode != 6 {
                    continue;
                }
                let Some(attrs) = prim.get("attributes") else {
                    continue;
                };
                let Some(pos_acc_idx) = attrs.get("POSITION").and_then(JsonVal::as_usize) else {
                    continue;
                };
                let pos_acc = resolve_accessor(&root, chunks.bin, pos_acc_idx)?;
                if pos_acc.num_components != 3 || pos_acc.count == 0 {
                    return Err(GlbError::InvalidAccessor);
                }

                let base_vertex = positions.len() as u32;
                let vcount = pos_acc.count;

                // Read JOINTS_0 and WEIGHTS_0 first so skinned primitives can bake the exact
                // glTF 2.0 rest-pose skinning transform `sum_k w_k * (node_world[j_k] * IBM[j_k])`
                // into positions, normals and tangents (bringing Armature-scaled/rotated FBX
                // exports and multi-skin meshes into one consistent scene world space).
                let mut local_joints: Vec<[u16; 4]> = Vec::with_capacity(vcount);
                if let Some(j_idx) = attrs.get("JOINTS_0").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, j_idx)?;
                    if acc.num_components != 4 || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    for i in 0..vcount {
                        local_joints.push([
                            acc.read_u32(i, 0).ok_or(GlbError::InvalidAccessor)? as u16,
                            acc.read_u32(i, 1).ok_or(GlbError::InvalidAccessor)? as u16,
                            acc.read_u32(i, 2).ok_or(GlbError::InvalidAccessor)? as u16,
                            acc.read_u32(i, 3).ok_or(GlbError::InvalidAccessor)? as u16,
                        ]);
                    }
                } else {
                    local_joints.resize(vcount, [0, 0, 0, 0]);
                }

                let mut prim_weights: Vec<[f32; 4]> = Vec::with_capacity(vcount);
                if let Some(w_idx) = attrs.get("WEIGHTS_0").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, w_idx)?;
                    if acc.num_components != 4 || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    for i in 0..vcount {
                        let mut w = [
                            acc.read_f32(i, 0).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 1).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 2).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 3).ok_or(GlbError::InvalidAccessor)?,
                        ];
                        for c in &mut w {
                            if *c < 0.0 || !c.is_finite() {
                                *c = 0.0;
                            }
                        }
                        let sum = w[0] + w[1] + w[2] + w[3];
                        if sum > 1e-6 {
                            let inv = 1.0 / sum;
                            w = [w[0] * inv, w[1] * inv, w[2] * inv, w[3] * inv];
                        } else {
                            w = [0.0, 0.0, 0.0, 0.0];
                        }
                        prim_weights.push(w);
                    }
                } else {
                    prim_weights.resize(vcount, [0.0, 0.0, 0.0, 0.0]);
                }

                // Compute per-vertex transform (for skinned meshes with rest-pose skinning) or
                // rigid node transform (for unskinned meshes).
                let vertex_xform = |i: usize| -> [f32; 16] {
                    let Some(sd) = skin_data else {
                        return world;
                    };
                    if !sd.use_rest_skin {
                        return mat4_identity();
                    }
                    let lj = local_joints[i];
                    let w = prim_weights[i];
                    let wsum = w[0] + w[1] + w[2] + w[3];
                    if wsum <= 1e-6 {
                        return sd.default_rest;
                    }
                    let mut m = [0.0f32; 16];
                    for k in 0..4 {
                        if w[k] > 0.0 {
                            let jm = sd
                                .rest_mats
                                .get(lj[k] as usize)
                                .copied()
                                .unwrap_or(sd.default_rest);
                            for c in 0..16 {
                                m[c] += w[k] * jm[c];
                            }
                        }
                    }
                    m[3] = 0.0;
                    m[7] = 0.0;
                    m[11] = 0.0;
                    m[15] = 1.0;
                    m
                };

                let flip_winding = match skin_data {
                    Some(sd) if sd.use_rest_skin => mat4_det3(&sd.default_rest) < 0.0,
                    Some(_) => false,
                    None => mat4_det3(&world) < 0.0,
                };
                let rigid_nrm_mat = mat3_cofactor(&world);

                // Positions
                positions.reserve(vcount);
                for i in 0..vcount {
                    let p = [
                        pos_acc.read_f32(i, 0).ok_or(GlbError::InvalidAccessor)?,
                        pos_acc.read_f32(i, 1).ok_or(GlbError::InvalidAccessor)?,
                        pos_acc.read_f32(i, 2).ok_or(GlbError::InvalidAccessor)?,
                    ];
                    let xf = vertex_xform(i);
                    let wp = mat4_transform_point(&xf, p);
                    positions.push(convert_vec3(wp, coord_system));
                }

                // Normals
                if let Some(nrm_idx) = attrs.get("NORMAL").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, nrm_idx)?;
                    if acc.num_components != 3 || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    normals.reserve(vcount);
                    for i in 0..vcount {
                        let n = [
                            acc.read_f32(i, 0).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 1).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 2).ok_or(GlbError::InvalidAccessor)?,
                        ];
                        let nmat = if skin_data.is_some() {
                            mat3_cofactor(&vertex_xform(i))
                        } else {
                            rigid_nrm_mat
                        };
                        let wn = normalize3(mat3_transform_vec(&nmat, n), [0.0, 1.0, 0.0]);
                        normals.push(convert_vec3(wn, coord_system));
                    }
                } else {
                    any_missing_normals = true;
                    normals.resize(normals.len() + vcount, [0.0, 0.0, 1.0]);
                }

                // Tangents
                if let Some(tan_idx) = attrs.get("TANGENT").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, tan_idx)?;
                    if acc.num_components != 4 || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    tangents.reserve(vcount);
                    for i in 0..vcount {
                        let t = [
                            acc.read_f32(i, 0).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 1).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 2).ok_or(GlbError::InvalidAccessor)?,
                        ];
                        let w = acc.read_f32(i, 3).ok_or(GlbError::InvalidAccessor)?;
                        let nmat = if skin_data.is_some() {
                            mat3_cofactor(&vertex_xform(i))
                        } else {
                            rigid_nrm_mat
                        };
                        let wt = normalize3(mat3_transform_vec(&nmat, t), [1.0, 0.0, 0.0]);
                        let ct = convert_vec3(wt, coord_system);
                        tangents.push([ct[0], ct[1], ct[2], if w < 0.0 { -1.0 } else { 1.0 }]);
                    }
                } else {
                    any_missing_tangents = true;
                    tangents.resize(tangents.len() + vcount, [1.0, 0.0, 0.0, 1.0]);
                }

                // UVs (TEXCOORD_0)
                if let Some(uv_idx) = attrs.get("TEXCOORD_0").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, uv_idx)?;
                    if acc.num_components != 2 || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    uvs.reserve(vcount);
                    for i in 0..vcount {
                        uvs.push([
                            acc.read_f32(i, 0).ok_or(GlbError::InvalidAccessor)?,
                            acc.read_f32(i, 1).ok_or(GlbError::InvalidAccessor)?,
                        ]);
                    }
                } else {
                    uvs.resize(uvs.len() + vcount, [0.0, 0.0]);
                }

                // Vertex colors (COLOR_0)
                if let Some(col_idx) = attrs.get("COLOR_0").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, col_idx)?;
                    if (acc.num_components != 3 && acc.num_components != 4) || acc.count < vcount {
                        return Err(GlbError::InvalidAccessor);
                    }
                    colors.reserve(vcount);
                    for i in 0..vcount {
                        let r = acc.read_u8_color(i, 0).ok_or(GlbError::InvalidAccessor)?;
                        let g = acc.read_u8_color(i, 1).ok_or(GlbError::InvalidAccessor)?;
                        let b = acc.read_u8_color(i, 2).ok_or(GlbError::InvalidAccessor)?;
                        let a = if acc.num_components == 4 {
                            acc.read_u8_color(i, 3).ok_or(GlbError::InvalidAccessor)?
                        } else {
                            255
                        };
                        colors.push([r, g, b, a]);
                    }
                } else {
                    colors.resize(colors.len() + vcount, [255, 255, 255, 255]);
                }

                // Remapped Joints + Weights:
                // - Skinned mesh: remap local skin joint indices into the unified skin table.
                // - Unskinned mesh parented under a joint node: attach rigidly to that joint.
                joints.reserve(vcount);
                weights.reserve(vcount);
                if let Some(sd) = skin_data {
                    for i in 0..vcount {
                        let lj = local_joints[i];
                        let remap = |k: u16| sd.remap.get(k as usize).copied().unwrap_or(0);
                        joints.push([remap(lj[0]), remap(lj[1]), remap(lj[2]), remap(lj[3])]);
                        weights.push(prim_weights[i]);
                    }
                } else if let Some(parent_j) = inst
                    .node_idx
                    .and_then(|ni| unified_skins.node_to_joint.get(ni).copied().flatten())
                {
                    for _ in 0..vcount {
                        joints.push([parent_j, 0, 0, 0]);
                        weights.push([1.0, 0.0, 0.0, 0.0]);
                    }
                } else {
                    joints.extend_from_slice(&local_joints);
                    weights.extend_from_slice(&prim_weights);
                }

                // Indices + per-triangle material index
                let mat_idx: u16 = prim
                    .get("material")
                    .and_then(JsonVal::as_usize)
                    .and_then(|m| u16::try_from(m).ok())
                    .unwrap_or(u16::MAX);
                let mut raw_indices = Vec::new();
                if let Some(idx_acc_idx) = prim.get("indices").and_then(JsonVal::as_usize) {
                    let acc = resolve_accessor(&root, chunks.bin, idx_acc_idx)?;
                    if acc.num_components != 1 {
                        return Err(GlbError::InvalidAccessor);
                    }
                    raw_indices.reserve(acc.count);
                    for i in 0..acc.count {
                        let raw = acc.read_u32(i, 0).ok_or(GlbError::InvalidAccessor)?;
                        if raw as usize >= vcount {
                            return Err(GlbError::InvalidAccessor);
                        }
                        raw_indices.push(base_vertex + raw);
                    }
                } else {
                    raw_indices.reserve(vcount);
                    for i in 0..vcount as u32 {
                        raw_indices.push(base_vertex + i);
                    }
                }

                let idx_start = indices.len();
                let mut push_tri = |a: u32, b: u32, c: u32| {
                    if flip_winding {
                        indices.push(a);
                        indices.push(c);
                        indices.push(b);
                    } else {
                        indices.push(a);
                        indices.push(b);
                        indices.push(c);
                    }
                };
                match mode {
                    4 => {
                        for tri in raw_indices.chunks_exact(3) {
                            push_tri(tri[0], tri[1], tri[2]);
                        }
                    }
                    5 => {
                        // TRIANGLE_STRIP
                        if raw_indices.len() >= 3 {
                            for k in 0..(raw_indices.len() - 2) {
                                if (k & 1) == 0 {
                                    push_tri(raw_indices[k], raw_indices[k + 1], raw_indices[k + 2]);
                                } else {
                                    push_tri(raw_indices[k + 1], raw_indices[k], raw_indices[k + 2]);
                                }
                            }
                        }
                    }
                    6 => {
                        // TRIANGLE_FAN
                        if raw_indices.len() >= 3 {
                            let root_v = raw_indices[0];
                            for k in 1..(raw_indices.len() - 1) {
                                push_tri(root_v, raw_indices[k], raw_indices[k + 1]);
                            }
                        }
                    }
                    _ => {}
                }
                let tri_count = (indices.len() - idx_start) / 3;
                triangle_materials.resize(triangle_materials.len() + tri_count, mat_idx);
            }
        }

        if positions.is_empty() || indices.len() < 3 {
            return Err(GlbError::EmptyMesh);
        }

        if any_missing_normals {
            normals = compute_smooth_normals(&positions, &indices);
        }
        if any_missing_tangents {
            tangents = compute_tangents(&positions, &normals, &uvs, &indices);
        }

        let materials = extract_materials(&root, chunks.bin);

        Ok(Self {
            positions,
            normals,
            tangents,
            uvs,
            colors,
            joints,
            weights,
            indices,
            triangle_materials,
            joint_names: unified_skins.joint_names,
            joint_parents: unified_skins.joint_parents,
            inverse_bind_matrices: unified_skins.inverse_bind_matrices,
            materials,
            coord_system,
        })
    }

    /// Returns `true` if the mesh already has at least one vertex with non-zero skin weights.
    pub fn has_skin_weights(&self) -> bool {
        self.weights
            .iter()
            .any(|w| (w[0] + w[1] + w[2] + w[3]) > 1e-4)
    }

    /// Auto-skins an unrigged `.glb` mesh (when `joints`/`weights` are absent or all zero)
    /// by normalizing vertex positions against the bounding box and assigning smooth blended
    /// humanoid weights across 15 canonical GTA VI body bones (`SKEL_Pelvis`, `SKEL_Spine0`,
    /// `SKEL_Spine2`, `SKEL_Spine3`, `SKEL_Head`, `SKEL_L/R_UpperArm`, `SKEL_L/R_Forearm`,
    /// `SKEL_L/R_Thigh`, `SKEL_L/R_Calf`, `SKEL_L/R_Foot`).
    /// A copy with at most about `max_tris` triangles (vertex clustering). Vertices only merge
    /// with vertices of the same `joint_group` (indexed by each vertex's strongest joint; e.g. the
    /// game bone it follows) and nearby UVs, so limbs, tails and wings keep their own surfaces and
    /// texture seams hold. Every kept vertex keeps its own attributes and skin weights.
    pub fn simplified(&self, max_tris: usize, joint_group: &[u32]) -> GlbAsset {
        let n = self.positions.len();
        let tri_count = self.indices.len() / 3;
        if tri_count <= max_tris || n == 0 {
            return self.clone();
        }
        let group: Vec<u32> = (0..n)
            .map(|i| {
                let (j, w) = (self.joints.get(i).copied().unwrap_or([0; 4]), self.weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]));
                let mut best = 0;
                for k in 1..4 {
                    if w[k] > w[best] {
                        best = k;
                    }
                }
                joint_group.get(j[best] as usize).copied().unwrap_or(u32::MAX)
            })
            .collect();
        let mut lo = [f32::MAX; 3];
        let mut hi = [f32::MIN; 3];
        for p in &self.positions {
            for a in 0..3 {
                lo[a] = lo[a].min(p[a]);
                hi[a] = hi[a].max(p[a]);
            }
        }
        let diag = sqrt_f32((0..3).map(|a| (hi[a] - lo[a]) * (hi[a] - lo[a])).sum::<f32>()).max(1e-3);
        type Key = (u32, i32, i32, i32, i16, i16);
        let key_of = |i: usize, cell: f32| -> Key {
            let p = self.positions[i];
            let uv = self.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
            let q = |a: usize| ((p[a] - lo[a]) / cell) as i32;
            (group[i], q(0), q(1), q(2), (uv[0] * 8.0 + 512.0) as i16, (uv[1] * 8.0 + 512.0) as i16)
        };
        // Cluster id per vertex and the surviving triangles for a cell size.
        let cluster = |cell: f32| -> (Vec<u32>, usize, Vec<usize>) {
            let mut ids: alloc::collections::BTreeMap<Key, u32> = alloc::collections::BTreeMap::new();
            let cid: Vec<u32> = (0..n)
                .map(|i| {
                    let next = ids.len() as u32;
                    *ids.entry(key_of(i, cell)).or_insert(next)
                })
                .collect();
            let mut seen: alloc::collections::BTreeSet<(u32, u32, u32)> = alloc::collections::BTreeSet::new();
            let mut kept = Vec::new();
            for (ti, t) in self.indices.chunks_exact(3).enumerate() {
                let (a, b, c) = (t[0] as usize, t[1] as usize, t[2] as usize);
                if a >= n || b >= n || c >= n {
                    continue;
                }
                let (x, y, z) = (cid[a], cid[b], cid[c]);
                if x == y || y == z || x == z {
                    continue;
                }
                let mut k = [x, y, z];
                k.sort_unstable();
                if seen.insert((k[0], k[1], k[2])) {
                    kept.push(ti);
                }
            }
            (cid, ids.len(), kept)
        };
        // Largest triangle count at or under the target: binary search on the cell size.
        let (mut small, mut big) = (diag / 4096.0, diag / 6.0);
        let mut best = cluster(big);
        for _ in 0..18 {
            let mid = (small + big) * 0.5;
            let r = cluster(mid);
            if r.2.len() <= max_tris {
                big = mid;
                best = r;
            } else {
                small = mid;
            }
        }
        let (cid, clusters, kept) = best;
        // Each cluster keeps the vertex nearest its centroid.
        let mut sum = alloc::vec![[0.0f32; 4]; clusters];
        for i in 0..n {
            let s = &mut sum[cid[i] as usize];
            for a in 0..3 {
                s[a] += self.positions[i][a];
            }
            s[3] += 1.0;
        }
        let mut rep = alloc::vec![(f32::MAX, u32::MAX); clusters];
        for i in 0..n {
            let c = cid[i] as usize;
            let s = sum[c];
            let m = [s[0] / s[3], s[1] / s[3], s[2] / s[3]];
            let p = self.positions[i];
            let d = (p[0] - m[0]) * (p[0] - m[0]) + (p[1] - m[1]) * (p[1] - m[1]) + (p[2] - m[2]) * (p[2] - m[2]);
            if d < rep[c].0 {
                rep[c] = (d, i as u32);
            }
        }
        let mut new_index = alloc::vec![u32::MAX; n];
        let mut out_verts: Vec<usize> = Vec::new();
        let mut indices = Vec::with_capacity(kept.len() * 3);
        let mut triangle_materials = Vec::with_capacity(kept.len());
        for &ti in &kept {
            for k in 0..3 {
                let v = rep[cid[self.indices[ti * 3 + k] as usize] as usize].1 as usize;
                if new_index[v] == u32::MAX {
                    new_index[v] = out_verts.len() as u32;
                    out_verts.push(v);
                }
                indices.push(new_index[v]);
            }
            triangle_materials.push(self.triangle_materials.get(ti).copied().unwrap_or(u16::MAX));
        }
        fn pick<T: Copy>(src: &[T], idx: &[usize]) -> Vec<T> {
            if src.is_empty() {
                return Vec::new();
            }
            idx.iter().filter_map(|&i| src.get(i).copied()).collect()
        }
        GlbAsset {
            positions: pick(&self.positions, &out_verts),
            normals: pick(&self.normals, &out_verts),
            tangents: pick(&self.tangents, &out_verts),
            uvs: pick(&self.uvs, &out_verts),
            colors: pick(&self.colors, &out_verts),
            joints: pick(&self.joints, &out_verts),
            weights: pick(&self.weights, &out_verts),
            indices,
            triangle_materials,
            joint_names: self.joint_names.clone(),
            joint_parents: self.joint_parents.clone(),
            inverse_bind_matrices: self.inverse_bind_matrices.clone(),
            materials: self.materials.clone(),
            coord_system: self.coord_system,
        }
    }

    pub fn auto_skin_humanoid(&mut self) {
        if self.has_skin_weights() || self.positions.is_empty() {
            return;
        }

        const AUTO_BONE_NAMES: [&str; 15] = [
            "SKEL_Pelvis",     // 0
            "SKEL_Spine0",     // 1
            "SKEL_Spine2",     // 2
            "SKEL_Spine3",     // 3
            "SKEL_Head",       // 4
            "SKEL_L_UpperArm", // 5
            "SKEL_L_Forearm",  // 6
            "SKEL_R_UpperArm", // 7
            "SKEL_R_Forearm",  // 8
            "SKEL_L_Thigh",    // 9
            "SKEL_L_Calf",     // 10
            "SKEL_L_Foot",     // 11
            "SKEL_R_Thigh",    // 12
            "SKEL_R_Calf",     // 13
            "SKEL_R_Foot",     // 14
        ];

        self.joint_names = AUTO_BONE_NAMES.iter().map(|s| (*s).to_string()).collect();
        self.joint_parents = vec![None; AUTO_BONE_NAMES.len()];
        self.inverse_bind_matrices = vec![mat4_identity(); AUTO_BONE_NAMES.len()];
        self.joints.resize(self.positions.len(), [0; 4]);
        self.weights.resize(self.positions.len(), [0.0; 4]);

        let mut bmin = [f32::MAX; 3];
        let mut bmax = [f32::MIN; 3];
        for p in &self.positions {
            for a in 0..3 {
                if p[a] < bmin[a] {
                    bmin[a] = p[a];
                }
                if p[a] > bmax[a] {
                    bmax[a] = p[a];
                }
            }
        }

        let up_axis = match self.coord_system {
            CoordSystem::GtaZUp => 2,
            CoordSystem::GltfYUp => 1,
        };
        let height = (bmax[up_axis] - bmin[up_axis]).max(1e-4);
        let cx = 0.5 * (bmin[0] + bmax[0]);
        let half_w = (0.5 * (bmax[0] - bmin[0])).max(1e-4);

        #[inline]
        fn tent(x: f32, center: f32, radius: f32) -> f32 {
            let d = abs_f32(x - center) / radius;
            if d >= 1.0 { 0.0 } else { 1.0 - d }
        }

        for (i, p) in self.positions.iter().enumerate() {
            let t = clamp_f32((p[up_axis] - bmin[up_axis]) / height, 0.0, 1.0);
            let nx = clamp_f32((p[0] - cx) / half_w, -1.0, 1.0);
            let ax = abs_f32(nx);
            let is_left = nx >= 0.0;

            let mut cand: [(u16, f32); 15] = [(0, 0.0); 15];
            for (b, slot) in cand.iter_mut().enumerate() {
                slot.0 = b as u16;
            }

            // Side blend: smooth transition across the midline so center vertices don't tear.
            let side_w = clamp_f32((ax - 0.04) / 0.16, 0.0, 1.0);
            let left_f = if is_left { 0.5 + 0.5 * side_w } else { 0.5 - 0.5 * side_w };
            let right_f = 1.0 - left_f;

            // Lower body: foot, calf, thigh, pelvis
            let w_foot = tent(t, 0.04, 0.10);
            let w_calf = tent(t, 0.20, 0.16);
            let w_thigh = tent(t, 0.38, 0.16);
            let w_pelvis = tent(t, 0.50, 0.12);

            cand[11].1 += w_foot * left_f;
            cand[14].1 += w_foot * right_f;
            cand[10].1 += w_calf * left_f;
            cand[13].1 += w_calf * right_f;
            cand[9].1 += w_thigh * left_f;
            cand[12].1 += w_thigh * right_f;
            cand[0].1 += w_pelvis;

            // Torso & head
            let arm_band = tent(t, 0.72, 0.18);
            let arm_reach = clamp_f32((ax - 0.32) / 0.22, 0.0, 1.0);
            let torso_keep = 1.0 - arm_band * arm_reach;

            cand[1].1 += tent(t, 0.58, 0.12) * torso_keep; // Spine0
            cand[2].1 += tent(t, 0.68, 0.12) * torso_keep; // Spine2
            cand[3].1 += tent(t, 0.78, 0.12) * torso_keep; // Spine3
            cand[4].1 += if t >= 0.85 {
                1.0
            } else {
                tent(t, 0.90, 0.12)
            }; // Head

            // Arms (upper arm + forearm)
            if arm_band > 0.0 && arm_reach > 0.0 {
                let forearm_f = clamp_f32((ax - 0.62) / 0.25, 0.0, 1.0);
                let upper_f = 1.0 - forearm_f;
                let w_arm = arm_band * arm_reach;
                if is_left {
                    cand[5].1 += w_arm * upper_f;
                    cand[6].1 += w_arm * forearm_f;
                } else {
                    cand[7].1 += w_arm * upper_f;
                    cand[8].1 += w_arm * forearm_f;
                }
            }

            // Pick top 4 bone weights (selection sort top 4 of 15).
            for slot in 0..4 {
                let mut best = slot;
                for j in (slot + 1)..cand.len() {
                    if cand[j].1 > cand[best].1 {
                        best = j;
                    }
                }
                cand.swap(slot, best);
            }

            let sum = cand[0].1 + cand[1].1 + cand[2].1 + cand[3].1;
            if sum > 1e-6 {
                let inv = 1.0 / sum;
                self.joints[i] = [cand[0].0, cand[1].0, cand[2].0, cand[3].0];
                self.weights[i] = [
                    cand[0].1 * inv,
                    cand[1].1 * inv,
                    cand[2].1 * inv,
                    cand[3].1 * inv,
                ];
            } else {
                self.joints[i] = [0, 0, 0, 0];
                self.weights[i] = [1.0, 0.0, 0.0, 0.0];
            }
        }
    }
}

// ============================================================================
// 3. Humanoid + Facial Bone Retargeting
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Center,
    Left,
    Right,
}

fn normalize_joint_name(raw: &str) -> String {
    let mut s = String::with_capacity(raw.len());
    for b in raw.bytes() {
        let ch = match b {
            b'A'..=b'Z' => (b + 32) as char,
            b'a'..=b'z' | b'0'..=b'9' => b as char,
            _ => '_',
        };
        if ch == '_' && s.ends_with('_') {
            continue;
        }
        s.push(ch);
    }
    let trimmed = s.trim_matches('_');
    trimmed.to_string()
}

fn strip_known_prefixes(mut s: &str) -> &str {
    const PREFIXES: &[&str] = &[
        "mixamorig_",
        "mixamorig",
        "armature_",
        "bip01_",
        "bip001_",
        "valvebiped_",
        "j_bip_",
        "j_adj_",
        "j_sec_",
        "skel_",
        "def_",
        "cc_base_",
        "character1_",
        "wolf3d_",
        "facial_",
        "face_",
        "fb_",
        "bone_",
        "joint_",
    ];
    loop {
        let mut changed = false;
        for &p in PREFIXES {
            if let Some(rest) = s.strip_prefix(p) {
                let rest = rest.trim_start_matches('_');
                if !rest.is_empty() {
                    s = rest;
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }
    s
}

/// Extracts `(side, stripped_base_name)` from a normalized joint name.
fn split_side(s: &str) -> (Side, String) {
    // Token-based prefix/suffix side detection first (e.g. `l_upperarm`, `eye_r`, `c_hips`).
    if let Some(rest) = s.strip_prefix("l_") {
        return (Side::Left, rest.to_string());
    }
    if let Some(rest) = s.strip_prefix("r_") {
        return (Side::Right, rest.to_string());
    }
    if let Some(rest) = s.strip_prefix("c_") {
        return (Side::Center, rest.to_string());
    }
    if let Some(rest) = s.strip_suffix("_l") {
        return (Side::Left, rest.to_string());
    }
    if let Some(rest) = s.strip_suffix("_r") {
        return (Side::Right, rest.to_string());
    }
    if let Some(rest) = s.strip_prefix("left_") {
        return (Side::Left, rest.to_string());
    }
    if let Some(rest) = s.strip_prefix("right_") {
        return (Side::Right, rest.to_string());
    }
    if let Some(rest) = s.strip_suffix("_left") {
        return (Side::Left, rest.to_string());
    }
    if let Some(rest) = s.strip_suffix("_right") {
        return (Side::Right, rest.to_string());
    }
    if let Some(rest) = s.strip_prefix("left") {
        if !rest.is_empty() {
            return (Side::Left, rest.trim_start_matches('_').to_string());
        }
    }
    if let Some(rest) = s.strip_prefix("right") {
        if !rest.is_empty() {
            return (Side::Right, rest.trim_start_matches('_').to_string());
        }
    }
    if let Some(rest) = s.strip_suffix("left") {
        if !rest.is_empty() {
            return (Side::Left, rest.trim_end_matches('_').to_string());
        }
    }
    if let Some(rest) = s.strip_suffix("right") {
        if !rest.is_empty() {
            return (Side::Right, rest.trim_end_matches('_').to_string());
        }
    }
    // Embedded `_l_` / `_r_` (e.g. `face_l_eye`, `bip01_l_upperarm`)
    if let Some(idx) = s.find("_l_") {
        let mut out = String::with_capacity(s.len());
        out.push_str(&s[..idx]);
        out.push('_');
        out.push_str(&s[idx + 3..]);
        return (Side::Left, out.trim_matches('_').to_string());
    }
    if let Some(idx) = s.find("_r_") {
        let mut out = String::with_capacity(s.len());
        out.push_str(&s[..idx]);
        out.push('_');
        out.push_str(&s[idx + 3..]);
        return (Side::Right, out.trim_matches('_').to_string());
    }

    (Side::Center, s.to_string())
}

/// Maps a glTF joint name (Mixamo, ReadyPlayerMe, VRoid/VRM, Bip01, Humanoid14, GTA VI,
/// or facial rig naming conventions) to a GTA VI 32-bit lowercase JOAAT bone ID.
pub fn retarget_joint_name(name: &str) -> Option<u32> {
    let norm = normalize_joint_name(name);
    if norm.is_empty() {
        return None;
    }
    let stripped = strip_known_prefixes(&norm);
    let (side, base_raw) = split_side(stripped);
    // Strip a second layer of prefixes if side was before `face_` / `skel_` (e.g. `J_Adj_L_FaceEye`).
    let base = strip_known_prefixes(&base_raw);

    // Compact alphanumeric form (no underscores) for matching camelCase-flattened names.
    let mut compact = String::with_capacity(base.len());
    for b in base.bytes() {
        if b != b'_' {
            compact.push(b as char);
        }
    }
    let c = compact.as_str();

    // ---- Facial joints ----
    if c.contains("tongue") {
        return Some(bones::FACIAL_TONGUE);
    }
    if c.contains("jaw") {
        return Some(bones::FACIAL_JAW);
    }
    if c.contains("chin") {
        return Some(bones::FACIAL_CHIN);
    }
    if c.contains("eyebrow") || c.contains("brow") {
        return match side {
            Side::Right => Some(bones::FACIAL_R_EYEBROW),
            _ => Some(bones::FACIAL_L_EYEBROW),
        };
    }
    if c.contains("eyelid") || c.contains("lid") {
        let is_lower = c.contains("lower") || c.contains("bot") || c.contains("down");
        return match (side, is_lower) {
            (Side::Right, false) => Some(bones::FACIAL_R_EYELID_UPPER),
            (Side::Right, true) => Some(bones::FACIAL_R_EYELID_LOWER),
            (_, false) => Some(bones::FACIAL_L_EYELID_UPPER),
            (_, true) => Some(bones::FACIAL_L_EYELID_LOWER),
        };
    }
    if c == "eye" || c == "eyeball" || c == "eye0" || c == "eye1" || c.ends_with("eye") {
        return match side {
            Side::Right => Some(bones::FACIAL_R_EYE),
            Side::Left => Some(bones::FACIAL_L_EYE),
            Side::Center => Some(bones::FACIAL_L_EYE),
        };
    }
    if c.contains("lip") || c.contains("mouth") {
        if c.contains("corner") || side != Side::Center {
            return match side {
                Side::Right => Some(bones::FACIAL_R_LIP_CORNER),
                _ => Some(bones::FACIAL_L_LIP_CORNER),
            };
        }
        if c.contains("lower") || c.contains("bot") || c.contains("down") {
            return Some(bones::FACIAL_LIP_LOWER);
        }
        return Some(bones::FACIAL_LIP_UPPER);
    }
    if c.contains("cheek") {
        return match side {
            Side::Right => Some(bones::FACIAL_R_CHEEK),
            _ => Some(bones::FACIAL_L_CHEEK),
        };
    }

    // ---- Humanoid body joints ----
    match c {
        "root" | "rootmotion" | "origin" => Some(bones::SKEL_ROOT),
        "pelvis" | "hips" | "hip" if side == Side::Center => Some(bones::SKEL_PELVIS),

        "spine" | "spine0" | "spine00" | "waist" => Some(bones::SKEL_SPINE0),
        "spine1" | "spine01" | "abdomen" => Some(bones::SKEL_SPINE1),
        "spine2" | "spine02" | "chest" | "torso" => Some(bones::SKEL_SPINE2),
        "spine3" | "spine03" | "upperchest" => Some(bones::SKEL_SPINE3),
        "spine4" | "spine04" => Some(bones::SKEL_SPINE4),
        "spine5" | "spine05" => Some(bones::SKEL_SPINE5),

        "neck" | "neck0" | "neck00" => Some(bones::SKEL_NECK0),
        "neck1" | "neck01" => Some(bones::SKEL_NECK1),
        "neck2" | "neck02" => Some(bones::SKEL_NECK2),
        "neck3" | "neck03" => Some(bones::SKEL_NECK3),

        "head" | "head0" | "headtop" | "headtopend" => Some(bones::SKEL_HEAD),

        // Clavicle / shoulder
        "clavicle" | "collar" | "collarbone" => match side {
            Side::Left => Some(bones::SKEL_L_CLAVICLE),
            Side::Right => Some(bones::SKEL_R_CLAVICLE),
            Side::Center => None,
        },
        // In Mixamo/VRoid/Humanoid14, "LeftShoulder" is clavicle or upper arm;
        // if named "shoulder" with no separate clavicle, map to clavicle if Mixamo/VRoid-like,
        // wait: in Brainrot Humanoid14 (`L_Shoulder`, `L_Elbow`, `L_Wrist`), `L_Shoulder` IS UpperArm!
        // Mapping `shoulder` -> `SKEL_*_CLAVICLE` vs `SKEL_*_UPPER_ARM`:
        // Mixamo uses `LeftShoulder` (clavicle) + `LeftArm` (upper arm), while Humanoid14 uses
        // `L_Shoulder` + `L_Elbow`. Both are valid humanoid arm root bones in GTA VI.
        "shoulder" => match side {
            Side::Left => Some(bones::SKEL_L_CLAVICLE),
            Side::Right => Some(bones::SKEL_R_CLAVICLE),
            Side::Center => None,
        },
        "upperarm" | "arm" | "uparm" | "bicep" | "humerus" => match side {
            Side::Left => Some(bones::SKEL_L_UPPER_ARM),
            Side::Right => Some(bones::SKEL_R_UPPER_ARM),
            Side::Center => None,
        },
        "forearm" | "lowerarm" | "elbow" | "loarm" => match side {
            Side::Left => Some(bones::SKEL_L_FOREARM),
            Side::Right => Some(bones::SKEL_R_FOREARM),
            Side::Center => None,
        },
        "hand" | "wrist" | "palm" => match side {
            Side::Left => Some(bones::SKEL_L_HAND),
            Side::Right => Some(bones::SKEL_R_HAND),
            Side::Center => None,
        },

        // Legs
        "thigh" | "upleg" | "upperleg" | "hip" | "femur" => match side {
            Side::Left => Some(bones::SKEL_L_THIGH),
            Side::Right => Some(bones::SKEL_R_THIGH),
            Side::Center => Some(bones::SKEL_PELVIS),
        },
        "calf" | "leg" | "lowerleg" | "shin" | "knee" => match side {
            Side::Left => Some(bones::SKEL_L_CALF),
            Side::Right => Some(bones::SKEL_R_CALF),
            Side::Center => None,
        },
        "foot" | "ankle" => match side {
            Side::Left => Some(bones::SKEL_L_FOOT),
            Side::Right => Some(bones::SKEL_R_FOOT),
            Side::Center => None,
        },
        "toe" | "toe0" | "toebase" | "toes" | "ball" => match side {
            Side::Left => Some(bones::SKEL_L_TOE0),
            Side::Right => Some(bones::SKEL_R_TOE0),
            Side::Center => None,
        },

        _ => None,
    }
}

/// Short name of a game body bone ID (for logs), or `None` for other bones.
pub fn body_bone_name(id: u32) -> Option<&'static str> {
    use bones::*;
    Some(match id {
        SKEL_ROOT => "SKEL_ROOT",
        SKEL_PELVIS => "SKEL_Pelvis",
        SKEL_SPINE0 => "SKEL_Spine0",
        SKEL_SPINE1 => "SKEL_Spine1",
        SKEL_SPINE2 => "SKEL_Spine2",
        SKEL_SPINE3 => "SKEL_Spine3",
        SKEL_SPINE4 => "SKEL_Spine4",
        SKEL_SPINE5 => "SKEL_Spine5",
        SKEL_NECK0 => "SKEL_Neck0",
        SKEL_NECK1 => "SKEL_Neck1",
        SKEL_NECK2 => "SKEL_Neck2",
        SKEL_NECK3 => "SKEL_Neck3",
        SKEL_HEAD => "SKEL_Head",
        SKEL_L_CLAVICLE => "SKEL_L_Clavicle",
        SKEL_L_UPPER_ARM => "SKEL_L_UpperArm",
        SKEL_L_FOREARM => "SKEL_L_Forearm",
        SKEL_L_HAND => "SKEL_L_Hand",
        SKEL_R_CLAVICLE => "SKEL_R_Clavicle",
        SKEL_R_UPPER_ARM => "SKEL_R_UpperArm",
        SKEL_R_FOREARM => "SKEL_R_Forearm",
        SKEL_R_HAND => "SKEL_R_Hand",
        SKEL_L_THIGH => "SKEL_L_Thigh",
        SKEL_L_CALF => "SKEL_L_Calf",
        SKEL_L_FOOT => "SKEL_L_Foot",
        SKEL_L_TOE0 => "SKEL_L_Toe0",
        SKEL_R_THIGH => "SKEL_R_Thigh",
        SKEL_R_CALF => "SKEL_R_Calf",
        SKEL_R_FOOT => "SKEL_R_Foot",
        SKEL_R_TOE0 => "SKEL_R_Toe0",
        _ => return None,
    })
}

fn is_head_or_neck(id: u32) -> bool {
    use bones::*;
    matches!(id, SKEL_HEAD | SKEL_NECK0 | SKEL_NECK1 | SKEL_NECK2 | SKEL_NECK3)
}

/// How the joints of a `.glb` skin drive the game skeleton.
///
/// Humanoid joints are recognised by name ([`retarget_joint_name`]: Mixamo, VRM/VRoid, Unity
/// humanoid, VRChat/CATS (`Left leg` = thigh, `Left knee` = calf), Blender `.L`/`.R`, Bip01, GTA).
/// Every other joint (tails, wings, ears, fingers, toe claws, digitigrade shin segments, jiggle,
/// fluff and collider bones) is an *extra* bone: it follows its nearest recognised ancestor, so it
/// keeps its bind pose relative to that parent instead of freezing or tearing the mesh.
#[derive(Clone, Debug, Default)]
pub struct JointMap {
    /// Game bone recognised from each joint's own name (`None` for an extra bone).
    pub own: Vec<Option<u32>>,
    /// Game bone each joint moves with: its own, else its nearest recognised ancestor's.
    pub follow: Vec<Option<u32>>,
    parents: Vec<Option<u16>>,
}

impl JointMap {
    /// Maps the skin of `asset` (names, joint hierarchy and, for files without a hierarchy, the
    /// joint positions from the inverse bind matrices).
    pub fn from_asset(asset: &GlbAsset) -> Self {
        let pivots: Vec<[f32; 3]> = asset
            .inverse_bind_matrices
            .iter()
            .map(|m| {
                let w = crate::bone_rig::affine_inverse(m);
                [w[12], w[13], w[14]]
            })
            .collect();
        Self::build(&asset.joint_names, &asset.joint_parents, &pivots)
    }

    /// Maps joints by `names` and hierarchy `parents` (may be empty). `pivots` (may be empty)
    /// place extra bones of a file without a hierarchy on the nearest recognised joint.
    pub fn build(names: &[String], parents: &[Option<u16>], pivots: &[[f32; 3]]) -> Self {
        use bones::*;
        let n = names.len();
        let mut own: Vec<Option<u32>> = names.iter().map(|nm| retarget_joint_name(nm)).collect();
        let parents: Vec<Option<u16>> = if parents.len() == n {
            parents.iter().map(|p| p.filter(|&p| (p as usize) < n)).collect()
        } else {
            vec![None; n]
        };
        let tree = parents.iter().any(Option::is_some);
        let parent = |j: usize| parents[j].map(|p| p as usize);
        let ancestors = |j: usize| {
            let mut out = Vec::new();
            let mut cur = parent(j);
            while let Some(p) = cur {
                if out.len() > n {
                    break;
                }
                out.push(p);
                cur = parent(p);
            }
            out
        };

        if tree {
            // A facial match (`*lid*`, `*lip*`, `*eye*`, ...) counts only under the head or neck:
            // `Butt_Jiggle_Collider` is not an eyelid.
            for j in 0..n {
                if let Some(b) = own[j] {
                    if body_bone_name(b).is_none() && !ancestors(j).iter().any(|&a| own[a].is_some_and(is_head_or_neck)) {
                        own[j] = None;
                    }
                }
            }
            // VRChat/CATS legs: `Left leg` (upper) + `Left knee` (lower) both read as the calf.
            for (thigh, calf) in [(SKEL_L_THIGH, SKEL_L_CALF), (SKEL_R_THIGH, SKEL_R_CALF)] {
                if own.contains(&Some(thigh)) {
                    continue;
                }
                let calves: Vec<usize> = (0..n).filter(|&j| own[j] == Some(calf)).collect();
                if let Some(&upper) = calves.iter().find(|&&u| calves.iter().any(|&c| c != u && ancestors(c).contains(&u))) {
                    own[upper] = Some(thigh);
                }
            }
        }
        // Rigs with no separate upper-arm joint: the shoulder joint is the upper arm
        // (Humanoid14 `L_Shoulder` + `L_Elbow`); with a clavicle as well, only the `shoulder` one.
        for (clav_b, upper_b) in [(SKEL_L_CLAVICLE, SKEL_L_UPPER_ARM), (SKEL_R_CLAVICLE, SKEL_R_UPPER_ARM)] {
            if own.contains(&Some(upper_b)) {
                continue;
            }
            let clav: Vec<usize> = (0..n).filter(|&j| own[j] == Some(clav_b)).collect();
            let shoulder: Vec<usize> =
                clav.iter().copied().filter(|&j| names[j].to_ascii_lowercase().contains("shoulder")).collect();
            let convert = if clav.len() >= 2 && !shoulder.is_empty() { shoulder } else { clav };
            for j in convert {
                own[j] = Some(upper_b);
            }
        }
        if tree {
            // A joint naming the same bone as its nearest recognised ancestor is an extra segment
            // of that bone (a digitigrade `Ankle` + `Foot`, `Spine` + `Spine_jiggle`).
            for j in 0..n {
                let Some(b) = own[j] else { continue };
                if ancestors(j).iter().find_map(|&a| own[a]) == Some(b) {
                    own[j] = None;
                }
            }
        }

        let first = (0..n).find_map(|j| own[j]);
        let follow: Vec<Option<u32>> = (0..n)
            .map(|j| {
                own[j]
                    .or_else(|| ancestors(j).iter().find_map(|&a| own[a]))
                    .or_else(|| {
                        // No recognised ancestor: the nearest recognised joint.
                        let pj = pivots.get(j)?;
                        (0..n)
                            .filter(|&k| own[k].is_some())
                            .filter_map(|k| Some((dist2_3(*pivots.get(k)?, *pj), k)))
                            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal))
                            .and_then(|(_, k)| own[k])
                    })
                    .or(first)
            })
            .collect();
        Self { own, follow, parents }
    }

    /// Like [`Self::follow`], but only bones for which `has` is true (bones a skeleton lacks pass
    /// to the nearest ancestor that it has).
    pub fn follow_where(&self, has: impl Fn(u32) -> bool) -> Vec<Option<u32>> {
        let n = self.own.len();
        let first = self.own.iter().flatten().copied().find(|&b| has(b));
        (0..n)
            .map(|j| {
                let mut cur = Some(j);
                for _ in 0..=n {
                    let Some(c) = cur else { break };
                    if let Some(b) = self.own[c].filter(|&b| has(b)) {
                        return Some(b);
                    }
                    cur = self.parents[c].map(|p| p as usize);
                }
                self.follow[j].filter(|&b| has(b))
            })
            .map(|b: Option<u32>| b.or(first))
            .collect()
    }

    /// Number of joints recognised by name.
    pub fn mapped_count(&self) -> usize {
        self.own.iter().filter(|b| b.is_some()).count()
    }

    /// One log line: which joints were recognised, and which extra bones follow which bone.
    pub fn report(&self, names: &[String]) -> String {
        use core::fmt::Write;
        let bone = |b: u32| -> String {
            use bones::*;
            let facial = match b {
                FACIAL_JAW => Some("FACIAL_jaw"),
                FACIAL_CHIN => Some("FACIAL_chin"),
                FACIAL_L_EYE => Some("FACIAL_L_eye"),
                FACIAL_R_EYE => Some("FACIAL_R_eye"),
                FACIAL_TONGUE => Some("FACIAL_tongue"),
                _ => None,
            };
            match body_bone_name(b).or(facial) {
                Some(s) => String::from(s),
                None => format!("{b:#010x}"),
            }
        };
        let mut out = format!("{} joints, {} recognised:", names.len(), self.mapped_count());
        for (j, b) in self.own.iter().enumerate() {
            if let Some(b) = b {
                let _ = write!(out, " {}={}", names.get(j).map(String::as_str).unwrap_or("?"), bone(*b));
            }
        }
        let extras = self.own.len() - self.mapped_count();
        let _ = write!(out, "; {extras} extra bones keep their bind pose on their parent:");
        let mut groups: Vec<(Option<u32>, Vec<&str>)> = Vec::new();
        for (j, f) in self.follow.iter().enumerate() {
            if self.own[j].is_some() {
                continue;
            }
            let nm = names.get(j).map(String::as_str).unwrap_or("?");
            match groups.iter_mut().find(|(g, _)| g == f) {
                Some((_, v)) => v.push(nm),
                None => groups.push((*f, alloc::vec![nm])),
            }
        }
        for (f, v) in &groups {
            let target = f.map(bone).unwrap_or_else(|| String::from("(none)"));
            let shown: Vec<&str> = v.iter().copied().take(8).collect();
            let more = if v.len() > 8 { format!(" +{}", v.len() - 8) } else { String::new() };
            let _ = write!(out, " {target}<-[{}{more}]", shown.join(", "));
        }
        out
    }
}

fn dist2_3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (x, y, z) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    x * x + y * y + z * z
}

// ============================================================================
// 4. RAGE9 Native Geometry & Meshlet Packer
// ============================================================================

/// Packed RAGE9 skinned vertex (48 bytes, 4-byte aligned, zero padding holes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RageSkinnedVertex {
    /// Position in GTA VI Z-up space.
    pub pos: [f32; 3],
    /// SNORM16 unit normal `(x, y, z, 0)`.
    pub normal: [i16; 4],
    /// SNORM16 unit tangent `(x, y, z, handedness)`.
    pub tangent: [i16; 4],
    /// Primary texture coordinates.
    pub uv: [f32; 2],
    /// RGBA8 vertex color.
    pub color: [u8; 4],
    /// Remapped RAGE9 skeleton bone palette indices.
    pub bone_indices: [u8; 4],
    /// Normalized bone weights summing to exactly `255`.
    pub bone_weights: [u8; 4],
}

/// A single GPU meshlet cluster (max 64 unique vertices, max 126 triangles).
#[derive(Debug, Clone)]
pub struct MeshletCluster {
    /// Global vertex indices referenced by this meshlet (`len() <= 64`).
    pub vertex_indices: Vec<u32>,
    /// Local triangle indices into `vertex_indices` (`len() <= 126`).
    pub local_triangles: Vec<[u8; 3]>,
    /// Bounding sphere `[center_x, center_y, center_z, radius]`.
    pub bounding_sphere: [f32; 4],
    /// Normal cone `[axis_x, axis_y, axis_z, cutoff]` for backface cluster culling.
    pub cone_axis_cutoff: [f32; 4],
}

/// RAGE9-ready packed vertex buffer, index buffer, and GPU meshlet clusters.
#[derive(Debug, Clone)]
pub struct NativeMeshPack {
    pub vertices: Vec<RageSkinnedVertex>,
    pub indices: Vec<u32>,
    pub meshlets: Vec<MeshletCluster>,
    pub bounding_min: [f32; 3],
    pub bounding_max: [f32; 3],
}

#[inline]
fn pack_snorm16(v: f32) -> i16 {
    let clamped = clamp_f32(v, -1.0, 1.0);
    let scaled = clamped * 32767.0;
    if scaled >= 0.0 {
        (scaled + 0.5) as i16
    } else {
        (scaled - 0.5) as i16
    }
}

/// Quantizes 4 non-negative normalized weights into `[u8; 4]` summing to exactly `255`.
fn quantize_weights_u8(w: [f32; 4]) -> [u8; 4] {
    let sum = w[0] + w[1] + w[2] + w[3];
    if sum <= 1e-6 {
        return [255, 0, 0, 0];
    }
    let inv = 255.0 / sum;
    let mut scaled = [0.0f32; 4];
    let mut out = [0u8; 4];
    let mut total: u16 = 0;
    for i in 0..4 {
        let v = clamp_f32(w[i] * inv, 0.0, 255.0);
        scaled[i] = v;
        out[i] = v as u8;
        total += out[i] as u16;
    }

    // Distribute remaining `255 - total` to slots with largest fractional parts.
    while total < 255 {
        let mut best_i = 0usize;
        let mut best_frac = -1.0f32;
        for i in 0..4 {
            if out[i] < 255 {
                let frac = scaled[i] - (out[i] as f32);
                if frac > best_frac {
                    best_frac = frac;
                    best_i = i;
                }
            }
        }
        out[best_i] += 1;
        scaled[best_i] = out[best_i] as f32;
        total += 1;
    }
    while total > 255 {
        let mut best_i = 0usize;
        for i in 1..4 {
            if out[i] > out[best_i] {
                best_i = i;
            }
        }
        out[best_i] -= 1;
        total -= 1;
    }
    out
}

fn finalize_meshlet(
    positions: &[[f32; 3]],
    vertex_indices: Vec<u32>,
    local_triangles: Vec<[u8; 3]>,
) -> MeshletCluster {
    // Bounding sphere: centroid + max distance.
    let mut center = [0.0f32; 3];
    if !vertex_indices.is_empty() {
        for &vi in &vertex_indices {
            let p = positions[vi as usize];
            center[0] += p[0];
            center[1] += p[1];
            center[2] += p[2];
        }
        let inv = 1.0 / (vertex_indices.len() as f32);
        center[0] *= inv;
        center[1] *= inv;
        center[2] *= inv;
    }
    let mut max_r_sq = 0.0f32;
    for &vi in &vertex_indices {
        let d = sub3(positions[vi as usize], center);
        let r_sq = dot3(d, d);
        if r_sq > max_r_sq {
            max_r_sq = r_sq;
        }
    }
    let bounding_sphere = [center[0], center[1], center[2], sqrt_f32(max_r_sq)];

    // Normal cone for backface culling.
    let mut avg_n = [0.0f32; 3];
    let mut tri_normals: Vec<[f32; 3]> = Vec::with_capacity(local_triangles.len());
    for tri in &local_triangles {
        let p0 = positions[vertex_indices[tri[0] as usize] as usize];
        let p1 = positions[vertex_indices[tri[1] as usize] as usize];
        let p2 = positions[vertex_indices[tri[2] as usize] as usize];
        let fnrm = cross3(sub3(p1, p0), sub3(p2, p0));
        let len_sq = dot3(fnrm, fnrm);
        if len_sq > 1e-12 {
            let inv = 1.0 / sqrt_f32(len_sq);
            let n = [fnrm[0] * inv, fnrm[1] * inv, fnrm[2] * inv];
            avg_n[0] += n[0];
            avg_n[1] += n[1];
            avg_n[2] += n[2];
            tri_normals.push(n);
        }
    }

    let avg_len_sq = dot3(avg_n, avg_n);
    let cone_axis_cutoff = if avg_len_sq > 1e-12 && !tri_normals.is_empty() {
        let inv = 1.0 / sqrt_f32(avg_len_sq);
        let axis = [avg_n[0] * inv, avg_n[1] * inv, avg_n[2] * inv];
        let mut min_dot = 1.0f32;
        for &n in &tri_normals {
            let d = dot3(n, axis);
            if d < min_dot {
                min_dot = d;
            }
        }
        let cutoff = if min_dot <= 0.0 {
            1.0 // cone half-angle >= 90 deg -> disable backface culling
        } else {
            -sqrt_f32(clamp_f32(1.0 - min_dot * min_dot, 0.0, 1.0))
        };
        [axis[0], axis[1], axis[2], cutoff]
    } else {
        [0.0, 0.0, 1.0, 1.0]
    };

    MeshletCluster {
        vertex_indices,
        local_triangles,
        bounding_sphere,
        cone_axis_cutoff,
    }
}

fn build_meshlets(positions: &[[f32; 3]], indices: &[u32]) -> Vec<MeshletCluster> {
    let mut meshlets = Vec::new();
    let mut cur_verts: Vec<u32> = Vec::with_capacity(MESHLET_MAX_VERTICES);
    let mut cur_tris: Vec<[u8; 3]> = Vec::with_capacity(MESHLET_MAX_TRIANGLES);

    for tri in indices.chunks_exact(3) {
        let (v0, v1, v2) = (tri[0], tri[1], tri[2]);
        if (v0 as usize) >= positions.len()
            || (v1 as usize) >= positions.len()
            || (v2 as usize) >= positions.len()
        {
            continue;
        }
        // Skip degenerate triangles.
        if v0 == v1 || v1 == v2 || v0 == v2 {
            continue;
        }

        let mut needed = 0usize;
        if !cur_verts.contains(&v0) {
            needed += 1;
        }
        if !cur_verts.contains(&v1) {
            needed += 1;
        }
        if !cur_verts.contains(&v2) {
            needed += 1;
        }

        if !cur_tris.is_empty()
            && (cur_verts.len() + needed > MESHLET_MAX_VERTICES
                || cur_tris.len() >= MESHLET_MAX_TRIANGLES)
        {
            let v = core::mem::replace(&mut cur_verts, Vec::with_capacity(MESHLET_MAX_VERTICES));
            let t = core::mem::replace(&mut cur_tris, Vec::with_capacity(MESHLET_MAX_TRIANGLES));
            meshlets.push(finalize_meshlet(positions, v, t));
        }

        let mut local = [0u8; 3];
        for (k, &gv) in [v0, v1, v2].iter().enumerate() {
            if let Some(pos) = cur_verts.iter().position(|&x| x == gv) {
                local[k] = pos as u8;
            } else {
                let pos = cur_verts.len() as u8;
                cur_verts.push(gv);
                local[k] = pos;
            }
        }
        cur_tris.push(local);
    }

    if !cur_tris.is_empty() {
        meshlets.push(finalize_meshlet(positions, cur_verts, cur_tris));
    }

    meshlets
}

impl NativeMeshPack {
    /// Packs a [`GlbAsset`] into RAGE9 skinned vertices, indices, and GPU meshlet clusters.
    ///
    /// `bone_remap` maps a GTA VI 32-bit lowercase JOAAT bone ID (from [`retarget_joint_name`])
    /// to a skeleton palette index (`u8`). Unrecognized joints fall back to `bone_remap(bones::SKEL_PELVIS)`.
    pub fn from_glb(asset: &GlbAsset, bone_remap: impl Fn(u32) -> u8) -> Self {
        let fallback_bone = bone_remap(bones::SKEL_PELVIS);
        let joint_palette: Vec<u8> = asset
            .joint_names
            .iter()
            .map(|name| {
                retarget_joint_name(name)
                    .map(&bone_remap)
                    .unwrap_or(fallback_bone)
            })
            .collect();

        let mut bounding_min = [f32::MAX; 3];
        let mut bounding_max = [f32::MIN; 3];
        let mut vertices = Vec::with_capacity(asset.positions.len());

        for i in 0..asset.positions.len() {
            let pos = asset.positions[i];
            for a in 0..3 {
                if pos[a] < bounding_min[a] {
                    bounding_min[a] = pos[a];
                }
                if pos[a] > bounding_max[a] {
                    bounding_max[a] = pos[a];
                }
            }

            let n = asset.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
            let t = asset.tangents.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 1.0]);
            let uv = asset.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
            let color = asset.colors.get(i).copied().unwrap_or([255, 255, 255, 255]);
            let j = asset.joints.get(i).copied().unwrap_or([0; 4]);
            let w = asset.weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);

            let bone_indices = [
                joint_palette.get(j[0] as usize).copied().unwrap_or(fallback_bone),
                joint_palette.get(j[1] as usize).copied().unwrap_or(fallback_bone),
                joint_palette.get(j[2] as usize).copied().unwrap_or(fallback_bone),
                joint_palette.get(j[3] as usize).copied().unwrap_or(fallback_bone),
            ];
            let bone_weights = quantize_weights_u8(w);

            vertices.push(RageSkinnedVertex {
                pos,
                normal: [
                    pack_snorm16(n[0]),
                    pack_snorm16(n[1]),
                    pack_snorm16(n[2]),
                    0,
                ],
                tangent: [
                    pack_snorm16(t[0]),
                    pack_snorm16(t[1]),
                    pack_snorm16(t[2]),
                    pack_snorm16(t[3]),
                ],
                uv,
                color,
                bone_indices,
                bone_weights,
            });
        }

        if asset.positions.is_empty() {
            bounding_min = [0.0; 3];
            bounding_max = [0.0; 3];
        }

        let meshlets = build_meshlets(&asset.positions, &asset.indices);

        Self {
            vertices,
            indices: asset.indices.clone(),
            meshlets,
            bounding_min,
            bounding_max,
        }
    }
}

// ============================================================================
// 5. Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn load_brainrot(filename: &str) -> Vec<u8> {
        let path = alloc::format!(
            "{}/../../assets/brainrot/{}",
            env!("CARGO_MANIFEST_DIR"),
            filename
        );
        std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read {path}: {e}"))
    }

    #[test]
    fn glb_error_cases() {
        assert_eq!(GlbAsset::from_bytes(&[]).unwrap_err(), GlbError::TooShort);
        assert_eq!(GlbAsset::from_bytes(&[0u8; 12]).unwrap_err(), GlbError::BadMagic);

        let mut bad_ver = [0u8; 12];
        bad_ver[0..4].copy_from_slice(&GLB_MAGIC.to_le_bytes());
        bad_ver[4..8].copy_from_slice(&1u32.to_le_bytes());
        bad_ver[8..12].copy_from_slice(&12u32.to_le_bytes());
        assert_eq!(GlbAsset::from_bytes(&bad_ver).unwrap_err(), GlbError::UnsupportedVersion);

        let mut no_json = [0u8; 12];
        no_json[0..4].copy_from_slice(&GLB_MAGIC.to_le_bytes());
        no_json[4..8].copy_from_slice(&2u32.to_le_bytes());
        no_json[8..12].copy_from_slice(&12u32.to_le_bytes());
        assert_eq!(GlbAsset::from_bytes(&no_json).unwrap_err(), GlbError::MissingJsonChunk);
    }

    #[test]
    fn json_parser_basics() {
        let v = parse_json(r#"{"a": 1, "b": -2.5e2, "c": [true, false, null, "hi\n\"there\""]}"#)
            .expect("valid json");
        assert_eq!(v.get("a").and_then(JsonVal::as_usize), Some(1));
        assert_eq!(v.get("b").and_then(JsonVal::as_f64), Some(-250.0));
        let arr = v.get("c").and_then(JsonVal::as_arr).unwrap();
        assert_eq!(arr[0], JsonVal::Bool(true));
        assert_eq!(arr[1], JsonVal::Bool(false));
        assert_eq!(arr[2], JsonVal::Null);
        assert_eq!(arr[3].as_str(), Some("hi\n\"there\""));
    }

    #[test]
    fn bone_joaat_matches_game_layout() {
        use viper_rt::layout::game::native_mesh as nm;
        assert_eq!(bones::SKEL_ROOT, nm::BONE_ROOT);
        assert_eq!(bones::SKEL_PELVIS, nm::BONE_PELVIS);
        assert_eq!(bones::SKEL_SPINE0, nm::BONE_SPINE0);
        assert_eq!(bones::SKEL_SPINE1, nm::BONE_SPINE1);
        assert_eq!(bones::SKEL_SPINE2, nm::BONE_SPINE2);
        assert_eq!(bones::SKEL_SPINE3, nm::BONE_SPINE3);
        assert_eq!(bones::SKEL_NECK0, nm::BONE_NECK0);
        assert_eq!(bones::SKEL_HEAD, nm::BONE_HEAD);
        assert_eq!(bones::SKEL_L_CLAVICLE, nm::BONE_L_CLAVICLE);
        assert_eq!(bones::SKEL_L_UPPER_ARM, nm::BONE_L_UPPER_ARM);
        assert_eq!(bones::SKEL_L_FOREARM, nm::BONE_L_FOREARM);
        assert_eq!(bones::SKEL_L_HAND, nm::BONE_L_HAND);
        assert_eq!(bones::SKEL_R_CLAVICLE, nm::BONE_R_CLAVICLE);
        assert_eq!(bones::SKEL_R_UPPER_ARM, nm::BONE_R_UPPER_ARM);
        assert_eq!(bones::SKEL_R_FOREARM, nm::BONE_R_FOREARM);
        assert_eq!(bones::SKEL_R_HAND, nm::BONE_R_HAND);
        assert_eq!(bones::SKEL_L_THIGH, nm::BONE_L_THIGH);
        assert_eq!(bones::SKEL_L_CALF, nm::BONE_L_CALF);
        assert_eq!(bones::SKEL_L_FOOT, nm::BONE_L_FOOT);
        assert_eq!(bones::SKEL_L_TOE0, nm::BONE_L_TOE0);
        assert_eq!(bones::SKEL_R_THIGH, nm::BONE_R_THIGH);
        assert_eq!(bones::SKEL_R_CALF, nm::BONE_R_CALF);
        assert_eq!(bones::SKEL_R_FOOT, nm::BONE_R_FOOT);
        assert_eq!(bones::SKEL_R_TOE0, nm::BONE_R_TOE0);

        // Verify const fn joaat_lower matches hardcoded constants
        assert_eq!(bones::joaat_lower("SKEL_ROOT"), bones::SKEL_ROOT);
        assert_eq!(bones::joaat_lower("SKEL_Pelvis"), bones::SKEL_PELVIS);
        assert_eq!(bones::joaat_lower("SKEL_Head"), bones::SKEL_HEAD);
    }

    #[test]
    fn retarget_mixamo_rpm_vroid_and_facial() {
        // Mixamo
        assert_eq!(retarget_joint_name("mixamorig:Hips"), Some(bones::SKEL_PELVIS));
        assert_eq!(retarget_joint_name("mixamorig:Spine"), Some(bones::SKEL_SPINE0));
        assert_eq!(retarget_joint_name("mixamorig:Spine1"), Some(bones::SKEL_SPINE1));
        assert_eq!(retarget_joint_name("mixamorig:Spine2"), Some(bones::SKEL_SPINE2));
        assert_eq!(retarget_joint_name("mixamorig:Neck"), Some(bones::SKEL_NECK0));
        assert_eq!(retarget_joint_name("mixamorig:Head"), Some(bones::SKEL_HEAD));
        assert_eq!(retarget_joint_name("mixamorig:LeftShoulder"), Some(bones::SKEL_L_CLAVICLE));
        assert_eq!(retarget_joint_name("mixamorig:LeftArm"), Some(bones::SKEL_L_UPPER_ARM));
        assert_eq!(retarget_joint_name("mixamorig:LeftForeArm"), Some(bones::SKEL_L_FOREARM));
        assert_eq!(retarget_joint_name("mixamorig:LeftHand"), Some(bones::SKEL_L_HAND));
        assert_eq!(retarget_joint_name("mixamorig:RightUpLeg"), Some(bones::SKEL_R_THIGH));
        assert_eq!(retarget_joint_name("mixamorig:RightLeg"), Some(bones::SKEL_R_CALF));
        assert_eq!(retarget_joint_name("mixamorig:RightFoot"), Some(bones::SKEL_R_FOOT));
        assert_eq!(retarget_joint_name("mixamorig:RightToeBase"), Some(bones::SKEL_R_TOE0));

        // ReadyPlayerMe
        assert_eq!(retarget_joint_name("Hips"), Some(bones::SKEL_PELVIS));
        assert_eq!(retarget_joint_name("LeftUpLeg"), Some(bones::SKEL_L_THIGH));
        assert_eq!(retarget_joint_name("RightForeArm"), Some(bones::SKEL_R_FOREARM));
        assert_eq!(retarget_joint_name("LeftEye"), Some(bones::FACIAL_L_EYE));
        assert_eq!(retarget_joint_name("RightEye"), Some(bones::FACIAL_R_EYE));

        // VRoid / VRM
        assert_eq!(retarget_joint_name("J_Bip_C_Hips"), Some(bones::SKEL_PELVIS));
        assert_eq!(retarget_joint_name("J_Bip_C_Chest"), Some(bones::SKEL_SPINE2));
        assert_eq!(retarget_joint_name("J_Bip_C_UpperChest"), Some(bones::SKEL_SPINE3));
        assert_eq!(retarget_joint_name("J_Bip_L_UpperArm"), Some(bones::SKEL_L_UPPER_ARM));
        assert_eq!(retarget_joint_name("J_Bip_R_LowerLeg"), Some(bones::SKEL_R_CALF));
        assert_eq!(retarget_joint_name("J_Adj_L_FaceEye"), Some(bones::FACIAL_L_EYE));

        // Bip01 / Armature
        assert_eq!(retarget_joint_name("Armature|Bip01_L_Hand"), Some(bones::SKEL_L_HAND));
        assert_eq!(retarget_joint_name("Bip01_R_Foot"), Some(bones::SKEL_R_FOOT));

        // Facial bones
        assert_eq!(retarget_joint_name("jaw"), Some(bones::FACIAL_JAW));
        assert_eq!(retarget_joint_name("chin"), Some(bones::FACIAL_CHIN));
        assert_eq!(retarget_joint_name("eye_l"), Some(bones::FACIAL_L_EYE));
        assert_eq!(retarget_joint_name("eye_r"), Some(bones::FACIAL_R_EYE));
        assert_eq!(retarget_joint_name("eyebrow_l"), Some(bones::FACIAL_L_EYEBROW));
        assert_eq!(retarget_joint_name("eyelid_upper_r"), Some(bones::FACIAL_R_EYELID_UPPER));
        assert_eq!(retarget_joint_name("eyelid_lower_l"), Some(bones::FACIAL_L_EYELID_LOWER));
        assert_eq!(retarget_joint_name("lip_upper"), Some(bones::FACIAL_LIP_UPPER));
        assert_eq!(retarget_joint_name("lip_lower"), Some(bones::FACIAL_LIP_LOWER));
        assert_eq!(retarget_joint_name("lip_corner_r"), Some(bones::FACIAL_R_LIP_CORNER));
        assert_eq!(retarget_joint_name("cheek_l"), Some(bones::FACIAL_L_CHEEK));
        assert_eq!(retarget_joint_name("tongue"), Some(bones::FACIAL_TONGUE));
    }

    fn assert_valid_asset_and_pack(asset: &GlbAsset) {
        assert!(!asset.positions.is_empty());
        assert!(asset.indices.len() >= 3);
        assert_eq!(asset.normals.len(), asset.positions.len());
        assert_eq!(asset.tangents.len(), asset.positions.len());
        assert_eq!(asset.uvs.len(), asset.positions.len());
        assert_eq!(asset.colors.len(), asset.positions.len());
        assert_eq!(asset.joints.len(), asset.positions.len());
        assert_eq!(asset.weights.len(), asset.positions.len());

        // Unit-length normals & valid tangents
        for n in &asset.normals {
            let len = sqrt_f32(dot3(*n, *n));
            assert!((len - 1.0).abs() < 1e-3, "non-unit normal {n:?} len={len}");
        }
        for t in &asset.tangents {
            let len = sqrt_f32(t[0] * t[0] + t[1] * t[1] + t[2] * t[2]);
            assert!((len - 1.0).abs() < 1e-3, "non-unit tangent {t:?} len={len}");
            assert!(t[3] == 1.0 || t[3] == -1.0, "invalid tangent handedness {}", t[3]);
        }

        // Skin weights sum to 1.0
        for w in &asset.weights {
            let sum = w[0] + w[1] + w[2] + w[3];
            assert!((sum - 1.0).abs() < 1e-3, "weights {w:?} sum={sum}");
        }

        // Pack into RAGE9 native mesh + meshlets
        let pack = NativeMeshPack::from_glb(asset, |bone_id| (bone_id & 0x3F) as u8);
        assert_eq!(pack.vertices.len(), asset.positions.len());
        assert_eq!(pack.indices.len(), asset.indices.len());
        assert!(!pack.meshlets.is_empty());

        for v in &pack.vertices {
            let wsum: u16 = v.bone_weights.iter().map(|&b| b as u16).sum();
            assert_eq!(wsum, 255, "quantized bone weights must sum to 255: {:?}", v.bone_weights);
        }

        for m in &pack.meshlets {
            assert!(
                !m.vertex_indices.is_empty() && m.vertex_indices.len() <= MESHLET_MAX_VERTICES,
                "meshlet vertex count out of bounds: {}",
                m.vertex_indices.len()
            );
            assert!(
                !m.local_triangles.is_empty() && m.local_triangles.len() <= MESHLET_MAX_TRIANGLES,
                "meshlet triangle count out of bounds: {}",
                m.local_triangles.len()
            );
            assert!(m.bounding_sphere[3] >= 0.0 && m.bounding_sphere[3].is_finite());
            for tri in &m.local_triangles {
                for &li in tri {
                    assert!((li as usize) < m.vertex_indices.len());
                }
            }
        }
    }

    #[test]
    fn parse_real_brainrot_duck_and_auto_skin() {
        let bytes = load_brainrot("duck.glb");
        let mut asset = GlbAsset::from_bytes(&bytes).expect("parse duck.glb");
        assert!(!asset.has_skin_weights(), "duck.glb is unrigged");
        asset.auto_skin_humanoid();
        assert!(asset.has_skin_weights(), "auto_skin_humanoid must populate weights");
        assert_eq!(asset.joint_names.len(), 15);
        assert_valid_asset_and_pack(&asset);
    }

    #[test]
    fn parse_real_brainrot_tung_tung_sahur() {
        let bytes = load_brainrot("tung_tung_sahur.glb");
        let asset = GlbAsset::from_bytes(&bytes).expect("parse tung_tung_sahur.glb");
        assert!(asset.has_skin_weights(), "tung_tung_sahur.glb is skinned");
        assert_eq!(asset.joint_names.len(), 14);
        assert_eq!(asset.inverse_bind_matrices.len(), 14);
        for jn in &asset.joint_names {
            assert!(
                retarget_joint_name(jn).is_some(),
                "expected joint {jn:?} to retarget to a GTA VI bone"
            );
        }
        assert_valid_asset_and_pack(&asset);
    }

    #[test]
    fn parse_real_brainrot_ballerina_cappuccina() {
        let bytes = load_brainrot("ballerina_cappuccina.glb");
        let asset = GlbAsset::from_bytes(&bytes).expect("parse ballerina_cappuccina.glb");
        assert!(asset.has_skin_weights(), "ballerina_cappuccina.glb is skinned");
        assert_eq!(asset.joint_names.len(), 14);
        assert_eq!(asset.inverse_bind_matrices.len(), 14);
        assert!(!asset.materials.is_empty());
        assert_valid_asset_and_pack(&asset);
    }

    fn pack_glb_chunks(json: &str, bin: &[u8]) -> Vec<u8> {
        let mut json_bytes = json.as_bytes().to_vec();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let mut bin_bytes = bin.to_vec();
        while bin_bytes.len() % 4 != 0 {
            bin_bytes.push(0);
        }
        let total_len = 12 + 8 + json_bytes.len() + 8 + bin_bytes.len();
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&GLB_CHUNK_BIN.to_le_bytes());
        glb.extend_from_slice(&bin_bytes);
        glb
    }

    /// A VRChat-sized avatar: one triangle after a 40 MB embedded base-colour image, so the file is
    /// well over the old 32 MiB read limit and its geometry sits past it.
    #[test]
    fn parse_glb_over_32_mib_with_big_embedded_texture() {
        const IMAGE: usize = 40 * 1024 * 1024;
        let mut bin = alloc::vec![0u8; IMAGE];
        bin[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        bin[IMAGE - 1] = 0xAB;
        let pos_off = bin.len();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let idx_off = bin.len();
        for i in [0u16, 1, 2, 0] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let json = format!(
            concat!(
                "{{\"asset\":{{\"version\":\"2.0\"}},\"scene\":0,\"scenes\":[{{\"nodes\":[0]}}],",
                "\"nodes\":[{{\"mesh\":0}}],",
                "\"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0}},\"indices\":1,\"material\":0}}]}}],",
                "\"materials\":[{{\"pbrMetallicRoughness\":{{\"baseColorTexture\":{{\"index\":0}}}}}}],",
                "\"textures\":[{{\"source\":0}}],\"images\":[{{\"bufferView\":2,\"mimeType\":\"image/png\"}}],",
                "\"buffers\":[{{\"byteLength\":{}}}],",
                "\"bufferViews\":[{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":36}},",
                "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":6}},",
                "{{\"buffer\":0,\"byteOffset\":0,\"byteLength\":{}}}],",
                "\"accessors\":[{{\"bufferView\":0,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                "{{\"bufferView\":1,\"componentType\":5123,\"count\":3,\"type\":\"SCALAR\"}}]}}"
            ),
            bin.len(),
            pos_off,
            idx_off,
            IMAGE,
        );
        let glb = pack_glb_chunks(&json, &bin);
        assert!(glb.len() > 32 * 1024 * 1024 && glb.len() <= crate::replace::MAX_GLB_BYTES);

        let asset = GlbAsset::from_bytes_with_coords(&glb, CoordSystem::GltfYUp).expect("big GLB parses");
        assert_eq!(asset.positions.len(), 3);
        assert_eq!(asset.indices, [0, 1, 2]);
        let img = asset.materials[0].base_color_image.as_ref().expect("embedded image");
        assert_eq!(img.mime_type, "image/png");
        assert_eq!(img.bytes.len(), IMAGE);
        assert_eq!(img.bytes[IMAGE - 1], 0xAB);

        // What the old 32 MiB read did to it: a cut-off copy, refused as truncated.
        let cut = &glb[..32 * 1024 * 1024];
        assert_eq!(GlbAsset::from_bytes_with_coords(cut, CoordSystem::GltfYUp).unwrap_err(), GlbError::TooShort);
    }

    #[test]
    fn parse_interleaved_byte_stride_vertex_buffer() {
        // Pack POSITION (12B) + NORMAL (12B) + TEXCOORD_0 (8B) interleaved with byteStride = 32
        let verts: [([f32; 3], [f32; 3], [f32; 2]); 3] = [
            ([1.0, 2.0, 3.0], [0.0, 1.0, 0.0], [0.1, 0.2]),
            ([4.0, 5.0, 6.0], [1.0, 0.0, 0.0], [0.3, 0.4]),
            ([7.0, 8.0, 9.0], [0.0, 0.0, 1.0], [0.5, 0.6]),
        ];
        let mut bin = Vec::new();
        for &(p, n, uv) in &verts {
            for f in p {
                bin.extend_from_slice(&f.to_le_bytes());
            }
            for f in n {
                bin.extend_from_slice(&f.to_le_bytes());
            }
            for f in uv {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let vbuf_len = bin.len(); // 3 * 32 = 96
        let idx_off = bin.len();
        for idx in [0u16, 1, 2] {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        let idx_len = bin.len() - idx_off;

        let json = format!(
            concat!(
                "{{\"asset\":{{\"version\":\"2.0\"}},",
                "\"scene\":0,\"scenes\":[{{\"nodes\":[0]}}],",
                "\"nodes\":[{{\"mesh\":0}}],",
                "\"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1,\"TEXCOORD_0\":2}},\"indices\":3}}]}}],",
                "\"buffers\":[{{\"byteLength\":{}}}],",
                "\"bufferViews\":[",
                    "{{\"buffer\":0,\"byteOffset\":0,\"byteLength\":{},\"byteStride\":32}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}}",
                "],",
                "\"accessors\":[",
                    "{{\"bufferView\":0,\"byteOffset\":0,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":0,\"byteOffset\":12,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":0,\"byteOffset\":24,\"componentType\":5126,\"count\":3,\"type\":\"VEC2\"}},",
                    "{{\"bufferView\":1,\"componentType\":5123,\"count\":3,\"type\":\"SCALAR\"}}",
                "]}}"
            ),
            bin.len(),
            vbuf_len,
            idx_off,
            idx_len,
        );

        let glb = pack_glb_chunks(&json, &bin);
        let asset = GlbAsset::from_bytes_with_coords(&glb, CoordSystem::GltfYUp)
            .expect("interleaved byteStride GLB should parse");
        assert_eq!(asset.positions.len(), 3);
        for (i, &(exp_p, exp_n, exp_uv)) in verts.iter().enumerate() {
            for k in 0..3 {
                assert!((asset.positions[i][k] - exp_p[k]).abs() < 1e-5);
                assert!((asset.normals[i][k] - exp_n[k]).abs() < 1e-5);
            }
            for k in 0..2 {
                assert!((asset.uvs[i][k] - exp_uv[k]).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn parse_multi_node_hierarchy_trs_matrix_and_mirrored_scale() {
        // Single triangle in local space: (1,0,0), (2,0,0), (1,1,0) with normal (1,0,0)
        let pos: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [1.0, 1.0, 0.0]];
        let nrm: [[f32; 3]; 3] = [[1.0, 0.0, 0.0]; 3];
        let mut bin = Vec::new();
        for p in &pos {
            for f in p {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let pos_len = bin.len();
        let nrm_off = bin.len();
        for n in &nrm {
            for f in n {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let nrm_len = bin.len() - nrm_off;
        let idx_off = bin.len();
        for idx in [0u16, 1, 2] {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        let idx_len = bin.len() - idx_off;

        // Node 0 (root): translation [10, 0, 0], rotation +90 deg around Z ([0, 0, 0.70710678, 0.70710678]), scale [2, 2, 2], children [1]
        // Node 1 (child): translation [0, 1, 0], mesh 0
        //   -> vertex (1,0,0) in local -> (1,1,0) in node0 local -> scaled (2,2,0) -> rotZ(+90) (-2,2,0) -> +[10,0,0] = (8, 2, 0)
        //   -> normal (1,0,0) rotated +90 deg around Z -> (0, 1, 0)
        // Node 2 (matrix node): explicit column-major matrix translating by [0, 5, 0] and scaling by 3 -> vertex (1,0,0) -> (3, 5, 0)
        // Node 3 (mirrored node): scale [-1, 1, 1], mesh 0 -> vertex (1,0,0) -> (-1,0,0), normal (1,0,0) -> (-1,0,0), winding flipped (0,2,1)
        let json = format!(
            concat!(
                "{{\"asset\":{{\"version\":\"2.0\"}},",
                "\"scene\":0,\"scenes\":[{{\"nodes\":[0,2,3]}}],",
                "\"nodes\":[",
                    "{{\"translation\":[10,0,0],\"rotation\":[0,0,0.70710678,0.70710678],\"scale\":[2,2,2],\"children\":[1]}},",
                    "{{\"translation\":[0,1,0],\"mesh\":0}},",
                    "{{\"matrix\":[3,0,0,0, 0,3,0,0, 0,0,3,0, 0,5,0,1],\"mesh\":0}},",
                    "{{\"scale\":[-1,1,1],\"mesh\":0}}",
                "],",
                "\"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1}},\"indices\":2}}]}}],",
                "\"buffers\":[{{\"byteLength\":{}}}],",
                "\"bufferViews\":[",
                    "{{\"buffer\":0,\"byteOffset\":0,\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}}",
                "],",
                "\"accessors\":[",
                    "{{\"bufferView\":0,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":1,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":2,\"componentType\":5123,\"count\":3,\"type\":\"SCALAR\"}}",
                "]}}"
            ),
            bin.len(),
            pos_len,
            nrm_off,
            nrm_len,
            idx_off,
            idx_len,
        );

        let glb = pack_glb_chunks(&json, &bin);
        let asset = GlbAsset::from_bytes_with_coords(&glb, CoordSystem::GltfYUp)
            .expect("multi-node hierarchy GLB should parse");
        assert_eq!(asset.positions.len(), 9);
        assert_eq!(asset.indices.len(), 9);

        // Node 1 (child of rotated/scaled/translated root): vertex 0 == (8, 2, 0), normal == (0, 1, 0)
        assert!((asset.positions[0][0] - 8.0).abs() < 1e-3, "got {:?}", asset.positions[0]);
        assert!((asset.positions[0][1] - 2.0).abs() < 1e-3, "got {:?}", asset.positions[0]);
        assert!((asset.normals[0][0] - 0.0).abs() < 1e-3, "got {:?}", asset.normals[0]);
        assert!((asset.normals[0][1] - 1.0).abs() < 1e-3, "got {:?}", asset.normals[0]);

        // Node 2 (explicit matrix): vertex 3 == (3, 5, 0)
        assert!((asset.positions[3][0] - 3.0).abs() < 1e-3, "got {:?}", asset.positions[3]);
        assert!((asset.positions[3][1] - 5.0).abs() < 1e-3, "got {:?}", asset.positions[3]);

        // Node 3 (mirrored scale [-1,1,1]): vertex 6 == (-1, 0, 0), normal == (-1, 0, 0), winding flipped (6, 8, 7)
        assert!((asset.positions[6][0] - (-1.0)).abs() < 1e-3, "got {:?}", asset.positions[6]);
        assert!((asset.normals[6][0] - (-1.0)).abs() < 1e-3, "got {:?}", asset.normals[6]);
        assert_eq!(&asset.indices[6..9], &[6, 8, 7]);
    }

    /// A VRChat dragon skeleton: (name, parent name).
    fn dragon(cats: bool) -> (Vec<String>, Vec<Option<u16>>) {
        let side = |s: &str, l: &str, cats_name: &str, blender: &str| -> String {
            if cats { cats_name.replace("{S}", if s == "L" { "Left" } else { "Right" }).replace("{s}", s) } else { blender.replace("{s}", s).replace("{S}", l) }
        };
        let mut b: Vec<(String, Option<String>)> = Vec::new();
        let mut add = |n: String, p: Option<String>| b.push((n, p));
        add("Hips".into(), None);
        add("Spine".into(), Some("Hips".into()));
        add("Chest".into(), Some("Spine".into()));
        let uc = if cats { "Upper Chest" } else { "UpperChest" };
        add(uc.into(), Some("Chest".into()));
        add("Neck".into(), Some(uc.into()));
        add("Head".into(), Some("Neck".into()));
        add("Jaw".into(), Some("Head".into()));
        add("Chest_Fluff".into(), Some(uc.into()));
        for s in ["L", "R"] {
            let n = |c: &str, bl: &str| side(s, s, c, bl);
            add(n("Ear_{s}", "Ear.{s}"), Some("Head".into()));
            add(n("{S} shoulder", "Shoulder.{s}"), Some(uc.into()));
            add(n("{S} arm", "UpperArm.{s}"), Some(n("{S} shoulder", "Shoulder.{s}")));
            add(n("{S} elbow", "LowerArm.{s}"), Some(n("{S} arm", "UpperArm.{s}")));
            add(n("{S} wrist", "Hand.{s}"), Some(n("{S} elbow", "LowerArm.{s}")));
            add(n("Index1_{s}", "Index1.{s}"), Some(n("{S} wrist", "Hand.{s}")));
            add(n("Wing_{s}", "Wing.{s}"), Some(uc.into()));
            add(n("Wing_{s}.001", "Wing.{s}.001"), Some(n("Wing_{s}", "Wing.{s}")));
            add(n("{S} leg", "UpperLeg.{s}"), Some("Hips".into()));
            add(n("{S} knee", "LowerLeg.{s}"), Some(n("{S} leg", "UpperLeg.{s}")));
            add(n("{S} knee digi", "LowerLeg_Digi.{s}"), Some(n("{S} knee", "LowerLeg.{s}")));
            add(n("{S} ankle", "Foot.{s}"), Some(n("{S} knee digi", "LowerLeg_Digi.{s}")));
            add(n("{S} toe", "Toes.{s}"), Some(n("{S} ankle", "Foot.{s}")));
            add(n("Breast_{s}", "Breast.{s}"), Some("Chest".into()));
            add(n("Butt_{s}", "Butt.{s}"), Some("Hips".into()));
            add(n("Butt_Jiggle_Collider_{s}", "Butt_Jiggle_Collider.{s}"), Some(n("Butt_{s}", "Butt.{s}")));
        }
        add("Tail".into(), Some("Hips".into()));
        add("Tail.001".into(), Some("Tail".into()));
        let names: Vec<String> = b.iter().map(|(n, _)| n.clone()).collect();
        let parents = b.iter().map(|(_, p)| p.as_ref().map(|p| names.iter().position(|n| n == p).unwrap() as u16)).collect();
        (names, parents)
    }

    #[test]
    fn dragon_rigs_map_humanoid_bones_and_extras_follow_parents() {
        for cats in [true, false] {
            let (names, parents) = dragon(cats);
            let jm = JointMap::build(&names, &parents, &[]);
            let at = |n: &str| names.iter().position(|x| x == n).unwrap_or_else(|| panic!("{n}"));
            let own = |n: &str| jm.own[at(n)];
            let fol = |n: &str| jm.follow[at(n)];
            let (leg, knee, digi, ankle, toe, sh, arm, el, wr, finger, wing, collider, breast) = if cats {
                ("Left leg", "Left knee", "Left knee digi", "Left ankle", "Left toe", "Left shoulder", "Left arm", "Left elbow", "Left wrist", "Index1_L", "Wing_L.001", "Butt_Jiggle_Collider_L", "Breast_L")
            } else {
                ("UpperLeg.L", "LowerLeg.L", "LowerLeg_Digi.L", "Foot.L", "Toes.L", "Shoulder.L", "UpperArm.L", "LowerArm.L", "Hand.L", "Index1.L", "Wing.L.001", "Butt_Jiggle_Collider.L", "Breast.L")
            };
            std::println!("{}", jm.report(&names));
            assert_eq!(own("Hips"), Some(bones::SKEL_PELVIS));
            assert_eq!(own(leg), Some(bones::SKEL_L_THIGH), "{leg}");
            assert_eq!(own(knee), Some(bones::SKEL_L_CALF), "{knee}");
            assert_eq!(own(digi), None, "{digi}");
            assert_eq!(fol(digi), Some(bones::SKEL_L_CALF));
            assert_eq!(own(ankle), Some(bones::SKEL_L_FOOT));
            assert_eq!(own(toe), Some(bones::SKEL_L_TOE0));
            assert_eq!(own(sh), Some(bones::SKEL_L_CLAVICLE));
            assert_eq!(own(arm), Some(bones::SKEL_L_UPPER_ARM));
            assert_eq!(own(el), Some(bones::SKEL_L_FOREARM));
            assert_eq!(own(wr), Some(bones::SKEL_L_HAND));
            assert_eq!(fol(finger), Some(bones::SKEL_L_HAND));
            assert_eq!(fol(wing), Some(bones::SKEL_SPINE3));
            assert_eq!(own(collider), None, "a collider is not an eyelid");
            assert_eq!(fol(collider), Some(bones::SKEL_PELVIS));
            assert_eq!(fol(breast), Some(bones::SKEL_SPINE2));
            assert_eq!(fol("Tail.001"), Some(bones::SKEL_PELVIS));
            assert_eq!(own("Jaw"), Some(bones::FACIAL_JAW));
            assert_eq!(fol("Chest_Fluff"), Some(bones::SKEL_SPINE3));
            // A skeleton without the jaw bone: the jaw follows the head.
            let f = jm.follow_where(|b| b != bones::FACIAL_JAW);
            assert_eq!(f[at("Jaw")], Some(bones::SKEL_HEAD));
        }
    }

    #[test]
    fn simplified_fits_the_budget_and_keeps_groups_apart() {
        // Two 60x60 grids skinned to different joints, touching at x = 1.
        let mut a = GlbAsset {
            positions: Vec::new(),
            normals: Vec::new(),
            tangents: Vec::new(),
            uvs: Vec::new(),
            colors: Vec::new(),
            joints: Vec::new(),
            weights: Vec::new(),
            indices: Vec::new(),
            triangle_materials: Vec::new(),
            joint_names: alloc::vec![String::from("a"), String::from("b")],
            joint_parents: alloc::vec![None, Some(0)],
            inverse_bind_matrices: alloc::vec![mat4_identity(); 2],
            materials: Vec::new(),
            coord_system: CoordSystem::GltfYUp,
        };
        let n = 60u32;
        for j in 0..2u16 {
            let base = a.positions.len() as u32;
            for y in 0..=n {
                for x in 0..=n {
                    a.positions.push([j as f32 + x as f32 / n as f32, y as f32 / n as f32, 0.0]);
                    a.uvs.push([x as f32 / n as f32 * 0.4, y as f32 / n as f32 * 0.4]);
                    a.joints.push([j, 0, 0, 0]);
                    a.weights.push([1.0, 0.0, 0.0, 0.0]);
                }
            }
            for y in 0..n {
                for x in 0..n {
                    let i = base + y * (n + 1) + x;
                    a.indices.extend_from_slice(&[i, i + 1, i + n + 1, i + 1, i + n + 2, i + n + 1]);
                }
            }
        }
        let tris = a.indices.len() / 3;
        let s = a.simplified(tris / 4, &[0, 1]);
        let st = s.indices.len() / 3;
        assert!(st <= tris / 4 && st > tris / 12, "{st} of {tris}");
        assert_eq!(s.positions.len(), s.joints.len());
        // No triangle mixes the two joints' vertices.
        for t in s.indices.chunks_exact(3) {
            let j: Vec<u16> = t.iter().map(|&v| s.joints[v as usize][0]).collect();
            assert!(j[0] == j[1] && j[1] == j[2]);
        }
    }

    #[test]
    fn blender_fbx_cm_armature_scale_and_rotation_bakes_to_metres() {
        // Blender FBX -> GLB export pattern: Armature has scale=[0.01,0.01,0.01] and
        // rotation=+90 deg around X (Z-up -> Y-up), mesh POSITION & IBM are in centimetres.
        // In local Z-up cm: Hips=(0,0,100), Head=(0,0,170), vertex at (10, 0, 170) ->
        // after +90 deg X rot & 0.01 scale:
        //   (x, y, z) -> (0.01*x, -0.01*z, 0.01*y) for +90 deg X? Check mat4_from_trs:
        //   q = [sin(45), 0, 0, cos(45)] = [0.7071068, 0, 0, 0.7071068]
        //   col0 = (1,0,0), col1 = (0,0,1), col2 = (0,-1,0) -> (x,y,z) -> (x, -z, y).
        // Use -90 deg X (q = [-0.7071068, 0, 0, 0.7071068]): (x,y,z) -> (x, z, -y) so +Z cm -> +Y m!
        let pos: [[f32; 3]; 3] = [[0.0, 0.0, 100.0], [10.0, 0.0, 170.0], [-10.0, 0.0, 170.0]];
        let nrm: [[f32; 3]; 3] = [[0.0, -1.0, 0.0]; 3]; // -Y local -> +Z world
        let jts: [[u16; 4]; 3] = [[0, 0, 0, 0], [1, 0, 0, 0], [1, 0, 0, 0]];
        let wts: [[f32; 4]; 3] = [[1.0, 0.0, 0.0, 0.0]; 3];
        let ibm0: [f32; 16] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, -100.0, 1.0];
        let ibm1: [f32; 16] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, -170.0, 1.0];

        let mut bin = Vec::new();
        fn push_f32s(bin: &mut Vec<u8>, xs: &[f32]) -> (usize, usize) {
            let off = bin.len();
            for &x in xs {
                bin.extend_from_slice(&x.to_le_bytes());
            }
            (off, bin.len() - off)
        }
        let (p_off, p_len) = push_f32s(&mut bin, &[
            pos[0][0], pos[0][1], pos[0][2],
            pos[1][0], pos[1][1], pos[1][2],
            pos[2][0], pos[2][1], pos[2][2],
        ]);
        let (n_off, n_len) = push_f32s(&mut bin, &[
            nrm[0][0], nrm[0][1], nrm[0][2],
            nrm[1][0], nrm[1][1], nrm[1][2],
            nrm[2][0], nrm[2][1], nrm[2][2],
        ]);
        let j_off = bin.len();
        for j in &jts {
            for &v in j {
                bin.extend_from_slice(&v.to_le_bytes());
            }
        }
        let j_len = bin.len() - j_off;
        let (w_off, w_len) = push_f32s(&mut bin, &[
            wts[0][0], wts[0][1], wts[0][2], wts[0][3],
            wts[1][0], wts[1][1], wts[1][2], wts[1][3],
            wts[2][0], wts[2][1], wts[2][2], wts[2][3],
        ]);
        let i_off = bin.len();
        for idx in [0u16, 1, 2, 0] {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        let i_len = 6usize;
        let ibm_off = bin.len();
        for f in ibm0.iter().chain(ibm1.iter()) {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let ibm_len = bin.len() - ibm_off;

        let json = format!(
            concat!(
                "{{\"asset\":{{\"version\":\"2.0\"}},\"scene\":0,\"scenes\":[{{\"nodes\":[0]}}],",
                "\"nodes\":[",
                    "{{\"name\":\"Armature\",\"rotation\":[-0.70710678,0,0,0.70710678],\"scale\":[0.01,0.01,0.01],\"children\":[1,3]}},",
                    "{{\"name\":\"Hips\",\"translation\":[0,0,100],\"children\":[2]}},",
                    "{{\"name\":\"Head\",\"translation\":[0,0,70]}},",
                    "{{\"name\":\"Body\",\"mesh\":0,\"skin\":0}}",
                "],",
                "\"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1,\"JOINTS_0\":2,\"WEIGHTS_0\":3}},\"indices\":4}}]}}],",
                "\"skins\":[{{\"joints\":[1,2],\"inverseBindMatrices\":5}}],",
                "\"buffers\":[{{\"byteLength\":{}}}],",
                "\"bufferViews\":[",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}}",
                "],",
                "\"accessors\":[",
                    "{{\"bufferView\":0,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":1,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":2,\"componentType\":5123,\"count\":3,\"type\":\"VEC4\"}},",
                    "{{\"bufferView\":3,\"componentType\":5126,\"count\":3,\"type\":\"VEC4\"}},",
                    "{{\"bufferView\":4,\"componentType\":5123,\"count\":3,\"type\":\"SCALAR\"}},",
                    "{{\"bufferView\":5,\"componentType\":5126,\"count\":2,\"type\":\"MAT4\"}}",
                "]}}"
            ),
            bin.len(), p_off, p_len, n_off, n_len, j_off, j_len, w_off, w_len, i_off, i_len, ibm_off, ibm_len
        );
        let glb = pack_glb_chunks(&json, &bin);
        let asset = GlbAsset::from_bytes_with_coords(&glb, CoordSystem::GltfYUp).expect("parse cm armature GLB");
        // Vertex 0: (0,0,100) cm Z-up -> (0, 1.0, 0) m Y-up.
        assert!((asset.positions[0][0] - 0.0).abs() < 1e-4, "{:?}", asset.positions[0]);
        assert!((asset.positions[0][1] - 1.0).abs() < 1e-4, "{:?}", asset.positions[0]);
        assert!((asset.positions[0][2] - 0.0).abs() < 1e-4, "{:?}", asset.positions[0]);
        // Vertex 1: (10,0,170) cm Z-up -> (0.1, 1.7, 0) m Y-up.
        assert!((asset.positions[1][0] - 0.1).abs() < 1e-4, "{:?}", asset.positions[1]);
        assert!((asset.positions[1][1] - 1.7).abs() < 1e-4, "{:?}", asset.positions[1]);
        // Normal (0,-1,0) local -> (0,0,1) world.
        assert!((asset.normals[0][2] - 1.0).abs() < 1e-3, "{:?}", asset.normals[0]);
        // Unified IBMs invert to world joint positions in metres (1.0m, 1.7m).
        let j0 = crate::bone_rig::affine_inverse(&asset.inverse_bind_matrices[0]);
        let j1 = crate::bone_rig::affine_inverse(&asset.inverse_bind_matrices[1]);
        assert!((j0[13] - 1.0).abs() < 1e-4, "hips y={}", j0[13]);
        assert!((j1[13] - 1.7).abs() < 1e-4, "head y={}", j1[13]);
    }

    #[test]
    fn multi_skin_and_parented_unskinned_mesh_remap_joints_cleanly() {
        // Skin 0: joints [node 0 (Hips), node 1 (Chest)]
        // Skin 1: joints [node 2 (Wing_L), node 1 (Chest)] (different order + extra joint!)
        // Mesh 2: unskinned Eyes parented directly under node 3 (Head, which is not in either skin)
        //   Wait: put Mesh 2 under node 1 (Chest) so it inherits unified joint 1!
        let mut bin = Vec::new();
        let pos: [f32; 9] = [0.0, 1.0, 0.0, 0.1, 1.0, 0.0, 0.0, 1.1, 0.0];
        let p_off = bin.len();
        for f in pos { bin.extend_from_slice(&f.to_le_bytes()); }
        let p_len = bin.len() - p_off;
        // JOINTS_0 = [0, 0, 0, 0] for both meshes: means Hips in skin 0, Wing_L in skin 1!
        let j_off = bin.len();
        for _ in 0..3 {
            for v in [0u16, 0, 0, 0] { bin.extend_from_slice(&v.to_le_bytes()); }
        }
        let j_len = bin.len() - j_off;
        let w_off = bin.len();
        for _ in 0..3 {
            for f in [1.0f32, 0.0, 0.0, 0.0] { bin.extend_from_slice(&f.to_le_bytes()); }
        }
        let w_len = bin.len() - w_off;
        let i_off = bin.len();
        for idx in [0u16, 1, 2, 0] { bin.extend_from_slice(&idx.to_le_bytes()); }
        let i_len = 6usize;

        let ibm_t = |x: f32, y: f32, z: f32| -> [f32; 16] {
            [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -x, -y, -z, 1.0]
        };
        let ibm0_off = bin.len();
        for f in ibm_t(0.0, 1.0, 0.0).iter().chain(ibm_t(0.0, 1.3, 0.0).iter()) {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let ibm0_len = bin.len() - ibm0_off;
        let ibm1_off = bin.len();
        for f in ibm_t(0.2, 1.4, -0.1).iter().chain(ibm_t(0.0, 1.3, 0.0).iter()) {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let ibm1_len = bin.len() - ibm1_off;

        let json = format!(
            concat!(
                "{{\"asset\":{{\"version\":\"2.0\"}},\"scene\":0,\"scenes\":[{{\"nodes\":[0,3,4]}}],",
                "\"nodes\":[",
                    "{{\"name\":\"Hips\",\"translation\":[0,1,0],\"children\":[1]}},",
                    "{{\"name\":\"Chest\",\"translation\":[0,0.3,0],\"children\":[2,5]}},",
                    "{{\"name\":\"Wing_L\",\"translation\":[0.2,0.1,-0.1]}},",
                    "{{\"name\":\"Body\",\"mesh\":0,\"skin\":0}},",
                    "{{\"name\":\"Wings\",\"mesh\":0,\"skin\":1}},",
                    "{{\"name\":\"Badge\",\"mesh\":1}}",
                "],",
                "\"meshes\":[",
                    "{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"JOINTS_0\":1,\"WEIGHTS_0\":2}},\"indices\":3}}]}},",
                    "{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0}},\"indices\":3}}]}}",
                "],",
                "\"skins\":[",
                    "{{\"joints\":[0,1],\"inverseBindMatrices\":4}},",
                    "{{\"joints\":[2,1],\"inverseBindMatrices\":5}}",
                "],",
                "\"buffers\":[{{\"byteLength\":{}}}],",
                "\"bufferViews\":[",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}}",
                "],",
                "\"accessors\":[",
                    "{{\"bufferView\":0,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":1,\"componentType\":5123,\"count\":3,\"type\":\"VEC4\"}},",
                    "{{\"bufferView\":2,\"componentType\":5126,\"count\":3,\"type\":\"VEC4\"}},",
                    "{{\"bufferView\":3,\"componentType\":5123,\"count\":3,\"type\":\"SCALAR\"}},",
                    "{{\"bufferView\":4,\"componentType\":5126,\"count\":2,\"type\":\"MAT4\"}},",
                    "{{\"bufferView\":5,\"componentType\":5126,\"count\":2,\"type\":\"MAT4\"}}",
                "]}}"
            ),
            bin.len(), p_off, p_len, j_off, j_len, w_off, w_len, i_off, i_len, ibm0_off, ibm0_len, ibm1_off, ibm1_len
        );
        let glb = pack_glb_chunks(&json, &bin);
        let asset = GlbAsset::from_bytes_with_coords(&glb, CoordSystem::GltfYUp).expect("parse multi-skin GLB");
        assert_eq!(asset.joint_names, ["Hips", "Chest", "Wing_L"]);
        assert_eq!(asset.joint_parents, [None, Some(0), Some(1)]);
        // 3 verts from Body (skin 0 -> Hips=0), 3 from Badge (under Chest=1), 3 from Wings (skin 1 local 0 -> Wing_L=2).
        // Traversal order of scene roots [0, 3, 4]: node 0 -> node 1 -> node 5 (Badge), then node 3 (Body), then node 4 (Wings).
        assert_eq!(asset.positions.len(), 9);
        assert_eq!(asset.joints[0][0], 1, "unskinned Badge under Chest follows Chest (1)");
        assert_eq!(asset.weights[0][0], 1.0);
        assert_eq!(asset.joints[3][0], 0, "Body skin 0 joint 0 maps to Hips (0)");
        assert_eq!(asset.joints[6][0], 2, "Wings skin 1 joint 0 remaps to Wing_L (2), not Hips (0)");
    }
}
