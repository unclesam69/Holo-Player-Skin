//! Controller (gamepad) state reading, press detection, and navigation repeat.
//!
//! Reads physical XInput controllers directly via [`crate::win32::xinput_get_state`] (when the
//! game window has focus), and also merges recent raw real-controller button state published on
//! the shared VIper bus ([`crate::bus::recent_raw_pad_buttons`]) so native DualSense / GameInput
//! controllers work seamlessly even while game input is suppressed during an open mod menu.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU16, AtomicU64, AtomicU8, Ordering};

use crate::keys::RELEASE_DEBOUNCE_MS;

/// Standard `XINPUT_GAMEPAD_*` button bitmasks.
pub const BTN_DPAD_UP: u16 = 0x0001;
pub const BTN_DPAD_DOWN: u16 = 0x0002;
pub const BTN_DPAD_LEFT: u16 = 0x0004;
pub const BTN_DPAD_RIGHT: u16 = 0x0008;
pub const BTN_START: u16 = 0x0010;
pub const BTN_BACK: u16 = 0x0020;
pub const BTN_LEFT_THUMB: u16 = 0x0040;
pub const BTN_RIGHT_THUMB: u16 = 0x0080;
pub const BTN_LB: u16 = 0x0100;
pub const BTN_RB: u16 = 0x0200;
pub const BTN_A: u16 = 0x1000;
pub const BTN_B: u16 = 0x2000;
pub const BTN_X: u16 = 0x4000;
pub const BTN_Y: u16 = 0x8000;

/// Left-stick threshold for directional menu navigation (~49% of full deflection),
/// high enough to completely ignore typical stick drift.
pub const STICK_NAV_DEADZONE: i16 = 16_000;

/// Delay (ms) before a held directional/page button starts auto-repeating in a menu.
pub const REPEAT_INITIAL_MS: u64 = 350;

/// Interval (ms) between auto-repeat events while a directional/page button is held.
pub const REPEAT_INTERVAL_MS: u64 = 90;

/// A logical controller button (Xbox naming; PlayStation equivalents: A=Cross, B=Circle,
/// X=Square, Y=Triangle, LB=L1, RB=R1, Start=Options, Back=Create/Share).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PadButton {
    Up,
    Down,
    Left,
    Right,
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    Start,
    Back,
    LeftThumb,
    RightThumb,
}

impl PadButton {
    /// Every button, in declaration order.
    pub const ALL: &'static [PadButton] = &[
        PadButton::Up,
        PadButton::Down,
        PadButton::Left,
        PadButton::Right,
        PadButton::A,
        PadButton::B,
        PadButton::X,
        PadButton::Y,
        PadButton::Lb,
        PadButton::Rb,
        PadButton::Start,
        PadButton::Back,
        PadButton::LeftThumb,
        PadButton::RightThumb,
    ];

    /// The `XINPUT_GAMEPAD_*` bitmask for this button.
    pub const fn bit(self) -> u16 {
        match self {
            PadButton::Up => BTN_DPAD_UP,
            PadButton::Down => BTN_DPAD_DOWN,
            PadButton::Left => BTN_DPAD_LEFT,
            PadButton::Right => BTN_DPAD_RIGHT,
            PadButton::A => BTN_A,
            PadButton::B => BTN_B,
            PadButton::X => BTN_X,
            PadButton::Y => BTN_Y,
            PadButton::Lb => BTN_LB,
            PadButton::Rb => BTN_RB,
            PadButton::Start => BTN_START,
            PadButton::Back => BTN_BACK,
            PadButton::LeftThumb => BTN_LEFT_THUMB,
            PadButton::RightThumb => BTN_RIGHT_THUMB,
        }
    }

    /// Whether holding this button should auto-repeat in menu navigation.
    pub const fn is_repeatable(self) -> bool {
        matches!(
            self,
            PadButton::Up
                | PadButton::Down
                | PadButton::Left
                | PadButton::Right
                | PadButton::Lb
                | PadButton::Rb
        )
    }
}

/// Button names a chord may use, by bit, with every accepted spelling (compared without case,
/// spaces, `-` or `_`). The first spelling is how [`format_chord`] writes the button.
const CHORD_NAMES: &[(u16, &[&str])] = &[
    (BTN_BACK, &["View", "Back", "Select", "Share", "Create"]),
    (BTN_START, &["Menu", "Start", "Options"]),
    (BTN_DPAD_UP, &["DPadUp", "Up", "DUp"]),
    (BTN_DPAD_DOWN, &["DPadDown", "Down", "DDown"]),
    (BTN_DPAD_LEFT, &["DPadLeft", "Left", "DLeft"]),
    (BTN_DPAD_RIGHT, &["DPadRight", "Right", "DRight"]),
    (BTN_LB, &["LB", "L1"]),
    (BTN_RB, &["RB", "R1"]),
    (BTN_LEFT_THUMB, &["L3", "LS", "LeftThumb", "LeftStick"]),
    (BTN_RIGHT_THUMB, &["R3", "RS", "RightThumb", "RightStick"]),
    (BTN_A, &["A", "Cross"]),
    (BTN_B, &["B", "Circle"]),
    (BTN_X, &["X", "Square"]),
    (BTN_Y, &["Y", "Triangle"]),
];

/// Why a chord text was refused ([`parse_chord`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChordError {
    /// A name that is no pad button.
    Unknown,
    /// LT / RT (L2 / R2) are analog, not buttons.
    Trigger,
    /// The same button twice.
    Repeated,
    /// Fewer than two buttons: one button alone is always a game action.
    TooFew,
}

impl core::fmt::Display for ChordError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            ChordError::Unknown => "unknown button (use A B X Y LB RB L3 R3 View Menu DPadUp/Down/Left/Right)",
            ChordError::Trigger => "triggers (LT / RT) can't be in a chord",
            ChordError::Repeated => "a button is named twice",
            ChordError::TooFew => "a chord needs at least two buttons",
        })
    }
}

fn chord_name_eq(text: &str, name: &str) -> bool {
    let mut t = text.chars().filter(|c| !matches!(c, ' ' | '-' | '_'));
    let mut n = name.chars();
    loop {
        match (t.next(), n.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(&b) => {}
            _ => return false,
        }
    }
}

/// Reads a pad chord like `"View+DPadDown"`, `"L3+R3"` or `"LB + RB + DPadUp"`: two or more
/// buttons joined by `+` (Xbox or PlayStation names, any case). Returns the `BTN_*` mask.
pub fn parse_chord(text: &str) -> Result<u16, ChordError> {
    let mut mask = 0u16;
    let mut count = 0;
    for part in text.split('+') {
        let part = part.trim();
        if ["LT", "RT", "L2", "R2", "LeftTrigger", "RightTrigger"].iter().any(|n| chord_name_eq(part, n)) {
            return Err(ChordError::Trigger);
        }
        let bit = CHORD_NAMES
            .iter()
            .find(|(_, names)| names.iter().any(|n| chord_name_eq(part, n)))
            .map(|&(bit, _)| bit)
            .ok_or(ChordError::Unknown)?;
        if mask & bit != 0 {
            return Err(ChordError::Repeated);
        }
        mask |= bit;
        count += 1;
    }
    if count < 2 {
        return Err(ChordError::TooFew);
    }
    Ok(mask)
}

/// A chord mask as text, e.g. `"View + DPadDown"` (in a fixed button order).
pub fn format_chord(mask: u16) -> alloc::string::String {
    let mut out = alloc::string::String::new();
    for &(bit, names) in CHORD_NAMES {
        if mask & bit != 0 {
            if !out.is_empty() {
                out.push_str(" + ");
            }
            out.push_str(names[0]);
        }
    }
    out
}

/// The default controller-menu chord: View (Back / Create) + D-pad down.
pub const DEFAULT_MENU_CHORD: u16 = BTN_BACK | BTN_DPAD_DOWN;

/// Snapshot of the player's controller state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PadState {
    /// `XINPUT_GAMEPAD_*` button bitmask.
    pub buttons: u16,
    pub left_stick_x: i16,
    pub left_stick_y: i16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub connected: bool,
}

impl PadState {
    /// Whether the digital button bit alone is held (ignores left stick).
    pub const fn is_button_down(&self, button: PadButton) -> bool {
        self.buttons & button.bit() != 0
    }

    /// Whether `button` is active for menu navigation (directional buttons also accept left-stick
    /// deflection past [`STICK_NAV_DEADZONE`]).
    pub const fn is_down(&self, button: PadButton) -> bool {
        if self.is_button_down(button) {
            return true;
        }
        match button {
            PadButton::Up => self.left_stick_y > STICK_NAV_DEADZONE,
            PadButton::Down => self.left_stick_y < -STICK_NAV_DEADZONE,
            PadButton::Left => self.left_stick_x < -STICK_NAV_DEADZONE,
            PadButton::Right => self.left_stick_x > STICK_NAV_DEADZONE,
            _ => false,
        }
    }
}

/// Test-only injected controller buttons held down until a local timestamp, merged into
/// [`read_game_pad`]. Inert until [`inject_pad`] is called.
static INJECTED_BUTTONS: AtomicU16 = AtomicU16::new(0);
static INJECTED_UNTIL: AtomicU64 = AtomicU64::new(0);

/// Holds `buttons` (`BTN_*` bitmask) down until `until_ms` (`0` releases).
pub fn inject_pad(buttons: u16, until_ms: u64) {
    INJECTED_BUTTONS.store(buttons, Ordering::Relaxed);
    INJECTED_UNTIL.store(if buttons == 0 { 0 } else { until_ms }, Ordering::Release);
}

fn merge_injected(state: &mut PadState, now_ms: u64) {
    let until = INJECTED_UNTIL.load(Ordering::Acquire);
    if until == 0 || now_ms >= until {
        return;
    }
    let b = INJECTED_BUTTONS.load(Ordering::Relaxed);
    if b != 0 {
        state.buttons |= b;
        state.connected = true;
    }
}

#[inline]
fn stronger_axis(a: i16, b: i16) -> i16 {
    if b.unsigned_abs() > a.unsigned_abs() {
        b
    } else {
        a
    }
}

/// Reads the current controller state from connected XInput controllers (when the game window is
/// focused) and any fresh raw controller buttons published on the shared VIper bus (e.g. native
/// DualSense HID pads via `viper_kbm`).
pub fn read_game_pad(now_ms: u64) -> PadState {
    let (mut out, bus_buttons) = read_xinput_and_bus(now_ms);
    if bus_buttons != 0 {
        out.connected = true;
        out.buttons |= bus_buttons;
    }
    out
}

/// [`read_game_pad`] in two parts: XInput pads (with test injections) and the raw buttons fresh on
/// the bus (0: none). The bus carries what another mod read from the same pad (a menu host's relay
/// of the game's pad devices, `viper_kbm`), so a reader that sees those devices itself can leave it
/// out instead of reading one press twice, a moment apart.
pub fn read_xinput_and_bus(now_ms: u64) -> (PadState, u16) {
    let mut out = PadState::default();
    let mut bus = 0u16;
    if crate::win32::focused_window().is_some() {
        for user_index in 0..4u32 {
            if let Some(st) = crate::win32::xinput_get_state(user_index) {
                out.connected = true;
                out.buttons |= st.gamepad.buttons;
                out.left_stick_x = stronger_axis(out.left_stick_x, st.gamepad.thumb_lx);
                out.left_stick_y = stronger_axis(out.left_stick_y, st.gamepad.thumb_ly);
                out.left_trigger = out.left_trigger.max(st.gamepad.left_trigger);
                out.right_trigger = out.right_trigger.max(st.gamepad.right_trigger);
            }
        }
        bus = crate::bus::recent_raw_pad_buttons(now_ms).unwrap_or(0);
    }
    merge_injected(&mut out, now_ms);
    (out, bus)
}

// --- GameInput -----------------------------------------------------------------------------------

/// `GameInputGamepadButtons` -> `XINPUT_GAMEPAD_*`.
const GAMEINPUT_BUTTONS: [(u32, u16); 14] = [
    (0x0001, BTN_START),
    (0x0002, BTN_BACK),
    (0x0004, BTN_A),
    (0x0008, BTN_B),
    (0x0010, BTN_X),
    (0x0020, BTN_Y),
    (0x0040, BTN_DPAD_UP),
    (0x0080, BTN_DPAD_DOWN),
    (0x0100, BTN_DPAD_LEFT),
    (0x0200, BTN_DPAD_RIGHT),
    (0x0400, BTN_LB),
    (0x0800, BTN_RB),
    (0x1000, BTN_LEFT_THUMB),
    (0x2000, BTN_RIGHT_THUMB),
];

/// `GameInputGamepadState`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GameInputGamepad {
    pub buttons: u32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
}

impl GameInputGamepad {
    /// The same pad as an XInput-style [`PadState`] (`connected`: there is a reading).
    pub fn to_pad_state(&self) -> PadState {
        let axis = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0) as i16;
        let trigger = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u8;
        PadState {
            buttons: gameinput_to_xinput(self.buttons),
            left_stick_x: axis(self.left_x),
            left_stick_y: axis(self.left_y),
            left_trigger: trigger(self.left_trigger),
            right_trigger: trigger(self.right_trigger),
            connected: true,
        }
    }
}

/// `GameInputGamepadButtons` bits as `XINPUT_GAMEPAD_*` bits.
pub fn gameinput_to_xinput(bits: u32) -> u16 {
    GAMEINPUT_BUTTONS.iter().filter(|(gi, _)| bits & gi != 0).fold(0, |b, (_, x)| b | x)
}

/// The game's pad-device button mask (bit = the game's button index) as `XINPUT_GAMEPAD_*` bits.
pub fn device_to_xinput(mask: u32) -> u16 {
    let gi = viper_layout::game::PAD_DEVICE_BUTTON_BITS
        .iter()
        .filter(|(index, _)| mask & (1u32 << index) != 0)
        .fold(0, |b, (_, gi)| b | gi);
    gameinput_to_xinput(gi)
}

/// One of the game's own pad devices, as its update left it ([`read_game_devices`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GameDevicePad {
    pub connected: bool,
    /// Bit = the game's button index ([`viper_layout::game::PAD_DEVICE_BUTTON_BITS`]).
    pub buttons: u32,
    /// Left x, left y (up positive).
    pub left: (f32, f32),
}

impl GameDevicePad {
    /// The same pad as an XInput-style [`PadState`].
    pub fn to_pad_state(&self) -> PadState {
        let axis = |v: f32| if v.is_finite() { (v.clamp(-1.0, 1.0) * 32767.0) as i16 } else { 0 };
        PadState {
            buttons: device_to_xinput(self.buttons),
            left_stick_x: axis(self.left.0),
            left_stick_y: axis(self.left.1),
            left_trigger: 0,
            right_trigger: 0,
            connected: self.connected,
        }
    }
}

/// The pads as the game itself holds them: its four pad devices, filled from the platform's
/// reading (GameInput or whatever the runtime puts behind it: a native DualSense under LARP, an
/// Xbox pad, a runtime's keyboard stand-in pad) before control actions are computed. The most
/// direct source there is: it does not depend on how the runtime hands the game its pad, and it
/// reads the same while a mod menu disables the game's controls. `None`: not linked into a game
/// build with these devices, or no pad connected. Connected pads are combined.
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub fn read_game_devices() -> Option<PadState> {
    use viper_layout::game as g;
    if !crate::link::is_linked() {
        return None;
    }
    let vtable = crate::link::game_addr(g::PAD_DEVICE_VTABLE);
    let mut out: Option<PadState> = None;
    for i in 0..g::PAD_DEVICE_COUNT {
        let dev = crate::link::game_addr(g::PAD_DEVICES) + i * g::PAD_DEVICE_STRIDE;
        // SAFETY: static data of the linked game image (the devices are constructed at start; the
        // vtable check below rejects anything else).
        let pad = unsafe {
            use core::ptr::read_volatile as rd;
            if rd(dev as *const usize) != vtable {
                continue;
            }
            GameDevicePad {
                connected: rd((dev + g::PAD_DEVICE_CONNECTED) as *const u8) == 1,
                buttons: rd((dev + g::PAD_DEVICE_BUTTONS) as *const u32),
                left: (
                    rd((dev + g::PAD_DEVICE_STICKS) as *const f32),
                    -rd((dev + g::PAD_DEVICE_STICKS + 4) as *const f32),
                ),
            }
        };
        if !pad.connected {
            continue;
        }
        let s = pad.to_pad_state();
        out = Some(match out {
            None => s,
            Some(o) => PadState {
                buttons: o.buttons | s.buttons,
                left_stick_x: stronger_axis(o.left_stick_x, s.left_stick_x),
                left_stick_y: stronger_axis(o.left_stick_y, s.left_stick_y),
                left_trigger: 0,
                right_trigger: 0,
                connected: true,
            },
        });
    }
    out
}

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
pub fn read_game_devices() -> Option<PadState> {
    None
}

/// What the last [`read_gameinput`] found, for the menus' source line.
static GAMEINPUT_STATUS: AtomicU8 = AtomicU8::new(0);
const GI_UNTRIED: u8 = 0;
const GI_NO_IMPORT: u8 = 1;
const GI_CREATE_FAILED: u8 = 2;
const GI_NO_READING: u8 = 3;
const GI_READING: u8 = 4;

/// The last [`read_gameinput`]'s outcome: `untried`, `no GameInputCreate`, `create failed`,
/// `no reading`, `reading`.
pub fn gameinput_status() -> &'static str {
    match GAMEINPUT_STATUS.load(Ordering::Relaxed) {
        GI_NO_IMPORT => "no GameInputCreate",
        GI_CREATE_FAILED => "create failed",
        GI_NO_READING => "no reading",
        GI_READING => "reading",
        GI_UNTRIED | _ => "untried",
    }
}

/// The pad the game reads, through GameInput (the API the game takes its pad from): Xbox pads, a
/// DualSense the runtime presents as a pad, a scripted test pad. Unlike the game's controls, it
/// reads the same while the game's control actions are disabled (an open mod menu disables them),
/// and unlike XInput it sees every pad the game sees. `None`: no GameInput or no pad reading.
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub fn read_gameinput() -> Option<GameInputGamepad> {
    use core::sync::atomic::AtomicUsize;
    // 0 = not tried, 1 = being created, 2 = ready, 3 = unavailable.
    static STATE: AtomicU8 = AtomicU8::new(0);
    static GAME_INPUT: AtomicUsize = AtomicUsize::new(0);
    type Create = unsafe extern "system" fn(*mut usize) -> i32;
    type CurrentReading = unsafe extern "system" fn(usize, u32, usize, *mut usize) -> i32;
    type GamepadState = unsafe extern "system" fn(usize, *mut GameInputGamepad) -> bool;
    type Release = unsafe extern "system" fn(usize) -> u32;
    const KIND_GAMEPAD: u32 = 0x0004_0000;
    match STATE.load(Ordering::Acquire) {
        2 => {}
        0 if STATE.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_ok() => {
            // SAFETY: the game image is mapped (we run inside it); `GameInputCreate` takes an out pointer.
            let create = unsafe { gameinput_create() };
            if create.is_none() {
                GAMEINPUT_STATUS.store(GI_NO_IMPORT, Ordering::Relaxed);
            }
            let gi = create.and_then(|create| {
                let create: Create = unsafe { core::mem::transmute(create) };
                let mut gi = 0usize;
                let ok = unsafe { create(&mut gi) } >= 0 && gi != 0;
                if !ok {
                    GAMEINPUT_STATUS.store(GI_CREATE_FAILED, Ordering::Relaxed);
                }
                ok.then_some(gi)
            });
            match gi {
                Some(gi) => {
                    GAME_INPUT.store(gi, Ordering::Relaxed);
                    STATE.store(2, Ordering::Release);
                }
                None => {
                    STATE.store(3, Ordering::Release);
                    return None;
                }
            }
        }
        _ => return None,
    }
    let gi = GAME_INPUT.load(Ordering::Relaxed);
    // SAFETY: `gi` is an IGameInput (slot 4: GetCurrentReading); a reading is an IGameInputReading
    // (slot 2: Release, slot 22: GetGamepadState), released after use.
    unsafe {
        let vt = *(gi as *const *const usize);
        let current: CurrentReading = core::mem::transmute(*vt.add(4));
        let mut reading = 0usize;
        if current(gi, KIND_GAMEPAD, 0, &mut reading) < 0 || reading == 0 {
            GAMEINPUT_STATUS.store(GI_NO_READING, Ordering::Relaxed);
            return None;
        }
        let rvt = *(reading as *const *const usize);
        let mut state = GameInputGamepad::default();
        let ok = core::mem::transmute::<usize, GamepadState>(*rvt.add(22))(reading, &mut state);
        core::mem::transmute::<usize, Release>(*rvt.add(2))(reading);
        GAMEINPUT_STATUS.store(if ok { GI_READING } else { GI_NO_READING }, Ordering::Relaxed);
        ok.then_some(state)
    }
}

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
pub fn read_gameinput() -> Option<GameInputGamepad> {
    None
}

/// `GameInputCreate`: the game's own import (`GameInput.dll`, ordinal 1), else the loaded module's export.
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
unsafe fn gameinput_create() -> Option<usize> {
    if crate::link::is_linked() {
        if let Some(f) = import_by_ordinal(crate::link::game_base(), b"gameinput.dll", 1) {
            return Some(f);
        }
    }
    let base = crate::win32::find_module("GameInput.dll")?;
    crate::win32::find_export(base, "GameInputCreate").map(|f| f as usize)
}

/// The resolved address in `base`'s import table of `dll`'s export `ordinal` (imported by ordinal).
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
unsafe fn import_by_ordinal(base: usize, dll: &[u8], ordinal: u16) -> Option<usize> {
    use core::ptr::read_unaligned as rd;
    let pe = base + rd((base + 0x3C) as *const u32) as usize;
    // PE32+ optional header at +24; data directory 1 (imports) at +0x78 into it.
    let imports = rd((pe + 24 + 0x78) as *const u32) as usize;
    if imports == 0 {
        return None;
    }
    let mut d = base + imports;
    loop {
        let (lookup, name, first) = (rd(d as *const u32), rd((d + 12) as *const u32), rd((d + 16) as *const u32));
        if name == 0 && first == 0 {
            return None;
        }
        let n = base + name as usize;
        let len = (0..64).position(|i| rd((n + i) as *const u8) == 0).unwrap_or(64);
        let same = len == dll.len() && (0..len).all(|i| rd((n + i) as *const u8).to_ascii_lowercase() == dll[i]);
        if same {
            let names = base + if lookup != 0 { lookup } else { first } as usize;
            for i in 0.. {
                let thunk = rd((names + i * 8) as *const u64);
                if thunk == 0 {
                    break;
                }
                if thunk >> 63 == 1 && thunk as u16 == ordinal {
                    return Some(rd((base + first as usize + i * 8) as *const u64) as usize);
                }
            }
        }
        d += 20;
    }
}

/// Edge-triggered press detection + smooth hold-to-repeat for controller menu navigation.
#[derive(Clone, Debug, Default)]
pub struct PadPresses {
    /// `(button, next_repeat_ms)` for currently held buttons (`u64::MAX` = no repeat).
    held: Vec<(PadButton, u64)>,
    /// `(button, released_at_ms)` for recently released buttons (debounce).
    released: Vec<(PadButton, u64)>,
}

impl PadPresses {
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks every currently active button as already held (without auto-repeat), so opening a
    /// menu while a button is down does not immediately fire that button inside the menu.
    pub fn sync(&mut self, state: &PadState) {
        self.held = PadButton::ALL
            .iter()
            .copied()
            .filter(|&b| state.is_down(b))
            .map(|b| (b, u64::MAX))
            .collect();
        self.released.clear();
    }

    /// Returns the buttons newly pressed (or auto-repeating) at `now_ms`.
    pub fn poll(&mut self, state: &PadState, now_ms: u64) -> Vec<PadButton> {
        self.released
            .retain(|&(_, at)| now_ms.saturating_sub(at) < RELEASE_DEBOUNCE_MS);
        let mut fired = Vec::new();
        let mut next_held = Vec::new();
        for &b in PadButton::ALL {
            let down = state.is_down(b);
            let prev = self.held.iter().find(|&&(h, _)| h == b).map(|&(_, next)| next);
            match (down, prev) {
                (true, None) => {
                    if !self.released.iter().any(|&(r, _)| r == b) {
                        fired.push(b);
                        let repeat_at = if b.is_repeatable() {
                            now_ms.saturating_add(REPEAT_INITIAL_MS)
                        } else {
                            u64::MAX
                        };
                        next_held.push((b, repeat_at));
                    } else {
                        // Bounce within debounce window: stay held without firing again.
                        next_held.push((b, u64::MAX));
                    }
                }
                (true, Some(repeat_at)) => {
                    if b.is_repeatable() && now_ms >= repeat_at {
                        fired.push(b);
                        next_held.push((b, now_ms.saturating_add(REPEAT_INTERVAL_MS)));
                    } else {
                        next_held.push((b, repeat_at));
                    }
                }
                (false, Some(_)) => {
                    self.released.push((b, now_ms));
                }
                (false, None) => {}
            }
        }
        self.held = next_held;
        fired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gameinput_pad_maps_to_xinput_bits() {
        let g = GameInputGamepad { buttons: 0x0004 | 0x0080 | 0x0800 | 0x3000, left_y: 1.0, left_x: -0.5, right_trigger: 1.0, ..Default::default() };
        let p = g.to_pad_state();
        assert_eq!(p.buttons, BTN_A | BTN_DPAD_DOWN | BTN_RB | BTN_LEFT_THUMB | BTN_RIGHT_THUMB);
        assert!(p.is_down(PadButton::Up), "stick up navigates up");
        assert_eq!(p.left_stick_x, -16383);
        assert_eq!(p.right_trigger, 255);
        assert!(p.connected);
    }

    #[test]
    fn game_device_buttons_map_like_the_update() {
        // The update's indices: 5 = B, 6 = A, 9/10 = sticks in, 12..15 = up, right, down, left.
        assert_eq!(device_to_xinput(1 << 6), BTN_A);
        assert_eq!(device_to_xinput(1 << 5), BTN_B);
        assert_eq!(device_to_xinput((1 << 9) | (1 << 10)), BTN_LEFT_THUMB | BTN_RIGHT_THUMB);
        assert_eq!(
            device_to_xinput((1 << 12) | (1 << 13) | (1 << 14) | (1 << 15)),
            BTN_DPAD_UP | BTN_DPAD_RIGHT | BTN_DPAD_DOWN | BTN_DPAD_LEFT
        );
        assert_eq!(device_to_xinput((1 << 2) | (1 << 3)), BTN_LB | BTN_RB);
        assert_eq!(device_to_xinput((1 << 11) | (1 << 8)), BTN_START | BTN_BACK);
        assert_eq!(device_to_xinput(0b11 | (1 << 20)), 0, "indices the update never writes");
        let d = GameDevicePad { connected: true, buttons: 1 << 6, left: (0.0, 1.0) };
        let s = d.to_pad_state();
        assert!(s.is_down(PadButton::A) && s.is_down(PadButton::Up));
        let nan = GameDevicePad { connected: true, buttons: 0, left: (f32::NAN, -2.0) };
        assert_eq!(nan.to_pad_state().left_stick_x, 0);
        assert!(nan.to_pad_state().is_down(PadButton::Down));
    }

    #[test]
    fn stick_deadzone_and_dpad_navigation() {
        let mut st = PadState::default();
        assert!(!st.is_down(PadButton::Up));
        st.left_stick_y = STICK_NAV_DEADZONE;
        assert!(!st.is_down(PadButton::Up), "at deadzone boundary is not active");
        st.left_stick_y = STICK_NAV_DEADZONE + 1;
        assert!(st.is_down(PadButton::Up));
        st.left_stick_y = -(STICK_NAV_DEADZONE + 1);
        assert!(st.is_down(PadButton::Down));
        st.left_stick_x = -(STICK_NAV_DEADZONE + 1);
        assert!(st.is_down(PadButton::Left));
        st.left_stick_x = STICK_NAV_DEADZONE + 1;
        assert!(st.is_down(PadButton::Right));
        assert!(!st.is_button_down(PadButton::Right), "stick does not set digital button bit");
    }

    #[test]
    fn edge_trigger_debounce_and_auto_repeat() {
        let mut presses = PadPresses::new();
        let down = PadState { buttons: BTN_DPAD_DOWN, connected: true, ..Default::default() };
        let up_none = PadState { connected: true, ..Default::default() };

        assert_eq!(presses.poll(&down, 100), vec![PadButton::Down]);
        assert!(presses.poll(&down, 200).is_empty(), "held before initial repeat delay");
        assert!(presses.poll(&down, 100 + REPEAT_INITIAL_MS - 1).is_empty());
        assert_eq!(presses.poll(&down, 100 + REPEAT_INITIAL_MS), vec![PadButton::Down], "first repeat");
        assert!(presses.poll(&down, 100 + REPEAT_INITIAL_MS + REPEAT_INTERVAL_MS - 1).is_empty());
        assert_eq!(
            presses.poll(&down, 100 + REPEAT_INITIAL_MS + REPEAT_INTERVAL_MS),
            vec![PadButton::Down],
            "second repeat"
        );

        // Release and re-press within debounce window does not double-fire.
        assert!(presses.poll(&up_none, 1000).is_empty());
        assert!(presses.poll(&down, 1000 + RELEASE_DEBOUNCE_MS - 1).is_empty());
        assert!(presses.poll(&up_none, 1100).is_empty());
        assert_eq!(presses.poll(&down, 1100 + RELEASE_DEBOUNCE_MS), vec![PadButton::Down]);
    }

    #[test]
    fn non_repeatable_buttons_never_repeat() {
        let mut presses = PadPresses::new();
        let a = PadState { buttons: BTN_A | BTN_B, connected: true, ..Default::default() };
        assert_eq!(presses.poll(&a, 0), vec![PadButton::A, PadButton::B]);
        assert!(presses.poll(&a, 500).is_empty());
        assert!(presses.poll(&a, 5000).is_empty());
    }

    #[test]
    fn sync_suppresses_already_held_buttons() {
        let mut presses = PadPresses::new();
        let held = PadState { buttons: BTN_DPAD_UP | BTN_A, connected: true, ..Default::default() };
        presses.sync(&held);
        assert!(presses.poll(&held, 0).is_empty());
        assert!(presses.poll(&held, 1000).is_empty(), "synced held button never auto-repeats either");
        assert!(presses.poll(&PadState::default(), 1100).is_empty());
        assert_eq!(
            presses.poll(&held, 1100 + RELEASE_DEBOUNCE_MS),
            vec![PadButton::Up, PadButton::A]
        );
    }
    #[test]
    fn chords_parse_in_any_spelling() {
        assert_eq!(parse_chord("L3+R3"), Ok(BTN_LEFT_THUMB | BTN_RIGHT_THUMB));
        assert_eq!(parse_chord("View+DPadDown"), Ok(DEFAULT_MENU_CHORD));
        assert_eq!(parse_chord(" back + d-pad down "), Ok(DEFAULT_MENU_CHORD));
        assert_eq!(parse_chord("Share+Down"), Ok(DEFAULT_MENU_CHORD));
        assert_eq!(parse_chord("DPadDown+L3+R3"), Ok(BTN_DPAD_DOWN | BTN_LEFT_THUMB | BTN_RIGHT_THUMB));
        assert_eq!(parse_chord("LB+RB+DPadUp"), Ok(BTN_LB | BTN_RB | BTN_DPAD_UP));
        assert_eq!(parse_chord("L1+R1+dpad_up"), Ok(BTN_LB | BTN_RB | BTN_DPAD_UP));
        assert_eq!(parse_chord("View+Menu"), Ok(BTN_BACK | BTN_START));
        assert_eq!(parse_chord("Select+Options"), Ok(BTN_BACK | BTN_START));
        assert_eq!(parse_chord("cross+circle"), Ok(BTN_A | BTN_B));
    }

    #[test]
    fn bad_chords_are_refused() {
        assert_eq!(parse_chord("L3"), Err(ChordError::TooFew));
        assert_eq!(parse_chord(""), Err(ChordError::Unknown));
        assert_eq!(parse_chord("L3+"), Err(ChordError::Unknown));
        assert_eq!(parse_chord("L3+L3"), Err(ChordError::Repeated));
        assert_eq!(parse_chord("L3+LS"), Err(ChordError::Repeated));
        assert_eq!(parse_chord("LT+RT"), Err(ChordError::Trigger));
        assert_eq!(parse_chord("L2+R3"), Err(ChordError::Trigger));
        assert_eq!(parse_chord("View+Jump"), Err(ChordError::Unknown));
    }

    #[test]
    fn chords_format_back() {
        assert_eq!(format_chord(DEFAULT_MENU_CHORD), "View + DPadDown");
        assert_eq!(format_chord(BTN_LEFT_THUMB | BTN_RIGHT_THUMB), "L3 + R3");
        for text in ["LB+RB+DPadUp", "View+Menu", "DPadDown+L3+R3", "A+Y"] {
            let m = parse_chord(text).unwrap();
            assert_eq!(parse_chord(&format_chord(m)), Ok(m), "{text}");
        }
    }
}
