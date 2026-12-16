//! The languages VIper's own UI speaks (the launcher, the framework's menus and the mods that use
//! [`viper::i18n`]), and the one setting that picks one.
//!
//! **The setting.** `language = "<code>"` under `[viper]` in the game folder's `viper.toml` is the
//! language every mod shows. The launcher writes it: the language the player picked in its settings,
//! or with "Auto" the one it detected on the PC (Windows' display language). It is always a concrete
//! code from [`LANGUAGES`] (or absent, meaning English); `"auto"` reads as English in the game, which
//! has no way to detect the PC's language itself. Anything else that localizes VIper's or the game's
//! text should read this setting with [`from_config`] rather than keep its own.
//!
//! **Rendering in the game.** The menu movie embeds DejaVu Sans with the ranges in [`MENU_GLYPHS`]:
//! Latin (with Vietnamese), Greek and Cyrillic. Languages in other scripts ([`Language::in_game`]
//! false: Japanese, Korean, Chinese, Arabic, Hebrew, Hindi, Thai) are shown in the launcher only;
//! in the game [`Language::effective_in_game`] falls back to English rather than draw boxes.

/// Text direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Ltr,
    Rtl,
}

/// CLDR plural rule families (cardinal, whole numbers), named after a language that uses them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluralRule {
    /// No plural forms (`other` only): Japanese, Chinese, Korean, Thai, Vietnamese, Indonesian.
    None,
    /// `one` for 1: English, German, Spanish, ...
    English,
    /// `one` for 0 and 1: French, Portuguese (Brazil), Hindi.
    French,
    /// `one`, `few` (2-4 not 12-14 by last digits), `many`: Russian, Ukrainian.
    Russian,
    /// `one` for 1, `few` (2-4 not 12-14), `many`: Polish.
    Polish,
    /// `one` for 1, `few` for 2-4, `other`: Czech.
    Czech,
    /// `one` for 1, `few` for 0 and 2-19 (by last two digits), `other`: Romanian.
    Romanian,
    /// `zero`, `one`, `two`, `few` (3-10), `many` (11-99), `other`: Arabic.
    Arabic,
    /// `one`, `two`, `other`: Hebrew.
    Hebrew,
}

/// A plural category (CLDR names).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plural {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl Plural {
    pub fn name(self) -> &'static str {
        match self {
            Plural::Zero => "zero",
            Plural::One => "one",
            Plural::Two => "two",
            Plural::Few => "few",
            Plural::Many => "many",
            Plural::Other => "other",
        }
    }
}

impl PluralRule {
    /// The category of the whole number `n`.
    pub fn category(self, n: u64) -> Plural {
        let (d1, d2) = (n % 10, n % 100);
        match self {
            PluralRule::None => Plural::Other,
            PluralRule::English => if n == 1 { Plural::One } else { Plural::Other },
            PluralRule::French => if n <= 1 { Plural::One } else { Plural::Other },
            PluralRule::Russian => {
                if d1 == 1 && d2 != 11 {
                    Plural::One
                } else if (2..=4).contains(&d1) && !(12..=14).contains(&d2) {
                    Plural::Few
                } else {
                    Plural::Many
                }
            }
            PluralRule::Polish => {
                if n == 1 {
                    Plural::One
                } else if (2..=4).contains(&d1) && !(12..=14).contains(&d2) {
                    Plural::Few
                } else {
                    Plural::Many
                }
            }
            PluralRule::Czech => match n {
                1 => Plural::One,
                2..=4 => Plural::Few,
                _ => Plural::Other,
            },
            PluralRule::Romanian => {
                if n == 1 {
                    Plural::One
                } else if n == 0 || (1..=19).contains(&d2) {
                    Plural::Few
                } else {
                    Plural::Other
                }
            }
            PluralRule::Arabic => match n {
                0 => Plural::Zero,
                1 => Plural::One,
                2 => Plural::Two,
                _ if (3..=10).contains(&d2) => Plural::Few,
                _ if (11..=99).contains(&d2) => Plural::Many,
                _ => Plural::Other,
            },
            PluralRule::Hebrew => match n {
                1 => Plural::One,
                2 => Plural::Two,
                _ => Plural::Other,
            },
        }
    }

    /// Every category a catalog must give for a plural string in a language with this rule.
    pub fn categories(self) -> &'static [Plural] {
        use Plural::*;
        match self {
            PluralRule::None => &[Other],
            PluralRule::English | PluralRule::French => &[One, Other],
            PluralRule::Russian | PluralRule::Polish => &[One, Few, Many, Other],
            PluralRule::Czech | PluralRule::Romanian => &[One, Few, Other],
            PluralRule::Arabic => &[Zero, One, Two, Few, Many, Other],
            PluralRule::Hebrew => &[One, Two, Other],
        }
    }
}

/// One language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Language {
    /// BCP 47 tag, as used for catalog file names (`pt-BR.json`, `zh-TW.toml`).
    pub code: &'static str,
    /// Its name in English.
    pub english: &'static str,
    /// Its name in itself, as the language picker shows it.
    pub native: &'static str,
    pub dir: Dir,
    pub plural: PluralRule,
    /// The in-game menu font can draw it ([`MENU_GLYPHS`]).
    pub in_game: bool,
}

impl Language {
    /// The language the game shows when this one is chosen: itself, or English when the menu font
    /// can't draw its script.
    pub fn effective_in_game(&'static self) -> &'static Language {
        if self.in_game {
            self
        } else {
            &LANGUAGES[0]
        }
    }

    pub fn is_rtl(&self) -> bool {
        self.dir == Dir::Rtl
    }
}

const fn lang(code: &'static str, english: &'static str, native: &'static str, plural: PluralRule, in_game: bool) -> Language {
    Language { code, english, native, dir: Dir::Ltr, plural, in_game }
}

const fn rtl(code: &'static str, english: &'static str, native: &'static str, plural: PluralRule) -> Language {
    Language { code, english, native, dir: Dir::Rtl, plural, in_game: false }
}

/// Every supported language; English (the source) first.
pub const LANGUAGES: &[Language] = &[
    lang("en", "English", "English", PluralRule::English, true),
    lang("es", "Spanish", "Español", PluralRule::English, true),
    lang("pt-BR", "Portuguese (Brazil)", "Português (Brasil)", PluralRule::French, true),
    lang("fr", "French", "Français", PluralRule::French, true),
    lang("de", "German", "Deutsch", PluralRule::English, true),
    lang("it", "Italian", "Italiano", PluralRule::English, true),
    lang("ru", "Russian", "Русский", PluralRule::Russian, true),
    lang("pl", "Polish", "Polski", PluralRule::Polish, true),
    lang("tr", "Turkish", "Türkçe", PluralRule::English, true),
    lang("uk", "Ukrainian", "Українська", PluralRule::Russian, true),
    lang("nl", "Dutch", "Nederlands", PluralRule::English, true),
    lang("cs", "Czech", "Čeština", PluralRule::Czech, true),
    lang("sv", "Swedish", "Svenska", PluralRule::English, true),
    lang("da", "Danish", "Dansk", PluralRule::English, true),
    lang("nb", "Norwegian", "Norsk bokmål", PluralRule::English, true),
    lang("fi", "Finnish", "Suomi", PluralRule::English, true),
    lang("ro", "Romanian", "Română", PluralRule::Romanian, true),
    lang("hu", "Hungarian", "Magyar", PluralRule::English, true),
    lang("el", "Greek", "Ελληνικά", PluralRule::English, true),
    lang("id", "Indonesian", "Bahasa Indonesia", PluralRule::None, true),
    lang("vi", "Vietnamese", "Tiếng Việt", PluralRule::None, true),
    lang("ja", "Japanese", "日本語", PluralRule::None, false),
    lang("ko", "Korean", "한국어", PluralRule::None, false),
    lang("zh-CN", "Chinese (Simplified)", "简体中文", PluralRule::None, false),
    lang("zh-TW", "Chinese (Traditional)", "繁體中文", PluralRule::None, false),
    lang("th", "Thai", "ไทย", PluralRule::None, false),
    lang("hi", "Hindi", "हिन्दी", PluralRule::French, false),
    rtl("ar", "Arabic", "العربية", PluralRule::Arabic),
    rtl("he", "Hebrew", "עברית", PluralRule::Hebrew),
];

/// English, the source language and the fallback.
pub fn english() -> &'static Language {
    &LANGUAGES[0]
}

/// The language with exactly this code (case-insensitive).
pub fn by_code(code: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.code.eq_ignore_ascii_case(code))
}

/// The supported language for a locale name such as `pt-BR`, `pt_PT`, `zh-Hant-HK`, `zh-SG`,
/// `iw-IL`, `no-NO` or `en-US`: the exact tag, then by script and region for Chinese, then by the
/// primary language. `None` when none fits.
pub fn match_locale(locale: &str) -> Option<&'static Language> {
    let tag = locale.trim().split(['.', '@']).next().unwrap_or("");
    if tag.is_empty() {
        return None;
    }
    let mut buf = [0u8; 32];
    let n = tag.len().min(buf.len());
    buf[..n].copy_from_slice(&tag.as_bytes()[..n]);
    for b in &mut buf[..n] {
        if *b == b'_' {
            *b = b'-';
        }
    }
    let tag = core::str::from_utf8(&buf[..n]).ok()?;
    if let Some(l) = by_code(tag) {
        return Some(l);
    }
    let mut parts = tag.split('-');
    let primary = parts.next()?;
    let rest: [&str; 3] = {
        let mut r = [""; 3];
        for (i, p) in parts.take(3).enumerate() {
            r[i] = p;
        }
        r
    };
    let has = |s: &str| rest.iter().any(|p| p.eq_ignore_ascii_case(s));
    let primary_is = |s: &str| primary.eq_ignore_ascii_case(s);
    if primary_is("zh") {
        let traditional = has("Hant") || ((has("TW") || has("HK") || has("MO")) && !has("Hans"));
        return by_code(if traditional { "zh-TW" } else { "zh-CN" });
    }
    if primary_is("pt") {
        // Only Brazilian Portuguese is translated; it reads fine for other Portuguese speakers.
        return by_code("pt-BR");
    }
    let alias = match primary {
        p if p.eq_ignore_ascii_case("iw") => "he",
        p if p.eq_ignore_ascii_case("in") => "id",
        p if p.eq_ignore_ascii_case("no") || p.eq_ignore_ascii_case("nn") => "nb",
        p => p,
    };
    by_code(alias)
}

/// The first supported language among `locales` (most preferred first), or English.
pub fn negotiate<'a>(locales: impl IntoIterator<Item = &'a str>) -> &'static Language {
    locales.into_iter().find_map(match_locale).unwrap_or(english())
}

/// The `[viper]` key that holds the language.
pub const CONFIG_KEY: &str = "viper.language";

/// The language `viper.toml` asks for (`[viper] language`): English when absent, `"auto"` or not
/// a supported code. In the game, use [`Language::effective_in_game`] on it.
pub fn from_config(cfg: &crate::config::Config) -> &'static Language {
    cfg.get(CONFIG_KEY).and_then(match_locale).unwrap_or(english())
}

/// Characters the in-game menu font draws (inclusive ranges). Keep in step with the `@:font`
/// ranges in `crates/viper/menu/Menu.hx`.
pub const MENU_GLYPHS: &[(char, char)] = &[
    ('\u{20}', '\u{7e}'),
    ('\u{a0}', '\u{17f}'),     // Latin-1, Latin Extended-A
    ('\u{192}', '\u{192}'),
    ('\u{1a0}', '\u{1a1}'),    // Vietnamese Ơ ơ
    ('\u{1af}', '\u{1b0}'),    // Vietnamese Ư ư
    ('\u{218}', '\u{21b}'),    // Romanian Ș ș Ț ț
    ('\u{2c6}', '\u{2c7}'),
    ('\u{2d8}', '\u{2dd}'),
    ('\u{300}', '\u{301}'),
    ('\u{303}', '\u{303}'),
    ('\u{309}', '\u{309}'),
    ('\u{323}', '\u{323}'),    // combining marks Vietnamese may use
    ('\u{384}', '\u{3ce}'),    // Greek
    ('\u{400}', '\u{45f}'),    // Cyrillic
    ('\u{490}', '\u{491}'),    // Ukrainian Ґ ґ
    ('\u{1ea0}', '\u{1ef9}'),  // Vietnamese
    ('\u{2010}', '\u{2027}'),  // dashes, quotes, bullet, ellipsis
    ('\u{2030}', '\u{2030}'),
    ('\u{2039}', '\u{203a}'),
    ('\u{20ac}', '\u{20ac}'),  // €
    ('\u{20b4}', '\u{20b4}'),  // ₴
    ('\u{20bd}', '\u{20bd}'),  // ₽
    ('\u{2116}', '\u{2116}'),  // №
    ('\u{2122}', '\u{2122}'),
    ('\u{2190}', '\u{2193}'),  // arrows
];

/// Whether the in-game menu font draws `c`.
pub fn menu_drawable_char(c: char) -> bool {
    MENU_GLYPHS.iter().any(|&(a, b)| (a..=b).contains(&c))
}

/// Whether the in-game menu font draws all of `text`.
pub fn menu_drawable(text: &str) -> bool {
    text.chars().all(|c| c == '\n' || c == '\t' || menu_drawable_char(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_unique_and_english_first() {
        assert_eq!(LANGUAGES[0].code, "en");
        for (i, a) in LANGUAGES.iter().enumerate() {
            for b in &LANGUAGES[i + 1..] {
                assert_ne!(a.code.to_ascii_lowercase(), b.code.to_ascii_lowercase());
            }
        }
    }

    #[test]
    fn locales_match() {
        let m = |s| match_locale(s).map(|l| l.code);
        assert_eq!(m("en-US"), Some("en"));
        assert_eq!(m("pt_PT"), Some("pt-BR"));
        assert_eq!(m("pt-BR"), Some("pt-BR"));
        assert_eq!(m("zh-Hant-HK"), Some("zh-TW"));
        assert_eq!(m("zh-TW"), Some("zh-TW"));
        assert_eq!(m("zh-HK"), Some("zh-TW"));
        assert_eq!(m("zh-SG"), Some("zh-CN"));
        assert_eq!(m("zh-Hans-HK"), Some("zh-CN"));
        assert_eq!(m("zh"), Some("zh-CN"));
        assert_eq!(m("iw-IL"), Some("he"));
        assert_eq!(m("no-NO"), Some("nb"));
        assert_eq!(m("de_DE.UTF-8"), Some("de"));
        assert_eq!(m("ja-JP"), Some("ja"));
        assert_eq!(m("xx-YY"), None);
        assert_eq!(m(""), None);
        assert_eq!(negotiate(["xx", "fr-CA", "de"]).code, "fr");
        assert_eq!(negotiate(["xx"]).code, "en");
    }

    #[test]
    fn plural_rules() {
        let ru = |n| PluralRule::Russian.category(n);
        assert_eq!([ru(1), ru(2), ru(5), ru(11), ru(21), ru(22), ru(112)], [Plural::One, Plural::Few, Plural::Many, Plural::Many, Plural::One, Plural::Few, Plural::Many]);
        let pl = |n| PluralRule::Polish.category(n);
        assert_eq!([pl(1), pl(2), pl(5), pl(21), pl(22)], [Plural::One, Plural::Few, Plural::Many, Plural::Many, Plural::Few]);
        let ar = |n| PluralRule::Arabic.category(n);
        assert_eq!([ar(0), ar(1), ar(2), ar(3), ar(11), ar(100)], [Plural::Zero, Plural::One, Plural::Two, Plural::Few, Plural::Many, Plural::Other]);
        let ro = |n| PluralRule::Romanian.category(n);
        assert_eq!([ro(0), ro(1), ro(2), ro(19), ro(20), ro(101)], [Plural::Few, Plural::One, Plural::Few, Plural::Few, Plural::Other, Plural::Few]);
        assert_eq!(PluralRule::French.category(0), Plural::One);
        assert_eq!(PluralRule::English.category(0), Plural::Other);
        for l in LANGUAGES {
            for n in 0..200 {
                assert!(l.plural.categories().contains(&l.plural.category(n)), "{} {n}", l.code);
            }
        }
    }

    #[test]
    fn config_and_fallback() {
        let (c, _) = crate::config::Config::parse("[viper]\nlanguage = \"ja\"\n");
        let l = from_config(&c);
        assert_eq!(l.code, "ja");
        assert_eq!(l.effective_in_game().code, "en");
        let (c, _) = crate::config::Config::parse("language = ru\n");
        assert_eq!(from_config(&c).effective_in_game().code, "ru");
        let (c, _) = crate::config::Config::parse("language = auto\n");
        assert_eq!(from_config(&c).code, "en");
        for l in LANGUAGES {
            assert_eq!(l.in_game, menu_drawable(l.native), "{}", l.code);
        }
        assert!(menu_drawable("Tiếng Việt Ελληνικά Українська Ґ «» „“ — Șț"));
        assert!(!menu_drawable("日本語"));
    }
}
