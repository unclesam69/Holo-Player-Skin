//! NPC speech text: any mod makes a ped "say" a line, and VIper draws it, as a bubble over the
//! ped's head or as a subtitle line with the speaker's name, keeps lines from piling up, and
//! cleans up after them.
//!
//! ```ignore
//! use viper::speech::{self, Priority, SayOpts, Style};
//!
//! // Once, at start: how this mod's speakers look (name tag colour, text size, icon).
//! speech::define_style(g, "crew", Style::new(0xE8A33D).icon('★'));
//!
//! // Any time later:
//! let ped = g.closest_ped(10.0)?;
//! speech::say(g, &ped, "Keep your head down.", SayOpts::new().name("Marco").style("crew").secs(4.0))?;
//! speech::say_ambient(g, &ped, "Nice weather today.")?; // dropped if the ped talked lately
//! speech::clear(g, &ped)?;
//! ```
//!
//! **One renderer for every mod.** Lines go over the bus between mods ([`bus::SPEECH_EVENT`]) to
//! one mod, the speech host: of the running mods built on this VIper or later, the one with the
//! highest renderer level ([`HOST_LEVEL`]), first in bus order on a tie. It queues everyone's
//! lines together, so two mods talking through the same ped take turns. Without a bus (a mod on
//! its own) the mod draws its own lines.
//!
//! **Queue and cooldowns.** Each ped says one line at a time; the next waits for it to end, plus a
//! short gap. A line of higher [`Priority`] cuts the current one short. A ped keeps at most four
//! lines waiting; the same text from the same ped again within a few seconds is dropped, so calling
//! `say` every frame shows the line once. Ambient lines ([`say_ambient`]) are only said by a ped
//! that has been quiet for a while, never interrupt anything, and can be turned off by the player.
//!
//! **What is shown.** A bubble follows the ped's head while the ped is on screen, near enough
//! (`[speech] distance`) and not behind a wall; it fades in and out, and fades away when the ped
//! leaves the view. A line whose speaker is out of sight when it starts goes to the subtitle line
//! (bottom of the screen, name first), unless it is ambient. The player picks `auto`, `bubble` or
//! `subtitle` in `viper.toml` (`[speech] mode`); a mod may ask for one ([`Mode`]) in auto. Nothing
//! is drawn during cutscenes, while a VIper menu or text prompt is up, or while the game is paused
//! (pause menu, map, loading); lines keep their time meanwhile.
//!
//! **Text.** Latin letters with accents (U+0020-U+00FF), dashes, curly quotes, "…" and the icons in
//! [`ICONS`]; anything else shows as `?`. Long lines wrap (up to four lines in a bubble, then "…").

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use viper_rt::bus;

use crate::events::{Args, Value};
use crate::{Error, Game, Ped, Result};

mod board;
mod layout;
mod metrics;
mod render;

pub(crate) use render::Host;

/// This VIper's speech renderer level: the mod with the highest level draws every mod's lines.
/// Raise it whenever the renderer changes in a way older ones can't draw.
pub(crate) const HOST_LEVEL: u32 = 1;

/// The icons a style may put before the speaker's name.
pub const ICONS: &[char] = &['★', '♥', '♦', '♠', '♣', '●', '■', '▲', '☎', '⚠', '☠', '♪', '✉', '✓', '✗', '⚑', '⚔'];

/// Where a line goes, when the player's setting is `auto`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// A bubble while the speaker is in sight, the subtitle line otherwise.
    #[default]
    Auto,
    /// A bubble only (not shown while the speaker is out of sight).
    Bubble,
    /// The subtitle line, wherever the speaker is.
    Subtitle,
}

/// How much a line matters: a line of higher priority cuts a lower one short; equal ones queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// Chatter: only from a ped that has been quiet a while, never interrupts, and the player
    /// can turn it off ([`say_ambient`]).
    Ambient = 0,
    Low = 1,
    #[default]
    Normal = 2,
    /// Story lines, warnings: cut everything else on the ped short.
    High = 3,
}

impl Mode {
    fn code(self) -> i64 {
        self as i64
    }
    fn from_code(c: i64) -> Self {
        match c {
            1 => Mode::Bubble,
            2 => Mode::Subtitle,
            _ => Mode::Auto,
        }
    }
}

impl Priority {
    fn from_code(c: i64) -> Self {
        match c {
            0 => Priority::Ambient,
            1 => Priority::Low,
            3.. => Priority::High,
            _ => Priority::Normal,
        }
    }
}

/// A look for a mod's speakers (a gang, a faction, one character): defined once with
/// [`define_style`], then picked per line with [`SayOpts::style`].
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    /// The speaker's name, when a line doesn't give one.
    pub name: Option<String>,
    /// Name tag colour, `0xRRGGBB`.
    pub color: u32,
    /// Text size, times the player's size (0.5 to 2).
    pub size: f32,
    /// Shown before the name; one of [`ICONS`].
    pub icon: Option<char>,
}

impl Style {
    /// A style with name tag colour `color` (`0xRRGGBB`).
    pub fn new(color: u32) -> Self {
        Self {
            name: None,
            color: color & 0xFF_FFFF,
            size: 1.0,
            icon: None,
        }
    }
    pub fn name(mut self, name: &str) -> Self {
        self.name = Some(name.into());
        self
    }
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }
    pub fn icon(mut self, icon: char) -> Self {
        self.icon = Some(icon);
        self
    }
}

/// The default name tag colour (a light grey-blue).
pub const DEFAULT_COLOR: u32 = 0x9FC3EA;

/// Options for one line ([`say`]). `SayOpts::new()` is: the line's time worked out from its
/// length, no name, the default colour, [`Mode::Auto`], [`Priority::Normal`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SayOpts<'a> {
    /// Seconds on screen (0.5 to 30); `None`: from the text's length (2 to 9 s).
    pub secs: Option<f32>,
    /// The speaker's name tag.
    pub name: Option<&'a str>,
    /// Name tag colour, `0xRRGGBB` (over the style's).
    pub color: Option<u32>,
    /// Where the line goes in the player's `auto` mode.
    pub mode: Mode,
    pub priority: Priority,
    /// A style this mod defined ([`define_style`]): its name, colour, size and icon, under what
    /// the line sets itself.
    pub style: Option<&'a str>,
    /// One of [`ICONS`], before the name (over the style's).
    pub icon: Option<char>,
}

impl<'a> SayOpts<'a> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn secs(mut self, secs: f32) -> Self {
        self.secs = Some(secs);
        self
    }
    pub fn name(mut self, name: &'a str) -> Self {
        self.name = Some(name);
        self
    }
    pub fn color(mut self, color: u32) -> Self {
        self.color = Some(color);
        self
    }
    pub fn mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }
    pub fn priority(mut self, priority: Priority) -> Self {
        self.priority = priority;
        self
    }
    pub fn style(mut self, style: &'a str) -> Self {
        self.style = Some(style);
        self
    }
    pub fn icon(mut self, icon: char) -> Self {
        self.icon = Some(icon);
        self
    }
}

/// A ped as the bus names it: its address and pool slot (the same in every mod in the process).
pub(crate) type PedKey = (usize, u32);

/// A line as the host gets it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Line {
    pub(crate) ped: PedKey,
    pub(crate) text: String,
    pub(crate) name: String,
    pub(crate) color: u32,
    pub(crate) icon: Option<char>,
    pub(crate) size: f32,
    /// Seconds asked for; 0: from the text's length.
    pub(crate) secs: f32,
    pub(crate) mode: Mode,
    pub(crate) priority: Priority,
    /// The mod that said it (its package name on the bus).
    pub(crate) sender: String,
}

/// The longest text sent (bytes): the event payload is 448 bytes.
const TEXT_MAX: usize = 280;
const NAME_MAX: usize = 40;
const WIRE_VERSION: i64 = 1;

fn cut(s: &str, max: usize) -> &str {
    let mut n = s.len().min(max);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// What travels on the bus.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Wire {
    Say(Line),
    /// Every line of one ped.
    Clear(PedKey),
    /// Every line of the sending mod.
    ClearMod,
}

impl Wire {
    pub(crate) fn encode(&self) -> Args {
        let mut a = Args::new();
        a.push(Value::Int(WIRE_VERSION));
        match self {
            Wire::Say(l) => {
                a.push(Value::Str("say".into()));
                a.push(Value::Int(l.ped.0 as i64));
                a.push(Value::Int(l.ped.1 as i64));
                a.push(Value::Str(cut(&l.text, TEXT_MAX).into()));
                a.push(Value::Float(l.secs as f64));
                a.push(Value::Str(cut(&l.name, NAME_MAX).into()));
                a.push(Value::Int(l.color as i64));
                a.push(Value::Int(l.mode.code()));
                a.push(Value::Int(l.priority as i64));
                a.push(Value::Float(l.size as f64));
                a.push(Value::Str(l.icon.map(|c| c.to_string()).unwrap_or_default()));
            }
            Wire::Clear(k) => {
                a.push(Value::Str("clear".into()));
                a.push(Value::Int(k.0 as i64));
                a.push(Value::Int(k.1 as i64));
            }
            Wire::ClearMod => a.push(Value::Str("clear_mod".into())),
        }
        a
    }

    /// A message from mod `sender`; `None` if it isn't one this VIper reads (a newer wire version
    /// keeps the first fields).
    pub(crate) fn decode(a: &Args, sender: &str) -> Option<Wire> {
        if a.int(0)? < 1 {
            return None;
        }
        let key = |i: usize| Some((a.int(i)? as usize, a.int(i + 1)? as u32));
        match a.str(1)? {
            "say" => Some(Wire::Say(Line {
                ped: key(2)?,
                text: a.str(4)?.into(),
                secs: a.float(5)? as f32,
                name: a.str(6)?.into(),
                color: a.int(7)? as u32 & 0xFF_FFFF,
                mode: Mode::from_code(a.int(8)?),
                priority: Priority::from_code(a.int(9)?),
                size: a.float(10)? as f32,
                icon: a.str(11).and_then(|s| s.chars().next()).filter(|c| ICONS.contains(c)),
                sender: sender.into(),
            })),
            "clear" => Some(Wire::Clear(key(2)?)),
            "clear_mod" => Some(Wire::ClearMod),
            _ => None,
        }
    }
}

/// A mod's own side of speech: its styles and its send rate.
#[derive(Default)]
pub(crate) struct Sender {
    styles: Vec<(String, Style)>,
    window: u64,
    sent: u32,
}

/// Lines a mod may send a second (more are refused with [`Error::Busy`]).
const SEND_PER_SEC: u32 = 12;

impl Sender {
    fn style(&self, key: &str) -> Option<&Style> {
        self.styles.iter().find(|(k, _)| k == key).map(|(_, s)| s)
    }

    fn allow(&mut self, now: u64) -> bool {
        if now.saturating_sub(self.window) >= 1000 {
            self.window = now;
            self.sent = 0;
        }
        self.sent += 1;
        self.sent <= SEND_PER_SEC
    }
}

/// Defines (or replaces) style `key` for this mod's lines.
pub fn define_style(g: &Game<'_>, key: &str, style: Style) {
    let mut s = g.state.borrow_mut();
    let styles = &mut s.speech_sender.styles;
    match styles.iter_mut().find(|(k, _)| k == key) {
        Some(slot) => slot.1 = style,
        None => styles.push((key.into(), style)),
    }
}

/// Makes `ped` say `text`. Shown by the speech host (see the module docs) once the ped's earlier
/// lines are done. Errors: [`Error::EntityGone`] (the ped is gone), [`Error::InvalidArgument`]
/// (empty text, an unknown style), [`Error::Busy`] (this mod sent over 12 lines this second).
pub fn say(g: &Game<'_>, ped: &Ped<'_>, text: &str, opts: SayOpts<'_>) -> Result<()> {
    if !ped.is_alive() {
        return Err(Error::EntityGone);
    }
    let text = text.trim();
    if text.is_empty() {
        return Err(Error::InvalidArgument("empty speech line"));
    }
    let line = {
        let s = g.state.borrow();
        let style = match opts.style {
            Some(k) => Some(
                s.speech_sender
                    .style(k)
                    .ok_or(Error::InvalidArgument("no such speech style (define_style)"))?,
            ),
            None => None,
        };
        let secs = opts.secs.map_or(0.0, |s| if s.is_finite() { s.clamp(0.5, 30.0) } else { 0.0 });
        let size = style.map_or(1.0, |s| s.size);
        Line {
            ped: (ped.ptr, ped.slot),
            text: text.into(),
            name: opts
                .name
                .map(String::from)
                .or_else(|| style.and_then(|s| s.name.clone()))
                .unwrap_or_default(),
            color: opts.color.or(style.map(|s| s.color)).unwrap_or(DEFAULT_COLOR) & 0xFF_FFFF,
            icon: opts.icon.or(style.and_then(|s| s.icon)).filter(|c| ICONS.contains(c)),
            size: if size.is_finite() { size.clamp(0.5, 2.0) } else { 1.0 },
            secs,
            mode: opts.mode,
            priority: opts.priority,
            sender: String::new(),
        }
    };
    send(g, Wire::Say(line))
}

/// Ambient chatter from `ped`: [`say`] at [`Priority::Ambient`]. Dropped when the ped is talking
/// or talked in the last 25 s, when another ambient line started in the last 3 s, or when the
/// player turned ambient lines off.
pub fn say_ambient(g: &Game<'_>, ped: &Ped<'_>, text: &str) -> Result<()> {
    say(g, ped, text, SayOpts::new().priority(Priority::Ambient))
}

/// Like [`say_ambient`], with this mod's style `style` (its name tag, colour, size and icon).
pub fn say_ambient_styled(g: &Game<'_>, ped: &Ped<'_>, text: &str, style: &str) -> Result<()> {
    say(g, ped, text, SayOpts::new().priority(Priority::Ambient).style(style))
}

/// Takes down `ped`'s line and drops its waiting ones (every mod's).
pub fn clear(g: &Game<'_>, ped: &Ped<'_>) -> Result<()> {
    send(g, Wire::Clear((ped.ptr, ped.slot)))
}

/// Takes down every line this mod said, on every ped.
pub fn clear_mine(g: &Game<'_>) -> Result<()> {
    send(g, Wire::ClearMod)
}

fn send(g: &Game<'_>, w: Wire) -> Result<()> {
    if !g.state.borrow_mut().speech_sender.allow(g.now_ms()) {
        return Err(Error::Busy);
    }
    g.emit(bus::SPEECH_EVENT, w.encode())
}

/// The mod that draws every mod's speech: of the running mods that list a renderer level, the
/// first in bus order among those with the highest one.
pub(crate) fn host_of(exports: &[bus::ExportInfo]) -> Option<String> {
    let mut best: Option<(u32, &str)> = None;
    for e in exports
        .iter()
        .filter(|e| e.kind == bus::KIND_SPEECH_HOST && e.running && e.name == bus::SPEECH_HOST_NAME)
    {
        let level = e.help.trim().parse::<u32>().unwrap_or(0);
        if best.map_or(true, |(b, _)| level > b) {
            best = Some((level, e.module.as_str()));
        }
    }
    best.map(|(_, m)| m.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line() -> Line {
        Line {
            ped: (0x1234_5678, 7),
            text: "Hello there".into(),
            name: "Marco".into(),
            color: 0xFF8800,
            icon: Some('★'),
            size: 1.25,
            secs: 3.5,
            mode: Mode::Bubble,
            priority: Priority::High,
            sender: "mod-a".into(),
        }
    }

    #[test]
    fn wire_round_trip() {
        let l = line();
        let back = Wire::decode(&Args::decode(&Wire::Say(l.clone()).encode().encode()).unwrap(), "mod-a").unwrap();
        assert_eq!(back, Wire::Say(l));
        let c = Wire::Clear((5, 9));
        assert_eq!(Wire::decode(&c.encode(), "x"), Some(c));
        assert_eq!(Wire::decode(&Wire::ClearMod.encode(), "x"), Some(Wire::ClearMod));
    }

    #[test]
    fn wire_fits_an_event() {
        let mut l = line();
        l.text = "é".repeat(400);
        l.name = "n".repeat(100);
        let bytes = Wire::Say(l).encode().encode();
        assert!(bytes.len() <= bus::PAYLOAD_LEN, "{}", bytes.len());
        let back = Wire::decode(&Args::decode(&bytes).unwrap(), "m").unwrap();
        let Wire::Say(b) = back else { panic!() };
        assert!(b.text.len() <= TEXT_MAX && b.text.chars().all(|c| c == 'é'));
    }

    #[test]
    fn unknown_icons_are_dropped() {
        let mut l = line();
        l.icon = Some('x');
        let Some(Wire::Say(b)) = Wire::decode(&Wire::Say(l).encode(), "m") else {
            panic!()
        };
        assert_eq!(b.icon, None);
    }

    #[test]
    fn host_is_the_highest_level_then_bus_order() {
        let e = |module: &str, help: &str, running: bool| bus::ExportInfo {
            module: module.into(),
            kind: bus::KIND_SPEECH_HOST,
            name: bus::SPEECH_HOST_NAME.into(),
            help: help.into(),
            running,
        };
        assert_eq!(host_of(&[]), None);
        assert_eq!(host_of(&[e("a", "1", true), e("b", "1", true)]).as_deref(), Some("a"));
        assert_eq!(
            host_of(&[e("a", "1", true), e("b", "2", true), e("c", "2", true)]).as_deref(),
            Some("b")
        );
        assert_eq!(host_of(&[e("a", "3", false), e("b", "1", true)]).as_deref(), Some("b"));
    }

    #[test]
    fn sender_rate() {
        let mut s = Sender::default();
        let ok = (0..20).filter(|_| s.allow(5000)).count();
        assert_eq!(ok as u32, SEND_PER_SEC);
        assert!(s.allow(6000));
    }
}
