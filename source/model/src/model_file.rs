//! Reading `.glb` / `.vrm` model files: the whole file up to the framework's model limit
//! (`replace::MAX_GLB_BYTES`), or a logged reason, and for a file that is too big a message the
//! player sees once (e.g. "Nardoragon.glb is 74 MB; the limit is 256 MB").

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::replace;
use viper_rt::sys::ReadError;

/// Model files reported as too big this session (each shown once) and the messages not shown yet.
struct Notes {
    seen: Vec<String>,
    pending: Vec<String>,
}

struct Cell(RefCell<Notes>);
// SAFETY: the mod runs on the game's script thread only.
unsafe impl Sync for Cell {}

static NOTES: Cell = Cell(RefCell::new(Notes { seen: Vec::new(), pending: Vec::new() }));

/// The file's name without its folder.
fn file_name(full: &str) -> &str {
    full.rsplit(['\\', '/']).next().unwrap_or(full)
}

/// The text shown to the player for `full` being `size` bytes (limit `max`).
pub fn too_big_text(full: &str, size: u64, max: usize) -> String {
    const MIB: u64 = 1024 * 1024;
    crate::TR.f(
        "notify.model_too_big",
        &[
            ("file", file_name(full)),
            ("size", &alloc::format!("{}", size.div_ceil(MIB))),
            ("limit", &alloc::format!("{}", max as u64 / MIB)),
        ],
    )
}

/// Reads the model file at `full` (a full path, see `replace::resolve_glb_path`). `what` names
/// the caller in the log. A file over the limit is logged and queued for [`take_notes`].
pub fn read(full: &str, what: &str) -> Result<Vec<u8>, ReadError> {
    let r = replace::read_glb(full);
    match r {
        Ok(_) => {}
        Err(ReadError::NotFound) => viper::log!("model-replacement: {what}: '{full}' not found"),
        Err(e @ ReadError::TooBig { size, max }) => {
            viper::log!("model-replacement: {what}: '{full}' {e}");
            let mut n = NOTES.0.borrow_mut();
            if !n.seen.iter().any(|s| s == full) {
                n.seen.push(String::from(full));
                n.pending.push(too_big_text(full, size, max));
            }
        }
    }
    r
}

/// Messages about too-big model files not shown to the player yet.
pub fn take_notes() -> Vec<String> {
    core::mem::take(&mut NOTES.0.borrow_mut().pending)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_big_message_names_the_file_and_sizes() {
        let t = too_big_text("C:\\Games\\GTA6\\mods\\models\\Nardoragon.glb", 74 * 1024 * 1024 + 5, 256 << 20);
        assert_eq!(t, "Nardoragon.glb is 75 MB; the limit is 256 MB");
        assert_eq!(file_name("a/b/x.vrm"), "x.vrm");
    }
}
