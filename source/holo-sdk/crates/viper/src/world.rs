//! The world: the clock and date, how fast time passes, the weather and its blends, rain and snow,
//! lightning, traffic density, explosions and timecycle modifiers.
//!
//! Each of these is one call to the game's own script commands, and the game keeps the state
//! afterwards (a held rain level stays until cleared, a blend runs to its end), so nothing has to
//! be repeated.
//!
//! ```ignore
//! m.action("stormy_night", Key::F9, |g| {
//!     g.set_clock(23, 0)?;
//!     g.blend_weather(viper::weather::THUNDERSTORM, 20.0)?;
//!     g.set_rain_level(Some(1.0))?;
//!     viper::log!("weather now {:?}", g.weather_state());
//!     Ok(())
//! });
//! ```

use viper_rt::command::{self as raw, Args};
use viper_rt::layout::game as cmd;
use viper_rt::layout::Command;
use viper_rt::math::Vec3;

use crate::{Error, Game, Result};

/// Weather names the game uses, as the hashes [`Game::set_weather`] and [`Game::blend_weather`]
/// take. The game maps several of them to its own variants (the type it then reports can differ).
pub mod weather {
    pub const SUNNY: u32 = 0x614A_1F91;
    pub const CLEAR: u32 = 0x36A8_3D84;
    pub const MISTY: u32 = 0x5974_E8E5;
    pub const FOG: u32 = 0xD61B_DE01;
    pub const CLOUDS: u32 = 0x30FD_AF5C;
    pub const OVERCAST: u32 = 0xBB89_8D2D;
    pub const DARK_OVERCAST: u32 = 0x19D4_F1D9;
    pub const DRIZZLE: u32 = 0x995C_7F44;
    pub const SHOWER: u32 = 0xE726_79D5;
    pub const RAIN: u32 = 0x54A6_9840;
    pub const THUNDER: u32 = 0xB677_829F;
    pub const THUNDERSTORM: u32 = 0x7C1C_4A13;
    pub const HURRICANE: u32 = 0x320D_0951;
    pub const HAIL: u32 = 0x75A9_E268;
    pub const SANDSTORM: u32 = 0xB17F_6111;
}

/// The game's date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Date {
    /// 1 to 31.
    pub day: u32,
    /// 1 (January) to 12.
    pub month: u32,
    pub year: u32,
}

/// The weather as the game blends it: from one type to another, `blend` of the way (0 to 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeatherState {
    pub from: u32,
    pub to: u32,
    pub blend: f32,
}

/// The game's default length of a game minute, in real milliseconds.
pub const DEFAULT_MINUTE_MS: u32 = 5000;

fn finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

fn call0(c: &Command, slots: u32) -> raw::Results {
    // SAFETY: the command takes no arguments (its table entry's documented signature).
    unsafe { raw::call(c, &Args::new(), slots) }
}

impl Game<'_> {
    /// The game clock: (hour, minute, second).
    pub fn clock_time(&self) -> (u32, u32, u32) {
        let (h, m) = crate::commands::clock(self);
        (h, m, call0(&cmd::GET_CLOCK_SECONDS, 1).u32())
    }

    /// The game's date.
    pub fn date(&self) -> Date {
        Date {
            day: call0(&cmd::GET_CLOCK_DAY_OF_MONTH, 1).u32(),
            month: call0(&cmd::GET_CLOCK_MONTH, 1).u32() + 1,
            year: call0(&cmd::GET_CLOCK_YEAR, 1).u32(),
        }
    }

    /// The day of the week of the game's date: 0 (Sunday) to 6.
    pub fn weekday(&self) -> u32 {
        call0(&cmd::GET_CLOCK_DAY_OF_WEEK, 1).u32()
    }

    /// Sets the game's date (the weekday follows).
    pub fn set_date(&self, date: Date) -> Result<()> {
        let days = match date.month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if date.year % 4 == 0 && (date.year % 100 != 0 || date.year % 400 == 0) => 29,
            2 => 28,
            _ => return Err(Error::InvalidArgument("the month is 1 to 12")),
        };
        if !(1..=days).contains(&date.day) {
            return Err(Error::InvalidArgument("no such day in that month"));
        }
        if !(1970..=2499).contains(&date.year) {
            return Err(Error::InvalidArgument("the year is 1970 to 2499"));
        }
        let mut a = Args::new();
        a.u32(date.day).u32(date.month - 1).u32(date.year);
        // SAFETY: (i32 day, i32 month, i32 year).
        unsafe { raw::call(&cmd::SET_CLOCK_DATE, &a, 0) };
        Ok(())
    }

    /// Moves the clock forward by `hours`, `minutes` and `seconds` (the date rolls over at midnight).
    pub fn advance_clock(&self, hours: u32, minutes: u32, seconds: u32) -> Result<()> {
        if hours > 24 * 365 || minutes > 60 * 24 || seconds > 3600 {
            return Err(Error::InvalidArgument("advance by at most a year"));
        }
        let mut a = Args::new();
        a.u32(hours).u32(minutes).u32(seconds);
        // SAFETY: (i32, i32, i32).
        unsafe { raw::call(&cmd::ADD_TO_CLOCK_TIME, &a, 0) };
        Ok(())
    }

    /// How long a game minute lasts, in real milliseconds (the game's default is
    /// [`DEFAULT_MINUTE_MS`]; a game hour lasts 60 times that). Smaller runs the clock faster.
    pub fn set_minute_length(&self, ms: u32) -> Result<()> {
        if !(1..=3_600_000).contains(&ms) {
            return Err(Error::InvalidArgument("a game minute lasts 1 ms to an hour"));
        }
        let mut a = Args::new();
        a.u32(ms);
        // SAFETY: (i32 ms).
        unsafe { raw::call(&cmd::SET_MILLISECONDS_PER_GAME_MINUTE, &a, 0) };
        Ok(())
    }

    /// Back to the game's own clock speed.
    pub fn reset_minute_length(&self) {
        call0(&cmd::RESET_MILLISECONDS_PER_GAME_MINUTE, 0);
    }

    /// The weather the game is showing: the two types it blends and how far.
    pub fn weather_state(&self) -> WeatherState {
        let mut out = [0u32; 4];
        let mut a = Args::new();
        let p = out.as_mut_ptr();
        // SAFETY: inside `out`.
        a.ptr(p).ptr(unsafe { p.add(1) }).ptr(unsafe { p.add(2) });
        // SAFETY: (*mut u32, *mut u32, *mut f32): three writable slots of ours.
        unsafe { raw::call(&cmd::GET_CURR_WEATHER_STATE, &a, 0) };
        WeatherState { from: out[0], to: out[1], blend: f32::from_bits(out[2]) }
    }

    /// Blends from the current weather to `hash` over `seconds`; the natural cycle takes over
    /// after (use [`Game::set_weather`] to hold one).
    pub fn blend_weather(&self, hash: u32, seconds: f32) -> Result<()> {
        if !(seconds.is_finite() && seconds > 0.0 && seconds <= 3600.0) {
            return Err(Error::InvalidArgument("the blend takes 0 to 3600 s"));
        }
        if viper_rt::engine::weather_index(hash).is_none() {
            return Err(Error::InvalidArgument("the game has no such weather"));
        }
        let mut a = Args::new();
        a.u32(hash).f32(seconds).f32(0.0);
        // SAFETY: (u32, f32, f32).
        unsafe { raw::call(&cmd::SET_WEATHER_TYPE_OVERTIME, &a, 0) };
        Ok(())
    }

    /// Shows a blend between two weathers, `blend` of the way from `from` to `to` (0 to 1). The
    /// natural cycle moves on from there.
    pub fn set_weather_state(&self, from: u32, to: u32, blend: f32) -> Result<()> {
        if !(0.0..=1.0).contains(&blend) {
            return Err(Error::InvalidArgument("the blend is 0 to 1"));
        }
        if viper_rt::engine::weather_index(from).is_none() || viper_rt::engine::weather_index(to).is_none() {
            return Err(Error::InvalidArgument("the game has no such weather"));
        }
        let mut a = Args::new();
        a.u32(from).u32(to).f32(blend).bool(false);
        // SAFETY: (u32, u32, f32, bool).
        unsafe { raw::call(&cmd::SET_CURR_WEATHER_STATE, &a, 1) };
        Ok(())
    }

    /// Holds the rain at `level` (0 to 1) whatever the weather, or lets the weather decide again
    /// (`None`). The rain eases towards a new level over a few seconds.
    pub fn set_rain_level(&self, level: Option<f32>) -> Result<()> {
        self.weather_level(level, &cmd::SET_RAIN_LEVEL, &cmd::CLEAR_RAIN_LEVEL)
    }

    /// Holds the snow on the ground at `level` (0 to 1), or lets the weather decide (`None`).
    pub fn set_snow_level(&self, level: Option<f32>) -> Result<()> {
        self.weather_level(level, &cmd::SET_SNOW_LEVEL, &cmd::CLEAR_SNOW_LEVEL)
    }

    fn weather_level(&self, level: Option<f32>, set: &Command, clear: &Command) -> Result<()> {
        match level {
            Some(l) if (0.0..=1.0).contains(&l) => {
                let mut a = Args::new();
                a.f32(l);
                // SAFETY: (f32).
                unsafe { raw::call(set, &a, 0) };
            }
            Some(_) => return Err(Error::InvalidArgument("the level is 0 to 1")),
            None => {
                call0(clear, 0);
            }
        }
        Ok(())
    }

    /// Sets off an explosion of `kind` (an index into the game's explosion table) at a point.
    /// `damage` scales the damage it does (1 normal, 0 none), `shake` how much it shakes the camera
    /// (1 normal); an `invisible` one has no fireball, a silent one (`audible` false) no sound.
    pub fn add_explosion(&self, at: Vec3, kind: u32, damage: f32, audible: bool, invisible: bool, shake: f32) -> Result<()> {
        if !finite(at) {
            return Err(Error::InvalidArgument("non-finite position"));
        }
        if kind > 255 || !(0.0..=100.0).contains(&damage) || !(0.0..=100.0).contains(&shake) {
            return Err(Error::InvalidArgument("explosion kind 0 to 255, damage and shake 0 to 100"));
        }
        let mut a = Args::new();
        a.vec3(at).u32(kind).u32(0).f32(damage).bool(audible).bool(invisible).f32(shake);
        // SAFETY: (Vec3, i32, i32, f32, bool, bool, f32).
        unsafe { raw::call(&cmd::ADD_EXPLOSION, &a, 0) };
        Ok(())
    }

    /// Whether an explosion of `kind` (`None`: any) is going off within `radius` metres of a point.
    pub fn explosion_near(&self, kind: Option<u32>, at: Vec3, radius: f32) -> Result<bool> {
        if !finite(at) || !(radius.is_finite() && radius > 0.0) {
            return Err(Error::InvalidArgument("non-finite position or radius"));
        }
        let mut a = Args::new();
        a.i32(kind.map_or(-1, |k| k.min(255) as i32)).vec3(at).f32(radius);
        // SAFETY: (i32, Vec3, f32) -> bool.
        Ok(unsafe { raw::call(&cmd::IS_EXPLOSION_IN_SPHERE, &a, 1) }.bool())
    }

    /// Caps how much moving traffic the game puts around the player (0 none, 1 the game's own
    /// amount; it can only lower it), or gives the game its own amount back (`None`). Held until
    /// changed; vehicles already out drive on and are not replaced.
    pub fn set_traffic_density(&self, density: Option<f32>) -> Result<()> {
        self.density(density, &cmd::SET_RANDOM_VEHICLE_DENSITY, &cmd::RESET_RANDOM_VEHICLE_DENSITY)
    }

    /// Like [`Game::set_traffic_density`], for parked vehicles.
    pub fn set_parked_vehicle_density(&self, density: Option<f32>) -> Result<()> {
        self.density(density, &cmd::SET_PARKED_VEHICLE_DENSITY, &cmd::RESET_PARKED_VEHICLE_DENSITY)
    }

    fn density(&self, density: Option<f32>, set: &Command, reset: &Command) -> Result<()> {
        match density {
            Some(d) if (0.0..=1.0).contains(&d) => {
                let mut a = Args::new();
                a.f32(d);
                // SAFETY: (f32).
                unsafe { raw::call(set, &a, 0) };
            }
            Some(_) => return Err(Error::InvalidArgument("the density is 0 to 1")),
            None => {
                call0(reset, 0);
            }
        }
        Ok(())
    }

    /// Makes the weather's lightning flash once, a moment later, whatever the weather.
    pub fn lightning_flash(&self) {
        call0(&cmd::FORCE_LIGHTNING_FLASH, 0);
    }
}
