//! Translations for a mod's own text: menu rows, titles, notifications, help text.
//!
//! A mod ships one string table per language, compiled in, and asks for text by key; VIper picks
//! the language the player chose in the launcher (`[viper] language` in `viper.toml`, the same
//! for every mod, see [`viper_rt::lang`]). A key missing in that language falls back to English,
//! and a key missing in English shows as the key itself.
//!
//! ```ignore
//! use viper::i18n::Strings;
//!
//! static TR: Strings = Strings::new(&[
//!     ("en", include_str!("../i18n/en.toml")),
//!     ("de", include_str!("../i18n/de.toml")),
//!     ("ja", include_str!("../i18n/ja.toml")),
//! ]);
//!
//! let title = TR.t("menu.title");                          // "Spawn vehicle"
//! let line = TR.f("spawned", &[("name", &model)]);         // "Spawned {name}"
//! let n = TR.n("cleared", count, &[]);                     // "{count} cars removed"
//! ```
//!
//! A table is a flat TOML file, one `key = "value"` per line (`#` comments and `[sections]` are
//! allowed; a section prefixes its keys with `section.`). Placeholders are `{name}`; a plural
//! string has one key per CLDR category, `cleared.one`, `cleared.few`, `cleared.other`, ...
//! ([`viper_rt::lang::PluralRule::categories`] lists which a language needs). Values use TOML
//! basic-string escapes (`\"`, `\\`, `\n`, `\t`, `\uXXXX`).
//!
//! Languages whose script the in-game menu font can't draw (Japanese, Korean, Chinese, Thai,
//! Hindi, Arabic, Hebrew) show English in the game; see [`language`] and [`requested`].
//! `scripts/check-i18n.py` checks a mod's tables: every key of `en` in every language, the same
//! placeholders, the plural categories, and that in-game languages only use drawable characters.

use alloc::string::String;
use core::sync::atomic::{AtomicUsize, Ordering};

pub use viper_rt::lang::{Language, Plural, LANGUAGES};

/// Index into [`LANGUAGES`] of the language the player asked for.
static REQUESTED: AtomicUsize = AtomicUsize::new(0);

/// Records the configured language (`[viper] language`). The runtime calls it on start.
pub(crate) fn configure(cfg: &viper_rt::config::Config) {
    let l = viper_rt::lang::from_config(cfg);
    let i = LANGUAGES.iter().position(|x| x.code == l.code).unwrap_or(0);
    REQUESTED.store(i, Ordering::Relaxed);
}

/// Sets the language for this mod (tools and tests; the player picks it in the launcher).
pub fn set_language(code: &str) -> bool {
    match viper_rt::lang::match_locale(code).and_then(|l| LANGUAGES.iter().position(|x| x.code == l.code)) {
        Some(i) => {
            REQUESTED.store(i, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

/// The language the player chose in the launcher, even one the game can't draw.
pub fn requested() -> &'static Language {
    &LANGUAGES[REQUESTED.load(Ordering::Relaxed).min(LANGUAGES.len() - 1)]
}

/// The language VIper's text is shown in, in the game: [`requested`], or English when the menu
/// font can't draw that language's script.
pub fn language() -> &'static Language {
    requested().effective_in_game()
}

/// A mod's string tables: `(language code, TOML text)`, English first.
pub struct Strings {
    tables: &'static [(&'static str, &'static str)],
}

impl Strings {
    pub const fn new(tables: &'static [(&'static str, &'static str)]) -> Self {
        Self { tables }
    }

    fn table(&self, code: &str) -> Option<&'static str> {
        self.tables.iter().find(|(c, _)| c.eq_ignore_ascii_case(code)).map(|(_, t)| *t)
    }

    /// The raw text for `key` in `code`'s table, without falling back.
    pub fn lookup_in(&self, code: &str, key: &str) -> Option<String> {
        lookup(self.table(code)?, key)
    }

    /// The raw text for `key`: the current language, then English, then `None`.
    fn raw(&self, key: &str) -> Option<String> {
        let lang = language();
        if let Some(s) = self.lookup_in(lang.code, key) {
            return Some(s);
        }
        self.lookup_in("en", key).or_else(|| self.tables.first().and_then(|(_, t)| lookup(t, key)))
    }

    /// The text for `key` (the key itself when no table has it).
    pub fn t(&self, key: &str) -> String {
        self.raw(key).unwrap_or_else(|| key.into())
    }

    /// The text for `key` with its `{name}` placeholders filled from `args`.
    pub fn f(&self, key: &str, args: &[(&str, &str)]) -> String {
        fill(&self.t(key), args)
    }

    /// The plural text for `count` (`key.one`, `key.other`, ... by the language's rules; `other`
    /// when its category is missing), with `{count}` and `args` filled in.
    pub fn n(&self, key: &str, count: u64, args: &[(&str, &str)]) -> String {
        let cat = language().plural.category(count);
        let mut k = String::with_capacity(key.len() + 6);
        k.push_str(key);
        k.push('.');
        let base = k.len();
        k.push_str(cat.name());
        let text = self.lookup_in(language().code, &k).or_else(|| {
            k.truncate(base);
            k.push_str("other");
            self.lookup_in(language().code, &k)
        });
        let text = text.or_else(|| {
            // English forms.
            k.truncate(base);
            k.push_str(if count == 1 { "one" } else { "other" });
            self.lookup_in("en", &k)
        });
        let text = text.unwrap_or_else(|| key.into());
        let count_s = itoa(count);
        let mut all: alloc::vec::Vec<(&str, &str)> = alloc::vec::Vec::with_capacity(args.len() + 1);
        all.push(("count", &count_s));
        all.extend_from_slice(args);
        fill(&text, &all)
    }
}

fn itoa(n: u64) -> String {
    alloc::format!("{n}")
}

/// Replaces `{name}` with its value from `args`; unknown placeholders stay as they are.
pub fn fill(text: &str, args: &[(&str, &str)]) -> String {
    if !text.contains('{') {
        return text.into();
    }
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) if after[..close].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => {
                let name = &after[..close];
                match args.iter().find(|(k, _)| *k == name) {
                    Some((_, v)) => out.push_str(v),
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                }
                rest = &after[close + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Finds `key` in a flat TOML table and returns its unescaped value.
pub fn lookup(table: &str, key: &str) -> Option<String> {
    let mut section = "";
    for line in table.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(s) = line.strip_prefix('[') {
            section = s.trim_end_matches(']').trim();
            continue;
        }
        let Some(eq) = line.find('=') else { continue };
        let k = line[..eq].trim().trim_matches('"');
        let matches = if section.is_empty() {
            k == key
        } else {
            key.len() == section.len() + 1 + k.len()
                && key.starts_with(section)
                && key.as_bytes()[section.len()] == b'.'
                && key.ends_with(k)
        };
        if matches {
            return parse_value(line[eq + 1..].trim());
        }
    }
    None
}

fn parse_value(v: &str) -> Option<String> {
    if let Some(body) = v.strip_prefix('\'') {
        return body.find('\'').map(|e| body[..e].into());
    }
    let body = v.strip_prefix('"')?;
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                'U' => {
                    let hex: String = chars.by_ref().take(8).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                other => {
                    out.push('\\');
                    out.push(other);
                }
            },
            c => out.push(c),
        }
    }
    None
}

/// The framework's own strings (menu chrome, the controller picker, the console).
pub(crate) static FRAMEWORK: Strings = Strings::new(&[
    ("en", include_str!("../i18n/en.toml")),
    ("es", include_str!("../i18n/es.toml")),
    ("pt-BR", include_str!("../i18n/pt-BR.toml")),
    ("fr", include_str!("../i18n/fr.toml")),
    ("de", include_str!("../i18n/de.toml")),
    ("it", include_str!("../i18n/it.toml")),
    ("ru", include_str!("../i18n/ru.toml")),
    ("pl", include_str!("../i18n/pl.toml")),
    ("tr", include_str!("../i18n/tr.toml")),
    ("uk", include_str!("../i18n/uk.toml")),
    ("nl", include_str!("../i18n/nl.toml")),
    ("cs", include_str!("../i18n/cs.toml")),
    ("sv", include_str!("../i18n/sv.toml")),
    ("da", include_str!("../i18n/da.toml")),
    ("nb", include_str!("../i18n/nb.toml")),
    ("fi", include_str!("../i18n/fi.toml")),
    ("ro", include_str!("../i18n/ro.toml")),
    ("hu", include_str!("../i18n/hu.toml")),
    ("el", include_str!("../i18n/el.toml")),
    ("id", include_str!("../i18n/id.toml")),
    ("vi", include_str!("../i18n/vi.toml")),
]);

#[cfg(test)]
mod tests {
    use super::*;

    static T: Strings = Strings::new(&[
        ("en", "# c\ntitle = \"Spawn\"\nhi = \"Hi {name}, {x}\"\nn.one = \"{count} car\"\nn.other = \"{count} cars\"\n[sec]\nk = 'lit'\n"),
        ("ru", "title = \"Создать\"\nn.one = \"{count} машина\"\nn.few = \"{count} машины\"\nn.many = \"{count} машин\"\n"),
        ("ja", "title = \"スポーン\"\n"),
    ]);

    #[test]
    fn lookup_fallback_fill_plural() {
        set_language("en");
        assert_eq!(T.t("title"), "Spawn");
        assert_eq!(T.t("sec.k"), "lit");
        assert_eq!(T.t("nope"), "nope");
        assert_eq!(T.f("hi", &[("name", "Lu")]), "Hi Lu, {x}");
        assert_eq!(T.n("n", 1, &[]), "1 car");
        assert_eq!(T.n("n", 3, &[]), "3 cars");
        set_language("ru");
        assert_eq!(T.t("title"), "Создать");
        assert_eq!(T.t("hi"), "Hi {name}, {x}");
        assert_eq!(T.n("n", 21, &[]), "21 машина");
        assert_eq!(T.n("n", 3, &[]), "3 машины");
        assert_eq!(T.n("n", 11, &[]), "11 машин");
        // Japanese is chosen but the menu font can't draw it: English.
        set_language("ja");
        assert_eq!(requested().code, "ja");
        assert_eq!(T.t("title"), "Spawn");
        set_language("en");
    }

    #[test]
    fn escapes() {
        assert_eq!(lookup("a = \"q\\\"\\n\\u00e9\"", "a").as_deref(), Some("q\"\né"));
    }

    #[test]
    fn framework_tables_complete() {
        let en = FRAMEWORK.tables[0].1;
        for (code, text) in FRAMEWORK.tables {
            let lang = viper_rt::lang::by_code(code).unwrap();
            assert!(lang.in_game, "{code}: the game can't draw it");
            assert!(viper_rt::lang::menu_drawable(text), "{code}: characters the menu font lacks");
            for line in en.lines().filter(|l| l.contains('=') && !l.trim_start().starts_with('#')) {
                let key = line.split('=').next().unwrap().trim();
                assert!(lookup(text, key).is_some(), "{code} lacks {key}");
            }
        }
    }
}
