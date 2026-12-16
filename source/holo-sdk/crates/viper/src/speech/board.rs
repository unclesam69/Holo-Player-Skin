//! The speech queue: one line at a time per ped, priorities, cooldowns and spam guards. Pure
//! bookkeeping over timestamps (ms), so it is tested off the game.

use alloc::vec::Vec;

use super::{Line, PedKey, Priority};

/// How a line is on screen; decided when it is first drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    /// Not drawn yet.
    Undecided,
    Bubble,
    Subtitle,
    /// Not shown at all (an ambient line from a ped out of sight); it still takes its time.
    Hidden,
}

/// A line being said.
#[derive(Clone, Debug)]
pub(crate) struct Active {
    pub(crate) line: Line,
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) shown: Shown,
    /// The bubble's opacity now (eased toward its target).
    pub(crate) alpha: f32,
    /// The last line-of-sight answer, and when it was asked.
    pub(crate) los: Option<bool>,
    pub(crate) los_at: u64,
    /// Probes in a row that found the head covered (it counts as covered from two on).
    pub(crate) los_misses: u8,
    /// A game subtitle standing in for the overlay (its id).
    pub(crate) game_subtitle: Option<u32>,
}

struct Speaker {
    key: PedKey,
    current: Option<Active>,
    queue: Vec<Line>,
    /// The next line may start at this time (a gap after the last one).
    next_ok: u64,
    /// An ambient line may start at this time (a longer quiet spell after any line).
    ambient_ok: u64,
    /// Texts said lately: `(hash, until)`.
    recent: Vec<(u32, u64)>,
}

/// The rules.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// Lines a ped keeps waiting.
    pub(crate) max_queue: usize,
    /// The pause between two lines of a ped.
    pub(crate) gap_ms: u64,
    /// How long a ped stays quiet before an ambient line, after any line.
    pub(crate) ambient_cooldown_ms: u64,
    /// The pause between any two ambient lines (all peds).
    pub(crate) ambient_gap_ms: u64,
    /// The same text from the same ped within this time is dropped.
    pub(crate) repeat_ms: u64,
    /// Peds tracked at once (ambient lines are dropped beyond it, others push out idle peds).
    pub(crate) max_speakers: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_queue: 4,
            gap_ms: 350,
            ambient_cooldown_ms: 25_000,
            ambient_gap_ms: 3_000,
            repeat_ms: 6_000,
            max_speakers: 48,
        }
    }
}

/// What became of a pushed line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pushed {
    Started,
    Queued,
    /// It cut the ped's current line short.
    Interrupted,
    Dropped(&'static str),
}

#[derive(Default)]
pub(crate) struct Board {
    speakers: Vec<Speaker>,
    last_ambient: Option<u64>,
    pub(crate) limits: Limits,
    /// Every line stays up at least this long (the player's `secs`).
    pub(crate) min_secs: f32,
}

fn fnv(s: &str) -> u32 {
    s.bytes().fold(0x811C_9DC5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193))
}

/// How long a line stays up (ms): what it asked for, or from its length (2 to 9 s), and at least
/// `min_secs`.
pub(crate) fn duration_ms(line: &Line, min_secs: f32) -> u64 {
    let auto = (1.5 + 0.055 * line.text.chars().count() as f32).clamp(2.0, 9.0);
    let secs = if line.secs > 0.0 { line.secs } else { auto };
    (secs.max(min_secs).clamp(0.5, 30.0) * 1000.0) as u64
}

impl Board {
    fn start(&mut self, i: usize, line: Line, now: u64) {
        let end = now + duration_ms(&line, self.min_secs);
        let ambient = line.priority == Priority::Ambient;
        let sp = &mut self.speakers[i];
        sp.recent.push((fnv(&line.text), now + self.limits.repeat_ms));
        sp.current = Some(Active {
            line,
            start: now,
            end,
            shown: Shown::Undecided,
            alpha: 0.0,
            los: None,
            los_at: 0,
            los_misses: 0,
            game_subtitle: None,
        });
        if ambient {
            self.last_ambient = Some(now);
        }
    }

    fn speaker(&mut self, key: PedKey) -> Option<usize> {
        if let Some(i) = self.speakers.iter().position(|s| s.key == key) {
            return Some(i);
        }
        if self.speakers.len() >= self.limits.max_speakers {
            let idle = self.speakers.iter().position(|s| s.current.is_none() && s.queue.is_empty())?;
            self.speakers.remove(idle);
        }
        self.speakers.push(Speaker {
            key,
            current: None,
            queue: Vec::new(),
            next_ok: 0,
            ambient_ok: 0,
            recent: Vec::new(),
        });
        Some(self.speakers.len() - 1)
    }

    /// Takes a line in: starts it, queues it, lets it cut the current one short, or drops it.
    pub(crate) fn push(&mut self, line: Line, now: u64, ambient_on: bool) -> Pushed {
        let ambient = line.priority == Priority::Ambient;
        if ambient {
            if !ambient_on {
                return Pushed::Dropped("ambient lines are off");
            }
            if self.last_ambient.is_some_and(|t| now < t + self.limits.ambient_gap_ms) {
                return Pushed::Dropped("another ambient line just started");
            }
            if self.speakers.len() >= self.limits.max_speakers && !self.speakers.iter().any(|s| s.key == line.ped) {
                return Pushed::Dropped("too many speakers");
            }
        }
        let Some(i) = self.speaker(line.ped) else {
            return Pushed::Dropped("too many speakers");
        };
        let h = fnv(&line.text);
        let sp = &mut self.speakers[i];
        sp.recent.retain(|&(_, until)| until > now);
        let said = |l: &Line| fnv(&l.text) == h && l.text == line.text;
        if sp.recent.iter().any(|&(r, _)| r == h) || sp.current.as_ref().is_some_and(|a| said(&a.line)) || sp.queue.iter().any(said) {
            return Pushed::Dropped("the ped just said that");
        }
        if ambient && (sp.current.is_some() || !sp.queue.is_empty() || now < sp.ambient_ok) {
            return Pushed::Dropped("the ped talked lately");
        }
        match &sp.current {
            None if sp.queue.is_empty() && now >= sp.next_ok => {
                self.start(i, line, now);
                Pushed::Started
            }
            Some(cur) if line.priority > cur.line.priority => {
                sp.current = None;
                self.start(i, line, now);
                Pushed::Interrupted
            }
            _ => {
                let q = &mut sp.queue;
                if q.len() >= self.limits.max_queue {
                    match q.last() {
                        Some(last) if last.priority < line.priority => {
                            q.pop();
                        }
                        _ => return Pushed::Dropped("the ped's queue is full"),
                    }
                }
                let at = q.iter().position(|l| l.priority < line.priority).unwrap_or(q.len());
                q.insert(at, line);
                Pushed::Queued
            }
        }
    }

    /// Ends lines whose time is up and starts waiting ones whose gap is over. Returns the lines
    /// that ended (so their game subtitles can be taken down).
    pub(crate) fn tick(&mut self, now: u64) -> Vec<Active> {
        let mut ended = Vec::new();
        for i in 0..self.speakers.len() {
            let sp = &mut self.speakers[i];
            if sp.current.as_ref().is_some_and(|a| now >= a.end) {
                let a = sp.current.take().unwrap();
                sp.next_ok = a.end + self.limits.gap_ms;
                sp.ambient_ok = a.end + self.limits.ambient_cooldown_ms;
                ended.push(a);
            }
            let sp = &mut self.speakers[i];
            if sp.current.is_none() && !sp.queue.is_empty() && now >= sp.next_ok {
                let line = sp.queue.remove(0);
                self.start(i, line, now);
            }
        }
        self.speakers
            .retain(|s| s.current.is_some() || !s.queue.is_empty() || now < s.ambient_ok || s.recent.iter().any(|&(_, u)| u > now));
        ended
    }

    /// Drops every line of one ped (the current one is returned).
    pub(crate) fn clear_ped(&mut self, key: PedKey, now: u64) -> Option<Active> {
        let sp = self.speakers.iter_mut().find(|s| s.key == key)?;
        sp.queue.clear();
        let a = sp.current.take();
        if let Some(a) = &a {
            sp.next_ok = now + self.limits.gap_ms;
            sp.ambient_ok = a.start.max(now.saturating_sub(1)) + self.limits.ambient_cooldown_ms.min(5_000);
        }
        a
    }

    /// Drops every line mod `sender` said (the current ones are returned).
    pub(crate) fn clear_sender(&mut self, sender: &str, now: u64) -> Vec<Active> {
        let mut out = Vec::new();
        for sp in &mut self.speakers {
            sp.queue.retain(|l| l.sender != sender);
            if sp.current.as_ref().is_some_and(|a| a.line.sender == sender) {
                out.extend(sp.current.take());
                sp.next_ok = now + self.limits.gap_ms;
            }
        }
        out
    }

    /// Drops everything (the current lines are returned).
    pub(crate) fn clear_all(&mut self) -> Vec<Active> {
        let out = self.speakers.iter_mut().filter_map(|s| s.current.take()).collect();
        self.speakers.clear();
        out
    }

    /// The lines being said now.
    pub(crate) fn active_mut(&mut self) -> impl Iterator<Item = &mut Active> {
        self.speakers.iter_mut().filter_map(|s| s.current.as_mut())
    }

    pub(crate) fn active(&self) -> impl Iterator<Item = &Active> {
        self.speakers.iter().filter_map(|s| s.current.as_ref())
    }

    /// Lines waiting, all peds.
    pub(crate) fn waiting(&self) -> usize {
        self.speakers.iter().map(|s| s.queue.len()).sum()
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.speakers.iter().all(|s| s.current.is_none() && s.queue.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::super::Mode;
    use super::*;

    fn line(ped: usize, text: &str, p: Priority) -> Line {
        Line {
            ped: (ped, 1),
            text: text.into(),
            name: alloc::string::String::new(),
            color: 0,
            icon: None,
            size: 1.0,
            secs: 2.0,
            mode: Mode::Auto,
            priority: p,
            sender: "m".into(),
        }
    }

    fn texts(b: &Board) -> Vec<&str> {
        b.active().map(|a| a.line.text.as_str()).collect()
    }

    #[test]
    fn one_line_at_a_time_then_the_queue_after_a_gap() {
        let mut b = Board::default();
        assert_eq!(b.push(line(1, "a", Priority::Normal), 0, true), Pushed::Started);
        assert_eq!(b.push(line(1, "b", Priority::Normal), 10, true), Pushed::Queued);
        assert_eq!(
            b.push(line(2, "c", Priority::Normal), 10, true),
            Pushed::Started,
            "another ped talks at once"
        );
        b.tick(1999);
        assert_eq!(texts(&b), ["a", "c"]);
        let ended = b.tick(2000);
        assert_eq!(ended.len(), 1, "a ended (c started at 10)");
        assert!(texts(&b).contains(&"c") && !texts(&b).contains(&"b"), "b waits for the gap");
        b.tick(2000 + b.limits.gap_ms);
        assert!(texts(&b).contains(&"b"));
        let a = b.active().find(|a| a.line.text == "b").unwrap();
        assert_eq!(a.end - a.start, 2000);
    }

    #[test]
    fn higher_priority_cuts_in_equal_waits_lower_queues_behind() {
        let mut b = Board::default();
        b.push(line(1, "low", Priority::Low), 0, true);
        assert_eq!(b.push(line(1, "hi", Priority::High), 100, true), Pushed::Interrupted);
        assert_eq!(texts(&b), ["hi"]);
        assert_eq!(b.push(line(1, "n1", Priority::Normal), 200, true), Pushed::Queued);
        assert_eq!(
            b.push(line(1, "h2", Priority::High), 300, true),
            Pushed::Queued,
            "equal priority waits"
        );
        assert_eq!(b.push(line(1, "n2", Priority::Normal), 300, true), Pushed::Queued);
        // Queue order: h2 (high) before n1, n2.
        b.tick(2100);
        b.tick(2100 + 350);
        assert_eq!(texts(&b), ["h2"]);
    }

    #[test]
    fn full_queue_drops_or_replaces_the_lowest() {
        let mut b = Board::default();
        b.push(line(1, "cur", Priority::High), 0, true);
        for i in 0..4 {
            assert_eq!(b.push(line(1, &alloc::format!("q{i}"), Priority::Low), 1, true), Pushed::Queued);
        }
        assert_eq!(
            b.push(line(1, "more", Priority::Low), 2, true),
            Pushed::Dropped("the ped's queue is full")
        );
        assert_eq!(b.push(line(1, "urgent", Priority::Normal), 2, true), Pushed::Queued);
        assert_eq!(b.waiting(), 4);
    }

    #[test]
    fn repeats_are_dropped() {
        let mut b = Board::default();
        assert_eq!(b.push(line(1, "hey", Priority::Normal), 0, true), Pushed::Started);
        for t in [16, 33, 50] {
            assert_eq!(
                b.push(line(1, "hey", Priority::Normal), t, true),
                Pushed::Dropped("the ped just said that")
            );
        }
        b.tick(2000);
        assert_eq!(
            b.push(line(1, "hey", Priority::Normal), 3000, true),
            Pushed::Dropped("the ped just said that")
        );
        b.tick(6001);
        assert_eq!(
            b.push(line(1, "hey", Priority::Normal), 6001, true),
            Pushed::Started,
            "after the repeat window"
        );
        assert_eq!(
            b.push(line(2, "hey", Priority::Normal), 6001, true),
            Pushed::Started,
            "another ped may say it"
        );
    }

    #[test]
    fn ambient_cooldowns() {
        let mut b = Board::default();
        assert_eq!(
            b.push(line(1, "chat", Priority::Ambient), 0, false),
            Pushed::Dropped("ambient lines are off")
        );
        assert_eq!(b.push(line(1, "chat", Priority::Ambient), 0, true), Pushed::Started);
        assert_eq!(
            b.push(line(2, "chat2", Priority::Ambient), 1000, true),
            Pushed::Dropped("another ambient line just started")
        );
        assert_eq!(b.push(line(2, "chat2", Priority::Ambient), 3000, true), Pushed::Started);
        // Ambient never queues and never interrupts; anything else interrupts it.
        assert_eq!(
            b.push(line(1, "chat3", Priority::Ambient), 6500, true),
            Pushed::Dropped("the ped talked lately")
        );
        assert_eq!(b.push(line(2, "story", Priority::Low), 3100, true), Pushed::Interrupted);
        // Ped 1's line ended at 2000: quiet until 27000 for chatter, but normal lines go.
        b.tick(10_000);
        assert_eq!(
            b.push(line(1, "chat4", Priority::Ambient), 10_000, true),
            Pushed::Dropped("the ped talked lately")
        );
        assert_eq!(b.push(line(1, "line", Priority::Normal), 10_000, true), Pushed::Started);
        b.tick(12_000);
        assert_eq!(b.push(line(1, "chat5", Priority::Ambient), 12_001 + 25_000, true), Pushed::Started);
    }

    #[test]
    fn clears() {
        let mut b = Board::default();
        b.push(line(1, "a", Priority::Normal), 0, true);
        b.push(line(1, "b", Priority::Normal), 0, true);
        let mut other = line(2, "c", Priority::Normal);
        other.sender = "n".into();
        b.push(other, 0, true);
        assert!(b.clear_ped((1, 1), 5).is_some());
        assert_eq!(texts(&b), ["c"]);
        assert_eq!(b.waiting(), 0);
        assert_eq!(b.clear_sender("n", 5).len(), 1);
        assert!(b.is_idle());
    }

    #[test]
    fn durations() {
        let mut l = line(1, "short", Priority::Normal);
        l.secs = 0.0;
        assert_eq!(duration_ms(&l, 0.0), 2000);
        l.text = "x".repeat(400);
        assert_eq!(duration_ms(&l, 0.0), 9000);
        l.secs = 3.0;
        assert_eq!(duration_ms(&l, 5.0), 5000, "the player's minimum");
        l.secs = 100.0;
        assert_eq!(duration_ms(&l, 0.0), 30_000);
    }

    #[test]
    fn idle_speakers_are_forgotten() {
        let mut b = Board::default();
        b.push(line(1, "a", Priority::Normal), 0, true);
        b.tick(2000);
        b.tick(40_000);
        assert!(b.speakers.is_empty());
    }
}
