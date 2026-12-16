//! Talking to the player through the game's own UI: help text, subtitles and map blips.
//!
//! Each of these is one call; the game keeps the text up for its duration and the blip on the map
//! until it is removed, so nothing has to be repeated.
//!
//! ```ignore
//! m.action("mark_here", Key::F9, |g| {
//!     let me = g.player()?;
//!     let blip = g.add_blip(g.waypoint_blip_type()?, me.position()?)?;
//!     g.help_text("Marked your position on the map.", 5000)?;
//!     g.subtitle("Remember this place.", 4000)?;
//!     viper::log!("blip {:?}", blip);
//!     Ok(())
//! });
//! ```

use alloc::string::String;
use alloc::vec::Vec;

use viper_rt::engine::gameui as ui;
use viper_rt::math::Vec3;

use viper_rt::engine::Pool;

use crate::game::Follow;
use crate::{Error, Game, Ped, Result, Vehicle};

/// How long "until cleared" help text is asked to stay up: an hour.
const HELP_FOREVER_MS: u32 = 3_600_000;

/// A blip type: what the game's map data defines a blip to look like (icon, colour, label). The
/// game names them `BLIP_STYLE_...` and refers to them by the name's hash. The same entries serve
/// as styles layered over a blip ([`Game::set_blip_style`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlipType(pub u32);

impl BlipType {
    /// The player's own map waypoint.
    pub const WAYPOINT: BlipType = BlipType::named("BLIP_STYLE_WAYPOINT");
    /// A plain location marker.
    pub const LOCATION: BlipType = BlipType::named("BLIP_STYLE_LOCATION");
    /// A mission objective.
    pub const OBJECTIVE: BlipType = BlipType::named("BLIP_STYLE_OBJECTIVE");
    /// A car.
    pub const CAR: BlipType = BlipType::named("BLIP_STYLE_CAR");
    /// An area: use with [`Game::add_radius_blip`].
    pub const RADIUS: BlipType = BlipType::named("BLIP_STYLE_RADIUS");
    /// An area drawn as an outline.
    pub const RADIUS_OUTLINE: BlipType = BlipType::named("BLIP_STYLE_RADIUS_OUTLINE");

    // Styles to layer over a blip ([`Game::set_blip_style`]).
    /// Friendly (the game's ally colour).
    pub const FRIENDLY: BlipType = BlipType::named("BLIP_STYLE_FRIENDLY");
    /// Enemy (the game's hostile colour).
    pub const ENEMY: BlipType = BlipType::named("BLIP_STYLE_ENEMY");
    /// Neutral.
    pub const NEUTRAL: BlipType = BlipType::named("BLIP_STYLE_NEUTRAL");
    /// Flashing.
    pub const FLASH: BlipType = BlipType::named("BLIP_STYLE_WARNING_FLASH");
    /// A flashing area.
    pub const RADIUS_FLASH: BlipType = BlipType::named("BLIP_STYLE_RADIUS_FLASH");
    /// Plain colours (the game's own debugging colours).
    pub const RED: BlipType = BlipType::named("BLIP_STYLE_DEBUG_RED");
    pub const GREEN: BlipType = BlipType::named("BLIP_STYLE_DEBUG_GREEN");
    pub const BLUE: BlipType = BlipType::named("BLIP_STYLE_DEBUG_BLUE");
    pub const YELLOW: BlipType = BlipType::named("BLIP_STYLE_DEBUG_YELLOW");
    pub const PINK: BlipType = BlipType::named("BLIP_STYLE_DEBUG_PINK");

    /// The type with this name (e.g. `"BLIP_STYLE_WAYPOINT"`). Whether the game has it shows when
    /// a blip is made with it, or in [`Game::blip_types`].
    pub const fn named(name: &str) -> Self {
        BlipType(viper_rt::hash::joaat(name))
    }
}

/// A blip on the map. A plain id: keep it across actions, check it with [`Game::blip_exists`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Blip(u32);

impl Blip {
    /// The game's id for the blip.
    pub fn id(self) -> u32 {
        self.0
    }
}

/// A subtitle line on screen, for [`Game::remove_subtitle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subtitle(u32);

impl Subtitle {
    pub fn id(self) -> u32 {
        self.0
    }
}

/// What the game holds for a blip (see [`Game::blip_info`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlipInfo {
    pub kind: BlipType,
    /// Where it is, for a blip on a fixed point.
    pub position: Option<Vec3>,
    /// The game has taken the blip up (until then, changes to it are queued).
    pub applied: bool,
    /// Marked for removal.
    pub removing: bool,
}

impl Game<'_> {
    /// The text for a text-table label in the player's language (`None` if no loaded text has it).
    pub fn text(&self, label: u32) -> Option<String> {
        viper_rt::engine::text(label)
    }

    /// Replaces the text the game shows for a text-table label (e.g. a vehicle's name), in the
    /// player's language. The new text can't be longer (in UTF-8 bytes) than the current one; it
    /// lasts until the game reloads that text (a language change). New labels can't be added.
    pub fn replace_text(&self, label: u32, text: &str) -> Result<()> {
        let room = self.text_room(label);
        match ui::replace_text(label, text, room) {
            Ok(room) => {
                self.set_text_room(label, room);
                Ok(())
            }
            Err(None) => Err(Error::NotFound),
            Err(Some(_)) => Err(Error::InvalidArgument("text longer than the label's current text")),
        }
    }

    /// Shows `text` in the game's hint box for `ms` milliseconds.
    pub fn help_text(&self, text: &str, ms: u32) -> Result<()> {
        if ui::show_text_for(text, ms) {
            Ok(())
        } else {
            Err(Error::NotInGame)
        }
    }

    /// Shows `text` in the game's hint box until [`Game::clear_help_text`] (or another mod's or the
    /// game's own hint replaces it).
    pub fn help_text_until_cleared(&self, text: &str) -> Result<()> {
        self.help_text(text, HELP_FOREVER_MS)
    }

    /// Takes the hint box down (also the game's own hints and [`Game::notify`] messages).
    pub fn clear_help_text(&self) -> Result<()> {
        if ui::clear_text() {
            Ok(())
        } else {
            Err(Error::NotInGame)
        }
    }

    /// Shows a big message across the top of the screen for `seconds`: `title` in large letters,
    /// `subtitle` in a small label above it (the game's own banner).
    pub fn big_message(&self, title: &str, subtitle: &str, seconds: f32) -> Result<()> {
        if !(seconds.is_finite() && seconds > 0.0) {
            return Err(Error::InvalidArgument("seconds must be positive"));
        }
        if ui::show_titled(title, subtitle, seconds) {
            Ok(())
        } else {
            Err(Error::NotInGame)
        }
    }

    /// Shows a subtitle line at the bottom of the screen for `ms` milliseconds.
    pub fn subtitle(&self, text: &str, ms: u32) -> Result<Subtitle> {
        if text.is_empty() {
            return Err(Error::InvalidArgument("empty subtitle"));
        }
        ui::show_subtitle(text, ms).map(Subtitle).ok_or(Error::NotInGame)
    }

    /// Takes a subtitle down before its time is up.
    pub fn remove_subtitle(&self, line: Subtitle) {
        ui::remove_subtitle(line.0);
    }

    /// Every blip type the game's map data defines.
    pub fn blip_types(&self) -> Vec<BlipType> {
        ui::blip_types().into_iter().map(BlipType).collect()
    }

    /// The type of the player's own map waypoint.
    pub fn waypoint_blip_type(&self) -> Result<BlipType> {
        ui::waypoint_blip_type().filter(|&h| h != 0).map(BlipType).ok_or(Error::NotInGame)
    }

    /// Puts a blip of `kind` on the map at a world position.
    pub fn add_blip(&self, kind: BlipType, at: Vec3) -> Result<Blip> {
        if !(at.x.is_finite() && at.y.is_finite() && at.z.is_finite()) {
            return Err(Error::InvalidArgument("non-finite position"));
        }
        if ui::blip_mgr() == 0 {
            return Err(Error::NotInGame);
        }
        ui::create_point_blip(kind.0, at)
            .map(Blip)
            .ok_or(Error::Refused("blip (unknown type, or no free blip)"))
    }

    /// Whether the blip is still on the map.
    pub fn blip_exists(&self, blip: Blip) -> bool {
        ui::blip_from_id(blip.0) != 0
    }

    /// What the game holds for a blip.
    pub fn blip_info(&self, blip: Blip) -> Result<BlipInfo> {
        let f = ui::blip_fields(blip.0).ok_or(Error::EntityGone)?;
        Ok(BlipInfo {
            kind: BlipType(f.type_hash),
            position: f.point.map(|p| Vec3::new(p[0], p[1], p[2])),
            applied: f.applied == 1,
            removing: f.removing != 0,
        })
    }

    /// Takes a blip off the map.
    pub fn remove_blip(&self, blip: Blip) -> Result<()> {
        self.unfollow(blip.0);
        if ui::remove_blip(blip.0) {
            Ok(())
        } else {
            Err(Error::EntityGone)
        }
    }

    /// Puts an area blip of `kind` on the map: a circle of `radius` metres around a point.
    pub fn add_radius_blip(&self, kind: BlipType, at: Vec3, radius: f32) -> Result<Blip> {
        if !(at.x.is_finite() && at.y.is_finite() && at.z.is_finite()) {
            return Err(Error::InvalidArgument("non-finite position"));
        }
        if !(radius.is_finite() && radius > 0.0) {
            return Err(Error::InvalidArgument("radius must be positive"));
        }
        if ui::blip_mgr() == 0 {
            return Err(Error::NotInGame);
        }
        ui::create_radius_blip(kind.0, at, radius)
            .map(Blip)
            .ok_or(Error::Refused("blip (unknown type, or no free blip)"))
    }

    /// Puts a blip of `kind` on the map that follows a vehicle: a point blip that VIper moves to the
    /// vehicle on every hook call (several times a second), until the blip or the vehicle is gone.
    pub fn add_blip_on_vehicle(&self, kind: BlipType, vehicle: &Vehicle<'_>) -> Result<Blip> {
        let at = vehicle.position()?;
        let blip = self.add_blip(kind, at)?;
        self.follow(Follow {
            blip: blip.0,
            ent: vehicle.live()?,
            slot: vehicle.slot,
            pool: Pool::Vehicles,
        });
        Ok(blip)
    }

    /// Puts a blip of `kind` on the map that follows a ped: a point blip that VIper moves to the
    /// ped on every hook call (several times a second), until the blip or the ped is gone.
    pub fn add_blip_on_ped(&self, kind: BlipType, ped: &Ped<'_>) -> Result<Blip> {
        let at = ped.position()?;
        let blip = self.add_blip(kind, at)?;
        self.follow(Follow {
            blip: blip.0,
            ent: ped.live()?,
            slot: ped.slot,
            pool: Pool::Peds,
        });
        Ok(blip)
    }

    /// The name the map shows for a blip.
    pub fn set_blip_name(&self, blip: Blip, name: &str) -> Result<()> {
        ui::set_blip_name(blip.0, name).then_some(()).ok_or(Error::EntityGone)
    }

    /// Names a blip with a text label (see [`Game::text`]).
    pub fn set_blip_label(&self, blip: Blip, label: u32) -> Result<()> {
        ui::set_blip_label(blip.0, label).then_some(()).ok_or(Error::EntityGone)
    }

    /// Replaces a blip's type (its icon and look).
    pub fn set_blip_type(&self, blip: Blip, kind: BlipType) -> Result<()> {
        if !self.blip_exists(blip) {
            return Err(Error::EntityGone);
        }
        ui::set_blip_type(blip.0, kind.0)
            .then_some(())
            .ok_or(Error::Refused("no such blip type"))
    }

    /// Layers a style over a blip's look, or takes it off. Styles are entries of the same table as
    /// blip types: the game's data defines colours, flashing, sizes and the like as such entries.
    pub fn set_blip_style(&self, blip: Blip, style: BlipType, on: bool) -> Result<()> {
        ui::set_blip_style(blip.0, style.0, on).then_some(()).ok_or(Error::EntityGone)
    }

    /// The styles layered over a blip.
    pub fn blip_styles(&self, blip: Blip) -> Vec<BlipType> {
        ui::blip_styles(blip.0).into_iter().map(BlipType).collect()
    }

    /// Sets the player's map waypoint: the game marks it and draws the route there.
    pub fn set_waypoint(&self, at: Vec3) -> Result<()> {
        if !(at.x.is_finite() && at.y.is_finite() && at.z.is_finite()) {
            return Err(Error::InvalidArgument("non-finite position"));
        }
        ui::set_waypoint(at.x, at.y, at.z).then_some(()).ok_or(Error::NotInGame)
    }

    /// Clears the player's map waypoint (and its route).
    pub fn clear_waypoint(&self) -> Result<()> {
        ui::clear_waypoint().then_some(()).ok_or(Error::NotInGame)
    }

    /// `(in use, capacity)` of the game's blips.
    pub fn blip_count(&self) -> Option<(u32, u32)> {
        ui::blip_pool_usage()
    }
}

#[cfg(test)]
mod tests {
    use super::BlipType;

    #[test]
    fn waypoint_type_hash() {
        // The hash the game uses for its map waypoint's blip type.
        assert_eq!(BlipType::WAYPOINT.0, 0x85C4_987B);
        // Entries the game's blip table has (dumped from the game).
        assert_eq!(BlipType::RED.0, 0x66C7_28B8);
        assert_eq!(BlipType::FLASH.0, 0x9C49_F9FA);
    }
}
