//! Settings a mod writes back, a key-value store that persists, and the mod's own files.
//!
//! Every mod has its own folder next to the game, `mods\<package name>\` (the `name` in the mod's
//! `Cargo.toml`), created the first time something is written there:
//!
//! * `settings.toml`: settings the mod saved ([`Game::settings`]). Read when the game starts, on top
//!   of the embedded settings and `viper.toml`, so a saved value wins (and a player can edit it).
//! * `store.txt`: the mod's key-value store ([`Game::store`]), saved about a second after a change.
//! * anything else the mod ships or writes ([`Game::read_mod_file`], [`Game::write_mod_file`],
//!   [`Game::mod_files`]).
//!
//! Paths given to these calls are relative to that folder: `a.txt` or `data/a.txt`; `..`, drive
//! letters and absolute paths are refused. Files go through the game's own file imports.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use viper_rt::config::{self, Config, SECTION_KEYS, SECTION_MOD};
use viper_rt::math::Vec3;

use crate::{Error, Game, Result};

/// The settings file in the mod's folder.
pub const SETTINGS_FILE: &str = "settings.toml";
/// The store file in the mod's folder.
pub const STORE_FILE: &str = "store.txt";
const STORE_HEADER: &str = "# VIper store 1";
/// A changed store is saved this long after the last change.
pub const STORE_SAVE_DELAY_MS: u64 = 1000;
/// The largest file [`Game::read_mod_file`] reads.
pub const MAX_FILE: usize = 16 << 20;

/// What the runtime keeps for the storage calls. Lives in the runtime's `State`.
#[derive(Default)]
pub(crate) struct Storage {
    /// The package name: the folder under `mods\`.
    pub(crate) package: String,
    /// Every setting the mod sees (embedded, `viper.toml`, then the saved file, then changes).
    pub(crate) merged: Config,
    /// What the saved file holds: the values the mod set (and the player wrote there).
    pub(crate) saved: Config,
    store: Option<StoreData>,
    /// When the store last changed while unsaved.
    store_dirty_at: Option<u64>,
}

impl Storage {
    pub(crate) fn new(package: &str, merged: Config, saved: Config) -> Self {
        Self {
            package: package.to_string(),
            merged,
            saved,
            store: None,
            store_dirty_at: None,
        }
    }

    /// Saves a changed store once it has been quiet for [`STORE_SAVE_DELAY_MS`].
    pub(crate) fn service(&mut self, now: u64) {
        if self.store_dirty_at.is_some_and(|t| now.saturating_sub(t) >= STORE_SAVE_DELAY_MS) {
            if let Err(e) = self.save_store() {
                crate::log!("store: {e}");
            }
            self.store_dirty_at = None;
        }
    }

    fn store(&mut self) -> &mut StoreData {
        if self.store.is_none() {
            let text = read(&self.package, STORE_FILE).map(|b| String::from_utf8_lossy(&b).into_owned());
            let (data, bad) = StoreData::parse(text.as_deref().unwrap_or(""));
            if bad > 0 {
                crate::log!("store: {bad} unreadable line(s) in {STORE_FILE} ignored");
            }
            self.store = Some(data);
        }
        self.store.as_mut().unwrap_or_else(|| unreachable!())
    }

    fn save_store(&mut self) -> Result<()> {
        let text = self.store().to_text();
        write(&self.package, STORE_FILE, text.as_bytes())
    }
}

// --- Paths -----------------------------------------------------------------------------------------

/// Checks a path relative to the mod's folder and returns it with `\` separators.
pub(crate) fn clean_path(rel: &str) -> Result<String> {
    let bad = Error::InvalidArgument("a path inside the mod's folder (no `..`, drive or leading slash)");
    if rel.is_empty() || rel.len() > 200 || rel.starts_with(['/', '\\']) {
        return Err(bad);
    }
    let mut out = String::new();
    for part in rel.split(['/', '\\']) {
        let forbidden = |c: char| c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|');
        if part.is_empty() || part == "." || part == ".." || part.chars().any(forbidden) || part.ends_with(['.', ' ']) {
            return Err(bad);
        }
        if !out.is_empty() {
            out.push('\\');
        }
        out.push_str(part);
    }
    Ok(out)
}

/// `mods\<package>\<rel>` next to the game.
#[cfg(not(test))]
fn full_path(package: &str, rel: &str) -> viper_rt::sys::WidePath {
    let dir = viper_rt::sys::exe_dir();
    viper_rt::sys::WidePath::join(&[&dir], &alloc::format!("mods\\{package}\\{rel}"))
}

#[cfg(not(test))]
fn read(package: &str, rel: &str) -> Option<Vec<u8>> {
    viper_rt::sys::read_file(&full_path(package, rel), MAX_FILE)
}

#[cfg(test)]
fn read(_: &str, _: &str) -> Option<Vec<u8>> {
    None
}

/// Writes a file in the mod's folder, creating the folder (and sub-folders) first.
#[cfg(not(test))]
fn write(package: &str, rel: &str, data: &[u8]) -> Result<()> {
    use viper_rt::sys;
    let dir = sys::exe_dir();
    let mut sub = alloc::format!("mods\\{package}");
    if !sys::create_dir(&sys::WidePath::join(&[&dir], &sub)) {
        return Err(Error::Io("can't create the mod's folder"));
    }
    if let Some((folders, _)) = rel.rsplit_once('\\') {
        for f in folders.split('\\') {
            sub.push('\\');
            sub.push_str(f);
            if !sys::create_dir(&sys::WidePath::join(&[&dir], &sub)) {
                return Err(Error::Io("can't create a folder in the mod's folder"));
            }
        }
    }
    if sys::write_file_atomic(&full_path(package, rel), data) {
        Ok(())
    } else {
        Err(Error::Io("can't write the file"))
    }
}

#[cfg(not(test))]
fn delete(package: &str, rel: &str) -> bool {
    viper_rt::sys::delete_file(&full_path(package, rel))
}

#[cfg(not(test))]
fn list(package: &str, rel: &str) -> Vec<viper_rt::sys::DirEntry> {
    viper_rt::sys::list_dir(&full_path(package, rel)).unwrap_or_default()
}

// Host tests have no game to reach files through.
#[cfg(test)]
fn write(_: &str, _: &str, _: &[u8]) -> Result<()> {
    Err(Error::Io("no files in host tests"))
}
#[cfg(test)]
fn delete(_: &str, _: &str) -> bool {
    false
}
#[cfg(test)]
fn list(_: &str, _: &str) -> Vec<viper_rt::sys::DirEntry> {
    Vec::new()
}

// --- The store's file format ------------------------------------------------------------------------

/// The store: keys in insertion order. Its file is a header line, then `key<TAB>value` lines with
/// `\\`, `\t`, `\n` and `\r` escaped in both.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct StoreData {
    entries: Vec<(String, String)>,
}

fn escape(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
}

fn unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        out.push(match it.next()? {
            '\\' => '\\',
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            _ => return None,
        });
    }
    Some(out)
}

impl StoreData {
    /// Parses a store file; returns the data and how many lines were unreadable.
    pub(crate) fn parse(text: &str) -> (Self, usize) {
        let mut d = Self::default();
        let mut bad = 0;
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match line.split_once('\t').and_then(|(k, v)| Some((unescape(k)?, unescape(v)?))) {
                Some((k, v)) if !k.is_empty() => d.set(&k, &v),
                _ => bad += 1,
            }
        }
        (d, bad)
    }

    pub(crate) fn to_text(&self) -> String {
        let mut out = String::from(STORE_HEADER);
        out.push('\n');
        for (k, v) in &self.entries {
            escape(&mut out, k);
            out.push('\t');
            escape(&mut out, v);
            out.push('\n');
        }
        out
    }

    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub(crate) fn set(&mut self, key: &str, value: &str) {
        match self.entries.iter_mut().find(|(k, _)| k == key) {
            Some(e) => e.1 = value.to_string(),
            None => self.entries.push((key.to_string(), value.to_string())),
        }
    }

    pub(crate) fn remove(&mut self, key: &str) -> bool {
        let n = self.entries.len();
        self.entries.retain(|(k, _)| k != key);
        n != self.entries.len()
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(k, _)| k.as_str())
    }
}

/// `x,y,z` as the store and settings keep a position.
pub fn format_vec3(v: Vec3) -> String {
    alloc::format!("{},{},{}", v.x, v.y, v.z)
}

/// Reads `x,y,z` (spaces allowed).
pub fn parse_vec3(s: &str) -> Option<Vec3> {
    let mut it = s.split(',').map(|p| p.trim().parse::<f32>().ok());
    let v = Vec3::new(it.next()??, it.next()??, it.next()??);
    (it.next().is_none() && v.x.is_finite() && v.y.is_finite() && v.z.is_finite()).then_some(v)
}

// --- Settings -------------------------------------------------------------------------------------

/// The mod's settings: the `[mod]` section of its config and its sub-sections (`[mod.ui]` is the
/// section `"ui"`), readable and writable while the game runs. Get one with [`Game::settings`].
///
/// Keys are relative to `[mod]`: `"speed"` is `mod.speed`, `"ui.color"` is `color` in `[mod.ui]`.
/// Keys are case-insensitive (letters, digits, `_`, `-`; dots separate sections). [`set`] changes
/// the value at once; [`save`](Settings::save) writes every value the mod set to
/// `mods\<package>\settings.toml`, which is read on the next start on top of the other settings.
///
/// [`set`]: Settings::set
pub struct Settings<'g> {
    g: &'g Game<'g>,
}

fn mod_key(key: &str) -> Result<String> {
    let ok = !key.is_empty()
        && key.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
    if ok {
        Ok(alloc::format!("{SECTION_MOD}.{}", key.to_ascii_lowercase()))
    } else {
        Err(Error::InvalidArgument("a setting key (letters, digits, `_`, `-`, dots between sections)"))
    }
}

impl Settings<'_> {
    /// A setting's value.
    pub fn get(&self, key: &str) -> Option<String> {
        let k = mod_key(key).ok()?;
        self.g.state.borrow().storage.merged.get(&k).map(String::from)
    }

    /// A setting as a number (decimal or `0x` hex); `None` if missing or not a number.
    pub fn get_u64(&self, key: &str) -> Option<u64> {
        config::parse_u64(&self.get(key)?)
    }

    /// A setting as a signed number.
    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key)?.trim().parse().ok()
    }

    /// A setting as a decimal number.
    pub fn get_f32(&self, key: &str) -> Option<f32> {
        self.get(key)?.trim().parse().ok().filter(|f: &f32| f.is_finite())
    }

    /// A setting as `true/false` (also `yes/no`, `on/off`, `1/0`).
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        config::parse_bool(&self.get(key)?)
    }

    /// A setting as a position (`x,y,z`).
    pub fn get_vec3(&self, key: &str) -> Option<Vec3> {
        parse_vec3(&self.get(key)?)
    }

    /// Sets a value (kept in memory until [`save`](Settings::save)).
    pub fn set(&self, key: &str, value: impl core::fmt::Display) -> Result<()> {
        let k = mod_key(key)?;
        let v = value.to_string();
        let mut s = self.g.state.borrow_mut();
        s.storage.saved.remove(&k);
        s.storage.saved.set(&k, &v);
        s.storage.merged.set(&k, &v);
        Ok(())
    }

    /// Sets a position (`x,y,z`).
    pub fn set_vec3(&self, key: &str, v: Vec3) -> Result<()> {
        self.set(key, format_vec3(v))
    }

    /// Removes a value the mod set (the embedded or `viper.toml` value, if any, shows again).
    /// Returns whether it had set one.
    pub fn remove(&self, key: &str) -> Result<bool> {
        let k = mod_key(key)?;
        let mut s = self.g.state.borrow_mut();
        let had = s.storage.saved.remove(&k);
        if had {
            // Rebuild what is seen: everything else, then what is still saved.
            let saved = s.storage.saved.clone();
            s.storage.merged.remove(&k);
            s.storage.merged.merge(saved);
        }
        Ok(had)
    }

    /// The keys directly in a section (`""` for `[mod]` itself) with their values.
    pub fn keys(&self, section: &str) -> Vec<(String, String)> {
        let name = if section.is_empty() { SECTION_MOD.to_string() } else { alloc::format!("{SECTION_MOD}.{}", section.to_ascii_lowercase()) };
        let s = self.g.state.borrow();
        s.storage.merged.keys(&name).into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// The sub-sections of `[mod]` that have values (`"ui"` for `[mod.ui]`).
    pub fn sections(&self) -> Vec<String> {
        let s = self.g.state.borrow();
        s.storage
            .merged
            .sections()
            .into_iter()
            .filter_map(|sec| sec.strip_prefix(SECTION_MOD).and_then(|r| r.strip_prefix('.')))
            .map(String::from)
            .collect()
    }

    /// Writes the values the mod set to `mods\<package>\settings.toml`.
    pub fn save(&self) -> Result<()> {
        let (package, text) = {
            let s = self.g.state.borrow();
            (s.storage.package.clone(), s.storage.saved.to_toml())
        };
        let header = "# Saved by the mod; read on the next start on top of the other settings. Edit freely.\n";
        write(&package, SETTINGS_FILE, alloc::format!("{header}{text}").as_bytes())
    }
}

/// Reads the saved settings file of `package` for the runtime (keeps `[mod...]` and `[keys]`).
/// Returns the settings and complaints.
pub(crate) fn load_saved(package: &str) -> (Config, Vec<String>) {
    let Some(bytes) = read(package, SETTINGS_FILE) else { return (Config::default(), Vec::new()) };
    let (c, p) = Config::parse(&String::from_utf8_lossy(&bytes));
    let mut bad: Vec<String> = p.iter().map(|p| alloc::format!("{SETTINGS_FILE} {p}")).collect();
    let mut kept = Config::default();
    for sec in c.sections() {
        let ours = sec == SECTION_KEYS || sec == SECTION_MOD || sec.starts_with("mod.");
        if !ours {
            bad.push(alloc::format!("{SETTINGS_FILE}: section `[{sec}]` ignored (only [mod...] and [keys] are read there)"));
            continue;
        }
        for (k, v) in c.keys(sec) {
            kept.set(&alloc::format!("{sec}.{k}"), v);
        }
    }
    (kept, bad)
}

// --- The store ------------------------------------------------------------------------------------

/// The mod's persistent key-value store, `mods\<package>\store.txt`. Get it with [`Game::store`].
///
/// Keys and values are any text (keys are case-sensitive, kept in the order first set). Changes are
/// saved about a second after the last one, or at once with [`save`](Store::save).
pub struct Store<'g> {
    g: &'g Game<'g>,
}

impl Store<'_> {
    fn with<R>(&self, f: impl FnOnce(&mut StoreData) -> R) -> R {
        let mut s = self.g.state.borrow_mut();
        f(s.storage.store())
    }

    fn changed(&self) {
        self.g.state.borrow_mut().storage.store_dirty_at = Some(self.g.now);
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.with(|d| d.get(key).map(String::from))
    }
    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key)?.trim().parse().ok()
    }
    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.get(key)?.trim().parse().ok().filter(|f: &f64| f.is_finite())
    }
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        config::parse_bool(&self.get(key)?)
    }
    pub fn get_vec3(&self, key: &str) -> Option<Vec3> {
        parse_vec3(&self.get(key)?)
    }

    /// Sets a value. An empty key is refused.
    pub fn set(&self, key: &str, value: impl core::fmt::Display) -> Result<()> {
        if key.is_empty() {
            return Err(Error::InvalidArgument("an empty store key"));
        }
        let v = value.to_string();
        self.with(|d| d.set(key, &v));
        self.changed();
        Ok(())
    }
    pub fn set_vec3(&self, key: &str, v: Vec3) -> Result<()> {
        self.set(key, format_vec3(v))
    }

    /// Removes a key; returns whether it was there.
    pub fn remove(&self, key: &str) -> bool {
        let had = self.with(|d| d.remove(key));
        if had {
            self.changed();
        }
        had
    }

    /// Every key, in the order first set.
    pub fn keys(&self) -> Vec<String> {
        self.with(|d| d.keys().map(String::from).collect())
    }

    /// The keys starting with `prefix` (e.g. `"teleport."`), with that prefix removed, and values.
    pub fn with_prefix(&self, prefix: &str) -> Vec<(String, String)> {
        self.with(|d| {
            d.entries
                .iter()
                .filter_map(|(k, v)| Some((k.strip_prefix(prefix)?.to_string(), v.clone())))
                .collect()
        })
    }

    /// Writes the store now.
    pub fn save(&self) -> Result<()> {
        let r = self.g.state.borrow_mut().storage.save_store();
        if r.is_ok() {
            self.g.state.borrow_mut().storage.store_dirty_at = None;
        }
        r
    }
}

// --- On Game ---------------------------------------------------------------------------------------

impl<'r> Game<'r> {
    /// The mod's settings, writable (see [`Settings`]).
    pub fn settings(&self) -> Settings<'_> {
        Settings { g: self }
    }

    /// The mod's persistent key-value store (see [`Store`]).
    pub fn store(&self) -> Store<'_> {
        Store { g: self }
    }

    /// Reads a whole file from the mod's folder (`mods\<package>\<path>`, at most 16 MiB).
    pub fn read_mod_file(&self, path: &str) -> Result<Vec<u8>> {
        let rel = clean_path(path)?;
        let package = self.state.borrow().storage.package.clone();
        read(&package, &rel).ok_or(Error::NotFound)
    }

    /// Reads a text file from the mod's folder (invalid UTF-8 is replaced).
    pub fn read_mod_text(&self, path: &str) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.read_mod_file(path)?).into_owned())
    }

    /// Writes (or replaces) a file in the mod's folder, creating folders as needed. A reader sees
    /// the old or the new contents, never half of one.
    pub fn write_mod_file(&self, path: &str, data: &[u8]) -> Result<()> {
        let rel = clean_path(path)?;
        let package = self.state.borrow().storage.package.clone();
        write(&package, &rel, data)
    }

    /// Deletes a file from the mod's folder. Returns whether it is gone.
    pub fn delete_mod_file(&self, path: &str) -> Result<bool> {
        let rel = clean_path(path)?;
        let package = self.state.borrow().storage.package.clone();
        Ok(delete(&package, &rel))
    }

    /// The files and folders in a folder of the mod's folder (`""` for the folder itself). Empty if
    /// the folder doesn't exist.
    pub fn mod_files(&self, dir: &str) -> Result<Vec<viper_rt::sys::DirEntry>> {
        let rel = if dir.is_empty() { String::new() } else { clean_path(dir)? };
        let package = self.state.borrow().storage.package.clone();
        Ok(list(&package, &rel))
    }

    /// Reads a text file from another mod's folder (`mods\<package>\<path>`), read only: for a mod
    /// that uses what another one saved (e.g. its presets). `package` is that mod's package name
    /// (one folder name, as in its `Cargo.toml`).
    pub fn read_other_mod_text(&self, package: &str, path: &str) -> Result<String> {
        let package = other_package(package)?;
        let rel = clean_path(path)?;
        read(&package, &rel).map(|b| String::from_utf8_lossy(&b).into_owned()).ok_or(Error::NotFound)
    }

    /// The files and folders in a folder of another mod's folder (`""` for the folder itself), read
    /// only. Empty if it doesn't exist.
    pub fn other_mod_files(&self, package: &str, dir: &str) -> Result<Vec<viper_rt::sys::DirEntry>> {
        let package = other_package(package)?;
        let rel = if dir.is_empty() { String::new() } else { clean_path(dir)? };
        Ok(list(&package, &rel))
    }
}

/// Another mod's package name: one plain folder name.
fn other_package(package: &str) -> Result<String> {
    let p = clean_path(package)?;
    if p.contains('\\') {
        return Err(Error::InvalidArgument("a mod's package name (one folder name)"));
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_in_the_folder() {
        assert_eq!(clean_path("a.txt").unwrap(), "a.txt");
        assert_eq!(clean_path("data/sub\\b.bin").unwrap(), "data\\sub\\b.bin");
        for bad in ["", "/a", "\\a", "../a", "a/../b", "c:/x", "a//b", "a/./b", "x?", "trail.", "nul\0"] {
            assert!(clean_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn store_round_trips() {
        let mut d = StoreData::default();
        d.set("teleport.home", "1.5,2,3");
        d.set("note", "tab\there\nnew \\ line");
        d.set("teleport.home", "4,5,6");
        let text = d.to_text();
        assert!(text.starts_with(STORE_HEADER));
        let (e, bad) = StoreData::parse(&text);
        assert_eq!(bad, 0);
        assert_eq!(d, e);
        assert_eq!(e.get("teleport.home"), Some("4,5,6"));
        assert_eq!(e.keys().collect::<Vec<_>>(), vec!["teleport.home", "note"]);
        let (f, bad) = StoreData::parse("# x\nno tab here\nk\tbad \\q escape\nok\tv\r\n");
        assert_eq!(bad, 2);
        assert_eq!(f.get("ok"), Some("v"));
    }

    #[test]
    fn positions() {
        let v = Vec3::new(1.5, -2.0, 30.25);
        assert_eq!(parse_vec3(&format_vec3(v)), Some(v));
        assert_eq!(parse_vec3(" 1 , 2 , 3 "), Some(Vec3::new(1.0, 2.0, 3.0)));
        assert_eq!(parse_vec3("1,2"), None);
        assert_eq!(parse_vec3("1,2,3,4"), None);
        assert_eq!(parse_vec3("1,nan,3"), None);
    }

    #[test]
    fn setting_keys() {
        assert_eq!(mod_key("Speed").unwrap(), "mod.speed");
        assert_eq!(mod_key("ui.color").unwrap(), "mod.ui.color");
        assert!(mod_key("").is_err());
        assert!(mod_key("a..b").is_err());
        assert!(mod_key("a b").is_err());
    }
}
