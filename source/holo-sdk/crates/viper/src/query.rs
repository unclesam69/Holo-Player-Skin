//! World queries and physics: line probes (what a ray hits), forces, waking a physics body.
//!
//! [`Game::raycast`] runs the game's own line probe at once and answers in the same call. It only
//! finds collision that is loaded: right after a load (or during a cutscene) the world around the
//! player may have none yet. The game's queued probes are not offered: the game discards a queued
//! result that isn't read within a frame or so, and actions run less often than frames.

use viper_rt::command::{self as raw, Args, Handle};
use viper_rt::layout::game as cmd;
use viper_rt::math::Vec3;

use crate::{Entity, Error, Game, Result};

/// What a probe can hit: a set of the game's collision kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Hits(pub u32);

impl Hits {
    /// The map: ground, buildings, static scenery (seen in the game).
    pub const MAP: Hits = Hits(1);
    /// Vehicles (seen in the game).
    pub const VEHICLES: Hits = Hits(2);
    /// Peds: their capsules and ragdolls (seen in the game).
    pub const PEDS: Hits = Hits(4 | 8);
    /// Objects and props (seen in the game).
    pub const OBJECTS: Hits = Hits(16);
    /// Every kind the game knows.
    pub const EVERYTHING: Hits = Hits(u32::MAX);
}

impl core::ops::BitOr for Hits {
    type Output = Hits;
    fn bitor(self, o: Hits) -> Hits {
        Hits(self.0 | o.0)
    }
}

/// Where a probe hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit<'g> {
    pub position: Vec3,
    /// The surface normal at the hit (unit length).
    pub normal: Vec3,
    /// The entity hit, if it was a ped, vehicle or object (`None` for the map).
    pub entity: Option<Entity<'g>>,
}

#[repr(C, align(16))]
struct V4([f32; 4]);

fn check_segment(from: Vec3, to: Vec3) -> Result<()> {
    if !from.is_finite() || !to.is_finite() {
        return Err(Error::InvalidArgument("the ends must be finite"));
    }
    if from.distance(to) > 5000.0 {
        return Err(Error::InvalidArgument("probes are at most 5 km long"));
    }
    Ok(())
}

fn skip_handle(ignore: Option<&Entity<'_>>) -> Result<Handle> {
    match ignore {
        Some(e) => e.handle(),
        None => Ok(Handle::NONE),
    }
}

/// Reads probe `test`: (status, hit). Status 0 none, 1 running, 2 done (then freed).
fn read<'g>(g: &'g Game<'_>, test: i32) -> (i32, Option<RayHit<'g>>) {
    let mut hit = 0u32;
    let (mut end, mut normal) = (V4([0.0; 4]), V4([0.0; 4]));
    let mut ent = Handle::NONE;
    let mut r = Args::new();
    r.i32(test).ptr(&mut hit).ptr(&mut end).ptr(&mut normal).ptr(&mut ent).bool(false);
    // SAFETY: (i32, bool*, Vec3*, Vec3*, Handle*, bool) -> i32; the vectors are 16-aligned.
    let status = unsafe { raw::call(&cmd::GET_SHAPE_TEST_RESULT, &r, 1) }.i32();
    if status != 2 || hit == 0 {
        return (status, None);
    }
    let v = |q: &V4| Vec3::new(q.0[0], q.0[1], q.0[2]);
    let entity = if ent.is_none() { None } else { g.entity_from_handle(ent).ok() };
    (
        status,
        Some(RayHit {
            position: v(&end),
            normal: v(&normal),
            entity,
        }),
    )
}

impl Game<'_> {
    /// What a straight line from `from` to `to` hits first, ignoring `ignore` (say, the player).
    /// `Ok(None)` if nothing is in the way (or the collision there isn't loaded).
    pub fn raycast(&self, from: Vec3, to: Vec3, hits: Hits, ignore: Option<&Entity<'_>>) -> Result<Option<RayHit<'_>>> {
        check_segment(from, to)?;
        let mut a = Args::new();
        a.vec3(from).vec3(to).u32(hits.0).handle(skip_handle(ignore)?).u32(0);
        // SAFETY: (Vec3, Vec3, i32, Handle, i32) -> i32, per the table entry.
        let test = unsafe { raw::call(&cmd::START_SHAPE_TEST_LOS_PROBE_SYNC, &a, 1) }.i32();
        if test == 0 {
            return Err(Error::Refused("the game has no free shape test"));
        }
        match read(self, test) {
            (2, hit) => Ok(hit),
            _ => Err(Error::Refused("the probe gave no result")),
        }
    }
}

/// How [`Entity::apply_force`] pushes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Force {
    /// A force applied over this frame (mass matters).
    Force = 0,
    /// An instant change of momentum.
    Impulse = 1,
    /// A force, without making the entity spin.
    ForceNoSpin = 2,
    /// An impulse, without making the entity spin.
    ImpulseNoSpin = 3,
}

impl<'g> Entity<'g> {
    /// Wakes the entity's physics body: a body at rest ignores velocity changes and pushes until
    /// woken. Peds, vehicles and objects with a physics body only.
    pub fn activate_physics(&self) -> Result<()> {
        let h = self.handle()?;
        let mut a = Args::new();
        a.handle(h);
        // SAFETY: (Handle).
        unsafe { raw::call(&cmd::ACTIVATE_PHYSICS, &a, 0) };
        Ok(())
    }

    /// Pushes the entity with `force` (world axes, or the entity's own axes if `relative`),
    /// applied at `offset` from its centre (entity axes). Needs a physics body; nothing happens
    /// without one.
    pub fn apply_force(&self, kind: Force, force: Vec3, offset: Vec3, relative: bool) -> Result<()> {
        if !force.is_finite() || !offset.is_finite() || force.length() > 1.0e6 {
            return Err(Error::InvalidArgument("the force must be finite"));
        }
        let h = self.handle()?;
        let mut a = Args::new();
        // (entity, kind, force, offset, component, dirRelative, ignoreUp, forceRelative, _, _)
        a.handle(h).u32(kind as u32).vec3(force).vec3(offset).i32(0).bool(relative).bool(false).bool(relative).bool(false).bool(true);
        // SAFETY: (Handle, i32, Vec3, Vec3, i32, bool x5).
        unsafe { raw::call(&cmd::APPLY_FORCE_TO_ENTITY, &a, 0) };
        Ok(())
    }
}

impl<'g> Entity<'g> {
    /// How opaque the entity is drawn: 255 opaque (the default), 0 invisible.
    pub fn alpha(&self) -> Result<u8> {
        let mut a = Args::new();
        a.handle(self.handle()?);
        // SAFETY: (Handle) -> i32.
        Ok(unsafe { raw::call(&cmd::GET_ENTITY_ALPHA, &a, 1) }.i32().clamp(0, 255) as u8)
    }

    /// Draws the entity see-through: 255 opaque, 0 invisible (it still collides). The game keeps up
    /// to 96 entities with a changed alpha at a time; [`Entity::reset_alpha`] gives one back.
    pub fn set_alpha(&self, alpha: u8) -> Result<()> {
        let mut a = Args::new();
        a.handle(self.handle()?).i32(alpha as i32).bool(false);
        // SAFETY: (Handle, i32, bool).
        unsafe { raw::call(&cmd::SET_ENTITY_ALPHA, &a, 0) };
        Ok(())
    }

    /// Draws the entity normally again (the alpha reads 255 again from the next frame).
    pub fn reset_alpha(&self) -> Result<()> {
        let mut a = Args::new();
        a.handle(self.handle()?);
        // SAFETY: (Handle).
        unsafe { raw::call(&cmd::RESET_ENTITY_ALPHA, &a, 0) };
        Ok(())
    }
}

impl Game<'_> {
    /// The water surface height at `at`'s x/y (sea, lakes, rivers), or `None` where there is no
    /// water, or the world there isn't loaded.
    pub fn water_height(&self, at: Vec3) -> Result<Option<f32>> {
        if !at.is_finite() {
            return Err(Error::InvalidArgument("the point must be finite"));
        }
        let mut h = V4([f32::NAN; 4]);
        let mut a = Args::new();
        a.vec3(at).ptr(&mut h);
        // SAFETY: (Vec3, f32*) -> bool.
        let found = unsafe { raw::call(&cmd::GET_WATER_HEIGHT, &a, 1) }.bool();
        Ok((found && h.0[0].is_finite()).then_some(h.0[0]))
    }
}
