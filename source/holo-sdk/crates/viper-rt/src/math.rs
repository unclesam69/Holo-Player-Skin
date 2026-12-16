//! A small 3D vector and the game's heading convention.
//!
//! World axes: x east, y north, z up. A heading is in radians, counter-clockwise from north; its
//! forward vector is `(-sin h, cos h, 0)`.

use core::ops::{Add, Mul, Neg, Sub};

/// A position or direction in world space (metres).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3::new(0.0, 0.0, 0.0);
    pub const UP: Vec3 = Vec3::new(0.0, 0.0, 1.0);

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn dot(self, o: Vec3) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    pub fn length(self) -> f32 {
        libm::sqrtf(self.dot(self))
    }

    pub fn distance(self, o: Vec3) -> f32 {
        (self - o).length()
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

impl Add for Vec3 {
    type Output = Vec3;
    fn add(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}
impl Sub for Vec3 {
    type Output = Vec3;
    fn sub(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}
impl Mul<f32> for Vec3 {
    type Output = Vec3;
    fn mul(self, k: f32) -> Vec3 {
        Vec3::new(self.x * k, self.y * k, self.z * k)
    }
}
impl Neg for Vec3 {
    type Output = Vec3;
    fn neg(self) -> Vec3 {
        Vec3::new(-self.x, -self.y, -self.z)
    }
}

/// Wraps an angle to `(-π, π]`.
pub fn wrap_angle(a: f32) -> f32 {
    use core::f32::consts::{PI, TAU};
    let mut a = libm::fmodf(a, TAU);
    if a <= -PI {
        a += TAU;
    } else if a > PI {
        a -= TAU;
    }
    a
}

/// The ground-plane forward vector of a heading.
pub fn forward(heading: f32) -> Vec3 {
    Vec3::new(-libm::sinf(heading), libm::cosf(heading), 0.0)
}

/// The heading of a forward vector (its z is ignored).
pub fn heading_of(forward: Vec3) -> f32 {
    wrap_angle(libm::atan2f(-forward.x, forward.y))
}

/// Rows right, forward, up of an upright entity facing `heading`.
pub fn basis(heading: f32) -> [Vec3; 3] {
    let (s, c) = (libm::sinf(heading), libm::cosf(heading));
    [Vec3::new(c, s, 0.0), Vec3::new(-s, c, 0.0), Vec3::UP]
}

/// An orientation as angles in radians: `pitch` (nose up, about the right axis), `roll` (right side
/// down, about the forward axis) and `yaw` (the heading, see [`heading_of`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rotation {
    pub pitch: f32,
    pub roll: f32,
    pub yaw: f32,
}

/// The rotation of matrix rows right, forward, up. Yaw is applied first, then pitch, then roll, so
/// `rotation_of(basis(h))` is `(0, 0, h)`.
pub fn rotation_of([right, forward, up]: [Vec3; 3]) -> Rotation {
    let pitch = libm::asinf(forward.z.clamp(-1.0, 1.0));
    // Near straight up or down the heading comes from the up vector instead.
    let yaw = if forward.x.abs() + forward.y.abs() > 1e-4 {
        heading_of(forward)
    } else {
        heading_of(Vec3::new(up.x, up.y, 0.0) * -forward.z.signum())
    };
    let roll = libm::atan2f(-right.z, up.z);
    Rotation { pitch, roll, yaw }
}

/// The rotation (no roll) that looks from `from` towards `to`.
pub fn look_rotation(from: Vec3, to: Vec3) -> Rotation {
    let d = to - from;
    let flat = libm::sqrtf(d.x * d.x + d.y * d.y);
    let yaw = if flat > 1e-6 { heading_of(d) } else { 0.0 };
    Rotation { pitch: libm::atan2f(d.z, flat), roll: 0.0, yaw }
}

/// The unit vector a rotation looks along (its roll doesn't change it).
pub fn look_direction(r: Rotation) -> Vec3 {
    let c = libm::cosf(r.pitch);
    Vec3::new(-libm::sinf(r.yaw) * c, libm::cosf(r.yaw) * c, libm::sinf(r.pitch))
}

/// Orthonormal `[right, forward, up]` rows for a [`Rotation`] (inverse of [`rotation_of`]).
pub fn basis_of(r: Rotation) -> [Vec3; 3] {
    let (sp, cp) = (libm::sinf(r.pitch), libm::cosf(r.pitch));
    let (sy, cy) = (libm::sinf(r.yaw), libm::cosf(r.yaw));
    let (sr, cr) = (libm::sinf(r.roll), libm::cosf(r.roll));
    let fwd = Vec3::new(-sy * cp, cy * cp, sp);
    let right0 = Vec3::new(cy, sy, 0.0);
    let up0 = Vec3::new(sy * sp, -cy * sp, cp);
    let right = right0 * cr - up0 * sr;
    let up = right0 * sr + up0 * cr;
    [right, fwd, up]
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::{FRAC_PI_2, PI};

    #[test]
    fn rotation_of_rows() {
        let r = rotation_of(basis(0.7));
        assert!(close(r.yaw, 0.7) && close(r.pitch, 0.0) && close(r.roll, 0.0));
        // Facing north, nose up 30°: forward (0, cos, sin), up (0, -sin, cos).
        let a = 30f32.to_radians();
        let (s, c) = (libm::sinf(a), libm::cosf(a));
        let r = rotation_of([Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, c, s), Vec3::new(0.0, -s, c)]);
        assert!(close(r.pitch, a) && close(r.yaw, 0.0) && close(r.roll, 0.0));
        // Facing north, rolled right side down 20°: right (cos, 0, -sin), up (sin, 0, cos).
        let b = 20f32.to_radians();
        let (s, c) = (libm::sinf(b), libm::cosf(b));
        let r = rotation_of([Vec3::new(c, 0.0, -s), Vec3::new(0.0, 1.0, 0.0), Vec3::new(s, 0.0, c)]);
        assert!(close(r.roll, b) && close(r.pitch, 0.0) && close(r.yaw, 0.0));
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn heading_round_trip() {
        for h in [0.0, 0.5, FRAC_PI_2, -2.0, PI] {
            assert!(close(wrap_angle(heading_of(forward(h)) - h), 0.0), "{h}");
        }
        // North is heading 0; west is +90°.
        assert!(close(heading_of(Vec3::new(0.0, 1.0, 0.0)), 0.0));
        assert!(close(heading_of(Vec3::new(-1.0, 0.0, 0.0)), FRAC_PI_2));
    }

    #[test]
    fn basis_is_orthonormal_and_matches_forward() {
        let [r, f, u] = basis(1.1);
        assert!(close(r.dot(f), 0.0) && close(r.dot(u), 0.0) && close(f.dot(u), 0.0));
        assert!(close(r.length(), 1.0) && close(f.length(), 1.0));
        assert!((f - forward(1.1)).length() < 1e-6);
    }

    #[test]
    fn look_rotation_points_along_the_line() {
        let r = look_rotation(Vec3::new(1.0, 1.0, 1.0), Vec3::new(1.0, 5.0, 5.0));
        assert!(close(r.yaw, 0.0) && close(r.pitch, core::f32::consts::FRAC_PI_4) && r.roll == 0.0);
        // Level, looking west for the heading.
        let r = look_rotation(Vec3::new(0.0, 0.0, 10.0), Vec3::new(-3.0, 0.0, 10.0));
        assert!(close(r.yaw, FRAC_PI_2) && close(r.pitch, 0.0));
        let r = look_rotation(Vec3::new(0.0, 0.0, 10.0), Vec3::ZERO);
        assert!(close(r.pitch, -FRAC_PI_2));
        let r = Rotation { pitch: 0.4, roll: 0.0, yaw: -2.0 };
        let back = look_rotation(Vec3::ZERO, look_direction(r));
        assert!(close(back.pitch, 0.4) && close(back.yaw, -2.0) && close(look_direction(r).length(), 1.0));
    }

    #[test]
    fn vector_ops() {
        let a = Vec3::new(1.0, 2.0, 2.0);
        assert!(close(a.length(), 3.0));
        assert_eq!(a + a * 2.0 - a, a * 2.0);
        assert!(close(a.distance(Vec3::ZERO), 3.0));
        assert!(!Vec3::new(f32::NAN, 0.0, 0.0).is_finite());
        assert!(close(wrap_angle(3.0 * PI), PI));
    }
}
