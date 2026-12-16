//! Text layout for the speech movie, done here rather than in ActionScript: the movie only places
//! fields and never measures text (measuring and resizing text in a menu movie once ended in a D3D
//! device-removed crash). Widths come from the embedded font's advance table.

use alloc::string::String;
use alloc::vec::Vec;

use super::metrics::{BOLD, CHARS, REGULAR};

/// Body text size (px at scale 1).
pub(crate) const TEXT_PX: f32 = 20.0;
/// Name tag size.
pub(crate) const NAME_PX: f32 = 17.0;
/// One line's height per px of font size (DejaVu Sans ascent + descent).
pub(crate) const LINE: f32 = 1.17;
/// Padding inside the box.
pub(crate) const PAD: f32 = 10.0;
/// The widest bubble and subtitle box (px at scale 1).
pub(crate) const BUBBLE_W: f32 = 360.0;
pub(crate) const SUBTITLE_W: f32 = 900.0;
/// Lines of text at most (then "…").
pub(crate) const BUBBLE_LINES: usize = 4;
pub(crate) const SUBTITLE_LINES: usize = 2;
/// Flash draws a text field's text 2 px in from each side.
const GUTTER: f32 = 2.0;

fn ceil(x: f32) -> f32 {
    let t = x as i32 as f32;
    if t < x {
        t + 1.0
    } else {
        t
    }
}

fn advance(c: char, bold: bool) -> u16 {
    let t = if bold { &BOLD } else { &REGULAR };
    match CHARS.binary_search(&(c as u32)) {
        Ok(i) => t[i],
        Err(_) => t[CHARS.binary_search(&('?' as u32)).unwrap_or(0)],
    }
}

/// Width of `s` at `px` (no gutter).
pub(crate) fn width(s: &str, bold: bool, px: f32) -> f32 {
    s.chars().map(|c| advance(c, bold) as f32).sum::<f32>() * px / 2048.0
}

/// The text as the movie can draw it: characters outside the embedded set become `?`, runs of
/// white space (line breaks and tabs too) one space.
pub(crate) fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if core::mem::take(&mut space) {
            out.push(' ');
        }
        out.push(if CHARS.binary_search(&(c as u32)).is_ok() { c } else { '?' });
    }
    out
}

/// Breaks `text` into lines no wider than `max_w` at `px`, at spaces (a word wider than a line is
/// cut), at most `max_lines`; the last line ends in "…" when text was left over.
pub(crate) fn wrap(text: &str, max_w: f32, px: f32, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut overflow = false;
    'words: for word in text.split(' ').filter(|w| !w.is_empty()) {
        let joined = if cur.is_empty() {
            String::from(word)
        } else {
            alloc::format!("{cur} {word}")
        };
        if width(&joined, false, px) <= max_w {
            cur = joined;
            continue;
        }
        if !cur.is_empty() {
            lines.push(core::mem::take(&mut cur));
            if lines.len() == max_lines {
                overflow = true;
                break;
            }
        }
        // The word alone, cut where it doesn't fit.
        for c in word.chars() {
            let mut t = cur.clone();
            t.push(c);
            if width(&t, false, px) > max_w && !cur.is_empty() {
                lines.push(core::mem::take(&mut cur));
                if lines.len() == max_lines {
                    overflow = true;
                    break 'words;
                }
                cur.push(c);
            } else {
                cur = t;
            }
        }
    }
    if !overflow && !cur.is_empty() {
        lines.push(cur);
    }
    if overflow {
        if let Some(last) = lines.last_mut() {
            while !last.is_empty() && width(&alloc::format!("{last}…"), false, px) > max_w {
                last.pop();
            }
            let t = last.trim_end().len();
            last.truncate(t);
            last.push('…');
        }
    }
    lines
}

/// A laid-out box (px at scale 1): the box is `w` x `h`, the name (if any) on the first row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Boxed {
    /// The name tag (icon first), or empty.
    pub(crate) name: String,
    /// The text, lines joined by `\r` (a text field's line break).
    pub(crate) text: String,
    pub(crate) lines: usize,
    pub(crate) w: f32,
    pub(crate) h: f32,
    /// The name row's height (0 without a name).
    pub(crate) name_h: f32,
}

/// Lays out a line: `name` (already with its icon) over the wrapped `text`, inside `max_w`.
pub(crate) fn layout(name: &str, text: &str, max_w: f32, max_lines: usize) -> Boxed {
    let inner = max_w - 2.0 * PAD;
    let lines = wrap(text, inner, TEXT_PX, max_lines);
    let mut name = String::from(name);
    while !name.is_empty() && width(&name, true, NAME_PX) > inner {
        name.pop();
    }
    let text_w = lines.iter().map(|l| width(l, false, TEXT_PX)).fold(0.0f32, f32::max);
    let name_w = if name.is_empty() { 0.0 } else { width(&name, true, NAME_PX) };
    let name_h = if name.is_empty() { 0.0 } else { ceil(NAME_PX * LINE) + 2.0 };
    let n = lines.len().max(1);
    let w = ceil(text_w.max(name_w).max(40.0) + 2.0 * PAD + 2.0 * GUTTER);
    let h = ceil(2.0 * PAD + name_h + n as f32 * TEXT_PX * LINE + 2.0 * GUTTER);
    let mut text = String::new();
    for (i, l) in lines.iter().enumerate() {
        if i > 0 {
            text.push('\r');
        }
        text.push_str(l);
    }
    Boxed {
        name,
        text,
        lines: n,
        w,
        h,
        name_h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_follow_the_font() {
        // DejaVu Sans: 'i' is narrower than 'W'; bold is wider.
        assert!(width("i", false, 20.0) < width("W", false, 20.0));
        assert!(width("Marco", true, 20.0) > width("Marco", false, 20.0));
        // Space is 651/2048 em.
        assert!((width(" ", false, 2048.0) - 651.0).abs() < 0.01);
    }

    #[test]
    fn sanitize_keeps_latin_and_icons() {
        assert_eq!(sanitize("  Olá,\tamigo!\n\n¿Qué?  "), "Olá, amigo! ¿Qué?");
        assert_eq!(sanitize("★ ok… “q” — 你好"), "★ ok… “q” — ??");
        assert_eq!(sanitize("a|b\rc"), "a|b c");
    }

    #[test]
    fn wraps_at_spaces_within_width() {
        let t = "The quick brown fox jumps over the lazy dog and keeps running far away";
        let lines = wrap(t, 200.0, TEXT_PX, 10);
        assert!(lines.len() > 1);
        for l in &lines {
            assert!(width(l, false, TEXT_PX) <= 200.0, "{l}");
        }
        assert_eq!(lines.join(" "), t);
    }

    #[test]
    fn long_words_are_cut_and_overflow_ends_in_ellipsis() {
        let lines = wrap(&"x".repeat(200), 100.0, TEXT_PX, 3);
        assert_eq!(lines.len(), 3);
        assert!(lines[2].ends_with('…'));
        for l in &lines {
            assert!(width(l, false, TEXT_PX) <= 100.0, "{l}");
        }
        let lines = wrap(&"word ".repeat(100), 120.0, TEXT_PX, 2);
        assert_eq!(lines.len(), 2);
        assert!(lines[1].ends_with('…'));
    }

    #[test]
    fn box_sizes() {
        let a = layout("", "Hi", BUBBLE_W, BUBBLE_LINES);
        assert_eq!(a.name_h, 0.0);
        assert_eq!(a.lines, 1);
        assert!(a.w >= 40.0 + 2.0 * PAD);
        let b = layout("★ Marco", "Hi", BUBBLE_W, BUBBLE_LINES);
        assert!(b.h > a.h && b.name_h > 0.0);
        let c = layout("", &"long words here ".repeat(20), BUBBLE_W, BUBBLE_LINES);
        assert_eq!(c.lines, 4);
        assert!(c.w <= BUBBLE_W + 2.0 * GUTTER + 1.0, "{}", c.w);
        assert_eq!(c.text.matches('\r').count(), 3);
    }
}
