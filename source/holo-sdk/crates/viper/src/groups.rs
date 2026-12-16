//! Who is friends with whom, and peds that move together.
//!
//! **Relationship groups** are the game's own: every ped belongs to one (the player's is
//! [`RelationshipGroup::PLAYER`]), and each group has a relationship to each other group, from
//! [`Relationship::Companion`] to [`Relationship::Hate`]. The AI acts on them: peds attack groups
//! they hate when they meet them and help their companions. A mod moves peds between the groups
//! the game has ([`Game::relationship_groups`]) and changes how groups treat each other. New
//! groups can't be added from a mod (the game only creates them for a running script).
//!
//! **Squads** keep a few peds with a leader, in a formation: they follow the leader on foot, get
//! into the leader's vehicle with it, get out with it, and (with [`Squad::defend`]) fight
//! whoever hurts the leader. A squad is run by VIper from a timer, on top of the game's tasks
//! ([`crate::Task`]).
//!
//! ```ignore
//! let me = g.player()?;
//! let guard = g.spawn_ped(model, me.ahead(2.0)?, 0.0)?;
//! guard.set_relationship_group(RelationshipGroup::PLAYER)?; // a companion of the player
//! g.squad(&me)?.member(&guard)?.formation(Formation::Wedge, 2.5).defend(40.0).start();
//! ```

use alloc::vec::Vec;

use viper_rt::command::{self as raw, Args, Handle};
use viper_rt::engine;
use viper_rt::layout::game as g;
use viper_rt::math::Vec3;

use crate::schedule::Flow;
use crate::tasks::{Gait, TaskKind};
use crate::{Error, Game, Ped, Result, Seat, TaskId};

/// One of the game's relationship groups, by the hash of its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelationshipGroup(u32);

impl RelationshipGroup {
    /// The player's group.
    pub const PLAYER: Self = Self::from_name("PLAYER");

    /// A group by name (hashed like the game's names; case-insensitive).
    pub const fn from_name(name: &str) -> Self {
        Self(viper_rt::hash::joaat(name))
    }
    pub const fn from_hash(hash: u32) -> Self {
        Self(hash)
    }
    pub const fn hash(self) -> u32 {
        self.0
    }
}

impl core::fmt::Display for RelationshipGroup {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "relationship group {:#010x}", self.0)
    }
}

/// How one relationship group treats another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Relationship {
    /// On the same side: they help each other.
    Companion = 0,
    Respect = 1,
    Like = 2,
    Neutral = 3,
    Dislike = 4,
    /// Attack on sight.
    Hate = 5,
}

impl Game<'_> {
    /// Every relationship group the game has.
    pub fn relationship_groups(&self) -> Vec<RelationshipGroup> {
        engine::relationship_groups().into_iter().map(RelationshipGroup).collect()
    }

    /// Whether the game has that group.
    pub fn has_relationship_group(&self, group: RelationshipGroup) -> bool {
        engine::relationship_group(group.0) != 0
    }

    fn known(&self, group: RelationshipGroup) -> Result<()> {
        if self.has_relationship_group(group) {
            Ok(())
        } else {
            Err(Error::NotFound)
        }
    }

    /// How `group` treats `other` from now on (one direction; see
    /// [`Game::set_relationship_both`]).
    pub fn set_relationship(&self, group: RelationshipGroup, other: RelationshipGroup, rel: Relationship) -> Result<()> {
        self.known(group)?;
        self.known(other)?;
        let mut a = Args::new();
        a.u32(rel as u32).u32(group.0).u32(other.0);
        // SAFETY: (u32 relationship, u32 group, u32 group).
        unsafe { raw::call(&g::SET_RELATIONSHIP_BETWEEN_GROUPS, &a, 0) };
        Ok(())
    }

    /// Sets the relationship both ways.
    pub fn set_relationship_both(&self, a: RelationshipGroup, b: RelationshipGroup, rel: Relationship) -> Result<()> {
        self.set_relationship(a, b, rel)?;
        self.set_relationship(b, a, rel)
    }
}

impl Ped<'_> {
    /// Moves the ped into `group` (one the game has: [`Game::has_relationship_group`]). It also
    /// becomes the group the ped returns to.
    pub fn set_relationship_group(&self, group: RelationshipGroup) -> Result<()> {
        if engine::relationship_group(group.0) == 0 {
            return Err(Error::NotFound);
        }
        let h = self.handle()?;
        for c in [&g::SET_PED_RELATIONSHIP_GROUP, &g::SET_PED_DEFAULT_RELATIONSHIP_GROUP] {
            let mut a = Args::new();
            a.handle(h).u32(group.0);
            // SAFETY: (Handle, u32 group hash).
            unsafe { raw::call(c, &a, 0) };
        }
        Ok(())
    }
}

// --- Squads --------------------------------------------------------------------------------------

/// Where squad members stand around their leader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Formation {
    /// Side by side, abreast of the leader.
    Line,
    /// One behind the other, behind the leader.
    Column,
    /// A V opening backwards, the leader at its point.
    Wedge,
    /// Around the leader.
    Circle,
}

impl Formation {
    /// The offset (leader's frame: x right, y ahead) of member `i` of `n`, `spacing` metres apart.
    pub fn offset(self, i: usize, n: usize, spacing: f32) -> Vec3 {
        let k = (i + 1) as f32;
        match self {
            Formation::Line => {
                // Alternate right and left: 1, -1, 2, -2, ...
                let side = if i % 2 == 0 { 1.0 } else { -1.0 };
                Vec3::new(side * spacing * ((i / 2) + 1) as f32, 0.0, 0.0)
            }
            Formation::Column => Vec3::new(0.0, -spacing * k, 0.0),
            Formation::Wedge => {
                let side = if i % 2 == 0 { 1.0 } else { -1.0 };
                let row = ((i / 2) + 1) as f32;
                Vec3::new(side * spacing * row, -spacing * row, 0.0)
            }
            Formation::Circle => {
                let n = n.max(1) as f32;
                // Start behind the leader and go round.
                let a = core::f32::consts::PI + core::f32::consts::TAU * i as f32 / n;
                Vec3::new(sin(a) * spacing, cos(a) * spacing, 0.0)
            }
        }
    }
}

// Small sin/cos for the circle (no libm in a freestanding image).
fn sin(x: f32) -> f32 {
    // Wrap to -pi..pi without fmod (callers pass small multiples of tau).
    let mut x = x;
    for _ in 0..64 {
        if x > core::f32::consts::PI {
            x -= core::f32::consts::TAU;
        } else if x < -core::f32::consts::PI {
            x += core::f32::consts::TAU;
        } else {
            break;
        }
    }
    // Bhaskara-style approximation, good to ~0.2 %.
    let s = if x < 0.0 { -1.0 } else { 1.0 };
    let x = x.abs();
    let p = x * (core::f32::consts::PI - x);
    s * 16.0 * p / (5.0 * core::f32::consts::PI * core::f32::consts::PI - 4.0 * p)
}
fn cos(x: f32) -> f32 {
    sin(x + core::f32::consts::FRAC_PI_2)
}

/// A leader and the peds that keep with it. Built with [`Game::squad`], run with
/// [`Squad::start`] (stop it with [`Game::cancel`]).
pub struct Squad<'g, 'r> {
    game: &'g Game<'r>,
    leader: Handle,
    members: Vec<Handle>,
    formation: Formation,
    spacing: f32,
    gait: Gait,
    defend: Option<f32>,
}

impl<'g, 'r> Squad<'g, 'r> {
    /// Adds a member (up to 15).
    pub fn member(mut self, ped: &Ped<'_>) -> Result<Self> {
        if self.members.len() >= 15 {
            return Err(Error::InvalidArgument("a squad has at most 15 members"));
        }
        let h = ped.handle()?;
        if h != self.leader && !self.members.contains(&h) {
            self.members.push(h);
        }
        Ok(self)
    }
    /// The formation and the distance between neighbours in it (default: wedge, 2 m).
    pub fn formation(mut self, f: Formation, spacing: f32) -> Self {
        self.formation = f;
        self.spacing = if spacing.is_finite() { spacing.clamp(0.5, 20.0) } else { 2.0 };
        self
    }
    /// How members catch up (default: run).
    pub fn gait(mut self, gait: Gait) -> Self {
        self.gait = gait;
        self
    }
    /// Members fight back when the leader gets hurt: they take on the leader's enemies within
    /// `radius` metres (peds whose group is hostile to theirs), then fall back into formation.
    pub fn defend(mut self, radius: f32) -> Self {
        self.defend = (radius > 0.0 && radius.is_finite()).then_some(radius);
        self
    }

    /// Starts keeping the squad together (about once a second). It stops by itself when the
    /// leader or every member is gone.
    pub fn start(self) -> TaskId {
        let Squad {
            game,
            leader,
            mut members,
            formation,
            spacing,
            gait,
            defend,
        } = self;
        let mut last_health: Option<i32> = None;
        let mut fighting_until = 0u64;
        game.every(1000, move |g| {
            let Some(lead) = g.ped_from_handle(leader) else {
                return Ok(Flow::Stop);
            };
            members.retain(|&m| g.ped_from_handle(m).is_some_and(|p| p.is_alive()));
            if members.is_empty() {
                return Ok(Flow::Stop);
            }
            let now = g.now_ms();
            let health = lead.health().ok();
            let hurt = matches!((last_health, health), (Some(a), Some(b)) if b < a);
            last_health = health;
            let lead_pos = lead.position()?;
            // SAFETY: `live` checks the leader.
            let lead_car = unsafe { engine::ped_vehicle(lead.live()?) }.and_then(crate::Vehicle::from_ptr);
            let n = members.len();
            for (i, &m) in members.iter().enumerate() {
                let Some(p) = g.ped_from_handle(m) else { continue };
                // SAFETY: `live` checks the member.
                let car = unsafe { engine::ped_vehicle(p.live()?) };
                match &lead_car {
                    Some(lc) => {
                        if car != Some(lc.address()) {
                            let enter = p.task_of(TaskKind::ENTER_VEHICLE)?.status(g);
                            let seats = lc.passenger_seats().unwrap_or(0);
                            if !enter.is_active() && (i as u32) < seats {
                                p.enter_vehicle(lc, Seat::Passenger(i as u8), gait, Some(20_000))?;
                            }
                        }
                        continue;
                    }
                    None => {
                        if let Some(c) = car.and_then(crate::Vehicle::from_ptr) {
                            if !p.task_of(TaskKind::LEAVE_VEHICLE)?.status(g).is_active() {
                                p.leave_vehicle(&c)?;
                            }
                            continue;
                        }
                    }
                }
                if let Some(r) = defend {
                    if hurt {
                        p.fight_nearby(lead_pos, r)?;
                        fighting_until = now + 15_000;
                    }
                    if now < fighting_until && p.task_of(TaskKind::FIGHT)?.status(g).is_active() {
                        continue;
                    }
                }
                let follow = p.task_of(TaskKind::FOLLOW)?.status(g);
                let far = p.position()?.distance(lead_pos) > spacing * (n as f32 + 2.0) + 4.0;
                if !follow.is_active() || far {
                    p.follow(&lead.entity(), formation.offset(i, n, spacing), gait, None)?;
                }
            }
            Ok(Flow::Continue)
        })
    }
}

impl<'r> Game<'r> {
    /// A [`Squad`] led by `leader` (the player or any ped).
    pub fn squad<'g>(&'g self, leader: &Ped<'_>) -> Result<Squad<'g, 'r>> {
        Ok(Squad {
            game: self,
            leader: leader.handle()?,
            members: Vec::new(),
            formation: Formation::Wedge,
            spacing: 2.0,
            gait: Gait::Run,
            defend: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_hashes() {
        assert_eq!(RelationshipGroup::PLAYER.hash(), 0x6F07_83F5);
        assert_eq!(RelationshipGroup::from_name("player"), RelationshipGroup::PLAYER);
    }

    #[test]
    fn formations() {
        let w0 = Formation::Wedge.offset(0, 3, 2.0);
        let w1 = Formation::Wedge.offset(1, 3, 2.0);
        assert_eq!((w0.x, w0.y), (2.0, -2.0));
        assert_eq!((w1.x, w1.y), (-2.0, -2.0));
        assert_eq!(Formation::Column.offset(2, 3, 1.5).y, -4.5);
        assert_eq!(Formation::Line.offset(2, 4, 1.0).x, 2.0);
        for i in 0..6 {
            let c = Formation::Circle.offset(i, 6, 3.0);
            let r = (c.x * c.x + c.y * c.y).sqrt();
            assert!((r - 3.0).abs() < 0.05, "{i}: {r}");
        }
        let behind = Formation::Circle.offset(0, 4, 2.0);
        assert!(behind.y < -1.9 && behind.x.abs() < 0.05);
    }

    #[test]
    fn approx_trig() {
        for k in -20..=20 {
            let x = k as f32 * 0.37;
            assert!((sin(x) - x.sin()).abs() < 0.01, "sin {x}");
            assert!((cos(x) - x.cos()).abs() < 0.01, "cos {x}");
        }
    }
}
