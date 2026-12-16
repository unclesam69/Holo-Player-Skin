//! What the mod keeps between sessions: the rule saved with "Save settings" (store keys `swap.*`),
//! the "Remember rules between sessions" switch (`remember` in `[mod]` of the config file) and the
//! one-time clean-up of rules that older versions saved without being asked. No game calls here,
//! so it is tested on the host.

use alloc::string::String;
use alloc::vec::Vec;

/// The config key (in `[mod]`) of "Remember rules between sessions" (default on).
pub const REMEMBER_KEY: &str = "remember";
/// Store key: set once the clean-up of auto-saved preset rules has run.
pub const MIGRATED_KEY: &str = "swap.migrated";
/// Store key: who saved the rule ("save" for Save settings, "copy_nearest"). Older versions wrote
/// none, which is how an auto-saved preset rule is told apart from one saved on purpose.
pub const SOURCE_KEY: &str = "swap.source";

/// The swap saved with "Save settings" (store keys `swap.*`), loaded on startup.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedSwap {
    pub enabled: bool,
    pub from: Option<String>,
    pub to: Option<String>,
    pub clothing_kind: Option<String>,
    pub clothing_val: Option<String>,
    pub source: Option<String>,
}

/// Where the startup rule comes from, given the store's `swap.saved` flag: `Some(true)` our saved
/// rule, `Some(false)` nothing (cleared with "Clear saved rules", so Character Swap's old save
/// doesn't come back either), `None` (never saved) Character Swap's save, if it left one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SavedOrigin {
    Ours,
    Nothing,
    CharacterSwap,
}

pub fn saved_origin(flag: Option<bool>) -> SavedOrigin {
    match flag {
        Some(true) => SavedOrigin::Ours,
        Some(false) => SavedOrigin::Nothing,
        None => SavedOrigin::CharacterSwap,
    }
}

fn hex_u64(s: &str) -> Option<u64> {
    let s = s.trim();
    let h = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    u64::from_str_radix(h, 16).ok()
}

/// `0xHASH:0xVARIANT,...` (how a saved item list is written), sorted.
pub fn parse_item_pairs(s: &str) -> Vec<(u32, u32)> {
    let mut v: Vec<(u32, u32)> = s
        .split(',')
        .filter_map(|p| {
            let (h, var) = p.split_once(':')?;
            Some((hex_u64(h)? as u32, hex_u64(var)? as u32))
        })
        .collect();
    v.sort_unstable();
    v
}

/// Whether a saved target covers every ped (`all:...` as saved, or `*` / `*-name` by hand).
pub fn targets_all_peds(from: &str) -> bool {
    let f = from.trim();
    f.starts_with("all:") || f == "*" || f.starts_with("*-")
}

/// Whether a saved rule is one that 0.3.3 to 0.3.6 saved on their own when an Appearance Menu
/// preset was picked: a rule with no saver recorded that either is exactly one of the player's
/// presets (`presets`: model, 0 for clothes only, and its pieces) or forces a list of pieces on
/// every ped. Those made every character look like the preset after a restart.
pub fn is_preset_autosave(saved: &SavedSwap, presets: &[(u64, Vec<(u32, u32)>)]) -> bool {
    if saved.source.is_some() {
        return false;
    }
    let to = saved.to.as_deref().and_then(hex_u64);
    let items = match saved.clothing_kind.as_deref() {
        Some("items") => saved.clothing_val.as_deref().map(parse_item_pairs).unwrap_or_default(),
        _ => Vec::new(),
    };
    let kind = saved.clothing_kind.as_deref();
    let matches_preset = to.is_some_and(|to| {
        presets.iter().any(|(model, pieces)| {
            let mut pieces = pieces.clone();
            pieces.sort_unstable();
            if pieces.is_empty() {
                // A preset with no pieces was saved as the model's default outfit.
                *model == to && matches!(kind, Some("model_default") | None)
            } else {
                (*model == 0 || *model == to) && kind == Some("items") && pieces == items
            }
        })
    });
    let everyone_forced = saved.from.as_deref().is_some_and(targets_all_peds) && !items.is_empty();
    matches_preset || everyone_forced
}

/// `text` (a config file) with `key = value` set in its `[mod]` table: the existing line replaced,
/// or a new one added at the end of the table (a `[mod]` table is added when there is none).
/// Everything else, comments included, is kept.
pub fn set_mod_key(text: &str, key: &str, value: &str) -> String {
    let line_new = alloc::format!("{key} = {value}");
    let mut out: Vec<String> = Vec::new();
    let mut in_mod = false;
    let mut seen_mod = false;
    let mut done = false;
    // Index just after the last non-blank line of the [mod] table (where a new key goes).
    let mut insert_at: Option<usize> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_mod = line[1..line.len() - 1].trim().eq_ignore_ascii_case("mod");
            if in_mod {
                seen_mod = true;
                insert_at = Some(out.len() + 1);
            }
            out.push(String::from(raw));
            continue;
        }
        if in_mod && !done && !line.starts_with('#') {
            if let Some((k, _)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    out.push(line_new.clone());
                    done = true;
                    continue;
                }
            }
        }
        out.push(String::from(raw));
        if in_mod && !line.is_empty() {
            insert_at = Some(out.len());
        }
    }
    if !done {
        match (seen_mod, insert_at) {
            (true, Some(at)) => out.insert(at, line_new),
            _ => {
                if out.last().is_some_and(|l| !l.trim().is_empty()) {
                    out.push(String::new());
                }
                out.push(String::from("[mod]"));
                out.push(line_new);
            }
        }
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn s(v: &str) -> Option<String> {
        Some(String::from(v))
    }

    const JASON: &str = "0x000000000000BEEF";
    const PRESET_MODEL: u64 = 0x1234_5678_9ABC;

    fn preset_rule(from: &str) -> SavedSwap {
        SavedSwap {
            enabled: true,
            from: s(from),
            to: s("0x0000123456789ABC"),
            clothing_kind: s("items"),
            clothing_val: s("0x00000002:0x00000000,0x00000001:0x0000000A"),
            source: None,
        }
    }

    fn presets() -> Vec<(u64, Vec<(u32, u32)>)> {
        vec![(PRESET_MODEL, vec![(1, 10), (2, 0)])]
    }

    #[test]
    fn preset_put_on_everyone_by_an_old_version_is_dropped() {
        let r = preset_rule(&alloc::format!("all:{JASON}"));
        assert!(is_preset_autosave(&r, &presets()));
        // Even when the preset file is gone: every ped forced into a list of pieces.
        assert!(is_preset_autosave(&r, &[]));
    }

    #[test]
    fn preset_on_one_model_matching_a_preset_is_dropped() {
        let r = preset_rule(&alloc::format!("one:{JASON}"));
        assert!(is_preset_autosave(&r, &presets()));
        // Clothes-only preset (model 0) with the same pieces.
        assert!(is_preset_autosave(&r, &[(0, vec![(2, 0), (1, 10)])]));
        // Different pieces: not a preset, and only one model: kept.
        assert!(!is_preset_autosave(&r, &[(PRESET_MODEL, vec![(1, 10)])]));
    }

    #[test]
    fn rules_saved_on_purpose_are_kept() {
        let mut r = preset_rule(&alloc::format!("all:{JASON}"));
        r.source = s("save");
        assert!(!is_preset_autosave(&r, &presets()));
        r.source = s("copy_nearest");
        assert!(!is_preset_autosave(&r, &presets()));
    }

    #[test]
    fn old_model_swaps_without_a_saver_are_kept() {
        // Everyone except Jason -> Mandy in Mandy's default outfit (Save settings in 0.3.2).
        let r = SavedSwap {
            enabled: true,
            from: s(&alloc::format!("all:{JASON}")),
            to: s("0x00000000000000AA"),
            clothing_kind: s("model_default"),
            clothing_val: None,
            source: None,
        };
        assert!(!is_preset_autosave(&r, &presets()));
        // Copy nearest NPC in 0.3.2: the player's model, a list of pieces.
        let r = preset_rule(&alloc::format!("one:{JASON}"));
        assert!(!is_preset_autosave(&r, &[]));
    }

    #[test]
    fn piece_less_preset_matches_the_default_outfit() {
        let r = SavedSwap {
            enabled: true,
            from: s("models:0x01,0x02"),
            to: s("0x0000123456789ABC"),
            clothing_kind: s("model_default"),
            ..Default::default()
        };
        assert!(is_preset_autosave(&r, &[(PRESET_MODEL, vec![])]));
        assert!(!is_preset_autosave(&r, &[(0, vec![])]));
    }

    #[test]
    fn cleared_rules_stay_cleared() {
        assert_eq!(saved_origin(Some(true)), SavedOrigin::Ours);
        assert_eq!(saved_origin(Some(false)), SavedOrigin::Nothing);
        assert_eq!(saved_origin(None), SavedOrigin::CharacterSwap);
    }

    #[test]
    fn all_peds_targets() {
        assert!(targets_all_peds("all:"));
        assert!(targets_all_peds("all:0x01"));
        assert!(targets_all_peds("*"));
        assert!(targets_all_peds("*-jason"));
        assert!(!targets_all_peds("one:0x01"));
        assert!(!targets_all_peds("vehicles:"));
    }

    #[test]
    fn set_mod_key_replaces_the_line() {
        let t = "# c\n[keys]\nmenu = \"F8\"\n\n[mod]\n# remember = true\nremember = true\nfrom = \"*\"\n";
        let out = set_mod_key(t, "remember", "false");
        assert_eq!(out, "# c\n[keys]\nmenu = \"F8\"\n\n[mod]\n# remember = true\nremember = false\nfrom = \"*\"\n");
    }

    #[test]
    fn set_mod_key_adds_to_the_mod_table() {
        let t = "[mod]\nfrom = \"*\"\n\n[other]\nremember = true\n";
        let out = set_mod_key(t, "remember", "false");
        assert_eq!(out, "[mod]\nfrom = \"*\"\nremember = false\n\n[other]\nremember = true\n");
    }

    #[test]
    fn set_mod_key_adds_a_mod_table() {
        assert_eq!(set_mod_key("", "remember", "true"), "[mod]\nremember = true\n");
        assert_eq!(set_mod_key("[keys]\nmenu = \"F8\"", "remember", "true"), "[keys]\nmenu = \"F8\"\n\n[mod]\nremember = true\n");
    }

    #[test]
    fn item_pairs_parse_sorted() {
        assert_eq!(parse_item_pairs("0x02:0x00, 0x01:0x0A,junk"), vec![(1, 10), (2, 0)]);
    }
}
