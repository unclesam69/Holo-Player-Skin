//! An in-game console, drawn as a VIper menu (the game's own UI), that runs the commands every mod
//! registered with [`Mod::command`](crate::Mod::command).
//!
//! ```ignore
//! viper::register!(|m: &mut viper::Mod| {
//!     m.console(Key::F8);
//!     m.command("heal", "heal the player", |g, _| { g.player()?.heal()?; Ok(Args::new().with("healed")) });
//! });
//! ```
//!
//! Open it with its key and type a command line (letters, digits, space, `-`, `.`, `,`): the rows
//! show the commands whose name starts with the first word, from every mod in the game, with their
//! usage. Enter runs the highlighted command with the words after the first one as its arguments
//! (so typing a prefix completes the name); the result shows as help text and goes to the log.
//! Backspace erases, Escape closes.
//!
//! Built in: `help` (every command), `mods`, `exports`, `emit <event> [args]`,
//! `call <mod> <export> [args]` and `profile` (writes the profiler's table to the log).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use viper_rt::bus;

use crate::events::{Args, ExportInfo};
use crate::menu::{Event, Menu, MenuHandler, Page, Row};
use crate::{Error, Game, Result};

const PAGE: u32 = 0xC0;
/// How long a result stays on screen.
const RESULT_MS: u32 = 6000;

/// The console's menu handler; [`Mod::console`](crate::Mod::console) registers it.
#[derive(Default)]
pub struct Console {
    line: String,
    /// The rows' commands: `(module, name)`; module empty for a built-in.
    shown: Vec<(String, String)>,
    commands: Vec<ExportInfo>,
}

/// A built-in: `(name, usage)`.
const BUILTINS: &[(&str, &str)] = &[
    ("help", "list every command"),
    ("mods", "the mods in the game"),
    ("exports", "every export of every mod"),
    ("emit", "<event> [args]: send an event to every mod"),
    ("call", "<mod> <export> [args]: call another mod's export"),
    ("profile", "write the profiler's table to the log"),
];

impl Console {
    pub fn new() -> Self {
        Self::default()
    }

    fn refresh(&mut self, g: &Game<'_>) {
        let mut c: Vec<ExportInfo> = g.exports().into_iter().filter(|e| e.kind == bus::KIND_COMMAND && e.running).collect();
        c.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.module.cmp(&b.module)));
        self.commands = c;
    }

    /// The rows for the current line.
    fn rows(&mut self) -> Vec<Row> {
        let first = self.line.split_whitespace().next().unwrap_or("");
        let mut rows = Vec::new();
        self.shown.clear();
        for e in &self.commands {
            if e.name.starts_with(first) {
                rows.push(Row::action(e.name.clone()).detail(e.module.clone()).description(e.help.clone()));
                self.shown.push((e.module.clone(), e.name.clone()));
            }
        }
        for (name, usage) in BUILTINS {
            if name.starts_with(first) {
                rows.push(Row::action(*name).detail(crate::i18n::FRAMEWORK.t("console.command")).description(*usage));
                self.shown.push((String::new(), name.to_string()));
            }
        }
        rows
    }

    fn run(&mut self, g: &Game<'_>, module: &str, name: &str) -> core::result::Result<String, String> {
        let rest: String = self.line.trim_start().split_once(char::is_whitespace).map_or("", |(_, r)| r).to_string();
        let args = Args::parse_words(&rest);
        if module.is_empty() {
            return self.builtin(g, name, &rest, &args);
        }
        match g.call_with_message(module, name, &args) {
            Ok(r) if r.is_empty() => Ok("done".into()),
            Ok(r) => Ok(r.to_string()),
            Err((_, msg)) if !msg.is_empty() => Err(msg),
            Err((e, _)) => Err(e.to_string()),
        }
    }

    fn builtin(&self, g: &Game<'_>, name: &str, rest: &str, args: &Args) -> core::result::Result<String, String> {
        match name {
            "help" => {
                for e in &self.commands {
                    crate::log!("console: {} ({}) {}", e.name, e.module, e.help);
                }
                Ok(alloc::format!("{} command(s), listed in the log", self.commands.len()))
            }
            "mods" => {
                let mods = g.mods();
                for (n, v, run) in &mods {
                    crate::log!("console: mod {n} {v}{}", if *run { "" } else { " (not running)" });
                }
                let names: Vec<&str> = mods.iter().filter(|m| m.2).map(|m| m.0.as_str()).collect();
                Ok(alloc::format!("{} mod(s): {}", names.len(), names.join(", ")))
            }
            "exports" => {
                let all = g.exports();
                for e in &all {
                    crate::log!("console: {}.{} {}{}", e.module, e.name, e.help, if e.running { "" } else { " (not running)" });
                }
                Ok(alloc::format!("{} export(s), listed in the log", all.len()))
            }
            "emit" => {
                let ev = args.str(0).ok_or("usage: emit <event> [args]")?;
                let rest_args = Args(args.0[1..].to_vec());
                g.emit(ev, rest_args).map_err(|e| e.to_string())?;
                Ok(alloc::format!("sent {ev}"))
            }
            "call" => {
                let (Some(module), Some(export)) = (args.str(0), args.str(1)) else { return Err("usage: call <mod> <export> [args]".into()) };
                let call_args = Args(args.0[2..].to_vec());
                match g.call_with_message(module, export, &call_args) {
                    Ok(r) => Ok(if r.is_empty() { "done".into() } else { r.to_string() }),
                    Err((_, m)) if !m.is_empty() => Err(m),
                    Err((e, _)) => Err(e.to_string()),
                }
            }
            "profile" => {
                g.log_profile();
                Ok("profile written to the log".into())
            }
            _ => Err(alloc::format!("unknown command `{name}` {rest}")),
        }
    }
}

impl MenuHandler for Console {
    fn open(&mut self, g: &Game<'_>) -> Result<Page> {
        self.refresh(g);
        self.line.clear();
        let rows = self.rows();
        Ok(Page::new(PAGE, crate::i18n::FRAMEWORK.t("console.title"), rows).with_search())
    }

    fn event(&mut self, g: &Game<'_>, menu: &mut Menu, event: Event) -> Result<()> {
        match event {
            Event::Search { text, .. } => {
                self.line = text;
                let rows = self.rows();
                if let Some(p) = menu.page_mut() {
                    p.set_rows(rows);
                }
            }
            Event::Selected { row, .. } => {
                let Some((module, name)) = self.shown.get(row).cloned() else { return Err(Error::NotFound) };
                let line = self.line.trim().to_string();
                let result = self.run(g, &module, &name);
                let (shown, ok) = match &result {
                    Ok(r) => (alloc::format!("{name}: {r}"), true),
                    Err(e) => (alloc::format!("{name} failed: {e}"), false),
                };
                crate::log!("console: > {line} ({}{}{name}) -> {}", module, if module.is_empty() { "" } else { "." }, if ok { "ok" } else { "error" });
                crate::log!("console: {shown}");
                let tr = &crate::i18n::FRAMEWORK;
                let on_screen = match &result {
                    Ok(r) => tr.f("console.result", &[("name", &name), ("result", &alloc::format!("{r}"))]),
                    Err(e) => tr.f("console.result_failed", &[("name", &name), ("error", e.as_str())]),
                };
                let _ = g.help_text(&on_screen, RESULT_MS);
                if let Some(p) = menu.page_mut() {
                    p.title = crate::i18n::FRAMEWORK.t(if ok { "console.done" } else { "console.failed" });
                }
                // Commands may have come or gone.
                self.refresh(g);
                let rows = self.rows();
                if let Some(p) = menu.page_mut() {
                    p.set_rows(rows);
                }
            }
            Event::Toggled { .. } | Event::Moved { .. } | Event::Side { .. } | Event::Left { .. } | Event::Closed => {}
        }
        Ok(())
    }
}

impl crate::Mod {
    /// Registers the console ([`Console`]) as this mod's menu, opened and closed with `key`
    /// (rebindable as `[keys] menu = "..."`). A mod has one menu, so a mod with its own menu can't
    /// also have the console; any mod's commands show in whichever mod's console is open.
    pub fn console(&mut self, key: impl Into<viper_rt::keys::Binding>) -> &mut Self {
        self.menu(key, Console::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(module: &str, name: &str) -> ExportInfo {
        ExportInfo {
            module: module.into(),
            kind: bus::KIND_COMMAND,
            name: name.into(),
            help: "h".into(),
            running: true,
        }
    }

    #[test]
    fn completion_by_first_word() {
        let mut c = Console::new();
        c.commands = vec![info("a", "teleport"), info("b", "tp"), info("a", "heal")];
        c.line = "t 1 2 3".into();
        let rows = c.rows();
        assert_eq!(rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), vec!["teleport", "tp"]);
        assert_eq!(c.shown[1], ("b".to_string(), "tp".to_string()));
        c.line = String::new();
        assert_eq!(c.rows().len(), 3 + BUILTINS.len(), "empty line: everything");
        c.line = "pro".into();
        let rows = c.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(c.shown[0], (String::new(), "profile".to_string()));
    }
}
