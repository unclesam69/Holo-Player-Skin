//! Pure `#![no_std]` 3D `.glb` / `.vrm` mesh loader, camera projector, and CPU software
//! rasterizer used by the built-in D3D12 fallback renderer when the host emulator (e.g.
//! `larpcity`) does not expose `viper_scene3d_register_glb` / `viper_scene3d_submit`.
//!
//! Platform-independent: compiles and runs unit tests directly on macOS/Linux/Windows hosts.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use viper::bone_rig::SegmentPiece;
use viper::glb::{CoordSystem, GlbAsset, GlbError};
use viper::scene3d::{AnimRig, Instance, SceneCamera, SHADOW_MESH_ID};

use super::tex_decode::{decode_image_rgba8, DecodedTexture};

/// Maximum triangles kept for real-time CPU rasterization before spatial voxel welding.
pub const MAX_RASTER_TRIS: usize = 48_000;
/// Maximum rasterized bounding-box width in pixels (supports up to 4K UHD without cropping).
pub const MAX_BBOX_W: u32 = 3840;
/// Maximum rasterized bounding-box height in pixels (supports up to 4K UHD without cropping).
pub const MAX_BBOX_H: u32 = 2160;
/// Maximum opaque horizontal spans extracted per frame (supports 4K complex silhouettes).
pub const MAX_SPANS_PER_FRAME: usize = 65_536;
/// Camera near clip plane distance in metres.
const NEAR_Z: f32 = 0.15;

// DXGI_FORMAT constants supported for direct upload-heap -> backbuffer CopyTextureRegion blits.
pub const DXGI_FORMAT_R16G16B16A16_FLOAT: u32 = 10;
pub const DXGI_FORMAT_R10G10B10A2_UNORM: u32 = 24;
pub const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
pub const DXGI_FORMAT_R8G8B8A8_UNORM_SRGB: u32 = 29;
pub const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 87;
pub const DXGI_FORMAT_B8G8R8A8_UNORM_SRGB: u32 = 91;

/// Which 3D overlay renderer backend is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RendererBackend {
    /// Host emulator exposes `viper_scene3d_register_glb` / `viper_scene3d_submit` (e.g. VIctory).
    HostScene3d,
    /// Host emulator lacks `viper_scene3d_*` (e.g. `larpcity`); use built-in D3D12 Present fallback.
    BuiltinD3d12Fallback,
}

/// Selects the host `scene3d` backend when available, otherwise the built-in D3D12 fallback.
#[inline]
pub const fn select_backend(host_scene3d_available: bool) -> RendererBackend {
    if host_scene3d_available {
        RendererBackend::HostScene3d
    } else {
        RendererBackend::BuiltinD3d12Fallback
    }
}

/// Returns `true` if `name` has a `.glb` or `.vrm` extension (case-insensitive).
#[inline]
pub fn has_external_mesh_extension(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 4 {
        return false;
    }
    let tail = &bytes[bytes.len() - 4..];
    tail.eq_ignore_ascii_case(b".glb") || tail.eq_ignore_ascii_case(b".vrm")
}

// -------------------------------------------------------------------------------------------------
// Pure no_std scalar math helpers
// -------------------------------------------------------------------------------------------------

#[inline]
pub fn sqrt_f32(x: f32) -> f32 {
    viper::glb::sqrt_f32(x)
}

#[inline]
pub fn floor_f32(x: f32) -> f32 {
    let i = x as i32 as f32;
    if x < i { i - 1.0 } else { i }
}

#[inline]
pub fn ceil_f32(x: f32) -> f32 {
    let i = x as i32 as f32;
    if x > i { i + 1.0 } else { i }
}

#[inline]
pub fn sin_f32(mut x: f32) -> f32 {
    const PI: f32 = core::f32::consts::PI;
    const TWO_PI: f32 = core::f32::consts::TAU;
    const HALF_PI: f32 = core::f32::consts::FRAC_PI_2;
    // Range-reduce to [-PI, PI]
    let k = floor_f32((x + PI) / TWO_PI);
    x -= k * TWO_PI;
    // Fold into [-PI/2, PI/2]
    if x > HALF_PI {
        x = PI - x;
    } else if x < -HALF_PI {
        x = -PI - x;
    }
    let x2 = x * x;
    x * (1.0 + x2 * (-1.666_666_6e-1 + x2 * (8.333_333e-3 + x2 * (-1.984_127e-4 + x2 * 2.755_731_9e-6))))
}

#[inline]
pub fn cos_f32(x: f32) -> f32 {
    sin_f32(x + core::f32::consts::FRAC_PI_2)
}

#[inline]
pub fn tan_f32(x: f32) -> f32 {
    let c = cos_f32(x);
    if c.abs() < 1e-6 {
        if c < 0.0 { -1e6 } else { 1e6 }
    } else {
        sin_f32(x) / c
    }
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len2 = dot3(v, v);
    if len2 > 1e-12 {
        let inv = 1.0 / sqrt_f32(len2);
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        [0.0, 0.0, 1.0]
    }
}

// -------------------------------------------------------------------------------------------------
// Parsed & normalized GLB / VRM mesh ready for software rasterization
// -------------------------------------------------------------------------------------------------

/// Per-material shading parameters for [`RasterMesh`].
#[derive(Clone, Copy, Debug)]
pub struct RasterMaterial {
    pub base_color_factor: [f32; 4],
    pub texture_idx: Option<u16>,
}

/// Normalized, software-rasterizer-ready 3D mesh parsed from a `.glb` or `.vrm` container.
///
/// Coordinates are glTF Y-up (`+Y` up, `+Z` forward, `-X` right), grounded at `y = 0` and
/// horizontally centered at `x = 0, z = 0`.
#[derive(Clone, Debug)]
pub struct RasterMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub colors: Vec<[u8; 3]>,
    pub indices: Vec<u32>,
    /// Per-triangle index into [`Self::materials`] (`u16::MAX` = default untextured material).
    pub tri_materials: Vec<u16>,
    pub materials: Vec<RasterMaterial>,
    /// Decoded base colour textures (shared by every rig segment of the same model).
    pub textures: Arc<Vec<DecodedTexture>>,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    #[allow(dead_code)]
    pub orig_verts: usize,
    #[allow(dead_code)]
    pub orig_tris: usize,
}

impl RasterMesh {
    /// Parses a binary `.glb` or `.vrm` buffer (glTF 2.0 JSON + BIN chunks), grounds & centers
    /// the geometry, decodes embedded PNG/JPEG `baseColorTexture`s, and performs UV-preserving
    /// watertight voxel welding if the mesh exceeds [`MAX_RASTER_TRIS`].
    pub fn from_glb_bytes(bytes: &[u8]) -> Result<Self, GlbError> {
        let asset = GlbAsset::from_bytes_with_coords(bytes, CoordSystem::GltfYUp)?;
        Self::from_glb_asset(&asset)
    }

    pub fn from_glb_asset(asset: &GlbAsset) -> Result<Self, GlbError> {
        if asset.positions.is_empty() || asset.indices.len() < 3 {
            return Err(GlbError::EmptyMesh);
        }

        let orig_verts = asset.positions.len();
        let orig_tris = asset.indices.len() / 3;

        // 1. Compute raw AABB.
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for &p in &asset.positions {
            if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
                continue;
            }
            for k in 0..3 {
                if p[k] < min[k] {
                    min[k] = p[k];
                }
                if p[k] > max[k] {
                    max[k] = p[k];
                }
            }
        }
        if !min[0].is_finite() || !max[0].is_finite() {
            return Err(GlbError::EmptyMesh);
        }

        // 2. Ground feet at y = 0, center horizontally at (0, 0), and auto-normalize extreme scales
        //    (e.g. centimetre- or millimetre-exported models).
        let cx = 0.5 * (min[0] + max[0]);
        let min_y = min[1];
        let cz = 0.5 * (min[2] + max[2]);
        let height = (max[1] - min[1]).max(0.0);
        let auto_scale = if height > 1e-4 && (height > 8.0 || height < 0.25) {
            1.75 / height
        } else {
            1.0
        };

        let mut positions = Vec::with_capacity(orig_verts);
        let mut norm_min = [f32::INFINITY; 3];
        let mut norm_max = [f32::NEG_INFINITY; 3];
        for &p in &asset.positions {
            let np = if p[0].is_finite() && p[1].is_finite() && p[2].is_finite() {
                [
                    (p[0] - cx) * auto_scale,
                    (p[1] - min_y) * auto_scale,
                    (p[2] - cz) * auto_scale,
                ]
            } else {
                [0.0, 0.0, 0.0]
            };
            for k in 0..3 {
                if np[k] < norm_min[k] {
                    norm_min[k] = np[k];
                }
                if np[k] > norm_max[k] {
                    norm_max[k] = np[k];
                }
            }
            positions.push(np);
        }

        // 3. Normals (ensure unit length, matching positions.len()).
        let mut normals = Vec::with_capacity(orig_verts);
        for i in 0..orig_verts {
            let n = asset.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
            normals.push(normalize3(n));
        }

        // 4. UVs (TEXCOORD_0).
        let mut uvs = Vec::with_capacity(orig_verts);
        for i in 0..orig_verts {
            let uv = asset.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
            let u = if uv[0].is_finite() { uv[0] } else { 0.0 };
            let v = if uv[1].is_finite() { uv[1] } else { 0.0 };
            uvs.push([u, v]);
        }

        // 5. Decode embedded baseColorTexture images per material (deduplicating identical byte slices).
        let mut textures: Vec<DecodedTexture> = Vec::new();
        let mut seen_images: Vec<(&[u8], u16)> = Vec::new();
        let mut materials: Vec<RasterMaterial> = Vec::with_capacity(asset.materials.len());
        for mat in &asset.materials {
            let mut texture_idx = None;
            if let Some(ref img) = mat.base_color_image {
                let raw = img.bytes.as_slice();
                if let Some(&(_, existing_idx)) = seen_images.iter().find(|&&(prev, _)| prev == raw) {
                    texture_idx = Some(existing_idx);
                } else if let Some(decoded) = decode_image_rgba8(raw) {
                    if let Ok(idx) = u16::try_from(textures.len()) {
                        textures.push(decoded);
                        seen_images.push((raw, idx));
                        texture_idx = Some(idx);
                    }
                }
            }
            materials.push(RasterMaterial {
                base_color_factor: mat.base_color_factor,
                texture_idx,
            });
        }

        // 6. Per-vertex COLOR_0 (multiplied in the rasterizer with per-triangle material baseColorFactor
        //    and sampled baseColorTexture).
        let mut colors = Vec::with_capacity(orig_verts);
        for i in 0..orig_verts {
            let c = asset.colors.get(i).copied().unwrap_or([255, 255, 255, 255]);
            colors.push([c[0], c[1], c[2]]);
        }

        // 7. Filter valid triangle indices and keep per-triangle material IDs in lockstep.
        let mut indices = Vec::with_capacity(orig_tris * 3);
        let mut tri_materials = Vec::with_capacity(orig_tris);
        let vlen = positions.len() as u32;
        let fallback_mat: u16 = if materials.is_empty() { u16::MAX } else { 0 };
        for (t_idx, tri) in asset.indices.chunks_exact(3).enumerate() {
            let (a, b, c) = (tri[0], tri[1], tri[2]);
            if a < vlen && b < vlen && c < vlen && a != b && b != c && a != c {
                indices.push(a);
                indices.push(b);
                indices.push(c);
                let mat_id = asset
                    .triangle_materials
                    .get(t_idx)
                    .copied()
                    .unwrap_or(fallback_mat);
                tri_materials.push(mat_id);
            }
        }
        if indices.len() < 3 {
            return Err(GlbError::EmptyMesh);
        }

        let mut mesh = Self {
            positions,
            normals,
            uvs,
            colors,
            indices,
            tri_materials,
            materials,
            textures: Arc::new(textures),
            bounds_min: norm_min,
            bounds_max: norm_max,
            orig_verts,
            orig_tris,
        };

        // 8. Watertight voxel vertex welding if the mesh has too many triangles for 60 FPS CPU draw.
        if mesh.indices.len() / 3 > MAX_RASTER_TRIS {
            mesh.decimate_voxel(MAX_RASTER_TRIS);
        }

        Ok(mesh)
    }

    /// One rig segment of `asset` (its [`SegmentPiece`]: positions already relative to the
    /// segment's bone pivot, so nothing is grounded, centered or rescaled), with the materials and
    /// decoded textures of `whole` (the same file registered as one mesh), shared, not copied.
    pub fn from_segment(asset: &GlbAsset, piece: &SegmentPiece, whole: &RasterMesh) -> Result<Self, GlbError> {
        if piece.positions.is_empty() || piece.indices.len() < 3 {
            return Err(GlbError::EmptyMesh);
        }
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for p in &piece.positions {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        let at = |i: u32| i as usize;
        let fallback_mat: u16 = if whole.materials.is_empty() { u16::MAX } else { 0 };
        Ok(Self {
            positions: piece.positions.clone(),
            normals: piece.verts.iter().map(|&v| normalize3(asset.normals.get(at(v)).copied().unwrap_or([0.0, 1.0, 0.0]))).collect(),
            uvs: piece
                .verts
                .iter()
                .map(|&v| {
                    let uv = asset.uvs.get(at(v)).copied().unwrap_or([0.0, 0.0]);
                    [if uv[0].is_finite() { uv[0] } else { 0.0 }, if uv[1].is_finite() { uv[1] } else { 0.0 }]
                })
                .collect(),
            colors: piece
                .verts
                .iter()
                .map(|&v| {
                    let c = asset.colors.get(at(v)).copied().unwrap_or([255; 4]);
                    [c[0], c[1], c[2]]
                })
                .collect(),
            indices: piece.indices.clone(),
            tri_materials: piece
                .src_tris
                .iter()
                .map(|&t| asset.triangle_materials.get(at(t)).copied().unwrap_or(fallback_mat))
                .collect(),
            materials: whole.materials.clone(),
            textures: whole.textures.clone(),
            bounds_min: lo,
            bounds_max: hi,
            orig_verts: piece.verts.len(),
            orig_tris: piece.indices.len() / 3,
        })
    }

    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// Spatial voxel clustering: merges vertices inside each 3D grid cell and drops degenerate
    /// triangles, preserving silhouette detail, UV seams, material boundaries, and opposite-facing
    /// thin geometry (via normal-octant bucketing).
    fn decimate_voxel(&mut self, target_tris: usize) {
        let has_textures = !self.textures.is_empty();
        let mut grid_res: f32 = 192.0;
        let mut uv_res: f32 = 32.0;

        for _ in 0..6 {
            if self.indices.len() / 3 <= target_tris {
                break;
            }
            let extent = [
                (self.bounds_max[0] - self.bounds_min[0]).max(1e-4),
                (self.bounds_max[1] - self.bounds_min[1]).max(1e-4),
                (self.bounds_max[2] - self.bounds_min[2]).max(1e-4),
            ];
            let max_ext = extent[0].max(extent[1]).max(extent[2]);
            let inv_cell = grid_res / max_ext;

            // Assign each vertex a primary material ID so vertices from different materials never weld.
            let mut vert_mat = vec![u16::MAX; self.positions.len()];
            for (t_idx, tri) in self.indices.chunks_exact(3).enumerate() {
                let m = self.tri_materials.get(t_idx).copied().unwrap_or(u16::MAX);
                for &vi in tri {
                    let slot = &mut vert_mat[vi as usize];
                    if *slot == u16::MAX {
                        *slot = m;
                    }
                }
            }

            // Key: (cell_x, cell_y, cell_z, uv_u, uv_v, mat_id, normal_octant)
            let mut cell_map: BTreeMap<(i32, i32, i32, i16, i16, u16, u8), u32> = BTreeMap::new();
            let mut remap = vec![0u32; self.positions.len()];
            let mut acc_pos: Vec<[f32; 3]> = Vec::new();
            let mut acc_nrm: Vec<[f32; 3]> = Vec::new();
            let mut acc_uv: Vec<[f32; 2]> = Vec::new();
            let mut acc_col: Vec<[f32; 3]> = Vec::new();
            let mut acc_cnt: Vec<u32> = Vec::new();

            for i in 0..self.positions.len() {
                let p = self.positions[i];
                let n = self.normals[i];
                let uv = self.uvs[i];
                let (uv_u, uv_v) = if has_textures {
                    let u_wrap = uv[0] - floor_f32(uv[0]);
                    let v_wrap = uv[1] - floor_f32(uv[1]);
                    (
                        floor_f32(u_wrap * uv_res).clamp(-32768.0, 32767.0) as i16,
                        floor_f32(v_wrap * uv_res).clamp(-32768.0, 32767.0) as i16,
                    )
                } else {
                    (0, 0)
                };
                let nrm_octant = ((n[0] >= 0.0) as u8)
                    | (((n[1] >= 0.0) as u8) << 1)
                    | (((n[2] >= 0.0) as u8) << 2);
                let key = (
                    floor_f32((p[0] - self.bounds_min[0]) * inv_cell) as i32,
                    floor_f32((p[1] - self.bounds_min[1]) * inv_cell) as i32,
                    floor_f32((p[2] - self.bounds_min[2]) * inv_cell) as i32,
                    uv_u,
                    uv_v,
                    vert_mat[i],
                    nrm_octant,
                );
                let new_idx = if let Some(&idx) = cell_map.get(&key) {
                    idx
                } else {
                    let idx = acc_pos.len() as u32;
                    cell_map.insert(key, idx);
                    acc_pos.push([0.0; 3]);
                    acc_nrm.push([0.0; 3]);
                    acc_uv.push(uv);
                    acc_col.push([0.0; 3]);
                    acc_cnt.push(0);
                    idx
                };
                remap[i] = new_idx;
                let u = new_idx as usize;
                let c = self.colors[i];
                acc_pos[u][0] += p[0];
                acc_pos[u][1] += p[1];
                acc_pos[u][2] += p[2];
                acc_nrm[u][0] += n[0];
                acc_nrm[u][1] += n[1];
                acc_nrm[u][2] += n[2];
                acc_col[u][0] += c[0] as f32;
                acc_col[u][1] += c[1] as f32;
                acc_col[u][2] += c[2] as f32;
                acc_cnt[u] += 1;
            }

            let mut new_indices = Vec::with_capacity(self.indices.len());
            let mut new_tri_mats = Vec::with_capacity(self.tri_materials.len());
            for (t_idx, tri) in self.indices.chunks_exact(3).enumerate() {
                let a = remap[tri[0] as usize];
                let b = remap[tri[1] as usize];
                let c = remap[tri[2] as usize];
                if a != b && b != c && a != c {
                    new_indices.push(a);
                    new_indices.push(b);
                    new_indices.push(c);
                    new_tri_mats.push(self.tri_materials.get(t_idx).copied().unwrap_or(u16::MAX));
                }
            }
            if new_indices.len() < 3 {
                break;
            }

            let new_len = acc_pos.len();
            let mut new_pos = Vec::with_capacity(new_len);
            let mut new_nrm = Vec::with_capacity(new_len);
            let mut new_col = Vec::with_capacity(new_len);
            for u in 0..new_len {
                let inv = 1.0 / (acc_cnt[u].max(1) as f32);
                new_pos.push([acc_pos[u][0] * inv, acc_pos[u][1] * inv, acc_pos[u][2] * inv]);
                new_nrm.push(normalize3(acc_nrm[u]));
                new_col.push([
                    (acc_col[u][0] * inv).clamp(0.0, 255.0) as u8,
                    (acc_col[u][1] * inv).clamp(0.0, 255.0) as u8,
                    (acc_col[u][2] * inv).clamp(0.0, 255.0) as u8,
                ]);
            }

            self.positions = new_pos;
            self.normals = new_nrm;
            self.uvs = acc_uv;
            self.colors = new_col;
            self.indices = new_indices;
            self.tri_materials = new_tri_mats;
            grid_res = (grid_res * 0.78).max(48.0);
            uv_res = (uv_res * 0.75).max(8.0);
        }
    }
}

// -------------------------------------------------------------------------------------------------
// Camera world-to-screen projection
// -------------------------------------------------------------------------------------------------

/// Projects a GTA Z-up world point into screen coordinates `[sx, sy, view_depth]`.
/// Returns `None` if the point is behind or on the near clip plane (`depth <= 0.15m`).
#[inline]
pub fn project_world_to_screen(
    cam: &SceneCamera,
    world: [f32; 3],
    screen_w: u32,
    screen_h: u32,
) -> Option<[f32; 3]> {
    if screen_w == 0 || screen_h == 0 {
        return None;
    }
    let rel = [
        world[0] - cam.pos[0],
        world[1] - cam.pos[1],
        world[2] - cam.pos[2],
    ];
    let cz = dot3(rel, cam.forward);
    if cz <= 0.15 {
        return None;
    }
    let cx = dot3(rel, cam.right);
    let cy = dot3(rel, cam.up);

    let fov_deg = if cam.fov_deg.is_finite() && cam.fov_deg > 5.0 && cam.fov_deg < 160.0 {
        cam.fov_deg
    } else {
        50.0
    };
    let half_fov_rad = fov_deg * (core::f32::consts::PI / 360.0);
    let tan_half_fov = tan_f32(half_fov_rad);
    let aspect = (screen_w as f32) / (screen_h as f32);

    let ndc_x = cx / (cz * tan_half_fov * aspect);
    let ndc_y = cy / (cz * tan_half_fov);

    let sx = (ndc_x * 0.5 + 0.5) * (screen_w as f32);
    let sy = (0.5 - ndc_y * 0.5) * (screen_h as f32);
    Some([sx, sy, cz])
}

/// Transforms a glTF Y-up local vertex position into GTA Z-up world space for `inst`.
///
/// Mapping: glTF `+Z` (front) -> `inst.forward`, glTF `+Y` (up) -> `inst.up`,
/// glTF `+X` (character's left) -> `-inst.right` (proper determinant +1 rotation).
#[inline]
pub fn instance_local_to_world(inst: &Instance, local: [f32; 3]) -> [f32; 3] {
    let s = inst.scale;
    let rx = -local[0] * s;
    let fy = local[2] * s;
    let uz = local[1] * s;
    [
        inst.pos[0] + inst.right[0] * rx + inst.forward[0] * fy + inst.up[0] * uz,
        inst.pos[1] + inst.right[1] * rx + inst.forward[1] * fy + inst.up[1] * uz,
        inst.pos[2] + inst.right[2] * rx + inst.forward[2] * fy + inst.up[2] * uz,
    ]
}

#[inline]
fn instance_normal_to_world(inst: &Instance, n: [f32; 3]) -> [f32; 3] {
    let rx = -n[0];
    let fy = n[2];
    let uz = n[1];
    normalize3([
        inst.right[0] * rx + inst.forward[0] * fy + inst.up[0] * uz,
        inst.right[1] * rx + inst.forward[1] * fy + inst.up[1] * uz,
        inst.right[2] * rx + inst.forward[2] * fy + inst.up[2] * uz,
    ])
}

// -------------------------------------------------------------------------------------------------
// Software triangle rasterizer with Z-buffer & time-of-day Gouraud lighting
// -------------------------------------------------------------------------------------------------

/// Cropped screen-space region produced by [`Rasterizer::render_scene`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RasterRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Reusable software rasterizer state (avoids per-frame heap churn).
#[derive(Default)]
pub struct Rasterizer {
    pub pixels: Vec<[u8; 4]>,
    pub depth: Vec<f32>,
    /// Camera-space coordinates `[cx, cy, cz]` for every vertex (used for near-plane clipping).
    cam_pos: Vec<[f32; 3]>,
    /// Projected screen coordinates `[sx, sy, cz, inv_cz]`.
    proj_pos: Vec<[f32; 4]>,
    proj_valid: Vec<bool>,
    /// Per-vertex `vertex_color * lighting` multiplier (float RGB, typically `0.0..=1.5`).
    lit_rgb: Vec<[f32; 3]>,
}

/// Camera-space vertex used during Sutherland-Hodgman near-plane clipping.
#[derive(Clone, Copy)]
struct ClipVert {
    cam: [f32; 3],
    uv: [f32; 2],
    lit: [f32; 3],
}

/// Clips a camera-space triangle against `cz >= NEAR_Z`, writing `0`, `3`, or `4` polygon vertices
/// into `out` and returning the vertex count.
#[inline]
fn clip_triangle_near(tri: [ClipVert; 3], out: &mut [ClipVert; 4]) -> usize {
    let mut count = 0usize;
    let mut prev = tri[2];
    let mut prev_in = prev.cam[2] >= NEAR_Z;

    for cur in tri {
        let cur_in = cur.cam[2] >= NEAR_Z;
        if cur_in != prev_in {
            let dz = cur.cam[2] - prev.cam[2];
            let t = if dz.abs() > 1e-6 {
                ((NEAR_Z - prev.cam[2]) / dz).clamp(0.0, 1.0)
            } else {
                0.0
            };
            if count < 4 {
                out[count] = ClipVert {
                    cam: [
                        prev.cam[0] + (cur.cam[0] - prev.cam[0]) * t,
                        prev.cam[1] + (cur.cam[1] - prev.cam[1]) * t,
                        NEAR_Z,
                    ],
                    uv: [
                        prev.uv[0] + (cur.uv[0] - prev.uv[0]) * t,
                        prev.uv[1] + (cur.uv[1] - prev.uv[1]) * t,
                    ],
                    lit: [
                        prev.lit[0] + (cur.lit[0] - prev.lit[0]) * t,
                        prev.lit[1] + (cur.lit[1] - prev.lit[1]) * t,
                        prev.lit[2] + (cur.lit[2] - prev.lit[2]) * t,
                    ],
                };
                count += 1;
            }
        }
        if cur_in && count < 4 {
            out[count] = cur;
            count += 1;
        }
        prev = cur;
        prev_in = cur_in;
    }
    count
}

impl Rasterizer {
    pub const fn new() -> Self {
        Self {
            pixels: Vec::new(),
            depth: Vec::new(),
            cam_pos: Vec::new(),
            proj_pos: Vec::new(),
            proj_valid: Vec::new(),
            lit_rgb: Vec::new(),
        }
    }

    /// Renders all visible `instances` into a tightly cropped screen-space RGBA + depth buffer.
    /// Returns `None` if no geometry is visible on screen.
    pub fn render_scene(
        &mut self,
        meshes: &[Option<RasterMesh>],
        cam: &SceneCamera,
        instances: &[Instance],
        screen_w: u32,
        screen_h: u32,
    ) -> Option<RasterRegion> {
        if screen_w == 0 || screen_h == 0 || instances.is_empty() {
            return None;
        }

        // 1. Compute tight screen-space bounding box of all visible instances via their 8 AABB corners.
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut any_visible = false;

        for inst in instances {
            if inst.mesh_id == SHADOW_MESH_ID {
                continue;
            }
            let Some(Some(mesh)) = meshes.get(inst.mesh_id as usize) else {
                continue;
            };
            let bmin = mesh.bounds_min;
            let bmax = mesh.bounds_max;
            let mut behind = 0u32;
            for mask in 0..8u32 {
                let corner = [
                    if (mask & 1) == 0 { bmin[0] } else { bmax[0] },
                    if (mask & 2) == 0 { bmin[1] } else { bmax[1] },
                    if (mask & 4) == 0 { bmin[2] } else { bmax[2] },
                ];
                let wpos = instance_local_to_world(inst, corner);
                if let Some([sx, sy, _]) = project_world_to_screen(cam, wpos, screen_w, screen_h) {
                    if sx < min_x { min_x = sx; }
                    if sy < min_y { min_y = sy; }
                    if sx > max_x { max_x = sx; }
                    if sy > max_y { max_y = sy; }
                    any_visible = true;
                } else {
                    behind += 1;
                }
            }
            // If the instance straddles the near plane, expand bbox generously so clipped parts still render.
            if behind > 0 && behind < 8 {
                min_x = 0.0;
                min_y = 0.0;
                max_x = screen_w as f32;
                max_y = screen_h as f32;
                any_visible = true;
            }
        }

        if !any_visible {
            return None;
        }

        // Add small margin (8px) for procedural animation bounce/sway.
        let x0 = (floor_f32(min_x) - 8.0).max(0.0) as u32;
        let y0 = (floor_f32(min_y) - 8.0).max(0.0) as u32;
        let x1 = (ceil_f32(max_x) + 8.0).min(screen_w as f32).max(0.0) as u32;
        let y1 = (ceil_f32(max_y) + 8.0).min(screen_h as f32).max(0.0) as u32;
        if x1 <= x0 || y1 <= y0 {
            return None;
        }

        // Clamp to MAX_BBOX_W x MAX_BBOX_H centered on the projected region.
        let mut bx = x0;
        let mut by = y0;
        let mut bw = x1 - x0;
        let mut bh = y1 - y0;
        if bw > MAX_BBOX_W {
            bx += (bw - MAX_BBOX_W) / 2;
            bw = MAX_BBOX_W;
        }
        if bh > MAX_BBOX_H {
            by += (bh - MAX_BBOX_H) / 2;
            bh = MAX_BBOX_H;
        }

        let total = (bw as usize) * (bh as usize);
        self.pixels.clear();
        self.pixels.resize(total, [0, 0, 0, 0]);
        self.depth.clear();
        self.depth.resize(total, f32::INFINITY);

        // 2. Time-of-day sun direction & hemisphere colors.
        let (sun_dir, sun_col, sky_amb, gnd_amb) = lighting_for_time(cam.time_hr);

        // Precompute projection constants once per frame.
        let fov_deg = if cam.fov_deg.is_finite() && cam.fov_deg > 5.0 && cam.fov_deg < 160.0 {
            cam.fov_deg
        } else {
            50.0
        };
        let tan_half_fov = tan_f32(fov_deg * (core::f32::consts::PI / 360.0));
        let aspect = (screen_w as f32) / (screen_h as f32);
        let inv_tx = 1.0 / (tan_half_fov * aspect);
        let inv_ty = 1.0 / tan_half_fov;
        let half_sw = 0.5 * (screen_w as f32);
        let half_sh = 0.5 * (screen_h as f32);
        let bx_f = bx as f32;
        let by_f = by as f32;

        let mut drew_any = false;

        // 3. Transform, shade, and rasterize each instance.
        for inst in instances {
            if inst.mesh_id == SHADOW_MESH_ID {
                continue;
            }
            let Some(Some(mesh)) = meshes.get(inst.mesh_id as usize) else {
                continue;
            };
            let vcount = mesh.positions.len();
            self.cam_pos.clear();
            self.cam_pos.resize(vcount, [0.0; 3]);
            self.proj_pos.clear();
            self.proj_pos.resize(vcount, [0.0; 4]);
            self.proj_valid.clear();
            self.proj_valid.resize(vcount, false);
            self.lit_rgb.clear();
            self.lit_rgb.resize(vcount, [0.0; 3]);

            // Optional lightweight procedural walk bob/sway for animated ped/quadruped rigs.
            let rig_id = ((inst.flags >> 8) & 0xFF) as u8;
            let amp = ((inst.flags & 0xFF) as f32) * 0.01;
            let (bob_y, sway_x) = if amp > 0.02
                && (rig_id == AnimRig::Humanoid6Bone as u8 || rig_id == AnimRig::QuadrupedGallop as u8)
            {
                let s = sin_f32(inst.anim_phase);
                let b = sin_f32(inst.anim_phase * 2.0).abs();
                (b * 0.045 * amp, s * 0.03 * amp)
            } else {
                (0.0, 0.0)
            };

            let h_inv = 1.0 / (mesh.bounds_max[1] - mesh.bounds_min[1]).max(0.2);

            for i in 0..vcount {
                let mut lp = mesh.positions[i];
                if bob_y != 0.0 || sway_x != 0.0 {
                    let h_frac = (lp[1] * h_inv).clamp(0.0, 1.0);
                    lp[1] += bob_y * h_frac;
                    lp[0] += sway_x * h_frac;
                }
                let wp = instance_local_to_world(inst, lp);
                let rel = [wp[0] - cam.pos[0], wp[1] - cam.pos[1], wp[2] - cam.pos[2]];
                let cx = dot3(rel, cam.right);
                let cy = dot3(rel, cam.up);
                let cz = dot3(rel, cam.forward);
                self.cam_pos[i] = [cx, cy, cz];

                // Double-sided Gouraud lighting (computed even for vertices behind NEAR_Z so
                // near-plane clipped triangles interpolate valid lighting across clipped edges).
                let mut wn = instance_normal_to_world(inst, mesh.normals[i]);
                let to_cam = normalize3([-rel[0], -rel[1], -rel[2]]);
                let mut ndotv = dot3(wn, to_cam);
                if ndotv < 0.0 {
                    wn = [-wn[0], -wn[1], -wn[2]];
                    ndotv = -ndotv;
                }
                let ndotl = dot3(wn, sun_dir).max(0.0);
                let hemi = (wn[2] * 0.5 + 0.5).clamp(0.0, 1.0);
                let rim = (1.0 - ndotv).clamp(0.0, 1.0);
                let rim_term = rim * rim * 0.18;

                let base = mesh.colors[i];
                let br = (base[0] as f32) * (1.0 / 255.0);
                let bg = (base[1] as f32) * (1.0 / 255.0);
                let bb = (base[2] as f32) * (1.0 / 255.0);

                let lr = (sky_amb[0] * hemi + gnd_amb[0] * (1.0 - hemi)) + sun_col[0] * ndotl + rim_term;
                let lg = (sky_amb[1] * hemi + gnd_amb[1] * (1.0 - hemi)) + sun_col[1] * ndotl + rim_term;
                let lb = (sky_amb[2] * hemi + gnd_amb[2] * (1.0 - hemi)) + sun_col[2] * ndotl + rim_term;

                self.lit_rgb[i] = [br * lr, bg * lg, bb * lb];

                if cz >= NEAR_Z {
                    let inv_cz = 1.0 / cz;
                    let sx = (cx * inv_cz * inv_tx + 1.0) * half_sw - bx_f;
                    let sy = (1.0 - cy * inv_cz * inv_ty) * half_sh - by_f;
                    self.proj_pos[i] = [sx, sy, cz, inv_cz];
                    self.proj_valid[i] = true;
                }
            }

            let bw_i = bw as i32;
            let bh_i = bh as i32;
            let bw_u = bw as usize;

            let project_cam = |c: [f32; 3]| -> [f32; 4] {
                let cz = c[2].max(NEAR_Z);
                let inv_cz = 1.0 / cz;
                let sx = (c[0] * inv_cz * inv_tx + 1.0) * half_sw - bx_f;
                let sy = (1.0 - c[1] * inv_cz * inv_ty) * half_sh - by_f;
                [sx, sy, cz, inv_cz]
            };

            let mut clip_buf = [ClipVert {
                cam: [0.0; 3],
                uv: [0.0; 2],
                lit: [0.0; 3],
            }; 4];

            for (t_idx, tri) in mesh.indices.chunks_exact(3).enumerate() {
                let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                let v0_in = self.proj_valid[i0];
                let v1_in = self.proj_valid[i1];
                let v2_in = self.proj_valid[i2];
                if !v0_in && !v1_in && !v2_in {
                    continue;
                }

                let mat_idx = mesh.tri_materials.get(t_idx).copied().unwrap_or(u16::MAX);
                let mat = if mat_idx != u16::MAX {
                    mesh.materials.get(mat_idx as usize)
                } else {
                    None
                };
                let factor = mat
                    .map(|m| m.base_color_factor)
                    .unwrap_or(if mesh.materials.is_empty() {
                        [0.85, 0.85, 0.88, 1.0]
                    } else {
                        [1.0, 1.0, 1.0, 1.0]
                    });
                let tex = mat
                    .and_then(|m| m.texture_idx)
                    .and_then(|ti| mesh.textures.get(ti as usize));

                // Fast path: all 3 vertices in front of NEAR_Z (no clipping needed).
                // Straddle path: Sutherland-Hodgman clip against cz = NEAR_Z into 1 or 2 triangles.
                let mut sub_tris: [([f32; 4], [f32; 4], [f32; 4], [f32; 2], [f32; 2], [f32; 2], [f32; 3], [f32; 3], [f32; 3]); 2] =
                    [([0.0; 4], [0.0; 4], [0.0; 4], [0.0; 2], [0.0; 2], [0.0; 2], [0.0; 3], [0.0; 3], [0.0; 3]); 2];
                let sub_count: usize;

                if v0_in && v1_in && v2_in {
                    sub_tris[0] = (
                        self.proj_pos[i0],
                        self.proj_pos[i1],
                        self.proj_pos[i2],
                        mesh.uvs[i0],
                        mesh.uvs[i1],
                        mesh.uvs[i2],
                        self.lit_rgb[i0],
                        self.lit_rgb[i1],
                        self.lit_rgb[i2],
                    );
                    sub_count = 1;
                } else {
                    let n_verts = clip_triangle_near(
                        [
                            ClipVert { cam: self.cam_pos[i0], uv: mesh.uvs[i0], lit: self.lit_rgb[i0] },
                            ClipVert { cam: self.cam_pos[i1], uv: mesh.uvs[i1], lit: self.lit_rgb[i1] },
                            ClipVert { cam: self.cam_pos[i2], uv: mesh.uvs[i2], lit: self.lit_rgb[i2] },
                        ],
                        &mut clip_buf,
                    );
                    if n_verts < 3 {
                        continue;
                    }
                    let cp0 = project_cam(clip_buf[0].cam);
                    let cp1 = project_cam(clip_buf[1].cam);
                    let cp2 = project_cam(clip_buf[2].cam);
                    sub_tris[0] = (
                        cp0, cp1, cp2,
                        clip_buf[0].uv, clip_buf[1].uv, clip_buf[2].uv,
                        clip_buf[0].lit, clip_buf[1].lit, clip_buf[2].lit,
                    );
                    if n_verts == 4 {
                        let cp3 = project_cam(clip_buf[3].cam);
                        sub_tris[1] = (
                            cp0, cp2, cp3,
                            clip_buf[0].uv, clip_buf[2].uv, clip_buf[3].uv,
                            clip_buf[0].lit, clip_buf[2].lit, clip_buf[3].lit,
                        );
                        sub_count = 2;
                    } else {
                        sub_count = 1;
                    }
                }

                for &(p0, p1, p2, uv0, uv1, uv2, l0, l1, l2) in &sub_tris[..sub_count] {
                    let area = (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p2[0] - p0[0]) * (p1[1] - p0[1]);
                    if area.abs() < 1e-3 {
                        continue;
                    }
                    let inv_area = 1.0 / area;

                    let tmin_x = (floor_f32(p0[0].min(p1[0]).min(p2[0])) as i32).max(0);
                    let tmax_x = (ceil_f32(p0[0].max(p1[0]).max(p2[0])) as i32).min(bw_i - 1);
                    let tmin_y = (floor_f32(p0[1].min(p1[1]).min(p2[1])) as i32).max(0);
                    let tmax_y = (ceil_f32(p0[1].max(p1[1]).max(p2[1])) as i32).min(bh_i - 1);
                    if tmin_x > tmax_x || tmin_y > tmax_y {
                        continue;
                    }

                    let e12_x = p2[0] - p1[0];
                    let e12_y = p2[1] - p1[1];
                    let e20_x = p0[0] - p2[0];
                    let e20_y = p0[1] - p2[1];
                    let e01_x = p1[0] - p0[0];
                    let e01_y = p1[1] - p0[1];
                    let iz0 = p0[3];
                    let iz1 = p1[3];
                    let iz2 = p2[3];

                    if let Some(tex) = tex {
                        let c0 = [l0[0] * factor[0], l0[1] * factor[1], l0[2] * factor[2]];
                        let c1 = [l1[0] * factor[0], l1[1] * factor[1], l1[2] * factor[2]];
                        let c2 = [l2[0] * factor[0], l2[1] * factor[1], l2[2] * factor[2]];

                        let u0_z = uv0[0] * iz0;
                        let v0_z = uv0[1] * iz0;
                        let u1_z = uv1[0] * iz1;
                        let v1_z = uv1[1] * iz1;
                        let u2_z = uv2[0] * iz2;
                        let v2_z = uv2[1] * iz2;

                        let tw = tex.width as usize;
                        let th = tex.height as usize;
                        let tw_f = tex.width as f32;
                        let th_f = tex.height as f32;
                        let tw_max = tw - 1;
                        let th_max = th - 1;
                        let alpha_scale = factor[3];

                        for py in tmin_y..=tmax_y {
                            let y = py as f32 + 0.5;
                            let row_off = (py as usize) * bw_u;
                            for px in tmin_x..=tmax_x {
                                let x = px as f32 + 0.5;
                                let w0 = (e12_x * (y - p1[1]) - e12_y * (x - p1[0])) * inv_area;
                                let w1 = (e20_x * (y - p2[1]) - e20_y * (x - p2[0])) * inv_area;
                                let w2 = (e01_x * (y - p0[1]) - e01_y * (x - p0[0])) * inv_area;
                                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                                    let inv_z = w0 * iz0 + w1 * iz1 + w2 * iz2;
                                    if inv_z <= 1e-6 {
                                        continue;
                                    }
                                    let z = 1.0 / inv_z;
                                    let idx = row_off + (px as usize);
                                    if z < self.depth[idx] {
                                        let u = (w0 * u0_z + w1 * u1_z + w2 * u2_z) * z;
                                        let v = (w0 * v0_z + w1 * v1_z + w2 * v2_z) * z;
                                        let u_wrap = (u - floor_f32(u)).clamp(0.0, 0.999_999);
                                        let v_wrap = (v - floor_f32(v)).clamp(0.0, 0.999_999);
                                        let tx = ((u_wrap * tw_f) as usize).min(tw_max);
                                        let ty = ((v_wrap * th_f) as usize).min(th_max);
                                        let texel = tex.pixels[ty * tw + tx];
                                        if ((texel[3] as f32) * alpha_scale) < 128.0 {
                                            continue;
                                        }
                                        let lr = w0 * c0[0] + w1 * c1[0] + w2 * c2[0];
                                        let lg = w0 * c0[1] + w1 * c1[1] + w2 * c2[1];
                                        let lb = w0 * c0[2] + w1 * c1[2] + w2 * c2[2];
                                        self.depth[idx] = z;
                                        self.pixels[idx] = [
                                            ((texel[0] as f32) * lr).clamp(0.0, 255.0) as u8,
                                            ((texel[1] as f32) * lg).clamp(0.0, 255.0) as u8,
                                            ((texel[2] as f32) * lb).clamp(0.0, 255.0) as u8,
                                            255,
                                        ];
                                        drew_any = true;
                                    }
                                }
                            }
                        }
                    } else {
                        if factor[3] < 0.5 {
                            continue;
                        }
                        let c0 = [
                            (l0[0] * factor[0] * 255.0).clamp(0.0, 255.0),
                            (l0[1] * factor[1] * 255.0).clamp(0.0, 255.0),
                            (l0[2] * factor[2] * 255.0).clamp(0.0, 255.0),
                        ];
                        let c1 = [
                            (l1[0] * factor[0] * 255.0).clamp(0.0, 255.0),
                            (l1[1] * factor[1] * 255.0).clamp(0.0, 255.0),
                            (l1[2] * factor[2] * 255.0).clamp(0.0, 255.0),
                        ];
                        let c2 = [
                            (l2[0] * factor[0] * 255.0).clamp(0.0, 255.0),
                            (l2[1] * factor[1] * 255.0).clamp(0.0, 255.0),
                            (l2[2] * factor[2] * 255.0).clamp(0.0, 255.0),
                        ];

                        for py in tmin_y..=tmax_y {
                            let y = py as f32 + 0.5;
                            let row_off = (py as usize) * bw_u;
                            for px in tmin_x..=tmax_x {
                                let x = px as f32 + 0.5;
                                let w0 = (e12_x * (y - p1[1]) - e12_y * (x - p1[0])) * inv_area;
                                let w1 = (e20_x * (y - p2[1]) - e20_y * (x - p2[0])) * inv_area;
                                let w2 = (e01_x * (y - p0[1]) - e01_y * (x - p0[0])) * inv_area;
                                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                                    let inv_z = w0 * iz0 + w1 * iz1 + w2 * iz2;
                                    if inv_z <= 1e-6 {
                                        continue;
                                    }
                                    let z = 1.0 / inv_z;
                                    let idx = row_off + (px as usize);
                                    if z < self.depth[idx] {
                                        self.depth[idx] = z;
                                        self.pixels[idx] = [
                                            (w0 * c0[0] + w1 * c1[0] + w2 * c2[0]) as u8,
                                            (w0 * c0[1] + w1 * c1[1] + w2 * c2[1]) as u8,
                                            (w0 * c0[2] + w1 * c1[2] + w2 * c2[2]) as u8,
                                            255,
                                        ];
                                        drew_any = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        drew_any.then_some(RasterRegion {
            x: bx,
            y: by,
            width: bw,
            height: bh,
        })
    }
}

fn lighting_for_time(time_hr: f32) -> ([f32; 3], [f32; 3], [f32; 3], [f32; 3]) {
    let hr = if time_hr.is_finite() {
        time_hr - floor_f32(time_hr * (1.0 / 24.0)) * 24.0
    } else {
        12.0
    };
    if (6.0..=19.0).contains(&hr) {
        // Daytime sun arc (6:00 -> east, 12:30 -> high overhead, 19:00 -> west)
        let t = (hr - 6.0) / 13.0;
        let elev = sin_f32(t * core::f32::consts::PI).max(0.15);
        let az = cos_f32(t * core::f32::consts::PI);
        let dir = normalize3([az * 0.75, 0.35, elev]);
        let warm = 1.0 - (elev * 0.8).clamp(0.0, 0.7);
        let sun = [0.95, 0.92 - warm * 0.14, 0.86 - warm * 0.25];
        let sky = [0.32, 0.36, 0.44];
        let gnd = [0.20, 0.18, 0.16];
        (dir, sun, sky, gnd)
    } else {
        // Nighttime moonlight
        let dir = normalize3([0.35, -0.45, 0.80]);
        let moon = [0.42, 0.48, 0.62];
        let sky = [0.18, 0.21, 0.30];
        let gnd = [0.12, 0.12, 0.15];
        (dir, moon, sky, gnd)
    }
}

// -------------------------------------------------------------------------------------------------
// DXGI pixel encoding & opaque horizontal span extraction
// -------------------------------------------------------------------------------------------------

/// Returns bytes-per-pixel for supported backbuffer `DXGI_FORMAT`s, or `None` if unsupported.
#[allow(dead_code)]
#[inline]
pub const fn bytes_per_pixel(dxgi_format: u32) -> Option<u32> {
    match dxgi_format {
        DXGI_FORMAT_R8G8B8A8_UNORM
        | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        | DXGI_FORMAT_B8G8R8A8_UNORM
        | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
        | DXGI_FORMAT_R10G10B10A2_UNORM => Some(4),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Some(8),
        _ => None,
    }
}

/// Aligns `v` up to a multiple of `align` (power of two).
#[allow(dead_code)]
#[inline]
pub const fn align_up(v: u32, align: u32) -> u32 {
    (v + align - 1) & !(align - 1)
}

#[inline]
fn f32_to_f16(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;
    if exp == 0 {
        return sign;
    }
    if exp == 255 {
        return sign | 0x7C00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        return sign | 0x7C00;
    }
    if new_exp <= 0 {
        return sign;
    }
    sign | ((new_exp as u16) << 10) | ((mant >> 13) as u16)
}

/// Encodes one row of RGBA8 pixels into `dst` using the backbuffer's exact `DXGI_FORMAT`.
pub fn encode_row_into(dst: &mut [u8], pixels: &[[u8; 4]], dxgi_format: u32) -> bool {
    match dxgi_format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => {
            if dst.len() < pixels.len() * 4 {
                return false;
            }
            for (i, &[r, g, b, a]) in pixels.iter().enumerate() {
                let o = i * 4;
                dst[o] = r;
                dst[o + 1] = g;
                dst[o + 2] = b;
                dst[o + 3] = a;
            }
            true
        }
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => {
            if dst.len() < pixels.len() * 4 {
                return false;
            }
            for (i, &[r, g, b, a]) in pixels.iter().enumerate() {
                let o = i * 4;
                dst[o] = b;
                dst[o + 1] = g;
                dst[o + 2] = r;
                dst[o + 3] = a;
            }
            true
        }
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            if dst.len() < pixels.len() * 4 {
                return false;
            }
            for (i, &[r, g, b, _]) in pixels.iter().enumerate() {
                let r10 = ((r as u32) << 2) | ((r as u32) >> 6);
                let g10 = ((g as u32) << 2) | ((g as u32) >> 6);
                let b10 = ((b as u32) << 2) | ((b as u32) >> 6);
                let packed = r10 | (g10 << 10) | (b10 << 20) | (3u32 << 30);
                let bytes = packed.to_le_bytes();
                let o = i * 4;
                dst[o..o + 4].copy_from_slice(&bytes);
            }
            true
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            if dst.len() < pixels.len() * 8 {
                return false;
            }
            let one = f32_to_f16(1.0).to_le_bytes();
            for (i, &[r, g, b, _]) in pixels.iter().enumerate() {
                // Convert sRGB-ish 0..255 byte to approximate linear f16 for HDR swapchains.
                let rf = (r as f32) * (1.0 / 255.0);
                let gf = (g as f32) * (1.0 / 255.0);
                let bf = (b as f32) * (1.0 / 255.0);
                let o = i * 8;
                dst[o..o + 2].copy_from_slice(&f32_to_f16(rf * rf).to_le_bytes());
                dst[o + 2..o + 4].copy_from_slice(&f32_to_f16(gf * gf).to_le_bytes());
                dst[o + 4..o + 6].copy_from_slice(&f32_to_f16(bf * bf).to_le_bytes());
                dst[o + 6..o + 8].copy_from_slice(&one);
            }
            true
        }
        _ => false,
    }
}

/// Extracts contiguous opaque horizontal spans `(x0, x1)` from one depth scanline where
/// `depth < f32::INFINITY`. Caps appended spans so `out.len()` never exceeds `max_total_spans`.
pub fn extract_opaque_spans(
    depth_row: &[f32],
    row_y: u32,
    max_total_spans: usize,
    out: &mut Vec<(u32, u32, u32)>,
) {
    let len = depth_row.len();
    let mut x = 0usize;
    while x < len && out.len() < max_total_spans {
        if depth_row[x].is_finite() {
            let start = x;
            x += 1;
            while x < len && depth_row[x].is_finite() {
                x += 1;
            }
            out.push((row_y, start as u32, x as u32));
        } else {
            x += 1;
        }
    }
}

// -------------------------------------------------------------------------------------------------
// Host unit tests
// -------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// Builds a minimal valid binary glTF 2.0 (`.glb`) containing one triangle (or pyramid)
    /// with POSITION, NORMAL, and UNSIGNED_SHORT indices.
    fn build_test_glb(positions: &[[f32; 3]], normals: &[[f32; 3]], indices: &[u16]) -> Vec<u8> {
        let mut bin = Vec::new();
        let pos_off = 0usize;
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for p in positions {
            for k in 0..3 {
                if p[k] < min[k] { min[k] = p[k]; }
                if p[k] > max[k] { max[k] = p[k]; }
                bin.extend_from_slice(&p[k].to_le_bytes());
            }
        }
        let pos_len = bin.len() - pos_off;

        let nrm_off = bin.len();
        for n in normals {
            for k in 0..3 {
                bin.extend_from_slice(&n[k].to_le_bytes());
            }
        }
        let nrm_len = bin.len() - nrm_off;

        let idx_off = bin.len();
        for &idx in indices {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        let idx_len = bin.len() - idx_off;
        while bin.len() % 4 != 0 {
            bin.push(0);
        }

        let json = alloc::format!(
            concat!(
                "{{\"asset\":{{\"version\":\"2.0\"}},",
                "\"scene\":0,\"scenes\":[{{\"nodes\":[0]}}],",
                "\"nodes\":[{{\"mesh\":0}}],",
                "\"materials\":[{{\"pbrMetallicRoughness\":{{\"baseColorFactor\":[0.2,0.7,0.9,1.0]}}}}],",
                "\"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1}},\"indices\":2,\"material\":0}}]}}],",
                "\"buffers\":[{{\"byteLength\":{}}}],",
                "\"bufferViews\":[",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}},",
                    "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}}",
                "],",
                "\"accessors\":[",
                    "{{\"bufferView\":0,\"componentType\":5126,\"count\":{},\"type\":\"VEC3\",\"min\":[{},{},{}],\"max\":[{},{},{}]}},",
                    "{{\"bufferView\":1,\"componentType\":5126,\"count\":{},\"type\":\"VEC3\"}},",
                    "{{\"bufferView\":2,\"componentType\":5123,\"count\":{},\"type\":\"SCALAR\"}}",
                "]}}"
            ),
            bin.len(),
            pos_off, pos_len,
            nrm_off, nrm_len,
            idx_off, idx_len,
            positions.len(), min[0], min[1], min[2], max[0], max[1], max[2],
            normals.len(),
            indices.len()
        );
        let mut json_bytes = json.into_bytes();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }

        let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes()); // JSON
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes()); // BIN\0
        glb.extend_from_slice(&bin);
        glb
    }

    #[test]
    fn parses_glb_binary_and_grounds_and_centers_bounds() {
        // Offset pyramid floating at (10, 5..7, -4)
        let positions = [
            [9.5, 5.0, -4.5],
            [10.5, 5.0, -4.5],
            [10.0, 5.0, -3.5],
            [10.0, 7.0, -4.0],
        ];
        let normals = [[0.0, 0.0, -1.0], [0.0, 0.0, -1.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]];
        let indices = [0u16, 1, 3, 1, 2, 3, 2, 0, 3, 0, 2, 1];
        let glb = build_test_glb(&positions, &normals, &indices);

        let mesh = RasterMesh::from_glb_bytes(&glb).expect("valid GLB should parse");
        assert_eq!(mesh.positions.len(), 4);
        assert_eq!(mesh.triangle_count(), 4);
        // Grounded at y = 0, height = 2.0m (within 0.25..8.0 so scale preserved = 1.0)
        assert!(mesh.bounds_min[1].abs() < 1e-4, "min_y={}", mesh.bounds_min[1]);
        assert!((mesh.bounds_max[1] - 2.0).abs() < 1e-4, "max_y={}", mesh.bounds_max[1]);
        // Centered horizontally around 0
        assert!((mesh.bounds_min[0] + mesh.bounds_max[0]).abs() < 1e-4);
        assert!((mesh.bounds_min[2] + mesh.bounds_max[2]).abs() < 1e-4);
        // Material baseColorFactor [0.2, 0.7, 0.9] preserved on material 0 for per-triangle shading
        assert_eq!(mesh.materials.len(), 1);
        assert!(mesh.materials[0].base_color_factor[0] < 0.25 && mesh.materials[0].base_color_factor[2] > 0.85);
        assert_eq!(mesh.tri_materials, vec![0, 0, 0, 0]);
    }

    #[test]
    fn auto_normalizes_centimetre_scale_glb() {
        // 180-unit tall mesh (centimetre export) should normalize to 1.75m
        let positions = [
            [-30.0, 0.0, 0.0],
            [30.0, 0.0, 0.0],
            [0.0, 180.0, 0.0],
        ];
        let normals = [[0.0, 0.0, 1.0]; 3];
        let indices = [0u16, 1, 2];
        let glb = build_test_glb(&positions, &normals, &indices);

        let mesh = RasterMesh::from_glb_bytes(&glb).expect("cm GLB should parse");
        assert!((mesh.bounds_max[1] - 1.75).abs() < 1e-3, "got {}", mesh.bounds_max[1]);
    }

    #[test]
    fn camera_world_to_screen_projection_and_behind_clip() {
        let cam = SceneCamera {
            pos: [0.0, 0.0, 1.0],
            fov_deg: 60.0,
            right: [1.0, 0.0, 0.0],
            time_hr: 12.0,
            forward: [0.0, 1.0, 0.0],
            fog_density: 0.0,
            up: [0.0, 0.0, 1.0],
            sun_elev: 0.0,
        };
        // Straight ahead at y = 5, z = 1 -> center of 1280x720 screen
        let center = project_world_to_screen(&cam, [0.0, 5.0, 1.0], 1280, 720).unwrap();
        assert!((center[0] - 640.0).abs() < 1e-2);
        assert!((center[1] - 360.0).abs() < 1e-2);
        assert!((center[2] - 5.0).abs() < 1e-4);

        // Right of center -> sx > 640; above center -> sy < 360
        let right_up = project_world_to_screen(&cam, [1.0, 5.0, 2.0], 1280, 720).unwrap();
        assert!(right_up[0] > 640.0);
        assert!(right_up[1] < 360.0);

        // Behind camera -> None
        assert!(project_world_to_screen(&cam, [0.0, -2.0, 1.0], 1280, 720).is_none());
    }

    #[test]
    fn rasterizer_draws_visible_mesh_and_extracts_spans() {
        let positions = [
            [-0.5, 0.0, 0.0],
            [0.5, 0.0, 0.0],
            [0.0, 1.8, 0.0],
        ];
        let normals = [[0.0, 0.0, 1.0]; 3];
        let indices = [0u16, 1, 2];
        let glb = build_test_glb(&positions, &normals, &indices);
        let mesh = RasterMesh::from_glb_bytes(&glb).unwrap();

        let mut slots: Vec<Option<RasterMesh>> = vec![None; 64];
        slots[32] = Some(mesh);

        let cam = SceneCamera {
            pos: [0.0, -4.0, 1.0],
            fov_deg: 50.0,
            right: [1.0, 0.0, 0.0],
            time_hr: 13.0,
            forward: [0.0, 1.0, 0.0],
            fog_density: 0.0,
            up: [0.0, 0.0, 1.0],
            sun_elev: 0.0,
        };
        let inst = Instance::new(32, viper::Vec3::new(0.0, 0.0, 0.0), 1.0);

        let mut rast = Rasterizer::new();
        let region = rast
            .render_scene(&slots, &cam, &[inst], 1280, 720)
            .expect("mesh should render on screen");
        assert!(region.width > 10 && region.height > 10);

        let mut spans = Vec::new();
        for ry in 0..region.height {
            let start = (ry as usize) * (region.width as usize);
            let row = &rast.depth[start..start + (region.width as usize)];
            extract_opaque_spans(row, ry, 4096, &mut spans);
        }
        assert!(!spans.is_empty(), "should produce opaque scanline spans");

        // Verify encoding into BGRA8 and R10G10B10A2
        let mut bgra = vec![0u8; (region.width as usize) * 4];
        assert!(encode_row_into(
            &mut bgra,
            &rast.pixels[0..region.width as usize],
            DXGI_FORMAT_B8G8R8A8_UNORM
        ));
        let mut r10 = vec![0u8; (region.width as usize) * 4];
        assert!(encode_row_into(
            &mut r10,
            &rast.pixels[0..region.width as usize],
            DXGI_FORMAT_R10G10B10A2_UNORM
        ));
        let mut f16 = vec![0u8; (region.width as usize) * 8];
        assert!(encode_row_into(
            &mut f16,
            &rast.pixels[0..region.width as usize],
            DXGI_FORMAT_R16G16B16A16_FLOAT
        ));
    }

    #[test]
    fn fallback_backend_selected_when_scene3d_unavailable() {
        assert_eq!(select_backend(true), RendererBackend::HostScene3d);
        assert_eq!(select_backend(false), RendererBackend::BuiltinD3d12Fallback);
        assert!(has_external_mesh_extension("the Black Beast of Argh.glb"));
        assert!(has_external_mesh_extension("Avatar.VRM"));
        assert!(!has_external_mesh_extension("model.obj"));
    }

    /// Builds a valid binary glTF 2.0 (`.glb`) with one or more textured primitives,
    /// each referencing its own embedded PNG `baseColorTexture` and `TEXCOORD_0`.
    fn build_textured_glb(
        prims: &[(&[[f32; 3]], &[[f32; 3]], &[[f32; 2]], &[u16], &[u8])],
    ) -> Vec<u8> {
        let mut bin = Vec::new();
        let mut buffer_views = Vec::new();
        let mut accessors = Vec::new();
        let mut images = Vec::new();
        let mut textures = Vec::new();
        let mut materials = Vec::new();
        let mut prim_jsons = Vec::new();

        for (pi, &(positions, normals, uvs, indices, png_bytes)) in prims.iter().enumerate() {
            while bin.len() % 4 != 0 {
                bin.push(0);
            }
            let pos_off = bin.len();
            let mut min = [f32::INFINITY; 3];
            let mut max = [f32::NEG_INFINITY; 3];
            for p in positions {
                for k in 0..3 {
                    if p[k] < min[k] { min[k] = p[k]; }
                    if p[k] > max[k] { max[k] = p[k]; }
                    bin.extend_from_slice(&p[k].to_le_bytes());
                }
            }
            let pos_len = bin.len() - pos_off;

            let nrm_off = bin.len();
            for n in normals {
                for k in 0..3 {
                    bin.extend_from_slice(&n[k].to_le_bytes());
                }
            }
            let nrm_len = bin.len() - nrm_off;

            let uv_off = bin.len();
            for uv in uvs {
                bin.extend_from_slice(&uv[0].to_le_bytes());
                bin.extend_from_slice(&uv[1].to_le_bytes());
            }
            let uv_len = bin.len() - uv_off;

            let idx_off = bin.len();
            for &idx in indices {
                bin.extend_from_slice(&idx.to_le_bytes());
            }
            let idx_len = bin.len() - idx_off;
            while bin.len() % 4 != 0 {
                bin.push(0);
            }

            let img_off = bin.len();
            bin.extend_from_slice(png_bytes);
            let img_len = bin.len() - img_off;
            while bin.len() % 4 != 0 {
                bin.push(0);
            }

            let bv_base = buffer_views.len();
            buffer_views.push(alloc::format!("{{\"buffer\":0,\"byteOffset\":{pos_off},\"byteLength\":{pos_len}}}"));
            buffer_views.push(alloc::format!("{{\"buffer\":0,\"byteOffset\":{nrm_off},\"byteLength\":{nrm_len}}}"));
            buffer_views.push(alloc::format!("{{\"buffer\":0,\"byteOffset\":{uv_off},\"byteLength\":{uv_len}}}"));
            buffer_views.push(alloc::format!("{{\"buffer\":0,\"byteOffset\":{idx_off},\"byteLength\":{idx_len}}}"));
            buffer_views.push(alloc::format!("{{\"buffer\":0,\"byteOffset\":{img_off},\"byteLength\":{img_len}}}"));

            let acc_base = accessors.len();
            accessors.push(alloc::format!(
                "{{\"bufferView\":{},\"componentType\":5126,\"count\":{},\"type\":\"VEC3\",\"min\":[{},{},{}],\"max\":[{},{},{}]}}",
                bv_base, positions.len(), min[0], min[1], min[2], max[0], max[1], max[2]
            ));
            accessors.push(alloc::format!(
                "{{\"bufferView\":{},\"componentType\":5126,\"count\":{},\"type\":\"VEC3\"}}",
                bv_base + 1, normals.len()
            ));
            accessors.push(alloc::format!(
                "{{\"bufferView\":{},\"componentType\":5126,\"count\":{},\"type\":\"VEC2\"}}",
                bv_base + 2, uvs.len()
            ));
            accessors.push(alloc::format!(
                "{{\"bufferView\":{},\"componentType\":5123,\"count\":{},\"type\":\"SCALAR\"}}",
                bv_base + 3, indices.len()
            ));

            images.push(alloc::format!(
                "{{\"bufferView\":{},\"mimeType\":\"image/png\"}}",
                bv_base + 4
            ));
            textures.push(alloc::format!("{{\"source\":{pi}}}"));
            materials.push(alloc::format!(
                "{{\"pbrMetallicRoughness\":{{\"baseColorFactor\":[1.0,1.0,1.0,1.0],\"baseColorTexture\":{{\"index\":{pi}}}}}}}"
            ));
            prim_jsons.push(alloc::format!(
                "{{\"attributes\":{{\"POSITION\":{},\"NORMAL\":{},\"TEXCOORD_0\":{}}},\"indices\":{},\"material\":{pi}}}",
                acc_base, acc_base + 1, acc_base + 2, acc_base + 3
            ));
        }

        let json = alloc::format!(
            concat!(
                "{{\"asset\":{{\"version\":\"2.0\"}},",
                "\"scene\":0,\"scenes\":[{{\"nodes\":[0]}}],",
                "\"nodes\":[{{\"mesh\":0}}],",
                "\"images\":[{}],",
                "\"textures\":[{}],",
                "\"materials\":[{}],",
                "\"meshes\":[{{\"primitives\":[{}]}}],",
                "\"buffers\":[{{\"byteLength\":{}}}],",
                "\"bufferViews\":[{}],",
                "\"accessors\":[{}]}}"
            ),
            images.join(","),
            textures.join(","),
            materials.join(","),
            prim_jsons.join(","),
            bin.len(),
            buffer_views.join(","),
            accessors.join(",")
        );
        let mut json_bytes = json.into_bytes();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }

        let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&bin);
        glb
    }

    fn test_camera() -> SceneCamera {
        SceneCamera {
            pos: [0.0, -3.5, 0.9],
            fov_deg: 50.0,
            right: [1.0, 0.0, 0.0],
            time_hr: 13.0,
            forward: [0.0, 1.0, 0.0],
            fog_density: 0.0,
            up: [0.0, 0.0, 1.0],
            sun_elev: 0.0,
        }
    }

    #[test]
    fn embedded_png_texture_rasterizes_non_gray_rgb_pixels() {
        // Quad facing the camera with a vivid orange/red embedded PNG texture
        let positions = [
            [-0.6, 0.0, 0.0],
            [0.6, 0.0, 0.0],
            [0.6, 1.6, 0.0],
            [-0.6, 1.6, 0.0],
        ];
        let normals = [[0.0, 0.0, -1.0]; 4];
        let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        let indices = [0u16, 1, 2, 0, 2, 3];
        let png = crate::tex_decode::encode_test_png_rgba(
            2,
            2,
            &[
                [245, 40, 20, 255],
                [245, 40, 20, 255],
                [245, 40, 20, 255],
                [245, 40, 20, 255],
            ],
        );

        let glb = build_textured_glb(&[(&positions, &normals, &uvs, &indices, &png)]);
        let mesh = RasterMesh::from_glb_bytes(&glb).expect("textured GLB should parse");
        assert_eq!(mesh.textures.len(), 1);
        assert_eq!(mesh.materials[0].texture_idx, Some(0));

        let mut slots: Vec<Option<RasterMesh>> = vec![None; 64];
        slots[10] = Some(mesh);
        let inst = Instance::new(10, viper::Vec3::new(0.0, 0.0, 0.0), 1.0);

        let mut rast = Rasterizer::new();
        let _region = rast
            .render_scene(&slots, &test_camera(), &[inst], 640, 360)
            .expect("textured quad should render");

        let mut red_dominant = 0usize;
        for (px, &d) in rast.pixels.iter().zip(rast.depth.iter()) {
            if d.is_finite() {
                assert_eq!(px[3], 255);
                // Real non-gray red pixel: R significantly greater than G and B
                if px[0] > px[1].saturating_add(40) && px[0] > px[2].saturating_add(40) {
                    red_dominant += 1;
                }
            }
        }
        assert!(
            red_dominant > 100,
            "expected vivid red textured pixels, got only {red_dominant}"
        );
    }

    #[test]
    fn rig_segment_shares_textures_and_keeps_its_pivot_space() {
        let positions = [[-0.6, 0.0, 0.0], [0.6, 0.0, 0.0], [0.6, 1.6, 0.0], [-0.6, 1.6, 0.0]];
        let normals = [[0.0, 0.0, -1.0]; 4];
        let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        let indices = [0u16, 1, 2, 0, 2, 3];
        let png = crate::tex_decode::encode_test_png_rgba(2, 2, &[[245, 40, 20, 255]; 4]);
        let glb = build_textured_glb(&[(&positions, &normals, &uvs, &indices, &png)]);
        let asset = GlbAsset::from_bytes_with_coords(&glb, CoordSystem::GltfYUp).unwrap();
        let whole = RasterMesh::from_glb_asset(&asset).unwrap();
        // Upper triangle only, 0.8 m above its pivot (a bone at the quad's middle).
        let piece = SegmentPiece {
            verts: alloc::vec![0, 2, 3],
            positions: alloc::vec![[-0.6, -0.8, 0.0], [0.6, 0.8, 0.0], [-0.6, 0.8, 0.0]],
            indices: alloc::vec![0, 1, 2],
            src_tris: alloc::vec![1],
        };
        let seg = RasterMesh::from_segment(&asset, &piece, &whole).unwrap();
        assert!(Arc::ptr_eq(&seg.textures, &whole.textures), "textures are shared, not copied");
        assert_eq!(seg.positions[0], [-0.6, -0.8, 0.0], "not grounded or recentered");
        assert_eq!(seg.uvs[1], [1.0, 0.0]);
        assert_eq!(seg.tri_materials, alloc::vec![0]);

        let mut slots: Vec<Option<RasterMesh>> = vec![None; 64];
        slots[11] = Some(seg);
        let inst = Instance::new(11, viper::Vec3::new(0.0, 0.0, 0.8), 1.0);
        let mut rast = Rasterizer::new();
        let _ = rast.render_scene(&slots, &test_camera(), &[inst], 640, 360).expect("segment renders");
        let red = rast
            .pixels
            .iter()
            .zip(rast.depth.iter())
            .filter(|(px, d)| d.is_finite() && px[0] > px[1].saturating_add(40) && px[0] > px[2].saturating_add(40))
            .count();
        assert!(red > 50, "segment is textured ({red} red pixels)");
    }

    #[test]
    fn alpha_cutout_pixels_are_skipped_cleanly() {
        // Left half of texture (u < 0.5) is fully transparent (alpha = 0),
        // right half (u >= 0.5) is opaque green (alpha = 255).
        let positions = [
            [-0.6, 0.0, 0.0],
            [0.6, 0.0, 0.0],
            [0.6, 1.6, 0.0],
            [-0.6, 1.6, 0.0],
        ];
        let normals = [[0.0, 0.0, -1.0]; 4];
        let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        let indices = [0u16, 1, 2, 0, 2, 3];
        let png = crate::tex_decode::encode_test_png_rgba(
            2,
            2,
            &[
                [255, 0, 0, 0],
                [20, 230, 40, 255],
                [255, 0, 0, 0],
                [20, 230, 40, 255],
            ],
        );

        let glb = build_textured_glb(&[(&positions, &normals, &uvs, &indices, &png)]);
        let mesh = RasterMesh::from_glb_bytes(&glb).unwrap();

        let mut slots: Vec<Option<RasterMesh>> = vec![None; 64];
        slots[11] = Some(mesh);
        let inst = Instance::new(11, viper::Vec3::new(0.0, 0.0, 0.0), 1.0);

        let mut rast = Rasterizer::new();
        let region = rast
            .render_scene(&slots, &test_camera(), &[inst], 640, 360)
            .expect("half-cutout quad should render opaque half");

        let mut opaque_green = 0usize;
        let mut skipped = 0usize;
        let mut leaked_red = 0usize;
        for (px, &d) in rast.pixels.iter().zip(rast.depth.iter()) {
            if d.is_finite() {
                if px[1] > px[0].saturating_add(40) {
                    opaque_green += 1;
                }
                if px[0] > px[1].saturating_add(40) {
                    leaked_red += 1;
                }
            } else {
                assert_eq!(*px, [0, 0, 0, 0]);
                skipped += 1;
            }
        }
        assert_eq!(leaked_red, 0, "alpha=0 pixels must never be drawn");
        assert!(opaque_green > 50, "opaque green half must render");
        assert!(
            skipped > (region.width as usize * region.height as usize) / 3,
            "transparent half must be skipped cleanly"
        );
    }

    #[test]
    fn multi_material_glb_samples_each_primitive_texture() {
        // Primitive 0 (left quad): bright red PNG; Primitive 1 (right quad): bright blue PNG
        let pos0 = [
            [-0.8, 0.0, 0.0],
            [-0.1, 0.0, 0.0],
            [-0.1, 1.6, 0.0],
            [-0.8, 1.6, 0.0],
        ];
        let pos1 = [
            [0.1, 0.0, 0.0],
            [0.8, 0.0, 0.0],
            [0.8, 1.6, 0.0],
            [0.1, 1.6, 0.0],
        ];
        let normals = [[0.0, 0.0, -1.0]; 4];
        let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        let indices = [0u16, 1, 2, 0, 2, 3];
        let red_png = crate::tex_decode::encode_test_png_rgba(1, 1, &[[240, 25, 25, 255]]);
        let blue_png = crate::tex_decode::encode_test_png_rgba(1, 1, &[[25, 45, 240, 255]]);

        let glb = build_textured_glb(&[
            (&pos0, &normals, &uvs, &indices, &red_png),
            (&pos1, &normals, &uvs, &indices, &blue_png),
        ]);
        let mesh = RasterMesh::from_glb_bytes(&glb).expect("multi-material GLB should parse");
        assert_eq!(mesh.textures.len(), 2);
        assert_eq!(mesh.materials.len(), 2);
        assert_eq!(mesh.tri_materials, vec![0, 0, 1, 1]);

        let mut slots: Vec<Option<RasterMesh>> = vec![None; 64];
        slots[12] = Some(mesh);
        let inst = Instance::new(12, viper::Vec3::new(0.0, 0.0, 0.0), 1.0);

        let mut rast = Rasterizer::new();
        rast.render_scene(&slots, &test_camera(), &[inst], 640, 360)
            .expect("multi-material mesh should render");

        let mut reds = 0usize;
        let mut blues = 0usize;
        for (px, &d) in rast.pixels.iter().zip(rast.depth.iter()) {
            if d.is_finite() {
                if px[0] > px[2].saturating_add(40) {
                    reds += 1;
                } else if px[2] > px[0].saturating_add(40) {
                    blues += 1;
                }
            }
        }
        assert!(reds > 50 && blues > 50, "expected both red ({reds}) and blue ({blues}) pixels");
    }

    #[test]
    fn untextured_mesh_falls_back_to_base_color_factor() {
        let positions = [
            [-0.5, 0.0, 0.0],
            [0.5, 0.0, 0.0],
            [0.0, 1.8, 0.0],
        ];
        let normals = [[0.0, 0.0, -1.0]; 3];
        let indices = [0u16, 1, 2];
        // build_test_glb sets baseColorFactor = [0.2, 0.7, 0.9, 1.0] (cyan-blue)
        let glb = build_test_glb(&positions, &normals, &indices);
        let mesh = RasterMesh::from_glb_bytes(&glb).unwrap();
        assert!(mesh.textures.is_empty());

        let mut slots: Vec<Option<RasterMesh>> = vec![None; 64];
        slots[13] = Some(mesh);
        let inst = Instance::new(13, viper::Vec3::new(0.0, 0.0, 0.0), 1.0);

        let mut rast = Rasterizer::new();
        rast.render_scene(&slots, &test_camera(), &[inst], 640, 360)
            .expect("untextured mesh should render");

        let mut cyan_blue = 0usize;
        for (px, &d) in rast.pixels.iter().zip(rast.depth.iter()) {
            if d.is_finite() && px[2] > px[0].saturating_add(30) {
                cyan_blue += 1;
            }
        }
        assert!(cyan_blue > 50, "expected cyan-blue untextured pixels, got {cyan_blue}");
    }

    #[test]
    fn high_res_2560x1440_full_body_spans_have_no_truncation() {
        // Build a tall full-body mesh with 6 vertical strips (simulating complex fur/limbs/silhouette)
        // so that on a 2560x1440 screen it spans > 1000px vertically AND produces > 4096 spans
        // (which previously got hard-cropped at 720px height and silently truncated at 4096 spans!).
        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut indices = Vec::new();
        for strip in 0..6u16 {
            let x0 = -0.55 + (strip as f32) * 0.20;
            let x1 = x0 + 0.10;
            let base = positions.len() as u16;
            positions.push([x0, 0.0, 0.0]);
            positions.push([x1, 0.0, 0.0]);
            positions.push([x1, 1.8, 0.0]);
            positions.push([x0, 1.8, 0.0]);
            for _ in 0..4 {
                normals.push([0.0, 0.0, -1.0]);
            }
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }

        let glb = build_test_glb(&positions, &normals, &indices);
        let mesh = RasterMesh::from_glb_bytes(&glb).expect("multi-strip GLB should parse");

        let mut slots: Vec<Option<RasterMesh>> = vec![None; 64];
        slots[20] = Some(mesh);

        // Close camera so the 1.8m mesh fills ~1100px of the 2560x1440 screen.
        let cam = SceneCamera {
            pos: [0.0, -2.2, 0.9],
            fov_deg: 50.0,
            right: [1.0, 0.0, 0.0],
            time_hr: 12.0,
            forward: [0.0, 1.0, 0.0],
            fog_density: 0.0,
            up: [0.0, 0.0, 1.0],
            sun_elev: 0.0,
        };
        let inst = Instance::new(20, viper::Vec3::new(0.0, 0.0, 0.0), 1.0);

        let mut rast = Rasterizer::new();
        let region = rast
            .render_scene(&slots, &cam, &[inst], 2560, 1440)
            .expect("2560x1440 full-body mesh should render");
        assert!(
            region.height > 900,
            "expected full-body height > 900px at 1440p (must not clamp to 720px), got {}",
            region.height
        );

        let rw = region.width as usize;
        let mut last_opaque_row = 0u32;
        let mut spans = Vec::new();
        for ry in 0..region.height {
            let row = &rast.depth[(ry as usize) * rw..(ry as usize + 1) * rw];
            if row.iter().any(|d| d.is_finite()) {
                last_opaque_row = ry;
            }
            extract_opaque_spans(row, ry, MAX_SPANS_PER_FRAME, &mut spans);
        }

        assert!(
            spans.len() > 4096,
            "test fixture should exceed old 4096 span cap, got {}",
            spans.len()
        );
        let max_span_row = spans.iter().map(|&(ry, _, _)| ry).max().unwrap_or(0);
        assert_eq!(
            max_span_row, last_opaque_row,
            "bottom scanline ({last_opaque_row}) was truncated (max emitted span row = {max_span_row})"
        );
    }

    #[test]
    fn near_plane_straddling_triangle_clips_instead_of_dropping() {
        // One vertex behind camera near plane (z = -0.5 relative to cam), two vertices in front (z = +2.0).
        let positions = [
            [-0.8, 0.0, 0.0],
            [0.8, 0.0, 0.0],
            [0.0, 1.6, 2.5],
        ];
        let normals = [[0.0, 0.0, -1.0]; 3];
        let indices = [0u16, 1, 2];
        let glb = build_test_glb(&positions, &normals, &indices);
        let mesh = RasterMesh::from_glb_bytes(&glb).unwrap();

        let mut slots: Vec<Option<RasterMesh>> = vec![None; 64];
        slots[21] = Some(mesh);

        // Camera positioned so the triangle straddles cz = NEAR_Z (0.15m)
        let cam = SceneCamera {
            pos: [0.0, -0.5, 0.6],
            fov_deg: 60.0,
            right: [1.0, 0.0, 0.0],
            time_hr: 12.0,
            forward: [0.0, 1.0, 0.0],
            fog_density: 0.0,
            up: [0.0, 0.0, 1.0],
            sun_elev: 0.0,
        };
        let inst = Instance::new(21, viper::Vec3::new(0.0, 0.0, 0.0), 1.0);

        let mut rast = Rasterizer::new();
        let region = rast
            .render_scene(&slots, &cam, &[inst], 640, 360)
            .expect("near-plane straddling triangle must clip and render, not drop");
        let drawn = rast.depth.iter().filter(|d| d.is_finite()).count();
        assert!(
            drawn > 100,
            "expected clipped triangle to draw >100 pixels in {}x{}, got {drawn}",
            region.width,
            region.height
        );
    }
}
