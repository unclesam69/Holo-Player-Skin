//! Lip sync for a character standing in for a hidden original (a club dancer the club's script
//! keeps): the line the original says moves the new character's face.
//!
//! Every ped has a speech-to-face component (ECS component 27). Each frame the game's facial
//! speech update looks at what the ped's own voice is saying (its speech audio entity's current
//! sound), keeps a reference to that sound at `+0x100`, starts the line's viseme clip on the ped's
//! face once the sound plays, and marks the sound (`+0x2AC` bit 7) so the clip starts only once.
//! The voice belongs to the original, so only the hidden original's face moved.
//!
//! Once the original's update has started a line (the sound is marked), this gives the new
//! character's component a reference to the same sound and asks it to resync, the game's own
//! path for a ped that appears in the middle of a line: it plays the same viseme clip at the
//! sound's current position, with the line's face mood, on the new character's face. The new
//! character's own update then sees a marked sound (it never starts the clip a second time) and
//! stops the face when the sound ends, as for any line. The original's update is left alone, so
//! nothing races it: the hand-over only ever follows a line the original's update already took.
//!
//! Done only between world updates (never while the world-update graph runs its jobs), and only
//! when the game's code is the build this was written against: each function called and each
//! field offset used is checked against a few bytes of the game's code first.
use core::sync::atomic::{AtomicU8, Ordering};

use viper_rt::engine::{entity_id, plausible, rd};
use viper_rt::link::game_addr;

/// A few bytes of the game's code at an RVA.
struct Sig {
    rva: u32,
    bytes: &'static [u8],
}

/// `PedEcs_GetComp27(ecs id) -> component` (0 when the ped has none).
const GET_COMP27: Sig = Sig { rva: 0x050B_CCA0, bytes: &[0x89, 0xC8, 0x25, 0x00, 0x00, 0x3E, 0x00, 0x3D, 0x00, 0x00, 0x06, 0x00] };
/// `FacialSpeech_SetSoundRef(&comp27[+0x100], sound)`: the component's (weak, registered) reference.
const SET_SOUND_REF: Sig = Sig { rva: 0x0032_2280, bytes: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x39, 0x11, 0x74, 0x1C] };
/// `FacialSpeech_SetTalking(comp27, on)`: bit 0 of `+0x588`.
const SET_TALKING: Sig = Sig {
    rva: 0x0020_0CF0,
    bytes: &[0x53, 0x48, 0x83, 0xEC, 0x30, 0x8A, 0x81, 0x88, 0x05, 0x00, 0x00, 0x24, 0xFE, 0x08, 0xD0, 0x88, 0x81, 0x88, 0x05, 0x00, 0x00],
};
/// `FacialSpeech_ResyncVisemes(comp27)`: plays the current line's visemes from where the sound is.
const RESYNC: Sig = Sig {
    rva: 0x050B_E200,
    bytes: &[
        0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x68, 0xC5, 0xF8, 0x29, 0x7C, 0x24, 0x50, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x40,
        0xF6, 0x81, 0x88, 0x05, 0x00, 0x00, 0x01, 0x75, 0x15,
    ],
};
/// In `FacialSpeech_UpdateVisemes`: `mov rcx, [rsi+100h]` (the sound reference).
const UPDATE_SOUND_REF: Sig = Sig { rva: 0x051D_BED4, bytes: &[0x48, 0x8B, 0x8E, 0x00, 0x01, 0x00, 0x00] };
/// In `FacialSpeech_UpdateVisemes`: `or byte ptr [rax+2ACh], 80h` (the line's clip started).
const UPDATE_MARK: Sig = Sig { rva: 0x051D_C0C0, bytes: &[0x80, 0x88, 0xAC, 0x02, 0x00, 0x00, 0x80] };
/// `SpeechSound_IfAlive`: a sound whose state (`+0x214`) is 6 is finished.
const SOUND_ALIVE: Sig = Sig {
    rva: 0x051D_C190,
    bytes: &[0x31, 0xC0, 0x48, 0x85, 0xC9, 0x75, 0x01, 0xC3, 0x83, 0xB9, 0x14, 0x02, 0x00, 0x00, 0x06],
};

const SIGS: [&Sig; 7] = [&GET_COMP27, &SET_SOUND_REF, &SET_TALKING, &RESYNC, &UPDATE_SOUND_REF, &UPDATE_MARK, &SOUND_ALIVE];

/// Component 27: the reference to the sound being spoken.
const SOUND_REF: usize = 0x100;
/// Component 27: flags (1 talking, 2 clip started, 4 and 8 the update runs).
const FLAGS: usize = 0x588;
/// Sound: state (6 = finished).
const SOUND_STATE: usize = 0x214;
const SOUND_FINISHED: u32 = 6;
/// Sound: bit 7 = its viseme clip was started.
const SOUND_MARK: usize = 0x2AC;

/// 0 = not checked yet, 1 = the build matches, 2 = it doesn't.
static CHECKED: AtomicU8 = AtomicU8::new(0);

/// Whether the game's code is the build this was written against (checked once).
pub fn supported() -> bool {
    match CHECKED.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let ok = SIGS.iter().all(|s| {
                // SAFETY: a few bytes of the game image at RVAs inside it.
                let have = unsafe { core::slice::from_raw_parts(game_addr(s.rva) as *const u8, s.bytes.len()) };
                have == s.bytes
            });
            CHECKED.store(if ok { 1 } else { 2 }, Ordering::Relaxed);
            if !ok {
                viper::log!("model-replacement: lip sync for stand-ins is off (unknown game build)");
            }
            ok
        }
    }
}

/// The ped's speech-to-face component (0 if none).
///
/// # Safety
/// `ped` must be a live `CPed`; [`supported`] must be true.
unsafe fn comp27(ped: usize) -> usize {
    let f: extern "C" fn(u32) -> usize = core::mem::transmute(game_addr(GET_COMP27.rva));
    let c = f(entity_id(ped));
    if plausible(c) {
        c
    } else {
        0
    }
}

/// The sound a component refers to, when it is still playing (0 otherwise).
///
/// # Safety
/// `c` must be a live component 27.
unsafe fn live_sound(c: usize) -> usize {
    let s = rd::<usize>(c + SOUND_REF);
    if plausible(s) && rd::<u32>(s + SOUND_STATE) != SOUND_FINISHED {
        s
    } else {
        0
    }
}

/// What [`follow`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    /// Nothing to do (no line, the line already handed over, or not now).
    Idle,
    /// The original's current line now moves the stand-in's face.
    Started,
}

/// Hands the line `original` is saying to `stand_in`'s face, once the original's facial update has
/// started it. Call between world updates (the caller checks the world-update graph), every frame
/// or so while the original is hidden.
pub fn follow(original: usize, stand_in: usize) -> Follow {
    #[cfg(feature = "selftest")]
    if TEST_OFF.load(Ordering::Relaxed) {
        return Follow::Idle;
    }
    if !supported() || !plausible(original) || !plausible(stand_in) {
        return Follow::Idle;
    }
    // SAFETY: live peds from handles this frame, the build checked; every pointer is checked
    // plausible before it is read, and the calls are the game's own, with its own arguments.
    unsafe {
        let (oc, sc) = (comp27(original), comp27(stand_in));
        if oc == 0 || sc == 0 {
            return Follow::Idle;
        }
        let line = live_sound(oc);
        // Only a line the original's update has started (it then never starts it again).
        if line == 0 || rd::<u8>(line + SOUND_MARK) & 0x80 == 0 {
            return Follow::Idle;
        }
        let mine = live_sound(sc);
        // Already handed over, or the stand-in says something of its own.
        if mine != 0 {
            return Follow::Idle;
        }
        let set_ref: extern "C" fn(usize, usize) = core::mem::transmute(game_addr(SET_SOUND_REF.rva));
        let set_talking: extern "C" fn(usize, u8) = core::mem::transmute(game_addr(SET_TALKING.rva));
        let resync: extern "C" fn(usize) = core::mem::transmute(game_addr(RESYNC.rva));
        set_ref(sc + SOUND_REF, line);
        set_talking(sc, 1);
        resync(sc);
        Follow::Started
    }
}

/// The stand-in's face is playing a line (its talking flag), for the log.
pub fn talking(stand_in: usize) -> bool {
    if !supported() || !plausible(stand_in) {
        return false;
    }
    // SAFETY: as in `follow`.
    unsafe {
        let c = comp27(stand_in);
        c != 0 && rd::<u8>(c + FLAGS) & 1 != 0
    }
}

/// Test builds: the original's and the stand-in's speech state
/// `(original sound, its mark, original flags, stand-in sound, stand-in flags)`.
#[cfg(feature = "selftest")]
pub fn probe(original: usize, stand_in: usize) -> Option<(usize, u8, u8, usize, u8, usize, usize)> {
    if !supported() || !plausible(original) || !plausible(stand_in) {
        return None;
    }
    // SAFETY: as in `follow`.
    unsafe {
        let (oc, sc) = (comp27(original), comp27(stand_in));
        if oc == 0 || sc == 0 {
            return None;
        }
        let os = rd::<usize>(oc + SOUND_REF);
        let mark = if plausible(os) { rd::<u8>(os + SOUND_MARK) } else { 0 };
        // The face's talk clip (component 28 `+0xC00`, `sub_1451DC340` gets component 28).
        let c28: extern "C" fn(usize) -> usize = core::mem::transmute(game_addr(0x051D_C340));
        let talk = |p: usize| {
            let f = c28(p);
            if plausible(f) {
                rd::<usize>(f + 0xC00)
            } else {
                1
            }
        };
        Some((os, mark, rd::<u8>(oc + FLAGS), rd::<usize>(sc + SOUND_REF), rd::<u8>(sc + FLAGS), talk(original), talk(stand_in)))
    }
}

/// Test builds: a ped's speech state `(sound, its mark, flags)` (sound 0 when none is playing).
#[cfg(feature = "selftest")]
pub fn speech_of(ped: usize) -> Option<(usize, u8, u8)> {
    if !supported() || !plausible(ped) {
        return None;
    }
    // SAFETY: as in `follow`.
    unsafe {
        let c = comp27(ped);
        if c == 0 {
            return None;
        }
        let s = live_sound(c);
        Some((s, if s != 0 { rd::<u8>(s + SOUND_MARK) } else { 0 }, rd::<u8>(c + FLAGS)))
    }
}

/// Test builds: the hand-over off (a control run).
#[cfg(feature = "selftest")]
pub static TEST_OFF: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

// -------------------------------------------------------------------------------------------------
// The face between lines: the facial idle clip.
//
// Between lines a ped's face plays a facial idle clip in slot 0 of its face component (component
// 28, slots of 0xE0 bytes at `+0x400`, the playing clip at `+0x20` of a slot). A club's stage
// dancer plays a dancer's mood clip there; a stand-in plays its own model's idle (a neutral face).
// The stand-in is given the clip the hidden original plays, with the game's own idle setter, each
// time the original's changes (and again if the stand-in's own idle took over).

/// `FacialSpeech_GetFaceComp28(ped) -> component 28` (0 when none).
const GET_COMP28: Sig = Sig { rva: 0x051D_C340, bytes: &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0xE1, 0xF0, 0x74, 0x10, 0x8B, 0x89, 0x9C, 0x00, 0x00, 0x00] };
/// `PedFacial_SetIdleClip(comp28, clip, options)`: plays `clip` as the face's idle (slot 0 when
/// `options` is null); it holds its own reference to the clip.
const SET_IDLE_CLIP: Sig = Sig {
    rva: 0x0399_0A80,
    bytes: &[0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0x98, 0x00, 0x00, 0x00, 0x48, 0x85, 0xD2, 0x0F, 0x84],
};
/// Component 28: slot 0's playing clip.
const IDLE_SLOT_CLIP: usize = 0x400 + 0x20;
/// How long the stand-in's own idle may play before the original's is given again (ms).
const IDLE_RETRY_MS: u64 = 3_000;

/// 0 = not checked yet, 1 = the build matches, 2 = it doesn't.
static IDLE_CHECKED: AtomicU8 = AtomicU8::new(0);

fn idle_supported() -> bool {
    if !supported() {
        return false;
    }
    match IDLE_CHECKED.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let ok = [&GET_COMP28, &SET_IDLE_CLIP].iter().all(|s| {
                // SAFETY: a few bytes of the game image at RVAs inside it.
                let have = unsafe { core::slice::from_raw_parts(game_addr(s.rva) as *const u8, s.bytes.len()) };
                have == s.bytes
            });
            IDLE_CHECKED.store(if ok { 1 } else { 2 }, Ordering::Relaxed);
            if !ok {
                viper::log!("model-replacement: idle face hand-over for stand-ins is off (unknown game build)");
            }
            ok
        }
    }
}

/// The ped's face component (0 if none).
///
/// # Safety
/// `ped` must be a live `CPed`; [`idle_supported`] must be true.
unsafe fn comp28(ped: usize) -> usize {
    let f: extern "C" fn(usize) -> usize = core::mem::transmute(game_addr(GET_COMP28.rva));
    let c = f(ped);
    if plausible(c) {
        c
    } else {
        0
    }
}

/// The idle clip a face plays (0 if none).
///
/// # Safety
/// `c28` must be a live component 28.
unsafe fn idle_clip(c28: usize) -> usize {
    let clip = rd::<usize>(c28 + IDLE_SLOT_CLIP);
    if plausible(clip) && plausible(rd::<usize>(clip)) {
        clip
    } else {
        0
    }
}

/// The idle face hand-over's state for one stand-in: the clip it was given, and when.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IdleGiven {
    pub clip: usize,
    pub at: u64,
}

/// Plays the facial idle clip `original`'s face plays on `stand_in`'s face, when the original's
/// changed since `given`, or the stand-in's own idle has played over it for [`IDLE_RETRY_MS`].
/// Returns the new state (`given` when nothing was done). Call between world updates, as [`follow`].
pub fn follow_idle(original: usize, stand_in: usize, given: IdleGiven, now: u64) -> IdleGiven {
    #[cfg(feature = "selftest")]
    if TEST_OFF.load(Ordering::Relaxed) {
        return given;
    }
    if !idle_supported() || !plausible(original) || !plausible(stand_in) {
        return given;
    }
    // SAFETY: live peds from handles this frame, the build checked; the clip is read from the
    // original's live face this frame, and the setter takes its own reference to it.
    unsafe {
        let (oc, sc) = (comp28(original), comp28(stand_in));
        if oc == 0 || sc == 0 {
            return given;
        }
        let want = idle_clip(oc);
        if want == 0 || idle_clip(sc) == want {
            return given;
        }
        if want == given.clip && now < given.at + IDLE_RETRY_MS {
            return given;
        }
        let set: extern "C" fn(usize, usize, usize) = core::mem::transmute(game_addr(SET_IDLE_CLIP.rva));
        set(sc, want, 0);
        IdleGiven { clip: want, at: now }
    }
}

/// Test builds: the idle clip a ped's face plays.
#[cfg(feature = "selftest")]
pub fn idle_state(ped: usize) -> Option<usize> {
    if !idle_supported() || !plausible(ped) {
        return None;
    }
    // SAFETY: as in `follow_idle`.
    unsafe {
        let c = comp28(ped);
        (c != 0).then(|| idle_clip(c))
    }
}
