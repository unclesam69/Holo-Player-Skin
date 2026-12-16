//! Keys, hotkey chords and press detection.
//!
//! [`Key`] names a keyboard key (with its Windows virtual-key code). A [`Chord`] is a key plus the
//! modifiers that must be held, written `"Ctrl+Shift+F5"` in config files. [`Hotkeys`] turns the
//! current key state, read through a [`KeyState`], into "this binding was just pressed" events.
//!
//! In the game, key state comes from the game's own keyboard table
//! (`viper_layout::game::KEYBOARD_STATE`): [`read_game_keyboard`] copies the current buffer into a
//! [`KeyTable`]. Press detection is done here, against VIper's own previous state, never the game's
//! previous buffer: the hook can run more than once per keyboard update.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::str::FromStr;

macro_rules! keys {
    ($( $(#[$m:meta])* $v:ident = $vk:literal, $name:literal $(| $alias:literal)* ;)*) => {
        /// A keyboard key.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Key { $( $(#[$m])* $v ),* }

        impl Key {
            /// Every key, in declaration order.
            pub const ALL: &'static [Key] = &[ $( Key::$v ),* ];

            /// The Windows virtual-key code.
            pub const fn vk(self) -> u8 {
                match self { $( Key::$v => $vk ),* }
            }

            /// The name used in config files.
            pub const fn name(self) -> &'static str {
                match self { $( Key::$v => $name ),* }
            }

            /// Looks a key up by name or alias, ignoring case.
            pub fn from_name(s: &str) -> Option<Key> {
                $(
                    if s.eq_ignore_ascii_case($name) $(|| s.eq_ignore_ascii_case($alias))* {
                        return Some(Key::$v);
                    }
                )*
                None
            }
        }
    };
}

keys! {
    Backspace = 0x08, "Backspace";
    Tab = 0x09, "Tab";
    Enter = 0x0D, "Enter" | "Return";
    /// Either Shift key (a modifier).
    Shift = 0x10, "Shift";
    /// Either Ctrl key (a modifier).
    Ctrl = 0x11, "Ctrl" | "Control";
    /// Either Alt key (a modifier).
    Alt = 0x12, "Alt";
    Pause = 0x13, "Pause";
    CapsLock = 0x14, "CapsLock";
    Escape = 0x1B, "Escape" | "Esc";
    Space = 0x20, "Space";
    PageUp = 0x21, "PageUp" | "PgUp";
    PageDown = 0x22, "PageDown" | "PgDn";
    End = 0x23, "End";
    Home = 0x24, "Home";
    Left = 0x25, "Left";
    Up = 0x26, "Up";
    Right = 0x27, "Right";
    Down = 0x28, "Down";
    Insert = 0x2D, "Insert" | "Ins";
    Delete = 0x2E, "Delete" | "Del";
    D0 = 0x30, "0"; D1 = 0x31, "1"; D2 = 0x32, "2"; D3 = 0x33, "3"; D4 = 0x34, "4";
    D5 = 0x35, "5"; D6 = 0x36, "6"; D7 = 0x37, "7"; D8 = 0x38, "8"; D9 = 0x39, "9";
    A = 0x41, "A"; B = 0x42, "B"; C = 0x43, "C"; D = 0x44, "D"; E = 0x45, "E"; F = 0x46, "F";
    G = 0x47, "G"; H = 0x48, "H"; I = 0x49, "I"; J = 0x4A, "J"; K = 0x4B, "K"; L = 0x4C, "L";
    M = 0x4D, "M"; N = 0x4E, "N"; O = 0x4F, "O"; P = 0x50, "P"; Q = 0x51, "Q"; R = 0x52, "R";
    S = 0x53, "S"; T = 0x54, "T"; U = 0x55, "U"; V = 0x56, "V"; W = 0x57, "W"; X = 0x58, "X";
    Y = 0x59, "Y"; Z = 0x5A, "Z";
    Numpad0 = 0x60, "Numpad0" | "Num0"; Numpad1 = 0x61, "Numpad1" | "Num1";
    Numpad2 = 0x62, "Numpad2" | "Num2"; Numpad3 = 0x63, "Numpad3" | "Num3";
    Numpad4 = 0x64, "Numpad4" | "Num4"; Numpad5 = 0x65, "Numpad5" | "Num5";
    Numpad6 = 0x66, "Numpad6" | "Num6"; Numpad7 = 0x67, "Numpad7" | "Num7";
    Numpad8 = 0x68, "Numpad8" | "Num8"; Numpad9 = 0x69, "Numpad9" | "Num9";
    NumpadMultiply = 0x6A, "NumpadMultiply" | "NumpadStar";
    NumpadAdd = 0x6B, "NumpadAdd" | "NumpadPlus";
    NumpadSubtract = 0x6D, "NumpadSubtract" | "NumpadMinus";
    NumpadDecimal = 0x6E, "NumpadDecimal" | "NumpadDot";
    NumpadDivide = 0x6F, "NumpadDivide" | "NumpadSlash";
    F1 = 0x70, "F1"; F2 = 0x71, "F2"; F3 = 0x72, "F3"; F4 = 0x73, "F4";
    F5 = 0x74, "F5"; F6 = 0x75, "F6"; F7 = 0x76, "F7"; F8 = 0x77, "F8";
    F9 = 0x78, "F9"; F10 = 0x79, "F10"; F11 = 0x7A, "F11"; F12 = 0x7B, "F12";
    Comma = 0xBC, "Comma";
    Minus = 0xBD, "Minus";
    Period = 0xBE, "Period";
}

impl Key {
    /// An unbound hotkey (no default key; bindable by the user in Key Bindings or `[keys]`).
    #[allow(non_upper_case_globals)]
    pub const None: Binding = Binding::unbound();

    /// Whether this is Ctrl, Shift or Alt.
    pub const fn is_modifier(self) -> bool {
        matches!(self, Key::Ctrl | Key::Shift | Key::Alt)
    }
}

/// Zero, one, or more default hotkey chords for an action or menu.
///
/// Pass [`Key::None`] for an unbound action, a single [`Key`] or [`Chord`], or an array/slice of
/// keys/chords such as `[Key::F4, Key::M]` for multi-key bindings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Binding(Vec<Chord>);

impl Binding {
    /// No default key binding (unbound until configured by the user).
    pub const fn unbound() -> Self {
        Self(Vec::new())
    }

    /// A single chord binding.
    pub fn single(chord: Chord) -> Self {
        Self(alloc::vec![chord])
    }

    /// Multiple chords that all trigger the same action (duplicates removed).
    pub fn many(chords: impl IntoIterator<Item = Chord>) -> Self {
        let mut out = Vec::new();
        for c in chords {
            if !out.contains(&c) {
                out.push(c);
            }
        }
        Self(out)
    }

    pub fn chords(&self) -> &[Chord] {
        &self.0
    }

    pub fn into_chords(self) -> Vec<Chord> {
        self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<Key> for Binding {
    fn from(k: Key) -> Self {
        Self::single(Chord::new(k))
    }
}

impl From<Chord> for Binding {
    fn from(c: Chord) -> Self {
        Self::single(c)
    }
}

impl From<Option<Key>> for Binding {
    fn from(k: Option<Key>) -> Self {
        match k {
            Some(k) => Self::single(Chord::new(k)),
            None => Self::unbound(),
        }
    }
}

impl From<Option<Chord>> for Binding {
    fn from(c: Option<Chord>) -> Self {
        match c {
            Some(c) => Self::single(c),
            None => Self::unbound(),
        }
    }
}

impl<const N: usize> From<[Key; N]> for Binding {
    fn from(keys: [Key; N]) -> Self {
        Self::many(keys.into_iter().map(Chord::new))
    }
}

impl<const N: usize> From<[Chord; N]> for Binding {
    fn from(chords: [Chord; N]) -> Self {
        Self::many(chords)
    }
}

impl From<&[Key]> for Binding {
    fn from(keys: &[Key]) -> Self {
        Self::many(keys.iter().copied().map(Chord::new))
    }
}

impl From<&[Chord]> for Binding {
    fn from(chords: &[Chord]) -> Self {
        Self::many(chords.iter().copied())
    }
}

impl From<Vec<Chord>> for Binding {
    fn from(chords: Vec<Chord>) -> Self {
        Self::many(chords)
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A key plus the modifiers held with it. Modifiers must match exactly, so `F5` does not fire while
/// Ctrl is held (that would be `Ctrl+F5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub key: Key,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Chord {
    /// The key alone.
    pub const fn new(key: Key) -> Self {
        Self {
            key,
            ctrl: false,
            shift: false,
            alt: false,
        }
    }
    pub const fn ctrl(mut self) -> Self {
        self.ctrl = true;
        self
    }
    pub const fn shift(mut self) -> Self {
        self.shift = true;
        self
    }
    pub const fn alt(mut self) -> Self {
        self.alt = true;
        self
    }

    /// The virtual-key codes of the chord's key and modifiers.
    pub fn vks(&self) -> Vec<u8> {
        let mut v = alloc::vec![self.key.vk()];
        for (on, k) in [(self.ctrl, Key::Ctrl), (self.shift, Key::Shift), (self.alt, Key::Alt)] {
            if on {
                v.push(k.vk());
            }
        }
        v
    }

    /// Whether the chord is held in `ks`.
    pub fn is_held(&self, ks: &dyn KeyState) -> bool {
        ks.is_down(self.key)
            && ks.is_down(Key::Ctrl) == self.ctrl
            && ks.is_down(Key::Shift) == self.shift
            && ks.is_down(Key::Alt) == self.alt
    }
}

impl From<Key> for Chord {
    fn from(k: Key) -> Self {
        Self::new(k)
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A modifier bound alone carries its own flag; don't print it twice.
        if self.ctrl && self.key != Key::Ctrl {
            f.write_str("Ctrl+")?;
        }
        if self.shift && self.key != Key::Shift {
            f.write_str("Shift+")?;
        }
        if self.alt && self.key != Key::Alt {
            f.write_str("Alt+")?;
        }
        f.write_str(self.key.name())
    }
}

/// Why a chord didn't parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChordError {
    Empty,
    UnknownKey,
    /// Only modifiers (`"Ctrl+Shift"`), or two non-modifier keys.
    NeedsOneKey,
}

impl fmt::Display for ChordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ChordError::Empty => "empty key binding",
            ChordError::UnknownKey => "unknown key name",
            ChordError::NeedsOneKey => "a binding is modifiers plus exactly one key, e.g. Ctrl+F5",
        })
    }
}

impl FromStr for Chord {
    type Err = ChordError;
    fn from_str(s: &str) -> Result<Self, ChordError> {
        let s = s.trim();
        if s.is_empty() {
            return Err(ChordError::Empty);
        }
        let (mut ctrl, mut shift, mut alt, mut key) = (false, false, false, None);
        for part in s.split('+').map(str::trim) {
            let k = Key::from_name(part).ok_or(ChordError::UnknownKey)?;
            match k {
                Key::Ctrl => ctrl = true,
                Key::Shift => shift = true,
                Key::Alt => alt = true,
                k if key.is_none() => key = Some(k),
                _ => return Err(ChordError::NeedsOneKey),
            }
        }
        // A lone modifier is a valid binding by itself ("Alt").
        let key = match key {
            Some(k) => k,
            None if [ctrl, shift, alt].iter().filter(|&&b| b).count() == 1 => {
                let k = if ctrl {
                    Key::Ctrl
                } else if shift {
                    Key::Shift
                } else {
                    Key::Alt
                };
                return Ok(Chord::new(k).with_modifier_of(k));
            }
            None => return Err(ChordError::NeedsOneKey),
        };
        Ok(Chord { key, ctrl, shift, alt })
    }
}

impl Chord {
    /// A modifier bound alone is "held" when it is down, so its own flag must be set.
    const fn with_modifier_of(mut self, k: Key) -> Self {
        match k {
            Key::Ctrl => self.ctrl = true,
            Key::Shift => self.shift = true,
            Key::Alt => self.alt = true,
            _ => {}
        }
        self
    }
}

/// A binding as written in the config: a chord, or `none` to leave the action unbound.
pub fn parse_binding(s: &str) -> Result<Option<Chord>, ChordError> {
    if s.trim().eq_ignore_ascii_case("none") || s.trim().eq_ignore_ascii_case("unbound") {
        return Ok(None);
    }
    s.parse().map(Some)
}

/// One or more comma-separated chords as written in config (e.g. `"F4, M"`), or `"none"` / `"unbound"`.
pub fn parse_bindings(s: &str) -> Result<Vec<Chord>, ChordError> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(ChordError::Empty);
    }
    if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("unbound") {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in trimmed.split(',') {
        let chord: Chord = part.trim().parse()?;
        if !out.contains(&chord) {
            out.push(chord);
        }
    }
    Ok(out)
}

/// Formats zero or more chords back into config syntax (`"none"`, `"F5"`, `"F4, M"`).
pub fn format_bindings(chords: &[Chord]) -> String {
    if chords.is_empty() {
        return "none".to_string();
    }
    let mut out = String::new();
    for (i, c) in chords.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&c.to_string());
    }
    out
}

/// A source of key state.
pub trait KeyState {
    /// Whether `key` is held down right now.
    fn is_down(&self, key: Key) -> bool;
}

/// Key state with every key up (for tests, or where no keyboard is read).
#[derive(Clone, Copy, Debug, Default)]
pub struct Unavailable;

impl KeyState for Unavailable {
    fn is_down(&self, _: Key) -> bool {
        false
    }
}

/// A copy of a 256-entry key table indexed by virtual-key code, where `0x80` means down.
#[derive(Clone)]
pub struct KeyTable(pub [u8; 256]);

impl KeyTable {
    /// The current half of the game's double-buffered table (`current` is the buffer index).
    pub fn from_double_buffer(buffers: &[u8; 512], current: u32) -> Self {
        let at = 256 * (current & 1) as usize;
        let mut t = [0u8; 256];
        t.copy_from_slice(&buffers[at..at + 256]);
        Self(t)
    }

    /// Whether the virtual key `vk` is down.
    pub fn vk_down(&self, vk: u8) -> bool {
        self.0[vk as usize] & viper_layout::game::KEY_DOWN != 0
    }
}

/// Left and right variants of the modifiers (`VK_LSHIFT`..`VK_RMENU`); the game's table records
/// those rather than the generic codes.
fn sided(key: Key) -> &'static [u8] {
    match key {
        Key::Shift => &[0xA0, 0xA1],
        Key::Ctrl => &[0xA2, 0xA3],
        Key::Alt => &[0xA4, 0xA5],
        _ => &[],
    }
}

impl KeyState for KeyTable {
    fn is_down(&self, key: Key) -> bool {
        self.vk_down(key.vk()) || sided(key).iter().any(|&vk| self.vk_down(vk))
    }
}

/// Where [`read_game_keyboard`] read the keys from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum KeySource {
    /// Windows' `GetAsyncKeyState` (the game's window has focus).
    Async = 1,
    /// The game's own double-buffered `KEYBOARD_STATE` (the foreground window is another
    /// process's: an overlay, a launcher, a capture tool).
    GameTable = 2,
}

impl KeySource {
    pub fn name(self) -> &'static str {
        match self {
            KeySource::Async => "async",
            KeySource::GameTable => "game_table",
        }
    }
}

static LAST_SOURCE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// The source chosen for a focus state: the async state when the foreground window is the
/// game's own, else the game's table.
pub fn pick_source(focused: bool) -> KeySource {
    if focused {
        KeySource::Async
    } else {
        KeySource::GameTable
    }
}

/// The source the last [`read_game_keyboard`] used (`None` before the first read). Mods log it
/// on change, so a PC where hotkeys do nothing says which source it reads (W1-REG-05).
pub fn last_key_source() -> Option<KeySource> {
    match LAST_SOURCE.load(core::sync::atomic::Ordering::Relaxed) {
        1 => Some(KeySource::Async),
        2 => Some(KeySource::GameTable),
        _ => None,
    }
}

/// A key table from a per-virtual-key "down" reader (the async source).
pub fn async_table(down: impl Fn(u8) -> bool) -> KeyTable {
    let mut table = KeyTable([0u8; 256]);
    for vk in 0x08u8..=0xFEu8 {
        if down(vk) {
            table.0[vk as usize] = viper_layout::game::KEY_DOWN;
        }
    }
    table
}

/// Copies the current keyboard state.
///
/// When the game window has focus, reads physical Windows key state via `GetAsyncKeyState` alone
/// (single zero-lag source of truth). OR-merging `GetAsyncKeyState` with the game's internal
/// double-buffered `KEYBOARD_STATE` caused double key-presses (two rows per arrow tap in menus)
/// because `KEYBOARD_STATE` lags `GetAsyncKeyState` by ~60–120 ms, exceeding `RELEASE_DEBOUNCE_MS`.
/// Falls back to the game's `KEYBOARD_STATE` buffer only when unfocused.
///
/// Only meaningful inside a patched game.
pub fn read_game_keyboard() -> KeyTable {
    let mut t = read_game_keyboard_raw();
    merge_injected(&mut t);
    t
}

/// Test-only injected keys (debugctl `vkey`): virtual keys held down until a local time, merged
/// into every [`read_game_keyboard`] result. A headless game has no keyboard, and writes to the
/// game's own table are refilled before the next read, so this is how a test drives hotkeys and
/// menus. Inert until something calls [`inject_keys`].
static INJECTED: [core::sync::atomic::AtomicU64; 4] = [const { core::sync::atomic::AtomicU64::new(0) }; 4];
static INJECTED_UNTIL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Holds `vks` down (and every other key up, as far as injection goes) until `until_ms`
/// ([`crate::sys::now_ms`]); an empty slice releases them.
pub fn inject_keys(vks: &[u8], until_ms: u64) {
    use core::sync::atomic::Ordering;
    let mut bits = [0u64; 4];
    for &vk in vks {
        bits[(vk >> 6) as usize] |= 1 << (vk & 63);
    }
    for (slot, b) in INJECTED.iter().zip(bits) {
        slot.store(b, Ordering::Relaxed);
    }
    INJECTED_UNTIL.store(if vks.is_empty() { 0 } else { until_ms }, Ordering::Release);
}

fn merge_injected(t: &mut KeyTable) {
    use core::sync::atomic::Ordering;
    let until = INJECTED_UNTIL.load(Ordering::Acquire);
    if until == 0 || crate::sys::now_ms() >= until {
        return;
    }
    for (i, slot) in INJECTED.iter().enumerate() {
        let b = slot.load(Ordering::Relaxed);
        for bit in 0..64 {
            if b & (1 << bit) != 0 {
                t.0[i * 64 + bit] = viper_layout::game::KEY_DOWN;
            }
        }
    }
}

fn read_game_keyboard_raw() -> KeyTable {
    use crate::link::game_addr;
    use viper_layout::game::{KEYBOARD_BUFFER, KEYBOARD_CURRENT, KEYBOARD_STATE};
    let source = pick_source(crate::win32::focused_window().is_some());
    LAST_SOURCE.store(source as u8, core::sync::atomic::Ordering::Relaxed);
    if source == KeySource::Async {
        return async_table(|vk| crate::win32::async_key_down(i32::from(vk)));
    }
    // SAFETY: the patcher verified the instruction that references both globals; they are static
    // data of the game image.
    unsafe {
        let index = || core::ptr::read_volatile(game_addr(KEYBOARD_CURRENT) as *const u32);
        let mut buffers = [0u8; 2 * KEYBOARD_BUFFER];
        // The game refills the inactive buffer and then flips the index. If it flips while we copy,
        // the buffer we took for current may already be being refilled (keys reading as released
        // for a moment, which would count as a second press), so copy again until the index holds.
        let mut current = index();
        for _ in 0..4 {
            core::ptr::copy_nonoverlapping(game_addr(KEYBOARD_STATE) as *const u8, buffers.as_mut_ptr(), buffers.len());
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
            let after = index();
            if after == current {
                break;
            }
            current = after;
        }
        KeyTable::from_double_buffer(&buffers, current)
    }
}

/// Press detection for every key (what a menu needs while it is open): [`KeyPresses::poll`] returns
/// the keys that went down since the previous poll, ignoring releases shorter than
/// [`RELEASE_DEBOUNCE_MS`], like [`Hotkeys::poll_at`].
#[derive(Clone, Debug, Default)]
pub struct KeyPresses {
    held: Vec<Key>,
    /// `(key, released at)` for recently released keys.
    released: Vec<(Key, u64)>,
}

impl KeyPresses {
    pub fn new() -> Self {
        Self::default()
    }

    /// Treats every key held right now as already pressed, so opening a menu with a key doesn't
    /// also count that key as a menu press.
    pub fn sync(&mut self, ks: &dyn KeyState) {
        self.held = Key::ALL.iter().copied().filter(|&k| ks.is_down(k)).collect();
        self.released.clear();
    }

    pub fn poll(&mut self, ks: &dyn KeyState, now_ms: u64) -> Vec<Key> {
        self.released.retain(|&(_, at)| now_ms.saturating_sub(at) < RELEASE_DEBOUNCE_MS);
        let mut pressed = Vec::new();
        let mut held = Vec::new();
        for &k in Key::ALL {
            let down = ks.is_down(k);
            let was = self.held.contains(&k);
            if down {
                held.push(k);
                if !was && !self.released.iter().any(|&(r, _)| r == k) {
                    pressed.push(k);
                }
            } else if was {
                self.released.push((k, now_ms));
            }
        }
        self.held = held;
        pressed
    }
}

/// Press detection for a list of bindings: [`Hotkeys::poll`] returns the indices of bindings whose
/// chord went from not held to held since the previous poll. Holding a key fires once.
/// Each binding may have zero (unbound), one, or multiple chords (e.g. `F4, M`).
#[derive(Clone, Debug, Default)]
pub struct Hotkeys {
    bindings: Vec<Vec<Chord>>,
    held: Vec<bool>,
    /// When each chord was last released ([`Hotkeys::poll_at`] only).
    released_at: Vec<Option<u64>>,
}

/// With [`Hotkeys::poll_at`], a chord counts as pressed again only once it has been released for
/// this long, so a release shorter than any real keystroke doesn't make a second press.
pub const RELEASE_DEBOUNCE_MS: u64 = 50;

impl Hotkeys {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a single-chord (or unbound) binding and returns its index.
    pub fn add(&mut self, chord: Option<Chord>) -> usize {
        self.add_many(chord)
    }

    /// Adds a binding with zero, one, or more chords and returns its index.
    pub fn add_many(&mut self, chords: impl IntoIterator<Item = Chord>) -> usize {
        self.bindings.push(Binding::many(chords).into_chords());
        self.held.push(false);
        self.released_at.push(None);
        self.bindings.len() - 1
    }

    /// Changes a binding to a single chord or unbound.
    pub fn rebind(&mut self, index: usize, chord: Option<Chord>) {
        self.rebind_many(index, chord);
    }

    /// Changes a binding to zero, one, or more chords.
    pub fn rebind_many(&mut self, index: usize, chords: impl IntoIterator<Item = Chord>) {
        self.bindings[index] = Binding::many(chords).into_chords();
        self.held[index] = false;
        self.released_at[index] = None;
    }

    /// The primary chord for `index`, if bound.
    pub fn binding(&self, index: usize) -> Option<Chord> {
        self.bindings[index].first().copied()
    }

    /// All chords bound to `index` (empty when unbound).
    pub fn bindings(&self, index: usize) -> &[Chord] {
        &self.bindings[index]
    }

    /// [`Hotkeys::bindings`], empty for an index that was never added.
    pub fn bindings_or_none(&self, index: usize) -> &[Chord] {
        self.bindings.get(index).map_or(&[], |b| b.as_slice())
    }

    /// Indices (in binding order) of the chords pressed since the last poll.
    pub fn poll(&mut self, ks: &dyn KeyState) -> Vec<usize> {
        self.poll_inner(ks, None)
    }

    /// Like [`Hotkeys::poll`], at time `now_ms`, ignoring releases shorter than
    /// [`RELEASE_DEBOUNCE_MS`].
    pub fn poll_at(&mut self, ks: &dyn KeyState, now_ms: u64) -> Vec<usize> {
        self.poll_inner(ks, Some(now_ms))
    }

    fn poll_inner(&mut self, ks: &dyn KeyState, now_ms: Option<u64>) -> Vec<usize> {
        let mut fired = Vec::new();
        for (i, b) in self.bindings.iter().enumerate() {
            let down = b.iter().any(|c| c.is_held(ks));
            if down && !self.held[i] {
                let settled = match (now_ms, self.released_at[i]) {
                    (Some(now), Some(at)) => now.saturating_sub(at) >= RELEASE_DEBOUNCE_MS,
                    _ => true,
                };
                if settled {
                    fired.push(i);
                }
            } else if !down && self.held[i] {
                self.released_at[i] = now_ms;
            }
            self.held[i] = down;
        }
        fired
    }

    /// Bindings that share at least one chord: `(first index, second index)`.
    pub fn conflicts(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (i, a) in self.bindings.iter().enumerate() {
            if a.is_empty() {
                continue;
            }
            for (j, b) in self.bindings.iter().enumerate().skip(i + 1) {
                if a.iter().any(|ca| b.contains(ca)) {
                    out.push((i, j));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;

    #[derive(Default)]
    struct Fake(RefCell<Vec<Key>>);
    impl Fake {
        fn set(&self, keys: &[Key]) {
            *self.0.borrow_mut() = keys.to_vec();
        }
    }
    impl KeyState for Fake {
        fn is_down(&self, key: Key) -> bool {
            self.0.borrow().contains(&key)
        }
    }

    #[test]
    fn names_and_codes() {
        assert_eq!(Key::F5.vk(), 0x74);
        assert_eq!(Key::from_name("f12"), Some(Key::F12));
        assert_eq!(Key::from_name("num5"), Some(Key::Numpad5));
        assert_eq!(Key::from_name("esc"), Some(Key::Escape));
        assert_eq!(Key::from_name("F13"), None);
        for k in Key::ALL {
            assert_eq!(Key::from_name(k.name()), Some(*k), "{k:?}");
            assert_eq!(Key::ALL.iter().filter(|o| o.vk() == k.vk()).count(), 1, "{k:?} code reused");
        }
    }

    #[test]
    fn chords_parse_and_print() {
        assert_eq!("F5".parse(), Ok(Chord::new(Key::F5)));
        assert_eq!(" ctrl + shift+K ".parse(), Ok(Chord::new(Key::K).ctrl().shift()));
        assert_eq!("Alt".parse::<Chord>().map(|c| c.to_string()), Ok("Alt".into()));
        assert_eq!("Ctrl+Shift".parse::<Chord>(), Err(ChordError::NeedsOneKey));
        assert_eq!("F5+F6".parse::<Chord>(), Err(ChordError::NeedsOneKey));
        assert_eq!("Hyper+F5".parse::<Chord>(), Err(ChordError::UnknownKey));
        assert_eq!("".parse::<Chord>(), Err(ChordError::Empty));
        assert_eq!(Chord::new(Key::F7).alt().ctrl().to_string(), "Ctrl+Alt+F7");
        for s in ["F1", "Alt", "Ctrl+F1", "Ctrl+Shift+Alt+Numpad9", "Shift+Space"] {
            assert_eq!(s.parse::<Chord>().unwrap().to_string(), s);
        }
        assert_eq!(parse_binding("None"), Ok(None));
        assert_eq!(parse_binding("F2"), Ok(Some(Chord::new(Key::F2))));
    }

    #[test]
    fn presses_fire_once_per_press() {
        let ks = Fake::default();
        let mut h = Hotkeys::new();
        let f5 = h.add(Some(Key::F5.into()));
        let ctrl_f5 = h.add(Some(Chord::new(Key::F5).ctrl()));
        let unbound = h.add(None);
        assert!(h.poll(&ks).is_empty());
        ks.set(&[Key::F5]);
        assert_eq!(h.poll(&ks), vec![f5]);
        assert!(h.poll(&ks).is_empty(), "held: no repeat");
        ks.set(&[]);
        assert!(h.poll(&ks).is_empty());
        ks.set(&[Key::Ctrl, Key::F5]);
        assert_eq!(h.poll(&ks), vec![ctrl_f5], "exact modifiers");
        ks.set(&[Key::F5]);
        assert_eq!(h.poll(&ks), vec![f5], "releasing Ctrl while F5 is down counts as an F5 press");
        let _ = unbound;
    }

    #[test]
    fn chord_virtual_keys() {
        assert_eq!(Chord::new(Key::F9).vks(), vec![0x78]);
        assert_eq!(Chord::new(Key::K).ctrl().shift().vks(), vec![0x4B, 0x11, 0x10]);
        assert_eq!(Chord::new(Key::Alt).vks(), vec![0x12]);
    }

    #[test]
    fn rebinding_and_conflicts() {
        let ks = Fake::default();
        let mut h = Hotkeys::new();
        let a = h.add(Some(Key::F5.into()));
        let b = h.add(Some(Key::F6.into()));
        h.rebind(b, Some(Key::F5.into()));
        assert_eq!(h.conflicts(), vec![(a, b)]);
        h.rebind(a, None);
        assert!(h.conflicts().is_empty());
        ks.set(&[Key::F5]);
        assert_eq!(h.poll(&ks), vec![b]);
    }

    #[test]
    fn game_key_table() {
        let mut bufs = [0u8; 512];
        bufs[0x74] = 0x80; // F5 down in buffer 0
        bufs[256 + 0x75] = 0x80; // F6 down in buffer 1
        bufs[256 + 0xA3] = 0x80; // right Ctrl in buffer 1
        bufs[256 + 0x41] = 0x01; // not the down bit
        let t0 = KeyTable::from_double_buffer(&bufs, 0);
        assert!(t0.is_down(Key::F5) && !t0.is_down(Key::F6));
        let t1 = KeyTable::from_double_buffer(&bufs, 1);
        assert!(!t1.is_down(Key::F5) && t1.is_down(Key::F6) && t1.is_down(Key::Ctrl) && !t1.is_down(Key::A));
        assert!(Chord::new(Key::F6).ctrl().is_held(&t1));
        // The index is masked to one bit.
        assert!(KeyTable::from_double_buffer(&bufs, 3).is_down(Key::F6));

        // Edges come from VIper's own state: polling the same table twice fires once.
        let mut h = Hotkeys::new();
        h.add(Some(Chord::new(Key::F6).ctrl()));
        assert_eq!(h.poll(&t1), vec![0]);
        assert!(h.poll(&t1).is_empty());
        assert!(h.poll(&t0).is_empty());
        assert_eq!(h.poll(&t1), vec![0]);
    }

    #[test]
    fn unavailable_is_all_up() {
        assert!(Key::ALL.iter().all(|&k| !Unavailable.is_down(k)));
    }

    #[test]
    fn short_releases_are_not_presses() {
        let mut h = Hotkeys::new();
        let a = h.add(Some(Chord::new(Key::F5)));
        let ks = Fake::default();
        ks.set(&[Key::F5]);
        assert_eq!(h.poll_at(&ks, 1000), vec![a]);
        ks.set(&[]);
        assert!(h.poll_at(&ks, 1010).is_empty());
        ks.set(&[Key::F5]);
        assert!(h.poll_at(&ks, 1010 + RELEASE_DEBOUNCE_MS - 1).is_empty(), "a blip, not a press");
        ks.set(&[]);
        assert!(h.poll_at(&ks, 1100).is_empty());
        ks.set(&[Key::F5]);
        assert_eq!(h.poll_at(&ks, 1100 + RELEASE_DEBOUNCE_MS), vec![a], "a real second press");
    }

    #[test]
    fn the_focused_window_reads_async_state() {
        // F4 is down only in the async source, F5 only in the game's table.
        let async_src = async_table(|vk| vk == Key::F4.vk());
        let mut bufs = [0u8; 512];
        bufs[Key::F5.vk() as usize] = 0x80;
        let game = KeyTable::from_double_buffer(&bufs, 0);
        let read = |focused: bool| if pick_source(focused) == KeySource::Async { async_src.clone() } else { game.clone() };
        assert!(read(true).is_down(Key::F4) && !read(true).is_down(Key::F5), "focused: async only");
        assert_eq!(pick_source(true).name(), "async");
    }

    #[test]
    fn an_unfocused_window_reads_the_game_table() {
        let async_src = async_table(|vk| vk == Key::F4.vk());
        let mut bufs = [0u8; 512];
        bufs[Key::F5.vk() as usize] = 0x80;
        let game = KeyTable::from_double_buffer(&bufs, 0);
        let t = if pick_source(false) == KeySource::Async { async_src } else { game };
        assert!(t.is_down(Key::F5) && !t.is_down(Key::F4), "unfocused: the game's table only");
        assert_eq!(pick_source(false).name(), "game_table");
    }

    /// Two mods' menus on F4 (trainer) and F5 (multiplayer), polled from one table: each opens
    /// only its own, and Ctrl+F5 opens neither.
    #[test]
    fn two_mods_menus_on_f4_and_f5_both_open() {
        let mut trainer = Hotkeys::new();
        let t = trainer.add(Some(Chord::new(Key::F4)));
        let mut mp = Hotkeys::new();
        let m = mp.add(Some(Chord::new(Key::F5)));
        let ks = Fake::default();
        assert!(trainer.poll_at(&ks, 0).is_empty() && mp.poll_at(&ks, 0).is_empty());
        ks.set(&[Key::F4]);
        assert_eq!((trainer.poll_at(&ks, 100), mp.poll_at(&ks, 100)), (vec![t], vec![]));
        ks.set(&[]);
        trainer.poll_at(&ks, 200);
        mp.poll_at(&ks, 200);
        ks.set(&[Key::F5]);
        assert_eq!((trainer.poll_at(&ks, 400), mp.poll_at(&ks, 400)), (vec![], vec![m]));
        ks.set(&[]);
        trainer.poll_at(&ks, 500);
        mp.poll_at(&ks, 500);
        ks.set(&[Key::Ctrl, Key::F5]);
        assert!(trainer.poll_at(&ks, 700).is_empty());
        assert!(mp.poll_at(&ks, 700).is_empty(), "Ctrl+F5 isn't F5");
    }

    #[test]
    fn every_key_press_once_with_debounce() {
        let mut p = KeyPresses::new();
        let ks = Fake::default();
        ks.set(&[Key::F4]);
        p.sync(&ks);
        assert!(p.poll(&ks, 0).is_empty(), "keys held when synced don't count");
        ks.set(&[Key::F4, Key::Down]);
        assert_eq!(p.poll(&ks, 10), vec![Key::Down]);
        assert!(p.poll(&ks, 20).is_empty(), "held: once");
        ks.set(&[]);
        assert!(p.poll(&ks, 30).is_empty());
        ks.set(&[Key::Down]);
        assert!(p.poll(&ks, 30 + RELEASE_DEBOUNCE_MS - 1).is_empty(), "a blip");
        ks.set(&[]);
        p.poll(&ks, 200);
        ks.set(&[Key::Down, Key::A]);
        assert_eq!(p.poll(&ks, 200 + RELEASE_DEBOUNCE_MS), vec![Key::Down, Key::A], "in Key::ALL order");
    }

    #[test]
    fn multi_bindings_and_key_none() {
        assert!(Key::None.is_empty());
        assert_eq!(Binding::from([Key::F4, Key::M]).chords(), &[Chord::new(Key::F4), Chord::new(Key::M)]);
        assert_eq!(parse_bindings("none"), Ok(vec![]));
        assert_eq!(parse_bindings("unbound"), Ok(vec![]));
        assert_eq!(parse_bindings("F4, M"), Ok(vec![Chord::new(Key::F4), Chord::new(Key::M)]));
        assert_eq!(parse_bindings("F4, f4, M"), Ok(vec![Chord::new(Key::F4), Chord::new(Key::M)]));
        assert_eq!(parse_bindings("F4, "), Err(ChordError::Empty));
        assert_eq!(format_bindings(&[]), "none");
        assert_eq!(format_bindings(&[Chord::new(Key::F4), Chord::new(Key::M)]), "F4, M");

        let ks = Fake::default();
        let mut h = Hotkeys::new();
        let menu = h.add_many([Chord::new(Key::F4), Chord::new(Key::M)]);
        let other = h.add(Some(Chord::new(Key::M)));
        assert_eq!(h.conflicts(), vec![(menu, other)]);
        h.rebind(other, None);
        assert!(h.conflicts().is_empty());

        ks.set(&[Key::F4]);
        assert_eq!(h.poll_at(&ks, 100), vec![menu]);
        ks.set(&[]);
        h.poll_at(&ks, 120);
        ks.set(&[Key::M]);
        assert_eq!(h.poll_at(&ks, 200), vec![menu]);
    }
}
