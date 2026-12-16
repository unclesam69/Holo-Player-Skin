//! Entities of every kind, the game's script handles, and world queries.
//!
//! [`Entity`] is a generation-checked handle to any ped, vehicle, object or building: like
//! [`Ped`] and [`Vehicle`] it re-checks that the entity still exists (the same pool slot, the same
//! generation) before every use, and returns [`Error::EntityGone`] once it doesn't.

use alloc::vec::Vec;
use core::marker::PhantomData;

use viper_rt::engine::{self, Pool};
use viper_rt::math::{self, Rotation, Vec3};


use crate::{Error, Game, Model, Ped, Result, Vehicle};

/// What kind of entity a handle points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntityKind {
    Ped,
    Vehicle,
    /// A prop, door, pickup or other object.
    Object,
    /// A static map piece.
    Building,
}

impl EntityKind {
    fn pool(self) -> Pool {
        match self {
            EntityKind::Ped => Pool::Peds,
            EntityKind::Vehicle => Pool::Vehicles,
            EntityKind::Object => Pool::Objects,
            EntityKind::Building => Pool::Buildings,
        }
    }

    fn of(pool: Pool) -> Option<Self> {
        match pool {
            Pool::Peds => Some(EntityKind::Ped),
            Pool::Vehicles => Some(EntityKind::Vehicle),
            Pool::Objects => Some(EntityKind::Object),
            Pool::Buildings => Some(EntityKind::Building),
            Pool::VehicleModels => None,
        }
    }

    /// Every kind, in pool order.
    pub const ALL: [EntityKind; 4] = [EntityKind::Ped, EntityKind::Vehicle, EntityKind::Object, EntityKind::Building];
}

/// The game's own 16-byte handle for an entity: what its script commands take and return. Pass
/// it to a command that takes an entity ([`Entity::handle`] makes one); turn one a command returned
/// back into an entity with [`Game::entity_from_handle`].
pub use viper_rt::command::Handle as ScriptHandle;

/// How full one entity pool is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolStats {
    pub kind: EntityKind,
    /// Live entities.
    pub count: usize,
    /// Slots.
    pub capacity: usize,
}

/// Any entity in the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entity<'g> {
    ptr: usize,
    slot: u32,
    kind: EntityKind,
    _game: PhantomData<&'g ()>,
}

impl<'g> Entity<'g> {
    /// The entity at a game address, if it is a live entity of a kind VIper knows.
    pub(crate) fn from_ptr(ptr: usize) -> Option<Self> {
        let (pool, slot) = engine::entity_slot(ptr)?;
        Some(Self {
            ptr,
            slot,
            kind: EntityKind::of(pool)?,
            _game: PhantomData,
        })
    }

    /// An entity known to be in `kind`'s pool at `slot`.
    pub(crate) fn known(ptr: usize, slot: u32, kind: EntityKind) -> Self {
        Self {
            ptr,
            slot,
            kind,
            _game: PhantomData,
        }
    }

    pub fn kind(&self) -> EntityKind {
        self.kind
    }

    /// Whether the entity still exists.
    pub fn is_alive(&self) -> bool {
        self.kind.pool().slot_of(self.ptr) == Some(self.slot)
    }

    pub(crate) fn live(&self) -> Result<usize> {
        if self.is_alive() {
            Ok(self.ptr)
        } else {
            Err(Error::EntityGone)
        }
    }

    /// The entity's address in game memory, for code that reads the game's structures itself. Only
    /// valid while [`Entity::is_alive`]; VIper's own methods check that for you.
    pub fn address(&self) -> usize {
        self.ptr
    }

    /// The pool slot and generation: together with the kind, unique among live entities.
    pub fn slot(&self) -> u32 {
        self.slot
    }

    pub fn position(&self) -> Result<Vec3> {
        // SAFETY: `live` checked the entity.
        Ok(unsafe { engine::position(self.live()?) })
    }

    /// Heading in radians (0 = north, counter-clockwise).
    pub fn heading(&self) -> Result<f32> {
        Ok(unsafe { engine::heading(self.live()?) })
    }

    /// The entity's orientation (pitch, roll, yaw in radians; yaw is the heading).
    pub fn rotation(&self) -> Result<Rotation> {
        Ok(math::rotation_of(self.basis()?))
    }

    /// The entity's axes in world space: right, forward, up.
    pub fn basis(&self) -> Result<[Vec3; 3]> {
        Ok(unsafe { engine::basis(self.live()?) })
    }

    /// The entity's velocity in m/s. [`Error::Refused`] if it has no physics (buildings).
    pub fn velocity(&self) -> Result<Vec3> {
        unsafe { engine::velocity(self.live()?) }.ok_or(Error::Refused("the entity has no physics"))
    }

    /// The entity's speed in m/s.
    pub fn speed(&self) -> Result<f32> {
        Ok(self.velocity()?.length())
    }

    /// Sets the entity moving at `v` m/s (world axes).
    pub fn set_velocity(&self, v: Vec3) -> Result<()> {
        if !v.is_finite() || v.length() > 300.0 {
            return Err(Error::InvalidArgument("the velocity must be finite and at most 300 m/s"));
        }
        if unsafe { engine::set_velocity(self.live()?, v) } {
            Ok(())
        } else {
            Err(Error::Refused("the entity has no physics"))
        }
    }

    /// Health and maximum health, as the game's scripts read them (a vehicle's body health; 1000
    /// for an undamaged car). Buildings have none.
    pub fn health(&self) -> Result<(f32, f32)> {
        let ptr = self.live()?;
        if self.kind == EntityKind::Building {
            return Err(Error::Refused("buildings have no health"));
        }
        // SAFETY: `live` checked the entity, and it is a ped, vehicle or object.
        Ok(unsafe { engine::health_and_max(ptr) })
    }

    pub fn model(&self) -> Result<Model> {
        Ok(Model::from_hash(unsafe { engine::model_of(self.live()?) }))
    }

    /// The distance to another entity, in metres.
    pub fn distance_to(&self, other: &Entity<'_>) -> Result<f32> {
        Ok(self.position()?.distance(other.position()?))
    }

    /// Moves the entity at once (vehicles with whoever is in them). `Error::Unsupported` for a
    /// kind of entity whose position setter VIper doesn't know.
    pub fn set_position(&self, to: Vec3) -> Result<()> {
        if !to.is_finite() {
            return Err(Error::InvalidArgument("position must be finite"));
        }
        let ptr = self.live()?;
        // SAFETY: `live` checked the entity; the setter is checked against known ones.
        if unsafe { engine::set_entity_position(ptr, to, true) } {
            Ok(())
        } else {
            Err(Error::Unsupported("moving this kind of entity"))
        }
    }

    /// Turns the entity to `heading` (radians, 0 = north, counter-clockwise).
    pub fn set_heading(&self, heading: f32) -> Result<()> {
        if !heading.is_finite() {
            return Err(Error::InvalidArgument("heading must be finite"));
        }
        let ptr = self.live()?;
        if unsafe { engine::set_entity_heading(ptr, math::wrap_angle(heading)) } {
            Ok(())
        } else {
            Err(Error::Unsupported("turning this kind of entity"))
        }
    }

    /// Whether the entity belongs to the world's population (ambient traffic and pedestrians, not
    /// a mission's or the player's).
    pub fn is_ambient(&self) -> Result<bool> {
        let ptr = self.live()?;
        Ok(matches!(self.kind, EntityKind::Ped | EntityKind::Vehicle) && unsafe { engine::is_ambient(ptr) })
    }

    /// Removes the entity from the world (the game finishes it shortly after). Never the player.
    /// Peds and objects this mod spawned: always. Vehicles: any vehicle no mission owns and with
    /// nobody but ambient people in it. Other peds: ambient people, when the game itself would
    /// remove them. Other objects and buildings: no. [`Error::Refused`] when it isn't removed (a
    /// mission or the player needs it).
    pub fn delete(self) -> Result<()> {
        let ptr = self.live()?;
        // SAFETY: `live` checked the entity; each call matches its kind.
        let done = match self.kind {
            EntityKind::Vehicle => unsafe { engine::delete_vehicle(ptr) },
            EntityKind::Ped if ptr == engine::local_ped() => return Err(Error::Refused("the player can't be removed")),
            EntityKind::Ped if crate::spawn::take_spawned(ptr, self.slot) => {
                unsafe { engine::delete_ped(ptr) };
                true
            }
            EntityKind::Ped => unsafe { engine::delete_ambient_ped(ptr) },
            EntityKind::Object if crate::spawn::take_spawned(ptr, self.slot) => {
                unsafe { engine::delete_object(ptr) };
                true
            }
            EntityKind::Object => return Err(Error::Refused("only objects this mod spawned can be removed")),
            EntityKind::Building => return Err(Error::Unsupported("removing buildings")),
        };
        if done {
            Ok(())
        } else {
            Err(Error::Refused("a mission or the player needs it"))
        }
    }

    /// The game's script handle for the entity (made for it if it had none, as the game's own
    /// commands do).
    pub fn handle(&self) -> Result<ScriptHandle> {
        let ptr = self.live()?;
        if self.kind == EntityKind::Building {
            return Err(Error::Refused("buildings have no script handle"));
        }
        // SAFETY: `live` checked the entity.
        let h = unsafe { engine::script_handle(ptr) };
        if h[0] == 0 {
            Err(Error::Refused("the entity has no script handle"))
        } else {
            Ok(ScriptHandle(h))
        }
    }

    /// The interior the entity is in (the game's interior id), `None` outside.
    pub fn interior(&self) -> Result<Option<u32>> {
        let h = self.handle()?;
        let mut a = viper_rt::command::Args::new();
        a.handle(h);
        // SAFETY: (Handle) -> i32, as the table entry documents.
        let id = unsafe { viper_rt::command::call(&viper_rt::layout::game::GET_INTERIOR_FROM_ENTITY, &a, 1) }.u32();
        Ok((id != 0).then_some(id))
    }

    /// The entity as a ped, if it is one.
    pub fn as_ped(&self) -> Option<Ped<'g>> {
        (self.kind == EntityKind::Ped).then(|| Ped::from_entity(*self))
    }

    /// The entity as a vehicle, if it is one.
    pub fn as_vehicle(&self) -> Option<Vehicle<'g>> {
        (self.kind == EntityKind::Vehicle).then(|| Vehicle::from_entity(*self))
    }

    /// The entity as an object, if it is one.
    pub fn as_object(&self) -> Option<Object<'g>> {
        (self.kind == EntityKind::Object).then_some(Object(*self))
    }
}

/// A prop, door, pickup or other object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Object<'g>(Entity<'g>);

impl<'g> core::ops::Deref for Object<'g> {
    type Target = Entity<'g>;
    fn deref(&self) -> &Entity<'g> {
        &self.0
    }
}

impl<'g> Object<'g> {
    /// An object from an entity known to be one.
    pub(crate) fn from_entity(ent: Entity<'g>) -> Self {
        Object(ent)
    }

    /// Whether the object is a pickup (something the player collects by walking over it).
    pub fn is_pickup(&self) -> Result<bool> {
        Ok(unsafe { engine::is_pickup(self.live()?) })
    }

    pub fn entity(&self) -> Entity<'g> {
        self.0
    }
}

/// Every live entity of `kind`.
fn all(kind: EntityKind) -> impl Iterator<Item = Entity<'static>> {
    let pool = kind.pool();
    pool.live()
        .into_iter()
        .filter_map(move |p| pool.slot_of(p).map(|slot| Entity::known(p, slot, kind)))
}

/// Entities of `kind` within `radius` of `center`, closest first, with their distance.
fn near(kind: EntityKind, center: Vec3, radius: f32, skip: &[usize]) -> Vec<(f32, Entity<'static>)> {
    let mut v: Vec<(f32, Entity<'static>)> = all(kind)
        .filter(|e| !skip.contains(&e.ptr))
        // SAFETY: `all` lists only live slots.
        .map(|e| (unsafe { engine::position(e.ptr) }.distance(center), e))
        .filter(|(d, _)| *d <= radius)
        .collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v
}

fn check_radius(radius: f32) -> Result<()> {
    if radius.is_nan() || radius < 0.0 {
        Err(Error::InvalidArgument("the radius must be >= 0"))
    } else {
        Ok(())
    }
}

impl<'r> Game<'r> {
    /// How full each entity pool is.
    pub fn pool_stats(&self) -> Vec<PoolStats> {
        EntityKind::ALL
            .iter()
            .map(|&kind| PoolStats {
                kind,
                count: kind.pool().count(),
                capacity: kind.pool().capacity(),
            })
            .collect()
    }

    /// Every entity of `kind` in the world.
    pub fn entities(&self, kind: EntityKind) -> Vec<Entity<'_>> {
        all(kind).collect()
    }

    /// Every ped in the world (the player included).
    pub fn peds(&self) -> Vec<Ped<'_>> {
        all(EntityKind::Ped).map(Ped::from_entity).collect()
    }

    /// Every vehicle in the world.
    pub fn vehicles(&self) -> Vec<Vehicle<'_>> {
        all(EntityKind::Vehicle).map(Vehicle::from_entity).collect()
    }

    /// Every object in the world.
    pub fn objects(&self) -> Vec<Object<'_>> {
        all(EntityKind::Object).map(Object).collect()
    }

    /// Every pickup in the world.
    pub fn pickups(&self) -> Vec<Object<'_>> {
        // SAFETY: `all` lists only live objects.
        all(EntityKind::Object)
            .filter(|o| unsafe { engine::is_pickup(o.ptr) })
            .map(Object)
            .collect()
    }

    /// Entities of `kind` within `radius` metres of `center`, closest first.
    pub fn entities_near(&self, kind: EntityKind, center: Vec3, radius: f32) -> Result<Vec<Entity<'_>>> {
        check_radius(radius)?;
        Ok(near(kind, center, radius, &[]).into_iter().map(|(_, e)| e).collect())
    }

    /// What the player-relative queries leave out: the player and the vehicle they are in.
    fn player_and_ride(&self) -> Result<(Vec3, [usize; 2])> {
        let me = self.player()?;
        let ride = me.vehicle()?.map_or(0, |v| v.entity().ptr);
        Ok((me.position()?, [me.entity().ptr, ride]))
    }

    fn around_player(&self, kind: EntityKind, radius: f32) -> Result<Vec<(f32, Entity<'_>)>> {
        check_radius(radius)?;
        let (here, skip) = self.player_and_ride()?;
        Ok(near(kind, here, radius, &skip))
    }

    /// Peds within `radius` metres of the player, closest first (not the player).
    pub fn nearby_peds(&self, radius: f32) -> Result<Vec<Ped<'_>>> {
        Ok(self
            .around_player(EntityKind::Ped, radius)?
            .into_iter()
            .map(|(_, e)| Ped::from_entity(e))
            .collect())
    }

    /// Vehicles within `radius` metres of the player, closest first (not the one the player is in).
    pub fn nearby_vehicles(&self, radius: f32) -> Result<Vec<Vehicle<'_>>> {
        Ok(self
            .around_player(EntityKind::Vehicle, radius)?
            .into_iter()
            .map(|(_, e)| Vehicle::from_entity(e))
            .collect())
    }

    /// Objects within `radius` metres of the player, closest first.
    pub fn nearby_objects(&self, radius: f32) -> Result<Vec<Object<'_>>> {
        Ok(self
            .around_player(EntityKind::Object, radius)?
            .into_iter()
            .map(|(_, e)| Object(e))
            .collect())
    }

    /// The closest ped to the player within `radius` metres (not the player).
    pub fn closest_ped(&self, radius: f32) -> Result<Ped<'_>> {
        self.nearby_peds(radius)?.into_iter().next().ok_or(Error::NotFound)
    }

    /// The closest vehicle to the player within `radius` metres (not the one the player is in).
    pub fn closest_vehicle(&self, radius: f32) -> Result<Vehicle<'_>> {
        self.nearby_vehicles(radius)?.into_iter().next().ok_or(Error::NotFound)
    }

    /// The closest object to the player within `radius` metres.
    pub fn closest_object(&self, radius: f32) -> Result<Object<'_>> {
        self.nearby_objects(radius)?.into_iter().next().ok_or(Error::NotFound)
    }

    /// The entity behind a script handle (one a script command returned, say).
    /// [`Error::EntityGone`] if it no longer exists.
    pub fn entity_from_handle(&self, handle: ScriptHandle) -> Result<Entity<'_>> {
        if handle.is_none() {
            return Err(Error::InvalidArgument("the handle is empty"));
        }
        Entity::from_ptr(engine::entity_from_script_handle(handle.0)).ok_or(Error::EntityGone)
    }
}
