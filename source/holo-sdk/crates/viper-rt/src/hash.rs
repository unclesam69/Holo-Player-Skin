//! The game's name hash.
//!
//! Weapons, item definitions and many other game names are keyed by "one-at-a-time" hashing of the
//! lower-cased name (`WEAPON_PISTOL` = `0x1B06D571`). The game's own string hash lower-cases through
//! a table first, so names are case-insensitive; a weapon item's definition hash and the weapon-info
//! hash are this value. Model archetypes are **not**: they use a 64-bit
//! hash whose function is not known, so models are referred to by their hash value.

/// One-at-a-time hash of `s`, ASCII-lower-cased first. Usable in `const` context.
pub const fn joaat(s: &str) -> u32 {
    let b = s.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < b.len() {
        h = h.wrapping_add(b[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

#[cfg(test)]
mod tests {
    use super::joaat;

    #[test]
    fn known_values() {
        assert_eq!(joaat(""), 0);
        assert_eq!(joaat("WEAPON_PISTOL"), 0x1B06_D571);
        assert_eq!(joaat("weapon_pistol"), 0x1B06_D571);
        assert_eq!(joaat("WEAPON_UNARMED"), 0xA271_9263);
        assert_eq!(joaat("weapon"), 0xE68A_4A98);
        // Values the game's weapon tables use (32-bit, case-insensitive).
        for (name, h) in [
            ("WEAPON_CARBINERIFLE", 0x83BF_0278),
            ("WEAPON_ASSAULTRIFLE", 0xBFEF_FF6D),
            ("WEAPON_PUMPSHOTGUN", 0x1D07_3A89),
            ("WEAPON_SMG", 0x2BE6_766B),
            ("WEAPON_KNIFE", 0x99B5_07EA),
            ("WEAPON_MICROSMG", 0x1353_2244),
            ("WEAPON_SNIPERRIFLE", 0x05FC_3C11),
            ("WEAPON_RPG", 0xB1CA_77B1),
            ("WEAPON_GRENADE", 0x93E2_20BD),
            ("WEAPON_MINIGUN", 0x42BF_8A85),
            ("WEAPON_PETROLCAN", 0x34A6_7B97),
            ("WEAPON_FIREEXTINGUISHER", 0x060E_C506),
        ] {
            assert_eq!(joaat(name), h, "{name}");
        }
        const AT_COMPILE_TIME: u32 = joaat("WEAPON_PISTOL");
        assert_eq!(AT_COMPILE_TIME, 0x1B06_D571);
    }
}
