//! Spawning peds and objects. [`Entity::delete`] removes them again.

use alloc::vec::Vec;

use viper_rt::engine::{self, Pool};
use viper_rt::layout::game::archetype;
use viper_rt::math::Vec3;
use viper_rt::sys;

use crate::{Entity, EntityKind, Error, Game, Model, Object, Ped, Result};

/// The peds and objects this mod spawned that may still exist, `(address, slot)`: what
/// [`Entity::delete`] removes without the game's checks for its own population.
static SPAWNED: sys::Mutex<Vec<(usize, u32)>> = sys::Mutex::new(Vec::new());

/// Notes an entity this mod spawned (forgetting the ones that are gone).
fn mark_spawned(ptr: usize, slot: u32) {
    let mut s = SPAWNED.lock();
    s.retain(|&(p, sl)| Pool::Peds.slot_of(p) == Some(sl) || Pool::Objects.slot_of(p) == Some(sl));
    s.push((ptr, slot));
}

/// Whether this mod spawned the entity at `ptr` in `slot`; forgets it if so.
pub(crate) fn take_spawned(ptr: usize, slot: u32) -> bool {
    let mut s = SPAWNED.lock();
    match s.iter().position(|&e| e == (ptr, slot)) {
        Some(i) => {
            s.swap_remove(i);
            true
        }
        None => false,
    }
}

impl Game<'_> {
    /// Spawns a ped of a ped model at `at`, facing `heading` (radians), and returns it. It is put
    /// in the model's default outfit as soon as that has streamed in (usually within a few frames);
    /// until then it has nothing to draw.
    ///
    /// If the model isn't in memory VIper requests it and returns [`Error::ModelStreaming`];
    /// returned from an action, that makes VIper retry the action until the model is in or
    /// `viper.model_wait_ms` has passed.
    pub fn spawn_ped(&self, model: Model, at: Vec3, heading: f32) -> Result<Ped<'_>> {
        if !at.is_finite() || !heading.is_finite() {
            return Err(Error::InvalidArgument("position and heading must be finite"));
        }
        let info = engine::lookup_model(model.hash()).ok_or(Error::UnknownModel)?;
        if info.kind != archetype::TYPE_PED {
            return Err(Error::WrongModelKind);
        }
        self.ensure_loaded(model, info)?;
        let ptr = engine::create_ped(info.id, at, heading);
        self.spawned(model);
        let ped = Ped::from_ptr(ptr).ok_or(Error::Refused("ped creation"))?;
        mark_spawned(ptr, ped.slot);
        // A ped made from the model alone has no outfit (nothing to draw): give it the model's
        // default outfit once that has streamed in.
        self.defer_dress(ptr, ped.slot, model);
        crate::log!("spawned ped {model} at ({:.1}, {:.1}, {:.1})", at.x, at.y, at.z);
        Ok(ped)
    }
}

impl Game<'_> {
    /// Spawns an object (a prop) of an object model at `at`, facing `heading` (radians).
    ///
    /// The model's data must be in memory: in practice, a prop of the same model is in the world
    /// near the player (see [`Game::objects_near`]); otherwise [`Error::ModelNotLoaded`]. (Props
    /// don't stream through model requests; loading an arbitrary prop model isn't supported yet.)
    pub fn spawn_object(&self, model: Model, at: Vec3, heading: f32) -> Result<Object<'_>> {
        if !at.is_finite() || !heading.is_finite() {
            return Err(Error::InvalidArgument("position and heading must be finite"));
        }
        let info = engine::lookup_model(model.hash()).ok_or(Error::UnknownModel)?;
        if info.kind == archetype::TYPE_PED || info.kind == archetype::TYPE_VEHICLE {
            return Err(Error::WrongModelKind);
        }
        // Props aren't streamed through model requests: their data is in memory when an object of
        // the same model is in the world with its drawable (or, for the few models the model store
        // tracks, when it says so).
        if !engine::model_loaded(info.id) && engine::object_model_in_use(model.hash()).is_none() {
            return Err(Error::ModelNotLoaded);
        }
        let ptr = engine::create_object(model.hash(), at, heading);
        let obj = Pool::Objects
            .slot_of(ptr)
            .filter(|_| ptr != 0)
            .map(|slot| Object::from_entity(Entity::known(ptr, slot, EntityKind::Object)))
            .ok_or(Error::Refused("object creation"))?;
        mark_spawned(ptr, obj.slot());
        crate::log!("spawned object {model} at ({:.1}, {:.1}, {:.1})", at.x, at.y, at.z);
        Ok(obj)
    }

    /// Like [`Game::spawn_object`], but standing on the ground below (or above) `at`: on loaded
    /// collision if there is some, else on the terrain height map.
    pub fn spawn_object_on_ground(&self, model: Model, at: Vec3, heading: f32) -> Result<Object<'_>> {
        let z = engine::ground_z(Vec3::new(at.x, at.y, at.z + 2.0))
            .or_else(|| engine::terrain_height(at.x, at.y))
            .unwrap_or(at.z);
        self.spawn_object(model, Vec3::new(at.x, at.y, z), heading)
    }

    /// The peds within `radius` metres of `center` other than the player, nearest first (none for
    /// a negative radius). [`Game::entities_near`] does this for any kind.
    pub fn peds_near(&self, center: Vec3, radius: f32) -> Vec<Ped<'_>> {
        let me = engine::local_ped();
        self.entities_near(EntityKind::Ped, center, radius)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e.address() != me)
            .filter_map(|e| e.as_ped())
            .collect()
    }

    /// The objects within `radius` metres of `center`, nearest first (none for a negative radius).
    pub fn objects_near(&self, center: Vec3, radius: f32) -> Vec<Object<'_>> {
        self.entities_near(EntityKind::Object, center, radius)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|e| e.as_object())
            .collect()
    }
}
