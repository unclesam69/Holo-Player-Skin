//! Cutscenes: whether one is playing, and skipping it the way the player's skip button does.

use viper_rt::engine;

use crate::{Game, Result};

/// A cutscene the game is playing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cutscene {
    /// The scene's name hash.
    pub name_hash: u32,
    /// Seconds played, and the scene's length.
    pub time: f32,
    pub duration: f32,
    /// Whether it can be skipped now (the game lets the player skip most cutscenes after a moment).
    pub skippable: bool,
}

impl Game<'_> {
    /// Whether a cutscene is playing: a cutscene camera shows the picture, or a skippable scene runs.
    pub fn cutscene_active(&self) -> bool {
        engine::cutscene_camera_active() || engine::anim_scenes().iter().any(engine::is_cutscene)
    }

    /// The cutscenes playing now (usually none or one).
    pub fn cutscenes(&self) -> alloc::vec::Vec<Cutscene> {
        engine::anim_scenes()
            .iter()
            .filter(|s| engine::is_cutscene(s))
            .map(|s| Cutscene {
                name_hash: s.name_hash,
                time: s.time,
                duration: s.duration,
                skippable: s.can_skip,
            })
            .collect()
    }

    /// Skips the cutscene playing, as holding the skip button does; the mission carries on as after
    /// a skip. Returns `false` if no cutscene could be skipped now (none playing, or the game doesn't
    /// allow skipping it yet).
    pub fn skip_cutscene(&self) -> Result<bool> {
        let n = engine::skip_cutscenes(false);
        if n > 0 {
            crate::log!("skipped {n} cutscene(s)");
        }
        Ok(n > 0)
    }
}
