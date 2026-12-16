//! Mod menus with a controller, for every mod by default.
//!
//! - **Open:** hold the chord, `[viper] pad_menu_chord` (View + D-pad down unless set; `"L3+R3"`
//!   is the old one), for `[viper] pad_menu_hold_ms` (600 ms). With one mod menu running it opens;
//!   with several, one mod shows a "VIper Mods" picker and the chosen mod opens its own menu. The
//!   same hold closes an open menu. Once every chord button is down the game's controls are blocked
//!   until they are all let go (so a held View doesn't open the map), except for L3 + R3: a short
//!   L3 + R3 is the game's focus mode, so that chord blocks only once the hold completes. Chord
//!   buttons held together never steer a menu. `[viper] pad_menu = false` turns the chord off.
//! - **Which mod:** mods built on different VIper revisions run side by side. Each lists its
//!   controller-menu level on the bus ([`PAD_LEVEL`]; older mods list none), and the first mod with
//!   the highest level hosts the chord and the picker ([`host_of`]). Level-3 mods also list the
//!   chord they read ([`bus::PAD_CHORD_NAME`]); every mod uses the host's ([`chord_of`]), so one
//!   config decides for all of them. Mods from before level 3 only know L3 + R3: with a level-3
//!   mod hosting they leave the chord to it, but a menu of theirs that is open closes on their own
//!   L3 + R3 hold too. The host moves its menu entry to the
//!   front of the bus, where older mods look for the host, so they leave the chord to it. While
//!   any menu is up and a mod without a level has a menu, it relays the pad it reads to the bus, so
//!   that mod's menu can be driven by a pad only the newer mod sees; mods that read the game's
//!   devices themselves leave the bus out ([`with_bus`]). Mods from before controller menus aren't
//!   listed.
//! - **In a menu:** D-pad or left stick move, A / Cross selects, B / Circle goes back (closes on
//!   the first page), LB / RB (L1 / R1) page.
//!
//! The pad is read below the game's controls, so an open menu can keep the pad's game actions
//! disabled and still see every press. The sources below all describe the same physical pad, so
//! they are combined, never counted twice.
//! GameInput and game-device presses are ignored while a key or mouse button is down, so a runtime
//! that turns keys into pad buttons never steers a menu through them twice. Menu presses take one
//! pad source at a time ([`Arbiter`]), and one physical press is one menu input across the keyboard
//! and the pad ([`PressGate`], within [`DEBOUNCE_MS`]).
//!
//! Sources, any of which may be missing on a PC: XInput (Xbox pads), the bus (input mods),
//! GameInput (the game's pad API, whatever the runtime puts behind it), and the game's own pad
//! devices (what the game took from the platform, before its controls: LARP's native DualSense
//! shows up here whatever path it takes). A menu logs one `pad sources:` line when it opens.
//!
//! Keys and buttons that work a menu keep the game's controls disabled until they are let go,
//! so closing a menu with a held Backspace / Esc / B never reaches the game as a punch or pause.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use viper_rt::bus;
use viper_rt::keys::KeyTable;
use viper_rt::pad::{self, PadButton, PadState};

use crate::menu::{Event, Input, Menu, MenuHandler, Page, Row};
use crate::{Game, Result};

/// Both sticks in: the chord before level 3 (what older hosts use), and the one chord a tap of
/// which is the game's (focus mode).
pub(crate) const L3_R3: u16 = pad::BTN_LEFT_THUMB | pad::BTN_RIGHT_THUMB;

/// The chord in use (the host's, see [`chord_of`]), for [`menu_input_held`].
static ACTIVE_CHORD: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(pad::DEFAULT_MENU_CHORD);

/// Sets the chord in use.
pub(crate) fn set_active_chord(chord: u16) {
    ACTIVE_CHORD.store(chord, core::sync::atomic::Ordering::Relaxed);
}

/// The chord in use.
pub(crate) fn active_chord() -> u16 {
    ACTIVE_CHORD.load(core::sync::atomic::Ordering::Relaxed)
}

/// Whether holding every button of `chord` blocks the game's controls before the hold completes.
/// Every chord but L3 + R3: a short L3 + R3 is the game's focus mode and must reach it.
pub(crate) fn blocks_while_pending(chord: u16) -> bool {
    chord != L3_R3
}

/// Whether any key or mouse button is down.
fn keyboard_busy(table: &KeyTable) -> bool {
    (1u8..=0xFE).any(|vk| table.vk_down(vk))
}

/// One tick's readings of the player's pad, from every source the menus know.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Sources {
    /// XInput pads and test injections, plus the raw buttons other mods publish on the bus when
    /// neither GameInput nor the game's devices read a pad here ([`with_bus`]).
    pub xinput_bus: PadState,
    /// GameInput's current gamepad reading (`None`: no GameInput or no reading).
    pub gameinput: Option<PadState>,
    /// The game's own pad devices (`None`: not this game build, or no pad connected).
    pub device: Option<PadState>,
    /// A key or mouse button is down: the runtime may be turning keys into pad buttons.
    pub keyboard_busy: bool,
}

impl Sources {
    /// Reads every source now.
    pub(crate) fn read(table: &KeyTable, now: u64) -> Self {
        let (xinput, bus) = pad::read_xinput_and_bus(now);
        let gameinput = pad::read_gameinput().map(|g| g.to_pad_state());
        let device = pad::read_game_devices();
        Sources {
            xinput_bus: with_bus(xinput, bus, gameinput.is_some() || device.is_some()),
            gameinput,
            device,
            keyboard_busy: keyboard_busy(table),
        }
    }

    /// The pad the menus act on. XInput and the bus always count. GameInput and the game's
    /// devices are where a runtime's keyboard stand-in pad shows up too (LARP turns Enter,
    /// Backspace, Esc and the arrows into A, B, Menu and the D-pad), so they are left out while a
    /// key is down: the keyboard already drives the menu as keys.
    pub(crate) fn pad(&self) -> PadState {
        let mut s = self.xinput_bus;
        if !self.keyboard_busy {
            for p in [self.gameinput, self.device].into_iter().flatten() {
                s = combine(s, p);
            }
        }
        s
    }

    /// One log line naming every source and what it reads, e.g. `pad sources: xinput/bus none,
    /// gameinput reading 0x0000, game pad 0x1000, keyboard idle`.
    pub(crate) fn describe(&self, gameinput_status: &str) -> String {
        use core::fmt::Write;
        let mut out = String::from("pad sources: xinput/bus ");
        let x = self.xinput_bus;
        if x.connected {
            let _ = write!(out, "{:#06x}", x.buttons);
        } else {
            out.push_str("none");
        }
        out.push_str(", gameinput ");
        match self.gameinput {
            Some(g) => {
                let _ = write!(out, "{:#06x}", g.buttons);
            }
            None => out.push_str(gameinput_status),
        }
        out.push_str(", game pad ");
        match self.device {
            Some(d) => {
                let _ = write!(out, "{:#06x}", d.buttons);
            }
            None => out.push_str("none"),
        }
        out.push_str(if self.keyboard_busy { ", keyboard busy" } else { ", keyboard idle" });
        out
    }
}

/// XInput with the bus's raw buttons, unless this mod reads the pad through GameInput or the game's
/// devices itself (`sees_pad`). What is on the bus was read from that same pad by another mod (a
/// menu host's relay, `viper_kbm`), a reading or more later: taking it too made one short press
/// two menu inputs (the bus still showed it after the device let go, for up to
/// [`bus::RAW_PAD_STALE_MS`], past [`DEBOUNCE_MS`]).
pub(crate) fn with_bus(mut xinput: PadState, bus: u16, sees_pad: bool) -> PadState {
    if bus != 0 && !sees_pad {
        xinput.buttons |= bus;
        xinput.connected = true;
    }
    xinput
}

/// The player's pad for the menus: every source combined ([`Sources::pad`]).
pub(crate) fn menu_pad(table: &KeyTable, now: u64) -> PadState {
    Sources::read(table, now).pad()
}

/// Virtual keys a menu reads as navigation (arrows, Enter, Esc, Backspace, Page Up/Down, the
/// numpad's 0/2/4/5/6/8). Runtimes and input mods turn some of them into game actions too
/// (LARP: Backspace = B, a punch on foot), so the menu holds the game's controls back until they
/// are let go.
pub(crate) const MENU_VKS: [u8; 15] = [0x25, 0x26, 0x27, 0x28, 0x0D, 0x1B, 0x08, 0x21, 0x22, 0x60, 0x62, 0x64, 0x65, 0x66, 0x68];

/// Pad buttons a menu reads (D-pad, A, B, LB, RB); the chord's buttons count too.
pub(crate) const MENU_BUTTONS: u16 = pad::BTN_DPAD_UP
    | pad::BTN_DPAD_DOWN
    | pad::BTN_DPAD_LEFT
    | pad::BTN_DPAD_RIGHT
    | pad::BTN_A
    | pad::BTN_B
    | pad::BTN_LB
    | pad::BTN_RB;

/// Whether a key or button that worked the menu is still held: a menu key, one of `bound` (the
/// menu's own hotkeys), a menu button or a chord button on the pad.
pub(crate) fn menu_input_held(table: &KeyTable, bound: &[u8], pad: &PadState) -> bool {
    MENU_VKS.iter().chain(bound).any(|&vk| table.vk_down(vk)) || pad.buttons & (MENU_BUTTONS | active_chord()) != 0
}

/// Keeps the chord's buttons out of a menu: once every button of the chord is down, each of them
/// is hidden from the menu until it is let go. So holding View + D-pad down to close a menu doesn't
/// scroll it, and letting go of View first after opening one doesn't read as a D-pad press.
#[derive(Default)]
pub(crate) struct ChordFilter {
    hidden: u16,
}

impl ChordFilter {
    /// `pad` as the menu should see it.
    pub(crate) fn apply(&mut self, pad: PadState, chord: u16) -> PadState {
        if chord != 0 && pad.buttons & chord == chord {
            self.hidden = chord;
        }
        self.hidden &= pad.buttons;
        self.hide(pad)
    }

    /// `pad` without the buttons [`Self::apply`] hides now.
    pub(crate) fn hide(&self, mut pad: PadState) -> PadState {
        pad.buttons &= !self.hidden;
        pad
    }
}

/// Both readings of the same pad: buttons held in either, the stronger stick and trigger.
fn combine(a: PadState, b: PadState) -> PadState {
    let stronger = |x: i16, y: i16| if y.unsigned_abs() > x.unsigned_abs() { y } else { x };
    PadState {
        buttons: a.buttons | b.buttons,
        left_stick_x: stronger(a.left_stick_x, b.left_stick_x),
        left_stick_y: stronger(a.left_stick_y, b.left_stick_y),
        left_trigger: a.left_trigger.max(b.left_trigger),
        right_trigger: a.right_trigger.max(b.right_trigger),
        connected: a.connected || b.connected,
    }
}

/// How long one physical press may take to show up on every source that reads it (a runtime's
/// keyboard stand-in pad lags the key by a frame or so, GameInput and the game's devices by a
/// reading). Within it, the same menu input counts once.
pub(crate) const DEBOUNCE_MS: u64 = 120;

/// The open/close chord held for `[viper] pad_menu_hold_ms`: a short press does nothing here.
#[derive(Default)]
pub(crate) struct Chord {
    /// When both sticks went in (`None`: not held).
    since: Option<u64>,
    /// The last reading with both sticks in.
    last_held: u64,
    /// This hold already opened or closed a menu.
    fired: bool,
}

impl Chord {
    /// `true` once per hold, when the chord has been held for `hold_ms` (0: at once). A reading
    /// without it shorter than [`DEBOUNCE_MS`] (a source dropping a frame) doesn't end the hold.
    pub(crate) fn update(&mut self, held: bool, now: u64, hold_ms: u64) -> bool {
        if held {
            let since = *self.since.get_or_insert(now);
            self.last_held = now;
            if !self.fired && now.saturating_sub(since) >= hold_ms {
                self.fired = true;
                return true;
            }
        } else if self.since.is_some() && now.saturating_sub(self.last_held) >= DEBOUNCE_MS {
            self.since = None;
            self.fired = false;
        }
        false
    }
}

/// One pad source of [`Sources`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Device,
    GameInput,
    XinputBus,
}

/// Whether a reading has any button in or the left stick past the navigation deadzone.
fn active(p: &PadState) -> bool {
    PadButton::ALL.iter().any(|&b| p.is_down(b))
}

/// Picks one pad source per reading for menu presses. The sources read the same pad at slightly
/// different times, so combining them can show a short press as press, release, press (the
/// device lets go a reading before GameInput or the bus does): one press, two menu inputs. The
/// source that went active first owns the menu until it has been idle for [`DEBOUNCE_MS`];
/// meanwhile the others are ignored. GameInput and device buttons still down when a key is let go
/// (a runtime's keyboard stand-in pad lagging the key) count only once they are released.
#[derive(Clone, Debug, Default)]
pub(crate) struct Arbiter {
    owner: Option<Source>,
    idle_since: Option<u64>,
    keyboard_was_busy: bool,
    /// Stand-in buttons held over from a key, ignored until released.
    stale: u16,
}

impl Arbiter {
    /// Starts over with `s` (a menu opens): nothing owns the menu, and every stand-in button
    /// already down counts as held over.
    pub(crate) fn sync(&mut self, s: &Sources) {
        *self = Arbiter { keyboard_was_busy: s.keyboard_busy, ..Default::default() };
        self.stale = if s.keyboard_busy { 0 } else { standin_buttons(s) };
    }

    /// The pad the menu acts on this reading.
    pub(crate) fn pick(&mut self, s: &Sources, now: u64) -> PadState {
        let standin = standin_buttons(s);
        self.stale = match (s.keyboard_busy, self.keyboard_was_busy) {
            (true, _) => 0,
            (false, true) => standin,
            (false, false) => self.stale & standin,
        };
        self.keyboard_was_busy = s.keyboard_busy;
        let stale = self.stale;
        let read = |src: Source| -> Option<PadState> {
            let p = match src {
                Source::Device if !s.keyboard_busy => s.device,
                Source::GameInput if !s.keyboard_busy => s.gameinput,
                Source::XinputBus => Some(s.xinput_bus),
                _ => None,
            };
            p.map(|mut p| {
                if src != Source::XinputBus {
                    p.buttons &= !stale;
                }
                p
            })
        };
        let connected = s.xinput_bus.connected || s.gameinput.is_some_and(|p| p.connected) || s.device.is_some_and(|p| p.connected);
        let idle = PadState { connected, ..Default::default() };
        if let Some(o) = self.owner {
            if let Some(p) = read(o).filter(active) {
                self.idle_since = None;
                return p;
            }
            let since = *self.idle_since.get_or_insert(now);
            if now.saturating_sub(since) < DEBOUNCE_MS {
                return idle;
            }
            self.owner = None;
            self.idle_since = None;
        }
        for src in [Source::Device, Source::GameInput, Source::XinputBus] {
            if let Some(p) = read(src).filter(active) {
                self.owner = Some(src);
                return p;
            }
        }
        idle
    }
}

/// What GameInput and the game's devices hold (where a keyboard stand-in pad shows up).
fn standin_buttons(s: &Sources) -> u16 {
    [s.gameinput, s.device].into_iter().flatten().fold(0, |b, p| b | p.buttons)
}

/// The menu inputs a key and a pad button can both mean, one bit each (a search character has
/// no pad button). Backspace (erase, or back on an empty search) and B are the same: LARP turns
/// Backspace into B.
fn canon(i: Input) -> Option<u8> {
    Some(match i {
        Input::Up => 0,
        Input::Down => 1,
        Input::Left => 2,
        Input::Right => 3,
        Input::PageUp => 4,
        Input::PageDown => 5,
        Input::Select => 6,
        Input::Back | Input::Erase => 7,
        Input::Char(_) => return None,
    })
}

/// The menu inputs (as [`canon`] bits) the keys held in `table` mean.
pub(crate) fn keys_held(table: &KeyTable) -> u8 {
    use viper_rt::keys::{Key, KeyState};
    Key::ALL.iter().filter(|&&k| table.is_down(k)).filter_map(|&k| Input::from_key(k, false).and_then(canon)).fold(0, |m, c| m | 1 << c)
}

/// The menu inputs (as [`canon`] bits) the buttons held on `pad` mean.
pub(crate) fn pad_held(pad: &PadState) -> u8 {
    PadButton::ALL.iter().filter(|&&b| pad.is_down(b)).filter_map(|&b| Input::from_pad(b).and_then(canon)).fold(0, |m, c| m | 1 << c)
}

/// One menu input per physical press, whatever reads it: the keyboard, the pad, or a runtime that
/// turns one into the other (LARP: Enter, Backspace and the arrows into A, B and the D-pad;
/// Steam Input: pad buttons into keys). A press counts only if no source held that input in the
/// previous reading and none let go of it within [`DEBOUNCE_MS`]; while it is held, only the
/// source whose press counted repeats it.
#[derive(Clone, Debug, Default)]
pub(crate) struct PressGate {
    key_prev: u8,
    pad_prev: u8,
    /// Which source's press of each input counted (`true`: a key).
    by_key: u8,
    last_held: [Option<u64>; 8],
}

impl PressGate {
    /// Starts over with the inputs held now (a menu opens): they don't count as presses.
    pub(crate) fn sync(&mut self, key_held: u8, pad_held: u8, now: u64) {
        *self = PressGate { key_prev: key_held, pad_prev: pad_held, by_key: key_held, ..Default::default() };
        self.mark(key_held | pad_held, now);
    }

    fn mark(&mut self, held: u8, now: u64) {
        for (c, t) in self.last_held.iter_mut().enumerate() {
            if held & 1 << c != 0 {
                *t = Some(now);
            }
        }
    }

    /// The presses that count among `keys` (from key presses) and `pads` (from pad presses), in
    /// that order; `key_held` / `pad_held`: what each source holds now ([`keys_held`],
    /// [`pad_held`]).
    pub(crate) fn filter(&mut self, keys: Vec<Input>, pads: Vec<Input>, key_held: u8, pad_held: u8, now: u64) -> Vec<Input> {
        let mut out = Vec::new();
        let mut counted = 0u8;
        for (from_key, input) in keys.into_iter().map(|i| (true, i)).chain(pads.into_iter().map(|i| (false, i))) {
            let Some(c) = canon(input) else {
                out.push(input);
                continue;
            };
            let bit = 1u8 << c;
            if counted & bit != 0 {
                continue; // the same press from the other source this reading
            }
            let own_prev = if from_key { self.key_prev } else { self.pad_prev } & bit != 0;
            let any_prev = (self.key_prev | self.pad_prev) & bit != 0;
            let ok = if any_prev {
                // Held through: a repeat from the source whose press counted, never a second
                // source's edge.
                own_prev && ((self.by_key & bit != 0) == from_key)
            } else {
                self.last_held[c as usize].is_none_or(|t| now.saturating_sub(t) >= DEBOUNCE_MS)
            };
            if ok {
                if !any_prev {
                    self.by_key = if from_key { self.by_key | bit } else { self.by_key & !bit };
                }
                counted |= bit;
                out.push(input);
            }
        }
        self.key_prev = key_held;
        self.pad_prev = pad_held;
        self.mark(key_held | pad_held, now);
        out
    }
}

/// A mod menu on the bus: `(mod, its menu action, title)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub module: String,
    pub action: String,
    pub title: String,
}

/// This framework's controller-menu level, listed on the bus as [`bus::KIND_PAD_HOST`]. Level 1:
/// reads the game's own pad devices (a native DualSense under LARP), takes the chord and the picker
/// over from older mods, and relays the pad to their menus. Level 2: the chord is a hold (a tap
/// stays the game's focus mode) and one press is one menu input across every source; it takes the
/// chord over from level-1 mods, which open on a tap. Level 3: the chord is configurable
/// (`[viper] pad_menu_chord`) and listed on the bus ([`bus::PAD_CHORD_NAME`]); every level-3 mod
/// uses the host's. Level 4: the host relays the pad only while a mod with no level (one that may
/// not read the game's devices) has a menu ([`relay_needed`]), and a mod that reads GameInput or the
/// devices itself ignores the bus's raw buttons ([`with_bus`]): the relay was the second press of
/// every double input. Older mods list no level (0).
pub(crate) const PAD_LEVEL: u32 = 4;

/// What a mod lists as [`bus::PAD_CHORD_NAME`]: `"View + DPadDown;600"`.
pub(crate) fn chord_listing(chord: u16, hold_ms: u64) -> String {
    alloc::format!("{};{hold_ms}", pad::format_chord(chord))
}

/// The chord and hold every mod uses: the one `host` lists, or L3 + R3 and `own_hold_ms` when the
/// host is from before level 3 (which knows only that chord), or `own` when no mod hosts.
pub(crate) fn chord_of(exports: &[bus::ExportInfo], host: Option<&str>, own: (u16, u64)) -> (u16, u64) {
    let Some(host) = host else { return own };
    exports
        .iter()
        .filter(|e| e.kind == bus::KIND_PAD_HOST && e.running && e.module == host && e.name == bus::PAD_CHORD_NAME)
        .find_map(|e| {
            let (chord, hold) = e.help.split_once(';')?;
            Some((pad::parse_chord(chord).ok()?, hold.trim().parse::<u64>().ok()?.min(5000)))
        })
        .unwrap_or((L3_R3, own.1))
}

/// Every running mod menu on the bus (`exports`), in bus order.
pub(crate) fn menus_of(exports: &[bus::ExportInfo]) -> Vec<Entry> {
    exports
        .iter()
        .filter(|e| e.kind == bus::KIND_MENU && e.running)
        .map(|e| Entry { module: e.module.clone(), action: e.name.clone(), title: e.help.clone() })
        .collect()
}

/// The mod that owns the chord and shows the picker: of the running mods with a menu,
/// the first in bus order among those with the highest [`PAD_LEVEL`]. Older mods take the first
/// menu in bus order, so the host also moves its menu to the front ([`bus::Bus::promote_export`]).
pub(crate) fn host_of(exports: &[bus::ExportInfo]) -> Option<String> {
    let level = |module: &str| {
        exports
            .iter()
            .filter(|e| e.kind == bus::KIND_PAD_HOST && e.running && e.module == module && e.name == bus::PAD_HOST_NAME)
            .filter_map(|e| e.help.trim().parse::<u32>().ok())
            .max()
            .unwrap_or(0)
    };
    let menus = menus_of(exports);
    let best = menus.iter().map(|m| level(&m.module)).max()?;
    menus.into_iter().find(|m| level(&m.module) == best).map(|m| m.module)
}

/// Whether the host has to relay the pad to the bus: some running mod with a menu lists no
/// controller-menu level (it may read only XInput and the bus, so a native DualSense under LARP
/// reaches its menu only through the relay). Every listed level reads the game's devices itself and
/// would read a relayed press a second time.
pub(crate) fn relay_needed(exports: &[bus::ExportInfo]) -> bool {
    menus_of(exports).iter().any(|m| {
        !exports
            .iter()
            .any(|e| e.kind == bus::KIND_PAD_HOST && e.running && e.module == m.module && e.name == bus::PAD_HOST_NAME)
    })
}

/// What the host puts on the bus as the raw pad while a menu is up: the pad as GameInput and the
/// game's devices read it (what older mods' menus can't see, e.g. a native DualSense under LARP),
/// nothing while a key is down (a runtime's keyboard stand-in pad). Never what came from the bus.
pub(crate) fn relay_buttons(s: &Sources) -> u16 {
    if s.keyboard_busy {
        return 0;
    }
    [s.gameinput, s.device].into_iter().flatten().fold(0, |b, p| b | p.buttons)
}

/// A readable title from a mod's name: `viper-manual-transmission` -> `Manual Transmission`.
pub(crate) fn title_of(name: &str) -> String {
    let base = name.strip_prefix("viper_").or_else(|| name.strip_prefix("viper-")).unwrap_or(name);
    let mut out = String::new();
    for word in base.split(['_', '-', ' ']).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        let mut cs = word.chars();
        if let Some(c) = cs.next() {
            out.extend(c.to_uppercase());
            out.push_str(cs.as_str());
        }
    }
    if out.is_empty() {
        name.into()
    } else {
        out
    }
}

/// Asks mod `module` to open its menu `action` (a bus call of kind [`bus::KIND_MENU`]).
fn ask_open(b: &bus::Bus, module: &str, action: &str, now: u64) -> bool {
    let Some(entry) = b.entry(module, now) else { return false };
    let mut out = [0u8; 16];
    let mut n = 0usize;
    // SAFETY: a running mod's registered call entry; the buffers outlive the call.
    let code = unsafe {
        entry(bus::KIND_MENU as u32, action.as_ptr(), action.len(), [].as_ptr(), 0, out.as_mut_ptr(), out.len(), &mut n)
    };
    code == bus::CALL_OK
}

/// The page id of the picker.
const PICKER_PAGE: u32 = 0x5049_434B;

/// The "VIper Mods" picker: one row per mod menu.
struct Picker {
    entries: Vec<Entry>,
    /// This mod's bus name: picking it opens its own first menu.
    me: String,
}

impl MenuHandler for Picker {
    fn open(&mut self, _: &Game<'_>) -> Result<Page> {
        let rows = self.entries.iter().map(|e| Row::submenu(e.title.clone())).collect();
        Ok(Page::new(PICKER_PAGE, crate::i18n::FRAMEWORK.t("pad.picker_title"), rows))
    }

    fn event(&mut self, g: &Game<'_>, menu: &mut Menu, event: Event) -> Result<()> {
        let Event::Selected { row, .. } = event else { return Ok(()) };
        let Some(e) = self.entries.get(row) else { return Ok(()) };
        menu.close();
        if e.module == self.me {
            g.state.borrow_mut().menu_request = true;
            return Ok(());
        }
        let s = g.state.borrow();
        if !s.events.bus.as_ref().is_some_and(|b| ask_open(b, &e.module, &e.action, g.now)) {
            crate::log!("pad menu: {} didn't open its menu", e.module);
        }
        Ok(())
    }
}

/// The picker for `entries` (sorted by title), hosted by mod `me`.
pub(crate) fn picker(mut entries: Vec<Entry>, me: &str) -> Box<dyn MenuHandler> {
    entries.sort_by_key(|e| e.title.to_lowercase());
    Box::new(Picker { entries, me: me.into() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn titles_from_mod_names() {
        assert_eq!(title_of("viper-manual-transmission"), "Manual Transmission");
        assert_eq!(title_of("viper_no_hunger"), "No Hunger");
        assert_eq!(title_of("trainer"), "Trainer");
        assert_eq!(title_of("viper_"), "viper_");
    }

    #[test]
    fn chord_buttons_held_together_never_steer_a_menu() {
        let chord = pad::DEFAULT_MENU_CHORD;
        let at = |buttons| PadState { buttons, connected: true, ..Default::default() };
        let mut f = ChordFilter::default();
        // D-pad down alone is a menu press.
        assert_eq!(f.apply(at(pad::BTN_DPAD_DOWN), chord).buttons, pad::BTN_DPAD_DOWN);
        // With View it's the chord: both hidden, other buttons pass.
        assert_eq!(f.apply(at(chord | pad::BTN_A), chord).buttons, pad::BTN_A);
        // View let go first: D-pad down stays hidden until it's let go too.
        assert_eq!(f.apply(at(pad::BTN_DPAD_DOWN), chord).buttons, 0);
        assert_eq!(f.hide(at(pad::BTN_DPAD_DOWN)).buttons, 0);
        assert_eq!(f.apply(at(0), chord).buttons, 0);
        assert_eq!(f.apply(at(pad::BTN_DPAD_DOWN), chord).buttons, pad::BTN_DPAD_DOWN, "a fresh press counts");
    }

    #[test]
    fn only_l3_r3_lets_a_short_press_reach_the_game() {
        assert!(!blocks_while_pending(L3_R3));
        assert!(blocks_while_pending(pad::DEFAULT_MENU_CHORD));
        assert!(blocks_while_pending(L3_R3 | pad::BTN_DPAD_DOWN));
    }

    #[test]
    fn every_mod_uses_the_hosts_chord() {
        let own = (pad::BTN_LB | pad::BTN_RB, 300);
        let all = vec![
            ex("viper_a", bus::KIND_MENU, "menu", "A"),
            ex("viper_a", bus::KIND_PAD_HOST, bus::PAD_HOST_NAME, "3"),
            ex("viper_a", bus::KIND_PAD_HOST, bus::PAD_CHORD_NAME, &chord_listing(pad::DEFAULT_MENU_CHORD, 800)),
            ex("viper_b", bus::KIND_MENU, "menu", "B"),
            ex("viper_b", bus::KIND_PAD_HOST, bus::PAD_HOST_NAME, "2"),
        ];
        assert_eq!(chord_listing(pad::DEFAULT_MENU_CHORD, 800), "View + DPadDown;800");
        let host = host_of(&all);
        assert_eq!(host.as_deref(), Some("viper_a"));
        assert_eq!(chord_of(&all, host.as_deref(), own), (pad::DEFAULT_MENU_CHORD, 800), "the host's, not ours");
        // An older host knows only L3 + R3.
        assert_eq!(chord_of(&all, Some("viper_b"), own), (L3_R3, 300));
        // No host: our own settings.
        assert_eq!(chord_of(&all, None, own), own);
        // A listing that doesn't parse reads like an older host.
        let bad = vec![ex("viper_c", bus::KIND_PAD_HOST, bus::PAD_CHORD_NAME, "Jump;600")];
        assert_eq!(chord_of(&bad, Some("viper_c"), own), (L3_R3, 300));
    }

    #[test]
    fn chord_needs_a_hold_and_fires_once_per_hold() {
        let mut c = Chord::default();
        // A tap (focus mode): never fires.
        for t in [0u64, 90, 180, 270] {
            assert!(!c.update(true, t, 600));
        }
        assert!(!c.update(false, 360, 600));
        assert!(!c.update(false, 450, 600), "released for over the debounce: the hold ends");
        // A hold fires once, at 600 ms.
        assert!(!c.update(true, 1000, 600));
        assert!(!c.update(true, 1590, 600));
        assert!(c.update(true, 1600, 600));
        assert!(!c.update(true, 3000, 600), "held: once");
        // One dropped reading doesn't end the hold (nor re-arm it).
        assert!(!c.update(false, 3090, 600));
        assert!(!c.update(true, 3180, 600));
        assert!(!c.update(false, 3270, 600));
        assert!(!c.update(false, 3400, 600));
        // A new hold that restarts after a short gap must still last the full time.
        assert!(!c.update(true, 4000, 600));
        assert!(c.update(true, 4600, 600));
        // 0: at once, like before holds.
        let mut c = Chord::default();
        assert!(c.update(true, 10, 0));
        assert!(!c.update(true, 20, 0));
    }

    fn btn(b: u16) -> PadState {
        PadState { buttons: b, connected: true, ..Default::default() }
    }

    #[test]
    fn a_press_read_late_by_another_source_counts_once() {
        // Device sees A for one reading; GameInput shows it a reading later.
        let mut arb = Arbiter::default();
        let mut presses = pad::PadPresses::new();
        let mut gate = PressGate::default();
        let mut n = 0;
        let readings = [(btn(pad::BTN_A), btn(0)), (btn(0), btn(pad::BTN_A)), (btn(0), btn(0)), (btn(0), btn(0)), (btn(0), btn(0))];
        for (i, (dev, gi)) in readings.into_iter().enumerate() {
            let now = 1000 + i as u64 * 90;
            let s = Sources { device: Some(dev), gameinput: Some(gi), ..Default::default() };
            let p = arb.pick(&s, now);
            let pads: Vec<Input> = presses.poll(&p, now).into_iter().filter_map(Input::from_pad).collect();
            n += gate.filter(Vec::new(), pads, 0, pad_held(&p), now).len();
        }
        assert_eq!(n, 1);
        // Once idle past the debounce, any source can press again.
        let s = Sources { gameinput: Some(btn(pad::BTN_A)), device: Some(btn(0)), ..Default::default() };
        let p = arb.pick(&s, 2000);
        assert_eq!(p.buttons, pad::BTN_A);
    }

    #[test]
    fn one_source_per_reading() {
        let mut arb = Arbiter::default();
        let s = Sources { device: Some(btn(pad::BTN_B)), gameinput: Some(btn(pad::BTN_A)), xinput_bus: btn(pad::BTN_DPAD_UP), ..Default::default() };
        assert_eq!(arb.pick(&s, 0).buttons, pad::BTN_B, "the game's device first");
        // The device stays the owner while it is active, whatever the others do.
        let s = Sources { device: Some(btn(pad::BTN_B)), gameinput: Some(btn(0)), xinput_bus: btn(pad::BTN_A), ..Default::default() };
        assert_eq!(arb.pick(&s, 90).buttons, pad::BTN_B);
        // Headless / XInput only.
        let mut arb = Arbiter::default();
        let s = Sources { xinput_bus: btn(pad::BTN_A), ..Default::default() };
        assert_eq!(arb.pick(&s, 0).buttons, pad::BTN_A);
    }

    #[test]
    fn a_stand_in_pad_lagging_the_key_counts_once() {
        // LARP: Backspace down (the stand-in pad shows B), Backspace up while the device still
        // shows B for two more readings.
        let mut arb = Arbiter::default();
        let mut presses = pad::PadPresses::new();
        let mut keys = viper_rt::keys::KeyPresses::new();
        let mut gate = PressGate::default();
        let mut got = Vec::new();
        let frames: [(&[u8], u16); 6] = [(&[0x08], pad::BTN_B), (&[0x08], pad::BTN_B), (&[], pad::BTN_B), (&[], pad::BTN_B), (&[], 0), (&[], 0)];
        for (i, (vks, dev)) in frames.into_iter().enumerate() {
            let now = 500 + i as u64 * 90;
            let t = table(vks);
            let s = Sources { device: Some(btn(dev)), keyboard_busy: !vks.is_empty(), ..Default::default() };
            let p = arb.pick(&s, now);
            let k: Vec<Input> = keys.poll(&t, now).into_iter().filter_map(|k| Input::from_key(k, false)).collect();
            let pd: Vec<Input> = presses.poll(&p, now).into_iter().filter_map(Input::from_pad).collect();
            got.extend(gate.filter(k, pd, keys_held(&t), pad_held(&p), now));
        }
        assert_eq!(got, vec![Input::Erase], "Backspace once, its B never");
    }

    #[test]
    fn the_gate_counts_one_press_per_physical_edge() {
        let up = 1u8 << 0;
        let a = 1u8 << 6;
        let mut g = PressGate::default();
        // Key and pad edge in the same reading (a remapper): once.
        assert_eq!(g.filter(vec![Input::Select], vec![Input::Select], a, a, 0), vec![Input::Select]);
        // Pad edge while the key is still held (stand-in pad appearing late): dropped.
        assert!(g.filter(Vec::new(), vec![Input::Select], a, a, 90).is_empty());
        // Released, then pressed again within the debounce: one press (a bounce).
        assert!(g.filter(Vec::new(), Vec::new(), 0, 0, 180).is_empty());
        assert!(g.filter(Vec::new(), vec![Input::Select], 0, a, 200).is_empty());
        // Released long enough: a new press.
        assert!(g.filter(Vec::new(), Vec::new(), 0, 0, 340).is_empty());
        assert_eq!(g.filter(vec![], vec![Input::Select], 0, a, 480), vec![Input::Select]);
        // Held D-pad: the pad's own repeats count; a key edge for the same input doesn't.
        assert_eq!(g.filter(vec![], vec![Input::Up], 0, up | a, 1000), vec![Input::Up]);
        assert_eq!(g.filter(vec![], vec![Input::Up], 0, up, 1350), vec![Input::Up], "repeat");
        assert!(g.filter(vec![Input::Up], vec![], up, up, 1440).is_empty());
        // Typing is never held back.
        assert_eq!(g.filter(vec![Input::Char('a'), Input::Char('a')], vec![], 0, 0, 2000), vec![Input::Char('a'), Input::Char('a')]);
        // Backspace and B are one input.
        let back = 1u8 << 7;
        assert_eq!(g.filter(vec![Input::Erase], vec![Input::Back], back, back, 3000), vec![Input::Erase]);
    }

    #[test]
    fn opening_with_a_button_held_doesnt_press_it() {
        let a = 1u8 << 6;
        let mut g = PressGate::default();
        g.sync(0, a, 0);
        assert!(g.filter(vec![Input::Select], vec![], a, a, 90).is_empty());
    }

    fn table(vks: &[u8]) -> KeyTable {
        let mut t = KeyTable([0u8; 256]);
        for &vk in vks {
            t.0[vk as usize] = 0x80; // down
        }
        t
    }

    #[test]
    fn a_dualsense_seen_only_by_the_game_still_drives_the_menu() {
        // LARP + native DualSense: no XInput pad, nothing on the bus, GameInput may be missing; the
        // game's own pad device has L3 + R3.
        let dev = PadState { buttons: L3_R3, connected: true, ..Default::default() };
        let s = Sources { device: Some(dev), ..Default::default() };
        assert_eq!(s.pad().buttons & L3_R3, L3_R3);
        let s = Sources { gameinput: Some(PadState { buttons: pad::BTN_A, connected: true, ..Default::default() }), ..s };
        assert_eq!(s.pad().buttons, L3_R3 | pad::BTN_A, "both read, one pad");
    }

    #[test]
    fn keyboard_stand_in_pad_is_ignored_while_a_key_is_down() {
        // Backspace held: LARP's stand-in pad shows B on GameInput and on the game's device.
        let b = PadState { buttons: pad::BTN_B, connected: true, ..Default::default() };
        let s = Sources { gameinput: Some(b), device: Some(b), keyboard_busy: true, ..Default::default() };
        assert_eq!(s.pad().buttons, 0);
        // XInput / the bus still count (a real Xbox pad is never a key).
        let s = Sources { xinput_bus: b, ..s };
        assert_eq!(s.pad().buttons, pad::BTN_B);
    }

    #[test]
    fn source_line_names_every_source() {
        let s = Sources {
            device: Some(PadState { buttons: pad::BTN_A, connected: true, ..Default::default() }),
            ..Default::default()
        };
        assert_eq!(
            s.describe("no GameInputCreate"),
            "pad sources: xinput/bus none, gameinput no GameInputCreate, game pad 0x1000, keyboard idle"
        );
        let s = Sources {
            xinput_bus: PadState { connected: true, ..Default::default() },
            gameinput: Some(PadState::default()),
            keyboard_busy: true,
            ..Default::default()
        };
        assert_eq!(s.describe("reading"), "pad sources: xinput/bus 0x0000, gameinput 0x0000, game pad none, keyboard busy");
    }

    #[test]
    fn menu_keys_hold_the_game_back_until_let_go() {
        let idle = PadState::default();
        assert!(!menu_input_held(&table(&[]), &[], &idle));
        for vk in [0x08u8, 0x1B, 0x0D, 0x25, 0x26, 0x27, 0x28] {
            assert!(menu_input_held(&table(&[vk]), &[], &idle), "vk {vk:#x}");
        }
        assert!(!menu_input_held(&table(&[b'W']), &[], &idle), "movement keys are not the menu's");
        assert!(menu_input_held(&table(&[0x75]), &[0x75], &idle), "the menu's own hotkey (F6)");
        let b = PadState { buttons: pad::BTN_B, connected: true, ..Default::default() };
        assert!(menu_input_held(&table(&[]), &[], &b));
        let x = PadState { buttons: pad::BTN_X, connected: true, ..Default::default() };
        assert!(!menu_input_held(&table(&[]), &[], &x));
    }

    fn ex(module: &str, kind: u8, name: &str, help: &str) -> bus::ExportInfo {
        bus::ExportInfo { module: module.into(), kind, name: name.into(), help: help.into(), running: true }
    }

    #[test]
    fn the_newest_mod_hosts_the_chord_whatever_the_bus_order() {
        // An older mod (no level, can't see a DualSense under LARP) registered first.
        let mut all = vec![
            ex("viper_old", bus::KIND_MENU, "menu", "Old"),
            ex("viper_pre_pad", bus::KIND_EXPORT, "x", ""),
            ex("viper_new", bus::KIND_MENU, "menu", "New"),
            ex("viper_new", bus::KIND_PAD_HOST, bus::PAD_HOST_NAME, "1"),
            ex("viper_new2", bus::KIND_MENU, "menu", "New 2"),
            ex("viper_new2", bus::KIND_PAD_HOST, bus::PAD_HOST_NAME, "1"),
        ];
        assert_eq!(host_of(&all).as_deref(), Some("viper_new"), "first of the highest level");
        assert_eq!(menus_of(&all).len(), 3, "every menu listed, older ones too; pre-pad mods not");
        // Only older mods: the first in bus order, as they elect it themselves.
        all.retain(|e| !e.module.starts_with("viper_new"));
        assert_eq!(host_of(&all).as_deref(), Some("viper_old"));
        // A level without a menu hosts nothing; a stopped mod doesn't count.
        let all = vec![
            ex("viper_tool", bus::KIND_PAD_HOST, bus::PAD_HOST_NAME, "1"),
            bus::ExportInfo { running: false, ..ex("viper_gone", bus::KIND_MENU, "menu", "Gone") },
        ];
        assert_eq!(host_of(&all), None);
        // A future level wins over ours.
        let all = vec![
            ex("viper_new", bus::KIND_MENU, "menu", "New"),
            ex("viper_new", bus::KIND_PAD_HOST, bus::PAD_HOST_NAME, "1"),
            ex("viper_next", bus::KIND_MENU, "menu", "Next"),
            ex("viper_next", bus::KIND_PAD_HOST, bus::PAD_HOST_NAME, "2"),
        ];
        assert_eq!(host_of(&all).as_deref(), Some("viper_next"));
    }

    #[test]
    fn the_relay_runs_only_for_mods_without_a_level() {
        let mut all = vec![
            ex("viper_a", bus::KIND_MENU, "menu", "A"),
            ex("viper_a", bus::KIND_PAD_HOST, bus::PAD_HOST_NAME, "4"),
            ex("viper_b", bus::KIND_MENU, "menu", "B"),
            ex("viper_b", bus::KIND_PAD_HOST, bus::PAD_HOST_NAME, "2"),
            ex("viper_tool", bus::KIND_EXPORT, "x", ""),
        ];
        assert!(!relay_needed(&all), "every menu reads the game's devices itself");
        all.push(ex("viper_old", bus::KIND_MENU, "menu", "Old"));
        assert!(relay_needed(&all), "a menu from before levels");
        all.last_mut().unwrap().running = false;
        assert!(!relay_needed(&all), "a stopped mod doesn't count");
    }

    #[test]
    fn a_relayed_press_never_counts_twice() {
        // The host relays D-pad down; on its next reading the device has let go, the bus still
        // shows the press (fresh for 250 ms). One tap, one Down, also past the debounce.
        let mut arb = Arbiter::default();
        let mut presses = pad::PadPresses::new();
        let mut gate = PressGate::default();
        let mut n = 0;
        let frames: [(u16, u16); 8] = [
            (pad::BTN_DPAD_DOWN, pad::BTN_DPAD_DOWN),
            (0, pad::BTN_DPAD_DOWN),
            (0, pad::BTN_DPAD_DOWN),
            (0, pad::BTN_DPAD_DOWN),
            (0, pad::BTN_DPAD_DOWN),
            (0, 0),
            (0, 0),
            (0, 0),
        ];
        for (i, (dev, bus)) in frames.into_iter().enumerate() {
            let now = 1000 + i as u64 * 45;
            let s = Sources {
                device: Some(btn(dev)),
                xinput_bus: with_bus(PadState::default(), bus, true),
                ..Default::default()
            };
            let p = arb.pick(&s, now);
            let pads: Vec<Input> = presses.poll(&p, now).into_iter().filter_map(Input::from_pad).collect();
            n += gate.filter(Vec::new(), pads, 0, pad_held(&p), now).len();
        }
        assert_eq!(n, 1);
        // Without GameInput or a device the bus is the pad (an older game, an input mod).
        assert_eq!(with_bus(PadState::default(), pad::BTN_A, false).buttons, pad::BTN_A);
        assert!(with_bus(PadState::default(), pad::BTN_A, false).connected);
        let x = PadState { buttons: pad::BTN_B, connected: true, ..Default::default() };
        assert_eq!(with_bus(x, pad::BTN_A, true).buttons, pad::BTN_B, "XInput always counts");
    }

    #[test]
    fn the_relay_carries_only_what_older_mods_cant_read() {
        let dev = PadState { buttons: pad::BTN_DPAD_UP, connected: true, ..Default::default() };
        let gi = PadState { buttons: pad::BTN_A, connected: true, ..Default::default() };
        let from_bus = PadState { buttons: pad::BTN_B, connected: true, ..Default::default() };
        let s = Sources { xinput_bus: from_bus, gameinput: Some(gi), device: Some(dev), keyboard_busy: false };
        assert_eq!(relay_buttons(&s), pad::BTN_DPAD_UP | pad::BTN_A, "never echoes the bus back");
        assert_eq!(relay_buttons(&Sources { keyboard_busy: true, ..s }), 0, "a key's stand-in pad isn't relayed");
        assert_eq!(relay_buttons(&Sources::default()), 0);
    }

    #[test]
    fn one_pad_read_two_ways_counts_once() {
        let x = PadState { buttons: pad::BTN_A, left_stick_y: 9000, connected: true, ..Default::default() };
        let g = PadState { buttons: pad::BTN_A | pad::BTN_DPAD_DOWN, left_stick_y: -20000, connected: true, ..Default::default() };
        let c = combine(x, g);
        assert_eq!(c.buttons, pad::BTN_A | pad::BTN_DPAD_DOWN);
        assert_eq!(c.left_stick_y, -20000, "the stronger stick");
        assert!(!combine(PadState::default(), PadState::default()).connected);
    }
}
