//! Settings: the `viper.toml` format and the runtime's own settings.
//!
//! Settings come from two places, applied in order: the text `viper-patch` embedded in the
//! executable, then `viper.toml` next to the game (if the loader lets the game read it). Later values
//! win.
//!
//! The format is a small TOML subset:
//!
//! ```toml
//! # comments
//! [viper]
//! log_file = true
//! model_wait_ms = 3000
//!
//! [keys]                      # hotkey per action: "F5", "Ctrl+Shift+K", or "none"
//! spawn_vehicle = "F5"
//!
//! [mod]                       # free-form, for the mod (`Mod::setting`)
//! vehicle = 0x0123456789ABCDEF
//! ```
//!
//! Values may be `"double-quoted"` (with `\"`, `\\`, `\n`, `\t` escapes), `'literal'`, or bare
//! (numbers, booleans, words). Dotted keys work anywhere, so plain `key = value` lines like
//! `keys.spawn_vehicle = F5` are the same thing; a bare key outside any section is a `[viper]`
//! setting. Arrays, inline tables and `[[tables]]` are not supported.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

/// The runtime's own section.
pub const SECTION_VIPER: &str = "viper";
/// Hotkey bindings, one per action name.
pub const SECTION_KEYS: &str = "keys";
/// Free-form settings for the mod.
pub const SECTION_MOD: &str = "mod";
/// NPC speech text, for every mod's lines ([`SpeechSettings`]).
pub const SECTION_SPEECH: &str = "speech";

/// Parsed settings: fully qualified, lower-cased keys (`section.key`) in file order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    entries: Vec<(String, String)>,
}

/// A line that could not be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// 1-based line number.
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl Config {
    /// Parses `text`, keeping every usable line and reporting the rest.
    pub fn parse(text: &str) -> (Self, Vec<Problem>) {
        let mut cfg = Self::default();
        let mut problems = Vec::new();
        let mut section = String::new();
        for (i, raw) in text.lines().enumerate() {
            let line_no = i + 1;
            let mut bad = |m: &str| {
                problems.push(Problem {
                    line: line_no,
                    message: m.to_string(),
                })
            };
            let line = raw.trim().trim_start_matches('\u{feff}');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix('[') {
                if rest.starts_with('[') {
                    bad("arrays of tables (`[[...]]`) are not supported");
                    continue;
                }
                let Some((name, after)) = rest.split_once(']') else {
                    bad("section header without `]`");
                    continue;
                };
                if !is_comment_or_empty(after) {
                    bad("unexpected text after the section header");
                    continue;
                }
                let name = name.trim();
                if !valid_key(name) {
                    bad("bad section name");
                    continue;
                }
                section = name.to_ascii_lowercase();
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                bad("expected `key = value`");
                continue;
            };
            let k = k.trim();
            if !valid_key(k) {
                bad("bad key (use letters, digits, `_`, `-` and `.`)");
                continue;
            }
            let value = match parse_value(v.trim()) {
                Ok(v) => unwrap_mangled(v),
                Err(m) => {
                    bad(m);
                    continue;
                }
            };
            let k = k.to_ascii_lowercase();
            let full = if !section.is_empty() {
                alloc::format!("{section}.{k}")
            } else if k.contains('.') {
                k
            } else {
                alloc::format!("{SECTION_VIPER}.{k}")
            };
            cfg.entries.push((full, value));
        }
        (cfg, problems)
    }

    /// Applies `other` on top of this one (its values win).
    pub fn merge(&mut self, other: Config) {
        self.entries.extend(other.entries);
    }

    /// Adds or overrides one setting (`key` fully qualified).
    pub fn set(&mut self, key: &str, value: &str) {
        self.entries.push((key.to_ascii_lowercase(), value.to_string()));
    }

    /// The last value given for a fully qualified key (`"viper.log_file"`).
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    pub fn get_bool(&self, key: &str) -> Option<Result<bool, &str>> {
        self.get(key).map(|v| parse_bool(v).ok_or(v))
    }

    pub fn get_u64(&self, key: &str) -> Option<Result<u64, &str>> {
        self.get(key).map(|v| parse_u64(v).ok_or(v))
    }

    /// `(key, value)` pairs of a section, keys without the section prefix, last value per key.
    pub fn section(&self, name: &str) -> Vec<(&str, &str)> {
        let mut out: Vec<(&str, &str)> = Vec::new();
        for (k, v) in &self.entries {
            let Some(rest) = k.strip_prefix(name).and_then(|r| r.strip_prefix('.')) else {
                continue;
            };
            match out.iter_mut().find(|(ok, _)| *ok == rest) {
                Some(e) => e.1 = v,
                None => out.push((rest, v)),
            }
        }
        out
    }

    /// Removes every value of a fully qualified key. Returns whether there was one.
    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
        self.entries.len() != before
    }

    /// The sections that have values, in first-use order (`"viper"`, `"keys"`, `"mod"`,
    /// `"mod.teleports"`, ...): a key's section is everything before its last dot.
    pub fn sections(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for (k, _) in &self.entries {
            let s = k.rsplit_once('.').map_or("", |(s, _)| s);
            if !out.contains(&s) {
                out.push(s);
            }
        }
        out
    }

    /// The keys directly in `section` (not in its sub-sections), last value each, in first-use
    /// order. [`Config::section`] also lists sub-section keys, with their dotted rest.
    pub fn keys(&self, section: &str) -> Vec<(&str, &str)> {
        self.section(section).into_iter().filter(|(k, _)| !k.contains('.')).collect()
    }

    /// The settings as a file a player can read and edit: one `[section]` per section, the last
    /// value of each key, sections in first-use order.
    pub fn to_toml(&self) -> String {
        let mut out = String::new();
        for sec in self.sections() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push('[');
            out.push_str(sec);
            out.push_str("]\n");
            for (k, v) in self.keys(sec) {
                out.push_str(k);
                out.push_str(" = ");
                quote(&mut out, v);
                out.push('\n');
            }
        }
        out
    }

    /// Sections other than the known ones, for a warning.
    pub fn unknown_sections(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for (k, _) in &self.entries {
            let s = k.split('.').next().unwrap_or("");
            if ![SECTION_VIPER, SECTION_KEYS, SECTION_MOD, SECTION_SPEECH].contains(&s) && !out.contains(&s) {
                out.push(s);
            }
        }
        out
    }

    /// The settings as text this parser reads back (for embedding).
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (k, v) in &self.entries {
            out.push_str(k);
            out.push_str(" = ");
            quote(&mut out, v);
            out.push('\n');
        }
        out
    }

    /// How many values it holds (a key given twice counts twice).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn valid_key(k: &str) -> bool {
    !k.is_empty()
        && !k.starts_with('.')
        && !k.ends_with('.')
        && !k.contains("..")
        && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

fn is_comment_or_empty(s: &str) -> bool {
    let s = s.trim();
    s.is_empty() || s.starts_with('#')
}

fn parse_value(v: &str) -> Result<String, &'static str> {
    if let Some(rest) = v.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    return if is_comment_or_empty(&rest[i + 1..]) {
                        Ok(out)
                    } else {
                        Err("unexpected text after the closing quote")
                    };
                }
                '\\' => match chars.next().map(|(_, c)| c) {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    _ => return Err("unknown escape (use \\\" \\\\ \\n \\t)"),
                },
                c => out.push(c),
            }
        }
        return Err("string without a closing `\"`");
    }
    if let Some(rest) = v.strip_prefix('\'') {
        let Some(end) = rest.find('\'') else {
            return Err("string without a closing `'`");
        };
        return if is_comment_or_empty(&rest[end + 1..]) {
            Ok(rest[..end].to_string())
        } else {
            Err("unexpected text after the closing quote")
        };
    }
    let bare = v.split('#').next().unwrap_or("").trim();
    if bare.is_empty() {
        return Err("missing value");
    }
    if bare.starts_with('[') || bare.starts_with('{') {
        return Err("arrays and inline tables are not supported");
    }
    Ok(bare.to_string())
}

/// Undoes the launcher's old settings editor (before 0.2.26-beta.9): it kept a line's quotes and
/// `# comment` as part of the value and wrote it back quoted, one more layer per save, so
/// `menu = "F9"   # Open the menu` became `"\"F9\"   # Open the menu"`, then
/// `"\\\"F9\\\"   # Open the menu"`. A value that itself starts with a quote (or an escaped quote)
/// and reads as a value is unwrapped until it doesn't.
fn unwrap_mangled(mut v: String) -> String {
    for _ in 0..16 {
        let next = if v.starts_with('"') || v.starts_with('\'') {
            parse_value(&v)
        } else if v.starts_with('\\') && v.contains("\\\"") {
            parse_value(&alloc::format!("\"{v}\""))
        } else {
            break;
        };
        match next {
            Ok(n) if n != v => v = n,
            _ => break,
        }
    }
    v
}

/// Appends `v` as a double-quoted value this parser reads back.
fn quote(out: &mut String, v: &str) {
    out.push('"');
    for c in v.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `true/false`, `yes/no`, `on/off`, `1/0`.
pub fn parse_bool(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Decimal or `0x` hex, `_` separators allowed.
pub fn parse_u64(v: &str) -> Option<u64> {
    let v = v.trim();
    let clean = |s: &str| s.chars().filter(|&c| c != '_').collect::<String>();
    match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        Some(h) if !h.is_empty() => u64::from_str_radix(&clean(h), 16).ok(),
        Some(_) => None,
        None => clean(v).parse().ok(),
    }
}

/// The runtime's own settings (`[viper]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// `false` leaves the game untouched: no actions are dispatched.
    pub enabled: bool,
    /// Write `viper.log` next to the game.
    pub log_file: bool,
    /// How long an action may keep waiting for a model to stream in before it fails.
    pub model_wait_ms: u64,
    /// Install signed VIper updates (and updates of mods from the store) before the game starts.
    /// Read by the launcher, not in the game.
    pub update: bool,
    /// Write the profiler's table to the log this often (ms); 0 = only when the mod asks.
    pub profile_ms: u64,
    /// Time every action, timer, event handler and console command in the profiler.
    pub profile_actions: bool,
    /// Holding the controller chord ([`Self::pad_menu_chord`]) opens the mod menus.
    pub pad_menu: bool,
    /// How long every chord button must stay held before the chord opens or closes a menu (ms;
    /// 0 = at once). A shorter press stays the game's.
    pub pad_menu_hold_ms: u64,
    /// The buttons that open and close the mod menus (`BTN_*` mask, two or more), written like
    /// `pad_menu_chord = "View+DPadDown"` (the default) or `"L3+R3"` ([`crate::pad::parse_chord`]).
    pub pad_menu_chord: u16,
    /// `game_language`: the language the game itself runs in (its text, subtitles and fonts), by
    /// name, English name, code or locale (`"japanese"`, `"ja"`, `"ja-JP"`); `None` (absent,
    /// empty or `"auto"`) leaves the game's own choice.
    pub game_language: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            log_file: true,
            model_wait_ms: 5000,
            update: true,
            profile_ms: 0,
            profile_actions: false,
            pad_menu: true,
            pad_menu_hold_ms: 600,
            pad_menu_chord: crate::pad::DEFAULT_MENU_CHORD,
            game_language: None,
        }
    }
}

impl Settings {
    /// Reads `[viper]`. Returns the settings and complaints about values that were ignored.
    pub fn from_config(cfg: &Config) -> (Self, Vec<String>) {
        let mut s = Self::default();
        let mut bad = Vec::new();
        for (k, v) in cfg.section(SECTION_VIPER) {
            let ok = match k {
                "enabled" => parse_bool(v).map(|b| s.enabled = b).is_some(),
                "log_file" => parse_bool(v).map(|b| s.log_file = b).is_some(),
                "model_wait_ms" => parse_u64(v).filter(|&ms| ms <= 60_000).map(|ms| s.model_wait_ms = ms).is_some(),
                "update" => parse_bool(v).map(|b| s.update = b).is_some(),
                "profile_ms" => parse_u64(v).map(|ms| s.profile_ms = ms).is_some(),
                "profile_actions" => parse_bool(v).map(|b| s.profile_actions = b).is_some(),
                "pad_menu" => parse_bool(v).map(|b| s.pad_menu = b).is_some(),
                "pad_menu_hold_ms" => parse_u64(v).filter(|&ms| ms <= 5000).map(|ms| s.pad_menu_hold_ms = ms).is_some(),
                "pad_menu_chord" => match crate::pad::parse_chord(v) {
                    Ok(mask) => {
                        s.pad_menu_chord = mask;
                        true
                    }
                    Err(e) => {
                        bad.push(alloc::format!("bad value for `viper.pad_menu_chord`: {v} ({e})"));
                        continue;
                    }
                },
                "game_language" => {
                    let l = v.trim();
                    s.game_language = (!l.is_empty() && !l.eq_ignore_ascii_case("auto")).then(|| String::from(l));
                    true
                }
                // Read by the launcher (viper.exe), not in the game: another VIctory build to run with.
                "runtime" => true,
                // The UI language (`crate::lang`), read where text is shown.
                "language" => true,
                _ => {
                    bad.push(alloc::format!("unknown setting `viper.{k}`"));
                    continue;
                }
            };
            if !ok {
                bad.push(alloc::format!("bad value for `viper.{k}`: {v}"));
            }
        }
        for sec in cfg.unknown_sections() {
            bad.push(alloc::format!("unknown section `[{sec}]` (known: [viper], [keys], [mod], [speech])"));
        }
        (s, bad)
    }
}

/// How NPC speech lines are shown ([`SpeechSettings::mode`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeechMode {
    /// Above the speaker's head while they are in sight; lines from speakers out of sight go to
    /// the subtitle line. Mods may ask for one or the other.
    Auto,
    /// Always above the head (lines from speakers out of sight aren't shown).
    Bubble,
    /// Always on the subtitle line at the bottom of the screen.
    Subtitle,
}

/// The player's settings for NPC speech text, `[speech]` in `viper.toml`:
///
/// ```toml
/// [speech]
/// enabled = true      # false: no speech text from any mod
/// mode = "auto"       # auto, bubble or subtitle
/// size = 1.0          # text size, 0.5 to 2
/// secs = 0            # 0: each line's own time; more: every line stays up at least this long
/// distance = 25       # metres: bubbles further away fade out
/// ambient = true      # false: no ambient chatter (lines mods mark as ambient)
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpeechSettings {
    pub enabled: bool,
    pub mode: SpeechMode,
    pub size: f32,
    pub secs: f32,
    pub distance: f32,
    pub ambient: bool,
}

impl Default for SpeechSettings {
    fn default() -> Self {
        Self { enabled: true, mode: SpeechMode::Auto, size: 1.0, secs: 0.0, distance: 25.0, ambient: true }
    }
}

fn parse_f32_in(v: &str, lo: f32, hi: f32) -> Option<f32> {
    let f: f32 = v.trim().parse().ok()?;
    (f.is_finite() && f >= lo && f <= hi).then_some(f)
}

impl SpeechSettings {
    /// Reads `[speech]`. Returns the settings and complaints about values that were ignored.
    pub fn from_config(cfg: &Config) -> (Self, Vec<String>) {
        let mut s = Self::default();
        let mut bad = Vec::new();
        for (k, v) in cfg.section(SECTION_SPEECH) {
            let ok = match k {
                "enabled" => parse_bool(v).map(|b| s.enabled = b).is_some(),
                "mode" => match v.trim().to_ascii_lowercase().as_str() {
                    "auto" => Some(SpeechMode::Auto),
                    "bubble" | "bubbles" => Some(SpeechMode::Bubble),
                    "subtitle" | "subtitles" => Some(SpeechMode::Subtitle),
                    _ => None,
                }
                .map(|m| s.mode = m)
                .is_some(),
                "size" => parse_f32_in(v, 0.5, 2.0).map(|f| s.size = f).is_some(),
                "secs" => parse_f32_in(v, 0.0, 30.0).map(|f| s.secs = f).is_some(),
                "distance" => parse_f32_in(v, 2.0, 100.0).map(|f| s.distance = f).is_some(),
                "ambient" => parse_bool(v).map(|b| s.ambient = b).is_some(),
                _ => {
                    bad.push(alloc::format!("unknown setting `speech.{k}`"));
                    continue;
                }
            };
            if !ok {
                bad.push(alloc::format!("bad value for `speech.{k}`: {v}"));
            }
        }
        (s, bad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_settings() {
        let (c, _) = Config::parse("[speech]\nenabled = off\nmode = Subtitle\nsize = 1.5\nsecs = 4\ndistance = 300\nvolume = 2\n");
        let (s, bad) = SpeechSettings::from_config(&c);
        assert!(!s.enabled);
        assert_eq!(s.mode, SpeechMode::Subtitle);
        assert_eq!(s.size, 1.5);
        assert_eq!(s.secs, 4.0);
        assert_eq!(s.distance, SpeechSettings::default().distance, "out of range: kept");
        assert_eq!(bad.len(), 2, "{bad:?}");
        let (_, bad) = Settings::from_config(&c);
        assert!(bad.is_empty(), "[speech] is a known section: {bad:?}");
    }

    #[test]
    fn sections_quotes_comments() {
        let text = "\u{feff}# top\nlog_file = off\n[keys]\nspawn_vehicle = \"Ctrl+F5\" # trailing\nGive_Weapons='F6'\n\n[mod]\nvehicle = 0x00AB_CDEF\nname = \"a \\\"quoted\\\" # not a comment\"\n";
        let (c, p) = Config::parse(text);
        assert!(p.is_empty(), "{p:?}");
        assert_eq!(c.get("viper.log_file"), Some("off"));
        assert_eq!(c.get("keys.spawn_vehicle"), Some("Ctrl+F5"));
        assert_eq!(c.get("keys.give_weapons"), Some("F6"));
        assert_eq!(c.get_u64("mod.vehicle"), Some(Ok(0xABCDEF)));
        assert_eq!(c.get("mod.name"), Some("a \"quoted\" # not a comment"));
        assert_eq!(c.section("keys"), vec![("spawn_vehicle", "Ctrl+F5"), ("give_weapons", "F6")]);
    }

    #[test]
    fn flat_dotted_keys_are_the_same() {
        let (a, _) = Config::parse("[keys]\nclear_wanted = F7\n");
        let (b, _) = Config::parse("keys.clear_wanted = F7\n");
        assert_eq!(a, b);
    }

    #[test]
    fn later_values_win() {
        let (mut a, _) = Config::parse("[keys]\nx = F1\n[viper]\nmodel_wait_ms = 100");
        let (b, _) = Config::parse("keys.x = F2");
        a.merge(b);
        assert_eq!(a.get("keys.x"), Some("F2"));
        assert_eq!(a.section("keys"), vec![("x", "F2")]);
        assert_eq!(a.get("viper.model_wait_ms"), Some("100"));
    }

    #[test]
    fn problems_are_reported_with_lines() {
        let (c, p) = Config::parse("ok = 1\nnot a setting\n[broken\nx = \"open\n[[t]]\ny = [1, 2]\nbad key = 1\nz =\n");
        assert_eq!(c.get("viper.ok"), Some("1"));
        assert_eq!(p.iter().map(|p| p.line).collect::<Vec<_>>(), vec![2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn unwraps_values_the_old_settings_editor_mangled() {
        // The exact lines players' launchers wrote (install funnel, 2026-12-12), one per save.
        for line in [
            r#"menu = "\"Ctrl+Shift+F8\"   # Open or close the menu""#,
            r#"menu = "\\\"Ctrl+Shift+F8\\\"   # Open or close the menu""#,
            r#"menu = "\\\\\\\"Ctrl+Shift+F8\\\\\\\"   # Open or close the menu""#,
            r#"menu = "Ctrl+Shift+F8"   # Open or close the menu"#,
        ] {
            let (c, p) = Config::parse(&alloc::format!("[keys]\n{line}\n"));
            assert!(p.is_empty(), "{line}");
            assert_eq!(c.get("keys.menu"), Some("Ctrl+Shift+F8"), "{line}");
        }
        // Real values that merely contain quotes or backslashes are kept.
        let (c, _) = Config::parse("[mod]\na = \"say \\\"hi\\\"\"\nb = \"\\\\\\\\srv\"\n");
        assert_eq!(c.get("mod.a"), Some("say \"hi\""));
        assert_eq!(c.get("mod.b"), Some("\\\\srv"));
    }

    #[test]
    fn round_trips_through_text() {
        let (c, _) = Config::parse("[mod]\nmsg = \"tab\\there \\\\ \\\"q\\\"\"\n[keys]\na = Ctrl+F5\n");
        let (d, p) = Config::parse(&c.to_text());
        assert!(p.is_empty());
        assert_eq!(c, d);
    }

    #[test]
    fn sections_keys_and_write_back() {
        let (mut c, _) = Config::parse("[mod]\nspeed = 2\n[mod.teleports]\nhome = \"1,2,3\"\nbeach = \"4,5,6\"\n[keys]\nx = F1\n");
        assert_eq!(c.sections(), vec!["mod", "mod.teleports", "keys"]);
        assert_eq!(c.keys("mod"), vec![("speed", "2")]);
        assert_eq!(c.section("mod").len(), 3, "section() includes sub-sections");
        assert_eq!(c.keys("mod.teleports"), vec![("home", "1,2,3"), ("beach", "4,5,6")]);
        c.set("mod.teleports.home", "7,8,9");
        assert!(c.remove("mod.teleports.beach"));
        assert!(!c.remove("mod.teleports.beach"));
        let text = c.to_toml();
        assert!(text.starts_with("[mod]\nspeed = \"2\"\n\n[mod.teleports]\nhome = \"7,8,9\"\n"), "{text}");
        let (d, p) = Config::parse(&text);
        assert!(p.is_empty(), "{p:?}");
        assert_eq!(d.get("mod.teleports.home"), Some("7,8,9"));
        assert_eq!(d.get("mod.teleports.beach"), None);
        assert_eq!(d.get("keys.x"), Some("F1"));
    }

    #[test]
    fn numbers_and_bools() {
        assert_eq!(parse_u64("0x10"), Some(16));
        assert_eq!(parse_u64("1_000"), Some(1000));
        assert_eq!(parse_u64("0x"), None);
        assert_eq!(parse_u64("-1"), None);
        assert_eq!(parse_bool("Yes"), Some(true));
        assert_eq!(parse_bool("nah"), None);
    }

    #[test]
    fn runtime_settings() {
        let (c, _) = Config::parse("[viper]\nenabled = false\nmodel_wait_ms = 250\nlog_fle = 1\n[cheats]\nx = 1\n");
        let (s, bad) = Settings::from_config(&c);
        assert_eq!(
            s,
            Settings {
                enabled: false,
                log_file: true,
                model_wait_ms: 250,
                update: true,
                profile_ms: 0,
                profile_actions: false,
                pad_menu: true,
                pad_menu_hold_ms: 600,
                pad_menu_chord: crate::pad::DEFAULT_MENU_CHORD,
                game_language: None,
            }
        );
        let (c, _) = Config::parse("[viper]\npad_menu_chord = \"L3+R3\"\n");
        let (s3, bad3) = Settings::from_config(&c);
        assert_eq!((s3.pad_menu_chord, bad3.len()), (crate::pad::BTN_LEFT_THUMB | crate::pad::BTN_RIGHT_THUMB, 0));
        let (c, _) = Config::parse("pad_menu_chord = LB+RB+DPadUp\n");
        assert_eq!(Settings::from_config(&c).0.pad_menu_chord, crate::pad::BTN_LB | crate::pad::BTN_RB | crate::pad::BTN_DPAD_UP);
        let (c, _) = Config::parse("[viper]\npad_menu_chord = \"L3\"\n");
        let (s4, bad4) = Settings::from_config(&c);
        assert_eq!((s4.pad_menu_chord, bad4.len()), (crate::pad::DEFAULT_MENU_CHORD, 1), "one button is refused: {bad4:?}");
        let (c, _) = Config::parse("[viper]\npad_menu_hold_ms = 900\n");
        assert_eq!(Settings::from_config(&c).0.pad_menu_hold_ms, 900);
        let (c, _) = Config::parse("[viper]\npad_menu_hold_ms = 60000\n");
        let (s2, bad2) = Settings::from_config(&c);
        assert_eq!((s2.pad_menu_hold_ms, bad2.len()), (600, 1), "over 5 s is refused");
        assert_eq!(bad.len(), 2, "{bad:?}");
        let (c, _) = Config::parse("[viper]\ngame_language = \" ja-JP \"\n");
        assert_eq!(Settings::from_config(&c).0.game_language.as_deref(), Some("ja-JP"));
        let (c, _) = Config::parse("[viper]\ngame_language = \"auto\"\n");
        assert_eq!(Settings::from_config(&c).0.game_language, None);
        let (c, _) = Config::parse("model_wait_ms = 999999");
        let (s, bad) = Settings::from_config(&c);
        assert_eq!(s.model_wait_ms, Settings::default().model_wait_ms);
        assert_eq!(bad.len(), 1);
    }
}
