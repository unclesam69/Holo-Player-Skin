//! The game's file devices and data files.
//!
//! The game reads every file through a device chosen by the path's prefix: `memory:` for a buffer
//! in memory, mount prefixes such as `common:/` and `platform:/` for its archives, and its local
//! device for everything else. A mod can add its own prefix on a folder ([`mount_folder`]), check
//! whether a path resolves to a file ([`exists`]), and hand a data file to the loader the game
//! registered for its type ([`DataFile::load`]), the way the content system does when it enables
//! the file.
//!
//! Every call returns at once (one lock, held for a few table reads), so they fit in an action.

use alloc::boxed::Box;
use alloc::vec::Vec;

use viper_layout::game::{self as g, data_file as df, device_relative as dr, mount};
use viper_layout::Site;

use super::rd;
use crate::link::game_addr;

/// A NUL-terminated copy of `s`, or `None` if it holds a NUL or is longer than `max` bytes.
pub fn c_path(s: &str, max: usize) -> Option<Vec<u8>> {
    if s.len() > max || s.as_bytes().contains(&0) {
        return None;
    }
    let mut v = Vec::with_capacity(s.len() + 1);
    v.extend_from_slice(s.as_bytes());
    v.push(0);
    Some(v)
}

/// Whether `path` names a file on the device it resolves to (`memory:` URLs always do).
pub fn exists(path: &str) -> bool {
    let Some(p) = c_path(path, 255) else {
        return false;
    };
    let mgr = game_fn!(g::ASSET_MANAGER, fn() -> usize)();
    if mgr == 0 {
        return false;
    }
    game_fn!(g::ASSET_EXISTS, fn(usize, *const u8, *const u8) -> bool)(mgr, p.as_ptr(), b"\0".as_ptr())
}

/// The game's hash of `name` in hash namespace `ns` (0: the plain case-folded name hash most
/// tables use; 1: movie names).
pub fn hash_ns(ns: u32, name: &str) -> u32 {
    let Some(p) = c_path(name, 255) else {
        return 0;
    };
    game_fn!(g::HASH32_NS, fn(u32, *const u8) -> u32)(ns, p.as_ptr())
}

/// A `memory:` path the game's file devices read `data` through, named `name` (its extension is
/// what loaders that care look at). `data` must stay where it is for as long as the game may read
/// the path: the game keeps no copy of it.
pub fn memory_path(data: &'static [u8], name: &str) -> Option<Vec<u8>> {
    let n = c_path(name, 64)?;
    let len = i32::try_from(data.len()).ok()?;
    let mut url = [0u8; 160];
    game_fn!(g::MEMORY_URL, fn(*mut u8, u32, *const u8, i32, u8, *const u8) -> usize)(
        url.as_mut_ptr(),
        url.len() as u32,
        data.as_ptr(),
        len,
        0,
        n.as_ptr(),
    );
    let end = url.iter().position(|&b| b == 0)?;
    (end > 0).then(|| url[..end].to_vec())
}

/// Runs `f` with the mount table's lock held, giving it the table's address.
fn with_mount_table<R>(f: impl FnOnce(usize) -> R) -> R {
    let lock = game_addr(g::MOUNT_LOCK);
    game_fn!(g::LOCK_ENTER, fn(usize))(lock);
    let r = f(game_addr(g::MOUNT_TABLE));
    game_fn!(g::LOCK_LEAVE, fn(usize))(lock);
    r
}

/// How many prefixes are mounted, and how many the table holds.
pub fn mount_usage() -> (u32, u32) {
    // SAFETY: the table is pinned by a verified read site; read under its lock.
    with_mount_table(|t| unsafe { (rd::<i32>(t + mount::COUNT).max(0) as u32, rd::<u32>(t + mount::CAPACITY)) })
}

/// How many devices are mounted on exactly `prefix` (0 if it isn't mounted).
pub fn devices_on(prefix: &str) -> u32 {
    with_mount_table(|t| unsafe {
        let n = rd::<i32>(t + mount::COUNT).max(0) as usize;
        let entries = rd::<usize>(t + mount::ENTRIES);
        if entries == 0 {
            return 0;
        }
        for i in 0..n.min(4096) {
            let e = entries + i * mount::ENTRY_SIZE;
            let p = rd::<usize>(e + mount::ENTRY_PREFIX);
            if p != 0 && c_str_eq_ignore_case(p, prefix.as_bytes()) {
                return rd::<i32>(e + mount::ENTRY_DEVICE_COUNT).max(0) as u32;
            }
        }
        0
    })
}

/// Whether the NUL-terminated string at `p` equals `s`, ignoring ASCII case.
///
/// # Safety
/// `p` must point to a readable NUL-terminated string.
unsafe fn c_str_eq_ignore_case(p: usize, s: &[u8]) -> bool {
    for (i, &c) in s.iter().enumerate() {
        let b = rd::<u8>(p + i);
        if b == 0 || !b.eq_ignore_ascii_case(&c) {
            return false;
        }
    }
    rd::<u8>(p + s.len()) == 0
}

/// Why a mount didn't happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountError {
    /// The prefix must be `name:/` (letters, digits, `_`), the folder a path the game can open.
    BadName,
    /// The game's mount table has no room left (filling it stops the game).
    TableFull,
    OutOfMemory,
    Refused,
}

/// Mounts the folder `folder` (a path the game's local device opens, such as the game folder's
/// own path) as `prefix` (`name:/`), read-only: `name:/a/b.xml` then reads `folder/a/b.xml`.
/// If `prefix` is already mounted the folder is put in front of what is there: files it has are
/// read from it, the rest from the older devices.
///
/// The device stays mounted until [`unmount`] (and is never freed: the game may still hold it).
pub fn mount_folder(prefix: &str, folder: &str) -> Result<(), MountError> {
    if !valid_prefix(prefix) {
        return Err(MountError::BadName);
    }
    let folder = folder.trim_end_matches(['/', '\\']);
    let f = c_path(folder, 240).ok_or(MountError::BadName)?;
    let p = c_path(prefix, mount::PREFIX_MAX).ok_or(MountError::BadName)?;
    // The game keeps pointers to the prefix it was given only for new entries (it copies it),
    // but keep ours alive anyway: a mount is for the rest of the session.
    let p: &'static [u8] = Box::leak(p.into_boxed_slice());
    with_mount_table(|t| {
        // SAFETY: read under the lock (recursive: the mount below takes it again).
        let (count, cap) = unsafe { (rd::<i32>(t + mount::COUNT).max(0) as u32, rd::<u32>(t + mount::CAPACITY)) };
        // A new prefix takes a table entry; keep a few for the game.
        if cap == 0 || count + 4 > cap {
            return Err(MountError::TableFull);
        }
        let dev = game_fn!(g::GAME_ALLOC, fn(usize) -> usize)(dr::SIZE);
        if dev == 0 {
            return Err(MountError::OutOfMemory);
        }
        // SAFETY: `dev` is fresh game memory of the device's size; zero it as the game's
        // allocator doesn't.
        unsafe { core::ptr::write_bytes(dev as *mut u8, 0, dr::SIZE) };
        game_fn!(g::DEVICE_RELATIVE_CTOR, fn(usize) -> usize)(dev);
        game_fn!(g::DEVICE_RELATIVE_INIT, fn(usize, *const u8, bool, usize))(dev, f.as_ptr(), true, 0);
        if game_fn!(g::DEVICE_MOUNT_AS, fn(usize, *const u8) -> bool)(dev, p.as_ptr()) {
            Ok(())
        } else {
            Err(MountError::Refused)
        }
    })
}

/// Unmounts `prefix` with every device on it. Only for prefixes a mod mounted itself: the
/// game's own (`common:/`, `platform:/`, ...) are refused.
pub fn unmount(prefix: &str) -> bool {
    if !valid_prefix(prefix) || is_game_prefix(prefix) {
        return false;
    }
    let Some(p) = c_path(prefix, mount::PREFIX_MAX) else {
        return false;
    };
    game_fn!(g::DEVICE_UNMOUNT, fn(*const u8))(p.as_ptr());
    true
}

/// `name:/` with a name of 1 to 32 letters, digits or `_`.
pub fn valid_prefix(prefix: &str) -> bool {
    let Some(name) = prefix.strip_suffix(":/") else {
        return false;
    };
    (1..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The game's own mount prefixes (and the patterns its content packs use), which a mod must not
/// unmount.
pub fn is_game_prefix(prefix: &str) -> bool {
    let name = prefix.trim_end_matches(":/").to_ascii_lowercase();
    const GAME: &[&str] = &[
        "common", "platform", "commoncrc", "platformcrc", "update", "audio", "extra", "memory", "img", "imgps",
        "americas", "core", "xbsx", "tx", "xg", "rom", "app", "game",
    ];
    GAME.contains(&name.as_str())
        || name.starts_with("dlc")
        || name.ends_with("_common")
        || name.ends_with("_platform")
        || name.ends_with("crc")
}

/// A data file record the game's loaders take. It stays allocated for as long as it lives (the
/// game's loaders may keep pointing at it after loading), so keep it until it is unloaded.
pub struct DataFile(Box<Record>);

#[repr(C, align(16))]
struct Record([u8; 256]);

const _: () = assert!(df::SIZE <= 256 && df::TYPE + 4 <= 256 && df::PATH_MAX <= df::TYPE);

impl DataFile {
    /// A record for `path` of type `kind` (one of the `data_file::TYPE_*` values). `None` if the
    /// path is too long.
    pub fn new(kind: i32, path: &[u8]) -> Option<Self> {
        let path = match path.last() {
            Some(0) => &path[..path.len() - 1],
            _ => path,
        };
        if path.len() >= df::PATH_MAX || path.contains(&0) || !(0..682).contains(&kind) {
            return None;
        }
        let mut r = Box::new(Record([0; 256]));
        r.0[df::PATH..df::PATH + path.len()].copy_from_slice(path);
        r.0[df::TYPE..df::TYPE + 4].copy_from_slice(&kind.to_le_bytes());
        Some(Self(r))
    }

    fn ptr(&self) -> *const u8 {
        self.0 .0.as_ptr()
    }

    /// Hands the file to its type's loader (nothing happens for a type without one).
    pub fn load(&self) {
        game_fn!(g::DATA_FILE_LOAD, fn(*const u8))(self.ptr());
    }

    /// Asks its type's loader to take the file's contents out again.
    pub fn unload(&self) {
        game_fn!(g::DATA_FILE_UNLOAD, fn(*const u8))(self.ptr());
    }
}

/// Mounts the texture pack at `path` (a `.ttpf`, usually on a prefix from [`mount_folder`]; the
/// extension may be left out) the way the game's content system does, then rebuilds the texture
/// name index so models that load afterwards find the pack's textures by name, as the game's own.
/// True when the pack is mounted (also when it already was). The record is kept for the session:
/// the pack list may point at it.
pub fn mount_texture_pack(path: &str) -> bool {
    let Some(file) = DataFile::new(g::data_file::TYPE_TEXTURE_PACK, path.as_bytes()) else {
        return false;
    };
    let file: &'static DataFile = Box::leak(Box::new(file));
    // The loader's own result comes back through DataFile_Load (it returns what the loader does).
    let ok = game_fn!(g::DATA_FILE_LOAD, fn(*const u8) -> u8)(file.ptr()) & 1 != 0;
    if ok {
        game_fn!(g::TEXTURE_INDEX_REBUILD, fn())();
    }
    ok
}

/// The index of the timecycle modifier with this name hash (namespace 0), if the game defines it.
pub fn timecycle_modifier_index(name_hash: u32) -> Option<u32> {
    let i = game_fn!(g::TIMECYCLE_MODIFIER_INDEX, fn(usize, u32) -> u32)(game_addr(g::TIMECYCLE_MODIFIERS), name_hash);
    (i != u32::MAX).then_some(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        assert!(valid_prefix("mymod:/"));
        assert!(valid_prefix("my_mod2:/"));
        assert!(!valid_prefix("mymod:"));
        assert!(!valid_prefix(":/"));
        assert!(!valid_prefix("my mod:/"));
        assert!(!valid_prefix("a/b:/"));
        assert!(is_game_prefix("common:/"));
        assert!(is_game_prefix("PLATFORM:/"));
        assert!(is_game_prefix("dlc_cars:/"));
        assert!(is_game_prefix("core_common:/"));
        assert!(!is_game_prefix("mymod:/"));
    }

    #[test]
    fn paths() {
        assert_eq!(c_path("ab", 2).unwrap(), b"ab\0");
        assert!(c_path("abc", 2).is_none());
        assert!(c_path("a\0b", 9).is_none());
    }

    #[test]
    fn records() {
        let f = DataFile::new(g::data_file::TYPE_TIMECYCLE_MODIFIERS, b"mymod:/tc.xml\0").unwrap();
        let r = &f.0 .0;
        assert_eq!(&r[..14], b"mymod:/tc.xml\0");
        assert_eq!(i32::from_le_bytes(r[df::TYPE..df::TYPE + 4].try_into().unwrap()), 25);
        assert!(DataFile::new(25, &[b'a'; 128]).is_none());
        assert!(DataFile::new(682, b"x").is_none());
        assert!(DataFile::new(-1, b"x").is_none());
    }
}
