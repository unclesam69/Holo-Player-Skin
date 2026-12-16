//! The game, as actions see it.
//!
//! [`Game`] is a token: actions receive `&Game`, and only the runtime can make one, inside the hook
//! on the game's cheat-input handler, on VIper's home thread (see `runtime`). Every handle ([`Player`], [`Ped`], [`Vehicle`]) borrows from it, so a handle can't
//! be kept past the action that obtained it, and each handle re-checks that its entity still exists
//! before every use.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::marker::PhantomData;
use core::ops::Deref;

use viper_rt::engine::{self, Pool, VehicleParams};
use viper_rt::layout::game::{archetype, damage, vehicle_params, SEAT_DRIVER, WANTED_MAX_LEVEL as MAX_WANTED_LEVEL};
use viper_rt::math::{self, Vec3};

use crate::entity::{Entity, EntityKind};
use crate::{Error, Model, Result, Weapon};

/// How long a given weapon may take to appear in the inventory before the draw is abandoned.
const ARM_TIMEOUT_MS: u64 = 6000;
/// How long deferred seating may wait for the vehicle (and the game's seat checks) before it gives up.
const SEAT_TIMEOUT_MS: u64 = 5000;
/// How long after spawning a vehicle (finalized into the scene and physics by then) the player is
/// seated in it. Seating sooner can get the game's seat command to
/// run (it clears the player's tasks first) and still not seat them, leaving them unable to move
/// (issue #7); 1.5 s after spawning has seated reliably.
const SEAT_SETTLE_MS: u64 = 1500;
/// The time between the steps of unloading a movie (the game may still draw it for a frame or two).
const MOVIE_RELEASE_STEP_MS: u64 = 1000;
/// How often invincibility is checked and re-applied if the game changed it.
const INVINCIBLE_CHECK_MS: u64 = 1000;
const NO_DAMAGE: [f32; damage::TYPES] = [0.0; damage::TYPES];

/// Work that outlives one action: params the world still points at, weapons waiting to be drawn.
#[derive(Default)]
#[doc(hidden)]
pub struct State {
    vehicle_params: Vec<PendingVehicle>,
    arming: Vec<Arming>,
    seating: Vec<PendingSeat>,
    invincible: Option<Invincible>,
    abilities: Abilities,
    world: World,
    teleport: Option<Teleport>,
    pub(crate) scheduler: crate::schedule::Scheduler,
    /// The command handlers found in the running game, `(hash, rva)` by hash; built on first use.
    pub(crate) command_index: Option<Vec<(u64, u32)>>,
    /// This mod's metadata.
    pub(crate) info: crate::registry::ModInfo,
    pub(crate) models: crate::streaming::Models,
    following: Vec<Follow>,
    /// Movies being unloaded, a step about every second (see `viper_rt::ui::Release`).
    pub(crate) releasing: Vec<(viper_rt::ui::Release, u64)>,
    /// A hot-reload host is stopping this copy of the mod: movies are parked for the next copy,
    /// not released (see `viper_rt::ui::Movie::park`).
    pub(crate) unloading: bool,
    /// Spawned peds waiting for their model's default outfit (see [`Game::spawn_ped`]).
    pub(crate) dressing: Vec<crate::appearance::PendingDress>,
    /// Labels whose text a mod replaced, with the room the original text had.
    text_room: Vec<(u32, usize)>,
    /// Player model changes: the player's own ped, and the ped VIper made the player.
    pub(crate) player_swap: crate::player_ped::Swap,
    pub(crate) storage: crate::storage::Storage,
    pub(crate) profiler: crate::profile::Profiler,
    pub(crate) events: crate::events::EventState,
    /// Runtime texture requests and the image files the game may still read for them.
    pub(crate) textures: Vec<(i32, Vec<u8>)>,
    /// Images on screen: `(id, img:// path, where)`.
    pub(crate) images: Vec<(u32, alloc::string::String, crate::textures::ImageRect)>,
    /// A text prompt asked for ([`Game::ask_text`]), and whether one is on screen.
    pub(crate) prompt_request: Option<crate::prompt::Request>,
    pub(crate) prompt_open: bool,
    pub(crate) prompt_cancel: bool,
    /// A mod asked for its menu to be opened ([`Game::open_menu`]).
    pub(crate) menu_request: bool,
    /// When false (the default), the menu runtime disables conflicting game controls while the
    /// menu is open so pressing Up doesn't open the phone.
    pub(crate) menu_allow_game_input: bool,
    /// Context button prompts ([`crate::button_prompt`]).
    pub(crate) button_prompts: crate::button_prompt::Prompts,
    /// This mod's speech styles and send rate ([`crate::speech`]).
    pub(crate) speech_sender: crate::speech::Sender,
}

/// A point blip kept on an entity: moved to it on every hook call.
pub(crate) struct Follow {
    pub(crate) blip: u32,
    pub(crate) ent: usize,
    pub(crate) slot: u32,
    pub(crate) pool: Pool,
}

/// World settings a mod holds: missions and other game systems reset them, so they are re-applied.
#[derive(Default)]
struct World {
    clock_frozen: bool,
    weather: Option<u32>,
    time_scale: Option<f32>,
    checked: u64,
}

/// A teleport waiting for the ground under its destination to load.
struct Teleport {
    ped: usize,
    slot: u32,
    x: f32,
    y: f32,
    /// The height the player waits at.
    high: f32,
    since: u64,
}

/// How long a teleport waits for the ground to load before leaving the player where they are.
const TELEPORT_WAIT_MS: u64 = 5000;

/// Player abilities set by a mod, kept on the player's current ped: the game resets some of them
/// (a new ped after a death, ped events), so they are re-applied.
#[derive(Default)]
struct Abilities {
    infinite_ammo: bool,
    infinite_stamina: bool,
    /// Sprint multiplier, when set.
    run: Option<f32>,
    /// Weapon carry limits lifted ([`Player::set_weapon_slot_limit`]`(false)`).
    carry_lifted: bool,
    /// Ragdoll disabled ([`Player::set_can_ragdoll`]`(false)`).
    no_ragdoll: bool,
    /// The ped they were last applied to, and when.
    ped: usize,
    slot: u32,
    checked: u64,
}

impl Abilities {
    fn any(&self) -> bool {
        self.infinite_ammo || self.infinite_stamina || self.run.is_some() || self.carry_lifted || self.no_ragdoll
    }

    /// Applies what is on to `ped` (live).
    unsafe fn apply(&self, ped: usize) {
        if self.infinite_ammo {
            engine::set_infinite_ammo(ped, true);
        }
        if self.infinite_stamina && !engine::infinite_stamina(ped) {
            engine::set_infinite_stamina(ped, true);
        }
        if let Some(m) = self.run {
            engine::set_run_multiplier(ped, m);
        }
        if self.carry_lifted && engine::carry_limits_lifted(ped) == Some(false) {
            engine::set_carry_limits_lifted(ped, true);
            crate::log!("weapon slot limit lifted on the player ped");
        }
        if self.no_ragdoll {
            engine::set_ragdoll_blocked(ped, true);
        }
    }
}

/// Invincibility as set by a mod: kept on the player's current ped.
struct Invincible {
    ped: usize,
    slot: u32,
    /// The ped's multipliers before, restored when it is switched off.
    saved: [f32; damage::TYPES],
    checked: u64,
}

impl Invincible {
    /// Starts it on `ped` (live), saving the ped's own multipliers.
    unsafe fn apply(ped: usize, slot: u32, now: u64) -> Self {
        let saved = engine::damage_multipliers(ped).unwrap_or([1.0; damage::TYPES]);
        // Already all zero (e.g. switched on twice): restoring that would keep it on.
        let saved = if saved == NO_DAMAGE { [1.0; damage::TYPES] } else { saved };
        engine::set_damage_multipliers(ped, &NO_DAMAGE);
        Self {
            ped,
            slot,
            saved,
            checked: now,
        }
    }
}

struct Arming {
    ped: usize,
    slot: u32,
    weapon: Weapon,
    since: u64,
}

struct PendingSeat {
    ped: usize,
    ped_slot: u32,
    veh: usize,
    veh_slot: u32,
    seat: u32,
    since: u64,
}

struct PendingVehicle {
    veh: usize,
    slot: u32,
    params: Box<VehicleParams>,
    created: u64,
    model: Option<Model>,
    finalized: bool,
}

impl State {
    /// Whether `veh` is a vehicle this mod spawned that isn't ready for seating yet: not finalized
    /// into the world, or spawned less than [`SEAT_SETTLE_MS`] ago.
    fn vehicle_settling(&self, veh: usize, slot: u32, now: u64) -> bool {
        self.vehicle_params
            .iter()
            .any(|v| v.veh == veh && v.slot == slot && (!v.finalized || now.saturating_sub(v.created) < SEAT_SETTLE_MS))
    }
}

impl State {
    pub(crate) fn with_model_wait(ms: u64) -> Self {
        let mut s = Self::default();
        s.scheduler.model_wait_ms = ms;
        s
    }

    /// Advances pending work. Called by the runtime on every hook call.
    pub fn service(&mut self, now: u64) {
        self.keep_invincible(now);
        self.keep_abilities(now);
        self.keep_world(now);
        self.finish_teleport(now);
        self.models.service(now);
        self.move_following();
        self.releasing.retain_mut(|(r, next)| {
            if now < *next {
                return true;
            }
            *next = now + MOVIE_RELEASE_STEP_MS;
            !r.step()
        });
        self.storage.service(now);
        crate::appearance::service_dressing(&mut self.dressing, now);
        for v in &mut self.vehicle_params {
            if !v.finalized && Pool::Vehicles.slot_of(v.veh) == Some(v.slot) {
                // SAFETY: slot check above proves the vehicle is still the same live CVehicle.
                unsafe {
                    if engine::vehicle_seat_ready(v.veh) {
                        engine::finalize_vehicle(v.veh, &mut v.params);
                        v.finalized = true;
                    }
                }
            }
        }
        while let Some(i) = self
            .vehicle_params
            .iter()
            .position(|v| now.saturating_sub(v.created) >= vehicle_params::KEEP_MS)
        {
            let v = self.vehicle_params.swap_remove(i);
            v.params.cleanup();
            if let Some(m) = v.model {
                self.models.release(m.hash(), true);
            }
        }
        let mut seating = core::mem::take(&mut self.seating);
        seating.retain(|s| {
            if Pool::Peds.slot_of(s.ped) != Some(s.ped_slot) || Pool::Vehicles.slot_of(s.veh) != Some(s.veh_slot) {
                return false;
            }
            let timed_out = now.saturating_sub(s.since) >= SEAT_TIMEOUT_MS;
            // SAFETY: both slot checks above prove the ped and vehicle are still the same live entities.
            unsafe {
                if !engine::vehicle_seat_ready(s.veh) || self.vehicle_settling(s.veh, s.veh_slot, now) {
                    if timed_out {
                        crate::log!("vehicle never finished setup for seating");
                    }
                    return !timed_out;
                }
                match engine::try_seat_ped(s.ped, s.veh, s.seat) {
                    engine::SeatOutcome::Seated => false,
                    // The game refuses for now and nothing was done to the ped: ask again later.
                    engine::SeatOutcome::NotReady => {
                        if timed_out {
                            crate::log!("the player can't be seated: the game refused the seat");
                        }
                        !timed_out
                    }
                    // The seat command ran and failed: never run it again (each run clears the
                    // player's tasks).
                    engine::SeatOutcome::Failed => {
                        crate::log!("the player can't be seated: the game's seat command did not seat them");
                        false
                    }
                }
            }
        });
        seating.append(&mut self.seating);
        self.seating = seating;
        self.arming.retain(|a| {
            if Pool::Peds.slot_of(a.ped) != Some(a.slot) {
                return false;
            }
            // SAFETY: the slot check above proves the ped is still the same live ped.
            unsafe {
                let inv = engine::inventory(a.ped);
                if inv == 0 {
                    return false;
                }
                let item = engine::find_item(inv, a.weapon.hash());
                if item == 0 {
                    if now.saturating_sub(a.since) > ARM_TIMEOUT_MS {
                        crate::log!("{} never appeared in the inventory; not drawing it", a.weapon);
                        return false;
                    }
                    return true;
                }
                if engine::weapons_enabled(a.ped) == Some(false) {
                    engine::enable_weapons(a.ped);
                }
                let direct = engine::draw_item(a.ped, item);
                crate::log!("drawing {} ({} request)", a.weapon, if direct { "equip" } else { "script" });
            }
            false
        });
    }
}

impl State {
    /// Re-applies the held world settings about once a second.
    fn keep_world(&mut self, now: u64) {
        let w = &mut self.world;
        if (!w.clock_frozen && w.weather.is_none() && w.time_scale.is_none()) || now.saturating_sub(w.checked) < INVINCIBLE_CHECK_MS {
            return;
        }
        w.checked = now;
        if w.clock_frozen && !engine::clock_frozen() {
            engine::set_clock_frozen(true);
        }
        if let Some(h) = w.weather {
            // Compare indexes: the game may hold a type that stands in for the one asked for.
            if engine::weather_index(h).is_some_and(|i| engine::persisting_weather_index() != Some(i)) {
                engine::set_weather(h);
            }
        }
        if let Some(s) = w.time_scale {
            engine::set_time_scale(s);
        }
    }

    /// Moves the blips kept on entities to them; drops those whose blip or entity is gone (a
    /// gone entity's blip stays where it was last seen).
    fn move_following(&mut self) {
        self.following.retain(|f| {
            if f.pool.slot_of(f.ent) != Some(f.slot) {
                return false;
            }
            // SAFETY: the slot check above proves the entity is still the same live entity.
            let at = unsafe { engine::position(f.ent) };
            engine::gameui::move_point_blip(f.blip, at)
        });
    }

    /// Puts a teleported player on the ground once its collision has loaded.
    fn finish_teleport(&mut self, now: u64) {
        let Some(t) = &self.teleport else { return };
        if Pool::Peds.slot_of(t.ped) != Some(t.slot) {
            self.teleport = None;
            return;
        }
        let probe = Vec3::new(t.x, t.y, t.high + 50.0);
        // Ask for the collision under the destination while waiting for it.
        engine::request_collision_at(Vec3::new(t.x, t.y, t.high));
        if let Some(z) = engine::ground_z(probe) {
            // SAFETY: the slot check above proved the ped is live.
            unsafe { engine::set_ped_position(t.ped, Vec3::new(t.x, t.y, z + 1.0), true) };
            crate::log!("teleport: on the ground at ({:.1}, {:.1}, {:.1})", t.x, t.y, z + 1.0);
            self.teleport = None;
        } else if now.saturating_sub(t.since) > TELEPORT_WAIT_MS {
            crate::log!("teleport: the ground didn't load in time; staying at height {:.1}", t.high);
            self.teleport = None;
        }
    }

    /// Re-applies the player abilities about once a second, and at once on a new player ped.
    fn keep_abilities(&mut self, now: u64) {
        let a = &mut self.abilities;
        if !a.any() {
            return;
        }
        let ped = engine::local_ped();
        let Some(slot) = Pool::Peds.slot_of(ped) else { return };
        if (ped, slot) != (a.ped, a.slot) || now.saturating_sub(a.checked) >= INVINCIBLE_CHECK_MS {
            // SAFETY: `slot_of` proved `ped` is a live ped.
            unsafe { a.apply(ped) };
            (a.ped, a.slot, a.checked) = (ped, slot, now);
        }
    }

    /// Keeps invincibility on the player: on a new player ped (after a death or a character change)
    /// at once, and about once a second if something reset the multipliers.
    fn keep_invincible(&mut self, now: u64) {
        let Some(inv) = &mut self.invincible else { return };
        let ped = engine::local_ped();
        let Some(slot) = Pool::Peds.slot_of(ped) else { return };
        // SAFETY: `slot_of` proved `ped` is a live ped.
        unsafe {
            if (ped, slot) != (inv.ped, inv.slot) {
                *inv = Invincible::apply(ped, slot, now);
                crate::log!("invincibility applied to the new player ped");
            } else if now.saturating_sub(inv.checked) >= INVINCIBLE_CHECK_MS {
                inv.checked = now;
                if engine::damage_multipliers(ped) != Some(NO_DAMAGE) {
                    engine::set_damage_multipliers(ped, &NO_DAMAGE);
                    crate::log!("invincibility re-applied (the game had changed it)");
                }
            }
        }
    }
}

/// Proof that code runs inside an action, inside the hook, on VIper's home thread. Not `Send`, not `Sync`, and
/// only the runtime creates one.
pub struct Game<'r> {
    pub(crate) state: &'r RefCell<State>,
    pub(crate) now: u64,
    _main_thread: PhantomData<*const ()>,
}

impl<'r> Game<'r> {
    /// Keeps a point blip on an entity until either is gone.
    pub(crate) fn follow(&self, f: Follow) {
        let mut s = self.state.borrow_mut();
        s.following.retain(|x| x.blip != f.blip);
        s.following.push(f);
    }

    /// The room a replaced label's text had (0 if it wasn't replaced).
    pub(crate) fn text_room(&self, label: u32) -> usize {
        self.state.borrow().text_room.iter().find(|x| x.0 == label).map_or(0, |x| x.1)
    }

    pub(crate) fn set_text_room(&self, label: u32, room: usize) {
        let mut s = self.state.borrow_mut();
        match s.text_room.iter_mut().find(|x| x.0 == label) {
            Some(x) => x.1 = x.1.max(room),
            None => s.text_room.push((label, room)),
        }
    }

    /// Finishes unloading a movie over the next hook calls.
    /// Dresses a ped this mod spawned in `model`'s default outfit once it has streamed in.
    pub(crate) fn defer_dress(&self, ptr: usize, slot: u32, model: Model) {
        if let Ok(o) = crate::appearance::ModelOutfit::default_for(self, model) {
            self.state.borrow_mut().dressing.push(crate::appearance::PendingDress { ptr, slot, outfit: o, started: self.now });
        }
    }

    pub(crate) fn unloading(&self) -> bool {
        self.state.borrow().unloading
    }

    pub(crate) fn defer_release(&self, r: viper_rt::ui::Release) {
        self.state.borrow_mut().releasing.push((r, self.now + MOVIE_RELEASE_STEP_MS));
    }

    /// Stops moving a blip.
    pub(crate) fn unfollow(&self, blip: u32) {
        self.state.borrow_mut().following.retain(|x| x.blip != blip);
    }

    pub(crate) fn new(state: &'r RefCell<State>, now: u64) -> Self {
        Self {
            state,
            now,
            _main_thread: PhantomData,
        }
    }

    /// The time this call started, in milliseconds (a monotonic clock; the scheduler's clock).
    pub fn now_ms(&self) -> u64 {
        self.now
    }

    /// This mod's metadata ([`Mod::author`](crate::Mod::author) and the rest).
    pub fn mod_info(&self) -> crate::ModInfo {
        self.state.borrow().info.clone()
    }

    pub(crate) fn state(&self) -> &'r RefCell<State> {
        self.state
    }

    /// Whether opening the mod's menu currently blocks conflicting game controls (such as opening
    /// the phone with Up or moving/shooting while typing in a search field). Defaults to `true`.
    pub fn menu_blocks_game_input(&self) -> bool {
        !self.state.borrow().menu_allow_game_input
    }

    /// Enables or disables blocking conflicting game controls while the mod's menu is open.
    pub fn set_menu_blocks_game_input(&self, block: bool) {
        self.state.borrow_mut().menu_allow_game_input = !block;
    }

    /// Shows a short message on screen, the way the game shows its own hints; it stays up for a
    /// time that follows its length.
    pub fn notify(&self, text: &str) -> Result<()> {
        if engine::show_text(text) {
            Ok(())
        } else {
            Err(Error::NotInGame)
        }
    }

    /// The game clock: (hour, minute).
    pub fn clock(&self) -> (u32, u32) {
        engine::clock()
    }

    /// Sets the time of day.
    pub fn set_clock(&self, hour: u32, minute: u32) -> Result<()> {
        if hour >= 24 || minute >= 60 {
            return Err(Error::InvalidArgument("the time is 0:00 to 23:59"));
        }
        engine::set_clock(hour, minute);
        Ok(())
    }

    /// Stops the clock (`true`) or lets it run again. Held until switched off.
    pub fn freeze_clock(&self, frozen: bool) {
        engine::set_clock_frozen(frozen);
        let mut s = self.state.borrow_mut();
        s.world.clock_frozen = frozen;
        s.world.checked = self.now;
    }

    /// Whether the clock is stopped.
    pub fn is_clock_frozen(&self) -> bool {
        engine::clock_frozen()
    }

    /// The weather types the game has: (name hash, name). The name is empty for types VIper doesn't
    /// know a name for.
    pub fn weather_types(&self) -> Vec<(u32, &'static str)> {
        use viper_rt::layout::game::WEATHER_NAMES;
        engine::weather_types()
            .into_iter()
            .map(|h| (h, WEATHER_NAMES.iter().find(|&&(n, _)| n == h).map_or("", |&(_, name)| name)))
            .collect()
    }

    /// Changes the weather now (`hash` from [`Game::weather_types`]) and holds it until
    /// [`Game::clear_weather`].
    pub fn set_weather(&self, hash: u32) -> Result<()> {
        if !engine::set_weather(hash) {
            return Err(Error::InvalidArgument("the game has no such weather"));
        }
        let mut s = self.state.borrow_mut();
        s.world.weather = Some(hash);
        s.world.checked = self.now;
        Ok(())
    }

    /// The weather held with [`Game::set_weather`], if any.
    pub fn held_weather(&self) -> Option<u32> {
        self.state.borrow().world.weather
    }

    /// Lets the weather change by itself again.
    pub fn clear_weather(&self) {
        engine::clear_weather();
        self.state.borrow_mut().world.weather = None;
    }

    /// Slow motion: `Some(scale)` slows the game down (0.05 to 1.0; 0.3 is a common choice), `None`
    /// restores normal speed. Held until switched off.
    pub fn set_slow_motion(&self, scale: Option<f32>) -> Result<()> {
        if let Some(s) = scale {
            if !(0.05..=1.0).contains(&s) {
                return Err(Error::InvalidArgument("the slow-motion scale is 0.05 to 1.0"));
            }
        }
        if !engine::set_time_scale(scale.unwrap_or(1.0)) {
            return Err(Error::Refused("the game is controlling time right now"));
        }
        self.state.borrow_mut().world.time_scale = scale;
        Ok(())
    }

    /// The slow-motion scale set with [`Game::set_slow_motion`], if any.
    pub fn slow_motion(&self) -> Option<f32> {
        self.state.borrow().world.time_scale
    }

    /// The player's map waypoint (x, y), if one is set.
    pub fn waypoint(&self) -> Option<(f32, f32)> {
        engine::waypoint()
    }

    /// Removes the ambient vehicles and people within `radius` metres of the player (not the
    /// player's vehicle, nothing a mission owns). Returns how many (vehicles, people) were removed;
    /// people are removed a few at a time, so repeat for a crowded area.
    pub fn clear_area(&self, radius: f32) -> Result<(u32, u32)> {
        if !(0.0..=500.0).contains(&radius) {
            return Err(Error::InvalidArgument("the radius is 0 to 500 m"));
        }
        let me = self.player()?;
        let ped = me.live()?;
        let keep = me.vehicle()?.map_or(0, |v| v.ptr);
        // SAFETY: `live` checked the ped; `keep` is the player's live vehicle or 0.
        Ok(unsafe { engine::clear_area(engine::position(ped), radius, ped, keep) })
    }

    /// The local player. [`Error::NotInGame`] while there is none.
    pub fn player(&self) -> Result<Player<'_>> {
        let ped = Ped::from_ptr(engine::local_ped()).ok_or(Error::NotInGame)?;
        Ok(Player {
            ped,
            state: self.state,
            now: self.now,
        })
    }

    /// Spawns a vehicle of a loaded vehicle model at `at`, facing `heading` (radians), and returns it.
    ///
    /// If the model isn't in memory VIper requests it and returns [`Error::ModelStreaming`];
    /// returned from an action, that makes VIper retry the action until the model is in or
    /// `viper.model_wait_ms` has passed.
    pub fn spawn_vehicle(&self, model: Model, at: Vec3, heading: f32) -> Result<Vehicle<'_>> {
        if !at.is_finite() || !heading.is_finite() {
            return Err(Error::InvalidArgument("position and heading must be finite"));
        }
        let info = engine::lookup_model(model.hash()).ok_or(Error::UnknownModel)?;
        if info.kind != archetype::TYPE_VEHICLE {
            return Err(Error::WrongModelKind);
        }
        self.ensure_loaded(model, info)?;
        let created = engine::create_vehicle(info.id, at, heading);
        let Some((ptr, params)) = created else {
            self.spawned(model);
            return Err(Error::Refused("vehicle creation"));
        };
        let Some(v) = Vehicle::from_ptr(ptr) else {
            if let Some(p) = params {
                p.cleanup();
            }
            self.spawned(model);
            return Err(Error::Refused("vehicle creation"));
        };
        if let Some(p) = params {
            // Keep params and any automatic model request alive while the world manager finishes
            // setup, then finalize the vehicle into the render scene and physics world.
            self.state.borrow_mut().vehicle_params.push(PendingVehicle {
                veh: v.ptr,
                slot: v.slot,
                params: p,
                created: self.now,
                model: Some(model),
                finalized: false,
            });
        } else {
            self.spawned(model);
        }
        crate::log!("spawned {model} at ({:.1}, {:.1}, {:.1})", at.x, at.y, at.z);
        Ok(v)
    }

    /// The closest vehicle to the player within `max_distance` metres, other than the one the player
    /// is in.
    pub fn nearest_vehicle(&self, max_distance: f32) -> Result<Vehicle<'_>> {
        if max_distance.is_nan() || max_distance < 0.0 {
            return Err(Error::InvalidArgument("max_distance must be >= 0"));
        }
        let me = self.player()?;
        let here = me.position()?;
        let mine = me.vehicle()?.map(|v| v.ptr);
        let mut best: Option<(f32, usize)> = None;
        for v in Pool::Vehicles.live() {
            if Some(v) == mine {
                continue;
            }
            // SAFETY: `live` only lists live pool slots.
            let d = unsafe { engine::position(v) }.distance(here);
            if d <= max_distance && best.is_none_or(|(b, _)| d < b) {
                best = Some((d, v));
            }
        }
        best.and_then(|(_, v)| Vehicle::from_ptr(v)).ok_or(Error::NotFound)
    }

    /// Spawns a vehicle through the game's own vehicle cheat: the game loads the model (even one
    /// that isn't streamed in) and places the vehicle next to the player shortly after this returns.
    ///
    /// Differences from [`Game::spawn_vehicle`]: no handle is returned (the vehicle appears a moment
    /// later), the player is not seated, the previous cheat vehicle is removed, and, like the game's
    /// built-in cheats, it **increments the game's "cheats used" stat**, which may affect
    /// achievements.
    pub fn spawn_vehicle_cheat(&self, model: Model) -> Result<()> {
        let info = engine::lookup_model(model.hash()).ok_or(Error::UnknownModel)?;
        if info.kind != archetype::TYPE_VEHICLE {
            return Err(Error::WrongModelKind);
        }
        self.player()?;
        engine::cheat_spawn_vehicle(model.hash());
        crate::log!("asked the game's vehicle cheat for {model}");
        Ok(())
    }

    /// The highest wanted level the game currently allows (6 by default).
    pub fn max_wanted_level(&self) -> u32 {
        engine::max_wanted_level()
    }

    /// Sets the highest wanted level (0..=6). 0 means nobody can become wanted. Missions may set
    /// their own maximum, which replaces this.
    pub fn set_max_wanted_level(&self, max: u32) -> Result<()> {
        if max > MAX_WANTED_LEVEL {
            return Err(Error::InvalidArgument("the highest wanted level is 6"));
        }
        engine::set_max_wanted_level(max);
        Ok(())
    }
}

/// A ped (person) in the world. Derefs to [`Entity`] for what every entity has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ped<'g> {
    pub(crate) ptr: usize,
    pub(crate) slot: u32,
    ent: Entity<'g>,
}

impl<'g> Deref for Ped<'g> {
    type Target = Entity<'g>;
    fn deref(&self) -> &Entity<'g> {
        &self.ent
    }
}

impl<'g> Ped<'g> {
    pub(crate) fn from_ptr(ptr: usize) -> Option<Self> {
        if ptr == 0 {
            return None;
        }
        Pool::Peds
            .slot_of(ptr)
            .map(|slot| Self::from_entity(Entity::known(ptr, slot, EntityKind::Ped)))
    }

    /// A ped from an entity known to be one.
    pub(crate) fn from_entity(ent: Entity<'g>) -> Self {
        Self {
            ptr: ent.address(),
            slot: ent.slot(),
            ent,
        }
    }

    /// The ped as a plain entity.
    pub fn entity(&self) -> Entity<'g> {
        self.ent
    }

    /// Whether the ped still exists.
    pub fn is_alive(&self) -> bool {
        Pool::Peds.slot_of(self.ptr) == Some(self.slot)
    }

    pub(crate) fn live(&self) -> Result<usize> {
        if self.is_alive() {
            Ok(self.ptr)
        } else {
            Err(Error::EntityGone)
        }
    }

    pub fn position(&self) -> Result<Vec3> {
        // SAFETY: `live` checked the ped.
        Ok(unsafe { engine::position(self.live()?) })
    }

    /// Heading in radians (0 = north, counter-clockwise).
    pub fn heading(&self) -> Result<f32> {
        Ok(unsafe { engine::heading(self.live()?) })
    }

    /// The point `distance` metres in front of the ped, at its height.
    pub fn ahead(&self, distance: f32) -> Result<Vec3> {
        Ok(self.position()? + math::forward(self.heading()?) * distance)
    }

    /// Where the ped's head bone is now, in the world (it follows animations, crouching, seats).
    /// [`Error::Refused`] while the ped has no skeleton (not streamed in).
    pub fn head_position(&self) -> Result<Vec3> {
        use viper_rt::layout::game::native_mesh::BONE_HEAD;
        let skel = crate::native_mesh::ped_skeleton(self);
        if skel == 0 {
            return Err(Error::Refused("the ped has no skeleton"));
        }
        let idx = crate::native_mesh::skeleton_bone_index(skel, BONE_HEAD).filter(|&i| i >= 0).ok_or(Error::Refused("the ped has no head bone"))?;
        // SAFETY: `skel` is the live ped's skeleton.
        let view = unsafe { crate::facial::SkeletonBufferView::from_skeleton(skel) }.ok_or(Error::Refused("the ped's skeleton isn't readable"))?;
        let obj = view.bone_to_slot(idx as usize).and_then(|s| view.read_object(s)).ok_or(Error::Refused("the ped's head bone isn't readable"))?;
        if !obj.trans.iter().take(3).all(|v| v.is_finite()) {
            return Err(Error::Refused("the ped's head bone isn't readable"));
        }
        let [right, fwd, up] = self.basis()?;
        Ok(self.position()? + right * obj.trans[0] + fwd * obj.trans[1] + up * obj.trans[2])
    }

    /// Moves the ped (instantly).
    pub fn teleport(&self, to: Vec3) -> Result<()> {
        if !to.is_finite() {
            return Err(Error::InvalidArgument("position must be finite"));
        }
        unsafe { engine::set_ped_position(self.live()?, to, true) };
        Ok(())
    }

    /// Turns the ped to face `heading` (radians).
    pub fn set_heading(&self, heading: f32) -> Result<()> {
        if !heading.is_finite() {
            return Err(Error::InvalidArgument("heading must be finite"));
        }
        unsafe { engine::set_ped_heading(self.live()?, math::wrap_angle(heading)) };
        Ok(())
    }

    pub fn model(&self) -> Result<Model> {
        Ok(Model::from_hash(unsafe { engine::model_of(self.live()?) }))
    }

    /// The vehicle the ped is in, if any.
    pub fn vehicle(&self) -> Result<Option<Vehicle<'_>>> {
        Ok(unsafe { engine::ped_vehicle(self.live()?) }.and_then(Vehicle::from_ptr))
    }
}

/// The local player: a [`Ped`] plus what only the player has.
#[derive(Clone, Copy)]
pub struct Player<'g> {
    ped: Ped<'g>,
    state: &'g RefCell<State>,
    now: u64,
}

impl<'g> Deref for Player<'g> {
    type Target = Ped<'g>;
    fn deref(&self) -> &Ped<'g> {
        &self.ped
    }
}

impl core::fmt::Debug for Player<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Player").field(&self.ped).finish()
    }
}

impl Game<'_> {
    /// Gives any ped (a companion, a spawned guard) a weapon with `ammo` rounds and has it draw
    /// it, as [`Player::give_weapon`] does for the player.
    pub fn give_weapon(&self, ped: &Ped<'_>, weapon: Weapon, ammo: u32) -> Result<()> {
        if !engine::weapon_exists(weapon.hash()) {
            return Err(Error::UnknownWeapon);
        }
        let p = ped.live()?;
        // SAFETY: `live` checked the ped.
        unsafe {
            let inv = engine::inventory(p);
            if inv == 0 {
                return Err(Error::NoInventory);
            }
            let had = engine::find_item(inv, weapon.hash()) != 0;
            if !engine::add_weapon_item(inv, weapon.hash(), ammo) && !had {
                return Err(Error::Refused("the inventory did not take the weapon"));
            }
        }
        self.state.borrow_mut().arming.push(Arming { ped: p, slot: ped.slot, weapon, since: self.now });
        Ok(())
    }
}

impl Player<'_> {
    /// Gives the player a weapon with `ammo` rounds and draws it.
    ///
    /// The weapon goes into the inventory the way a pickup does; the draw follows once the item
    /// appears (usually within a moment). Giving a weapon the player has adds the ammo.
    pub fn give_weapon(&self, weapon: Weapon, ammo: u32) -> Result<()> {
        if !engine::weapon_exists(weapon.hash()) {
            return Err(Error::UnknownWeapon);
        }
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        unsafe {
            let inv = engine::inventory(ped);
            if inv == 0 {
                return Err(Error::NoInventory);
            }
            let had = engine::find_item(inv, weapon.hash()) != 0;
            if !engine::add_weapon_item(inv, weapon.hash(), ammo) && !had {
                return Err(Error::Refused("the inventory did not take the weapon"));
            }
        }
        self.state.borrow_mut().arming.push(Arming {
            ped,
            slot: self.slot,
            weapon,
            since: self.now,
        });
        crate::log!("gave {weapon} with {ammo} rounds");
        Ok(())
    }

    /// Puts the player in the driver's seat of `vehicle`.
    ///
    /// A vehicle this mod just spawned is entered once it has settled in the world (about 1.5 s),
    /// and one whose seats the game hasn't set up yet once they are: `Ok` then means the seating is
    /// pending, and it is dropped (with a line in the log, the player left as they are) if the
    /// game still refuses it after a few seconds.
    pub fn enter(&self, vehicle: &Vehicle<'_>) -> Result<()> {
        let (ped, veh) = (self.live()?, vehicle.live()?);
        // SAFETY: both checked live.
        unsafe {
            let settling = self.state.borrow().vehicle_settling(veh, vehicle.slot, self.now);
            if settling || !engine::vehicle_seat_ready(veh) {
                let mut st = self.state.borrow_mut();
                st.seating.retain(|s| s.ped != ped);
                st.seating.push(PendingSeat {
                    ped,
                    ped_slot: self.slot,
                    veh,
                    veh_slot: vehicle.slot,
                    seat: SEAT_DRIVER,
                    since: self.now,
                });
                return Ok(());
            }
            if engine::seat_ped(ped, veh, SEAT_DRIVER) {
                Ok(())
            } else {
                Err(Error::Refused("the player can't be seated"))
            }
        }
    }

    /// Makes the player take no damage at all (`true`) or normal damage again (`false`).
    ///
    /// Every hit the game routes through its damage events (gunfire, melee, explosions, fire,
    /// impacts, falls) is dropped: no health lost, no hit reaction, no death. It stays on across
    /// deaths, character changes and missions that reset it (VIper re-applies it within a second)
    /// until switched off, which restores the player's own damage settings. A few scripted kills
    /// set the player dead directly and still work.
    pub fn set_invincible(&self, on: bool) -> Result<()> {
        let ped = self.live()?;
        let mut state = self.state.borrow_mut();
        // SAFETY: `live` checked the ped.
        unsafe {
            match (on, state.invincible.take()) {
                (true, Some(inv)) if (inv.ped, inv.slot) == (ped, self.slot) => state.invincible = Some(inv),
                (true, _) => state.invincible = Some(Invincible::apply(ped, self.slot, self.now)),
                (false, Some(inv)) if (inv.ped, inv.slot) == (ped, self.slot) => engine::set_damage_multipliers(ped, &inv.saved),
                (false, _) => {
                    if engine::damage_multipliers(ped) == Some(NO_DAMAGE) {
                        engine::set_damage_multipliers(ped, &[1.0; damage::TYPES]);
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether the player can take `weapon` now: it can be carried, fits the player's slots, and
    /// the player doesn't have it already.
    pub fn can_take_weapon(&self, weapon: Weapon) -> Result<bool> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        Ok(unsafe { engine::can_take_weapon(ped, weapon.hash()) })
    }

    /// Teleports the player (on foot) to the map waypoint: high above it at once, then onto the
    /// ground as soon as the game has loaded it (within a few seconds). [`Error::NotFound`] without a
    /// waypoint.
    pub fn teleport_to_waypoint(&self) -> Result<()> {
        let ped = self.live()?;
        let (x, y) = engine::waypoint().ok_or(Error::NotFound)?;
        if self.vehicle()?.is_some() {
            return Err(Error::Refused("get out of the vehicle first"));
        }
        let high = engine::terrain_height(x, y).map_or(1000.0, |h| h + 10.0);
        // SAFETY: `live` checked the ped.
        unsafe { engine::set_ped_position(ped, Vec3::new(x, y, high), true) };
        self.state.borrow_mut().teleport = Some(Teleport {
            ped,
            slot: self.slot,
            x,
            y,
            high,
            since: self.now,
        });
        crate::log!("teleport: to the waypoint at ({x:.1}, {y:.1}), waiting at height {high:.1}");
        Ok(())
    }

    /// Heals the player to full health, getting them up first if they are down.
    /// [`Error::Refused`] if they are already dying.
    pub fn heal(&self) -> Result<()> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        if unsafe { engine::heal(ped) } {
            Ok(())
        } else {
            Err(Error::Refused("the player is dying"))
        }
    }

    /// Infinite ammo (`true`): shots use no ammo, so weapons never need reloading, and reserve
    /// ammo never runs out. Kept on across deaths and character changes until switched off.
    pub fn set_infinite_ammo(&self, on: bool) -> Result<()> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        if !unsafe { engine::set_infinite_ammo(ped, on) } {
            return Err(Error::NoInventory);
        }
        self.keep(|a| a.infinite_ammo = on);
        Ok(())
    }

    /// Turns the weapon slot limit on (`true`, the game's rule) or off (`false`).
    ///
    /// The game lets the player carry only so many weapons of each carry kind (in the supported
    /// build: one of the first kind and two each of the second and third; pistols are the second
    /// kind); a weapon of a full kind is refused ([`Player::give_weapon`] returns
    /// [`Error::Refused`]). With the limit off the inventory takes every weapon, and any of them
    /// can be drawn with [`Ped::select_weapon`]. Kept on the player's ped across deaths and character changes
    /// until turned back on.
    ///
    /// Turning the limit back on puts the game's limits back but takes no weapon away at once: the
    /// player keeps what they carry and new weapons of a full kind are refused again. The game's
    /// own limit setter (used by scripts and by an inventory reset) drops the weapons beyond the
    /// limit, so the extras can go the next time the game applies a limit itself. While the limit
    /// is off VIper also raises the defaults and maxima that setter uses, so such a reset keeps
    /// every weapon.
    ///
    /// The setting lives in the ped's inventory, not in the mod: a mod that is unloaded or reloaded
    /// leaves the limit off until something turns it back on, and any mod (or a new copy of this
    /// one) can do that. Mods that disagree undo each other.
    ///
    /// ```ignore
    /// g.player()?.set_weapon_slot_limit(false)?; // carry everything
    /// ```
    pub fn set_weapon_slot_limit(&self, enabled: bool) -> Result<()> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        if !unsafe { engine::set_carry_limits_lifted(ped, !enabled) } {
            return Err(Error::NoInventory);
        }
        if enabled {
            // The ped the limit was kept on before, if it isn't this one (a ped set aside by a
            // character change) and still lives.
            let (old, old_slot) = {
                let s = self.state.borrow();
                (s.abilities.ped, s.abilities.slot)
            };
            if old != ped && old != 0 && Pool::Peds.slot_of(old) == Some(old_slot) {
                // SAFETY: the slot check proved `old` is still the same live ped.
                unsafe { engine::set_carry_limits_lifted(old, false) };
            }
        }
        self.keep(|a| a.carry_lifted = !enabled);
        crate::log!("weapon slot limit {}", if enabled { "on" } else { "off" });
        Ok(())
    }

    /// Whether the weapon slot limit applies to the player (`false` when it was turned off with
    /// [`Player::set_weapon_slot_limit`], by this mod or another).
    pub fn weapon_slot_limit(&self) -> Result<bool> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        unsafe { engine::carry_limits_lifted(ped) }.map(|lifted| !lifted).ok_or(Error::NoInventory)
    }

    /// Whether infinite ammo is on (as set with [`Player::set_infinite_ammo`]).
    pub fn has_infinite_ammo(&self) -> bool {
        self.state.borrow().abilities.infinite_ammo
    }

    /// Infinite stamina (`true`): sprinting, swimming and climbing never tire the player. Kept on
    /// until switched off.
    pub fn set_infinite_stamina(&self, on: bool) -> Result<()> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        unsafe { engine::set_infinite_stamina(ped, on) };
        self.keep(|a| a.infinite_stamina = on);
        Ok(())
    }

    /// Whether the player's stamina never drains.
    pub fn has_infinite_stamina(&self) -> Result<bool> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        Ok(unsafe { engine::infinite_stamina(ped) })
    }

    /// Lets the player ragdoll (`true`) or stops them from ragdolling (`false`).
    ///
    /// Kept on across deaths, character changes and game resets until switched back on.
    pub fn set_can_ragdoll(&self, can: bool) -> Result<()> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        unsafe { engine::set_ragdoll_blocked(ped, !can) };
        self.keep(|a| a.no_ragdoll = !can);
        Ok(())
    }

    /// Sets how fast the player sprints: 1.0 is normal, up to 2.0. Kept until set back to 1.0.
    pub fn set_run_speed(&self, multiplier: f32) -> Result<()> {
        if !(1.0..=2.0).contains(&multiplier) {
            return Err(Error::InvalidArgument("the run speed is 1.0 to 2.0"));
        }
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        if !unsafe { engine::set_run_multiplier(ped, multiplier) } {
            return Err(Error::Refused("the player has no player state"));
        }
        self.keep(|a| a.run = (multiplier != 1.0).then_some(multiplier));
        Ok(())
    }

    /// The run speed set with [`Player::set_run_speed`] (1.0 when not set).
    pub fn run_speed(&self) -> f32 {
        self.state.borrow().abilities.run.unwrap_or(1.0)
    }

    fn keep(&self, f: impl FnOnce(&mut Abilities)) {
        let mut state = self.state.borrow_mut();
        let a = &mut state.abilities;
        f(a);
        (a.ped, a.slot, a.checked) = (self.ptr, self.slot, self.now);
    }

    /// Whether the player takes no damage (set with [`Player::set_invincible`], or by the game).
    pub fn is_invincible(&self) -> Result<bool> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        Ok(unsafe { engine::damage_multipliers(ped) } == Some(NO_DAMAGE))
    }

    /// The current wanted level (0 = none, up to 6).
    pub fn wanted_level(&self) -> Result<u32> {
        let ped = self.live()?;
        Ok(unsafe { engine::wanted_level(ped) })
    }

    /// Sets the wanted level (0..=6), at once. Raising it above the current maximum raises the
    /// maximum. 0 clears it thoroughly, including the police's tasks on the player. Raising has no
    /// effect while the player is ignored by the police.
    pub fn set_wanted_level(&self, level: u32) -> Result<()> {
        if level > MAX_WANTED_LEVEL {
            return Err(Error::InvalidArgument("the highest wanted level is 6"));
        }
        let ped = self.live()?;
        unsafe { engine::set_wanted_level(ped, level) };
        Ok(())
    }

    /// Clears the wanted level, the way the game's clear-wanted script command does.
    pub fn clear_wanted_level(&self) -> Result<()> {
        let ped = self.live()?;
        unsafe { engine::clear_wanted_level(ped) };
        Ok(())
    }

    /// Whether the police ignore the player's crimes.
    pub fn ignored_by_police(&self) -> Result<bool> {
        let ped = self.live()?;
        unsafe { engine::ignored_by_police(ped) }.ok_or(Error::Refused("the player has no wanted state"))
    }

    /// Makes the police ignore (or stop ignoring) the player's crimes: crimes add no wanted level.
    /// A wanted level the player already has stays.
    pub fn set_ignored_by_police(&self, ignored: bool) -> Result<()> {
        let ped = self.live()?;
        if unsafe { engine::set_ignored_by_police(ped, ignored) } {
            Ok(())
        } else {
            Err(Error::Refused("the player has no wanted state"))
        }
    }

    /// Whether AI perception & restricted-area detection currently ignore the player.
    pub fn ignored_by_everyone(&self) -> Result<bool> {
        let ped = self.live()?;
        unsafe { engine::ignored_by_everyone(ped) }.ok_or(Error::Refused("the player has no wanted state"))
    }

    /// Makes all AI peds, gang-turf perception, and restricted-area detection ignore (or stop
    /// ignoring) the player via `CWantedComp + 0x10` and `g_bEveryoneIgnoresPlayer`.
    pub fn set_ignored_by_everyone(&self, ignored: bool) -> Result<()> {
        let ped = self.live()?;
        if unsafe { engine::set_ignored_by_everyone(ped, ignored) } {
            Ok(())
        } else {
            Err(Error::Refused("the player has no wanted state"))
        }
    }

    /// "Never wanted": on, installs reversible runtime patches on `Wanted_GetMaxPoints`,
    /// `Wanted_GetMaxLevel`, and `Wanted_IgnoresCrimes`, clears any current wanted level/APB
    /// state, sets the maximum wanted level to 0, and sets the police-ignore flag. Off, reverts
    /// those runtime patches and restores normal wanted behavior (maximum 6, crimes no longer
    /// ignored).
    pub fn never_wanted(&self, on: bool) -> Result<()> {
        let ped = self.live()?;
        unsafe {
            engine::set_never_wanted_patch(on);
            if on {
                engine::clear_wanted_level(ped);
            }
            engine::set_max_wanted_level(if on { 0 } else { MAX_WANTED_LEVEL });
        }
        self.set_ignored_by_police(on)
    }
}

/// A vehicle in the world. Derefs to [`Entity`] for what every entity has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vehicle<'g> {
    ptr: usize,
    pub(crate) slot: u32,
    ent: Entity<'g>,
}

impl<'g> Deref for Vehicle<'g> {
    type Target = Entity<'g>;
    fn deref(&self) -> &Entity<'g> {
        &self.ent
    }
}

impl<'g> Vehicle<'g> {
    pub(crate) fn from_ptr(ptr: usize) -> Option<Self> {
        if ptr == 0 {
            return None;
        }
        Pool::Vehicles
            .slot_of(ptr)
            .map(|slot| Self::from_entity(Entity::known(ptr, slot, EntityKind::Vehicle)))
    }

    /// A vehicle from an entity known to be one.
    pub(crate) fn from_entity(ent: Entity<'g>) -> Self {
        Self {
            ptr: ent.address(),
            slot: ent.slot(),
            ent,
        }
    }

    /// The vehicle as a plain entity.
    pub fn entity(&self) -> Entity<'g> {
        self.ent
    }

    /// Whether the vehicle still exists.
    pub fn is_alive(&self) -> bool {
        Pool::Vehicles.slot_of(self.ptr) == Some(self.slot)
    }

    pub(crate) fn live(&self) -> Result<usize> {
        if self.is_alive() {
            Ok(self.ptr)
        } else {
            Err(Error::EntityGone)
        }
    }

    pub fn position(&self) -> Result<Vec3> {
        Ok(unsafe { engine::position(self.live()?) })
    }

    pub fn heading(&self) -> Result<f32> {
        Ok(unsafe { engine::heading(self.live()?) })
    }

    pub fn model(&self) -> Result<Model> {
        Ok(Model::from_hash(unsafe { engine::model_of(self.live()?) }))
    }

    /// Repairs the vehicle fully and cleans it, the way the game's own repair does. The repair
    /// shows on the next frame.
    pub fn repair(&self) -> Result<()> {
        // SAFETY: `live` checked the vehicle.
        unsafe { engine::repair_vehicle(self.live()?) };
        Ok(())
    }

    /// Puts the vehicle back on its wheels on the ground, keeping its heading.
    pub fn flip_upright(&self) -> Result<()> {
        // SAFETY: `live` checked the vehicle.
        if unsafe { engine::flip_upright(self.live()?) } {
            Ok(())
        } else {
            Err(Error::Refused("this kind of vehicle can't be flipped"))
        }
    }

    /// Sends the vehicle forward at `speed` metres per second (e.g. 40.0 for about 145 km/h).
    pub fn boost(&self, speed: f32) -> Result<()> {
        if !speed.is_finite() || !(0.0..=150.0).contains(&speed) {
            return Err(Error::InvalidArgument("the speed is 0 to 150 m/s"));
        }
        // SAFETY: `live` checked the vehicle.
        if unsafe { engine::set_forward_speed(self.live()?, speed) } {
            Ok(())
        } else {
            Err(Error::Refused("the vehicle has no physics"))
        }
    }

    /// Makes the vehicle take no damage (`true`) or normal damage again (`false`). The game keeps
    /// the setting for as long as the vehicle exists.
    pub fn set_invincible(&self, on: bool) -> Result<()> {
        let bits = if on { viper_rt::layout::game::VEH_DAMAGE_PROOF_ALL } else { 0 };
        // SAFETY: `live` checked the vehicle.
        if unsafe { engine::set_vehicle_damage_proof(self.live()?, bits) } {
            Ok(())
        } else {
            Err(Error::Refused("the vehicle has no damage state"))
        }
    }

    /// Whether the vehicle takes no damage.
    pub fn is_invincible(&self) -> Result<bool> {
        // SAFETY: `live` checked the vehicle.
        Ok(unsafe { engine::vehicle_damage_proof(self.live()?) } == Some(viper_rt::layout::game::VEH_DAMAGE_PROOF_ALL))
    }
}
