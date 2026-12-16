//! Context button prompts: "(Square) Kidnap" while the player aims at someone, "(L1) Open Stash"
//! next to a car seat, answered by that controller button or its keyboard key.
//!
//! ```ignore
//! use viper::button_prompt::ButtonPrompt;
//! use viper::{Flow, Key, PadButton};
//!
//! // The action runs when the player presses Square/X (or E) while the prompt is shown.
//! m.button_prompt(ButtonPrompt::new("kidnap", PadButton::X, Key::E).priority(60), |g| kidnap(g));
//! m.on_start(|g| {
//!     g.every(250, |g| {
//!         if let Some(target) = aimed_ped(g)? {
//!             g.offer_prompt("kidnap", "Kidnap")?; // lasts about a second: offer it again while it applies
//!         }
//!         Ok(Flow::Continue)
//!     });
//!     Ok(())
//! });
//! ```
//!
//! What is shared, and how:
//!
//! * **One button, one mod.** Every running mod sees the same claim table (on the mods' shared bus).
//!   A prompt holds its controller button and its keyboard key while it is offered; another mod's
//!   prompt on that button or key is refused ([`PromptState::Taken`]) unless its priority is
//!   higher, and then the first one is dropped. Equal priority: the prompt already up stays.
//! * **One line on screen.** All shown prompts, from every mod, go together into the game's hint box
//!   as one line ("(Square) Kidnap   (LB) Open Stash"), written by one of the mods.
//! * **Glyphs follow the device.** The last device the player used picks the glyph: the
//!   controller button's name, in PlayStation names when the PlayStation prompts mod
//!   (`viper-ps-button-prompts`) is running, or the keyboard key (`[E] Kidnap`).
//! * **The action is an ordinary action**: its keyboard key can be rebound in `[keys]`, but it only
//!   runs while its prompt is shown by this mod. No prompt runs while a mod menu or text prompt is
//!   open.
//!
//! Limits: the hint box is the game's own, but its text is plain (the glyph is a name in
//! brackets, not the game's button icon). The box holds one text at a time: putting the line up
//! takes down whatever hint was there, and a hint from the game or [`Game::notify`] replaces the
//! line until the prompts change. Not yet checked in game. The game still sees the button press too, unless the prompt
//! [blocks](ButtonPrompt::blocks) the game's control for that button while it is shown (VIper
//! re-blocks it on every hook call, a few dozen times a second; a press can slip through between).

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use viper_rt::bus::{self, Bus, ClaimResult, PromptClaim, PromptSlot, PromptTable, PROMPT_SLOTS};
use viper_rt::keys::{Hotkeys, Key, KeyState};
use viper_rt::pad::{PadButton, PadState};

use crate::controls::Control;
use crate::game::State;
use crate::{Error, Game, Result};

/// How long an offer stays up without being offered again.
pub const PROMPT_TTL_MS: u64 = 1000;
/// The priority of a prompt that doesn't set one.
pub const DEFAULT_PRIORITY: u8 = 50;
/// How long the prompt line is asked to stay in the hint box: until the prompts change.
const HINT_MS: u32 = 3_600_000;
/// How often the running mods are checked for the PlayStation prompts mod.
const STYLE_CHECK_MS: u64 = 2000;
/// The bus name of the mod that swaps the game's glyphs for PlayStation ones.
const PS_PROMPTS_MOD: &str = "viper-ps-button-prompts";
/// Stick deflection (of 32767) and trigger pull (of 255) that count as using the controller.
const STICK_ACTIVE: i16 = 12_000;
const TRIGGER_ACTIVE: u8 = 40;

/// A context prompt a mod registers with [`Mod::button_prompt`](crate::Mod::button_prompt).
#[derive(Clone, Debug)]
pub struct ButtonPrompt {
    pub(crate) name: String,
    pub(crate) button: PadButton,
    pub(crate) key: Key,
    pub(crate) priority: u8,
    pub(crate) blocks: Vec<Control>,
}

impl ButtonPrompt {
    /// A prompt named `name` (its action's name: lower-case letters, digits, `_`) on a controller
    /// button, with `key` as its default keyboard key (`[keys] <name> = "..."` rebinds it).
    pub fn new(name: &str, button: PadButton, key: Key) -> Self {
        Self { name: name.to_string(), button, key, priority: DEFAULT_PRIORITY, blocks: Vec::new() }
    }

    /// Who wins a button two mods want (higher wins; default [`DEFAULT_PRIORITY`]). Something the
    /// player is in the middle of (a hostage held) deserves more than something merely nearby.
    pub fn priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    /// A game control to keep disabled while the prompt is shown, so the game doesn't also act on
    /// the button (e.g. `controls::RELOAD` for a prompt on X/Square while on foot).
    pub fn blocks(mut self, control: Control) -> Self {
        self.blocks.push(control);
        self
    }
}

/// What [`Game::offer_prompt`] got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptState {
    /// The prompt is shown, and its button runs its action.
    Shown,
    /// Another mod's prompt holds the button (or the keyboard key) at an equal or higher priority.
    Taken,
    /// Every prompt slot is in use.
    Full,
}

/// The device the player used last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputDevice {
    #[default]
    Keyboard,
    Controller,
}

/// How controller buttons are named in the prompt line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GlyphStyle {
    #[default]
    Xbox,
    PlayStation,
}

/// The table code of a button (`1..`).
fn code(b: PadButton) -> u8 {
    PadButton::ALL.iter().position(|&x| x == b).map_or(0, |i| i as u8 + 1)
}

fn from_code(c: u8) -> Option<PadButton> {
    PadButton::ALL.get((c as usize).checked_sub(1)?).copied()
}

/// The name of a controller button in the prompt line.
pub fn glyph(b: PadButton, style: GlyphStyle) -> &'static str {
    let ps = style == GlyphStyle::PlayStation;
    match b {
        PadButton::Up => "Up",
        PadButton::Down => "Down",
        PadButton::Left => "Left",
        PadButton::Right => "Right",
        PadButton::A => if ps { "Cross" } else { "A" },
        PadButton::B => if ps { "Circle" } else { "B" },
        PadButton::X => if ps { "Square" } else { "X" },
        PadButton::Y => if ps { "Triangle" } else { "Y" },
        PadButton::Lb => if ps { "L1" } else { "LB" },
        PadButton::Rb => if ps { "R1" } else { "RB" },
        PadButton::Start => if ps { "Options" } else { "Menu" },
        PadButton::Back => if ps { "Create" } else { "View" },
        PadButton::LeftThumb => if ps { "L3" } else { "LS" },
        PadButton::RightThumb => if ps { "R3" } else { "RS" },
    }
}

/// The hint-box line for the shown prompts (highest priority first): `(Square) Kidnap` on a
/// controller, `[E] Kidnap` on the keyboard (a prompt with no key shows its controller button).
pub fn prompt_line(shown: &[PromptSlot], device: InputDevice, style: GlyphStyle) -> String {
    let mut line = String::new();
    for s in shown {
        let Some(b) = from_code(s.button) else { continue };
        if !line.is_empty() {
            line.push_str("   ");
        }
        if device == InputDevice::Keyboard && !s.key().is_empty() {
            line.push('[');
            line.push_str(s.key());
            line.push(']');
        } else {
            line.push('(');
            line.push_str(glyph(b, style));
            line.push(')');
        }
        line.push(' ');
        line.push_str(s.label());
    }
    line
}

/// A registered prompt, with its keyboard binding after config overrides.
pub(crate) struct Spec {
    name: String,
    action: usize,
    button: PadButton,
    priority: u8,
    blocks: Vec<Control>,
    key: String,
}

/// A prompt this mod offered, until `until`.
struct Offer {
    spec: usize,
    until: u64,
}

/// This mod's prompts (in [`State`]).
#[derive(Default)]
pub(crate) struct Prompts {
    specs: Vec<Spec>,
    offers: Vec<Offer>,
    device: InputDevice,
    pad_was_active: bool,
    keys_were_down: bool,
    /// Buttons down at the previous step (press edges).
    pad_held: u16,
    style: GlyphStyle,
    style_checked: Option<u64>,
    /// The line this mod put in the hint box.
    shown: Option<String>,
    /// The claim table when there is no bus (prompts then only arbitrate inside this mod).
    local: Option<Box<PromptTable>>,
}

impl Prompts {
    /// The registered prompts, with their keyboard bindings from `hotkeys` (after `[keys]`).
    pub(crate) fn new(list: Vec<(usize, ButtonPrompt)>, hotkeys: &Hotkeys) -> Self {
        let specs = list
            .into_iter()
            .map(|(action, p)| Spec {
                name: p.name,
                action,
                button: p.button,
                priority: p.priority,
                blocks: p.blocks,
                key: hotkeys.bindings(action).first().map(|c| c.to_string()).unwrap_or_default(),
            })
            .collect();
        Self { specs, ..Self::default() }
    }

    fn is_prompt_action(&self, action: usize) -> bool {
        self.specs.iter().any(|s| s.action == action)
    }

    /// Notes which device the player used last: whichever went from idle to in use most recently.
    fn track_device(&mut self, keys_down: bool, pad: &PadState) {
        let pad_active = pad.buttons != 0
            || pad.left_trigger > TRIGGER_ACTIVE
            || pad.right_trigger > TRIGGER_ACTIVE
            || pad.left_stick_x.unsigned_abs() > STICK_ACTIVE as u16
            || pad.left_stick_y.unsigned_abs() > STICK_ACTIVE as u16;
        if pad_active && !self.pad_was_active {
            self.device = InputDevice::Controller;
        }
        if keys_down && !self.keys_were_down {
            self.device = InputDevice::Keyboard;
        }
        self.pad_was_active = pad_active;
        self.keys_were_down = keys_down;
    }

    /// The buttons that went down since the previous call.
    fn pad_presses(&mut self, pad: &PadState) -> Vec<PadButton> {
        let pressed = pad.buttons & !self.pad_held;
        self.pad_held = pad.buttons;
        PadButton::ALL.iter().copied().filter(|b| pressed & b.bit() != 0).collect()
    }
}

/// Runs `f` on the claim table with our owner id: the bus's shared one, or this mod's own.
fn with_table<R>(bus: &Option<Bus>, local: &mut Option<Box<PromptTable>>, f: impl FnOnce(&mut PromptTable, u16) -> R) -> Option<R> {
    if let Some(b) = bus {
        if let Some(owner) = b.owner_id() {
            return b.with_prompts(|t| f(t, owner));
        }
    }
    let t = local.get_or_insert_with(|| Box::new(PromptTable { magic: 0, slots: [PromptSlot::zeroed(); PROMPT_SLOTS] }));
    t.ready().then(|| f(t, 1))
}

/// The prompt actions this mod may run now: offered, still ours in the table.
fn active(s: &mut State, now: u64) -> Vec<usize> {
    let p = &mut s.button_prompts;
    p.offers.retain(|o| o.until > now);
    if p.offers.is_empty() {
        return Vec::new();
    }
    let want: Vec<(usize, u8)> = p.offers.iter().map(|o| (o.spec, code(p.specs[o.spec].button))).collect();
    with_table(&s.events.bus, &mut p.local, |t, owner| want.iter().filter(|&&(_, b)| t.holds(owner, b, now)).map(|&(i, _)| i).collect())
        .unwrap_or_default()
}

/// On every hook call (any thread): device tracking, the keyboard presses of prompt actions kept
/// only while their prompt is ours, controller presses of shown prompts added, blocked controls
/// re-blocked.
pub(crate) fn step(state: &RefCell<State>, keys: &dyn KeyState, now: u64, fired: &mut Vec<usize>) {
    let mut guard = state.borrow_mut();
    let s = &mut *guard;
    if s.button_prompts.specs.is_empty() {
        return;
    }
    let pad = viper_rt::pad::read_game_pad(now);
    let keys_down = Key::ALL.iter().any(|&k| keys.is_down(k));
    s.button_prompts.track_device(keys_down, &pad);
    let presses = s.button_prompts.pad_presses(&pad);
    let busy = bus::any_menu_blocking(now) || s.prompt_open || s.prompt_request.is_some();
    let active = if busy { Vec::new() } else { active(s, now) };
    let p = &s.button_prompts;
    let action_of = |spec: usize| p.specs[spec].action;
    fired.retain(|&i| !p.is_prompt_action(i) || active.iter().any(|&a| action_of(a) == i));
    for b in presses {
        if let Some(&a) = active.iter().find(|&&a| p.specs[a].button == b) {
            if !fired.contains(&action_of(a)) {
                fired.push(action_of(a));
            }
        }
    }
    for &a in &active {
        for &c in &p.specs[a].blocks {
            crate::controls::disable_raw(c);
        }
    }
}

/// On the home thread after the actions: puts the shared prompt line in the hint box when this
/// mod is the one that writes it (the lowest mod slot with a prompt up), and takes it down when
/// the last prompt is gone.
pub(crate) fn upkeep(state: &RefCell<State>, now: u64) {
    let (line, lead) = {
        let mut guard = state.borrow_mut();
        let s = &mut *guard;
        let p = &mut s.button_prompts;
        if p.specs.is_empty() {
            return;
        }
        if p.style_checked.is_none_or(|t| now.saturating_sub(t) >= STYLE_CHECK_MS) {
            p.style_checked = Some(now);
            let ps = s.events.bus.as_ref().is_some_and(|b| b.mods(now).iter().any(|(n, _, run)| *run && n == PS_PROMPTS_MOD));
            p.style = if ps { GlyphStyle::PlayStation } else { GlyphStyle::Xbox };
        }
        let (device, style) = (p.device, p.style);
        let Some((live, owner)) = with_table(&s.events.bus, &mut p.local, |t, owner| (t.live(now), owner)) else { return };
        let lead = live.iter().map(|s| s.owner).min().is_some_and(|o| o == owner);
        (if live.is_empty() { None } else { Some(prompt_line(&live, device, style)) }, lead)
    };
    let shown = state.borrow().button_prompts.shown.clone();
    match (line, lead) {
        (Some(line), true) => {
            if shown.as_deref() != Some(line.as_str()) {
                // The hint box queues a new text behind one still up (another mod's line, or our
                // previous one), so take it down first.
                viper_rt::engine::gameui::clear_text();
                if viper_rt::engine::gameui::show_text_for(&line, HINT_MS) {
                    state.borrow_mut().button_prompts.shown = Some(line);
                }
            }
        }
        // Another mod writes the line now; it replaces ours.
        (Some(_), false) => state.borrow_mut().button_prompts.shown = None,
        (None, _) => {
            if shown.is_some() {
                viper_rt::engine::gameui::clear_text();
                state.borrow_mut().button_prompts.shown = None;
            }
        }
    }
}

/// The mod is stopping: give its buttons up and take its line down.
pub(crate) fn unload(state: &RefCell<State>) {
    let mut guard = state.borrow_mut();
    let s = &mut *guard;
    let p = &mut s.button_prompts;
    p.offers.clear();
    with_table(&s.events.bus, &mut p.local, |t, owner| t.release_owner(owner));
    if p.shown.take().is_some() {
        viper_rt::engine::gameui::clear_text();
    }
}

impl Game<'_> {
    /// Shows this mod's prompt `name` (registered with [`Mod::button_prompt`](crate::Mod::button_prompt))
    /// saying `label`, for about a second ([`PROMPT_TTL_MS`]): offer it again (from an `every`
    /// timer) for as long as it applies, and it goes away by itself when the mod stops offering it.
    /// Offering another label replaces the text. While it is [`PromptState::Shown`] the prompt's
    /// controller button and keyboard key run its action.
    pub fn offer_prompt(&self, name: &str, label: &str) -> Result<PromptState> {
        let now = self.now;
        let mut guard = self.state.borrow_mut();
        let s = &mut *guard;
        let p = &mut s.button_prompts;
        let spec = p.specs.iter().position(|x| x.name == name).ok_or(Error::NotFound)?;
        let sp = &p.specs[spec];
        let (button, priority, key) = (code(sp.button), sp.priority, sp.key.clone());
        let until = now.saturating_add(PROMPT_TTL_MS);
        let r = with_table(&s.events.bus, &mut p.local, |t, owner| {
            t.claim(&PromptClaim { owner, button, priority, label, key: &key, until_ms: until }, now)
        })
        .ok_or(Error::Unsupported("the prompt table on the mods' bus has another layout"))?;
        // One offer per button: a new prompt on the same button replaces the old one.
        let specs = &p.specs;
        p.offers.retain(|o| code(specs[o.spec].button) != button);
        Ok(match r {
            ClaimResult::Held => {
                p.offers.push(Offer { spec, until });
                PromptState::Shown
            }
            ClaimResult::Taken { .. } => PromptState::Taken,
            ClaimResult::Full => PromptState::Full,
        })
    }

    /// Takes this mod's prompt `name` down now. Returns whether it was shown.
    pub fn withdraw_prompt(&self, name: &str) -> bool {
        let mut guard = self.state.borrow_mut();
        let s = &mut *guard;
        let p = &mut s.button_prompts;
        let Some(spec) = p.specs.iter().position(|x| x.name == name) else { return false };
        let before = p.offers.len();
        p.offers.retain(|o| o.spec != spec);
        let button = code(p.specs[spec].button);
        let released = with_table(&s.events.bus, &mut p.local, |t, owner| t.release(owner, button)).unwrap_or(false);
        released || p.offers.len() != before
    }

    /// The device the player used last (keyboard and mouse, or a controller), as the prompts see it.
    pub fn input_device(&self) -> InputDevice {
        self.state.borrow().button_prompts.device
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use viper_rt::keys::Chord;

    fn slot(owner: u16, b: PadButton, label: &str, key: &str, priority: u8) -> PromptSlot {
        let mut t = PromptTable { magic: 0, slots: [PromptSlot::zeroed(); PROMPT_SLOTS] };
        assert!(t.ready());
        let r = t.claim(&PromptClaim { owner, button: code(b), priority, label, key, until_ms: 10 }, 0);
        assert_eq!(r, ClaimResult::Held);
        t.live(0)[0]
    }

    #[test]
    fn button_codes_round_trip() {
        for &b in PadButton::ALL {
            assert_ne!(code(b), 0);
            assert_eq!(from_code(code(b)), Some(b));
        }
        assert_eq!(from_code(0), None);
        assert_eq!(from_code(200), None);
    }

    #[test]
    fn glyphs_per_device_and_style() {
        let shown = [slot(1, PadButton::X, "Kidnap", "E", 60), slot(2, PadButton::Lb, "Open Stash", "", 50)];
        assert_eq!(prompt_line(&shown, InputDevice::Controller, GlyphStyle::PlayStation), "(Square) Kidnap   (L1) Open Stash");
        assert_eq!(prompt_line(&shown, InputDevice::Controller, GlyphStyle::Xbox), "(X) Kidnap   (LB) Open Stash");
        // No keyboard key: the controller name stands in.
        assert_eq!(prompt_line(&shown, InputDevice::Keyboard, GlyphStyle::Xbox), "[E] Kidnap   (LB) Open Stash");
        assert_eq!(prompt_line(&[], InputDevice::Keyboard, GlyphStyle::Xbox), "");
    }

    #[test]
    fn device_follows_the_latest_input() {
        let mut p = Prompts::default();
        assert_eq!(p.device, InputDevice::Keyboard);
        let mut pad = PadState { buttons: PadButton::A.bit(), ..PadState::default() };
        p.track_device(false, &pad);
        assert_eq!(p.device, InputDevice::Controller);
        // A key while the button is still held: the keyboard is newer.
        p.track_device(true, &pad);
        assert_eq!(p.device, InputDevice::Keyboard);
        // Holding both changes nothing; a stick push after letting go does.
        p.track_device(true, &pad);
        assert_eq!(p.device, InputDevice::Keyboard);
        pad.buttons = 0;
        p.track_device(true, &pad);
        pad.left_stick_x = 20_000;
        p.track_device(true, &pad);
        assert_eq!(p.device, InputDevice::Controller);
        // Small stick drift doesn't count.
        let mut q = Prompts::default();
        q.track_device(false, &PadState { left_stick_y: 5_000, ..PadState::default() });
        assert_eq!(q.device, InputDevice::Keyboard);
    }

    #[test]
    fn pad_press_edges() {
        let mut p = Prompts::default();
        let down = |bits: u16| PadState { buttons: bits, ..PadState::default() };
        assert_eq!(p.pad_presses(&down(PadButton::X.bit())), [PadButton::X]);
        assert!(p.pad_presses(&down(PadButton::X.bit())).is_empty(), "held: once");
        assert_eq!(p.pad_presses(&down(PadButton::X.bit() | PadButton::Lb.bit())), [PadButton::Lb]);
        assert!(p.pad_presses(&down(0)).is_empty());
        assert_eq!(p.pad_presses(&down(PadButton::X.bit())), [PadButton::X]);
    }

    #[test]
    fn specs_take_the_rebound_key() {
        let mut hk = Hotkeys::new();
        hk.add(Some(Chord::new(Key::F5)));
        hk.add_many([Chord::new(Key::K).ctrl()]);
        hk.add(None);
        let p = Prompts::new(
            alloc::vec![
                (1, ButtonPrompt::new("kidnap", PadButton::X, Key::E).priority(70)),
                (2, ButtonPrompt::new("stash", PadButton::Lb, Key::L)),
            ],
            &hk,
        );
        assert_eq!(p.specs[0].key, "Ctrl+K");
        assert_eq!(p.specs[0].priority, 70);
        assert_eq!(p.specs[1].key, "", "unbound on the keyboard: controller only");
        assert_eq!(p.specs[1].priority, DEFAULT_PRIORITY);
        assert!(p.is_prompt_action(1) && !p.is_prompt_action(0));
    }

    #[test]
    fn offers_arbitrate_inside_one_mod_without_a_bus() {
        let state = RefCell::new(State::default());
        let mut hk = Hotkeys::new();
        hk.add(Some(Chord::new(Key::E)));
        hk.add(Some(Chord::new(Key::L)));
        hk.add(Some(Chord::new(Key::R)));
        state.borrow_mut().button_prompts = Prompts::new(
            alloc::vec![
                (0, ButtonPrompt::new("kidnap", PadButton::X, Key::E)),
                (1, ButtonPrompt::new("stash", PadButton::Lb, Key::L)),
                (2, ButtonPrompt::new("rob", PadButton::X, Key::R)),
            ],
            &hk,
        );
        let g = Game::new(&state, 1000);
        assert_eq!(g.offer_prompt("kidnap", "Kidnap"), Ok(PromptState::Shown));
        assert_eq!(g.offer_prompt("stash", "Open Stash"), Ok(PromptState::Shown));
        assert_eq!(g.offer_prompt("nope", "x"), Err(Error::NotFound));
        // The same mod on the same button: the newer prompt replaces the older one.
        assert_eq!(g.offer_prompt("rob", "Rob"), Ok(PromptState::Shown));
        {
            let mut s = state.borrow_mut();
            let act = active(&mut s, 1500);
            assert_eq!(act, [1, 2], "stash and rob, not kidnap");
            assert!(active(&mut s, 1000 + PROMPT_TTL_MS).is_empty(), "offers lapse");
        }
        let g = Game::new(&state, 2500);
        assert_eq!(g.offer_prompt("stash", "Open Stash"), Ok(PromptState::Shown));
        assert!(g.withdraw_prompt("stash"));
        assert!(active(&mut state.borrow_mut(), 2600).is_empty());
    }
}
