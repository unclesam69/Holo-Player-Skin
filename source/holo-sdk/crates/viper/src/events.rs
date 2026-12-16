//! Events: what changed in the game since the last call, and messages and calls between mods.
//!
//! **Game events.** VIper has no hook on the game's frame, so it finds changes itself: on its hook
//! calls (a few dozen a second) it compares what it reads with what it read before and raises the
//! difference. A handler runs on the first call after the change, like an action.
//!
//! * [`Mod::on_game_event`]: the player spawned, died or changed model; got in, out of or moved
//!   between vehicle seats; changed weapon, wanted level or interior; set, cleared or reached a waypoint;
//!   entered or left a [`Zone`]. See [`GameEvent`].
//! * [`Mod::on_entity_created`] / [`Mod::on_entity_removed`]: peds, vehicles or objects that
//!   appeared in or left the game's pools (scanned a few times a second, only for the kinds a mod
//!   asked for). What exists when the mod starts is the baseline, not reported.
//!
//! **Between mods.** Every mod in the game shares one bus ([`viper_rt::bus`]):
//!
//! * [`Game::emit`] sends a named event with [`Args`]; every mod with an [`Mod::on`] handler for
//!   that name (or `"*"`) gets it on its next call, the sender included.
//! * [`Mod::export`] offers a function other mods call by name with [`Game::call_export`]
//!   (synchronously: it runs inside the caller's call, in the other mod). [`Mod::command`] is an
//!   export the console lists, too. [`Game::exports`] lists everything on offer.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use viper_rt::bus::{self, Bus};
use viper_rt::math::Vec3;

pub use viper_rt::bus::{Args, ExportInfo, Value};

use crate::entity::{Entity, EntityKind};
use crate::{Error, Game, Model, Ped, Result, Seat, Vehicle, Weapon};

/// A message from a mod ([`Game::emit`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ModEvent {
    pub name: String,
    /// The package name of the mod that sent it.
    pub sender: String,
    pub args: Args,
}

/// Something that changed in the game, found by comparing state between calls.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum GameEvent<'g> {
    /// A new player ped is in control (the first one after loading, after a death, or a
    /// character switch), or the player's ped came back from dead.
    PlayerSpawned { ped: Ped<'g> },
    /// The player's ped is dying or dead.
    PlayerDied,
    PlayerModelChanged { from: Model, to: Model },
    EnteredVehicle { vehicle: Vehicle<'g>, seat: Seat },
    LeftVehicle { seat: Seat },
    SwitchedSeat { vehicle: Vehicle<'g>, from: Seat, to: Seat },
    /// The weapon in the player's hand (`None`: empty hands).
    WeaponChanged { from: Option<Weapon>, to: Option<Weapon> },
    WantedLevelChanged { from: u32, to: u32 },
    /// The player went into, out of or between interiors (`None`: outside; the ids are the
    /// game's, see [`Entity::interior`]).
    InteriorChanged { from: Option<u32>, to: Option<u32> },
    WaypointSet { x: f32, y: f32 },
    WaypointCleared,
    /// The player got within [`WAYPOINT_REACHED_M`] of the waypoint (or it was cleared with the
    /// player close to it, as the game does on arrival). Once per waypoint.
    WaypointReached { x: f32, y: f32 },
    ZoneEntered { zone: String },
    ZoneLeft { zone: String },
}

impl GameEvent<'_> {
    /// A short name for the log (`"player_died"`).
    pub fn name(&self) -> &'static str {
        match self {
            GameEvent::PlayerSpawned { .. } => "player_spawned",
            GameEvent::PlayerDied => "player_died",
            GameEvent::PlayerModelChanged { .. } => "player_model_changed",
            GameEvent::EnteredVehicle { .. } => "entered_vehicle",
            GameEvent::LeftVehicle { .. } => "left_vehicle",
            GameEvent::SwitchedSeat { .. } => "switched_seat",
            GameEvent::WeaponChanged { .. } => "weapon_changed",
            GameEvent::WantedLevelChanged { .. } => "wanted_level_changed",
            GameEvent::InteriorChanged { .. } => "interior_changed",
            GameEvent::WaypointSet { .. } => "waypoint_set",
            GameEvent::WaypointCleared => "waypoint_cleared",
            GameEvent::WaypointReached { .. } => "waypoint_reached",
            GameEvent::ZoneEntered { .. } => "zone_entered",
            GameEvent::ZoneLeft { .. } => "zone_left",
        }
    }
}

/// How close (metres, ignoring height) counts as reaching the waypoint.
pub const WAYPOINT_REACHED_M: f32 = 25.0;
/// A waypoint cleared with the player this close counts as reached.
const WAYPOINT_CLEARED_NEAR_M: f32 = 60.0;
/// How often the player's state is compared.
pub const PLAYER_POLL_MS: u64 = 100;
/// How often the entity pools are compared.
pub const ENTITY_SCAN_MS: u64 = 250;

/// An entity that left the game: what was known about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemovedEntity {
    pub kind: EntityKind,
    /// The address and pool slot it had (both may be reused by a new entity).
    pub address: usize,
    pub slot: u32,
    /// Its model, read when it was first seen.
    pub model: Option<Model>,
}

/// An area for [`GameEvent::ZoneEntered`] / [`GameEvent::ZoneLeft`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Zone {
    /// A ball.
    Sphere { center: Vec3, radius: f32 },
    /// A vertical cylinder of any height (a circle on the map).
    Circle { x: f32, y: f32, radius: f32 },
    /// An axis-aligned box between two corners.
    Box { min: Vec3, max: Vec3 },
}

impl Zone {
    pub fn sphere(center: Vec3, radius: f32) -> Self {
        Zone::Sphere { center, radius }
    }
    pub fn circle(x: f32, y: f32, radius: f32) -> Self {
        Zone::Circle { x, y, radius }
    }
    /// A box between any two opposite corners.
    pub fn between(a: Vec3, b: Vec3) -> Self {
        Zone::Box {
            min: Vec3::new(a.x.min(b.x), a.y.min(b.y), a.z.min(b.z)),
            max: Vec3::new(a.x.max(b.x), a.y.max(b.y), a.z.max(b.z)),
        }
    }

    pub fn contains(&self, p: Vec3) -> bool {
        match *self {
            Zone::Sphere { center, radius } => {
                let d = Vec3::new(p.x - center.x, p.y - center.y, p.z - center.z);
                d.x * d.x + d.y * d.y + d.z * d.z <= radius * radius
            }
            Zone::Circle { x, y, radius } => (p.x - x) * (p.x - x) + (p.y - y) * (p.y - y) <= radius * radius,
            Zone::Box { min, max } => (min.x..=max.x).contains(&p.x) && (min.y..=max.y).contains(&p.y) && (min.z..=max.z).contains(&p.z),
        }
    }

    fn valid(&self) -> bool {
        let fin = |v: Vec3| v.x.is_finite() && v.y.is_finite() && v.z.is_finite();
        match *self {
            Zone::Sphere { center, radius } => fin(center) && radius.is_finite() && radius > 0.0,
            Zone::Circle { x, y, radius } => x.is_finite() && y.is_finite() && radius.is_finite() && radius > 0.0,
            Zone::Box { min, max } => fin(min) && fin(max) && min.x <= max.x && min.y <= max.y && min.z <= max.z,
        }
    }
}

pub(crate) type EventFn = Box<dyn FnMut(&Game<'_>, &ModEvent) -> Result<()>>;
pub(crate) type GameEventFn = Box<dyn FnMut(&Game<'_>, &GameEvent<'_>) -> Result<()>>;
pub(crate) type CreatedFn = Box<dyn FnMut(&Game<'_>, &Entity<'_>) -> Result<()>>;
pub(crate) type RemovedFn = Box<dyn FnMut(&Game<'_>, &RemovedEntity) -> Result<()>>;
pub(crate) type ExportFn = Box<dyn FnMut(&Game<'_>, &Args) -> Result<Args>>;

/// An export or command a mod registered.
pub(crate) struct Export {
    pub(crate) name: String,
    pub(crate) help: String,
    pub(crate) kind: u8,
    /// `None` while it runs (so a call back into it is refused rather than re-entered).
    pub(crate) run: Option<ExportFn>,
}

/// What a mod registered for events. Moves from the [`Mod`](crate::Mod) into the runtime.
#[derive(Default)]
pub(crate) struct Handlers {
    pub(crate) on: Vec<(String, EventFn)>,
    pub(crate) game: Vec<GameEventFn>,
    pub(crate) created: Vec<(EntityKind, CreatedFn)>,
    pub(crate) removed: Vec<(EntityKind, RemovedFn)>,
}

/// Events and the bus, in the runtime's `State` (reachable from [`Game`]).
#[derive(Default)]
pub(crate) struct EventState {
    pub(crate) bus: Option<Bus>,
    /// Events emitted while there is no bus, for this mod's own handlers.
    pub(crate) local: Vec<bus::RawEvent>,
    /// The last bus event read.
    pub(crate) seen: u64,
    pub(crate) zones: Vec<(String, Zone)>,
    /// [`Game::watch_game_events`] / [`Game::watch_entities`] turned off.
    pub(crate) game_paused: bool,
    pub(crate) entities_paused: bool,
}

/// Checks an event, export or command name: 1 to 47 bytes of lower-case letters, digits, `_`,
/// `.`, `-` and `:`.
pub(crate) fn valid_name(name: &str) -> bool {
    bus::name_ok(name) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-' | b':'))
}

impl crate::Mod {
    /// Runs `f` for every [`Game::emit`]ted event named `name` (from any mod, this one included);
    /// `"*"` gets every event.
    pub fn on<F>(&mut self, name: &str, f: F) -> &mut Self
    where
        F: FnMut(&Game<'_>, &ModEvent) -> Result<()> + 'static,
    {
        if name != "*" && !valid_name(name) {
            self.problems.push(alloc::format!("event name `{name}` is not lower-case letters, digits, `_.-:` (max 47); handler not registered"));
        } else {
            self.handlers.on.push((name.to_string(), Box::new(f)));
        }
        self
    }

    /// Runs `f` for every [`GameEvent`].
    pub fn on_game_event<F>(&mut self, f: F) -> &mut Self
    where
        F: FnMut(&Game<'_>, &GameEvent<'_>) -> Result<()> + 'static,
    {
        self.handlers.game.push(Box::new(f));
        self
    }

    /// Runs `f` for every entity of `kind` that appears in the game (not buildings).
    pub fn on_entity_created<F>(&mut self, kind: EntityKind, f: F) -> &mut Self
    where
        F: FnMut(&Game<'_>, &Entity<'_>) -> Result<()> + 'static,
    {
        if kind == EntityKind::Building {
            self.problems.push("buildings aren't watched; on_entity_created ignored".to_string());
        } else {
            self.handlers.created.push((kind, Box::new(f)));
        }
        self
    }

    /// Runs `f` for every entity of `kind` that leaves the game (not buildings).
    pub fn on_entity_removed<F>(&mut self, kind: EntityKind, f: F) -> &mut Self
    where
        F: FnMut(&Game<'_>, &RemovedEntity) -> Result<()> + 'static,
    {
        if kind == EntityKind::Building {
            self.problems.push("buildings aren't watched; on_entity_removed ignored".to_string());
        } else {
            self.handlers.removed.push((kind, Box::new(f)));
        }
        self
    }

    /// Adds a zone for [`GameEvent::ZoneEntered`] / [`GameEvent::ZoneLeft`] (see also
    /// [`Game::set_zone`]).
    pub fn zone(&mut self, name: &str, zone: Zone) -> &mut Self {
        if !zone.valid() {
            self.problems.push(alloc::format!("zone `{name}` has a non-finite or empty shape; not added"));
        } else {
            self.zones.retain(|(n, _)| n != name);
            self.zones.push((name.to_string(), zone));
        }
        self
    }

    /// Offers `f` to other mods as `name` ([`Game::call_export`]). `help` says what it takes and
    /// returns (shown by tools that list exports).
    pub fn export<F>(&mut self, name: &str, help: &str, f: F) -> &mut Self
    where
        F: FnMut(&Game<'_>, &Args) -> Result<Args> + 'static,
    {
        self.add_export(name, help, bus::KIND_EXPORT, Box::new(f))
    }

    /// A console command: an export the console lists and runs with the words typed after its
    /// name (numbers, `true`/`false` and words; see [`Args::parse_words`]). What it returns is
    /// shown as the result. `help` is the one-line usage shown next to it (`"x y z: teleport"`).
    pub fn command<F>(&mut self, name: &str, help: &str, f: F) -> &mut Self
    where
        F: FnMut(&Game<'_>, &Args) -> Result<Args> + 'static,
    {
        self.add_export(name, help, bus::KIND_COMMAND, Box::new(f))
    }

    fn add_export(&mut self, name: &str, help: &str, kind: u8, f: ExportFn) -> &mut Self {
        if !valid_name(name) {
            self.problems.push(alloc::format!("export name `{name}` is not lower-case letters, digits, `_.-:` (max 47); not registered"));
        } else if self.exports.iter().any(|e| e.name == name) {
            self.problems.push(alloc::format!("export `{name}` registered twice; keeping the first"));
        } else {
            self.exports.push(Export {
                name: name.to_string(),
                help: help.to_string(),
                kind,
                run: Some(f),
            });
        }
        self
    }
}

// --- Emitting and calling ---------------------------------------------------------------------------

impl Game<'_> {
    /// Sends event `name` with `args` to every mod's [`Mod::on`](crate::Mod::on) handlers (this
    /// mod's too), delivered on their next call. Encoded `args` must fit in 448 bytes.
    pub fn emit(&self, name: &str, args: Args) -> Result<()> {
        if !valid_name(name) {
            return Err(Error::InvalidArgument("an event name (lower-case letters, digits, `_.-:`, max 47)"));
        }
        let payload = args.encode();
        if payload.len() > bus::PAYLOAD_LEN {
            return Err(Error::InvalidArgument("event arguments over 448 bytes"));
        }
        let mut s = self.state.borrow_mut();
        match &s.events.bus {
            Some(b) => {
                if !b.post(name, &payload) {
                    return Err(Error::InvalidArgument("event too large"));
                }
            }
            None => {
                let sender = s.info.name.clone();
                if s.events.local.len() >= bus::EVENT_SLOTS {
                    s.events.local.remove(0);
                }
                s.events.local.push(bus::RawEvent { name: name.to_string(), sender, payload });
            }
        }
        Ok(())
    }

    /// Calls export `name` of mod `module` (its package name) with `args` and returns its result.
    /// Runs at once, inside this call, in the other mod. Errors: [`Error::NoSuchExport`] (no such
    /// mod running, or no such export), [`Error::Busy`] (the mod is running on another thread
    /// right now, or this is a call back into an export that is running), [`Error::Failed`] (the
    /// export returned an error; its message goes to this mod's log).
    pub fn call_export(&self, module: &str, name: &str, args: &Args) -> Result<Args> {
        match self.call_with_message(module, name, args) {
            Ok(a) => Ok(a),
            Err((e, msg)) => {
                if !msg.is_empty() {
                    crate::log!("call {module}.{name}: {msg}");
                }
                Err(e)
            }
        }
    }

    /// [`Game::call_export`], with the failure's message.
    pub(crate) fn call_with_message(&self, module: &str, name: &str, args: &Args) -> core::result::Result<Args, (Error, String)> {
        let own = self.state.borrow().info.name.clone();
        if module == own {
            return crate::runtime::run_export(self, name, args).map_err(|e| match e {
                ExportError::Missing => (Error::NoSuchExport, String::new()),
                ExportError::Running => (Error::Busy, String::new()),
                ExportError::Failed(m) => (Error::Failed("the export returned an error"), m),
            });
        }
        let entry = {
            let s = self.state.borrow();
            let Some(b) = &s.events.bus else { return Err((Error::NoSuchExport, "no bus between mods".into())) };
            b.entry(module, viper_rt::sys::now_ms())
        };
        let Some(entry) = entry else { return Err((Error::NoSuchExport, String::new())) };
        let input = args.encode();
        let mut out = alloc::vec![0u8; bus::OUT_LEN];
        let mut n = 0usize;
        // SAFETY: a running mod's registered entry, still mapped executable; the buffers are ours.
        let code = unsafe { entry(bus::KIND_EXPORT as u32, name.as_ptr(), name.len(), input.as_ptr(), input.len(), out.as_mut_ptr(), out.len(), &mut n) };
        let out = &out[..n.min(bus::OUT_LEN)];
        match code {
            bus::CALL_OK => Args::decode(out).ok_or((Error::Failed("the result didn't decode"), String::new())),
            bus::CALL_NO_EXPORT | bus::CALL_NOT_RUNNING => Err((Error::NoSuchExport, String::new())),
            bus::CALL_BUSY => Err((Error::Busy, String::new())),
            bus::CALL_TOO_LARGE => Err((Error::Failed("the result was over 4 KiB"), String::new())),
            bus::CALL_BAD_ARGS => Err((Error::Failed("the arguments didn't decode"), String::new())),
            _ => Err((Error::Failed("the export returned an error"), String::from_utf8_lossy(out).into_owned())),
        }
    }

    /// Every export and command on offer, this mod's included.
    pub fn exports(&self) -> Vec<ExportInfo> {
        let s = self.state.borrow();
        match &s.events.bus {
            Some(b) => b.exports(viper_rt::sys::now_ms()),
            None => {
                drop(s);
                crate::runtime::local_exports(&self.state.borrow().info.name)
            }
        }
    }

    /// The mods sharing the bus: `(package name, version, running)`.
    pub fn mods(&self) -> Vec<(String, String, bool)> {
        let s = self.state.borrow();
        s.events.bus.as_ref().map(|b| b.mods(viper_rt::sys::now_ms())).unwrap_or_default()
    }

    /// Whether this mod shares the bus with other mods (otherwise events and calls stay inside it).
    pub fn has_bus(&self) -> bool {
        self.state.borrow().events.bus.is_some()
    }

    /// Adds or replaces a zone for [`GameEvent::ZoneEntered`] / [`GameEvent::ZoneLeft`].
    pub fn set_zone(&self, name: &str, zone: Zone) -> Result<()> {
        if !zone.valid() {
            return Err(Error::InvalidArgument("a zone with a finite, non-empty shape"));
        }
        let mut s = self.state.borrow_mut();
        s.events.zones.retain(|(n, _)| n != name);
        s.events.zones.push((name.to_string(), zone));
        Ok(())
    }

    /// Removes a zone (a player inside gets no [`GameEvent::ZoneLeft`]). Returns whether it existed.
    pub fn remove_zone(&self, name: &str) -> bool {
        let mut s = self.state.borrow_mut();
        let n = s.events.zones.len();
        s.events.zones.retain(|(z, _)| z != name);
        n != s.events.zones.len()
    }

    /// Turns the comparing behind [`GameEvent`]s off (`false`) or back on (on by default when the
    /// mod has a handler). Off, nothing is read for them; back on, the next comparison starts
    /// fresh (changes while off aren't reported).
    pub fn watch_game_events(&self, on: bool) {
        self.state.borrow_mut().events.game_paused = !on;
    }

    /// The same for entity created / removed scans.
    pub fn watch_entities(&self, on: bool) {
        self.state.borrow_mut().events.entities_paused = !on;
    }

    /// The zones, by name.
    pub fn zones(&self) -> Vec<(String, Zone)> {
        self.state.borrow().events.zones.clone()
    }
}

/// Why a local export call didn't run.
pub(crate) enum ExportError {
    Missing,
    Running,
    Failed(String),
}

// --- Finding game events ----------------------------------------------------------------------------

/// The player's state at the last poll.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PlayerSnap {
    pub(crate) ped: usize,
    pub(crate) slot: u32,
    pub(crate) dead: bool,
    pub(crate) model: Option<Model>,
    /// The vehicle (address, slot) and seat.
    pub(crate) vehicle: Option<(usize, u32, Seat)>,
    pub(crate) weapon: Option<Weapon>,
    pub(crate) wanted: u32,
    pub(crate) interior: Option<u32>,
    pub(crate) waypoint: Option<(f32, f32)>,
    pub(crate) position: Option<Vec3>,
}

/// What a [`Watcher`] compares, in pure form (so the comparison is testable off the game).
pub(crate) fn diff_player(old: &PlayerSnap, new: &PlayerSnap, out: &mut Vec<PlayerChange>) {
    let new_ped = (new.ped, new.slot) != (old.ped, old.slot);
    if new.ped == 0 {
        return;
    }
    if new_ped || (old.dead && !new.dead) {
        out.push(PlayerChange::Spawned);
    }
    if !new_ped && !old.dead && new.dead {
        out.push(PlayerChange::Died);
    }
    if let (Some(a), Some(b)) = (old.model, new.model) {
        if a != b {
            out.push(PlayerChange::Model(a, b));
        }
    }
    match (old.vehicle, new.vehicle) {
        (None, Some((_, _, s))) => out.push(PlayerChange::Entered(s)),
        (Some((_, _, s)), None) => out.push(PlayerChange::Left(s)),
        (Some((va, sa, a)), Some((vb, sb, b))) if (va, sa) != (vb, sb) => {
            out.push(PlayerChange::Left(a));
            out.push(PlayerChange::Entered(b));
        }
        (Some((_, _, a)), Some((_, _, b))) if a != b => out.push(PlayerChange::Switched(a, b)),
        _ => {}
    }
    if old.weapon != new.weapon {
        out.push(PlayerChange::Weapon(old.weapon, new.weapon));
    }
    if old.wanted != new.wanted {
        out.push(PlayerChange::Wanted(old.wanted, new.wanted));
    }
    if old.interior != new.interior {
        out.push(PlayerChange::Interior(old.interior, new.interior));
    }
    match (old.waypoint, new.waypoint) {
        (a, Some(b)) if a != Some(b) => out.push(PlayerChange::WaypointSet(b)),
        (Some(_), None) => out.push(PlayerChange::WaypointCleared),
        _ => {}
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PlayerChange {
    Spawned,
    Died,
    Model(Model, Model),
    Entered(Seat),
    Left(Seat),
    Switched(Seat, Seat),
    Weapon(Option<Weapon>, Option<Weapon>),
    Wanted(u32, u32),
    Interior(Option<u32>, Option<u32>),
    WaypointSet((f32, f32)),
    WaypointCleared,
}

fn dist2d(p: Vec3, (x, y): (f32, f32)) -> f32 {
    Vec3::new(p.x - x, p.y - y, 0.0).length()
}

/// An entity a scan saw: `(address, slot, model)`.
type Seen = (usize, u32, Option<Model>);

/// Compares state between calls. Lives in the runtime.
#[derive(Default)]
pub(crate) struct Watcher {
    player: Option<PlayerSnap>,
    polled: u64,
    /// The waypoint already reported reached.
    reached: Option<(f32, f32)>,
    /// Zones the player is in.
    inside: Vec<String>,
    /// Per watched kind: the entities seen, sorted by address.
    entities: Vec<(EntityKind, Vec<Seen>)>,
    scanned: u64,
}

impl Watcher {
    /// Forgets the player's state, so the next poll is a new baseline.
    pub(crate) fn reset_player(&mut self) {
        self.player = None;
        self.reached = None;
        self.inside.clear();
    }

    /// Forgets the entities seen, so the next scan is a new baseline.
    pub(crate) fn reset_entities(&mut self) {
        self.entities.clear();
    }

    /// Reads the player's state (on the home thread, inside the hook).
    fn snap(g: &Game<'_>) -> PlayerSnap {
        let Ok(p) = g.player() else { return PlayerSnap::default() };
        let ped = p.entity();
        let mut s = PlayerSnap {
            ped: ped.address(),
            slot: ped.slot(),
            ..PlayerSnap::default()
        };
        s.dead = p.death_state().map(|d| d.is_dead()).unwrap_or(false);
        s.model = p.model().ok();
        s.position = p.position().ok();
        if let Ok(Some(v)) = p.vehicle() {
            let seat = v.occupants().ok().and_then(|o| o.into_iter().find(|(_, o)| o.entity().address() == s.ped).map(|(seat, _)| seat));
            let e = v.entity();
            s.vehicle = Some((e.address(), e.slot(), seat.unwrap_or(Seat::Driver)));
        }
        s.weapon = p.weapon_in_hand().ok().flatten();
        s.wanted = p.wanted_level().unwrap_or(0);
        s.interior = ped.interior().ok().flatten();
        s.waypoint = g.waypoint();
        s
    }

    /// The game events since the last poll, for `run` to hand to the handlers.
    pub(crate) fn poll<'g>(&mut self, g: &'g Game<'g>, now: u64, out: &mut Vec<GameEvent<'g>>) {
        if now.saturating_sub(self.polled) < PLAYER_POLL_MS {
            return;
        }
        self.polled = now;
        let new = Self::snap(g);
        let Some(old) = self.player.replace(new) else { return };
        let mut changes = Vec::new();
        diff_player(&old, &new, &mut changes);
        let ped = || Ped::from_ptr(new.ped);
        let vehicle = || new.vehicle.and_then(|(a, _, _)| Vehicle::from_ptr(a));
        for c in changes {
            match c {
                PlayerChange::Spawned => {
                    if let Some(ped) = ped() {
                        out.push(GameEvent::PlayerSpawned { ped });
                    }
                }
                PlayerChange::Died => out.push(GameEvent::PlayerDied),
                PlayerChange::Model(from, to) => out.push(GameEvent::PlayerModelChanged { from, to }),
                PlayerChange::Entered(seat) => {
                    if let Some(vehicle) = vehicle() {
                        out.push(GameEvent::EnteredVehicle { vehicle, seat });
                    }
                }
                PlayerChange::Left(seat) => out.push(GameEvent::LeftVehicle { seat }),
                PlayerChange::Switched(from, to) => {
                    if let Some(vehicle) = vehicle() {
                        out.push(GameEvent::SwitchedSeat { vehicle, from, to });
                    }
                }
                PlayerChange::Weapon(from, to) => out.push(GameEvent::WeaponChanged { from, to }),
                PlayerChange::Wanted(from, to) => out.push(GameEvent::WantedLevelChanged { from, to }),
                PlayerChange::Interior(from, to) => out.push(GameEvent::InteriorChanged { from, to }),
                PlayerChange::WaypointSet((x, y)) => out.push(GameEvent::WaypointSet { x, y }),
                PlayerChange::WaypointCleared => {
                    if let (Some(w), Some(p)) = (old.waypoint, new.position) {
                        if self.reached != Some(w) && dist2d(p, w) <= WAYPOINT_CLEARED_NEAR_M {
                            self.reached = Some(w);
                            out.push(GameEvent::WaypointReached { x: w.0, y: w.1 });
                        }
                    }
                    out.push(GameEvent::WaypointCleared);
                }
            }
        }
        if let (Some(w), Some(p)) = (new.waypoint, new.position) {
            if self.reached != Some(w) && dist2d(p, w) <= WAYPOINT_REACHED_M {
                self.reached = Some(w);
                out.push(GameEvent::WaypointReached { x: w.0, y: w.1 });
            }
        }
        // Zones.
        if let Some(p) = new.position {
            let zones = g.zones();
            for (name, z) in &zones {
                let was = self.inside.contains(name);
                let is = z.contains(p);
                if is && !was {
                    self.inside.push(name.clone());
                    out.push(GameEvent::ZoneEntered { zone: name.clone() });
                } else if was && !is {
                    self.inside.retain(|n| n != name);
                    out.push(GameEvent::ZoneLeft { zone: name.clone() });
                }
            }
            // Removed zones are forgotten without an event.
            self.inside.retain(|n| zones.iter().any(|(z, _)| z == n));
        }
    }

    /// The entities created and removed since the last scan, for the kinds in `kinds`.
    pub(crate) fn scan<'g>(&mut self, g: &'g Game<'g>, now: u64, kinds: &[EntityKind]) -> Scanned<'g> {
        let (mut created, mut removed) = (Vec::new(), Vec::new());
        if kinds.is_empty() || now.saturating_sub(self.scanned) < ENTITY_SCAN_MS {
            return (created, removed);
        }
        self.scanned = now;
        for &kind in kinds {
            let mut cur: Vec<(usize, u32, Entity<'g>)> = g.entities(kind).into_iter().map(|e| (e.address(), e.slot(), e)).collect();
            cur.sort_by_key(|&(a, s, _)| (a, s));
            let Some(i) = self.entities.iter().position(|(k, _)| *k == kind) else {
                // The baseline.
                let seen = cur.iter().map(|(a, s, e)| (*a, *s, e.model().ok())).collect();
                self.entities.push((kind, seen));
                continue;
            };
            let prev = core::mem::take(&mut self.entities[i].1);
            let (adds, gone) = diff_sorted(&prev, &cur);
            let mut next: Vec<Seen> = Vec::with_capacity(cur.len());
            let mut pi = 0;
            for (a, s, e) in &cur {
                while pi < prev.len() && (prev[pi].0, prev[pi].1) < (*a, *s) {
                    pi += 1;
                }
                let model = if pi < prev.len() && (prev[pi].0, prev[pi].1) == (*a, *s) { prev[pi].2 } else { e.model().ok() };
                next.push((*a, *s, model));
            }
            for j in adds {
                created.push(cur[j].2);
            }
            for j in gone {
                let (address, slot, model) = prev[j];
                removed.push(RemovedEntity { kind, address, slot, model });
            }
            self.entities[i].1 = next;
        }
        (created, removed)
    }
}

/// Entities that appeared and left since the last scan.
pub(crate) type Scanned<'g> = (Vec<Entity<'g>>, Vec<RemovedEntity>);

/// Indices into `cur` that aren't in `prev`, and into `prev` that aren't in `cur` (both sorted by
/// `(address, slot)`).
fn diff_sorted<T, U>(prev: &[(usize, u32, T)], cur: &[(usize, u32, U)]) -> (Vec<usize>, Vec<usize>) {
    let (mut adds, mut gone) = (Vec::new(), Vec::new());
    let (mut i, mut j) = (0, 0);
    while i < prev.len() || j < cur.len() {
        let p = prev.get(i).map(|x| (x.0, x.1));
        let c = cur.get(j).map(|x| (x.0, x.1));
        match (p, c) {
            (Some(p), Some(c)) if p == c => {
                i += 1;
                j += 1;
            }
            (Some(p), Some(c)) if p < c => {
                gone.push(i);
                i += 1;
            }
            (Some(_), None) => {
                gone.push(i);
                i += 1;
            }
            _ => {
                adds.push(j);
                j += 1;
            }
        }
    }
    (adds, gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones() {
        let s = Zone::sphere(Vec3::new(0.0, 0.0, 0.0), 10.0);
        assert!(s.contains(Vec3::new(6.0, 8.0, 0.0)));
        assert!(!s.contains(Vec3::new(6.0, 8.0, 1.0)));
        let c = Zone::circle(0.0, 0.0, 10.0);
        assert!(c.contains(Vec3::new(6.0, 8.0, 500.0)));
        let b = Zone::between(Vec3::new(10.0, 0.0, 5.0), Vec3::new(0.0, 10.0, -5.0));
        assert!(b.contains(Vec3::new(5.0, 5.0, 0.0)));
        assert!(!b.contains(Vec3::new(5.0, 5.0, 6.0)));
        assert!(!Zone::sphere(Vec3::new(0.0, 0.0, 0.0), 0.0).valid());
        assert!(!Zone::circle(f32::NAN, 0.0, 1.0).valid());
    }

    #[test]
    fn names() {
        assert!(valid_name("kills.total") && valid_name("tp") && valid_name("a-b:c_1"));
        assert!(!valid_name("") && !valid_name("Big") && !valid_name("a b") && !valid_name(&"x".repeat(48)));
    }

    fn snap() -> PlayerSnap {
        PlayerSnap {
            ped: 0x1000,
            slot: 3,
            model: Some(Model::from_hash(1)),
            ..PlayerSnap::default()
        }
    }

    #[test]
    fn player_changes() {
        let mut out = Vec::new();
        let a = snap();
        diff_player(&a, &a, &mut out);
        assert!(out.is_empty());

        let dead = PlayerSnap { dead: true, ..a };
        diff_player(&a, &dead, &mut out);
        assert_eq!(out, vec![PlayerChange::Died]);
        out.clear();
        diff_player(&dead, &a, &mut out);
        assert_eq!(out, vec![PlayerChange::Spawned], "back from dead");
        out.clear();
        let other = PlayerSnap { ped: 0x2000, model: Some(Model::from_hash(2)), ..a };
        diff_player(&dead, &other, &mut out);
        assert_eq!(out, vec![PlayerChange::Spawned, PlayerChange::Model(Model::from_hash(1), Model::from_hash(2))]);
        out.clear();

        let car = PlayerSnap { vehicle: Some((0x5000, 1, Seat::Driver)), ..a };
        diff_player(&a, &car, &mut out);
        assert_eq!(out, vec![PlayerChange::Entered(Seat::Driver)]);
        out.clear();
        let moved = PlayerSnap { vehicle: Some((0x5000, 1, Seat::Passenger(0))), ..a };
        diff_player(&car, &moved, &mut out);
        assert_eq!(out, vec![PlayerChange::Switched(Seat::Driver, Seat::Passenger(0))]);
        out.clear();
        let other_car = PlayerSnap { vehicle: Some((0x6000, 2, Seat::Driver)), ..a };
        diff_player(&moved, &other_car, &mut out);
        assert_eq!(out, vec![PlayerChange::Left(Seat::Passenger(0)), PlayerChange::Entered(Seat::Driver)]);
        out.clear();
        diff_player(&other_car, &a, &mut out);
        assert_eq!(out, vec![PlayerChange::Left(Seat::Driver)]);
        out.clear();

        let w = Some(Weapon::from_hash(7));
        let armed = PlayerSnap { weapon: w, wanted: 2, waypoint: Some((1.0, 2.0)), ..a };
        diff_player(&a, &armed, &mut out);
        assert_eq!(out, vec![PlayerChange::Weapon(None, w), PlayerChange::Wanted(0, 2), PlayerChange::WaypointSet((1.0, 2.0))]);
        out.clear();
        diff_player(&armed, &a, &mut out);
        assert_eq!(out, vec![PlayerChange::Weapon(w, None), PlayerChange::Wanted(2, 0), PlayerChange::WaypointCleared]);
        out.clear();

        let inside = PlayerSnap { interior: Some(0x0100_0007), ..a };
        diff_player(&a, &inside, &mut out);
        assert_eq!(out, vec![PlayerChange::Interior(None, Some(0x0100_0007))]);
        out.clear();

        diff_player(&a, &PlayerSnap::default(), &mut out);
        assert!(out.is_empty(), "no player: nothing");
    }

    #[test]
    fn pool_diff() {
        let prev = [(1usize, 0u32, ()), (5, 1, ()), (9, 2, ())];
        let cur = [(1usize, 0u32, ()), (7, 4, ()), (9, 2, ()), (12, 3, ())];
        assert_eq!(diff_sorted(&prev, &cur), (vec![1, 3], vec![1]));
        assert_eq!(diff_sorted::<(), ()>(&[], &[]), (vec![], vec![]));
        let same_addr_new_slot = [(1usize, 9u32, ())];
        assert_eq!(diff_sorted(&prev[..1], &same_addr_new_slot), (vec![0], vec![0]), "a reused address is a new entity");
    }
}
