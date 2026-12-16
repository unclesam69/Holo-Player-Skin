//! The speech host: takes every mod's lines, keeps them on the [`Board`], and draws them through
//! one movie (`speech/speech.gfx`): bubbles projected over heads, and the subtitle line.
//!
//! The movie only places what it is given: per line a box, a name field and a text field, made
//! once (a pool), moved, scaled, faded and filled with text. No drawing, measuring or resizing of
//! text happens in it (see `layout.rs`).

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use viper_rt::bus;
use viper_rt::config::{SpeechMode, SpeechSettings};
use viper_rt::math::{self, Vec3};

use super::board::{Active, Board, Shown};
use super::layout::{self, Boxed};
use super::{Line, Mode, Priority, Wire};
use crate::camera::CameraView;
use crate::query::Hits;
use crate::scaleform::{Movie, MovieArg, MovieValue};
use crate::{Game, Ped};

static SPEECH_GFX: &[u8] = include_bytes!("../../speech/speech.gfx");

/// Bubbles drawn at once (the movie's pool has this many plus [`MAX_SUBTITLES`]).
pub(crate) const MAX_BUBBLES: usize = 8;
pub(crate) const MAX_SUBTITLES: usize = 2;
/// The bubble's tail under the box (px at scale 1; the movie draws the same).
const TAIL: f32 = 12.0;
/// Head bone to bubble tip (m).
const ABOVE_HEAD: f32 = 0.32;
/// Where the line of sight is aimed, above the head bone (m): a ped lying on the ground has its
/// head at ground level, and a ray grazing the ground there would count it as covered.
const LOS_ABOVE_HEAD: f32 = 0.25;
/// When the head bone can't be read: the ped's position to its head (m).
const HEAD_FALLBACK: f32 = 0.7;
/// How often a speaker's line of sight is checked, and how many probes a step may make.
const LOS_EVERY_MS: u64 = 400;
const LOS_PER_STEP: u32 = 2;
/// How often the screen (paused, cutscene, menus) is checked.
const SCREEN_EVERY_MS: u64 = 250;
/// Fades (ms).
const FADE_IN_MS: f32 = 150.0;
const FADE_OUT_MS: f32 = 400.0;
/// A bubble's opacity moves this much per ms toward its target (out of sight, too far).
const EASE_PER_MS: f32 = 1.0 / 250.0;

/// The game counts as paused (pause menu, map, loading) once its timer has stood still this long.
const PAUSED_AFTER_MS: u64 = 300;

/// Watches the game's timer (`GET_GAME_TIMER`), which stands still while the game is paused: the
/// pause menu's movie has no name of its own to look for.
#[derive(Default)]
pub(crate) struct PauseWatch {
    last: Option<u32>,
    since: u64,
}

impl PauseWatch {
    /// The game timer read at `now` (ms, real time); whether the game is paused.
    pub(crate) fn update(&mut self, game_ms: u32, now: u64) -> bool {
        if self.last != Some(game_ms) {
            self.last = Some(game_ms);
            self.since = now;
            return false;
        }
        now.saturating_sub(self.since) >= PAUSED_AFTER_MS
    }
}

/// Where a line goes once its speaker has been looked at.
pub(crate) fn decide(setting: SpeechMode, hint: Mode, ambient: bool, in_view: bool) -> Shown {
    let mode = match setting {
        SpeechMode::Bubble => Mode::Bubble,
        SpeechMode::Subtitle => Mode::Subtitle,
        SpeechMode::Auto => hint,
    };
    match mode {
        Mode::Bubble if in_view => Shown::Bubble,
        Mode::Bubble => Shown::Hidden,
        Mode::Subtitle if ambient && !in_view => Shown::Hidden,
        Mode::Subtitle => Shown::Subtitle,
        Mode::Auto if in_view => Shown::Bubble,
        Mode::Auto if ambient => Shown::Hidden,
        Mode::Auto => Shown::Subtitle,
    }
}

/// A bubble's opacity target: 0 off screen, behind cover or beyond `max` m; fading over the last
/// fifth of the distance.
pub(crate) fn bubble_target(dist: f32, max: f32, on_screen: bool, los: Option<bool>) -> f32 {
    if !on_screen || los == Some(false) || !(dist <= max) {
        return 0.0;
    }
    let edge = max * 0.8;
    if dist <= edge {
        1.0
    } else {
        ((max - dist) / (max - edge)).clamp(0.0, 1.0)
    }
}

/// The fade in at a line's start and out at its end.
pub(crate) fn time_alpha(now: u64, start: u64, end: u64) -> f32 {
    let a = now.saturating_sub(start) as f32 / FADE_IN_MS;
    let b = end.saturating_sub(now) as f32 / FADE_OUT_MS;
    a.min(b).clamp(0.0, 1.0)
}

/// `cur` eased toward `target` over `dt` ms.
pub(crate) fn approach(cur: f32, target: f32, dt: u64) -> f32 {
    let step = dt.min(1000) as f32 * EASE_PER_MS;
    if cur < target {
        (cur + step).min(target)
    } else {
        (cur - step).max(target)
    }
}

/// Bubble size by distance, in three steps (few glyph sizes for the font cache).
pub(crate) fn distance_step(dist: f32) -> f32 {
    if dist < 8.0 {
        1.0
    } else if dist < 16.0 {
        0.875
    } else {
        0.75
    }
}

/// Rounds a scale to 5 %.
fn quantize(s: f32) -> u32 {
    ((s * 20.0 + 0.5) as u32 * 5).clamp(25, 400)
}

/// A world point on the UI (px), with its depth along the view; `None` behind the camera or well
/// off screen.
pub(crate) fn project(view: &CameraView, ui_w: f32, ui_h: f32, p: Vec3) -> Option<(f32, f32, f32)> {
    let [right, fwd, up] = math::basis_of(view.rotation);
    let fov = if view.fov.is_finite() && view.fov > 1.0 && view.fov < 170.0 {
        view.fov
    } else {
        50.0
    };
    // tan(fov / 2) from the heading vector (-sin, cos, 0).
    let f = math::forward((fov * 0.5).to_radians());
    let tan_v = if f.y.abs() > 1e-4 { (f.x / f.y).abs() } else { 0.4663 };
    let tan_h = tan_v * ui_w / ui_h;
    let d = p - view.position;
    let depth = d.dot(fwd);
    if depth <= 0.35 {
        return None;
    }
    let nx = d.dot(right) / (depth * tan_h);
    let ny = d.dot(up) / (depth * tan_v);
    if !nx.is_finite() || !ny.is_finite() || nx.abs() > 1.05 || ny.abs() > 1.1 {
        return None;
    }
    Some(((0.5 + 0.5 * nx) * ui_w, (0.5 - 0.5 * ny) * ui_h, depth))
}

/// One line to draw.
struct Item {
    bubble: bool,
    x: f32,
    y: f32,
    scale: u32,
    alpha: f32,
    color: u32,
    boxed: Boxed,
    dist: f32,
    priority: Priority,
    start: u64,
}

impl Item {
    /// Its box on screen (`x0, y0, x1, y1`), tail included.
    fn rect(&self) -> (f32, f32, f32, f32) {
        let s = self.scale as f32 / 100.0;
        let tail = if self.bubble { TAIL } else { 0.0 };
        let w = self.boxed.w * s;
        let h = (self.boxed.h + tail) * s;
        (self.x - w / 2.0, self.y - h, self.x + w / 2.0, self.y)
    }
}

/// Moves bubbles up until none overlaps one nearer the camera (`items` nearest first).
fn unstack(items: &mut [Item]) {
    for i in 1..items.len() {
        for _ in 0..8 {
            let (ax0, ay0, ax1, ay1) = items[i].rect();
            let hit = items[..i]
                .iter()
                .map(Item::rect)
                .find(|&(x0, y0, x1, y1)| ax0 < x1 && x0 < ax1 && ay0 < y1 && y0 < ay1);
            match hit {
                Some((_, y0, _, _)) => items[i].y -= ay1 - y0 + 4.0,
                None => break,
            }
        }
    }
}

/// The movie's frame: one record per line (`\n`), fields by tab: kind (`b` bubble, `s`
/// subtitle), x, y (the tail's tip / the box's bottom centre), scale %, alpha %, colour, box
/// width, box height, name row height, name, text (lines split by `\r`).
fn frame(items: &[Item]) -> String {
    let mut s = String::new();
    for it in items {
        if !s.is_empty() {
            s.push('\n');
        }
        let _ = write!(
            s,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            if it.bubble { 'b' } else { 's' },
            it.x as i32,
            it.y as i32,
            it.scale,
            (it.alpha * 100.0) as u32,
            it.color,
            it.boxed.w as u32,
            it.boxed.h as u32,
            it.boxed.name_h as u32,
            it.boxed.name,
            it.boxed.text
        );
    }
    s
}

fn tag(line: &Line) -> String {
    let name = layout::sanitize(&line.name);
    match (line.icon, name.is_empty()) {
        (Some(i), true) => i.into(),
        (Some(i), false) => alloc::format!("{i} {name}"),
        (None, _) => name,
    }
}

/// The speech host's state (kept by every mod; only the elected one draws).
#[derive(Default)]
pub(crate) struct Host {
    pub(crate) board: Board,
    movie: Option<Movie>,
    failed: bool,
    shown: bool,
    /// The frame the movie has.
    spec: String,
    /// Whether this mod draws, and when that was last worked out.
    pub(crate) is_host: bool,
    pub(crate) host_at: u64,
    screen_at: u64,
    covered: Option<&'static str>,
    pause: PauseWatch,
    last: u64,
    /// Lines logged so far (the log goes quiet after [`LOG_LINES`]).
    logged: u32,
    report_at: u64,
    call_failed: bool,
    /// Bubble draws skipped since the last report: off screen, covered, too far, faded out.
    skipped: [u32; 4],
}

/// How often the host logs what it draws (until the log goes quiet).
const REPORT_EVERY_MS: u64 = 10_000;

/// Lines logged one by one before the log goes quiet.
const LOG_LINES: u32 = 60;

impl Host {
    /// A message from mod `sender`.
    pub(crate) fn take(&mut self, w: Wire, sender: &str, now: u64, cfg: &SpeechSettings) {
        if !cfg.enabled {
            return;
        }
        match w {
            Wire::Say(mut line) => {
                line.sender = sender.into();
                let ped = line.ped;
                let pushed = self.board.push(line, now, cfg.ambient);
                if self.is_host && self.logged < LOG_LINES {
                    self.logged += 1;
                    crate::log!("speech: line from {sender} on ped {:#x}/{}: {pushed:?}", ped.0, ped.1);
                }
            }
            Wire::Clear(k) => {
                if let Some(a) = self.board.clear_ped(k, now) {
                    end_game_subtitle(&a);
                }
            }
            Wire::ClearMod => {
                for a in self.board.clear_sender(sender, now) {
                    end_game_subtitle(&a);
                }
            }
        }
    }

    fn send(&mut self, g: &Game<'_>, spec: String) {
        if spec == self.spec {
            return;
        }
        let Some(m) = &self.movie else {
            self.spec = spec;
            return;
        };
        match m.call(g, "root.speech_frame", &[MovieArg::Str(&spec)]) {
            Ok(MovieValue::Int(n)) if n < 0 => {
                if !core::mem::replace(&mut self.call_failed, true) {
                    crate::log!(
                        "speech: the movie failed on the frame: {:?}; frame {spec:?}",
                        m.get(g, "root.speech_error")
                    );
                }
            }
            Ok(MovieValue::Int(n)) if self.logged < LOG_LINES && n > 0 && self.spec.is_empty() => {
                self.logged += 1;
                crate::log!("speech: drawing {n} line(s)");
                self.spec = spec;
            }
            Ok(_) => self.spec = spec,
            Err(e) => {
                if !core::mem::replace(&mut self.call_failed, true) {
                    crate::log!(
                        "speech: the movie didn't take the frame: {e} ({:?}); frame {spec:?}",
                        m.get(g, "root.speech_error")
                    );
                }
            }
        }
    }

    /// Makes sure the movie is loaded and on screen; `false` while it isn't (yet).
    fn movie_up(&mut self, g: &Game<'_>) -> bool {
        if self.failed {
            return false;
        }
        if self.movie.is_none() {
            match g.load_movie(SPEECH_GFX) {
                Ok(m) => {
                    crate::log!("speech: movie loaded (this mod draws every mod's speech lines)");
                    self.movie = Some(m);
                }
                Err(e) => {
                    crate::log!("speech: no movie ({e}); lines go to the game's subtitles");
                    self.failed = true;
                    return false;
                }
            }
        }
        let Some(m) = &mut self.movie else { return false };
        if !m.ready(g) {
            return false;
        }
        if !self.shown {
            crate::log!(
                "speech: movie ready (set up: {:?}, empty frame: {:?})",
                m.get(g, "root.speech_stage"),
                m.call(g, "root.speech_frame", &[MovieArg::Str("")])
            );
            if let Err(e) = m.show(g) {
                crate::log!("speech: movie can't be shown ({e}); lines go to the game's subtitles");
                self.failed = true;
                return false;
            }
            self.shown = true;
        }
        true
    }

    /// What covers the world now, if anything.
    fn covered_by(&mut self, g: &Game<'_>, now: u64) -> Option<&'static str> {
        if self.pause.update(crate::commands::game_timer(g), now) {
            return Some("game paused");
        }
        if g.cutscene_active() {
            return Some("cutscene");
        }
        if bus::any_menu_blocking(now) || g.state.borrow().prompt_open {
            return Some("menu");
        }
        None
    }

    /// One step on the home thread.
    pub(crate) fn step(&mut self, g: &Game<'_>, now: u64, cfg: &SpeechSettings) {
        let dt = if self.last == 0 { 0 } else { now.saturating_sub(self.last) };
        self.last = now;
        self.board.min_secs = cfg.secs;
        for a in self.board.tick(now) {
            end_game_subtitle(&a);
        }
        if !cfg.enabled || !self.is_host {
            for a in self.board.clear_all() {
                end_game_subtitle(&a);
            }
            self.send(g, String::new());
            return;
        }
        if self.board.is_idle() {
            self.send(g, String::new());
            return;
        }
        if now >= self.screen_at {
            self.screen_at = now + SCREEN_EVERY_MS;
            let was = self.covered;
            self.covered = self.covered_by(g, now);
            if was != self.covered && self.logged < LOG_LINES {
                self.logged += 1;
                crate::log!(
                    "speech: {}",
                    self.covered
                        .map_or("screen clear: lines shown".into(), |c| alloc::format!("hidden ({c})"))
                );
            }
        }
        let overlay = self.movie_up(g);
        if self.covered.is_some() {
            self.send(g, String::new());
            return;
        }
        let view = g.rendered_camera();
        // SAFETY: on the home thread inside the hook.
        let (ui_w, ui_h) = unsafe { viper_rt::ui::ui_size() }
            .filter(|&(w, h)| w.is_finite() && h.is_finite() && w >= 320.0 && h >= 240.0)
            .unwrap_or((1920.0, 1080.0));
        let ui_scale = (ui_h / 1080.0).clamp(0.5, 3.0);
        // The line of sight passes the player (or the player's car, from a chase camera).
        let player = g.player().ok();
        let skip = player.as_ref().map(|p| match p.vehicle() {
            Ok(Some(v)) => v.entity(),
            _ => p.entity(),
        });
        let mut gone: Vec<super::PedKey> = Vec::new();
        let mut probes = 0u32;
        let mut bubbles: Vec<Item> = Vec::new();
        let mut subs: Vec<Item> = Vec::new();
        for a in self.board.active_mut() {
            let Some(ped) = Ped::from_ptr(a.line.ped.0).filter(|p| p.slot == a.line.ped.1) else {
                gone.push(a.line.ped); // the ped is gone: its lines go
                continue;
            };
            let head = ped
                .head_position()
                .or_else(|_| ped.position().map(|p| p + Vec3::new(0.0, 0.0, HEAD_FALLBACK)));
            let Ok(head) = head else { continue };
            let anchor = head + Vec3::new(0.0, 0.0, ABOVE_HEAD);
            let proj = project(&view, ui_w, ui_h, anchor);
            let dist = head.distance(view.position);
            let near = dist <= cfg.distance;
            if proj.is_some() && near && (a.los.is_none() || now.saturating_sub(a.los_at) >= LOS_EVERY_MS) && probes < LOS_PER_STEP {
                probes += 1;
                a.los_at = now;
                let own_car = ped.vehicle().ok().flatten().map(|v| v.address());
                let clear = clear_line(g, view.position, head + Vec3::new(0.0, 0.0, LOS_ABOVE_HEAD), skip.as_ref(), own_car);
                a.los_misses = if clear { 0 } else { a.los_misses.saturating_add(1) };
                let los = Some(clear || (a.los_misses < 2 && a.los.is_some()));
                if a.los.is_some() && a.los != los && self.logged < LOG_LINES {
                    self.logged += 1;
                    crate::log!(
                        "speech: ped {:#x} {}",
                        a.line.ped.0,
                        if clear { "back in sight" } else { "out of sight (covered)" }
                    );
                }
                a.los = los;
            }
            if a.shown == Shown::Undecided {
                if proj.is_some() && near && a.los.is_none() {
                    continue; // look first (the probe budget ran out this step)
                }
                let in_view = proj.is_some() && near && a.los != Some(false);
                a.shown = decide(cfg.mode, a.line.mode, a.line.priority == Priority::Ambient, in_view);
                if self.logged < LOG_LINES {
                    self.logged += 1;
                    crate::log!(
                        "speech: ped {:#x} line shown as {:?} ({dist:.1} m, on screen {}, line of sight {:?})",
                        a.line.ped.0,
                        a.shown,
                        proj.is_some(),
                        a.los
                    );
                }
            }
            let fade = time_alpha(now, a.start, a.end);
            match a.shown {
                Shown::Bubble if overlay => {
                    let target = bubble_target(dist, cfg.distance, proj.is_some(), a.los);
                    a.alpha = if dt == 0 { target } else { approach(a.alpha, target, dt) };
                    let alpha = a.alpha * fade;
                    let Some((x, y, _)) = proj else {
                        self.skipped[0] += 1;
                        continue;
                    };
                    if alpha < 0.02 {
                        let k = if a.los == Some(false) {
                            1
                        } else if !near {
                            2
                        } else {
                            3
                        };
                        self.skipped[k] += 1;
                        continue;
                    }
                    let scale = quantize(cfg.size * a.line.size * ui_scale * distance_step(dist));
                    let boxed = layout::layout(
                        &tag(&a.line),
                        &layout::sanitize(&a.line.text),
                        layout::BUBBLE_W,
                        layout::BUBBLE_LINES,
                    );
                    bubbles.push(Item {
                        bubble: true,
                        x,
                        y,
                        scale,
                        alpha,
                        color: a.line.color,
                        boxed,
                        dist,
                        priority: a.line.priority,
                        start: a.start,
                    });
                }
                Shown::Bubble | Shown::Subtitle if !overlay => {
                    if a.game_subtitle.is_none() && !self.failed {
                        continue; // the movie is still loading
                    }
                    if a.game_subtitle.is_none() {
                        let name = layout::sanitize(&a.line.name);
                        let text = layout::sanitize(&a.line.text);
                        let s = if name.is_empty() { text } else { alloc::format!("{name}: {text}") };
                        let ms = a.end.saturating_sub(now).min(u32::MAX as u64) as u32;
                        a.game_subtitle = viper_rt::engine::gameui::show_subtitle(&s, ms);
                    }
                }
                Shown::Subtitle => {
                    let scale = quantize(cfg.size * a.line.size * ui_scale);
                    let boxed = layout::layout(
                        &tag(&a.line),
                        &layout::sanitize(&a.line.text),
                        layout::SUBTITLE_W,
                        layout::SUBTITLE_LINES,
                    );
                    subs.push(Item {
                        bubble: false,
                        x: ui_w / 2.0,
                        y: 0.0,
                        scale,
                        alpha: fade,
                        color: a.line.color,
                        boxed,
                        dist,
                        priority: a.line.priority,
                        start: a.start,
                    });
                }
                _ => {}
            }
        }
        for k in gone {
            if let Some(a) = self.board.clear_ped(k, now) {
                end_game_subtitle(&a);
            }
        }
        if !overlay {
            return;
        }
        bubbles.sort_by(|a, b| a.dist.total_cmp(&b.dist));
        bubbles.truncate(MAX_BUBBLES);
        unstack(&mut bubbles);
        // Subtitles: the most important two, the older one on top.
        subs.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.start.cmp(&b.start)));
        subs.truncate(MAX_SUBTITLES);
        subs.sort_by_key(|s| core::cmp::Reverse(s.start));
        let mut bottom = ui_h * 0.82;
        for s in &mut subs {
            s.y = bottom;
            bottom -= (s.boxed.h * s.scale as f32 / 100.0) + 6.0 * ui_scale;
        }
        bubbles.extend(subs);
        let spec = frame(&bubbles);
        self.send(g, spec);
        if now >= self.report_at && self.logged < LOG_LINES {
            self.report_at = now + REPORT_EVERY_MS;
            self.logged += 1;
            let (saying, waiting, drawn) = self.counts();
            let [off, covered, far, faded] = core::mem::take(&mut self.skipped);
            crate::log!(
                "speech: {saying} line(s) being said, {waiting} waiting, {drawn} drawn (bubble steps skipped: {off} off screen, {covered} covered, {far} far, {faded} fading); frame: {:?}",
                self.spec
            );
        }
    }

    /// What the host shows now, for the log: `(lines being said, waiting, drawn)`.
    pub(crate) fn counts(&self) -> (usize, usize, usize) {
        let drawn = if self.spec.is_empty() { 0 } else { self.spec.split('\n').count() };
        (self.board.active().count(), self.board.waiting(), drawn)
    }

    /// The mod stops (hot reload): takes every line down and lets the movie go.
    pub(crate) fn shutdown(&mut self, g: &Game<'_>) {
        for a in self.board.clear_all() {
            end_game_subtitle(&a);
        }
        self.send(g, String::new());
        if let Some(m) = self.movie.take() {
            m.release(g);
        }
    }
}

fn end_game_subtitle(a: &Active) {
    if let Some(id) = a.game_subtitle {
        viper_rt::engine::gameui::remove_subtitle(id);
    }
}

/// Whether nothing solid is between the camera and `to` (the map, vehicles, objects; peds don't
/// block, nor does the speaker's own car). A probe that fails counts as clear.
fn clear_line(g: &Game<'_>, from: Vec3, to: Vec3, skip: Option<&crate::Entity<'_>>, own_car: Option<usize>) -> bool {
    match g.raycast(from, to, Hits::MAP | Hits::VEHICLES | Hits::OBJECTS, skip) {
        Ok(Some(hit)) => hit.position.distance(to) < 0.6 || (own_car.is_some() && hit.entity.map(|e| e.address()) == own_car),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech::Line;
    use viper_rt::math::Rotation;

    #[test]
    fn modes() {
        use Shown::*;
        assert_eq!(decide(SpeechMode::Auto, Mode::Auto, false, true), Bubble);
        assert_eq!(
            decide(SpeechMode::Auto, Mode::Auto, false, false),
            Subtitle,
            "out of sight: subtitle"
        );
        assert_eq!(
            decide(SpeechMode::Auto, Mode::Auto, true, false),
            Hidden,
            "ambient out of sight: not shown"
        );
        assert_eq!(decide(SpeechMode::Auto, Mode::Subtitle, false, true), Subtitle, "the mod's hint");
        assert_eq!(decide(SpeechMode::Auto, Mode::Bubble, false, false), Hidden);
        assert_eq!(
            decide(SpeechMode::Subtitle, Mode::Bubble, false, true),
            Subtitle,
            "the player's choice wins"
        );
        assert_eq!(decide(SpeechMode::Subtitle, Mode::Auto, true, false), Hidden);
        assert_eq!(decide(SpeechMode::Bubble, Mode::Subtitle, false, false), Hidden);
        assert_eq!(decide(SpeechMode::Bubble, Mode::Subtitle, false, true), Bubble);
    }

    #[test]
    fn visibility() {
        assert_eq!(bubble_target(5.0, 25.0, true, Some(true)), 1.0);
        assert_eq!(bubble_target(5.0, 25.0, true, None), 1.0, "not probed yet");
        assert_eq!(bubble_target(5.0, 25.0, false, Some(true)), 0.0, "off screen");
        assert_eq!(bubble_target(5.0, 25.0, true, Some(false)), 0.0, "behind a wall");
        assert_eq!(bubble_target(30.0, 25.0, true, Some(true)), 0.0, "too far");
        assert_eq!(bubble_target(f32::NAN, 25.0, true, Some(true)), 0.0);
        let mid = bubble_target(22.5, 25.0, true, Some(true));
        assert!((mid - 0.5).abs() < 1e-4, "{mid}");
    }

    #[test]
    fn fades() {
        assert_eq!(time_alpha(0, 0, 3000), 0.0);
        assert_eq!(time_alpha(75, 0, 3000), 0.5);
        assert_eq!(time_alpha(1000, 0, 3000), 1.0);
        assert_eq!(time_alpha(2800, 0, 3000), 0.5);
        assert_eq!(time_alpha(3000, 0, 3000), 0.0);
        assert_eq!(approach(0.0, 1.0, 125), 0.5);
        assert_eq!(approach(1.0, 0.0, 1000), 0.0);
        assert_eq!(approach(0.5, 0.5, 16), 0.5);
    }

    #[test]
    fn pause_is_a_standing_game_timer() {
        let mut p = PauseWatch::default();
        assert!(!p.update(1000, 0));
        assert!(!p.update(1040, 40), "running");
        assert!(!p.update(1040, 200), "one slow frame");
        assert!(p.update(1040, 400), "stood still for 360 ms");
        assert!(p.update(1040, 5000));
        assert!(!p.update(1100, 5040), "running again");
    }

    #[test]
    fn projection() {
        let view = CameraView {
            position: Vec3::new(0.0, 0.0, 0.0),
            rotation: Rotation {
                pitch: 0.0,
                roll: 0.0,
                yaw: 0.0,
            },
            fov: 50.0,
        };
        let (x, y, d) = project(&view, 1920.0, 1080.0, Vec3::new(0.0, 10.0, 0.0)).unwrap();
        assert!((x - 960.0).abs() < 0.5 && (y - 540.0).abs() < 0.5 && (d - 10.0).abs() < 1e-4);
        let (_, y_up, _) = project(&view, 1920.0, 1080.0, Vec3::new(0.0, 10.0, 1.0)).unwrap();
        assert!(y_up < 540.0, "higher is up the screen");
        let (x_side, _, _) = project(&view, 1920.0, 1080.0, Vec3::new(1.0, 10.0, 0.0)).unwrap();
        assert!((x_side - 960.0).abs() > 10.0);
        assert!(project(&view, 1920.0, 1080.0, Vec3::new(0.0, -10.0, 0.0)).is_none(), "behind");
        assert!(
            project(&view, 1920.0, 1080.0, Vec3::new(100.0, 10.0, 0.0)).is_none(),
            "far off to the side"
        );
    }

    fn item(x: f32, y: f32) -> Item {
        Item {
            bubble: true,
            x,
            y,
            scale: 100,
            alpha: 1.0,
            color: 0,
            boxed: layout::layout("", "Hello there", layout::BUBBLE_W, 4),
            dist: 0.0,
            priority: Priority::Normal,
            start: 0,
        }
    }

    #[test]
    fn bubbles_dont_overlap() {
        let mut v = alloc::vec![item(500.0, 500.0), item(510.0, 505.0), item(900.0, 500.0)];
        unstack(&mut v);
        let (_, a0, _, _) = v[0].rect();
        let (_, _, _, b1) = v[1].rect();
        assert!(b1 <= a0, "the farther one sits above");
        assert_eq!(v[2].y, 500.0, "one off to the side stays");
    }

    #[test]
    fn frame_format() {
        let l = Line {
            ped: (1, 1),
            text: "Hi".into(),
            name: "Marco".into(),
            color: 0xFF8800,
            icon: Some('★'),
            size: 1.0,
            secs: 0.0,
            mode: Mode::Auto,
            priority: Priority::Normal,
            sender: String::new(),
        };
        assert_eq!(tag(&l), "★ Marco");
        let mut it = item(100.4, 200.6);
        it.boxed = layout::layout(&tag(&l), "Hi", layout::BUBBLE_W, 4);
        it.color = l.color;
        let f = frame(&[it]);
        let fields: Vec<&str> = f.split('\t').collect();
        assert_eq!(fields.len(), 11);
        assert_eq!(&fields[..6], ["b", "100", "200", "100", "100", "16746496"]);
        assert_eq!(fields[9], "★ Marco");
        assert_eq!(fields[10], "Hi");
        assert_eq!(quantize(0.87), 85);
        assert_eq!(quantize(1.0), 100);
    }
}
