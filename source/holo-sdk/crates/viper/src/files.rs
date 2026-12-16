//! Files and data files: a mod's own files, read by the game as if they shipped with it.
//!
//! * **Folders as game paths.** [`Game::mount_folder`] makes a folder readable under a prefix of
//!   the mod's choosing (`mymod:/`), through the game's own file devices; [`Game::file_exists`]
//!   asks the game whether a path resolves to a file.
//! * **Data files.** [`Game::load_data_file`] hands a file to the loader the game uses for that
//!   kind of data ([`DataFileKind`]), the same call the game makes when its content system enables
//!   one of its own files, so what the file defines is then part of the game's tables.
//!   [`Game::load_data_bytes`] does the same for bytes the mod holds (embedded with
//!   `include_bytes!`, or read from its folder), without any file on disk.
//!   [`Game::unload_data_file`] takes the file's definitions out again.
//!
//! ```ignore
//! // A timecycle modifier ("filter") of the mod's own, then applied.
//! static TC: &[u8] = include_bytes!("my_filters.xml");
//! m.action("sepia", Key::F3, |g| {
//!     if !g.timecycle_modifier_defined("mymod_sepia") {
//!         g.load_data_bytes(DataFileKind::TimecycleModifiers, "my_filters.xml", TC)?;
//!     }
//!     g.set_timecycle_modifier("mymod_sepia")
//! });
//! ```
//!
//! Files load when the call is made. Data the game reads only while it boots (most of its vehicle,
//! weapon and ped tables) is not re-read by a later load; the kinds listed in [`DataFileKind`]
//! are those whose loaders were checked to take a file at any time.

use alloc::string::String;
use alloc::vec::Vec;

use viper_rt::command as raw;
use viper_rt::engine::files as f;
use viper_rt::layout::game as g;
use viper_rt::sys;

use crate::commands::Args;
use crate::{Error, Game, Result};

/// The kinds of data file a mod can load at any time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DataFileKind {
    /// Timecycle modifiers: `<timecycle_modifier_data>` XML, each `<modifier name="...">` a
    /// screen filter ([`Game::set_timecycle_modifier`]). Modifiers whose name the game already
    /// defines are skipped.
    TimecycleModifiers,
}

impl DataFileKind {
    /// The game's number for this data file type.
    pub fn type_id(self) -> i32 {
        match self {
            DataFileKind::TimecycleModifiers => g::data_file::TYPE_TIMECYCLE_MODIFIERS,
        }
    }
}

/// A data file the game loaded for a mod. Keep it to unload it again ([`Game::unload_data_file`]);
/// dropping it leaves the definitions in the game.
pub struct DataFile {
    kind: DataFileKind,
    path: String,
    record: f::DataFile,
}

impl DataFile {
    pub fn kind(&self) -> DataFileKind {
        self.kind
    }
    /// The game path it was loaded from (`memory:...` for bytes).
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl core::fmt::Debug for DataFile {
    fn fmt(&self, fm: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(fm, "DataFile({:?}, {})", self.kind, self.path)
    }
}

/// The game folder, as a path the game's devices open (with a trailing separator).
pub fn game_folder() -> String {
    char::decode_utf16(sys::exe_dir()).map(|c| c.unwrap_or('?')).collect()
}

impl Game<'_> {
    /// Whether `path` resolves to a file the game can open (`mymod:/a.xml`, `common:/data/...`,
    /// a folder path).
    pub fn file_exists(&self, path: &str) -> bool {
        f::exists(path)
    }

    /// Mounts `folder` (a full path) read-only as `prefix` (`name:/`, the name made of letters,
    /// digits and `_`): the game then reads `prefix/a/b.xml` from `folder/a/b.xml`. The mount lasts
    /// until [`Game::unmount`] or the game exits. Mounting a prefix that is already there puts the
    /// folder in front of it.
    pub fn mount_folder(&self, prefix: &str, folder: &str) -> Result<()> {
        if f::is_game_prefix(prefix) {
            return Err(Error::InvalidArgument("that prefix is the game's own"));
        }
        f::mount_folder(prefix, folder).map_err(|e| match e {
            f::MountError::BadName => Error::InvalidArgument("the prefix is name:/ (letters, digits, _), the folder at most 240 bytes"),
            f::MountError::TableFull => Error::Refused("the game's mount table is full"),
            f::MountError::OutOfMemory => Error::Refused("out of memory"),
            f::MountError::Refused => Error::Refused("the game didn't mount the folder"),
        })
    }

    /// [`Game::mount_folder`] for a folder inside the game folder (`sub` relative to it, e.g.
    /// `mods\\mymod`).
    pub fn mount_game_folder(&self, prefix: &str, sub: &str) -> Result<()> {
        let mut path = game_folder();
        if path.is_empty() {
            return Err(Error::Unsupported("the game folder is unknown"));
        }
        path.push_str(sub.trim_start_matches(['/', '\\']));
        self.mount_folder(prefix, &path)
    }

    /// Mounts a texture pack (`.ttpf`, the game's own texture pack format) so the game finds its
    /// textures by name like its own: `path` is usually on a prefix the mod mounted
    /// (`mymod:/packs/custom.ttpf`). Models that load afterwards and name a texture key of the
    /// pack get it from there. The game drops packs mounted after a point when it unloads to that
    /// point, so mount again if textures go missing after a session change.
    pub fn mount_texture_pack(&self, path: &str) -> Result<()> {
        if f::mount_texture_pack(path) {
            Ok(())
        } else {
            Err(Error::Refused("the game didn't mount the texture pack"))
        }
    }

    /// Unmounts a prefix the mod mounted. The game's own prefixes are refused.
    pub fn unmount(&self, prefix: &str) -> Result<()> {
        if f::unmount(prefix) {
            Ok(())
        } else {
            Err(Error::InvalidArgument("not a prefix a mod can unmount"))
        }
    }

    /// How many devices are mounted on `prefix` (0: not mounted).
    pub fn mounted_devices(&self, prefix: &str) -> u32 {
        f::devices_on(prefix)
    }

    /// Loads the data file at `path` (a game path: `mymod:/x.xml`, or a full path) with the game's
    /// loader for `kind`.
    pub fn load_data_file(&self, kind: DataFileKind, path: &str) -> Result<DataFile> {
        let record = f::DataFile::new(kind.type_id(), path.as_bytes())
            .ok_or(Error::InvalidArgument("the path is at most 127 bytes, without NULs"))?;
        if !f::exists(path) {
            return Err(Error::NotFound);
        }
        record.load();
        Ok(DataFile { kind, path: path.into(), record })
    }

    /// Loads `data` (a file's contents) with the game's loader for `kind`, as file `name` (e.g.
    /// `my_filters.xml`). The bytes must outlive the game's use of them, hence `'static`:
    /// embedded bytes, or `Vec::leak` of bytes read at run time.
    pub fn load_data_bytes(&self, kind: DataFileKind, name: &str, data: &'static [u8]) -> Result<DataFile> {
        let url = f::memory_path(data, name).ok_or(Error::InvalidArgument("the name is at most 64 bytes"))?;
        let path = String::from_utf8(url).map_err(|_| Error::InvalidArgument("the name isn't UTF-8"))?;
        self.load_data_file(kind, &path)
    }

    /// Takes a loaded file's definitions out of the game again.
    pub fn unload_data_file(&self, file: DataFile) {
        file.record.unload();
    }

    /// Whether the game defines a timecycle modifier of this name.
    pub fn timecycle_modifier_defined(&self, name: &str) -> bool {
        f::timecycle_modifier_index(f::hash_ns(0, name)).is_some()
    }

    /// Applies the timecycle modifier `name` at full strength, as a script does.
    pub fn set_timecycle_modifier(&self, name: &str) -> Result<()> {
        self.set_timecycle_modifier_hash(f::hash_ns(0, name))
    }

    /// [`Game::set_timecycle_modifier`] by the name's hash (for modifiers listed only by hash).
    pub fn set_timecycle_modifier_hash(&self, hash: u32) -> Result<()> {
        if f::timecycle_modifier_index(hash).is_none() {
            return Err(Error::NotFound);
        }
        let mut a = Args::new();
        a.u32(hash);
        // SAFETY: (u32 nameHash).
        unsafe { raw::call(&g::SET_TIMECYCLE_MODIFIER, &a, 0) };
        Ok(())
    }

    /// Sets the applied modifier's strength (0 to 1).
    pub fn set_timecycle_modifier_strength(&self, strength: f32) -> Result<()> {
        if !(0.0..=1.0).contains(&strength) {
            return Err(Error::InvalidArgument("the strength is 0 to 1"));
        }
        let mut a = Args::new();
        a.f32(strength);
        // SAFETY: (f32).
        unsafe { raw::call(&g::SET_TIMECYCLE_MODIFIER_STRENGTH, &a, 0) };
        Ok(())
    }

    /// Removes the applied timecycle modifier.
    pub fn clear_timecycle_modifier(&self) {
        // SAFETY: ().
        unsafe { raw::call(&g::CLEAR_TIMECYCLE_MODIFIER, &Args::new(), 0) };
    }

    /// The index of the applied timecycle modifier (`None`: none applied).
    pub fn timecycle_modifier_index(&self) -> Option<u32> {
        // SAFETY: () -> i32.
        let i = unsafe { raw::call(&g::GET_TIMECYCLE_MODIFIER_INDEX, &Args::new(), 1) }.i32();
        u32::try_from(i).ok()
    }

    /// The index the game gives the modifier `name`, if defined (what
    /// [`Game::timecycle_modifier_index`] reports once it is applied).
    pub fn timecycle_modifier_index_of(&self, name: &str) -> Option<u32> {
        f::timecycle_modifier_index(f::hash_ns(0, name))
    }
}

/// Reads a whole file of at most `max` bytes from `path` (a full path) and keeps it for the rest of
/// the session, for [`Game::load_data_bytes`].
pub fn read_leaked(path: &str, max: usize) -> Option<&'static [u8]> {
    let wide: Vec<u16> = path.encode_utf16().collect();
    let data = sys::read_file(&sys::WidePath::join(&[&wide], ""), max)?;
    Some(Vec::leak(data))
}
