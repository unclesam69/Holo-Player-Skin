//! The game's control actions: what the player's controller (or keyboard and mouse) is doing,
//! in the game's own terms (jump, attack, aim, move...), whatever the bindings are.
//!
//! A [`Control`] is the hash of the action's name, e.g. `control!("INPUT_JUMP")`. Reads reflect
//! the game's last input update; "just pressed" and "just released" compare it with the update
//! before, so a hook call can miss a short tap between two of VIper's calls: prefer [`pressed`]
//! polled from an `every` timer, or VIper's own key bindings, for reliable presses.
//!
//! ```ignore
//! use viper::controls::{self, Control};
//! const JUMP: Control = viper::control!("INPUT_JUMP");
//! if controls::pressed(g, JUMP) { viper::log!("jump held, stick x {}", controls::value(g, controls::MOVE_LR)); }
//! ```

use viper_rt::command::{self as raw, Args};
use viper_rt::layout::game as cmd;
use viper_rt::layout::Command;

use crate::Game;

/// A control action, by the hash of its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Control(u32);

impl Control {
    /// The control action with this name (case-insensitive), e.g. `"INPUT_JUMP"`.
    pub const fn named(name: &str) -> Control {
        Control(viper_rt::hash::joaat(name))
    }
    pub const fn from_hash(hash: u32) -> Control {
        Control(hash)
    }
    pub const fn hash(self) -> u32 {
        self.0
    }
}

/// A [`Control`] by name, hashed at compile time: `control!("INPUT_JUMP")`.
#[macro_export]
macro_rules! control {
    ($name:literal) => {{
        const C: $crate::controls::Control = $crate::controls::Control::named($name);
        C
    }};
}

/// Common control actions (all in the game's tables).
pub const JUMP: Control = Control::named("INPUT_JUMP");
pub const SPRINT: Control = Control::named("INPUT_SPRINT");
pub const ATTACK: Control = Control::named("INPUT_ATTACK");
pub const AIM: Control = Control::named("INPUT_AIM");
pub const RELOAD: Control = Control::named("INPUT_RELOAD");
pub const DUCK: Control = Control::named("INPUT_DUCK");
pub const COVER: Control = Control::named("INPUT_COVER");
pub const ENTER: Control = Control::named("INPUT_ENTER");
pub const CONTEXT: Control = Control::named("INPUT_CONTEXT");
pub const PHONE: Control = Control::named("INPUT_PHONE");
/// Movement stick, left/right (-1.0 left to 1.0 right).
pub const MOVE_LR: Control = Control::named("INPUT_MOVE_LR");
/// Movement stick, up/down (-1.0 up/forward, 1.0 down/back).
pub const MOVE_UD: Control = Control::named("INPUT_MOVE_UD");
/// Camera stick, left/right.
pub const LOOK_LR: Control = Control::named("INPUT_LOOK_LR");
/// Camera stick, up/down.
pub const LOOK_UD: Control = Control::named("INPUT_LOOK_UD");
pub const VEH_ACCELERATE: Control = Control::named("INPUT_VEH_ACCELERATE");
pub const FRONTEND_ACCEPT: Control = Control::named("INPUT_FRONTEND_ACCEPT");
pub const FRONTEND_PAUSE: Control = Control::named("INPUT_FRONTEND_PAUSE");

/// The player's controls (pad 0).
const PAD: i32 = 0;

fn query(c: &Command, control: Control) -> raw::Results {
    let mut a = Args::new();
    a.i32(PAD).u32(control.0);
    // SAFETY: every control query takes (i32 pad, u32 control) and writes one slot.
    unsafe { raw::call(c, &a, 1) }
}

/// Whether the control is held.
pub fn pressed(_: &Game<'_>, control: Control) -> bool {
    query(&cmd::IS_CONTROL_PRESSED, control).bool()
}

/// Whether the control is up.
pub fn released(_: &Game<'_>, control: Control) -> bool {
    query(&cmd::IS_CONTROL_RELEASED, control).bool()
}

/// Whether the control went down in the game's last input update.
pub fn just_pressed(_: &Game<'_>, control: Control) -> bool {
    query(&cmd::IS_CONTROL_JUST_PRESSED, control).bool()
}

/// Whether the control went up in the game's last input update.
pub fn just_released(_: &Game<'_>, control: Control) -> bool {
    query(&cmd::IS_CONTROL_JUST_RELEASED, control).bool()
}

/// The control's value: -1.0 to 1.0 for sticks, 0.0 to 1.0 for buttons and triggers.
pub fn value(_: &Game<'_>, control: Control) -> f32 {
    query(&cmd::GET_CONTROL_NORMAL, control).f32()
}

/// The control's raw value, not clamped (mouse movement can exceed 1.0).
pub fn raw_value(_: &Game<'_>, control: Control) -> f32 {
    query(&cmd::GET_CONTROL_UNBOUND_NORMAL, control).f32()
}

/// Disables the control action for the game's current input update: it reads as up and does
/// nothing. The game clears the disable at its next update (measured: within 150 ms), which is how
/// its own scripts use it, every frame. VIper's code runs a few times a second, not every frame, so
/// it can't hold a control disabled; this is for blocking one press at the moment you check it.
pub fn disable(_: &Game<'_>, control: Control) {
    let mut a = Args::new();
    a.i32(PAD).u32(control.0).bool(false);
    // SAFETY: (i32 pad, u32 control, bool).
    unsafe { raw::call(&cmd::DISABLE_CONTROL_ACTION, &a, 0) };
}

/// Like [`disable`], but also disables related actions bound to the same input (`disableRelatedActions = true`).
pub fn disable_with_related(_: &Game<'_>, control: Control) {
    disable_with_related_raw(control);
}

/// Thread-safe internal helper: `DISABLE_CONTROL_ACTION` takes its own engine locks (`0x144BC94F0`
/// / `0x14198C8A0`), so the runtime can call it on every hook tick (~30 Hz) across worker threads
/// to keep menu-conflicting controls (Up/phone, Esc/map) continuously blocked without gaps.
pub(crate) fn disable_with_related_raw(control: Control) {
    let mut a = Args::new();
    a.i32(PAD).u32(control.0).bool(true);
    // SAFETY: (i32 pad, u32 control, bool); verified lock-protected in the game.
    unsafe { raw::call(&cmd::DISABLE_CONTROL_ACTION, &a, 0) };
}

/// [`disable`] without a [`Game`], for the runtime's per-hook-call blocking (the command takes its
/// own engine locks; see [`disable_with_related_raw`]).
pub(crate) fn disable_raw(control: Control) {
    let mut a = Args::new();
    a.i32(PAD).u32(control.0).bool(false);
    // SAFETY: (i32 pad, u32 control, bool); verified lock-protected in the game.
    unsafe { raw::call(&cmd::DISABLE_CONTROL_ACTION, &a, 0) };
}

/// Every control action the player's controls have (unordered; names are hashed, so compare with
/// [`Control::named`]). Empty if this game build's map isn't known. With [`pressed`], it shows what
/// a button drives: hold it and see which actions read as held.
pub fn all(_: &Game<'_>) -> alloc::vec::Vec<Control> {
    viper_rt::engine::controls::action_hashes().into_iter().map(Control).collect()
}

/// Disables every control action of the player's controls (pad, keyboard and mouse alike) for
/// `ms` milliseconds; the game keeps the deadline. `false` if this game build doesn't have it.
pub fn disable_all_for(_: &Game<'_>, ms: u32) -> bool {
    viper_rt::engine::controls::disable_all_for(ms)
}

/// Enables a disabled control action again.
pub fn enable(_: &Game<'_>, control: Control) {
    let mut a = Args::new();
    a.i32(PAD).u32(control.0);
    // SAFETY: (i32 pad, u32 control).
    unsafe { raw::call(&cmd::ENABLE_CONTROL_ACTION, &a, 0) };
}
