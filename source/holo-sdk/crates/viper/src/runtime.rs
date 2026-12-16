//! The dispatcher behind the hook. VIper hooks the game's cheat-input handler to run trainer
//! actions: on the first call it sets up, then on every call it reads the keyboard, detects hotkey
//! presses and runs the actions they are bound to, before the handler itself runs.
//!
//! **Threads.** The game runs the cheat-input handler as a job on any of its worker threads (about
//! eight; measured in the game), about 30 times a second in all. Engine calls are made on one of
//! them at a time, the *home* thread: presses seen on other threads are queued and run on its next
//! call. When the home thread hasn't called for [`HOME_STALE_MS`], the next thread to call becomes
//! home, so presses don't wait while the game schedules the job elsewhere. A queued press is dropped
//! only if no thread calls for [`QUEUED_PRESS_MAX_AGE_MS`] (e.g. while the game loads).

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{RefCell, UnsafeCell};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use viper_rt::config::{Config, Settings};
use viper_rt::keys::{self, Hotkeys, Key, KeyPresses, KeyState};
use viper_rt::pad::PadPresses;
use viper_rt::ui;
use viper_rt::layout::Link;
use viper_rt::{link, log, sys};

use crate::events::{Args, ExportError, ExportInfo, Export, GameEvent, ModEvent};
use crate::game::State;
use viper_rt::bus;
use crate::menu::{Event, Input, Menu, MenuHandler, Row, RowKind, View};
use crate::{Error, Game, Mod};

/// The menu movie (see `menu/Menu.hx`).
static MENU_MOVIE: &[u8] = include_bytes!("../menu/menu.gfx");

const CONFIG_FILE: &str = "viper.toml";
const LOG_FILE: &str = "viper.log";
const MAX_CONFIG_FILE: usize = 64 * 1024;

static LOG_FILE_LABEL: viper_rt::sys::Mutex<Option<String>> = viper_rt::sys::Mutex::new(None);

/// Relative path of the active log file (e.g. `"viper.log"` or `"mods\\viper-trainer.log"`).
pub fn log_file_name() -> String {
    LOG_FILE_LABEL
        .lock()
        .as_ref()
        .cloned()
        .unwrap_or_else(|| String::from(LOG_FILE))
}
/// A press queued on another thread is dropped if the home thread doesn't come by within this.
pub const QUEUED_PRESS_MAX_AGE_MS: u64 = 2000;
/// How many home-thread moves get a log line.
const HOME_MOVES_LOGGED: u32 = 5;
/// If the home thread hasn't called for this long, the next thread to call becomes home.
// The Holo DLL is the only user of this private SDK. The game dispatches
// input once per tick on rotating workers. Keep BUSY serialization and
// let the next tick migrate immediately instead of missing animations.
pub const HOME_STALE_MS: u64 = 2;
/// How many distinct foreign thread ids get a log line.
const FOREIGN_THREADS_LOGGED: usize = 8;

/// Which calls may touch the engine: only those on the home thread.
pub(crate) struct ThreadGate {
    home: u32,
    /// When the home thread last called.
    home_seen: u64,
    /// How many times the home thread moved (for the log).
    pub(crate) moves: u32,
    /// `(action, pressed at ms)` seen on other threads.
    queued: Vec<(usize, u64)>,
    foreign_seen: Vec<u32>,
}

/// What a call should do.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Admit {
    /// On the home thread: run these actions (queued ones first) and service pending work.
    Run(Vec<usize>),
    /// On another thread: don't touch the engine. `new_thread` is set the first time a thread id is
    /// seen (up to a limit), for the log.
    Defer { new_thread: bool },
}

impl ThreadGate {
    pub(crate) fn new(home: u32) -> Self {
        Self {
            home,
            home_seen: 0,
            moves: 0,
            queued: Vec::new(),
            foreign_seen: Vec::new(),
        }
    }

    pub(crate) fn admit(&mut self, thread: u32, now: u64, fired: Vec<usize>) -> (Admit, usize) {
        let mut dropped = 0;
        if thread != self.home && now.saturating_sub(self.home_seen) > HOME_STALE_MS {
            // The game stopped running the handler on the home thread (it schedules the job on any
            // worker): this thread takes over, so presses don't wait.
            self.home = thread;
            self.moves += 1;
        }
        if thread == self.home {
            self.home_seen = now;
        }
        if thread != self.home {
            for i in fired {
                if !self.queued.iter().any(|&(q, _)| q == i) {
                    self.queued.push((i, now));
                }
            }
            let new_thread = !self.foreign_seen.contains(&thread) && self.foreign_seen.len() < FOREIGN_THREADS_LOGGED;
            if new_thread {
                self.foreign_seen.push(thread);
            }
            return (Admit::Defer { new_thread }, dropped);
        }
        let mut run = Vec::new();
        for (i, at) in self.queued.drain(..) {
            if now.saturating_sub(at) > QUEUED_PRESS_MAX_AGE_MS {
                dropped += 1;
            } else if !run.contains(&i) {
                run.push(i);
            }
        }
        for i in fired {
            if !run.contains(&i) {
                run.push(i);
            }
        }
        (Admit::Run(run), dropped)
    }
}

struct Runtime {
    m: Mod,
    handlers: crate::events::Handlers,
    watcher: crate::events::Watcher,
    hotkeys: Hotkeys,
    settings: Settings,
    gate: ThreadGate,
    state: RefCell<State>,
    /// Actions waiting for a model: `(action index, first attempt ms)`.
    retries: Vec<(usize, u64)>,
    /// The mod's start hooks, until the player is first in the game.
    on_start: Vec<crate::registry::StartFn>,
    /// The mod's unload hooks (hot reload, see [`unload`]).
    on_unload: Vec<crate::registry::StartFn>,
    menus: Vec<MenuRuntime>,
    images: ImageRuntime,
    /// The mod's name on the bus (the controller menu picker lists it).
    bus_name: String,
    /// The controller open/close chord's hold.
    chord: crate::pad_menu::Chord,
    /// The chord's buttons and hold (ms) every mod uses: the host's ([`crate::pad_menu::chord_of`]).
    pad_chord: (u16, u64),
    /// After every chord button went down (or the hold fired, for L3 + R3): block the game's
    /// controls until this time, pushed on while any chord button is still held (0: not blocking).
    chord_block_until: u64,
    /// The "VIper Mods" picker's place in [`Runtime::menus`], once made.
    picker: Option<usize>,
    /// Whether this mod hosts the chord and the picker ([`crate::pad_menu::host_of`]), and when
    /// that was last worked out.
    pad_host: bool,
    pad_host_at: u64,
    /// Whether some mod hosts the chord (a mod menu is running).
    pad_any_host: bool,
    /// A mod with a menu lists no controller-menu level: the host relays the pad for it.
    pad_relay: bool,
    /// Whether the host is relaying the pad to the bus (a menu is up).
    relaying: bool,
    /// Whether the host is blocking the game's controls for another mod's menu (until its keys and
    /// buttons are let go).
    carry_block: bool,
    /// NPC speech: every mod's lines, drawn when this mod is the speech host.
    speech: crate::speech::Host,
    speech_cfg: viper_rt::config::SpeechSettings,
    /// `viper.game_language`, applied once the player's settings are in.
    language: crate::language::Apply,
}

enum Phase {
    Uninit,
    Running(Box<Runtime>),
    Off,
}

/// Only touched inside the hook, by one thread at a time: `BUSY` keeps out concurrent and
/// re-entrant calls (its acquire/release orders the accesses).
struct MainThread(UnsafeCell<Phase>);
unsafe impl Sync for MainThread {}

static PHASE: MainThread = MainThread(UnsafeCell::new(Phase::Uninit));
static BUSY: AtomicBool = AtomicBool::new(false);

/// The mod's exports. Reached only with `BUSY` held: from the mod's own calls (inside `dispatch`)
/// or from another mod's call ([`bus_call`] takes `BUSY`). An export runs with its closure taken
/// out, so a call back into it is refused instead of re-entering it.
struct ExportTable(UnsafeCell<Vec<Export>>);
unsafe impl Sync for ExportTable {}
static EXPORTS: ExportTable = ExportTable(UnsafeCell::new(Vec::new()));

/// Runs this mod's export `name` (the caller holds `BUSY`).
pub(crate) fn run_export(g: &Game<'_>, name: &str, args: &Args) -> Result<Args, ExportError> {
    // SAFETY: BUSY is held (see `EXPORTS`); no reference into the table is kept across the call.
    let run = unsafe {
        let t = &mut *EXPORTS.0.get();
        let e = t.iter_mut().find(|e| e.name == name).ok_or(ExportError::Missing)?;
        e.run.take().ok_or(ExportError::Running)?
    };
    let mut run = run;
    let from = g.state.borrow().profiler.actions.then(crate::profile::now_us);
    let r = run(g, args);
    if let Some(t) = from {
        let us = crate::profile::now_us().saturating_sub(t);
        g.state.borrow_mut().profiler.add(&alloc::format!("command:{name}"), us);
    }
    // SAFETY: as above.
    unsafe {
        if let Some(e) = (*EXPORTS.0.get()).iter_mut().find(|e| e.name == name) {
            e.run = Some(run);
        }
    }
    r.map_err(|e| ExportError::Failed(alloc::format!("{e}")))
}

/// This mod's exports, listed as the bus lists them (for a mod without a bus).
pub(crate) fn local_exports(module: &str) -> Vec<ExportInfo> {
    // SAFETY: BUSY is held by the caller (inside an action).
    unsafe { &*EXPORTS.0.get() }
        .iter()
        .map(|e| ExportInfo {
            module: module.into(),
            kind: e.kind,
            name: e.name.clone(),
            help: e.help.clone(),
            running: true,
        })
        .collect()
}

/// This mod's entry on the bus: another mod calls one of our exports (see `viper_rt::bus::CallFn`).
unsafe extern "C" fn bus_call(kind: u32, name: *const u8, name_len: usize, args: *const u8, args_len: usize, out: *mut u8, out_cap: usize, out_len: *mut usize) -> i32 {
    *out_len = 0;
    if kind == bus::KIND_MENU as u32 {
        // Another mod's controller menu picker: open our menu on our own next tick.
        let Ok(name) = core::str::from_utf8(core::slice::from_raw_parts(name, name_len)) else { return bus::CALL_NO_EXPORT };
        NAMED.lock().push(name.into());
        NAMED_ANY.store(true, Ordering::Release);
        return bus::CALL_OK;
    }
    if BUSY.swap(true, Ordering::Acquire) {
        return bus::CALL_BUSY; // running on another thread now, or this is a call back into us
    }
    let code = (|| {
        let Phase::Running(rt) = &*PHASE.0.get() else { return (bus::CALL_NOT_RUNNING, Vec::new()) };
        let Ok(name) = core::str::from_utf8(core::slice::from_raw_parts(name, name_len)) else { return (bus::CALL_NO_EXPORT, Vec::new()) };
        let Some(args) = Args::decode(core::slice::from_raw_parts(args, args_len)) else { return (bus::CALL_BAD_ARGS, Vec::new()) };
        if rt.state.try_borrow_mut().is_err() {
            return (bus::CALL_BUSY, Vec::new());
        }
        let game = Game::new(&rt.state, sys::now_ms());
        match run_export(&game, name, &args) {
            Ok(r) => (bus::CALL_OK, r.encode()),
            Err(ExportError::Missing) => (bus::CALL_NO_EXPORT, Vec::new()),
            Err(ExportError::Running) => (bus::CALL_BUSY, Vec::new()),
            Err(ExportError::Failed(m)) => (bus::CALL_FAILED, m.into_bytes()),
        }
    })();
    BUSY.store(false, Ordering::Release);
    let (code, bytes) = code;
    if bytes.len() > out_cap {
        if code == bus::CALL_FAILED {
            let n = out_cap.min(bytes.len());
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), out, n);
            *out_len = n;
            return code;
        }
        return bus::CALL_TOO_LARGE;
    }
    core::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
    *out_len = bytes.len();
    code
}

/// Actions asked for by name from outside the mod ([`queue_action`]), run on the home thread.
static NAMED: sys::Mutex<Vec<String>> = sys::Mutex::new(Vec::new());
/// Set when [`NAMED`] may hold something, so the hook doesn't take the lock on every call.
static NAMED_ANY: AtomicBool = AtomicBool::new(false);

/// Queues one of the mod's actions by name; it runs on the next hook call on the home thread, as
/// if its hotkey had been pressed (its errors go to the mod's log). The exported
/// `viper_queue_action` calls this. Returns 0 when queued, -1 for a name the mod didn't register,
/// -2 when the mod isn't running (not linked, or `viper.enabled = false`), -3 before the mod's
/// first hook call (nothing set up yet: try again later), -4 for a name that isn't UTF-8.
pub fn queue_action(name: &[u8]) -> i32 {
    let Ok(name) = core::str::from_utf8(name) else { return -4 };
    if !link::is_linked() {
        return -3; // also: no imports yet, so not even the lock below can be taken
    }
    if !BUSY.swap(true, Ordering::Acquire) {
        // SAFETY: BUSY is held.
        let known = match unsafe { &*PHASE.0.get() } {
            Phase::Uninit => Err(-3),
            Phase::Off => Err(-2),
            Phase::Running(rt) => Ok(rt.m.actions.iter().any(|a| a.name == name)),
        };
        BUSY.store(false, Ordering::Release);
        match known {
            Err(code) => return code,
            Ok(false) => return -1,
            Ok(true) => {}
        }
    }
    // Called from inside the hook (BUSY was taken): queue it, the name is checked when it runs.
    NAMED.lock().push(name.into());
    NAMED_ANY.store(true, Ordering::Release);
    0
}

/// How long [`unload`] waits for a hook call in progress on another thread.
const UNLOAD_WAIT_MS: u32 = 250;

/// Stops the mod for good, because a hot-reload host replaces it with a rebuilt copy (or its DLL
/// was removed): runs its unload hooks ([`Mod::on_unload`]), closes its menu, hides its images,
/// withdraws its exports, and from then on every hook call passes straight through. The exported
/// `viper_unload` calls this. Returns 0 when the mod was running and is stopped now, 1 when it
/// wasn't running (never started, or `viper.enabled = false`), -1 when a hook call on another thread
/// didn't finish in time (the host stops calling the mod anyway, so it never runs again).
pub fn unload() -> i32 {
    if !link::is_linked() {
        return 1;
    }
    let mut waited = 0;
    while BUSY.swap(true, Ordering::Acquire) {
        if waited >= UNLOAD_WAIT_MS {
            return -1;
        }
        sys::sleep_ms(1);
        waited += 1;
    }
    // SAFETY: BUSY is held.
    let phase = unsafe { &mut *PHASE.0.get() };
    let code = match core::mem::replace(phase, Phase::Off) {
        Phase::Running(mut rt) => {
            rt.unload(sys::now_ms());
            // Not dropped: the game may still hold what the runtime made (a movie's bytes, a scene),
            // and the image stays mapped anyway.
            core::mem::forget(rt);
            0
        }
        Phase::Uninit | Phase::Off => 1,
    };
    BUSY.store(false, Ordering::Release);
    code
}

/// What a hot-reload host ([`crate::hot`]) runs on every hook call, after the mod's own dispatch:
/// an `fn()` as `usize` (0: none).
static HOST_STEP: AtomicUsize = AtomicUsize::new(0);

/// Makes `f` run on every hook call of this mod, outside its dispatcher lock.
pub(crate) fn set_host_step(f: fn()) {
    HOST_STEP.store(f as usize, Ordering::Release);
}

/// Entry from the hook. `register` is the mod's registration function.
///
/// # Safety
/// `link` must be the mod's exported link block; call only from the hook entry.
pub unsafe fn dispatch(link: *const Link, register: fn(&mut Mod), name: &str, version: &str) {
    if BUSY.swap(true, Ordering::Acquire) {
        return; // another thread is inside, or re-entered from inside an action
    }
    let phase = &mut *PHASE.0.get();
    match phase {
        Phase::Uninit => {
            link::install(link);
            *phase = init(register, name, version, Some(sys::thread_id()));
        }
        Phase::Running(rt) => rt.step(sys::now_ms()),
        Phase::Off => {}
    }
    BUSY.store(false, Ordering::Release);
    let host = HOST_STEP.load(Ordering::Acquire);
    if host != 0 {
        // SAFETY: only `set_host_step` stores here, an `fn()`.
        let f: fn() = core::mem::transmute(host);
        f();
    }
}

/// The register-only entry (`viper_early_init`, [`crate::__private::rt::layout::EARLY_EXPORT`]):
/// the patcher calls it from a site the game reaches early in boot, before its first UI movie, so a
/// mod's hooks are in before the UI loads. Registers the mod if it hasn't yet; runs no actions. The
/// first cheat-input call still becomes the home thread.
///
/// # Safety
/// As [`dispatch`].
pub unsafe fn dispatch_early(link: *const Link, register: fn(&mut Mod), name: &str, version: &str) {
    if BUSY.swap(true, Ordering::Acquire) {
        return;
    }
    let phase = &mut *PHASE.0.get();
    if let Phase::Uninit = phase {
        link::install(link);
        *phase = init(register, name, version, None);
    }
    BUSY.store(false, Ordering::Release);
}

/// `home`: the thread actions run on, or `None` when registering early (the first cheat-input
/// call then takes it).
fn init(register: fn(&mut Mod), name: &str, version: &str, home: Option<u32>) -> Phase {
    if !link::is_linked() {
        // A mod image that was never patched in: stay out of the way.
        return Phase::Off;
    }
    let mut problems: Vec<String> = Vec::new();
    let (mut cfg, p) = Config::parse(core::str::from_utf8(link::config_text()).unwrap_or(""));
    problems.extend(p.iter().map(|p| alloc::format!("embedded config {p}")));
    let dir = sys::exe_dir();
    let file = sys::read_file(&sys::WidePath::join(&[&dir], CONFIG_FILE), MAX_CONFIG_FILE);
    if let Some(text) = &file {
        let (c, p) = Config::parse(&String::from_utf8_lossy(text));
        problems.extend(p.iter().map(|p| alloc::format!("{CONFIG_FILE} {p}")));
        cfg.merge(c);
    }
    let (settings, bad) = Settings::from_config(&cfg);
    let settings_language = settings.game_language.clone();
    problems.extend(bad);
    crate::pad_menu::set_active_chord(settings.pad_menu_chord);
    let (pad_chord, pad_hold) = (settings.pad_menu_chord, settings.pad_menu_hold_ms);
    let (speech_cfg, bad) = viper_rt::config::SpeechSettings::from_config(&cfg);
    problems.extend(bad);
    // One of several mods: each logs to its own file, `mods\<name>.log`.
    let (index, count) = link::slot();
    if settings.log_file {
        if count > 1 {
            let mods_dir = sys::WidePath::join(&[&dir], "mods");
            let _ = sys::create_dir(&mods_dir);
            let rel = alloc::format!("mods\\{name}.log");
            let log_path = sys::WidePath::join(&[&dir], &rel);
            log::init(Some(&log_path));
            if log::has_file() {
                *LOG_FILE_LABEL.lock() = Some(rel);
            } else {
                // Fall back to the game folder if `mods\` could not be created/opened.
                let fallback_rel = if index == 0 {
                    String::from(LOG_FILE)
                } else {
                    alloc::format!("viper-{name}.log")
                };
                let fallback_path = sys::WidePath::join(&[&dir], &fallback_rel);
                log::init(Some(&fallback_path));
                *LOG_FILE_LABEL.lock() = Some(fallback_rel);
            }
        } else {
            let log_path = sys::WidePath::join(&[&dir], LOG_FILE);
            log::init(Some(&log_path));
            *LOG_FILE_LABEL.lock() = Some(String::from(LOG_FILE));
        }
    } else {
        log::init(None);
        *LOG_FILE_LABEL.lock() = Some(String::from(LOG_FILE));
    }
    crate::log!(
        "VIper {} running {name} {version} (mod {} of {count}); game timestamp {:#010x}",
        env!("CARGO_PKG_VERSION"),
        index + 1,
        link::game_timestamp()
    );
    crate::log!(
        "config: embedded {} bytes, {CONFIG_FILE} {}",
        link::config_text().len(),
        if file.is_some() { "read" } else { "not found" }
    );
    crate::i18n::configure(&cfg);
    if crate::i18n::requested().code != "en" {
        crate::log!(
            "language: {} ({}), menus in {}",
            crate::i18n::requested().english,
            crate::i18n::requested().code,
            crate::i18n::language().english
        );
    }
    if !settings.enabled {
        crate::log!("viper.enabled = false: not running any actions");
        return Phase::Off;
    }

    // Settings the mod saved (`mods\<package>\settings.toml`) win over the rest.
    let (saved, bad) = crate::storage::load_saved(name);
    problems.extend(bad);
    if !saved.is_empty() {
        crate::log!("config: {} saved setting(s) read from mods\\{name}\\{}", saved.len(), crate::storage::SETTINGS_FILE);
    }
    cfg.merge(saved.clone());
    let merged = cfg.clone();
    let mut m = Mod::new(cfg);
    m.info.name = name.into();
    m.info.version = version.into();
    register(&mut m);
    {
        let i = &m.info;
        let by = if i.author.is_empty() { String::new() } else { alloc::format!(" by {}", i.author) };
        let url = if i.url.is_empty() { String::new() } else { alloc::format!(" ({})", i.url) };
        crate::log!("mod: {} {}{by}{url}{}{}", i.name, i.version, if i.description.is_empty() { "" } else { ": " }, i.description);
    }
    problems.append(&mut m.problems);
    // viper.toml is read by every mod: with others linked, `[keys]` lines for their actions are
    // not this mod's mistakes.
    let (hotkeys, bad) = m.bindings(count == 1);
    problems.extend(bad);
    for p in &problems {
        crate::log!("config: {p}");
    }
    for (i, a) in m.actions.iter().enumerate() {
        let chords = hotkeys.bindings(i);
        if chords.is_empty() {
            crate::log!("action `{}` (unbound)", a.name);
        } else {
            crate::log!("action `{}` on {}", a.name, viper_rt::keys::format_bindings(chords));
        }
    }
    let home = match home {
        Some(home) => {
            crate::log!("running actions on thread {home} (the thread of the first cheat-input call)");
            home
        }
        None => {
            crate::log!("registered early, before the game's UI loads; actions run on the first cheat-input call's thread");
            0
        }
    };
    let mut m = m;
    let menus = core::mem::take(&mut m.menus);
    let mut state = State::with_model_wait(settings.model_wait_ms);
    state.info = m.info.clone();
    state.storage = crate::storage::Storage::new(name, merged, saved);
    state.profiler.report_ms = settings.profile_ms;
    state.profiler.actions = settings.profile_actions;
    let on_start = core::mem::take(&mut m.on_start);
    let on_unload = core::mem::take(&mut m.on_unload);
    state.events.zones = core::mem::take(&mut m.zones);
    state.button_prompts = crate::button_prompt::Prompts::new(core::mem::take(&mut m.prompts), &hotkeys);
    let handlers = core::mem::take(&mut m.handlers);
    let exports = core::mem::take(&mut m.exports);
    let mut listed: Vec<(u8, String, String)> = exports.iter().map(|e| (e.kind, e.name.clone(), e.help.clone())).collect();
    // The first menu, for the controller menu picker of whichever mod hosts it.
    if let Some(&(index, _)) = menus.first() {
        listed.push((bus::KIND_MENU, m.actions[index].name.clone(), crate::pad_menu::title_of(name)));
        listed.push((bus::KIND_PAD_HOST, bus::PAD_HOST_NAME.into(), alloc::format!("{}", crate::pad_menu::PAD_LEVEL)));
        listed.push((
            bus::KIND_PAD_HOST,
            bus::PAD_CHORD_NAME.into(),
            crate::pad_menu::chord_listing(settings.pad_menu_chord, settings.pad_menu_hold_ms),
        ));
    }
    // Every mod can draw every mod's speech lines; the bus elects one.
    listed.push((bus::KIND_SPEECH_HOST, bus::SPEECH_HOST_NAME.into(), alloc::format!("{}", crate::speech::HOST_LEVEL)));
    // SAFETY: BUSY is held (we are inside `dispatch`).
    unsafe { *EXPORTS.0.get() = exports };
    match bus::Bus::open() {
        Ok(mut b) => {
            match b.register(name, version, bus_call, sys::now_ms()) {
                Some((slot, generation)) => {
                    let list: Vec<(u8, &str, &str)> = listed.iter().map(|(k, n, h)| (*k, n.as_str(), h.as_str())).collect();
                    let n = b.set_exports(&list);
                    if n < list.len() {
                        crate::log!("bus: only {n} of {} exports fit", list.len());
                    }
                    let others = b.mods(sys::now_ms()).iter().filter(|(n, _, run)| *run && n != name).count();
                    crate::log!("bus: at {:#x}, mod slot {slot} (generation {generation}), {n} export(s); {others} other mod(s) running", b.address());
                    state.events.seen = b.next_seq();
                    state.events.bus = Some(b);
                }
                None => crate::log!("bus: every mod slot is taken; events and exports stay inside this mod"),
            }
        }
        Err(e) => crate::log!("bus: not available ({e:?}); events and exports stay inside this mod"),
    }
    Phase::Running(Box::new(Runtime {
        m,
        handlers,
        watcher: Default::default(),
        hotkeys,
        settings,
        gate: ThreadGate::new(home),
        state: RefCell::new(state),
        retries: Vec::new(),
        on_start,
        on_unload,
        menus: menus
            .into_iter()
            .enumerate()
            .map(|(nth, (index, handler))| {
                let mut mr = MenuRuntime::new(index, handler);
                mr.nth = nth as u16;
                mr
            })
            .collect(),
        images: ImageRuntime::default(),
        bus_name: name.into(),
        chord: Default::default(),
        pad_chord: (pad_chord, pad_hold),
        chord_block_until: 0,
        picker: None,
        pad_host: false,
        pad_host_at: 0,
        pad_any_host: false,
        pad_relay: false,
        relaying: false,
        carry_block: false,
        speech: crate::speech::Host::default(),
        speech_cfg,
        language: crate::language::Apply::new(settings_language),
    }))
}

impl Runtime {
    /// Stops the mod ([`unload`]): its unload hooks, then everything it shows on screen.
    fn unload(&mut self, now: u64) {
        crate::log!("unloading: a hot-reload host stops this copy of the mod");
        self.state.borrow_mut().unloading = true;
        let game = Game::new(&self.state, now);
        for mut f in core::mem::take(&mut self.on_unload) {
            if let Err(e) = f(&game) {
                crate::log!("unload hook failed: {e}");
            }
        }
        for mr in &mut self.menus {
            if mr.prompt.take().is_some() {
                self.state.borrow_mut().prompt_open = false;
            }
            mr.menu.close();
            mr.queued.clear();
            mr.render();
        }
        self.images.render(String::new());
        self.speech.shutdown(&game);
        crate::button_prompt::unload(&self.state);
        if let Some(b) = &self.state.borrow().events.bus {
            b.set_exports(&[]);
            b.chord_clear();
        }
        if viper_rt::engine::is_never_wanted_patched() {
            // SAFETY: running on the home thread inside a linked game image.
            unsafe {
                viper_rt::engine::set_never_wanted_patch(false);
            }
        }
        crate::log!("unloaded");
    }

    fn step(&mut self, now: u64) {
        if let Some(b) = &self.state.borrow().events.bus {
            b.beat(now);
        }
        // Reading the key table is safe on any thread; edges are tracked here, so it doesn't matter
        // how often the handler runs per keyboard update.
        let table = keys::read_game_keyboard();
        let mut fired = self.hotkeys.poll_at(&table, now);
        // Prompt actions run only while their prompt is shown (or by name, below); shown prompts
        // answer their controller button.
        crate::button_prompt::step(&self.state, &table, now, &mut fired);
        if NAMED_ANY.swap(false, Ordering::Acquire) {
            for name in core::mem::take(&mut *NAMED.lock()) {
                match self.m.actions.iter().position(|a| a.name == name) {
                    Some(i) if !fired.contains(&i) => fired.push(i),
                    Some(_) => {}
                    None => crate::log!("no action `{name}` to run"),
                }
            }
        }
        let mut menu_block_until = 0u64;
        let mut held_pad: Option<viper_rt::pad::PadState> = None;
        let open = self.menus.iter().position(|mr| mr.menu.is_open());
        for (k, mr) in self.menus.iter_mut().enumerate() {
            if open == Some(k) {
                // The menu takes the keyboard and controller: collect its inputs (on any thread),
                // and let only the menu's own key through as a hotkey. When a search field or text
                // prompt is active, don't let a plain printable letter/digit menu key (like `M`)
                // close the menu so the player can still type that letter into the search box.
                let shift = table.is_down(Key::Shift);
                let key_inputs: Vec<Input> =
                    mr.presses.poll(&table, now).into_iter().filter_map(|k| Input::from_key(k, shift)).collect();
                let sources = crate::pad_menu::Sources::read(&table, now);
                let pad_state = mr.chord_filter.apply(mr.arbiter.pick(&sources, now), crate::pad_menu::active_chord());
                let pad_inputs: Vec<Input> = mr.pad_presses.poll(&pad_state, now).into_iter().filter_map(Input::from_pad).collect();
                let seen = key_inputs.len() + pad_inputs.len();
                let counted = mr.gate.filter(
                    key_inputs,
                    pad_inputs,
                    crate::pad_menu::keys_held(&table),
                    crate::pad_menu::pad_held(&pad_state),
                    now,
                );
                if counted.len() < seen {
                    crate::log!("menu: {} press(es) read twice counted once", seen - counted.len());
                }
                mr.queued.extend(counted);
                let typing_text = mr.prompt.is_some() || mr.menu.view().is_some_and(|v| v.search.is_some());
                let allow_menu_toggle = if !typing_text {
                    true
                } else {
                    self.hotkeys.bindings(mr.index).iter().any(|c| {
                        c.is_held(&table)
                            && (c.ctrl || c.alt || !matches!(Input::from_key(c.key, shift), Some(Input::Char(_))))
                    })
                };
                if allow_menu_toggle {
                    fired.retain(|&i| i == mr.index);
                } else {
                    fired.clear();
                }
                mr.block_until = now.saturating_add(MENU_CLOSE_BLOCK_GRACE_MS);
                menu_block_until = menu_block_until.max(mr.block_until);
            } else {
                // Never retain or process queued menu inputs while the menu is closed.
                mr.queued.clear();
                if open.is_none() && now < mr.block_until {
                    // A key or button that worked the menu is still held (Backspace / Esc / B
                    // that closed it): the game would take it as a fresh press (a punch, the
                    // pause menu) the moment its controls come back, so hold them until it's let go.
                    let bound: Vec<u8> =
                        self.hotkeys.bindings_or_none(mr.index).iter().filter_map(|c| c.vks().first().copied()).collect();
                    let pad_state = held_pad.get_or_insert_with(|| crate::pad_menu::menu_pad(&table, now));
                    if crate::pad_menu::menu_input_held(&table, &bound, pad_state) {
                        mr.block_until = now.saturating_add(MENU_CLOSE_BLOCK_GRACE_MS);
                    }
                    menu_block_until = menu_block_until.max(mr.block_until);
                }
            }
        }
        // Block game keyboard & controller controls on EVERY hook tick (~30 Hz across worker
        // threads), not just the home thread, and keep blocking briefly after closing so pressing
        // Esc or B to close the menu never leaks through to the game.
        if menu_block_until > now && !self.state.borrow().menu_allow_game_input {
            bus::set_menu_blocking_until(menu_block_until);
            block_menu_game_controls();
        } else if self.pad_host && !self.state.borrow().menu_allow_game_input {
            // Another mod's menu is up (or just closed). Mods from older VIper revisions disable a
            // list of control names, many of which this game doesn't have (the phone, most melee),
            // and let the game's controls back 350 ms after their menu closes even while the B /
            // Esc that closed it is still held (a punch). The host blocks every control action for
            // them, and keeps blocking until the menu's keys and buttons are let go.
            let blocking = bus::any_menu_blocking(now);
            let held = self.carry_block
                && crate::pad_menu::menu_input_held(&table, &[], held_pad.get_or_insert_with(|| crate::pad_menu::menu_pad(&table, now)));
            if blocking || held {
                if !blocking {
                    bus::set_menu_blocking_until(now.saturating_add(MENU_CLOSE_BLOCK_GRACE_MS));
                }
                self.carry_block = true;
                block_menu_game_controls();
            } else {
                self.carry_block = false;
            }
        }
        // Chord mask: the keys of a chord that fired stay marked on the bus until each is released,
        // so input mods (Keyboard & Mouse) ignore them meanwhile.
        if let Some(b) = &self.state.borrow().events.bus {
            for &i in &fired {
                if let Some(c) = self.hotkeys.bindings(i).iter().find(|c| c.is_held(&table)) {
                    b.chord_mark(&c.vks(), now);
                }
            }
            b.chord_refresh(&|vk| table.vk_down(vk), now);
        }
        let thread = sys::thread_id();
        let moves = self.gate.moves;
        let (admit, dropped) = self.gate.admit(thread, now, fired);
        if self.gate.moves != moves && self.gate.moves <= HOME_MOVES_LOGGED {
            crate::log!("actions now run on thread {thread} (the previous one stopped calling)");
        }
        if dropped > 0 {
            crate::log!("dropped {dropped} hotkey press(es) queued on another thread for over {QUEUED_PRESS_MAX_AGE_MS} ms");
        }
        let run = match admit {
            Admit::Defer { new_thread } => {
                if new_thread {
                    crate::log!("the cheat-input handler also ran on thread {thread}; presses seen there are queued for the home thread");
                }
                return;
            }
            Admit::Run(run) => run,
        };

        self.state.borrow_mut().service(now);
        self.language.tick(now);
        if !self.on_start.is_empty() && viper_rt::engine::local_ped() != 0 {
            let game = Game::new(&self.state, now);
            for mut f in core::mem::take(&mut self.on_start) {
                if let Err(e) = f(&game) {
                    crate::log!("start hook failed: {e}");
                }
            }
        }
        let timers_from = self.profiling().then(crate::profile::now_us);
        crate::schedule::run_due(&self.state, now);
        // Always: speech lines from every mod come in as events.
        self.deliver(now);
        if let Some(t) = timers_from {
            self.state.borrow_mut().profiler.add("timers", crate::profile::now_us().saturating_sub(t));
        }
        let retries = core::mem::take(&mut self.retries);
        for (i, since) in retries {
            self.run(i, since, now);
        }
        for i in run {
            if let Some(k) = self.menus.iter().position(|mr| mr.index == i) {
                self.toggle_menu(k, now);
            } else if self.menus.iter().any(|mr| mr.menu.is_open()) {
                // A press queued before the menu opened.
            } else if !self.retries.iter().any(|&(r, _)| r == i) {
                self.run(i, now, now);
            }
        }
        // A mod asked for its (first) menu to be opened ([`Game::open_menu`]).
        if core::mem::take(&mut self.state.borrow_mut().menu_request)
            && self.menus.first().is_some_and(|mr| !mr.menu.is_open())
        {
            self.toggle_menu(0, now);
        }
        self.pad_menu_tick(&table, now);
        self.start_prompt(now);
        self.drive_menu(now);
        crate::button_prompt::upkeep(&self.state, now);
        let spec = crate::textures::image_spec(&self.state.borrow());
        self.images.render(spec);
        self.speech_tick(now);
        let report = self.state.borrow_mut().profiler.due(now);
        if report {
            Game::new(&self.state, now).log_profile();
        }
    }

    /// Runs the event handlers: events from mods, then game events, then entity changes.
    fn deliver(&mut self, now: u64) {
        let profiling = self.profiling();
        let game = Game::new(&self.state, now);
        let Runtime { handlers, watcher, speech, speech_cfg, .. } = self;
        {
            let (mut raw, lost) = {
                let mut s = game.state.borrow_mut();
                let local = core::mem::take(&mut s.events.local);
                let mut seen = s.events.seen;
                let (raw, lost) = match &s.events.bus {
                    Some(b) => b.read(&mut seen),
                    None => (Vec::new(), 0),
                };
                s.events.seen = seen;
                let mut all = local;
                all.extend(raw);
                (all, lost)
            };
            if lost > 0 {
                crate::log!("events: {lost} event(s) from other mods were overwritten before this mod read them");
            }
            for r in raw.drain(..) {
                let Some(args) = Args::decode(&r.payload) else { continue };
                if r.name == bus::SPEECH_EVENT {
                    if let Some(w) = crate::speech::Wire::decode(&args, &r.sender) {
                        speech.take(w, &r.sender, now, speech_cfg);
                    }
                }
                if handlers.on.is_empty() {
                    continue;
                }
                let ev = ModEvent { name: r.name, sender: r.sender, args };
                for (name, f) in handlers.on.iter_mut().filter(|(n, _)| n == "*" || *n == ev.name) {
                    let from = profiling.then(crate::profile::now_us);
                    if let Err(e) = f(&game, &ev) {
                        crate::log!("event `{}` handler failed: {e}", ev.name);
                    }
                    if let Some(t) = from {
                        let label = alloc::format!("event:{name}");
                        game.state.borrow_mut().profiler.add(&label, crate::profile::now_us().saturating_sub(t));
                    }
                }
            }
        }
        let (game_paused, entities_paused) = {
            let s = game.state.borrow();
            (s.events.game_paused, s.events.entities_paused)
        };
        if game_paused {
            watcher.reset_player();
        }
        if entities_paused {
            watcher.reset_entities();
        }
        if !handlers.game.is_empty() && !game_paused {
            let mut events: Vec<GameEvent<'_>> = Vec::new();
            watcher.poll(&game, now, &mut events);
            for ev in &events {
                for f in handlers.game.iter_mut() {
                    let from = profiling.then(crate::profile::now_us);
                    if let Err(e) = f(&game, ev) {
                        crate::log!("game event `{}` handler failed: {e}", ev.name());
                    }
                    if let Some(t) = from {
                        let label = alloc::format!("event:{}", ev.name());
                        game.state.borrow_mut().profiler.add(&label, crate::profile::now_us().saturating_sub(t));
                    }
                }
            }
        }
        if (!handlers.created.is_empty() || !handlers.removed.is_empty()) && !entities_paused {
            let mut kinds: Vec<crate::EntityKind> = handlers.created.iter().map(|(k, _)| *k).chain(handlers.removed.iter().map(|(k, _)| *k)).collect();
            kinds.dedup();
            kinds.sort_by_key(|k| *k as u8);
            kinds.dedup();
            let (created, removed) = watcher.scan(&game, now, &kinds);
            for e in &created {
                for (_, f) in handlers.created.iter_mut().filter(|(k, _)| *k == e.kind()) {
                    if let Err(err) = f(&game, e) {
                        crate::log!("entity created handler failed: {err}");
                    }
                }
            }
            for r in &removed {
                for (_, f) in handlers.removed.iter_mut().filter(|(k, _)| *k == r.kind) {
                    if let Err(err) = f(&game, r) {
                        crate::log!("entity removed handler failed: {err}");
                    }
                }
            }
        }
    }

    /// Works out (once a second) whether this mod draws everyone's speech, then draws it.
    fn speech_tick(&mut self, now: u64) {
        if self.speech.host_at == 0 || now.saturating_sub(self.speech.host_at) >= SPEECH_HOST_CHECK_MS {
            self.speech.host_at = now.max(1);
            let was = self.speech.is_host;
            self.speech.is_host = match &self.state.borrow().events.bus {
                Some(b) => crate::speech::host_of(&b.exports(now)).as_deref() == Some(self.bus_name.as_str()),
                None => true,
            };
            if self.speech.is_host != was {
                crate::log!("speech: {}", if self.speech.is_host { "this mod draws every mod's speech lines" } else { "another mod draws speech lines" });
            }
        }
        let game = Game::new(&self.state, now);
        let from = self.profiling().then(crate::profile::now_us);
        self.speech.step(&game, now, &self.speech_cfg);
        if let Some(t) = from {
            game.state.borrow_mut().profiler.add("speech", crate::profile::now_us().saturating_sub(t));
        }
    }

    fn profiling(&self) -> bool {
        self.state.borrow().profiler.actions
    }

    fn toggle_menu(&mut self, k: usize, now: u64) {
        if self.menus.iter().enumerate().any(|(j, mr)| j != k && mr.menu.is_open()) {
            return; // another menu has the keyboard
        }
        let Some(mr) = self.menus.get_mut(k) else { return };
        if mr.menu.is_open() {
            mr.menu.close();
            mr.queued.clear();
            mr.presses = KeyPresses::new();
            mr.pad_presses = PadPresses::new();
            mr.block_until = now.saturating_add(MENU_CLOSE_BLOCK_GRACE_MS);
            if !self.state.borrow().menu_allow_game_input {
                bus::set_menu_blocking_until(mr.block_until);
            }
            if mr.prompt.is_none() {
                let game = Game::new(&self.state, now);
                if let Err(e) = mr.handler.event(&game, &mut mr.menu, Event::Closed) {
                    crate::log!("menu: {e}");
                }
            }
            return;
        }
        let game = Game::new(&self.state, now);
        if mr.failed {
            // The menu can't be drawn: don't let an invisible menu take the keyboard.
            crate::log!("menu: not opened, it can't be shown (see the earlier `menu:` line)");
            let _ = game.notify(&crate::i18n::FRAMEWORK.t("runtime.menu_unsupported"));
            return;
        }
        match mr.handler.open(&game) {
            Ok(page) => {
                mr.menu.open(page);
                let table = keys::read_game_keyboard();
                let sources = crate::pad_menu::Sources::read(&table, now);
                crate::log!("menu opened; {}", sources.describe(viper_rt::pad::gameinput_status()));
                mr.sync_input(&table, &sources, now);
                mr.queued.clear();
                mr.block_until = now.saturating_add(MENU_CLOSE_BLOCK_GRACE_MS);
                if !self.state.borrow().menu_allow_game_input {
                    bus::set_menu_blocking_until(mr.block_until);
                    block_menu_game_controls();
                }
            }
            Err(e) => crate::log!("menu: can't open: {e}"),
        }
    }

    /// The chord (`[viper] pad_menu_chord`, the host's) opens or closes the mod menus
    /// ([`crate::pad_menu`]). Home thread.
    fn pad_menu_tick(&mut self, table: &keys::KeyTable, now: u64) {
        if !self.settings.pad_menu {
            return;
        }
        // Who hosts the chord, once a second: mods start, stop and reload. The host keeps its menu
        // first on the bus, where older mods look for the host.
        if self.menus.first().is_some_and(|mr| mr.index != usize::MAX)
            && (self.pad_host_at == 0 || now.saturating_sub(self.pad_host_at) >= PAD_HOST_CHECK_MS)
        {
            self.pad_host_at = now.max(1);
            if let Some(b) = &self.state.borrow().events.bus {
                let exports = b.exports(now);
                let host = crate::pad_menu::host_of(&exports);
                let own = (self.settings.pad_menu_chord, self.settings.pad_menu_hold_ms);
                let chord = crate::pad_menu::chord_of(&exports, host.as_deref(), own);
                let was = (self.pad_host, self.pad_chord);
                self.pad_host = host.as_deref() == Some(self.bus_name.as_str());
                self.pad_any_host = host.is_some();
                self.pad_relay = crate::pad_menu::relay_needed(&exports);
                self.pad_chord = chord;
                crate::pad_menu::set_active_chord(chord.0);
                let named = viper_rt::pad::format_chord(chord.0);
                if self.pad_host && b.promote_export(bus::KIND_MENU) {
                    crate::log!("pad menu: this mod hosts the chord, {named} held {} ms (its menu moved first on the bus for older mods)", chord.1);
                } else if (self.pad_host, self.pad_chord) != was {
                    crate::log!("pad menu: {named} held {} ms, hosted by {}", chord.1, host.as_deref().unwrap_or("no mod"));
                }
            }
        }
        let sources = crate::pad_menu::Sources::read(table, now);
        // While any menu is up, the host relays the pad to the bus for the menus of mods without a
        // controller-menu level (they may read the bus, not the game's own pad devices); a last
        // empty reading when it stops. Never for the others: they read the devices themselves, and
        // the relay lagging the device made every short press two menu inputs.
        if self.pad_host && self.pad_relay && bus::any_menu_blocking(now) {
            bus::publish_raw_pad_buttons(crate::pad_menu::relay_buttons(&sources), now);
            self.relaying = true;
        } else if core::mem::take(&mut self.relaying) {
            bus::publish_raw_pad_buttons(0, now);
        }
        let (chord, hold_ms) = self.pad_chord;
        let held = sources.pad().buttons & chord;
        // Every chord button down (not L3 + R3, whose tap is the game's focus mode): block the game's
        // controls from now on, so the chord's buttons do nothing in the game while held (a held
        // View would open the map). It isn't a combination the game uses.
        if held == chord
            && self.pad_any_host
            && crate::pad_menu::blocks_while_pending(chord)
            && !self.state.borrow().menu_allow_game_input
        {
            if self.chord_block_until == 0 {
                crate::log!("pad menu: {} down, game controls held back", viper_rt::pad::format_chord(chord));
            }
            self.chord_block_until = now.saturating_add(MENU_CLOSE_BLOCK_GRACE_MS);
        }
        // Once blocking (the chord went down, or its hold opened or closed a menu), the game's
        // controls stay blocked until every chord button is let go (focus mode / look behind / the
        // camera would toggle on their release otherwise).
        if self.chord_block_until != 0 {
            if held != 0 {
                self.chord_block_until = now.saturating_add(MENU_CLOSE_BLOCK_GRACE_MS);
            }
            if now < self.chord_block_until {
                if !self.state.borrow().menu_allow_game_input {
                    block_menu_game_controls();
                }
            } else {
                self.chord_block_until = 0;
            }
        }
        // A hold, not a press: a short press does nothing here.
        if !self.chord.update(held == chord, now, hold_ms) {
            return;
        }
        let named = viper_rt::pad::format_chord(chord);
        crate::log!("pad menu: {named} held {hold_ms} ms");
        if !self.state.borrow().menu_allow_game_input {
            self.chord_block_until = now.saturating_add(MENU_CLOSE_BLOCK_GRACE_MS);
            block_menu_game_controls();
        }
        if let Some(k) = self.menus.iter().position(|mr| mr.menu.is_open()) {
            if self.menus[k].prompt.is_none() {
                crate::log!("pad menu: closed with {named}");
                self.toggle_menu(k, now);
            }
            return;
        }
        if bus::any_menu_blocking(now) {
            return; // another mod's menu is up: that mod closes it
        }
        let own = self.menus.first().is_some_and(|mr| mr.index != usize::MAX);
        let exports = self.state.borrow().events.bus.as_ref().map(|b| b.exports(now)).unwrap_or_default();
        let list = crate::pad_menu::menus_of(&exports);
        let host = crate::pad_menu::host_of(&exports);
        match host {
            None if own => self.toggle_menu(0, now),
            None => {}
            Some(host) if host != self.bus_name => {} // the host mod shows the picker
            Some(_) if list.len() == 1 => {
                crate::log!("pad menu: opened with {named}");
                self.toggle_menu(0, now);
            }
            Some(_) => {
                let k = match self.picker {
                    Some(k) => k,
                    None => {
                        let mut mr = MenuRuntime::new(usize::MAX, Box::new(NoMenu));
                        mr.nth = self.menus.len() as u16;
                        self.menus.push(mr);
                        self.menus.len() - 1
                    }
                };
                self.picker = Some(k);
                crate::log!("pad menu: picker with {} mod menus", list.len());
                self.menus[k].handler = crate::pad_menu::picker(list, &self.bus_name);
                self.toggle_menu(k, now);
            }
        }
    }

    /// Shows a text prompt a mod asked for ([`Game::ask_text`]).
    fn start_prompt(&mut self, now: u64) {
        let Some(req) = self.state.borrow_mut().prompt_request.take() else { return };
        let any_open = self.menus.iter().any(|mr| mr.menu.is_open());
        if self.menus.is_empty() {
            self.menus.push(MenuRuntime::new(usize::MAX, Box::new(NoMenu)));
        }
        let mr = &mut self.menus[0];
        let game = Game::new(&self.state, now);
        if mr.failed || any_open {
            let why = if mr.failed { "the menu can't be shown" } else { "the mod's menu is open" };
            crate::log!("text prompt `{}`: not shown, {why}", req.title);
            if let Err(e) = (req.done)(&game, None) {
                crate::log!("text prompt: the answer's handler failed: {e}");
            }
            return;
        }
        let (p, page) = crate::prompt::Prompt::open(req);
        mr.menu.open(page);
        let table = keys::read_game_keyboard();
        mr.sync_input(&table, &crate::pad_menu::Sources::read(&table, now), now);
        mr.queued.clear();
        mr.prompt = Some(p);
        self.state.borrow_mut().prompt_open = true;
    }

    /// Applies the menu's queued key presses and shows the result.
    fn drive_menu(&mut self, now: u64) {
        for k in 0..self.menus.len() {
            self.drive_one_menu(k, now);
        }
    }

    fn drive_one_menu(&mut self, k: usize, now: u64) {
        let mr = &mut self.menus[k];
        let MenuRuntime { handler, menu, queued, prompt, .. } = mr;
        let mut answer: Option<Option<String>> = None;
        if core::mem::take(&mut self.state.borrow_mut().prompt_cancel) && prompt.is_some() {
            menu.close();
            queued.clear();
            answer = Some(None);
        }
        if menu.is_open() {
            for input in core::mem::take(queued) {
                if !matches!(input, Input::Char(_)) {
                    crate::log!("menu: {input:?}");
                }
                match (menu.input(input), prompt.as_mut()) {
                    (Some(event), Some(p)) => {
                        if let Some(a) = p.event(menu, event) {
                            answer = Some(a);
                        }
                    }
                    (Some(event), None) => {
                        let game = Game::new(&self.state, now);
                        if let Err(e) = handler.event(&game, menu, event) {
                            crate::log!("menu: {e}");
                        }
                    }
                    (None, _) => {}
                }
                if !menu.is_open() {
                    queued.clear();
                    break;
                }
            }
        } else {
            queued.clear();
        }
        if let Some(mut p) = prompt.take() {
            if answer.is_none() && menu.is_open() {
                *prompt = Some(p);
            } else {
                // Answered, or closed some other way (the menu key): cancelled.
                self.state.borrow_mut().prompt_open = false;
                let game = Game::new(&self.state, now);
                p.finish(&game, answer.flatten());
            }
        }
        let open = menu.is_open() && prompt.is_none();
        if open {
            handler.tick(&Game::new(&self.state, now), menu);
        }
        if core::mem::replace(&mut mr.was_open, open) && !open {
            crate::log!("menu: closed");
            handler.closed(&Game::new(&self.state, now));
        }
        if menu.is_open() {
            mr.block_until = now.saturating_add(MENU_CLOSE_BLOCK_GRACE_MS);
        }
        if (menu.is_open() || now < mr.block_until) && !self.state.borrow().menu_allow_game_input {
            bus::set_menu_blocking_until(mr.block_until);
            block_menu_game_controls();
        }
        mr.render();
    }

    /// Runs action `i`, first attempted at `since`.
    fn run(&mut self, i: usize, since: u64, now: u64) {
        let game = Game::new(&self.state, now);
        let a = &mut self.m.actions[i];
        let from = game.state.borrow().profiler.actions.then(crate::profile::now_us);
        let result = (a.run)(&game);
        if let Some(t) = from {
            let us = crate::profile::now_us().saturating_sub(t);
            game.state.borrow_mut().profiler.add(&alloc::format!("action:{}", a.name), us);
        }
        match result {
            Ok(()) => {
                if since != now {
                    crate::log!("action `{}` done after waiting {} ms", a.name, now - since);
                }
            }
            Err(Error::ModelStreaming) if now.saturating_sub(since) < self.settings.model_wait_ms => {
                if since == now {
                    crate::log!("action `{}`: waiting for a model to stream in", a.name);
                }
                self.retries.push((i, since));
            }
            Err(Error::ModelStreaming) => crate::log!("action `{}` failed: {}", a.name, Error::ModelNotLoaded),
            Err(e) => crate::log!("action `{}` failed: {e}", a.name),
        }
    }
}

/// The images a mod shows ([`Game::show_image`]): their own instance of the menu movie (its image
/// layer), created the first time an image is shown.
#[derive(Default)]
struct ImageRuntime {
    movie: Option<ui::Movie>,
    failed: bool,
    /// The image set the movie shows now.
    shown: String,
}

impl ImageRuntime {
    fn render(&mut self, spec: String) {
        if spec == self.shown || self.failed {
            return;
        }
        if self.movie.is_none() {
            let (slot, _) = link::slot();
            let name = alloc::format!("viper_images_{slot}");
            // SAFETY: on the home thread, inside the hook. A scene id apart from the menus' ones.
            match unsafe { ui::Movie::create(MENU_MOVIE, &name, slot.wrapping_add(0x100)) } {
                Ok(m) => self.movie = Some(m),
                Err(e) => {
                    crate::log!("images: can't be shown: {e}");
                    self.failed = true;
                    return;
                }
            }
        }
        let Some(movie) = &mut self.movie else { return };
        if !movie.on_screen() {
            if !movie.ready() {
                return;
            }
            if let Err(e) = movie.show() {
                crate::log!("images: can't be shown: {e}");
                self.failed = true;
                return;
            }
        }
        match movie.invoke("root.viper_images", &[ui::Arg::Str(&spec)]) {
            None => {}
            Some(ok) => {
                if !ok {
                    crate::log!("images: the movie didn't take the update");
                }
                self.shown = spec;
            }
        }
    }
}

/// A mod's menu while the game runs.
struct MenuRuntime {
    /// The index of the action that opens and closes it.
    index: usize,
    handler: Box<dyn MenuHandler>,
    menu: Menu,
    presses: KeyPresses,
    pad_presses: PadPresses,
    /// One pad source at a time, and one menu input per physical press across the keyboard and
    /// the pad ([`crate::pad_menu::Arbiter`], [`crate::pad_menu::PressGate`]).
    arbiter: crate::pad_menu::Arbiter,
    /// Hides the chord's buttons from the menu while they are held together.
    chord_filter: crate::pad_menu::ChordFilter,
    gate: crate::pad_menu::PressGate,
    /// Menu inputs seen while open (keyboard + controller), applied on the home thread.
    queued: Vec<Input>,
    movie: Option<ui::Movie>,
    /// A text prompt on screen ([`Game::ask_text`]); it has the menu while it is open.
    prompt: Option<crate::prompt::Prompt>,
    /// The movie couldn't be created; the menu works but isn't shown.
    failed: bool,
    /// Which of the mod's menus this is (0 = the first); later ones get their own movie and scene.
    nth: u16,
    /// What the movie shows now (`None`: hidden).
    shown: Option<View>,
    /// Keep blocking conflicting game controls until this timestamp (ms) so closing the menu
    /// with Esc doesn't leak through and open the map/pause menu.
    block_until: u64,
    /// The mod's own menu was open after the last tick (to call [`MenuHandler::closed`]).
    was_open: bool,
}

/// The menu of a mod that registered none, made when it first asks for text.
struct NoMenu;

impl MenuHandler for NoMenu {
    fn open(&mut self, _: &Game<'_>) -> crate::Result<crate::menu::Page> {
        Err(Error::NotFound)
    }
    fn event(&mut self, _: &Game<'_>, _: &mut Menu, _: Event) -> crate::Result<()> {
        Ok(())
    }
}

impl MenuRuntime {
    fn new(index: usize, handler: Box<dyn MenuHandler>) -> Self {
        Self {
            index,
            handler,
            menu: Menu::new(),
            presses: KeyPresses::new(),
            pad_presses: PadPresses::new(),
            arbiter: Default::default(),
            chord_filter: Default::default(),
            gate: Default::default(),
            queued: Vec::new(),
            movie: None,
            prompt: None,
            failed: false,
            nth: 0,
            shown: None,
            block_until: 0,
            was_open: false,
        }
    }

    /// Brings the movie up to date with the menu.
    /// Starts input over as the menu opens: what is held now (the key or buttons that opened
    /// it) doesn't count as a press in the menu.
    fn sync_input(&mut self, table: &keys::KeyTable, sources: &crate::pad_menu::Sources, now: u64) {
        self.presses.sync(table);
        self.arbiter.sync(sources);
        let all = self.chord_filter.apply(sources.pad(), crate::pad_menu::active_chord());
        let pad = self.chord_filter.hide(self.arbiter.pick(sources, now));
        self.pad_presses.sync(&all);
        self.gate.sync(crate::pad_menu::keys_held(table), crate::pad_menu::pad_held(&pad) | crate::pad_menu::pad_held(&all), now);
    }

    fn render(&mut self) {
        let view = self.menu.view();
        if view == self.shown || self.failed {
            return;
        }
        if view.is_some() && self.movie.is_none() {
            // SAFETY: on the home thread, inside the hook.
            // Each linked mod has its own scene and movie name.
            // A mod's second, third, ... menu gets its own name and a scene id well apart from
            // every slot's first one (and below the hot-reload generation stride).
            let (slot, count) = link::slot();
            let mut name = if count > 1 { alloc::format!("viper_menu_{slot}") } else { "viper_menu".into() };
            if self.nth > 0 {
                name = alloc::format!("{name}_m{}", self.nth);
            }
            let scene = slot.wrapping_add(0x2000u16.wrapping_mul(self.nth.min(7)));
            match unsafe { ui::Movie::create(MENU_MOVIE, &name, scene) } {
                Ok(m) => {
                    crate::log!("menu: movie loaded");
                    self.movie = Some(m);
                }
                Err(e) => {
                    crate::log!("menu: can't be shown: {e}");
                    self.failed = true;
                    // An invisible menu would still take the keyboard: close it.
                    self.menu.close();
                    return;
                }
            }
        }
        let Some(movie) = &mut self.movie else { return };
        if view.is_some() && !movie.on_screen() {
            if !movie.ready() {
                return; // the game runs the movie's first frame first: try again next call
            }
            match movie.show() {
                Ok(()) => crate::log!("menu: on screen"),
                Err(e) => {
                    crate::log!("menu: can't be shown: {e}");
                    self.failed = true;
                    self.menu.close();
                    return;
                }
            }
        }
        let done = match &view {
            Some(v) => {
                let counter = alloc::format!("{}/{}", v.position, v.count);
                let rows = encode_rows(&v.rows);
                let highlighted = v.highlighted.map_or(-1, |h| h as i32);
                let search_label = crate::i18n::FRAMEWORK.t("menu.search");
                let no_matches = crate::i18n::FRAMEWORK.t("menu.no_matches");
                movie.invoke(
                    "root.viper_set",
                    &[
                        ui::Arg::Str(&v.title),
                        v.search.as_deref().map_or(ui::Arg::Null, ui::Arg::Str),
                        ui::Arg::Str(&counter),
                        ui::Arg::Str(&rows),
                        ui::Arg::Int(highlighted),
                        ui::Arg::Str(&v.description),
                        ui::Arg::Str(&search_label),
                        ui::Arg::Str(&no_matches),
                    ],
                )
            }
            None => movie.invoke("root.viper_hide", &[]),
        };
        match done {
            // Not ready yet (the game runs the movie's first frame first): try again next call.
            None => {}
            Some(ok) => {
                if !ok {
                    crate::log!("menu: the movie didn't take the update");
                } else if self.shown.is_none() && view.is_some() {
                    crate::log!("menu: shown");
                }
                if ok {
                    if let Some(v) = &view {
                        if self.shown.as_ref().map(|s| &s.title) != Some(&v.title) {
                            // One line per page opened: what the player reads, in which language.
                            let labels: Vec<&str> = v.rows.iter().take(4).map(|r| r.label.as_str()).collect();
                            crate::log!("menu: page \"{}\" [{}]: {}", v.title, crate::i18n::language().code, labels.join(" | "));
                        }
                    }
                }
                self.shown = view;
            }
        }
    }
}

/// How long (ms) to keep blocking conflicting game controls after the menu closes, so pressing
/// Esc to close the menu doesn't also trigger the game's pause/map screen while Esc is released.
const MENU_CLOSE_BLOCK_GRACE_MS: u64 = 350;

/// How often a mod works out whether it draws every mod's speech lines.
const SPEECH_HOST_CHECK_MS: u64 = 1000;

/// How often a mod works out whether it hosts the controller menu chord.
const PAD_HOST_CHECK_MS: u64 = 1000;

/// How long each menu tick keeps every control action disabled for (the game holds this deadline
/// itself, between VIper's hook calls).
const MENU_BLOCK_ALL_MS: u32 = 120;

/// Controls disabled each tick while the menu is open (and briefly after closing) when
/// `menu_blocks_game_input` is enabled, so neither keyboard nor controller inputs leak through
/// into gameplay, vehicles, phone, map, or pause menus in the background.
const MENU_BLOCKED_CONTROLS: &[crate::controls::Control] = &[
    // Phone, map, pause, frontend & wheel menus
    crate::controls::PHONE,
    crate::controls::Control::named("INPUT_CELLPHONE_UP"),
    crate::controls::Control::named("INPUT_CELLPHONE_DOWN"),
    crate::controls::Control::named("INPUT_CELLPHONE_LEFT"),
    crate::controls::Control::named("INPUT_CELLPHONE_RIGHT"),
    crate::controls::Control::named("INPUT_CELLPHONE_SELECT"),
    crate::controls::Control::named("INPUT_CELLPHONE_CANCEL"),
    crate::controls::Control::named("INPUT_CELLPHONE_OPTION"),
    crate::controls::Control::named("INPUT_CELLPHONE_EXTRA_OPTION"),
    crate::controls::Control::named("INPUT_PHONE_UP"),
    crate::controls::Control::named("INPUT_PHONE_DOWN"),
    crate::controls::Control::named("INPUT_PHONE_LEFT"),
    crate::controls::Control::named("INPUT_PHONE_RIGHT"),
    crate::controls::Control::named("INPUT_PHONE_SELECT"),
    crate::controls::Control::named("INPUT_PHONE_CANCEL"),
    crate::controls::Control::named("INPUT_PHONE_OPTION"),
    crate::controls::Control::named("INPUT_PHONE_EXTRA_OPTION"),
    crate::controls::Control::named("INPUT_MAP"),
    crate::controls::Control::named("INPUT_PAUSE_MENU"),
    crate::controls::Control::named("INPUT_MAP_MENU_ACCEPT"),
    crate::controls::Control::named("INPUT_MAP_MENU_LEFT"),
    crate::controls::Control::named("INPUT_MAP_MENU_RIGHT"),
    crate::controls::Control::named("INPUT_PLAYER_MENU"),
    crate::controls::Control::named("INPUT_OPEN_WHEEL_MENU"),
    crate::controls::Control::named("INPUT_VEH_OPEN_VEHICLE_MENU"),
    crate::controls::Control::named("INPUT_OPEN_VEHICLE_TRUNK_MENU"),
    crate::controls::Control::named("INPUT_GAME_MENU_UP"),
    crate::controls::Control::named("INPUT_GAME_MENU_DOWN"),
    crate::controls::Control::named("INPUT_GAME_MENU_LEFT"),
    crate::controls::Control::named("INPUT_GAME_MENU_RIGHT"),
    crate::controls::Control::named("INPUT_GAME_MENU_ACCEPT"),
    crate::controls::Control::named("INPUT_GAME_MENU_CANCEL"),
    crate::controls::Control::named("INPUT_GAME_MENU_OPTION"),
    crate::controls::Control::named("INPUT_FRONTEND_UP"),
    crate::controls::Control::named("INPUT_FRONTEND_DOWN"),
    crate::controls::Control::named("INPUT_FRONTEND_LEFT"),
    crate::controls::Control::named("INPUT_FRONTEND_RIGHT"),
    crate::controls::FRONTEND_ACCEPT,
    crate::controls::Control::named("INPUT_FRONTEND_CANCEL"),
    crate::controls::FRONTEND_PAUSE,
    crate::controls::Control::named("INPUT_FRONTEND_PAUSE_ALTERNATE"),
    crate::controls::Control::named("INPUT_CHARACTER_WHEEL"),
    crate::controls::Control::named("INPUT_HUD_SPECIAL"),
    crate::controls::Control::named("INPUT_SELECT_WEAPON"),
    // On-foot movement & camera
    crate::controls::MOVE_LR,
    crate::controls::MOVE_UD,
    crate::controls::Control::named("INPUT_MOVE_UP_ONLY"),
    crate::controls::Control::named("INPUT_MOVE_DOWN_ONLY"),
    crate::controls::Control::named("INPUT_MOVE_LEFT_ONLY"),
    crate::controls::Control::named("INPUT_MOVE_RIGHT_ONLY"),
    crate::controls::LOOK_LR,
    crate::controls::LOOK_UD,
    crate::controls::Control::named("INPUT_LOOK_BEHIND"),
    crate::controls::Control::named("INPUT_NEXT_CAMERA"),
    crate::controls::Control::named("INPUT_AIM_SWITCH_SHOULDER"),
    crate::controls::Control::named("INPUT_SWITCH_SHOULDER"),
    // On-foot actions, combat & interactions
    crate::controls::JUMP,
    crate::controls::SPRINT,
    crate::controls::DUCK,
    crate::controls::COVER,
    crate::controls::ENTER,
    crate::controls::CONTEXT,
    crate::controls::Control::named("INPUT_CONTEXT_SECONDARY"),
    crate::controls::ATTACK,
    crate::controls::Control::named("INPUT_ATTACK2"),
    crate::controls::AIM,
    crate::controls::Control::named("INPUT_ACCURATE_AIM"),
    crate::controls::RELOAD,
    crate::controls::Control::named("INPUT_MELEE_ATTACK"),
    crate::controls::Control::named("INPUT_MELEE_ATTACK_LIGHT"),
    crate::controls::Control::named("INPUT_MELEE_ATTACK_HEAVY"),
    crate::controls::Control::named("INPUT_MELEE_ATTACK_ALTERNATE"),
    crate::controls::Control::named("INPUT_MELEE_BLOCK"),
    crate::controls::Control::named("INPUT_MELEE_GRAPPLE"),
    crate::controls::Control::named("INPUT_DETONATE"),
    crate::controls::Control::named("INPUT_DIVE"),
    crate::controls::Control::named("INPUT_PICKUP"),
    crate::controls::Control::named("INPUT_PICKUP_CARRIABLE"),
    crate::controls::Control::named("INPUT_PICKUP_CARRIABLE2"),
    crate::controls::Control::named("INPUT_PICKUP_CARRIABLE_FROM_PARENT"),
    crate::controls::Control::named("INPUT_INTERACT_LOCKON"),
    crate::controls::Control::named("INPUT_DROP_WEAPON"),
    crate::controls::Control::named("INPUT_DROP_AMMO"),
    crate::controls::Control::named("INPUT_NEXT_WEAPON"),
    crate::controls::Control::named("INPUT_PREV_WEAPON"),
    crate::controls::Control::named("INPUT_SELECT_NEXT_WEAPON"),
    crate::controls::Control::named("INPUT_SELECT_PREV_WEAPON"),
    crate::controls::Control::named("INPUT_QUICK_SWAP_WEAPON"),
    crate::controls::Control::named("INPUT_SNIPER_ZOOM_IN"),
    crate::controls::Control::named("INPUT_SNIPER_ZOOM_OUT"),
    crate::controls::Control::named("INPUT_SPECIAL_ABILITY"),
    crate::controls::Control::named("INPUT_SPECIAL_ABILITY_SECONDARY"),
    crate::controls::Control::named("INPUT_TALK"),
    crate::controls::Control::named("INPUT_MULTIPLAYER_INFO"),
    crate::controls::Control::named("INPUT_PARACHUTE_DEPLOY"),
    crate::controls::Control::named("INPUT_PARACHUTE_DETACH"),
    crate::controls::Control::named("INPUT_PARACHUTE_BRAKE_LEFT"),
    crate::controls::Control::named("INPUT_PARACHUTE_BRAKE_RIGHT"),
    // Vehicle, bike & aircraft controls
    crate::controls::VEH_ACCELERATE,
    crate::controls::Control::named("INPUT_VEH_BRAKE"),
    crate::controls::Control::named("INPUT_VEH_MOVE_LR"),
    crate::controls::Control::named("INPUT_VEH_MOVE_UD"),
    crate::controls::Control::named("INPUT_VEH_MOVE_UP_ONLY"),
    crate::controls::Control::named("INPUT_VEH_MOVE_DOWN_ONLY"),
    crate::controls::Control::named("INPUT_VEH_MOVE_LEFT_ONLY"),
    crate::controls::Control::named("INPUT_VEH_MOVE_RIGHT_ONLY"),
    crate::controls::Control::named("INPUT_VEH_HANDBRAKE"),
    crate::controls::Control::named("INPUT_VEH_HORN"),
    crate::controls::Control::named("INPUT_VEH_EXIT"),
    crate::controls::Control::named("INPUT_VEH_HEADLIGHT"),
    crate::controls::Control::named("INPUT_VEH_DUCK"),
    crate::controls::Control::named("INPUT_VEH_AIM"),
    crate::controls::Control::named("INPUT_VEH_ATTACK"),
    crate::controls::Control::named("INPUT_VEH_ATTACK2"),
    crate::controls::Control::named("INPUT_VEH_RADIO_WHEEL"),
    crate::controls::Control::named("INPUT_VEH_NEXT_RADIO"),
    crate::controls::Control::named("INPUT_VEH_PREV_RADIO"),
    crate::controls::Control::named("INPUT_VEH_LOOK_BEHIND"),
    crate::controls::Control::named("INPUT_VEH_CIN_CAM"),
    crate::controls::Control::named("INPUT_VEH_INDICATOR_LEFT"),
    crate::controls::Control::named("INPUT_VEH_INDICATOR_RIGHT"),
    crate::controls::Control::named("INPUT_VEH_PUSHBIKE_SPRINT"),
    crate::controls::Control::named("INPUT_VEH_PUSHBIKE_FRONT_BRAKE"),
    crate::controls::Control::named("INPUT_VEH_FLY_THROTTLE_UP"),
    crate::controls::Control::named("INPUT_VEH_FLY_THROTTLE_DOWN"),
    crate::controls::Control::named("INPUT_VEH_FLY_YAW_LEFT"),
    crate::controls::Control::named("INPUT_VEH_FLY_YAW_RIGHT"),
    crate::controls::Control::named("INPUT_VEH_FLY_ROLL_LR"),
    crate::controls::Control::named("INPUT_VEH_FLY_PITCH_UD"),
    // Script pad inputs
    crate::controls::Control::named("INPUT_SCRIPT_PAD_UP"),
    crate::controls::Control::named("INPUT_SCRIPT_PAD_DOWN"),
    crate::controls::Control::named("INPUT_SCRIPT_PAD_LEFT"),
    crate::controls::Control::named("INPUT_SCRIPT_PAD_RIGHT"),
    crate::controls::Control::named("INPUT_SCRIPT_RDOWN"),
    crate::controls::Control::named("INPUT_SCRIPT_RRIGHT"),
    crate::controls::Control::named("INPUT_SCRIPT_RLEFT"),
    crate::controls::Control::named("INPUT_SCRIPT_RUP"),
    crate::controls::Control::named("INPUT_SCRIPT_LB"),
    crate::controls::Control::named("INPUT_SCRIPT_RB"),
    crate::controls::Control::named("INPUT_SCRIPT_LT"),
    crate::controls::Control::named("INPUT_SCRIPT_RT"),
    crate::controls::Control::named("INPUT_SCRIPT_LS"),
    crate::controls::Control::named("INPUT_SCRIPT_RS"),
    crate::controls::Control::named("INPUT_SCRIPT_SELECT"),
];

fn block_menu_game_controls() {
    // Every control action the player's pad has, whatever drives it (its face buttons, D-pad,
    // shoulders, triggers and sticks, keys, mouse): the phone on D-pad up, melee on B / Circle and
    // all the rest, with a deadline the game keeps between hook calls.
    viper_rt::engine::controls::disable_all_for(MENU_BLOCK_ALL_MS);
    // And by name, with the actions bound to the same input (also where the above is missing).
    for &ctrl in MENU_BLOCKED_CONTROLS {
        crate::controls::disable_with_related_raw(ctrl);
    }
}

/// The rows as the movie takes them: one per line, `kind \t label \t detail`.
fn encode_rows(rows: &[Row]) -> String {
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    let mut out = String::new();
    for (i, r) in rows.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(match r.kind {
            RowKind::Action => "a",
            RowKind::Submenu => "s",
            RowKind::Toggle(false) => "0",
            RowKind::Toggle(true) => "1",
        });
        out.push('\t');
        out.push_str(&clean(&r.label));
        out.push('\t');
        out.push_str(&clean(&r.detail));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_thread_runs_presses_at_once() {
        let mut g = ThreadGate::new(7);
        assert_eq!(g.admit(7, 0, vec![1, 0]), (Admit::Run(vec![1, 0]), 0));
        assert_eq!(g.admit(7, 1, vec![]), (Admit::Run(vec![]), 0));
    }

    #[test]
    fn other_threads_queue_for_the_home_thread() {
        let mut g = ThreadGate::new(7);
        assert_eq!(g.admit(9, 100, vec![2]), (Admit::Defer { new_thread: true }, 0));
        assert_eq!(
            g.admit(9, 110, vec![2, 3]),
            (Admit::Defer { new_thread: false }, 0),
            "a repeat isn't queued twice"
        );
        assert_eq!(
            g.admit(7, 120, vec![3, 4]),
            (Admit::Run(vec![2, 3, 4]), 0),
            "queued first, no duplicates"
        );
        assert_eq!(g.admit(7, 130, vec![]), (Admit::Run(vec![]), 0), "the queue is emptied");
    }

    #[test]
    fn a_quiet_home_thread_hands_over() {
        let mut g = ThreadGate::new(1);
        assert_eq!(g.admit(1, 100, vec![]).0, Admit::Run(vec![]));
        assert_eq!(g.admit(2, 300, vec![5]).0, Admit::Defer { new_thread: true }, "home seen recently");
        assert_eq!(g.admit(3, 100 + HOME_STALE_MS + 1, vec![]).0, Admit::Run(vec![5]), "takes over, runs the queue");
        assert_eq!(g.moves, 1);
        assert!(matches!(g.admit(1, 700, vec![]).0, Admit::Defer { .. }), "the old home is foreign now");
    }

    #[test]
    fn stale_queued_presses_are_dropped() {
        // Only when no thread at all calls for that long (e.g. while the game loads).
        let mut g = ThreadGate::new(1);
        g.admit(1, 0, vec![]);
        g.admit(2, 0, vec![0]);
        assert_eq!(g.admit(1, QUEUED_PRESS_MAX_AGE_MS + 1, vec![1]), (Admit::Run(vec![1]), 1));
    }

    #[test]
    fn foreign_thread_logging_is_bounded() {
        let mut g = ThreadGate::new(0);
        let new: usize = (1..=20)
            .filter(|&t| g.admit(t, 0, vec![]).0 == Admit::Defer { new_thread: true })
            .count();
        assert_eq!(new, FOREIGN_THREADS_LOGGED);
    }
}
