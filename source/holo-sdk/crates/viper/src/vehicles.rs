//! Vehicles: seats and occupants, engine. Backed by the game's own script commands
//! ([`crate::commands`]), so the game applies its own rules (which seats exist, who sits where).

use viper_rt::command::{self as raw, Args, Handle};
use viper_rt::layout::game as cmd;

use crate::{Error, Ped, Result, Vehicle};

/// A seat in a vehicle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Seat {
    Driver,
    /// Passenger seats, from 0 (front passenger) up.
    Passenger(u8),
}

impl Seat {
    /// The seat number scripts use: -1 for the driver, 0.. for passengers.
    pub fn script_index(self) -> i32 {
        match self {
            Seat::Driver => -1,
            Seat::Passenger(n) => n as i32,
        }
    }

    /// The seat with that script number (-1 driver, 0..=14 passengers).
    pub fn from_script_index(i: i32) -> Option<Seat> {
        match i {
            -1 => Some(Seat::Driver),
            0..=14 => Some(Seat::Passenger(i as u8)),
            _ => None,
        }
    }

    /// The engine's own seat number (0 driver, 1.. passengers).
    fn engine_index(self) -> u32 {
        (self.script_index() + 1) as u32
    }
}

impl<'g> Vehicle<'g> {
    fn handle_checked(&self) -> Result<Handle> {
        self.handle()
    }

    /// How many passengers fit (seats other than the driver's).
    ///
    /// A vehicle spawned in this same action reads 0 here (and its engine can't be started yet):
    /// the game finishes setting it up over the next frames, so use it from a later action or a
    /// timer ([`Game::after`](crate::Game::after)).
    pub fn passenger_seats(&self) -> Result<u32> {
        let mut a = Args::new();
        a.handle(self.handle_checked()?);
        // SAFETY: (Handle) -> i32.
        let n = unsafe { raw::call(&cmd::GET_VEHICLE_MAX_PASSENGERS, &a, 1) }.i32();
        Ok(n.max(0) as u32)
    }

    /// The ped in `seat`, if any.
    pub fn occupant(&self, seat: Seat) -> Result<Option<Ped<'g>>> {
        let mut a = Args::new();
        a.handle(self.handle_checked()?).i32(seat.script_index());
        // SAFETY: (Handle, i32) -> Handle.
        let h = unsafe { raw::call(&cmd::VEHICLE_SEAT_OCCUPANT, &a, 2) }.handle();
        // SAFETY: inside the hook (a live vehicle proves it).
        Ok(Ped::from_ptr(unsafe { raw::entity_from_handle(h) }))
    }

    /// The driver, if any.
    pub fn driver(&self) -> Result<Option<Ped<'g>>> {
        self.occupant(Seat::Driver)
    }

    /// Everyone in the vehicle, with their seats (driver first).
    pub fn occupants(&self) -> Result<alloc::vec::Vec<(Seat, Ped<'g>)>> {
        let mut out = alloc::vec::Vec::new();
        let seats = self.passenger_seats()?;
        for s in core::iter::once(Seat::Driver).chain((0..seats.min(15) as u8).map(Seat::Passenger)) {
            if let Some(p) = self.occupant(s)? {
                out.push((s, p));
            }
        }
        Ok(out)
    }

    /// Whether `seat` exists in this vehicle and nobody sits in it.
    pub fn is_seat_free(&self, seat: Seat) -> Result<bool> {
        self.seat_free_raw(seat.script_index())
    }

    /// Whether any seat is free.
    pub fn has_free_seat(&self) -> Result<bool> {
        self.seat_free_raw(-2)
    }

    fn seat_free_raw(&self, seat: i32) -> Result<bool> {
        let mut a = Args::new();
        a.handle(self.handle_checked()?).i32(seat);
        // SAFETY: (Handle, i32) -> bool.
        Ok(unsafe { raw::call(&cmd::IS_VEHICLE_SEAT_FREE, &a, 1) }.bool())
    }

    /// Starts (`true`) or stops the engine. `instantly` skips the starter; with `stay_off` a
    /// stopped engine stays off when a driver gets in or tries to drive.
    pub fn set_engine_on(&self, on: bool, instantly: bool, stay_off: bool) -> Result<()> {
        let mut a = Args::new();
        a.handle(self.handle_checked()?).bool(on).bool(instantly).bool(stay_off);
        // SAFETY: (Handle, bool, bool, bool).
        unsafe { raw::call(&cmd::SET_VEHICLE_ENGINE_ON, &a, 0) };
        Ok(())
    }

    /// Whether the engine is on.
    pub fn is_engine_on(&self) -> Result<bool> {
        let mut a = Args::new();
        a.handle(self.handle_checked()?);
        // SAFETY: (Handle) -> bool.
        Ok(unsafe { raw::call(&cmd::IS_VEHICLE_ENGINE_ON, &a, 1) }.bool())
    }
}

impl Vehicle<'_> {
    /// Changes top speed and pull by `percent`: -99 (barely moves) to 100 (twice as fast); 0 is
    /// stock. The game keeps it for as long as the vehicle exists.
    pub fn set_power_percent(&self, percent: f32) -> Result<()> {
        if !percent.is_finite() || !(-99.0..=100.0).contains(&percent) {
            return Err(Error::InvalidArgument("the power change is -99 to 100 percent"));
        }
        let mut a = Args::new();
        a.handle(self.handle_checked()?).f32(percent);
        // SAFETY: (Handle, f32).
        unsafe { raw::call(&cmd::MODIFY_VEHICLE_TOP_SPEED, &a, 0) };
        Ok(())
    }

    /// The power change set with [`Vehicle::set_power_percent`] (0 when stock).
    pub fn power_percent(&self) -> Result<f32> {
        // SAFETY: `live` checked the vehicle.
        unsafe { viper_rt::engine::vehicle_top_speed_pct(self.live()?) }.ok_or(Error::Refused("the vehicle has no damage state"))
    }

    /// Sets how dirty the vehicle looks: 0 clean to 1 filthy. Dirt builds up again while it's
    /// driven.
    pub fn set_dirt(&self, dirt: f32) -> Result<()> {
        if !dirt.is_finite() || !(0.0..=1.0).contains(&dirt) {
            return Err(Error::InvalidArgument("dirt is 0 to 1"));
        }
        let mut a = Args::new();
        a.handle(self.handle_checked()?).f32(dirt);
        // SAFETY: (Handle, f32).
        unsafe { raw::call(&cmd::SET_VEHICLE_DIRT_LEVEL, &a, 0) };
        Ok(())
    }

    /// How dirty the vehicle is, 0 clean to 1.
    pub fn dirt(&self) -> Result<f32> {
        // SAFETY: `live` checked the vehicle.
        unsafe { viper_rt::engine::vehicle_dirt(self.live()?) }.ok_or(Error::Refused("the vehicle has no paint state"))
    }
}

/// A vehicle door.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Door {
    FrontLeft,
    FrontRight,
    RearLeft,
    RearRight,
    Hood,
    Trunk,
}

impl Door {
    /// The door number the game's commands use.
    pub fn index(self) -> i32 {
        self as i32
    }
}

impl Vehicle<'_> {
    /// How many doors the vehicle has (hood and trunk included).
    pub fn door_count(&self) -> Result<u32> {
        let mut a = Args::new();
        a.handle(self.handle_checked()?);
        // SAFETY: (Handle) -> i32.
        Ok(unsafe { raw::call(&cmd::GET_VEHICLE_DOOR_COUNT, &a, 1) }.i32().max(0) as u32)
    }

    /// How many wheels the vehicle has (0 for boats).
    pub fn wheel_count(&self) -> Result<u32> {
        let mut a = Args::new();
        a.handle(self.handle_checked()?);
        // SAFETY: (Handle) -> i32.
        Ok(unsafe { raw::call(&cmd::GET_VEHICLE_WHEEL_COUNT, &a, 1) }.i32().max(0) as u32)
    }

    /// How far `door` is open: 0 shut to 1 wide open (0 if the vehicle has no such door).
    pub fn door_open_ratio(&self, door: Door) -> Result<f32> {
        let mut a = Args::new();
        a.handle(self.handle_checked()?).i32(door.index());
        // SAFETY: (Handle, i32) -> f32.
        Ok(unsafe { raw::call(&cmd::GET_VEHICLE_DOOR_ANGLE_RATIO, &a, 1) }.f32())
    }
}

impl Ped<'_> {
    /// Puts the ped in `seat` of `vehicle` at once (no walking up, no door animation). Whoever sat
    /// there is moved out by the game.
    pub fn put_in_vehicle(&self, vehicle: &Vehicle<'_>, seat: Seat) -> Result<()> {
        let (ped, veh) = (self.live()?, vehicle.live()?);
        if seat != Seat::Driver && seat.script_index() as u32 >= vehicle.passenger_seats()? {
            return Err(Error::InvalidArgument("the vehicle has no such seat"));
        }
        // SAFETY: both checked live.
        if unsafe { viper_rt::engine::seat_ped(ped, veh, seat.engine_index()) } {
            Ok(())
        } else {
            Err(Error::Refused("the ped can't be seated"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Seat;

    #[test]
    fn seat_numbers() {
        assert_eq!(Seat::Driver.script_index(), -1);
        assert_eq!(Seat::Driver.engine_index(), 0);
        assert_eq!(Seat::Passenger(0).engine_index(), 1);
        assert_eq!(Seat::from_script_index(-1), Some(Seat::Driver));
        assert_eq!(Seat::from_script_index(2), Some(Seat::Passenger(2)));
        assert_eq!(Seat::from_script_index(-2), None);
        assert_eq!(Seat::from_script_index(15), None);
    }
}
