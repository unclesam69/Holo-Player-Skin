//! Asset streaming: asking the game to load a model and keeping it in memory.
//!
//! A request holds the model until it is released. Requests a mod makes with
//! [`Game::request_model`] last until [`Game::release_model`]; the ones VIper makes by itself when a
//! spawn finds its model missing are dropped once the spawn has happened, or after
//! [`AUTO_HOLD_MS`] if it never does.

use alloc::vec::Vec;

use viper_rt::engine;
use viper_rt::math::Vec3;

use crate::{Error, Game, Model, Result};

/// How long a request VIper made for a spawn is kept when the spawn doesn't happen.
pub const AUTO_HOLD_MS: u64 = 60_000;

struct Hold {
    hash: u64,
    word: u16,
    /// Asked for by the mod (kept until released), rather than by a spawn.
    explicit: bool,
    since: u64,
    /// When the model was first seen in memory (0 = not yet).
    loaded_at: u64,
}

/// The model requests VIper holds.
#[derive(Default)]
pub(crate) struct Models {
    holds: Vec<Hold>,
    /// Streaming objects of the assets a mod requested.
    assets: Vec<u32>,
    /// A streaming focus a mod set: until when, the state VIper wrote, and the state before.
    focus: Option<Focus>,
    /// Redirected model hashes: `(from_hash, original_model_id)`.
    redirects: Vec<(u64, u32)>,
}

struct Focus {
    until: u64,
    ours: [u8; viper_rt::layout::game::FOCUS_STATE_SIZE],
    before: [u8; viper_rt::layout::game::FOCUS_STATE_SIZE],
}

impl Focus {
    /// Puts the game's own focus back, unless the game has changed it since.
    fn restore(self) {
        if engine::streaming_focus_state() == self.ours {
            engine::restore_streaming_focus(self.before);
            crate::log!("streaming focus given back");
        }
    }
}

/// The longest a mod's streaming focus is kept.
pub const FOCUS_MAX_MS: u64 = 5_000;

impl Models {
    /// Drops the automatic requests that outlived [`AUTO_HOLD_MS`]. Called on every hook call.
    pub(crate) fn service(&mut self, now: u64) {
        if self.focus.as_ref().is_some_and(|f| now >= f.until) {
            if let Some(f) = self.focus.take() {
                f.restore();
            }
        }
        self.holds.retain(|h| {
            if !h.explicit && now.saturating_sub(h.since) >= AUTO_HOLD_MS {
                engine::release_model_request(h.word);
                crate::log!("{}: released the automatic request (no spawn used it)", Model::from_hash(h.hash));
                return false;
            }
            true
        });
    }

    fn find(&mut self, hash: u64) -> Option<&mut Hold> {
        self.holds.iter_mut().find(|h| h.hash == hash)
    }

    /// Makes sure a request for `model` (id `id`) is held; `explicit` upgrades an automatic one.
    fn hold(&mut self, model: Model, id: u32, explicit: bool, now: u64) -> Result<()> {
        if let Some(h) = self.find(model.hash()) {
            h.explicit |= explicit;
            return Ok(());
        }
        let word = engine::request_model(id);
        crate::log!("{model}: requested (id {id:#x}, request word {word:#06x})");
        if word & viper_rt::layout::game::model_request::INDEX_MASK == 0 {
            return Err(Error::Refused("model request"));
        }
        self.holds.push(Hold {
            hash: model.hash(),
            word,
            explicit,
            since: now,
            loaded_at: 0,
        });
        Ok(())
    }

    /// Drops the request for `hash`, if VIper holds one. `only_auto` keeps a mod's own request.
    pub(crate) fn release(&mut self, hash: u64, only_auto: bool) -> bool {
        let Some(i) = self.holds.iter().position(|h| h.hash == hash && !(only_auto && h.explicit)) else {
            return false;
        };
        let h = self.holds.swap_remove(i);
        engine::release_model_request(h.word);
        true
    }
}

impl Game<'_> {
    fn model_id(&self, model: Model) -> Result<engine::ModelInfo> {
        engine::lookup_model(model.hash()).ok_or(Error::UnknownModel)
    }

    /// Asks the game to load `model` and keeps it in memory until [`Game::release_model`]. Returns
    /// whether it is loaded already; poll this (or [`Game::is_model_loaded`]) until it is. Asking
    /// again for a model already requested only checks it.
    pub fn request_model(&self, model: Model) -> Result<bool> {
        let info = self.model_id(model)?;
        let mut st = self.state.borrow_mut();
        st.models.hold(model, info.id, true, self.now)?;
        let loaded = engine::model_loaded(info.id);
        if loaded {
            if let Some(h) = st.models.find(model.hash()) {
                if h.loaded_at == 0 {
                    h.loaded_at = self.now;
                    crate::log!("{model}: loaded after {} ms", self.now.saturating_sub(h.since));
                }
            }
        }
        Ok(loaded)
    }

    /// Every ped model the game defines, loaded or not (their names are not known).
    pub fn ped_models(&self) -> Vec<Model> {
        self.models_of_kind(|k| k == viper_rt::layout::game::archetype::TYPE_PED)
    }

    /// Every object (prop) model the game defines: the models that are neither peds nor vehicles.
    pub fn object_models(&self) -> Vec<Model> {
        use viper_rt::layout::game::archetype::{TYPE_PED, TYPE_VEHICLE};
        self.models_of_kind(|k| k != TYPE_PED && k != TYPE_VEHICLE)
    }

    fn models_of_kind(&self, keep: impl Fn(u8) -> bool) -> Vec<Model> {
        let mut v: Vec<Model> = engine::all_models().into_iter().filter(|&(_, k)| keep(k)).map(|(h, _)| Model::from_hash(h)).collect();
        v.sort();
        v
    }

    /// Whether `model`'s data is in memory.
    pub fn is_model_loaded(&self, model: Model) -> Result<bool> {
        Ok(engine::model_loaded(self.model_id(model)?.id))
    }

    /// Releases a model asked for with [`Game::request_model`]; the game may unload it once nothing
    /// uses it. `false` if VIper held no request for it.
    pub fn release_model(&self, model: Model) -> bool {
        self.state.borrow_mut().models.release(model.hash(), false)
    }

    /// Redirects lookups of `from` in the game's archetype map so they resolve to `to` instead.
    ///
    /// Both models must exist and have the same kind (for example, two ped models). After this
    /// call, every future lookup, stream request, spawn, or scene that asks for `from` receives
    /// `to`. Use [`Game::restore_model`] to undo the redirect.
    pub fn redirect_model(&self, from: Model, to: Model) -> Result<()> {
        if from == to {
            return Ok(());
        }
        let from_info = self.model_id(from)?;
        let to_info = self.model_id(to)?;
        if from_info.kind != to_info.kind {
            return Err(Error::InvalidArgument("models must have the same kind"));
        }
        let prev = engine::set_archetype_model_id(from.hash(), to_info.id)
            .ok_or(Error::UnknownModel)?;
        let mut st = self.state.borrow_mut();
        if !st.models.redirects.iter().any(|&(h, _)| h == from.hash()) {
            st.models.redirects.push((from.hash(), prev));
        }
        crate::log!("model redirect: {from} -> {to} (id {prev:#x} -> {:#x})", to_info.id);
        Ok(())
    }

    /// Undoes a [`Game::redirect_model`] on `model`, restoring its original archetype entry.
    /// Returns `false` if `model` was not redirected by this mod.
    pub fn restore_model(&self, model: Model) -> bool {
        let orig = {
            let mut st = self.state.borrow_mut();
            let Some(i) = st.models.redirects.iter().position(|&(h, _)| h == model.hash()) else {
                return false;
            };
            st.models.redirects.swap_remove(i).1
        };
        let ok = engine::set_archetype_model_id(model.hash(), orig).is_some();
        if ok {
            crate::log!("model redirect restored: {model} (id {orig:#x})");
        }
        ok
    }

    /// Redirects every ped model in the game (except `to` and any model in `exclude`) to `to`.
    /// Returns how many models were redirected. Use [`Game::restore_all_models`] to undo.
    pub fn redirect_all_peds(&self, to: Model, exclude: &[Model]) -> Result<usize> {
        let to_info = self.model_id(to)?;
        if to_info.kind != viper_rt::layout::game::archetype::TYPE_PED {
            return Err(Error::WrongModelKind);
        }
        let peds = self.ped_models();
        let mut count = 0usize;
        let mut st = self.state.borrow_mut();
        for m in peds {
            if m == to || exclude.contains(&m) {
                continue;
            }
            if let Some(prev) = engine::set_archetype_model_id(m.hash(), to_info.id) {
                if !st.models.redirects.iter().any(|&(h, _)| h == m.hash()) {
                    st.models.redirects.push((m.hash(), prev));
                }
                count += 1;
            }
        }
        crate::log!("model redirect: {count} ped models -> {to} (id {:#x}, excluded {})", to_info.id, exclude.len());
        Ok(count)
    }

    /// Undoes every [`Game::redirect_model`] / [`Game::redirect_all_peds`] made by this mod.
    /// Returns how many models were restored.
    pub fn restore_all_models(&self) -> usize {
        let saved: Vec<(u64, u32)> = {
            let mut st = self.state.borrow_mut();
            core::mem::take(&mut st.models.redirects)
        };
        let mut count = 0usize;
        for (h, orig) in saved {
            if engine::set_archetype_model_id(h, orig).is_some() {
                count += 1;
            }
        }
        if count > 0 {
            crate::log!("model redirects restored: {count} model(s)");
        }
        count
    }

    /// Whether `model` is currently redirected by this mod.
    pub fn is_model_redirected(&self, model: Model) -> bool {
        self.state.borrow().models.redirects.iter().any(|&(h, _)| h == model.hash())
    }

    /// For spawns: `Ok(())` once the model of `info` is loaded; otherwise requests it (held until
    /// the spawn happens) and returns [`Error::ModelStreaming`], which makes VIper retry the action.
    pub(crate) fn ensure_loaded(&self, model: Model, info: engine::ModelInfo) -> Result<()> {
        let held_word = self.state.borrow_mut().models.find(model.hash()).map(|h| h.word);
        let ready = match held_word {
            Some(word) => engine::model_request_loaded(word) && engine::model_loaded(info.id),
            None => engine::model_loaded(info.id),
        };
        if ready {
            return Ok(());
        }
        self.state.borrow_mut().models.hold(model, info.id, false, self.now)?;
        Err(Error::ModelStreaming)
    }

    /// After a spawn: drops the automatic request for `model`, if VIper made one.
    pub(crate) fn spawned(&self, model: Model) {
        self.state.borrow_mut().models.release(model.hash(), true);
    }
}

/// A named asset the game streams: an animation dictionary, a particle effect asset or a texture
/// dictionary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Asset {
    kind: AssetKind,
    hash: u64,
}

/// Which store an [`Asset`] is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AssetKind {
    AnimDict,
    ParticleAsset,
    /// Texture dictionaries, by 64-bit name hash (the game's 64-bit name hash function is not
    /// known, so by hash only).
    TextureDict,
}

impl Asset {
    /// An animation dictionary, by name (hashed like the game's names).
    pub fn anim_dict(name: &str) -> Self {
        Self::anim_dict_hash(viper_rt::hash::joaat(name))
    }
    pub const fn anim_dict_hash(hash: u32) -> Self {
        Self { kind: AssetKind::AnimDict, hash: hash as u64 }
    }
    /// A particle effect asset, by name.
    pub fn particle_asset(name: &str) -> Self {
        Self::particle_asset_hash(viper_rt::hash::joaat(name))
    }
    pub const fn particle_asset_hash(hash: u32) -> Self {
        Self { kind: AssetKind::ParticleAsset, hash: hash as u64 }
    }
    /// A texture dictionary, by its 64-bit name hash.
    pub const fn texture_dict_hash(hash: u64) -> Self {
        Self { kind: AssetKind::TextureDict, hash }
    }
    pub const fn kind(self) -> AssetKind {
        self.kind
    }
    /// The name hash (32-bit for animation dictionaries and particle assets).
    pub const fn hash(self) -> u64 {
        self.hash
    }

    fn store(self) -> engine::AssetStore {
        store_of(self.kind)
    }

    fn object(self) -> Result<u32> {
        self.store().object(self.hash).ok_or(Error::NotFound)
    }
}

fn store_of(kind: AssetKind) -> engine::AssetStore {
    match kind {
        AssetKind::AnimDict => engine::AssetStore::AnimDicts,
        AssetKind::ParticleAsset => engine::AssetStore::ParticleAssets,
        AssetKind::TextureDict => engine::AssetStore::TextureDicts,
    }
}

impl core::fmt::Display for Asset {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let k = match self.kind {
            AssetKind::AnimDict => "anim dict",
            AssetKind::ParticleAsset => "particle asset",
            AssetKind::TextureDict => "texture dict",
        };
        write!(f, "{k} {:#010x}", self.hash)
    }
}

impl Models {
    fn asset_held(&self, object: u32) -> bool {
        self.assets.contains(&object)
    }
}

impl Game<'_> {
    /// Whether the game has the asset (loaded or not).
    pub fn asset_exists(&self, asset: Asset) -> bool {
        asset.object().is_ok()
    }

    /// Every asset of a kind the game has, by name hash.
    pub fn assets(&self, kind: AssetKind) -> Vec<Asset> {
        store_of(kind).names().into_iter().map(|hash| Asset { kind, hash }).collect()
    }

    /// Asks the game to load an asset and keeps it in memory until [`Game::release_asset`].
    /// Returns whether it is loaded already; poll until it is. [`Error::NotFound`] if the game has
    /// no such asset.
    pub fn request_asset(&self, asset: Asset) -> Result<bool> {
        let object = asset.object()?;
        let mut st = self.state.borrow_mut();
        if !st.models.asset_held(object) {
            engine::request_streaming_object(object);
            st.models.assets.push(object);
            crate::log!("{asset}: requested (object {object:#x})");
        }
        Ok(engine::streaming_object_loaded(object))
    }

    /// Whether an asset is in memory.
    pub fn is_asset_loaded(&self, asset: Asset) -> Result<bool> {
        Ok(engine::streaming_object_loaded(asset.object()?))
    }

    /// Releases an asset asked for with [`Game::request_asset`]. `false` if VIper held none.
    pub fn release_asset(&self, asset: Asset) -> bool {
        let Ok(object) = asset.object() else { return false };
        let mut st = self.state.borrow_mut();
        let Some(i) = st.models.assets.iter().position(|&o| o == object) else { return false };
        st.models.assets.swap_remove(i);
        engine::release_streaming_object(object);
        true
    }
}

impl Game<'_> {
    pub(crate) fn track_focus(&self, hold_ms: u64, apply: impl FnOnce()) {
        let mut st = self.state.borrow_mut();
        // Keep the focus that was there before ours (the game sets its own at times).
        let before = match st.models.focus.take() {
            Some(f) => f.before,
            None => engine::streaming_focus_state(),
        };
        apply();
        let ours = engine::streaming_focus_state();
        st.models.focus = Some(Focus { until: self.now + hold_ms.min(FOCUS_MAX_MS), ours, before });
    }

    /// Makes the world (map, collision, population) stream around `at` instead of around the
    /// player for at most `hold_ms` (capped at [`FOCUS_MAX_MS`]), e.g. just before a teleport;
    /// VIper then puts back the focus that was there before (the player's, or one the game set),
    /// unless the game changed it meanwhile. `None` puts it back at once.
    ///
    /// Experimental: while the focus is far from the player the area around the player can
    /// stream out; keep it short and clear it as soon as the target area is in.
    pub fn set_streaming_focus(&self, at: Option<Vec3>, hold_ms: u64) -> Result<()> {
        match at {
            Some(p) if !p.is_finite() => return Err(Error::InvalidArgument("position must be finite")),
            Some(p) => {
                self.track_focus(hold_ms, || engine::set_streaming_focus(p, Vec3::new(0.0, 0.0, 0.0)));
                crate::log!("streaming focus at ({:.1}, {:.1}, {:.1}) for {} ms", p.x, p.y, p.z, hold_ms.min(FOCUS_MAX_MS));
            }
            None => {
                if let Some(f) = self.state.borrow_mut().models.focus.take() {
                    f.restore();
                }
            }
        }
        Ok(())
    }

    /// Asks the game to load the collision at `at` (a one-shot request; repeat it while waiting,
    /// e.g. until [`Player::teleport`](crate::Ped::teleport) can find the ground).
    pub fn request_collision_at(&self, at: Vec3) -> Result<()> {
        if !at.is_finite() {
            return Err(Error::InvalidArgument("position must be finite"));
        }
        engine::request_collision_at(at);
        Ok(())
    }
}
