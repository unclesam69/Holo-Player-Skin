//! Reproducible photo session (toml `photo = true`).
//!
//! Holds the time of day and weather, optionally puts the player at a fixed spot, then shows the
//! character from a fixed list of views. The camera never moves around her: it stays on one side
//! (in front of her at the base heading) and she is turned instead, so every view gets the same
//! light. Each view logs `photo: ready <n> <name>` once it has settled; `photo-capture.ps1` grabs
//! the game window on that line.

use alloc::string::String;
use viper::{Game, Vec3};

/// (name, turn from the base heading in degrees, distance m, camera height, aim height, fov),
/// heights relative to the ped's position (about hip height).
const VIEWS: [(&str, f32, f32, f32, f32, f32); 8] = [
    ("front", 0.0, 4.8, 0.1, -0.35, 50.0),
    ("front-left", 45.0, 4.8, 0.1, -0.35, 50.0),
    ("left", 90.0, 4.8, 0.1, -0.35, 50.0),
    ("back-left", 135.0, 4.8, 0.1, -0.35, 50.0),
    ("back", 180.0, 4.8, 0.1, -0.35, 50.0),
    ("right", 270.0, 4.8, 0.1, -0.35, 50.0),
    ("lower-front", 0.0, 2.3, -0.25, -0.5, 45.0),
    ("lower-back", 180.0, 2.3, -0.25, -0.5, 45.0),
];

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Off,
    Waiting,
    Settling,
    View(usize),
    Done,
}

pub struct PhotoSession {
    pub enabled: bool,
    /// Seconds in game (player present) before the session starts.
    pub delay: f32,
    /// Seconds each view is held; `ready` is logged after `settle` of them.
    pub hold: f32,
    pub settle: f32,
    pub hour: u32,
    pub minute: u32,
    pub weather: Option<u32>,
    /// x, y, z and heading in degrees. None: where the player stands, logged so it can be pinned.
    pub at: Option<(Vec3, f32)>,
    /// Heading in degrees when `at` is unset (None keeps her current heading).
    pub heading: Option<f32>,
    phase: Phase,
    timer: f32,
    base: f32,
    anchor: Vec3,
    side: Vec3,
    cam: Option<viper::Camera>,
    pub session: u32,
    last_ms: u64,
    cam_dir: Option<Vec3>,
    target: Option<Vec3>,
    waypoint_tried: bool,
    waypoint_done: bool,
}

fn libm_sin(x: f32) -> f32 {
    libm_cos(x - core::f32::consts::FRAC_PI_2)
}

fn libm_cos(x: f32) -> f32 {
    use core::f32::consts::PI;
    // Reduce to [-pi, pi], then a Taylor series (enough for picking directions).
    let mut x = x % (2.0 * PI);
    if x > PI {
        x -= 2.0 * PI;
    } else if x < -PI {
        x += 2.0 * PI;
    }
    let x2 = x * x;
    1.0 - x2 / 2.0 + x2 * x2 / 24.0 - x2 * x2 * x2 / 720.0 + x2 * x2 * x2 * x2 / 40320.0 - x2 * x2 * x2 * x2 * x2 / 3628800.0
}

fn libm_atan2(y: f32, x: f32) -> f32 {
    use core::f32::consts::{FRAC_PI_2, PI};
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    let (ax, ay) = (x.abs(), y.abs());
    let a = if ax >= ay { ay / ax } else { ax / ay };
    let s = a * a;
    let mut r = ((-0.046_496_475 * s + 0.159_314_22) * s - 0.327_622_76) * s * a + a;
    if ay > ax {
        r = FRAC_PI_2 - r;
    }
    if x < 0.0 {
        r = PI - r;
    }
    if y < 0.0 { -r } else { r }
}

impl Default for PhotoSession {
    fn default() -> Self {
        Self {
            enabled: false,
            delay: 25.0,
            hold: 5.0,
            settle: 2.5,
            hour: 13,
            minute: 0,
            weather: Some(0x614A_1F91),
            at: None,
            heading: None,
            phase: Phase::Off,
            timer: 0.0,
            base: 0.0,
            anchor: Vec3::new(0.0, 0.0, 0.0),
            side: Vec3::new(0.0, 1.0, 0.0),
            cam: None,
            session: 0,
            last_ms: 0,
            cam_dir: None,
            target: None,
            waypoint_tried: false,
            waypoint_done: false,
        }
    }
}

/// `"13:00"` -> (13, 0).
pub fn parse_time(v: &str) -> Option<(u32, u32)> {
    let mut it = v.trim().trim_matches('"').split(':');
    let h = it.next()?.trim().parse().ok()?;
    let m = it.next().map_or(Some(0), |m| m.trim().parse().ok())?;
    (h < 24 && m < 60).then_some((h, m))
}

/// A weather name from the game's list (case and spaces ignored) or a hex hash.
pub fn parse_weather(v: &str) -> Option<u32> {
    let want: String = v.trim().trim_matches('"').chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
    if want.is_empty() || want == "off" || want == "none" {
        return None;
    }
    for &(h, name) in viper_rt_names() {
        let n: String = name.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
        if n == want {
            return Some(h);
        }
    }
    u32::from_str_radix(want.trim_start_matches("0x"), 16).ok()
}

fn viper_rt_names() -> &'static [(u32, &'static str)] {
    &[
        (0x614A_1F91, "Sunny"),
        (0x36A8_3D84, "Clear"),
        (0x5974_E8E5, "Misty"),
        (0xD61B_DE01, "Fog"),
        (0x30FD_AF5C, "Clouds"),
        (0xBB89_8D2D, "Overcast"),
    ]
}

/// `"x, y, z, heading"` (heading optional, degrees).
pub fn parse_at(v: &str) -> Option<(Vec3, f32)> {
    let p: alloc::vec::Vec<f32> = v.trim().trim_matches('"').split(',').filter_map(|s| s.trim().parse().ok()).collect();
    if p.len() < 3 {
        return None;
    }
    Some((Vec3::new(p[0], p[1], p[2]), p.get(3).copied().unwrap_or(0.0)))
}

impl PhotoSession {
    /// Arms the session: it starts `delay` seconds after the player is in the game.
    pub fn arm(&mut self) {
        self.phase = Phase::Waiting;
        self.timer = 0.0;
    }

    /// Starts at once (the `photo` key), whatever `photo` says in the toml.
    pub fn start_now(&mut self, g: &Game<'_>) {
        self.release(g);
        self.phase = Phase::Waiting;
        self.timer = self.delay;
    }

    pub fn release(&mut self, g: &Game<'_>) {
        if let Some(cam) = self.cam.take() {
            let _ = g.stop_rendering_cameras(0);
            cam.destroy();
        }
    }

    pub fn active(&self) -> bool {
        !matches!(self.phase, Phase::Off | Phase::Done)
    }

    pub fn tick(&mut self, g: &Game<'_>, _frame_dt: f32) {
        // Real time: the caller's dt is a fixed 1/60 while the game runs at 20-30 fps.
        let now = g.now_ms();
        let dt = if self.last_ms == 0 { 0.0 } else { (now.saturating_sub(self.last_ms) as f32 / 1000.0).min(0.5) };
        self.last_ms = now;
        if !self.active() {
            return;
        }
        let Ok(me) = g.player() else {
            self.timer = 0.0;
            return;
        };
        self.timer += dt;
        // The clock and weather stay held for the whole session.
        if self.phase != Phase::Waiting {
            let _ = g.set_clock(self.hour, self.minute);
        }
        match self.phase {
            Phase::Waiting => {
                if self.timer < self.delay {
                    return;
                }
                self.session += 1;
                let _ = g.set_clock(self.hour, self.minute);
                g.freeze_clock(true);
                if let Some(w) = self.weather {
                    let r = g.set_weather(w);
                    viper::log!("photo: weather {w:#010x} -> {:?}", r.err());
                }
                self.cam_dir = None;
                self.target = None;
                self.waypoint_tried = false;
                self.waypoint_done = false;
                // An idle scenario (leaning on a railing) holds her in place: drop it first.
                let _ = me.clear_tasks();
                if let Some((p, h)) = self.at {
                    let r = me.teleport(p);
                    viper::log!("photo: teleport to pinned spot -> {:?}", r.err());
                    self.base = h.to_radians();
                    self.target = Some(p);
                } else if let Some((spot, dir)) = self.find_open(g, &me.entity()) {
                    // Facing the camera. The game's heading 0 faces +y and turns anticlockwise.
                    let r = me.teleport(spot);
                    let now_at = me.entity().position().ok();
                    viper::log!("photo: teleport to open spot ({:.1}, {:.1}, {:.1}) -> {:?}; same frame she is at {:?}", spot.x, spot.y, spot.z, r.err(), now_at);
                    self.base = libm_atan2(-dir.x, dir.y);
                    self.cam_dir = Some(dir);
                    self.target = Some(spot);
                } else {
                    viper::log!("photo: no open spot found nearby; using where she stands");
                    let cur = me.entity().heading().unwrap_or(0.0);
                    self.base = self.heading.map_or(cur, |h| h.to_radians());
                }
                let _ = me.set_heading(self.base);
                self.phase = Phase::Settling;
                self.timer = 0.0;
            }
            Phase::Settling => {
                // Still not there after 0.5 s: the SDK's waypoint teleport (waits for the ground's
                // collision, then puts her on it). Once only, then up to 12 s to arrive.
                if let Some(t) = self.target {
                    let here = me.entity().position().ok();
                    let off = here.map_or(99.0, |p| { let mut d = p - t; d.z = 0.0; d.length() });
                    if self.timer >= 0.5 && !self.waypoint_tried && off > 0.5 {
                        self.waypoint_tried = true;
                        let _ = me.clear_tasks();
                        let r = g.set_waypoint(t).and_then(|_| me.teleport_to_waypoint());
                        viper::log!("photo: direct teleport did not hold ({off:.1} m off at {here:?}); waypoint teleport -> {:?}", r.err());
                    }
                    if self.waypoint_tried && off > 0.5 && self.timer < 12.0 {
                        return;
                    }
                    if self.waypoint_tried && !self.waypoint_done {
                        self.waypoint_done = true;
                        let _ = g.clear_waypoint();
                        viper::log!("photo: after waypoint teleport she is {off:.1} m from the spot at {here:?}");
                        self.timer = 2.0; // two more seconds to settle on the ground
                    }
                }
                let _ = me.set_heading(self.base);
                if self.timer < 4.0 {
                    return;
                }
                let ent = me.entity();
                let (Ok(pos), Ok([_r, f, _u])) = (ent.position(), ent.basis()) else { return };
                if let Some(t) = self.target {
                    let off = pos.distance(t);
                    if off > 0.5 {
                        viper::log!("photo: WARNING she is {off:.1} m from the chosen spot; the teleport did not hold");
                    }
                }
                self.anchor = pos;
                let mut side = f;
                side.z = 0.0;
                let fwd = if side.length() > 0.01 { side * (1.0 / side.length()) } else { Vec3::new(0.0, 1.0, 0.0) };
                // The searched direction is the one known to be clear; she should face it.
                self.side = self.cam_dir.unwrap_or(fwd);
                viper::log!(
                    "photo: facing ({:.2}, {:.2}) camera side ({:.2}, {:.2})",
                    fwd.x, fwd.y, self.side.x, self.side.y
                );
                viper::log!(
                    "photo: session {} at \"{:.2}, {:.2}, {:.2}, {:.1}\" time {:02}:{:02} (pin with photo_at)",
                    self.session, pos.x, pos.y, pos.z, self.base.to_degrees(), self.hour, self.minute
                );
                self.phase = Phase::View(0);
                self.timer = 0.0;
                self.show(g, 0);
            }
            Phase::View(i) => {
                let (name, turn, ..) = VIEWS[i];
                let _ = me.set_heading(self.base + turn.to_radians());
                let ready_at = self.settle;
                // The game takes the screen back now and then: claim it again each second.
                if (self.timer - dt) as u32 != self.timer as u32 {
                    self.show(g, i);
                }
                if self.timer - dt < ready_at && self.timer >= ready_at {
                    let live = self.cam.is_some_and(|c| c.is_rendering());
                    viper::log!("photo: ready {} {:02} {} camera={}", self.session, i + 1, name, if live { "ours" } else { "game" });
                }
                if self.timer >= self.hold.max(self.settle + 1.0) {
                    if i + 1 < VIEWS.len() {
                        self.phase = Phase::View(i + 1);
                        self.timer = 0.0;
                        self.show(g, i + 1);
                    } else {
                        viper::log!("photo: done {}", self.session);
                        self.release(g);
                        g.freeze_clock(false);
                        let _ = me.set_heading(self.base);
                        self.phase = Phase::Done;
                    }
                }
            }
            Phase::Off | Phase::Done => {}
        }
    }

    /// The nearest spot (rings out to 40 m) with open sky over her and over a camera 5 m away
    /// whose line to her is clear. Returns where to put her (ped height) and the camera side.
    fn find_open(&self, g: &Game<'_>, me: &viper::Entity<'_>) -> Option<(Vec3, Vec3)> {
        use viper::query::Hits;
        let solid = Hits::MAP | Hits::OBJECTS | Hits::VEHICLES;
        let pos = me.position().ok()?;
        // At most this many synchronous probes in the one frame the search runs in.
        let budget = core::cell::Cell::new(6000u32);
        let ray = |a: Vec3, b: Vec3, hits| {
            if budget.get() == 0 {
                return Err(viper::Error::Refused("probe budget spent"));
            }
            budget.set(budget.get() - 1);
            g.raycast(a, b, hits, Some(me))
        };
        let ground = |x: f32, y: f32, z: f32| -> Option<f32> {
            ray(Vec3::new(x, y, z + 12.0), Vec3::new(x, y, z - 12.0), Hits::MAP | Hits::OBJECTS)
                .ok()
                .flatten()
                .filter(|h| h.normal.z > 0.8)
                .map(|h| h.position.z)
        };
        let open_sky = |p: Vec3| ray(p, p + Vec3::new(0.0, 0.0, 60.0), solid).ok().is_some_and(|h| h.is_none());
        let clear = |a: Vec3, b: Vec3| ray(a, b, solid).ok().is_some_and(|h| h.is_none());
        let height = pos.z - ground(pos.x, pos.y, pos.z)?; // ped origin above its feet
        let dirs: alloc::vec::Vec<Vec3> = (0..16)
            .map(|k| {
                let a = k as f32 * core::f32::consts::PI / 8.0;
                Vec3::new(libm_cos(a), libm_sin(a), 0.0)
            })
            .collect();
        let mut tested = 0u32;
        // Flat, open ground: thin props (railings, umbrellas, stairs) often have no probe
        // collision, so besides line probes every sample point must have open sky and ground
        // within 0.4 m of hers. That keeps decks, steps and covered areas out.
        let flat_open = |x: f32, y: f32, gz: f32| -> bool {
            ground(x, y, gz + height).is_some_and(|z| (z - gz).abs() < 0.4) && open_sky(Vec3::new(x, y, gz + 0.5))
        };
        for radius in [0.0f32, 5.0, 10.0, 15.0, 20.0, 30.0, 40.0, 55.0, 70.0] {
            let n = if radius == 0.0 { 1 } else { 16 };
            for k in 0..n {
                let c = pos + dirs[k] * radius;
                let Some(gz) = ground(c.x, c.y, pos.z) else { continue };
                if (gz + height - pos.z).abs() > 8.0 {
                    continue;
                }
                tested += 1;
                let her = Vec3::new(c.x, c.y, gz + height);
                // Room to stand: 1.5 m of flat open ground all around her.
                if !flat_open(c.x, c.y, gz) || !dirs.iter().all(|d| { let p = c + *d * 1.5; flat_open(p.x, p.y, gz) && clear(her, her + *d * 1.5) }) {
                    continue;
                }
                // Camera sides: every point on the line to the camera flat and open too, and the
                // line clear at several heights and a little to each side.
                let ok: alloc::vec::Vec<bool> = dirs
                    .iter()
                    .map(|d| {
                        let side = Vec3::new(-d.y, d.x, 0.0);
                        (1..=6).all(|s| {
                            let p = c + *d * (s as f32 * 1.0);
                            flat_open(p.x, p.y, gz)
                        }) && [-0.9f32, -0.3, 0.4].iter().all(|&h| {
                            [-0.35f32, 0.0, 0.35].iter().all(|&o| {
                                let a = her + side * o + Vec3::new(0.0, 0.0, h);
                                clear(a, a + *d * 5.6)
                            })
                        })
                    })
                    .collect();
                // The middle of the widest run of clear sides (wraps around).
                let mut best = (0usize, 0usize);
                for start in 0..16 {
                    let run = (0..16).take_while(|&j| ok[(start + j) % 16]).count();
                    if run > best.1 {
                        best = (start, run);
                    }
                }
                if best.1 >= 3 {
                    let d = dirs[(best.0 + best.1 / 2) % 16];
                    viper::log!("photo: open spot r={radius} after {tested} candidates, {} clear sides", best.1);
                    return Some((her, d));
                }
            }
        }
        viper::log!("photo: tested {tested} candidates, none open ({} probes left)", budget.get());
        None
    }

    fn show(&mut self, g: &Game<'_>, i: usize) {
        let (_, _, dist, cam_h, aim_h, fov) = VIEWS[i];
        let from = self.anchor + self.side * dist + Vec3::new(0.0, 0.0, cam_h);
        let to = self.anchor + Vec3::new(0.0, 0.0, aim_h);
        if self.cam.is_none() {
            match g.create_camera(from, g.rendered_camera().rotation, fov) {
                Ok(cam) => {
                    let _ = g.render_cameras(&cam, 0);
                    self.cam = Some(cam);
                }
                Err(e) => {
                    viper::log!("photo: camera failed: {e}");
                    self.phase = Phase::Done;
                    return;
                }
            }
        }
        if let Some(cam) = self.cam {
            let _ = cam.set_position(from);
            let _ = cam.look_at(from, to);
            let _ = cam.set_fov(fov);
            let _ = g.render_cameras(&cam, 0);
        }
    }
}
