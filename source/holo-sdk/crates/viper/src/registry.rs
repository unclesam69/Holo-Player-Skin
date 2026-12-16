//! What a mod registers: named actions with default hotkeys.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use viper_rt::config::{self, Config, SECTION_KEYS, SECTION_MOD};
use viper_rt::keys::{parse_bindings, Binding, Chord, Hotkeys};

use crate::menu::MenuHandler;
use crate::{Game, Result};

pub(crate) type ActionFn = Box<dyn FnMut(&Game<'_>) -> Result<()>>;

pub(crate) struct Action {
    pub(crate) name: String,
    pub(crate) default: Vec<Chord>,
    pub(crate) run: ActionFn,
}

/// What a mod says about itself: shown in the log when it starts, readable with
/// [`Game::mod_info`](crate::Game::mod_info). Name and version come from the mod's `Cargo.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModInfo {
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    /// Where players get help or updates.
    pub url: String,
}

pub(crate) type StartFn = Box<dyn FnMut(&Game<'_>) -> Result<()>>;

/// The registration handle `viper::register!` passes to the mod.
pub struct Mod {
    pub(crate) info: ModInfo,
    /// Run once, when the player is first in the game.
    pub(crate) on_start: Vec<StartFn>,
    /// Run when this copy of the mod is stopped for a rebuilt one (hot reload).
    pub(crate) on_unload: Vec<StartFn>,
    pub(crate) actions: Vec<Action>,
    /// The mod's menus: the index of each one's open/close action, and its handler.
    pub(crate) menus: Vec<(usize, Box<dyn MenuHandler>)>,
    config: Config,
    pub(crate) problems: Vec<String>,
    pub(crate) handlers: crate::events::Handlers,
    pub(crate) exports: Vec<crate::events::Export>,
    pub(crate) zones: Vec<(String, crate::events::Zone)>,
    /// Context button prompts: `(action index, prompt)`.
    pub(crate) prompts: Vec<(usize, crate::button_prompt::ButtonPrompt)>,
}

impl Mod {
    pub(crate) fn new(config: Config) -> Self {
        Self {
            info: ModInfo::default(),
            on_start: Vec::new(),
            on_unload: Vec::new(),
            actions: Vec::new(),
            menus: Vec::new(),
            config,
            problems: Vec::new(),
            handlers: Default::default(),
            exports: Vec::new(),
            zones: Vec::new(),
            prompts: Vec::new(),
        }
    }

    /// Registers an action, run inside the hook when its hotkey is pressed.
    ///
    /// `name` identifies the action in the log and in the config file, where `[keys] name = "..."`
    /// rebinds it (or `"none"` unbinds it). Use lower-case letters, digits and `_`. `key` is the
    /// default binding: [`Key::None`](crate::Key::None) (recommended for simple/optional actions),
    /// a [`Key`](crate::Key), a [`Chord`] such as `Chord::new(Key::F5).ctrl()`, or multiple keys
    /// such as `[Key::F4, Key::M]`.
    ///
    /// An action returning an error has it logged; [`Error::ModelStreaming`](crate::Error) makes
    /// VIper run the action again shortly.
    pub fn action<F>(&mut self, name: &str, key: impl Into<Binding>, run: F) -> &mut Self
    where
        F: FnMut(&Game<'_>) -> Result<()> + 'static,
    {
        self.add(name, key.into().into_chords(), Box::new(run))
    }

    /// Registers the mod's menu under the standardized `"menu"` action with **no** hardcoded
    /// default hotkey.
    ///
    /// This is the recommended API for mod menus: do not hardcode an `F#` key in your mod.
    /// The VIper Launcher automatically assigns the next free `F5`–`F12` key in the mod's config
    /// and lets players view or rebind every mod's menu button in the **Key Bindings** tab
    /// (`F4` / `M` is reserved for the Default Mod trainer).
    pub fn mod_menu(&mut self, handler: impl MenuHandler + 'static) -> &mut Self {
        let name = match self.menus.len() {
            0 => "menu".to_string(),
            n => alloc::format!("menu_{}", n + 1),
        };
        self.named_menu(&name, Binding::unbound(), handler)
    }

    /// Registers the mod's menu, opened and closed with `key` (rebindable as `[keys] menu = "..."`).
    /// While it is open, the player's key presses go to the menu (arrows or numpad to move, Enter
    /// to select, Backspace or Escape to go back, letters and digits to search) and no hotkey
    /// action runs. A controller works too, with nothing to add: L3 + R3 opens it (through the
    /// "VIper Mods" list when several mods have menus), the D-pad or left stick moves, A selects,
    /// B goes back, LB / RB page (see `pad_menu`). A mod (or a bundle of mods) may register several menus: the first one's action
    /// is `menu`, later ones are `menu_2`, `menu_3`, ... (or name them with [`Mod::named_menu`]).
    /// One menu is open at a time.
    ///
    /// For new mods, prefer [`Mod::mod_menu`] so the launcher assigns a non-conflicting `F#` key
    /// automatically in **Key Bindings**.
    pub fn menu(&mut self, key: impl Into<Binding>, handler: impl MenuHandler + 'static) -> &mut Self {
        let name = match self.menus.len() {
            0 => "menu".to_string(),
            n => alloc::format!("menu_{}", n + 1),
        };
        self.named_menu(&name, key, handler)
    }

    /// Registers a menu whose open/close action is called `name` (rebindable as
    /// `[keys] <name> = "..."`); otherwise as [`Mod::menu`].
    pub fn named_menu(&mut self, name: &str, key: impl Into<Binding>, handler: impl MenuHandler + 'static) -> &mut Self {
        let before = self.actions.len();
        self.add(name, key.into().into_chords(), Box::new(|_| Ok(())));
        if self.actions.len() > before {
            self.menus.push((before, Box::new(handler)));
        }
        self
    }

    /// Registers a context button prompt ([`crate::button_prompt`]): an action that runs when the
    /// player presses the prompt's controller button or keyboard key while the mod shows the prompt
    /// with [`Game::offer_prompt`](crate::Game::offer_prompt), and never otherwise. The keyboard key
    /// is rebindable like any action's (`[keys] <name> = "..."`; `"none"` leaves only the button).
    pub fn button_prompt<F>(&mut self, prompt: crate::button_prompt::ButtonPrompt, run: F) -> &mut Self
    where
        F: FnMut(&Game<'_>) -> Result<()> + 'static,
    {
        let before = self.actions.len();
        self.add(&prompt.name.clone(), alloc::vec![Chord::new(prompt.key)], Box::new(run));
        if self.actions.len() > before {
            self.prompts.push((before, prompt));
        }
        self
    }

    /// Registers an action with no default hotkey; bind it in the config file or Key Bindings.
    pub fn unbound_action<F>(&mut self, name: &str, run: F) -> &mut Self
    where
        F: FnMut(&Game<'_>) -> Result<()> + 'static,
    {
        self.add(name, Vec::new(), Box::new(run))
    }

    fn add(&mut self, name: &str, default: Vec<Chord>, run: ActionFn) -> &mut Self {
        let valid = !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !valid {
            self.problems.push(alloc::format!(
                "action name `{name}` is not lower-case letters, digits and `_`; not registered"
            ));
        } else if self.actions.iter().any(|a| a.name == name) {
            self.problems
                .push(alloc::format!("action `{name}` registered twice; keeping the first"));
        } else {
            self.actions.push(Action {
                name: name.to_string(),
                default,
                run,
            });
        }
        self
    }

    /// The mod's author, for the log and [`ModInfo`].
    pub fn author(&mut self, author: &str) -> &mut Self {
        self.info.author = author.to_string();
        self
    }

    /// A one-line description of the mod.
    pub fn description(&mut self, text: &str) -> &mut Self {
        self.info.description = text.to_string();
        self
    }

    /// Where players get help or updates.
    pub fn url(&mut self, url: &str) -> &mut Self {
        self.info.url = url.to_string();
        self
    }

    /// Runs `f` once, on the first hook call where the player is in the game (after loading). Use
    /// it to set things up or start timers ([`Game::every`](crate::Game::every)). A mod linked into
    /// the game lives as long as the game process; one loaded with hot reload is stopped when a
    /// rebuilt copy replaces it (see [`Mod::on_unload`]), and the new copy runs its start hooks again.
    pub fn on_start<F>(&mut self, f: F) -> &mut Self
    where
        F: FnMut(&Game<'_>) -> Result<()> + 'static,
    {
        self.on_start.push(Box::new(f));
        self
    }

    /// Runs `f` when this copy of the mod is stopped because a rebuilt copy replaces it, or its DLL
    /// was removed from the hot reload folder ([`crate::hot`]). Undo what the game would otherwise
    /// keep from it: delete the peds, vehicles and objects it spawned, remove its blips, restore
    /// settings it changed (time scale, weather, player flags), stop threads it started. VIper
    /// itself closes the mod's menu, hides its images and stops its timers, actions and event
    /// handlers. Hooks run in registration order, on the hook thread; an error is logged. Never run
    /// for a mod linked into the executable (it lives as long as the game).
    pub fn on_unload<F>(&mut self, f: F) -> &mut Self
    where
        F: FnMut(&Game<'_>) -> Result<()> + 'static,
    {
        self.on_unload.push(Box::new(f));
        self
    }

    /// A free-form setting from the config's `[mod]` section.
    pub fn setting(&self, key: &str) -> Option<&str> {
        self.config.get(&alloc::format!("{SECTION_MOD}.{key}"))
    }

    /// The raw `[keys]` entry for `action` (e.g. `"F7"`, `"F4, M"`, `"none"`), or `None` when the
    /// config does not bind it. Use it to tell the player which key opens the mod's menu
    /// (`key_setting("menu")`, assigned by the launcher's Key Bindings tab).
    pub fn key_setting(&self, action: &str) -> Option<&str> {
        self.config.get(&alloc::format!("{SECTION_KEYS}.{action}"))
    }

    /// A `[mod]` setting as a number (decimal or `0x` hex). A malformed value is logged and ignored.
    pub fn setting_u64(&mut self, key: &str) -> Option<u64> {
        let v = self.setting(key)?;
        match config::parse_u64(v) {
            Some(n) => Some(n),
            None => {
                let v = v.to_string();
                self.problems.push(alloc::format!("`mod.{key}` = {v} is not a number; ignored"));
                None
            }
        }
    }

    /// A `[mod]` setting as a boolean. A malformed value is logged and ignored.
    pub fn setting_bool(&mut self, key: &str) -> Option<bool> {
        let v = self.setting(key)?;
        match config::parse_bool(v) {
            Some(b) => Some(b),
            None => {
                let v = v.to_string();
                self.problems.push(alloc::format!("`mod.{key}` = {v} is not true/false; ignored"));
                None
            }
        }
    }

    /// The hotkeys after config overrides, one binding per action (same order), plus complaints.
    /// With `strict`, a `[keys]` entry naming no action of this mod is one of them (not when other
    /// mods share the config).
    pub(crate) fn bindings(&self, strict: bool) -> (Hotkeys, Vec<String>) {
        let mut hk = Hotkeys::new();
        let mut bad = Vec::new();
        let overrides = self.config.section(SECTION_KEYS);
        for a in &self.actions {
            let chords = match overrides.iter().find(|(k, _)| *k == a.name) {
                Some((_, v)) => match parse_bindings(v) {
                    Ok(c) => c,
                    Err(e) => {
                        bad.push(alloc::format!("`keys.{}` = {v}: {e}; keeping the default", a.name));
                        a.default.clone()
                    }
                },
                None => a.default.clone(),
            };
            hk.add_many(chords);
        }
        for (k, _) in overrides.iter().filter(|_| strict) {
            if !self.actions.iter().any(|a| a.name == *k) {
                bad.push(alloc::format!("`keys.{k}`: no action has that name"));
            }
        }
        for (i, j) in hk.conflicts() {
            bad.push(alloc::format!(
                "`{}` and `{}` share a hotkey; both will run",
                self.actions[i].name,
                self.actions[j].name
            ));
        }
        (hk, bad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use viper_rt::keys::{Key, KeyState};

    fn with_config(text: &str) -> Mod {
        let (c, p) = Config::parse(text);
        assert!(p.is_empty(), "{p:?}");
        Mod::new(c)
    }

    struct Down(&'static [Key]);
    impl KeyState for Down {
        fn is_down(&self, k: Key) -> bool {
            self.0.contains(&k)
        }
    }

    #[test]
    fn defaults_and_overrides() {
        let mut m = with_config("[keys]\nspawn = \"Ctrl+F5\"\nclear = none\n");
        m.action("spawn", Key::F5, |_| Ok(()))
            .action("give", Key::F6, |_| Ok(()))
            .action("clear", Key::F7, |_| Ok(()));
        m.unbound_action("extra", |_| Ok(()));
        let (mut hk, bad) = m.bindings(true);
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(hk.binding(0), Some(Chord::new(Key::F5).ctrl()));
        assert_eq!(hk.binding(1), Some(Chord::new(Key::F6)));
        assert_eq!(hk.binding(2), None);
        assert_eq!(hk.binding(3), None);
        assert_eq!(hk.poll(&Down(&[Key::F5])), Vec::<usize>::new(), "plain F5 no longer bound");
        assert_eq!(hk.poll(&Down(&[Key::Ctrl, Key::F5, Key::F6])), vec![0]);
    }

    #[test]
    fn bad_overrides_are_reported() {
        let mut m = with_config("keys.spawn = F99\nkeys.nope = F1\nkeys.give = F5\n");
        m.action("spawn", Key::F5, |_| Ok(())).action("give", Key::F6, |_| Ok(()));
        let (hk, bad) = m.bindings(true);
        assert_eq!(hk.binding(0), Some(Key::F5.into()), "default kept");
        assert_eq!(bad.len(), 3, "{bad:?}");
        assert!(bad[0].contains("keys.spawn") && bad[1].contains("keys.nope") && bad[2].contains("share a hotkey"));
    }

    #[test]
    fn other_mods_keys_are_not_complaints() {
        let mut m = with_config("keys.spawn = F99\nkeys.other_mods_action = F1\n");
        m.action("spawn", Key::F5, |_| Ok(()));
        let (_, bad) = m.bindings(false);
        assert_eq!(bad.len(), 1, "only the bad key: {bad:?}");
        assert!(bad[0].contains("keys.spawn"));
    }

    #[test]
    fn names_are_checked() {
        let mut m = with_config("");
        m.action("Spawn Car", Key::F5, |_| Ok(()))
            .action("ok_1", Key::F6, |_| Ok(()))
            .action("ok_1", Key::F7, |_| Ok(()));
        assert_eq!(m.actions.len(), 1);
        assert_eq!(m.problems.len(), 2);
    }

    #[test]
    fn metadata_and_start_hooks() {
        let mut m = with_config("");
        m.author("someone").description("does things").url("https://example.org").on_start(|_| Ok(())).on_unload(|_| Ok(()));
        assert_eq!(m.info.author, "someone");
        assert_eq!(m.info.description, "does things");
        assert_eq!(m.info.url, "https://example.org");
        assert_eq!(m.on_start.len(), 1);
        assert_eq!(m.on_unload.len(), 1);
        assert!(m.problems.is_empty());
    }

    struct M;
    impl MenuHandler for M {
        fn open(&mut self, _: &Game<'_>) -> crate::Result<crate::menu::Page> {
            Err(crate::Error::NotFound)
        }
        fn event(&mut self, _: &Game<'_>, _: &mut crate::menu::Menu, _: crate::menu::Event) -> crate::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn several_menus_coexist() {
        let mut m = with_config("[keys]\nmenu_2 = F6\n");
        m.menu(Key::F4, M).menu(Key::F5, M).named_menu("mp_menu", Key::F7, M).named_menu("menu", Key::F8, M);
        assert_eq!(m.menus.len(), 3, "the duplicate name is refused");
        assert_eq!(m.problems.len(), 1, "{:?}", m.problems);
        let names: Vec<&str> = m.menus.iter().map(|(i, _)| m.actions[*i].name.as_str()).collect();
        assert_eq!(names, ["menu", "menu_2", "mp_menu"]);
        let (hk, bad) = m.bindings(true);
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(hk.binding(1), Some(Key::F6.into()), "menu_2 rebound");
    }

    #[test]
    fn mod_settings() {
        let mut m = with_config("[mod]\nvehicle = 0x10\nflag = yes\nbroken = zz\n");
        assert_eq!(m.setting("vehicle"), Some("0x10"));
        assert_eq!(m.setting_u64("vehicle"), Some(16));
        assert_eq!(m.setting_bool("flag"), Some(true));
        assert_eq!(m.setting_u64("broken"), None);
        assert_eq!(m.setting("missing"), None);
        assert_eq!(m.problems.len(), 1);
    }

    #[test]
    fn mod_menu_key_none_and_multi_key_bindings() {
        let mut m = with_config("");
        m.mod_menu(M)
            .action("quick", Key::None, |_| Ok(()));
        let (hk, bad) = m.bindings(true);
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(m.menus.len(), 1);
        assert_eq!(m.actions[0].name, "menu");
        assert!(hk.bindings(0).is_empty(), "mod_menu is unbound by default");
        assert!(hk.bindings(1).is_empty(), "Key::None is unbound by default");

        let mut m2 = with_config("[keys]\nmenu = \"F5\"\n");
        m2.mod_menu(M);
        let (hk2, bad2) = m2.bindings(true);
        assert!(bad2.is_empty(), "{bad2:?}");
        assert_eq!(hk2.bindings(0), &[Chord::new(Key::F5)]);

        let mut trainer = with_config("");
        trainer.menu([Key::F4, Key::M], M);
        let (mut hk3, bad3) = trainer.bindings(true);
        assert!(bad3.is_empty(), "{bad3:?}");
        assert_eq!(hk3.bindings(0), &[Chord::new(Key::F4), Chord::new(Key::M)]);
        assert_eq!(hk3.poll(&Down(&[Key::M])), vec![0]);
    }
}
