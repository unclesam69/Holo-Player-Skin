//! Body shape: muscle and weight, set by swapping the game's body-shape pieces.
//!
//! The game has no body morph sliders we can drive yet. What it has are *pieces* of two kinds,
//! `bodyshapemuscle` (kind `0x0FB7213C`) and `bodyshapeweight` (kind `0x2F4A4518`): each piece is
//! one fixed look (one variant), worn like clothes. A "slider" here is a step: step 0 leaves the
//! body alone, step *n* wears the *n*-th piece of that kind.
//!
//! The lists below come from the game's piece table (found by Prince Sora's request, see the
//! changelog). Their order is the table's (by hash), NOT by how strong the look is: nobody has
//! sorted them by effect yet. Reorder the lists once someone has tried each step in game; nothing
//! else needs to change.
//!
//! A piece only fits some rigs (male, female, ...): [`plan`] takes the nearest step whose piece
//! the character accepts, so one setting works for every character.

use alloc::vec::Vec;

use viper::appearance::Item;

/// The `bodyshapemuscle` pieces.
pub const MUSCLE: [u32; 11] = [
    0x53F4_F9B8,
    0x75D9_6B01,
    0x900F_9E51,
    0xA126_4612,
    0xB452_EB93,
    0xB49B_8869,
    0xB94A_92DF,
    0xC9E0_B64B,
    0xD181_2C67,
    0xDBAE_3055,
    0xF63C_6E35,
];

/// The `bodyshapeweight` pieces.
pub const WEIGHT: [u32; 21] = [
    0x00CC_9F4B,
    0x029A_864C,
    0x14E8_A1E0,
    0x1682_8A7A,
    0x1BD1_12A7,
    0x271C_ACA6,
    0x2DBD_62D3,
    0x31C1_E632,
    0x36FA_D0FE,
    0x4F4D_FE20,
    0x4F4E_A24F,
    0x5FA9_4A74,
    0x656A_50C6,
    0x6624_CB13,
    0x810A_E21C,
    0x87C3_7056,
    0x9756_90C4,
    0xC017_7E17,
    0xC867_9107,
    0xDB2F_3AF2,
    0xEDEC_524E,
];

/// The variants to try for a piece, best first: the game's usual one (each of these pieces has a
/// single variant, not yet confirmed to be this one), then the first.
pub const VARIANTS: [u32; 2] = [0x44E2_1C90, 0];

/// The two things a body has a slider for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Muscle,
    Weight,
}

impl Axis {
    pub fn pieces(self) -> &'static [u32] {
        match self {
            Axis::Muscle => &MUSCLE,
            Axis::Weight => &WEIGHT,
        }
    }
}

/// A choice for each axis: `0` leaves it alone, `n` wears the `n`-th piece (1-based).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    pub muscle: u8,
    pub weight: u8,
}

impl Shape {
    pub const NONE: Shape = Shape { muscle: 0, weight: 0 };

    pub fn is_none(self) -> bool {
        self == Self::NONE
    }

    pub fn step(self, axis: Axis) -> u8 {
        match axis {
            Axis::Muscle => self.muscle,
            Axis::Weight => self.weight,
        }
    }

    pub fn with_step(mut self, axis: Axis, step: u8) -> Shape {
        let step = step.min(axis.pieces().len() as u8);
        match axis {
            Axis::Muscle => self.muscle = step,
            Axis::Weight => self.weight = step,
        }
        self
    }

    /// The same shape one step further on `axis` (after the last comes 0 again).
    pub fn next(self, axis: Axis) -> Shape {
        let len = axis.pieces().len();
        self.with_step(axis, ((self.step(axis) as usize + 1) % (len + 1)) as u8)
    }

    /// Both steps kept inside their lists.
    pub fn clamped(self) -> Shape {
        Shape { muscle: self.muscle.min(MUSCLE.len() as u8), weight: self.weight.min(WEIGHT.len() as u8) }
    }
}

/// What a step is called in the menu.
pub fn label(axis: Axis, step: u8) -> alloc::string::String {
    use alloc::format;
    let len = axis.pieces().len();
    if step == 0 {
        crate::TR.t("body.unchanged")
    } else {
        crate::TR.f("body.style", &[("step", &format!("{step}")), ("count", &format!("{len}"))])
    }
}

/// Whether `hash` is one of the body-shape pieces.
pub fn is_piece(hash: u32) -> bool {
    MUSCLE.contains(&hash) || WEIGHT.contains(&hash)
}

/// The piece for `step` of `table`, or the nearest step whose piece `fit` accepts (it gets the
/// piece's hash and returns the item to wear, or `None` when the character can't wear it).
/// Looks at the step itself first, then the one before, the one after, and so on outwards.
pub fn pick(table: &[u32], step: u8, mut fit: impl FnMut(u32) -> Option<Item>) -> Option<Item> {
    if step == 0 || table.is_empty() {
        return None;
    }
    let centre = (step as usize - 1).min(table.len() - 1);
    for d in 0..table.len() {
        if let Some(i) = centre.checked_sub(d) {
            if let Some(item) = fit(table[i]) {
                return Some(item);
            }
        }
        if d > 0 && centre + d < table.len() {
            if let Some(item) = fit(table[centre + d]) {
                return Some(item);
            }
        }
    }
    None
}

/// The items a character should wear to have `shape`, starting from what it wears now.
///
/// * `strip`: take every body-shape piece off (the shape is ignored).
/// * otherwise, for each axis with a step, the character's pieces of that axis are replaced by the
///   one `fit` accepts nearest to the step; an axis at step 0 is left as it is.
///
/// `None` when the character already wears exactly that.
pub fn plan(
    current: &[Item],
    shape: Shape,
    strip: bool,
    mut fit: impl FnMut(u32) -> Option<Item>,
) -> Option<Vec<Item>> {
    let mut items: Vec<Item> = current.to_vec();
    if strip {
        items.retain(|i| !is_piece(i.hash));
    } else {
        for axis in [Axis::Muscle, Axis::Weight] {
            let step = shape.step(axis);
            if step == 0 {
                continue;
            }
            let table = axis.pieces();
            if let Some(chosen) = pick(table, step, &mut fit) {
                items.retain(|i| !table.contains(&i.hash));
                items.push(chosen);
            }
        }
    }
    let key = |v: &[Item]| {
        let mut k: Vec<(u32, u32)> = v.iter().map(|i| (i.hash, i.variant)).collect();
        k.sort_unstable();
        k
    };
    (key(&items) != key(current)).then_some(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(hash: u32) -> Item {
        Item { hash, variant: VARIANTS[0] }
    }

    #[test]
    fn lists_have_the_reported_sizes_and_no_repeats() {
        assert_eq!(MUSCLE.len(), 11);
        assert_eq!(WEIGHT.len(), 21);
        let mut all: Vec<u32> = MUSCLE.iter().chain(&WEIGHT).copied().collect();
        all.sort_unstable();
        let n = all.len();
        all.dedup();
        assert_eq!(all.len(), n, "a piece is in the lists twice");
    }

    #[test]
    fn steps_cycle_through_none_and_every_piece() {
        let mut s = Shape::NONE;
        for want in 1..=MUSCLE.len() as u8 {
            s = s.next(Axis::Muscle);
            assert_eq!(s.muscle, want);
        }
        s = s.next(Axis::Muscle);
        assert_eq!(s, Shape::NONE);
        assert_eq!(Shape::NONE.with_step(Axis::Weight, 200).weight, WEIGHT.len() as u8);
    }

    #[test]
    fn pick_takes_the_step_then_the_nearest_piece_that_fits() {
        let all = |h| Some(item(h));
        assert_eq!(pick(&MUSCLE, 3, all), Some(item(MUSCLE[2])));
        assert_eq!(pick(&MUSCLE, 0, all), None);
        // Only pieces 6 and 7 fit: step 5 (index 4) goes to the nearer one, the one before first.
        let only = |h: u32| (h == MUSCLE[5] || h == MUSCLE[6]).then(|| item(h));
        assert_eq!(pick(&MUSCLE, 5, only), Some(item(MUSCLE[5])));
        assert_eq!(pick(&MUSCLE, 11, only), Some(item(MUSCLE[6])));
        assert_eq!(pick(&MUSCLE, 1, |_| None), None);
    }

    #[test]
    fn plan_replaces_the_old_piece_and_keeps_the_clothes() {
        let shirt = Item { hash: 0x1234_5678, variant: 1 };
        let now = [shirt, item(MUSCLE[0]), item(WEIGHT[0])];
        let shape = Shape { muscle: 4, weight: 0 };
        let out = plan(&now, shape, false, |h| Some(item(h))).unwrap();
        assert!(out.contains(&shirt));
        assert!(out.contains(&item(MUSCLE[3])));
        assert!(!out.contains(&item(MUSCLE[0])));
        // The weight step is 0: that piece stays.
        assert!(out.contains(&item(WEIGHT[0])));
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn plan_is_none_when_nothing_changes() {
        let now = [item(MUSCLE[3])];
        assert_eq!(plan(&now, Shape { muscle: 4, weight: 0 }, false, |h| Some(item(h))), None);
        assert_eq!(plan(&now, Shape::NONE, false, |h| Some(item(h))), None);
        // A character that can't wear any piece stays as it is.
        assert_eq!(plan(&[], Shape { muscle: 2, weight: 2 }, false, |_| None), None);
    }

    #[test]
    fn strip_takes_every_piece_off_and_nothing_else() {
        let shirt = Item { hash: 0x1234_5678, variant: 1 };
        let now = [shirt, item(MUSCLE[2]), item(WEIGHT[7])];
        assert_eq!(plan(&now, Shape::NONE, true, |_| None), Some(vec![shirt]));
        assert_eq!(plan(&[shirt], Shape::NONE, true, |_| None), None);
    }
}
