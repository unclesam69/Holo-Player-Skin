//! Textures: the game's texture dictionaries, textures a mod makes from its own pixels, and
//! swapping one texture for another.
//!
//! The game keeps textures in **texture dictionaries** (TXDs), each filed under a name; a texture
//! in one is found by the hash of its name ([`hash`]).
//!
//! * [`Game::texture_dict`] finds a dictionary by name and lists its textures (when loaded).
//! * [`Game::create_texture`] makes a new dictionary from a mod's pixels (RGBA, 8 bits each): the
//!   game decodes and uploads them in the background; [`RuntimeTexture::is_ready`] tells when
//!   it is there. Anything that takes a dictionary and texture name can then use it.
//! * [`Game::replace_texture`] makes a dictionary's texture point at another dictionary's texture,
//!   until [`Replacement::restore`]. It affects what looks the texture up by name after the swap
//!   (interface images, sprites); models loaded earlier keep the texture they bound.
//!
//! * [`Game::show_image`] puts a texture on screen through the game's own UI (VIper's Scaleform movie
//!   loads it as `img://<dictionary key>/<texture hash>`), until [`Game::hide_image`].
//!
//! ```ignore
//! let pixels = vec![255u8; 64 * 64 * 4]; // white, opaque
//! let tex = g.create_texture("my_mod_txd", 64, 64, &pixels)?;
//! g.when(move |g| tex.is_ready(g), move |g| { viper::log!("ready: {:?}", tex.dict(g)); Ok(()) });
//! ```

use alloc::vec::Vec;

use viper_rt::engine;
use viper_rt::layout::game::{tex_request as tr, texture as tx};

use crate::{Error, Game, Result};

/// The hash a dictionary files a texture under, from the texture's name.
pub const fn hash(name: &str) -> u32 {
    viper_rt::hash::joaat(name)
}

/// The largest side a runtime texture may have.
pub const MAX_SIZE: u32 = 4096;

/// Whether [`dds_rgba`] adds a full mip chain (box-filtered halves down to 1x1), so thin lines
/// don't break up at a distance.
pub static DDS_MIPS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// An uncompressed 32-bit DDS file of `rgba` (`width * height * 4` bytes, rows top to bottom).
pub fn dds_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    if width == 0 || height == 0 || width > MAX_SIZE || height > MAX_SIZE {
        return Err(Error::InvalidArgument("width and height are 1 to 4096"));
    }
    let size = width as usize * height as usize * 4;
    if rgba.len() != size {
        return Err(Error::InvalidArgument("pixels must be width * height * 4 bytes (RGBA)"));
    }
    let mips = DDS_MIPS.load(core::sync::atomic::Ordering::Relaxed);
    let levels = if mips { 32 - width.max(height).leading_zeros() } else { 1 };
    let mut out = Vec::with_capacity(128 + size * 4 / 3 + 64);
    let put = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(b"DDS ");
    put(&mut out, 124); // header size
    put(&mut out, if mips { 0x0002_100F } else { 0x0000_100F }); // caps | height | width | pitch | pixel format (| mip count)
    put(&mut out, height);
    put(&mut out, width);
    put(&mut out, width * 4); // pitch
    put(&mut out, 0); // depth
    put(&mut out, levels); // mip count
    for _ in 0..11 {
        put(&mut out, 0);
    }
    // Pixel format: RGB + alpha, 32 bits, R G B A masks (the game's R8G8B8A8).
    put(&mut out, 32);
    put(&mut out, 0x41);
    put(&mut out, 0);
    put(&mut out, 32);
    put(&mut out, 0x0000_00FF);
    put(&mut out, 0x0000_FF00);
    put(&mut out, 0x00FF_0000);
    put(&mut out, 0xFF00_0000);
    put(&mut out, if mips { 0x0040_1008 } else { 0x1000 }); // caps: texture (| complex | mipmap)
    for _ in 0..4 {
        put(&mut out, 0);
    }
    debug_assert_eq!(out.len(), 128);
    out.extend_from_slice(rgba);
    if mips {
        let (mut w, mut h) = (width as usize, height as usize);
        let mut prev: Vec<u8> = rgba.to_vec();
        for _ in 1..levels {
            let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
            let mut next = alloc::vec![0u8; nw * nh * 4];
            for y in 0..nh {
                for x in 0..nw {
                    for c in 0..4 {
                        let mut sum = 0u32;
                        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                            let sx = (x * 2 + dx).min(w - 1);
                            let sy = (y * 2 + dy).min(h - 1);
                            sum += prev[(sy * w + sx) * 4 + c] as u32;
                        }
                        next[(y * nw + x) * 4 + c] = ((sum + 2) / 4) as u8;
                    }
                }
            }
            out.extend_from_slice(&next);
            prev = next;
            w = nw;
            h = nh;
        }
    }
    Ok(out)
}

/// A texture in a dictionary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureInfo {
    /// The hash of its name ([`hash`]).
    pub hash: u32,
    pub width: u16,
    pub height: u16,
}

/// A texture dictionary the game knows, by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureDict {
    key: u64,
    slot: u32,
}

impl TextureDict {
    /// Its slot in the game's texture dictionary store.
    pub fn slot(self) -> u32 {
        self.slot
    }

    /// The 64-bit key it is filed under (what `img://` image paths in the game's UI start with).
    pub fn key(self) -> u64 {
        self.key
    }

    /// Whether its textures are loaded now.
    pub fn is_loaded(self, _: &Game<'_>) -> bool {
        engine::txd_dict(self.slot) != 0
    }

    /// Its textures (empty while not loaded).
    pub fn textures(self, _: &Game<'_>) -> Vec<TextureInfo> {
        let d = engine::txd_dict(self.slot);
        if d == 0 {
            return Vec::new();
        }
        // SAFETY: a loaded dictionary; each texture pointer is checked before its size is read.
        unsafe {
            engine::txd_entries(d)
                .into_iter()
                .map(|(h, t)| {
                    let (w, ht) = if engine::plausible(t) {
                        (engine::rd::<u16>(t + tx::WIDTH), engine::rd::<u16>(t + tx::HEIGHT))
                    } else {
                        (0, 0)
                    };
                    TextureInfo { hash: h, width: w, height: ht }
                })
                .collect()
        }
    }

    /// Keeps it loaded (`true`) or lets the game unload it again.
    pub fn hold(self, _: &Game<'_>, hold: bool) {
        engine::txd_hold(self.slot, hold);
    }
}

/// A texture dictionary made from a mod's pixels ([`Game::create_texture`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeTexture {
    id: i32,
    key: u64,
}

impl RuntimeTexture {
    /// Whether the game has made the dictionary (usually within a few frames).
    pub fn is_ready(self, _: &Game<'_>) -> bool {
        matches!(engine::texture_request_state(self.id), Some((tr::STATE_READY, _)))
    }

    /// Whether the game gave up on it (the pixels could not be made into a texture).
    pub fn failed(self, _: &Game<'_>) -> bool {
        matches!(engine::texture_request_state(self.id), Some((s, _)) if s == 6 || s == 7 || s == tr::STATE_FREE)
    }

    /// The dictionary, once ready.
    pub fn dict(self, _: &Game<'_>) -> Option<TextureDict> {
        match engine::texture_request_state(self.id) {
            Some((tr::STATE_READY, slot)) => Some(TextureDict { key: self.key, slot: slot & viper_rt::layout::game::txd_store::SLOT_MASK }),
            _ => None,
        }
    }

    /// Frees the texture and its dictionary.
    pub fn release(self, g: &Game<'_>) {
        engine::texture_request_release(self.id);
        g.state().borrow_mut().textures.retain(|(id, _)| *id != self.id);
    }
}

/// Where an image goes on screen, in the UI's 1920 x 1080 pixels (top left 0, 0).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// The `img://` path the game's UI loads a dictionary's texture by.
pub fn image_path(dict: TextureDict, texture: u32) -> alloc::string::String {
    alloc::format!("img://{}/{}", dict.key as i64, texture as i32)
}

/// The image set for the movie: one per line, `path \t x \t y \t w \t h`.
pub(crate) fn image_spec(state: &crate::game::State) -> alloc::string::String {
    let mut s = alloc::string::String::new();
    for (_, path, r) in &state.images {
        if !s.is_empty() {
            s.push('\n');
        }
        s += &alloc::format!("{path}\t{}\t{}\t{}\t{}", r.x, r.y, r.width, r.height);
    }
    s
}

/// A texture swapped by [`Game::replace_texture`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Replacement {
    dict: TextureDict,
    index: usize,
    original: usize,
    with: TextureDict,
}

impl Replacement {
    /// Puts the original texture back and lets both dictionaries unload again.
    pub fn restore(self, _: &Game<'_>) -> Result<()> {
        let d = engine::txd_dict(self.dict.slot);
        if d != 0 {
            // SAFETY: the dictionary is the one swapped (held loaded meanwhile); `original` is the
            // texture it had there.
            unsafe { engine::txd_set(d, self.index, self.original) };
        }
        engine::txd_hold(self.dict.slot, false);
        engine::txd_hold(self.with.slot, false);
        Ok(())
    }
}

impl Game<'_> {
    /// Shows texture `texture` (name hash) of dictionary `dict` on screen at `at` under id `id`
    /// (showing another image with the same id replaces it), through the game's UI. It stays until
    /// [`Game::hide_image`]; the dictionary must stay loaded meanwhile (hold it, or keep the
    /// [`RuntimeTexture`]).
    pub fn show_image(&self, id: u32, dict: TextureDict, texture: u32, at: ImageRect) -> Result<()> {
        if ![at.x, at.y, at.width, at.height].iter().all(|v| v.is_finite()) || at.width <= 0.0 || at.height <= 0.0 {
            return Err(Error::InvalidArgument("the image needs a finite position and a positive size"));
        }
        let path = image_path(dict, texture);
        let mut st = self.state().borrow_mut();
        st.images.retain(|(i, _, _)| *i != id);
        st.images.push((id, path, at));
        Ok(())
    }

    /// Takes image `id` off the screen.
    pub fn hide_image(&self, id: u32) {
        self.state().borrow_mut().images.retain(|(i, _, _)| *i != id);
    }

    /// A texture dictionary by name (`None` if the game has none by that name).
    pub fn texture_dict(&self, name: &str) -> Option<TextureDict> {
        let key = engine::txd_key(name);
        engine::txd_slot(key).map(|slot| TextureDict { key, slot })
    }

    /// Makes a texture dictionary `name` holding one texture, also called `name`, from `rgba`
    /// (`width * height * 4` bytes, rows top to bottom). The game builds it in the background:
    /// poll [`RuntimeTexture::is_ready`]. [`RuntimeTexture::release`] frees it.
    pub fn create_texture(&self, name: &str, width: u32, height: u32, rgba: &[u8]) -> Result<RuntimeTexture> {
        if name.is_empty() || name.len() > 63 || !name.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::InvalidArgument("the name is 1 to 63 printable characters"));
        }
        if self.texture_dict(name).is_some_and(|d| d.is_loaded(self)) {
            return Err(Error::Refused("a texture dictionary by that name is loaded"));
        }
        let file = dds_rgba(width, height, rgba)?;
        // SAFETY: the file is kept in this mod's state (its heap buffer doesn't move) until released.
        let id = unsafe { engine::texture_request(name, file.as_ptr(), file.len() as u32) }
            .ok_or(Error::Refused("the game did not take the texture"))?;
        self.state().borrow_mut().textures.push((id, file));
        Ok(RuntimeTexture { id, key: engine::txd_key(name) })
    }

    /// Makes texture `name` of dictionary `dict` show texture `with_name` of dictionary `with`
    /// instead, until [`Replacement::restore`]. Both dictionaries must be loaded; both are kept
    /// loaded meanwhile.
    pub fn replace_texture(&self, dict: &str, name: &str, with: &str, with_name: &str) -> Result<Replacement> {
        self.replace_texture_hash(dict, hash(name), with, hash(with_name))
    }

    /// [`Game::replace_texture`] with the textures given by name hash.
    pub fn replace_texture_hash(&self, dict: &str, texture: u32, with: &str, with_texture: u32) -> Result<Replacement> {
        let (a, b) = (self.texture_dict(dict).ok_or(Error::NotFound)?, self.texture_dict(with).ok_or(Error::NotFound)?);
        let (da, db) = (engine::txd_dict(a.slot), engine::txd_dict(b.slot));
        if da == 0 || db == 0 {
            return Err(Error::Refused("both texture dictionaries must be loaded"));
        }
        // SAFETY: loaded dictionaries (checked above).
        let (ea, eb) = unsafe { (engine::txd_entries(da), engine::txd_entries(db)) };
        let index = ea.iter().position(|e| e.0 == texture).ok_or(Error::NotFound)?;
        let src = eb.iter().find(|e| e.1 != 0 && e.0 == with_texture).ok_or(Error::NotFound)?.1;
        engine::txd_hold(a.slot, true);
        engine::txd_hold(b.slot, true);
        // SAFETY: `index` is inside the dictionary; `src` is a texture of a dictionary now held.
        let original = unsafe { engine::txd_set(da, index, src) };
        Ok(Replacement { dict: a, index, original, with: b })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dds_header() {
        let px = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let f = dds_rgba(2, 1, &px).unwrap();
        assert_eq!(&f[..4], b"DDS ");
        assert_eq!(f.len(), 128 + 8);
        let u = |o: usize| u32::from_le_bytes([f[o], f[o + 1], f[o + 2], f[o + 3]]);
        assert_eq!((u(4), u(12), u(16), u(20)), (124, 1, 2, 8));
        assert_eq!((u(76), u(80), u(88)), (32, 0x41, 32));
        assert_eq!((u(92), u(96), u(100), u(104)), (0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000));
        assert_eq!(&f[128..], &px);
        assert!(dds_rgba(2, 2, &px).is_err());
        assert!(dds_rgba(0, 1, &[]).is_err());
    }

    #[test]
    fn texture_hash() {
        assert_eq!(hash("QR_CODE"), 0x7EDC_58CB);
    }
}
