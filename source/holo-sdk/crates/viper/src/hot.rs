//! Hot reload: loading mods into the running game, and replacing them when they are rebuilt.
//!
//! A mod linked into the executable lives as long as the game. For a mod you are working on, the
//! **hot-reload host** does better: it watches a folder (`hotreload\` next to the game; see
//! [`viper_layout::HOT_DIR`]) and, while the game runs, loads every mod DLL in it. When a DLL
//! changes (a new build copied over it) or its settings do (`viper.toml`, or `<name>.toml` next to
//! the DLL), the host loads the new build next to the running one, stops the running one (its
//! [`Mod::on_unload`] hooks run, its menu closes) and hands every later hook call to the new one.
//! No restart, and any mod built with `viper::register!` works as it is.
//!
//! The host is itself a mod: VIper's `viper_hotload.dll` is nothing but
//!
//! ```ignore
//! viper::register!(|m: &mut viper::Mod| viper::hot::host(m));
//! ```
//!
//! `viper.exe` links it automatically when the `hotreload` folder exists (and leaves out
//! `mods\<name>.dll` when `hotreload\<name>.dll` is there, so a mod never runs twice); with an
//! older launcher, put `viper_hotload.dll` in `mods`.
//!
//! How a mod is loaded (see `viper_rt::hot` for the details):
//!
//! 1. once the DLL has stopped changing (two polls 500 ms apart see the same size and time), the
//!    host reads it, checks it is a 64-bit DLL, and copies it to a new file in the folder (so the
//!    original can be rebuilt over while the copy is in use);
//! 2. the game's own `LoadLibraryExW` maps the copy (a VIper mod has no imports and no entry
//!    point, so nothing of it runs yet);
//! 3. its link block gets what the patcher would have written, from the host's own block; its
//!    hook entry continues into a host function that returns;
//! 4. the running copy, if any, is stopped (`viper_unload`), and the new one is called from then
//!    on. On its first call it reads its settings, opens its log (`mods\<name>.log`) and registers,
//!    like a linked mod.
//!
//! A load that fails anywhere before step 4 is logged and changes nothing: the running copy keeps
//! running. Old copies stay mapped (the game may still hold pointers into them, such as a menu
//! movie's bytes); each is the size of the DLL. Deleting a DLL from the folder stops its mod.
//!
//! Settings (`[mod]` in the host's settings or `viper.toml`): `hotreload.dir = "D:\\mods\\out\\"`
//! watches another folder.

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use viper_rt::hot::{self as h, LinkValues, Stamp, Watcher};
use viper_rt::layout::{CONFIG_SIZE, GAME_TABLE_EXPORT, HOOK_EXPORT, HOT_DIR, LINK_EXPORT, UNLOAD_EXPORT};
use viper_rt::{link, sys};

use crate::Mod;

/// How many mod files one host keeps track of.
pub const MAX_MODS: usize = 32;
const CONFIG_FILE: &str = "viper.toml";
/// The host's own file name: never loaded by a host.
const HOST_FILE: &str = "viper_hotload.dll";

/// Makes this mod the hot-reload host: from its next hook call on it watches the folder and runs
/// the mods in it (see the [module docs](self)). Call it from the registration function. Link one
/// host per game: two would each load every mod in the folder. A host that isn't linked into a
/// patched game does nothing.
pub fn host(m: &mut Mod) {
    if m.info.description.is_empty() {
        m.description("Loads the mods in the hotreload folder and reloads them when they change");
    }
    let dir = m.setting("hotreload.dir").map(String::from);
    // SAFETY: registration runs inside the mod's dispatcher, before the step is installed.
    unsafe { *HOST.0.get() = Some(Host::new(dir)) };
    crate::runtime::set_host_step(step);
}

/// The live mods' hook entries, by ordinal (0: none). Read by every hook call, without a lock.
static ENTRIES: [AtomicUsize; MAX_MODS] = [const { AtomicUsize::new(0) }; MAX_MODS];
/// Admits one thread at a time to the host's state (the others only call the entries).
static STEP_BUSY: AtomicBool = AtomicBool::new(false);

struct HostCell(UnsafeCell<Option<Host>>);
unsafe impl Sync for HostCell {}
/// Written once by [`host`] (inside the dispatcher), afterwards only under [`STEP_BUSY`].
static HOST: HostCell = HostCell(UnsafeCell::new(None));

/// Where a loaded mod's hook entry continues once its dispatcher is done: straight back to the
/// host, which called the entry.
extern "C" fn resume_here() {}

type EntryFn = extern "C" fn();
type UnloadFn = extern "C" fn() -> i32;

/// Every hook call of the host: look at the folder now and then, then call every live mod.
fn step() {
    if !STEP_BUSY.swap(true, Ordering::Acquire) {
        // SAFETY: STEP_BUSY is held.
        if let Some(host) = unsafe { (*HOST.0.get()).as_mut() } {
            host.poll(sys::now_ms());
        }
        STEP_BUSY.store(false, Ordering::Release);
    }
    for e in &ENTRIES {
        let f = e.load(Ordering::Acquire);
        if f != 0 {
            // SAFETY: the `viper_input_hook` of a loaded, linked mod image, which stays mapped. Its
            // `hook_resume` is `resume_here`, so the call returns here.
            let f: EntryFn = unsafe { core::mem::transmute(f) };
            f();
        }
    }
}

/// One mod file in the folder.
struct HotMod {
    /// The file name as listed (`viper_stopwatch.dll`).
    file: String,
    ordinal: usize,
    watcher: Watcher,
    /// Hash of the DLL bytes and the settings stamp of the running copy.
    loaded: Option<(u64, u64)>,
    generation: u32,
    /// The running copy's `viper_unload`, once one runs.
    unload: Option<UnloadFn>,
    seen: bool,
}

struct Host {
    /// The folder, UTF-16 with a trailing separator, and how it reads.
    dir: Vec<u16>,
    shown: String,
    /// Set from `hotreload.dir`.
    custom: bool,
    game_dir: Vec<u16>,
    mods: Vec<HotMod>,
    next_poll: u64,
    started: bool,
    /// Logged once: too many mods for [`MAX_MODS`].
    full_logged: bool,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn stem(file: &str) -> &str {
    file.rsplit_once('.').map_or(file, |(s, _)| s)
}

impl Host {
    fn new(dir: Option<String>) -> Self {
        Self {
            custom: dir.is_some(),
            shown: dir.clone().unwrap_or_default(),
            dir: dir
                .map(|d| {
                    let mut v = wide(&d);
                    if !matches!(v.last(), Some(&c) if c == b'\\' as u16 || c == b'/' as u16) {
                        v.push(b'\\' as u16);
                    }
                    v
                })
                .unwrap_or_default(),
            game_dir: Vec::new(),
            mods: Vec::new(),
            next_poll: 0,
            started: false,
            full_logged: false,
        }
    }

    /// The first poll: the folder (created when it is the default one), left-over copies removed.
    fn start(&mut self) {
        self.started = true;
        self.game_dir = sys::exe_dir();
        if !self.custom {
            self.dir = self.game_dir.clone();
            self.dir.extend(wide(HOT_DIR));
            self.dir.push(b'\\' as u16);
        }
        self.shown = String::from_utf16_lossy(&self.dir);
        let d = sys::WidePath::join(&[&self.dir], "");
        if !sys::is_dir(&d) && !sys::create_dir(&d) {
            crate::log!("hot reload: cannot find or create {}", self.shown);
        }
        let mut removed = 0;
        for e in sys::list_dir(&d).unwrap_or_default() {
            if !e.is_dir && e.name.to_ascii_lowercase().starts_with(h::COPY_PREFIX) && sys::delete_file(&self.path(&e.name)) {
                removed += 1;
            }
        }
        crate::log!(
            "hot reload: watching {} every {} ms for mod DLLs (and {CONFIG_FILE}); {removed} old cop{} removed",
            self.shown,
            h::POLL_MS,
            if removed == 1 { "y" } else { "ies" }
        );
    }

    fn path(&self, file: &str) -> sys::WidePath {
        sys::WidePath::join(&[&self.dir], file)
    }

    fn poll(&mut self, now: u64) {
        if now < self.next_poll {
            return;
        }
        self.next_poll = now + h::POLL_MS;
        if !link::is_linked() {
            return;
        }
        if !self.started {
            self.start();
        }
        let listing = sys::list_dir(&sys::WidePath::join(&[&self.dir], "")).unwrap_or_default();
        let config = sys::file_stamp(&sys::WidePath::join(&[&self.game_dir], CONFIG_FILE)).unwrap_or_default();
        for m in &mut self.mods {
            m.seen = false;
        }
        let mut files: Vec<&sys::DirEntry> = listing.iter().filter(|e| !e.is_dir && h::is_mod_file(&e.name)).collect();
        files.sort_by_key(|e| e.name.to_ascii_lowercase());
        for e in files {
            if e.name.eq_ignore_ascii_case(HOST_FILE) {
                continue;
            }
            let i = match self.mods.iter().position(|m| m.file.eq_ignore_ascii_case(&e.name)) {
                Some(i) => i,
                None if self.mods.len() < MAX_MODS => {
                    self.mods.push(HotMod {
                        file: e.name.clone(),
                        ordinal: self.mods.len(),
                        watcher: Watcher::new(),
                        loaded: None,
                        generation: 0,
                        unload: None,
                        seen: false,
                    });
                    self.mods.len() - 1
                }
                None => {
                    if !self.full_logged {
                        self.full_logged = true;
                        crate::log!(
                            "hot reload: more than {MAX_MODS} mods in the folder; {} and later ones are left out",
                            e.name
                        );
                    }
                    continue;
                }
            };
            // The settings it starts with: viper.toml and its own `<name>.toml`.
            let sidecar = alloc::format!("{}.toml", stem(&e.name));
            let own = listing
                .iter()
                .find(|s| !s.is_dir && s.name.eq_ignore_ascii_case(&sidecar))
                .map_or((0, 0), |s| (s.size, s.modified));
            let mut st = [0u8; 32];
            for (k, v) in [config.0, config.1, own.0, own.1].iter().enumerate() {
                st[8 * k..8 * k + 8].copy_from_slice(&v.to_le_bytes());
            }
            let stamp = Stamp {
                size: e.size,
                modified: e.modified,
                settings: h::fnv1a(&st),
            };
            self.mods[i].seen = true;
            if self.mods[i].watcher.poll(Some(stamp)) {
                self.mods[i].watcher.done(stamp);
                self.reload(i, stamp.settings, now);
            }
        }
        // A DLL taken out of the folder stops its mod.
        for i in 0..self.mods.len() {
            if !self.mods[i].seen {
                self.mods[i].watcher.poll(None);
                if self.mods[i].loaded.is_some() {
                    crate::log!("hot reload: {} was removed; stopping it", self.mods[i].file);
                    self.stop(i);
                    self.mods[i].loaded = None;
                }
            }
        }
    }

    /// Stops the running copy of mod `i`, if any.
    fn stop(&mut self, i: usize) {
        ENTRIES[self.mods[i].ordinal].store(0, Ordering::Release);
        if let Some(f) = self.mods[i].unload.take() {
            let code = f();
            if code < 0 {
                crate::log!(
                    "hot reload: {} (generation {}) was busy and is cut off without its unload hooks",
                    self.mods[i].file,
                    self.mods[i].generation
                );
            }
        }
    }

    /// Loads mod `i` (again), replacing the running copy if that worked.
    fn reload(&mut self, i: usize, settings: u64, now: u64) {
        let file = self.mods[i].file.clone();
        let Some(bytes) = sys::read_file(&self.path(&file), h::MAX_DLL) else {
            crate::log!("hot reload: cannot read {file}");
            return;
        };
        let hash = h::fnv1a(&bytes);
        if self.mods[i].loaded == Some((hash, settings)) {
            return; // touched, not changed
        }
        let generation = self.mods[i].generation + 1;
        match self.load(i, &bytes, now, generation) {
            Ok((entry, unload, from, loader)) => {
                let why = match self.mods[i].loaded {
                    None => "loaded",
                    Some((old, _)) if old == hash => "settings changed",
                    Some(_) => "new build",
                };
                self.stop(i);
                ENTRIES[self.mods[i].ordinal].store(entry, Ordering::Release);
                let m = &mut self.mods[i];
                m.unload = unload;
                m.generation = generation;
                m.loaded = Some((hash, settings));
                crate::log!(
                    "hot reload: {file} generation {generation} live ({why}, {} KB, via {}, from {from}){}",
                    bytes.len() / 1024,
                    loader.as_str(),
                    if unload.is_none() {
                        "; it has no viper_unload (built with an older VIper), so it can't clean up when replaced"
                    } else {
                        ""
                    }
                );
            }
            Err(e) => {
                let keep = if self.mods[i].loaded.is_some() {
                    " (the running copy stays)"
                } else {
                    ""
                };
                crate::log!("hot reload: {file} generation {generation} not loaded: {e}{keep}");
            }
        }
    }

    /// Copies, loads and links one build. Returns its hook entry, its unload function, the
    /// path it was loaded from, and which loader succeeded.
    fn load(
        &mut self,
        i: usize,
        bytes: &[u8],
        now: u64,
        generation: u32,
    ) -> Result<(usize, Option<UnloadFn>, String, sys::LibraryLoader), String> {
        if !h::is_dll(bytes) {
            return Err(alloc::format!("not a 64-bit DLL ({} bytes)", bytes.len()));
        }
        let file = &self.mods[i].file;
        let sidecar = alloc::format!("{}.toml", stem(file));
        let config = match sys::read_file_checked(&self.path(&sidecar), CONFIG_SIZE) {
            Ok(c) => c,
            Err(sys::ReadError::NotFound) => Vec::new(),
            Err(e) => return Err(alloc::format!("{sidecar} {e}")),
        };
        let slot = h::slot_for(link::slot().1, self.mods[i].ordinal as u16);
        // SAFETY: our own link block, installed on the first hook call.
        let values = unsafe { LinkValues::from_host(link::raw(), slot, resume_here as EntryFn as usize as u64, &config) }
            .ok_or("the host is not linked")?;

        let copy = h::copy_name(stem(file), generation, now);
        let path = self.path(&copy);
        let written = sys::File::create(&path).is_some_and(|mut f| {
            let ok = f.write(bytes);
            f.flush();
            ok
        });
        if !written {
            sys::delete_file(&path);
            return Err(alloc::format!("cannot write {}{copy}", self.shown));
        }
        let full = alloc::format!("{}{copy}", self.shown);
        // For `LoadLibraryExA`: the full path if it is plain ASCII, else (default folder) relative
        // to the game folder, which the launcher makes the current one.
        let ansi = if full.is_ascii() {
            Some(full.clone())
        } else if !self.custom {
            Some(alloc::format!("{HOT_DIR}\\{copy}"))
        } else {
            None
        };
        let (base, loader) = match sys::load_library_ex(&path, ansi.as_deref().map(str::as_bytes)) {
            Ok(v) => v,
            Err(err) => {
                sys::delete_file(&path);
                return Err(match err.host_last_error {
                    Some(code) => alloc::format!(
                        "failed to load {full} (game and host LoadLibraryExW refused it; GetLastError={code})"
                    ),
                    None => alloc::format!(
                        "failed to load {full} (game loader refused it and host LoadLibraryExW unavailable)"
                    ),
                });
            }
        };
        // SAFETY: an image the system loader just mapped.
        let (link_block, entry, unload) = unsafe {
            (
                h::find_export(base, LINK_EXPORT),
                h::find_export(base, HOOK_EXPORT),
                h::find_export(base, UNLOAD_EXPORT),
            )
        };
        let (Some(link_block), Some(entry)) = (link_block, entry) else {
            return Err(alloc::format!("not a VIper mod (no {LINK_EXPORT} and {HOOK_EXPORT} exports)"));
        };
        // SAFETY: the mod's exported link block, in its writable data.
        unsafe { h::fill_link(link_block as *mut u8, &values) }?;
        let gt = link::game_table_ptr();
        if gt != 0 {
            if let Some(slot) = unsafe { h::find_export(base, GAME_TABLE_EXPORT) } {
                unsafe { core::ptr::write_volatile(slot as *mut u64, gt) };
            }
        }
        // SAFETY: the export `viper::register!` emits, `extern "C" fn() -> i32`.
        let unload = unload.map(|f| unsafe { core::mem::transmute::<usize, UnloadFn>(f) });
        Ok((entry, unload, full, loader))
    }
}
