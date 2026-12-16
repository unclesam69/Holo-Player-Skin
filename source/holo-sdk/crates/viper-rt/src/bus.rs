//! The bus: one block of memory every VIper mod in the game process shares, for events between
//! mods and calls into each other's exports.
//!
//! Each mod is a separate image with its own copy of the runtime, so nothing in one mod's statics
//! is visible to another. The bus is found without the patcher and without game memory: the first
//! mod to start commits a block at a fixed address ([`ADDRESSES`], the first one free) with the
//! game's `VirtualAlloc` import; every later mod finds it there by its header. All mods built on
//! the same [`VERSION`] of this layout share it. The block is never freed.
//!
//! ## Layout (version 1)
//!
//! Plain `#[repr(C)]` data, the same for every mod whatever compiler built it: a [`Header`], then
//! [`MOD_SLOTS`] [`ModSlot`]s, [`EXPORT_SLOTS`] [`ExportSlot`]s and a ring of [`EVENT_SLOTS`]
//! [`EventSlot`]s. Everything after the header is read and written only under the header's lock
//! (a slim reader/writer lock, exclusive). Names are UTF-8, NUL-padded.
//!
//! * A mod takes a mod slot by its package name when it starts (a new copy of the same mod takes
//!   over its slot and bumps the generation), stores its call entry and refreshes its heartbeat
//!   on every hook call.
//! * Exports name the mod slot that owns them; a mod replaces all of its exports at once.
//! * An event is written at `next_seq % EVENT_SLOTS` with its sequence number; each mod reads the
//!   events after the last one it saw.
//!
//! The spare room after [`Block`] holds append-only extensions that older mods never touch, so
//! adding one keeps [`VERSION`] at 1: the [`PromptTable`] at [`PROMPT_TABLE_OFFSET`], the
//! [`ChordTable`] at [`CHORD_TABLE_OFFSET`], and the in-vehicle word in the last 8 bytes. Each
//! starts with its own magic (zeroed memory reads as "not set up yet").
//!
//! ## Calls
//!
//! A mod's call entry is [`CallFn`]. Arguments and results are [`Args`] in their byte encoding
//! ([`Args::encode`]); on failure the output holds a UTF-8 message.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::math::Vec3;
use crate::sys;

/// `"VIPRBUS1"`.
pub const MAGIC: u64 = u64::from_le_bytes(*b"VIPRBUS1");
/// The layout version; mods on another version don't share a bus with this one.
pub const VERSION: u32 = 1;
/// Where the bus may be, tried in order. In the middle of the 47-bit user address space, away from
/// where Windows puts images, heaps and stacks.
pub const ADDRESSES: [usize; 4] = [0x0000_5649_5000_0000, 0x0000_5649_6000_0000, 0x0000_5649_7000_0000, 0x0000_5649_8000_0000];
/// The bytes committed at the address.
pub const SIZE: usize = 256 * 1024;
pub const NAME_LEN: usize = 48;
pub const HELP_LEN: usize = 120;
pub const MOD_SLOTS: usize = 64;
pub const EXPORT_SLOTS: usize = 512;
pub const EVENT_SLOTS: usize = 256;
/// The largest event payload (encoded [`Args`]).
pub const PAYLOAD_LEN: usize = 448;
/// A mod that hasn't had a hook call for this long is taken as not running.
pub const HEARTBEAT_STALE_MS: u64 = 5000;

/// A mod's call entry: runs export `name` (`kind`: [`KIND_EXPORT`] or [`KIND_COMMAND`]) with the
/// encoded `args`, writes the encoded result (or an error message) to `out` (at most `out_cap`
/// bytes) and its length to `*out_len`. Returns one of the `CALL_*` codes.
pub type CallFn = unsafe extern "C" fn(kind: u32, name: *const u8, name_len: usize, args: *const u8, args_len: usize, out: *mut u8, out_cap: usize, out_len: *mut usize) -> i32;

pub const KIND_EXPORT: u8 = 1;
/// An export the console offers as a command.
pub const KIND_COMMAND: u8 = 2;
/// A mod's menu (its open/close action as the name, the menu's title as the help): listed so one
/// mod can offer every mod's menu in the controller menu picker. Calling it with this kind queues
/// the action instead of running an export. Older mods answer [`CALL_NO_EXPORT`].
pub const KIND_MENU: u8 = 3;
/// A mod's controller-menu capability (name [`PAD_HOST_NAME`], help the level as decimal text, e.g.
/// `"2"`): the mods with the highest level elect the one that owns the L3 + R3 chord and the "VIper
/// Mods" picker. Mods from before it have none, and read as level 0. Calling it does nothing.
pub const KIND_PAD_HOST: u8 = 4;
/// The name of a [`KIND_PAD_HOST`] export.
pub const PAD_HOST_NAME: &str = "pad_host";
/// A second [`KIND_PAD_HOST`] export (level 3 and up): the controller-menu chord this mod read from
/// its settings, as help text `"<chord>;<hold ms>"` (e.g. `"View + DPadDown;600"`). Every mod uses
/// the host's, so they all agree. Older mods look only for [`PAD_HOST_NAME`] and skip it.
pub const PAD_CHORD_NAME: &str = "pad_chord";
/// A mod's NPC speech renderer level (name [`SPEECH_HOST_NAME`], help the level as decimal text):
/// of the mods with the highest level, the first in bus order draws every mod's speech lines (sent
/// as [`SPEECH_EVENT`] events). Calling it does nothing.
pub const KIND_SPEECH_HOST: u8 = 5;
/// The name of a [`KIND_SPEECH_HOST`] export.
pub const SPEECH_HOST_NAME: &str = "speech_host";
/// The event that carries a speech line (or a clear) from any mod to the speech host.
pub const SPEECH_EVENT: &str = "viper.speech";

pub const CALL_OK: i32 = 0;
pub const CALL_NO_EXPORT: i32 = -1;
pub const CALL_BUSY: i32 = -2;
/// The export returned an error; `out` holds the message.
pub const CALL_FAILED: i32 = -3;
pub const CALL_NOT_RUNNING: i32 = -4;
pub const CALL_TOO_LARGE: i32 = -5;
/// The arguments didn't decode.
pub const CALL_BAD_ARGS: i32 = -6;
/// The largest call result.
pub const OUT_LEN: usize = 4096;

#[repr(C)]
pub struct Header {
    pub magic: u64,
    pub version: u32,
    pub size: u32,
    /// SRWLOCK guarding everything below.
    pub lock: usize,
    /// 1 once the creating mod has filled the header.
    pub ready: u32,
    pub _pad: u32,
    pub next_seq: u64,
    /// Monotonic timestamp (ms) until which an open VIper mod menu is blocking game input.
    /// Zero when no menu is blocking. Accessed lock-free as an atomic `u64`.
    pub menu_block_until_ms: u64,
    /// Raw real-controller button state published by input hooks (e.g. `viper_kbm`) so menus can
    /// read DualSense/GameInput controllers while game input is suppressed:
    /// low 16 bits = XInput-compatible button bitmask, high 48 bits = timestamp (`now_ms`).
    pub raw_pad_state: u64,
    pub _reserved: [u64; 1],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ModSlot {
    pub name: [u8; NAME_LEN],
    /// 0 = free.
    pub generation: u32,
    pub _pad: u32,
    pub heartbeat_ms: u64,
    /// [`CallFn`] as an address (0: none).
    pub call: usize,
    pub version: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExportSlot {
    /// Index of the owning [`ModSlot`] plus one (0 = free).
    pub owner: u16,
    pub kind: u8,
    pub _pad: [u8; 5],
    pub name: [u8; NAME_LEN],
    pub help: [u8; HELP_LEN],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EventSlot {
    pub seq: u64,
    /// Index of the sending [`ModSlot`] plus one.
    pub sender: u16,
    pub len: u16,
    pub _pad: u32,
    pub name: [u8; NAME_LEN],
    pub payload: [u8; PAYLOAD_LEN],
}

#[repr(C)]
pub struct Block {
    pub header: Header,
    pub mods: [ModSlot; MOD_SLOTS],
    pub exports: [ExportSlot; EXPORT_SLOTS],
    pub events: [EventSlot; EVENT_SLOTS],
}

const _: () = {
    assert!(core::mem::size_of::<Header>() == 64);
    assert!(core::mem::size_of::<ModSlot>() == 88);
    assert!(core::mem::size_of::<ExportSlot>() == 176);
    assert!(core::mem::size_of::<EventSlot>() == 512);
    assert!(core::mem::size_of::<Block>() <= SIZE);
};

/// Copies `s` into a NUL-padded name field (cut at a character boundary to fit).
pub fn put_name<const N: usize>(field: &mut [u8; N], s: &str) {
    *field = [0; N];
    let mut n = s.len().min(N - 1);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    field[..n].copy_from_slice(&s.as_bytes()[..n]);
}

/// The text of a NUL-padded name field.
pub fn name_of(field: &[u8]) -> &str {
    let n = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    core::str::from_utf8(&field[..n]).unwrap_or("")
}

/// Whether a name fits a name field: 1 to `NAME_LEN - 1` bytes, no NUL.
pub fn name_ok(s: &str) -> bool {
    !s.is_empty() && s.len() < NAME_LEN && !s.contains('\0')
}

// --- Finding the bus -------------------------------------------------------------------------------

/// The bus, locked while this lives.
pub struct Locked {
    block: *mut Block,
}

impl Locked {
    pub fn block(&mut self) -> &mut Block {
        // SAFETY: the lock is held; the block is committed for the life of the process.
        unsafe { &mut *self.block }
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: we hold it.
        unsafe { sys::srw_release(addr_of_mut!((*self.block).header.lock)) };
    }
}

/// A handle to the shared block.
#[derive(Clone, Copy)]
pub struct Bus {
    block: *mut Block,
    /// Our mod slot (index), once registered.
    pub me: Option<usize>,
}

/// Why there is no bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoBus {
    /// The game imports no `VirtualAlloc` / `VirtualQueryEx`.
    NoImports,
    /// Every address is taken by something else (or by a bus of another version).
    NoAddress,
}

/// Cached pointer to the shared bus block once discovered (`0` = not yet found).
static CACHED_BLOCK: AtomicUsize = AtomicUsize::new(0);

/// Maximum age (ms) of [`Header::raw_pad_state`] before it is treated as stale.
pub const RAW_PAD_STALE_MS: u64 = 250;

fn cached_block() -> Option<*mut Block> {
    let p = CACHED_BLOCK.load(Ordering::Acquire);
    if p != 0 {
        return Some(p as *mut Block);
    }
    for &addr in &ADDRESSES {
        let Some(r) = sys::query(addr) else { return None };
        if !r.writable() || r.base != addr || r.size < SIZE {
            continue;
        }
        let b = addr as *mut Block;
        // SAFETY: committed writable bus block checked above.
        unsafe {
            let magic = read_volatile(addr_of!((*b).header.magic));
            let ready = read_volatile(addr_of!((*b).header.ready));
            if magic == MAGIC && ready == 1 {
                core::sync::atomic::fence(Ordering::Acquire);
                if read_volatile(addr_of!((*b).header.version)) == VERSION {
                    CACHED_BLOCK.store(addr, Ordering::Release);
                    return Some(b);
                }
            }
        }
    }
    None
}

/// Encodes `(buttons, now_ms)` into the packed `Header::raw_pad_state` word.
#[inline]
pub const fn pack_raw_pad_state(buttons: u16, now_ms: u64) -> u64 {
    ((now_ms & 0x0000_FFFF_FFFF_FFFF) << 16) | (buttons as u64)
}

/// Decodes a packed `Header::raw_pad_state` word if it is fresh relative to `now_ms`.
#[inline]
pub const fn unpack_raw_pad_state(packed: u64, now_ms: u64) -> Option<u16> {
    if packed == 0 {
        return None;
    }
    let ts = packed >> 16;
    let age = (now_ms & 0x0000_FFFF_FFFF_FFFF).wrapping_sub(ts);
    if age <= RAW_PAD_STALE_MS {
        Some((packed & 0xFFFF) as u16)
    } else {
        None
    }
}

/// Extends the shared bus's menu-input-block deadline to at least `until_ms` (lock-free).
pub fn set_menu_blocking_until(until_ms: u64) {
    if let Some(b) = cached_block() {
        // SAFETY: `Header::menu_block_until_ms` is an aligned `u64` in the committed bus block.
        unsafe {
            let slot = AtomicU64::from_ptr(addr_of_mut!((*b).header.menu_block_until_ms));
            slot.fetch_max(until_ms, Ordering::AcqRel);
        }
    }
}

/// Returns `true` if any VIper mod currently has an open menu (or is in its close grace window)
/// blocking game input at `now_ms` (lock-free).
pub fn any_menu_blocking(now_ms: u64) -> bool {
    let Some(b) = cached_block() else { return false };
    // SAFETY: `Header::menu_block_until_ms` is an aligned `u64` in the committed bus block.
    let until = unsafe { AtomicU64::from_ptr(addr_of_mut!((*b).header.menu_block_until_ms)).load(Ordering::Acquire) };
    until != 0 && now_ms < until
}

/// Publishes raw real-controller button bits (`XINPUT_GAMEPAD_*` layout) to the shared bus so
/// VIper menus can read non-XInput (e.g. DualSense HID) controllers while game input is blocked.
pub fn publish_raw_pad_buttons(buttons: u16, now_ms: u64) {
    if let Some(b) = cached_block() {
        let packed = pack_raw_pad_state(buttons, now_ms);
        // SAFETY: `Header::raw_pad_state` is an aligned `u64` in the committed bus block.
        unsafe {
            AtomicU64::from_ptr(addr_of_mut!((*b).header.raw_pad_state)).store(packed, Ordering::Release);
        }
    }
}

/// Reads recently published raw real-controller button bits from the shared bus, if fresh.
pub fn recent_raw_pad_buttons(now_ms: u64) -> Option<u16> {
    let b = cached_block()?;
    // SAFETY: `Header::raw_pad_state` is an aligned `u64` in the committed bus block.
    let packed = unsafe { AtomicU64::from_ptr(addr_of_mut!((*b).header.raw_pad_state)).load(Ordering::Acquire) };
    unpack_raw_pad_state(packed, now_ms)
}

/// Publishes whether the local player is currently inside a vehicle into the tail of the shared
/// bus block (`base + SIZE - 8`) so the host input layer can switch W/S cleanly between walking
/// and driving without fighting Xbox controls.
pub fn set_player_in_vehicle(in_vehicle: bool) {
    const VEH_MAGIC: u64 = 0x5645_4831;
    for &addr in &ADDRESSES {
        let Some(r) = sys::query(addr) else { return };
        if !r.writable() || r.base != addr || r.size < SIZE {
            continue;
        }
        // SAFETY: committed writable bus block checked above.
        unsafe {
            if read_volatile(addr as *const u64) == MAGIC {
                write_volatile((addr + SIZE - 8) as *mut u64, (VEH_MAGIC << 32) | u64::from(in_vehicle));
                return;
            }
        }
    }
}

impl Bus {
    /// Finds the bus, creating it if this is the first mod. Call once, on the home thread.
    pub fn open() -> Result<Self, NoBus> {
        for &addr in &ADDRESSES {
            if sys::alloc_at(addr, SIZE) {
                // We created it: fill the header, then mark it ready.
                let b = addr as *mut Block;
                // SAFETY: freshly committed, zeroed, ours.
                unsafe {
                    write_volatile(addr_of_mut!((*b).header.magic), MAGIC);
                    write_volatile(addr_of_mut!((*b).header.version), VERSION);
                    write_volatile(addr_of_mut!((*b).header.size), SIZE as u32);
                    write_volatile(addr_of_mut!((*b).header.next_seq), 1);
                    core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
                    write_volatile(addr_of_mut!((*b).header.ready), 1);
                }
                CACHED_BLOCK.store(addr, Ordering::Release);
                return Ok(Self { block: b, me: None });
            }
            let Some(r) = sys::query(addr) else { return Err(NoBus::NoImports) };
            if !r.writable() || r.base != addr || r.size < SIZE {
                continue; // free (and VirtualAlloc refused it anyway) or someone else's
            }
            let b = addr as *mut Block;
            // A bus being created by another mod right now: wait for its header (briefly).
            for _ in 0..50 {
                // SAFETY: committed read-write memory (checked above).
                let (magic, ready) = unsafe { (read_volatile(addr_of!((*b).header.magic)), read_volatile(addr_of!((*b).header.ready))) };
                if magic != 0 && magic != MAGIC {
                    break;
                }
                if magic == MAGIC && ready == 1 {
                    core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
                    // SAFETY: as above.
                    let version = unsafe { read_volatile(addr_of!((*b).header.version)) };
                    if version != VERSION {
                        break;
                    }
                    CACHED_BLOCK.store(addr, Ordering::Release);
                    return Ok(Self { block: b, me: None });
                }
                sys::sleep_ms(1);
            }
        }
        Err(NoBus::NoAddress)
    }

    /// The bus's address (for the log).
    pub fn address(&self) -> usize {
        self.block as usize
    }

    pub fn lock(&self) -> Locked {
        // SAFETY: the block lives for the process; the lock word is an SRWLOCK.
        unsafe { sys::srw_acquire(addr_of_mut!((*self.block).header.lock)) };
        Locked { block: self.block }
    }

    /// Takes (or takes over) the mod slot named `name`. Returns the slot and its generation.
    pub fn register(&mut self, name: &str, version: &str, call: CallFn, now: u64) -> Option<(usize, u32)> {
        let mut l = self.lock();
        let b = l.block();
        let found = b.mods.iter().position(|m| m.generation != 0 && name_of(&m.name) == name);
        let i = found.or_else(|| b.mods.iter().position(|m| m.generation == 0))?;
        let m = &mut b.mods[i];
        put_name(&mut m.name, name);
        put_name(&mut m.version, version);
        m.generation = m.generation.wrapping_add(1).max(1);
        m.heartbeat_ms = now;
        m.call = call as usize;
        let generation = m.generation;
        drop(l);
        self.me = Some(i);
        // A new copy of a mod doesn't inherit the keys its old copy held.
        self.chord_clear();
        Some((i, generation))
    }

    /// Refreshes our heartbeat (no lock: one aligned 8-byte store).
    pub fn beat(&self, now: u64) {
        if let Some(i) = self.me {
            // SAFETY: our own slot; a reader sees the old or the new value.
            unsafe { write_volatile(addr_of_mut!((*self.block).mods[i].heartbeat_ms), now) };
        }
    }

    /// Replaces all of our exports with `list` (`(kind, name, help)`). Returns how many fit.
    pub fn set_exports(&self, list: &[(u8, &str, &str)]) -> usize {
        let Some(me) = self.me else { return 0 };
        let owner = me as u16 + 1;
        let mut l = self.lock();
        let b = l.block();
        for e in b.exports.iter_mut().filter(|e| e.owner == owner) {
            e.owner = 0;
        }
        let mut n = 0;
        for &(kind, name, help) in list {
            let Some(e) = b.exports.iter_mut().find(|e| e.owner == 0) else { break };
            e.owner = owner;
            e.kind = kind;
            put_name(&mut e.name, name);
            put_name(&mut e.help, help);
            n += 1;
        }
        n
    }

    /// Moves our first export of `kind` ahead of every other mod's export of that kind, so readers
    /// that take the first one in bus order (older mods electing the controller menu host) take
    /// ours. Swaps two slots under the lock; each slot keeps its owner, kind, name and help.
    /// Returns `true` when something moved.
    pub fn promote_export(&self, kind: u8) -> bool {
        let Some(me) = self.me else { return false };
        let owner = me as u16 + 1;
        let mut l = self.lock();
        let b = l.block();
        let Some(mine) = b.exports.iter().position(|e| e.owner == owner && e.kind == kind) else { return false };
        let Some(first) = b.exports.iter().position(|e| e.owner != 0 && e.kind == kind) else { return false };
        if first >= mine {
            return false;
        }
        b.exports.swap(first, mine);
        true
    }

    /// Every export of every mod: `(mod name, kind, export name, help, running)`.
    pub fn exports(&self, now: u64) -> Vec<ExportInfo> {
        let mut l = self.lock();
        let b = l.block();
        let mut out = Vec::new();
        for e in b.exports.iter().filter(|e| e.owner != 0) {
            let Some(m) = b.mods.get(e.owner as usize - 1) else { continue };
            out.push(ExportInfo {
                module: name_of(&m.name).to_string(),
                kind: e.kind,
                name: name_of(&e.name).to_string(),
                help: name_of(&e.help).to_string(),
                running: m.generation != 0 && now.saturating_sub(m.heartbeat_ms) < HEARTBEAT_STALE_MS,
            });
        }
        out
    }

    /// Every mod on the bus: `(name, version, running)`.
    pub fn mods(&self, now: u64) -> Vec<(String, String, bool)> {
        let mut l = self.lock();
        let b = l.block();
        b.mods
            .iter()
            .filter(|m| m.generation != 0)
            .map(|m| (name_of(&m.name).to_string(), name_of(&m.version).to_string(), now.saturating_sub(m.heartbeat_ms) < HEARTBEAT_STALE_MS))
            .collect()
    }

    /// The call entry of the running mod `name` (`None`: unknown, not running, or its code is no
    /// longer mapped).
    pub fn entry(&self, name: &str, now: u64) -> Option<CallFn> {
        let call = {
            let mut l = self.lock();
            let b = l.block();
            let m = b.mods.iter().find(|m| m.generation != 0 && name_of(&m.name) == name)?;
            if now.saturating_sub(m.heartbeat_ms) >= HEARTBEAT_STALE_MS || m.call == 0 {
                return None;
            }
            m.call
        };
        // A mod unloaded by a development tool may have had its memory freed.
        if !sys::query(call).is_some_and(|r| r.executable()) {
            return None;
        }
        // SAFETY: the address a mod registered as its `CallFn`, still executable.
        Some(unsafe { core::mem::transmute::<usize, CallFn>(call) })
    }

    /// The sequence number the next event will get.
    pub fn next_seq(&self) -> u64 {
        let mut l = self.lock();
        l.block().header.next_seq
    }

    /// Posts an event. `false` if the payload is too large or the name doesn't fit.
    pub fn post(&self, name: &str, payload: &[u8]) -> bool {
        if payload.len() > PAYLOAD_LEN || !name_ok(name) {
            return false;
        }
        let sender = self.me.map_or(0, |i| i as u16 + 1);
        let mut l = self.lock();
        let b = l.block();
        let seq = b.header.next_seq;
        let e = &mut b.events[(seq % EVENT_SLOTS as u64) as usize];
        e.seq = seq;
        e.sender = sender;
        e.len = payload.len() as u16;
        put_name(&mut e.name, name);
        e.payload[..payload.len()].copy_from_slice(payload);
        b.header.next_seq = seq + 1;
        true
    }

    /// The events from `*since` on: `(name, sender mod name, payload)`. Advances `*since`; returns
    /// how many were overwritten before they could be read, too.
    pub fn read(&self, since: &mut u64) -> (Vec<RawEvent>, u64) {
        let mut l = self.lock();
        let b = l.block();
        let next = b.header.next_seq;
        let mut lost = 0;
        if next.saturating_sub(*since) > EVENT_SLOTS as u64 {
            lost = next - *since - EVENT_SLOTS as u64;
            *since = next - EVENT_SLOTS as u64;
        }
        let mut out = Vec::new();
        while *since < next {
            let e = &b.events[(*since % EVENT_SLOTS as u64) as usize];
            if e.seq == *since {
                let sender = (e.sender as usize).checked_sub(1).and_then(|i| b.mods.get(i)).map_or("", |m| name_of(&m.name));
                out.push(RawEvent {
                    name: name_of(&e.name).to_string(),
                    sender: sender.to_string(),
                    payload: e.payload[..(e.len as usize).min(PAYLOAD_LEN)].to_vec(),
                });
            }
            *since += 1;
        }
        (out, lost)
    }
}

/// An event as read from the bus.
#[derive(Clone, Debug, PartialEq)]
pub struct RawEvent {
    pub name: String,
    pub sender: String,
    pub payload: Vec<u8>,
}

/// An export as listed by [`Bus::exports`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportInfo {
    pub module: String,
    pub kind: u8,
    pub name: String,
    pub help: String,
    /// Whether its mod is running (has had a hook call lately).
    pub running: bool,
}

// --- Button prompts --------------------------------------------------------------------------------
//
// Which mod shows a context button prompt ("(Square) Kidnap") on which controller button, shared by
// every mod so two of them never show or answer the same button at once. The table sits in the
// bus block's spare room after [`Block`]: mods built before it never read or write there, so the
// bus [`VERSION`] stays 1 and old and new mods keep sharing one bus. Read and written only under
// the header's lock.

/// Where the [`PromptTable`] sits in the bus block.
pub const PROMPT_TABLE_OFFSET: usize = SIZE - 8192;
/// `"VIPRPRM1"`: the table is set up (zeroed memory reads as "not yet").
pub const PROMPT_MAGIC: u64 = u64::from_le_bytes(*b"VIPRPRM1");
pub const PROMPT_SLOTS: usize = 16;
pub const PROMPT_LABEL_LEN: usize = 48;
pub const PROMPT_KEY_LEN: usize = 24;

/// One shown prompt: a mod holding a controller button (and its keyboard binding) until `until_ms`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromptSlot {
    /// Index of the owning [`ModSlot`] plus one (0 = free).
    pub owner: u16,
    /// The controller button, as a code from the mod side (`1..`; 0 = free).
    pub button: u8,
    /// Higher wins; an equal priority leaves the button with the mod already holding it.
    pub priority: u8,
    pub _pad: u32,
    /// The claim lapses at this time (ms, the same clock as heartbeats) unless renewed.
    pub until_ms: u64,
    /// What the prompt says ("Kidnap"), UTF-8, NUL-padded.
    pub label: [u8; PROMPT_LABEL_LEN],
    /// The keyboard binding as written in config files ("E", "Ctrl+K"), or empty.
    pub key: [u8; PROMPT_KEY_LEN],
}

#[repr(C)]
pub struct PromptTable {
    pub magic: u64,
    pub slots: [PromptSlot; PROMPT_SLOTS],
}

const _: () = {
    assert!(core::mem::size_of::<PromptSlot>() == 88);
    assert!(core::mem::size_of::<Block>() <= PROMPT_TABLE_OFFSET);
    // The last 8 bytes of the block hold the in-vehicle word ([`set_player_in_vehicle`]).
    assert!(PROMPT_TABLE_OFFSET + core::mem::size_of::<PromptTable>() <= SIZE - 8);
};

/// A claim for [`PromptTable::claim`].
#[derive(Clone, Copy, Debug)]
pub struct PromptClaim<'a> {
    pub owner: u16,
    pub button: u8,
    pub priority: u8,
    pub label: &'a str,
    pub key: &'a str,
    pub until_ms: u64,
}

/// What [`PromptTable::claim`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimResult {
    /// The claimant holds the button (and its keyboard binding) now.
    Held,
    /// Another mod holds the button, or the same keyboard binding, at an equal or higher priority.
    Taken { by: u16 },
    /// Every slot is in use.
    Full,
}

fn same_key(a: &[u8], b: &str) -> bool {
    let a = name_of(a);
    !a.is_empty() && a.eq_ignore_ascii_case(b)
}

impl PromptTable {
    /// Sets a zeroed table up; `false` if the memory holds something else (a later layout).
    pub fn ready(&mut self) -> bool {
        if self.magic == 0 {
            self.slots = [PromptSlot::zeroed(); PROMPT_SLOTS];
            self.magic = PROMPT_MAGIC;
        }
        self.magic == PROMPT_MAGIC
    }

    fn expire(&mut self, now: u64) {
        for s in self.slots.iter_mut().filter(|s| s.owner != 0 && s.until_ms <= now) {
            *s = PromptSlot::zeroed();
        }
    }

    /// Takes or renews a claim on a button. A claim of higher priority than every other live claim
    /// on that button or keyboard binding evicts them; an equal one loses to the holder, so a prompt
    /// on screen doesn't flip between two mods. A mod holds at most one prompt per button: a new
    /// claim on the same button replaces its label.
    pub fn claim(&mut self, c: &PromptClaim<'_>, now: u64) -> ClaimResult {
        self.expire(now);
        let clashes = |s: &PromptSlot| s.owner != 0 && s.owner != c.owner && (s.button == c.button || same_key(&s.key, c.key));
        if let Some(s) = self.slots.iter().find(|s| clashes(s) && s.priority >= c.priority) {
            return ClaimResult::Taken { by: s.owner };
        }
        for s in self.slots.iter_mut().filter(|s| clashes(s)) {
            *s = PromptSlot::zeroed();
        }
        let at = self.slots.iter().position(|s| s.owner == c.owner && s.button == c.button).or_else(|| self.slots.iter().position(|s| s.owner == 0));
        let Some(at) = at else { return ClaimResult::Full };
        let s = &mut self.slots[at];
        *s = PromptSlot::zeroed();
        s.owner = c.owner;
        s.button = c.button;
        s.priority = c.priority;
        s.until_ms = c.until_ms;
        put_name(&mut s.label, c.label);
        put_name(&mut s.key, c.key);
        ClaimResult::Held
    }

    /// Whether `owner` holds `button` at `now`.
    pub fn holds(&self, owner: u16, button: u8, now: u64) -> bool {
        self.slots.iter().any(|s| s.owner == owner && s.button == button && s.until_ms > now)
    }

    /// Gives a button up. Returns whether `owner` held it.
    pub fn release(&mut self, owner: u16, button: u8) -> bool {
        let mut found = false;
        for s in self.slots.iter_mut().filter(|s| s.owner == owner && s.button == button) {
            *s = PromptSlot::zeroed();
            found = true;
        }
        found
    }

    /// Gives up every button `owner` holds (the mod is stopping).
    pub fn release_owner(&mut self, owner: u16) {
        for s in self.slots.iter_mut().filter(|s| s.owner == owner) {
            *s = PromptSlot::zeroed();
        }
    }

    /// The live claims, highest priority first (then by button).
    pub fn live(&self, now: u64) -> Vec<PromptSlot> {
        let mut v: Vec<PromptSlot> = self.slots.iter().filter(|s| s.owner != 0 && s.until_ms > now).copied().collect();
        v.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.button.cmp(&b.button)));
        v
    }
}

impl PromptSlot {
    pub const fn zeroed() -> Self {
        Self { owner: 0, button: 0, priority: 0, _pad: 0, until_ms: 0, label: [0; PROMPT_LABEL_LEN], key: [0; PROMPT_KEY_LEN] }
    }

    pub fn label(&self) -> &str {
        name_of(&self.label)
    }

    pub fn key(&self) -> &str {
        name_of(&self.key)
    }
}

impl Bus {
    /// Our owner id in the prompt table (our mod slot plus one), once registered.
    pub fn owner_id(&self) -> Option<u16> {
        self.me.map(|i| i as u16 + 1)
    }

    /// Runs `f` on the shared prompt table, under the bus lock. `None` if the table's memory holds
    /// something else.
    pub fn with_prompts<R>(&self, f: impl FnOnce(&mut PromptTable) -> R) -> Option<R> {
        let _l = self.lock();
        // SAFETY: the table lies inside the committed bus block (checked at compile time) and is
        // only touched under the lock we hold.
        let t = unsafe { &mut *((self.block as usize + PROMPT_TABLE_OFFSET) as *mut PromptTable) };
        t.ready().then(|| f(t))
    }
}

// --- Chord mask ------------------------------------------------------------------------------------
//
// The keys a mod's hotkey chord is holding: when a chord fires (Ctrl+F9), the SDK marks its key and
// modifiers here, and clears each one as it is released. An input mod such as Keyboard & Mouse
// reads the union and ignores those keys while they are held, so a hotkey's Ctrl doesn't also
// dive. Like the prompt table, it sits in the bus block's spare room: mods built before it never
// read or write there, so the bus [`VERSION`] stays 1.
//
// One row per mod slot, written only by that mod (with atomic ors/ands, so a mod hooked on several
// threads stays consistent) and read lock-free by everyone. A row whose mod stops refreshing it
// (crashed, unloaded without clearing) lapses after [`CHORD_STALE_MS`].

/// Where the [`ChordTable`] sits in the bus block.
pub const CHORD_TABLE_OFFSET: usize = SIZE - 6144;
/// `"VIPRCHM1"`: the table is set up (zeroed memory reads as "not yet").
pub const CHORD_MAGIC: u64 = u64::from_le_bytes(*b"VIPRCHM1");
/// A row not refreshed for this long is ignored by readers.
pub const CHORD_STALE_MS: u64 = 2000;

/// One mod's held chord keys: a 256-bit Win32 virtual-key set, and when the mod last refreshed it.
#[repr(C)]
pub struct ChordRow {
    pub vks: [u64; 4],
    pub stamp_ms: u64,
    pub _reserved: [u64; 3],
}

#[repr(C)]
pub struct ChordTable {
    pub magic: u64,
    pub _reserved: [u64; 7],
    pub rows: [ChordRow; MOD_SLOTS],
}

const _: () = {
    assert!(core::mem::size_of::<ChordRow>() == 64);
    assert!(PROMPT_TABLE_OFFSET + core::mem::size_of::<PromptTable>() <= CHORD_TABLE_OFFSET);
    assert!(CHORD_TABLE_OFFSET + core::mem::size_of::<ChordTable>() <= SIZE - 8);
    assert!(CHORD_TABLE_OFFSET.is_multiple_of(64));
};

/// The virtual-key codes a key stands for in the mask: a modifier also marks its left and right
/// codes (`VK_LCONTROL`/`VK_RCONTROL`...), since input mods read those.
pub fn chord_vks(vk: u8) -> &'static [u8] {
    match vk {
        0x10 => &[0x10, 0xA0, 0xA1],
        0x11 => &[0x11, 0xA2, 0xA3],
        0x12 => &[0x12, 0xA4, 0xA5],
        0xA0 | 0xA1 => &[0x10, 0xA0, 0xA1],
        0xA2 | 0xA3 => &[0x11, 0xA2, 0xA3],
        0xA4 | 0xA5 => &[0x12, 0xA4, 0xA5],
        _ => &[],
    }
}

fn vk_bits(vks: &[u8]) -> [u64; 4] {
    let mut bits = [0u64; 4];
    for &vk in vks {
        let side = chord_vks(vk);
        let all: &[u8] = if side.is_empty() { core::slice::from_ref(&vk) } else { side };
        for &v in all {
            bits[(v >> 6) as usize] |= 1u64 << (v & 63);
        }
    }
    bits
}

/// Sets up a zeroed table (racing mods agree: compare-exchange). `false` if the memory holds
/// something else.
///
/// # Safety
/// `t` points at the table's place in a live bus block.
unsafe fn chord_ready(t: *mut ChordTable) -> bool {
    let m = AtomicU64::from_ptr(addr_of_mut!((*t).magic));
    match m.compare_exchange(0, CHORD_MAGIC, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => true,
        Err(v) => v == CHORD_MAGIC,
    }
}

/// Marks `vks` as held by mod slot `row` at `now`.
///
/// # Safety
/// As [`chord_ready`].
pub unsafe fn chord_mark_at(t: *mut ChordTable, row: usize, vks: &[u8], now: u64) {
    if row >= MOD_SLOTS || !chord_ready(t) {
        return;
    }
    let r = addr_of_mut!((*t).rows[row]);
    for (w, b) in vk_bits(vks).into_iter().enumerate() {
        if b != 0 {
            AtomicU64::from_ptr(addr_of_mut!((*r).vks[w])).fetch_or(b, Ordering::AcqRel);
        }
    }
    AtomicU64::from_ptr(addr_of_mut!((*r).stamp_ms)).store(now, Ordering::Release);
}

/// Clears every key of mod slot `row` that `down` says is no longer held, and refreshes the row's
/// stamp while anything is left. Returns whether the row still holds keys.
///
/// # Safety
/// As [`chord_ready`].
pub unsafe fn chord_refresh_at(t: *mut ChordTable, row: usize, down: &dyn Fn(u8) -> bool, now: u64) -> bool {
    if row >= MOD_SLOTS || read_volatile(addr_of!((*t).magic)) != CHORD_MAGIC {
        return false;
    }
    let r = addr_of_mut!((*t).rows[row]);
    let mut any = false;
    for w in 0..4 {
        let a = AtomicU64::from_ptr(addr_of_mut!((*r).vks[w]));
        let bits = a.load(Ordering::Acquire);
        if bits == 0 {
            continue;
        }
        let mut gone = 0u64;
        for i in 0..64 {
            if bits & (1u64 << i) == 0 {
                continue;
            }
            let vk = (w * 64 + i) as u8;
            // A modifier counts as held while either side (or the generic code) is down, and its
            // codes are cleared together.
            let side = chord_vks(vk);
            let held = if side.is_empty() { down(vk) } else { side.iter().any(|&v| down(v)) };
            if !held {
                gone |= 1u64 << i;
            }
        }
        if gone != 0 {
            a.fetch_and(!gone, Ordering::AcqRel);
        }
        any |= bits & !gone != 0;
    }
    if any {
        AtomicU64::from_ptr(addr_of_mut!((*r).stamp_ms)).store(now, Ordering::Release);
    }
    any
}

/// Drops every key of mod slot `row` (the mod is stopping, or a new copy took the slot).
///
/// # Safety
/// As [`chord_ready`].
pub unsafe fn chord_clear_at(t: *mut ChordTable, row: usize) {
    if row >= MOD_SLOTS || read_volatile(addr_of!((*t).magic)) != CHORD_MAGIC {
        return;
    }
    let r = addr_of_mut!((*t).rows[row]);
    for w in 0..4 {
        AtomicU64::from_ptr(addr_of_mut!((*r).vks[w])).store(0, Ordering::Release);
    }
}

/// The union of every live row at `now`: bit `vk & 63` of word `vk >> 6` is set when `vk` is held
/// by a fired chord.
///
/// # Safety
/// As [`chord_ready`].
pub unsafe fn chord_mask_at(t: *const ChordTable, now: u64) -> [u64; 4] {
    let mut out = [0u64; 4];
    if read_volatile(addr_of!((*t).magic)) != CHORD_MAGIC {
        return out;
    }
    let t = t as *mut ChordTable;
    for row in 0..MOD_SLOTS {
        let r = addr_of_mut!((*t).rows[row]);
        let stamp = AtomicU64::from_ptr(addr_of_mut!((*r).stamp_ms)).load(Ordering::Acquire);
        if stamp == 0 || now.saturating_sub(stamp) > CHORD_STALE_MS {
            continue;
        }
        for (w, o) in out.iter_mut().enumerate() {
            *o |= AtomicU64::from_ptr(addr_of_mut!((*r).vks[w])).load(Ordering::Acquire);
        }
    }
    out
}

fn chord_table() -> Option<*mut ChordTable> {
    cached_block().map(|b| (b as usize + CHORD_TABLE_OFFSET) as *mut ChordTable)
}

/// The keys held by any mod's fired hotkey chord at `now` (see [`chord_mask_at`]). All zero
/// without a bus.
pub fn chord_held_mask(now: u64) -> [u64; 4] {
    // SAFETY: the table lies inside the committed bus block (checked at compile time).
    chord_table().map_or([0; 4], |t| unsafe { chord_mask_at(t, now) })
}

/// Whether virtual key `vk` is held by any mod's fired hotkey chord at `now`.
pub fn chord_held(vk: u8, now: u64) -> bool {
    chord_held_mask(now)[(vk >> 6) as usize] & (1u64 << (vk & 63)) != 0
}

impl Bus {
    fn chord_table(&self) -> *mut ChordTable {
        (self.block as usize + CHORD_TABLE_OFFSET) as *mut ChordTable
    }

    /// Marks `vks` (a fired chord's key and modifiers) as held by this mod.
    pub fn chord_mark(&self, vks: &[u8], now: u64) {
        if let Some(me) = self.me {
            // SAFETY: the table lies inside the committed bus block.
            unsafe { chord_mark_at(self.chord_table(), me, vks, now) }
        }
    }

    /// Clears this mod's chord keys that are no longer down; see [`chord_refresh_at`].
    pub fn chord_refresh(&self, down: &dyn Fn(u8) -> bool, now: u64) -> bool {
        // SAFETY: as above.
        self.me.is_some_and(|me| unsafe { chord_refresh_at(self.chord_table(), me, down, now) })
    }

    /// Drops all of this mod's chord keys.
    pub fn chord_clear(&self) {
        if let Some(me) = self.me {
            // SAFETY: as above.
            unsafe { chord_clear_at(self.chord_table(), me) }
        }
    }
}

// --- Values ----------------------------------------------------------------------------------------

/// One argument of an event, an export call or a command.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Vec3(Vec3),
}

impl Value {
    /// The value as a whole number (an integral float counts).
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Value::Int(i) => Some(i),
            Value::Float(f) if f.abs() < 9.0e15 && (f as i64) as f64 == f => Some(f as i64),
            _ => None,
        }
    }
    /// The value as a number (an integer counts).
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Value::Int(i) => Some(i as f64),
            Value::Float(f) => Some(f),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Value::Bool(b) => Some(b),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_vec3(&self) -> Option<Vec3> {
        match *self {
            Value::Vec3(v) => Some(v),
            _ => None,
        }
    }

    /// Reads a console word: an integer (`0x` hex too), a number, `true`/`false`, or else text.
    pub fn parse_word(w: &str) -> Value {
        if let Ok(i) = w.parse::<i64>() {
            return Value::Int(i);
        }
        if let Some(h) = w.strip_prefix("0x").or_else(|| w.strip_prefix("0X")) {
            if let Ok(i) = u64::from_str_radix(h, 16) {
                return Value::Int(i as i64);
            }
        }
        if let Ok(f) = w.parse::<f64>() {
            if f.is_finite() && w.bytes().any(|b| b.is_ascii_digit()) {
                return Value::Float(f);
            }
        }
        match w {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => Value::Str(w.to_string()),
        }
    }
}

impl core::fmt::Display for Value {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Str(s) => f.write_str(s),
            Value::Vec3(v) => write!(f, "({:.2}, {:.2}, {:.2})", v.x, v.y, v.z),
        }
    }
}

macro_rules! value_from {
    ($($t:ty => $v:ident $(as $c:ty)?),* $(,)?) => {
        $(impl From<$t> for Value {
            fn from(x: $t) -> Self { Value::$v(x $(as $c)?) }
        })*
    };
}
value_from!(i64 => Int, i32 => Int as i64, u32 => Int as i64, u16 => Int as i64, u8 => Int as i64, f64 => Float, f32 => Float as f64, bool => Bool, String => Str, Vec3 => Vec3);

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Str(s.to_string())
    }
}

impl From<usize> for Value {
    fn from(x: usize) -> Self {
        Value::Int(x as i64)
    }
}

/// Arguments: a list of [`Value`]s.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Args(pub Vec<Value>);

const TAG_INT: u8 = 1;
const TAG_FLOAT: u8 = 2;
const TAG_BOOL: u8 = 3;
const TAG_STR: u8 = 4;
const TAG_VEC3: u8 = 5;

impl Args {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    /// Adds a value (builder style).
    pub fn with(mut self, v: impl Into<Value>) -> Self {
        self.0.push(v.into());
        self
    }

    pub fn push(&mut self, v: impl Into<Value>) {
        self.0.push(v.into());
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn get(&self, i: usize) -> Option<&Value> {
        self.0.get(i)
    }
    pub fn int(&self, i: usize) -> Option<i64> {
        self.get(i)?.as_i64()
    }
    pub fn float(&self, i: usize) -> Option<f64> {
        self.get(i)?.as_f64()
    }
    pub fn bool(&self, i: usize) -> Option<bool> {
        self.get(i)?.as_bool()
    }
    pub fn str(&self, i: usize) -> Option<&str> {
        self.get(i)?.as_str()
    }
    pub fn vec3(&self, i: usize) -> Option<Vec3> {
        self.get(i)?.as_vec3()
    }
    pub fn iter(&self) -> impl Iterator<Item = &Value> {
        self.0.iter()
    }

    /// Splits a console line's arguments on spaces, reading each word with [`Value::parse_word`].
    pub fn parse_words(line: &str) -> Self {
        Self(line.split_whitespace().map(Value::parse_word).collect())
    }

    /// The byte encoding mods exchange: per value a tag byte, then i64 / f64 (8 bytes LE), a bool
    /// byte, a string (u16 LE length, UTF-8) or a position (3 × f32 LE).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for v in &self.0 {
            match v {
                Value::Int(i) => {
                    out.push(TAG_INT);
                    out.extend_from_slice(&i.to_le_bytes());
                }
                Value::Float(f) => {
                    out.push(TAG_FLOAT);
                    out.extend_from_slice(&f.to_le_bytes());
                }
                Value::Bool(b) => out.extend_from_slice(&[TAG_BOOL, *b as u8]),
                Value::Str(s) => {
                    let mut n = s.len().min(u16::MAX as usize);
                    while !s.is_char_boundary(n) {
                        n -= 1;
                    }
                    out.push(TAG_STR);
                    out.extend_from_slice(&(n as u16).to_le_bytes());
                    out.extend_from_slice(&s.as_bytes()[..n]);
                }
                Value::Vec3(p) => {
                    out.push(TAG_VEC3);
                    for c in [p.x, p.y, p.z] {
                        out.extend_from_slice(&c.to_le_bytes());
                    }
                }
            }
        }
        out
    }

    /// Reads [`Args::encode`]'s bytes back; `None` if they are malformed.
    pub fn decode(mut b: &[u8]) -> Option<Self> {
        fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
            if b.len() < n {
                return None;
            }
            let (h, t) = b.split_at(n);
            *b = t;
            Some(h)
        }
        let mut out = Vec::new();
        while let Some(&tag) = b.first() {
            b = &b[1..];
            out.push(match tag {
                TAG_INT => Value::Int(i64::from_le_bytes(take(&mut b, 8)?.try_into().ok()?)),
                TAG_FLOAT => Value::Float(f64::from_le_bytes(take(&mut b, 8)?.try_into().ok()?)),
                TAG_BOOL => Value::Bool(take(&mut b, 1)?[0] != 0),
                TAG_STR => {
                    let n = u16::from_le_bytes(take(&mut b, 2)?.try_into().ok()?) as usize;
                    Value::Str(core::str::from_utf8(take(&mut b, n)?).ok()?.to_string())
                }
                TAG_VEC3 => {
                    let p = take(&mut b, 12)?;
                    let f = |i: usize| f32::from_le_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]);
                    Value::Vec3(Vec3::new(f(0), f(4), f(8)))
                }
                _ => return None,
            });
        }
        Some(Self(out))
    }
}

impl core::fmt::Display for Args {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (i, v) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{v}")?;
        }
        Ok(())
    }
}

impl<T: Into<Value>> FromIterator<T> for Args {
    fn from_iter<I: IntoIterator<Item = T>>(it: I) -> Self {
        Self(it.into_iter().map(Into::into).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_round_trip() {
        let a = Args::new().with(-5i64).with(2.5f64).with(true).with("héllo").with(Vec3::new(1.0, 2.0, 3.0)).with(7u32);
        let b = Args::decode(&a.encode()).unwrap();
        assert_eq!(a, b);
        assert_eq!(b.int(0), Some(-5));
        assert_eq!(b.float(1), Some(2.5));
        assert_eq!(b.int(1), None);
        assert_eq!(b.float(5), Some(7.0), "an integer reads as a number");
        assert_eq!(b.str(3), Some("héllo"));
        assert_eq!(b.vec3(4), Some(Vec3::new(1.0, 2.0, 3.0)));
        assert_eq!(Args::decode(&[]).unwrap(), Args::new());
        assert!(Args::decode(&[9]).is_none());
        assert!(Args::decode(&[TAG_STR, 5, 0, b'a']).is_none());
        assert!(Args::decode(&[TAG_INT, 1, 2]).is_none());
    }

    #[test]
    fn console_words() {
        let a = Args::parse_words("  tp -12.5 30 home true 1e3x ");
        assert_eq!(
            a.0,
            vec![
                Value::Str("tp".into()),
                Value::Float(-12.5),
                Value::Int(30),
                Value::Str("home".into()),
                Value::Bool(true),
                Value::Str("1e3x".into())
            ]
        );
        assert_eq!(Value::parse_word("inf"), Value::Str("inf".into()));
        assert_eq!(Value::parse_word("0xA4D3299C"), Value::Int(0xA4D3_299C));
        assert_eq!(Value::parse_word("0xzz"), Value::Str("0xzz".into()));
        assert_eq!(Value::parse_word("nan"), Value::Str("nan".into()));
        assert_eq!(a.to_string(), "tp -12.5 30 home true 1e3x");
    }

    #[test]
    fn names() {
        let mut f = [0u8; 8];
        put_name(&mut f, "abcdefghij");
        assert_eq!(name_of(&f), "abcdefg");
        put_name(&mut f, "aé");
        assert_eq!(name_of(&f), "aé");
        put_name(&mut f, "abcdefé");
        assert_eq!(name_of(&f), "abcdef", "cut at a character boundary");
        assert!(name_ok("x") && !name_ok("") && !name_ok(&"x".repeat(NAME_LEN)));
    }

    /// The bus logic on plain memory (no OS): registration, exports, the event ring.
    #[test]
    fn ring_and_slots_on_plain_memory() {
        // A heap block stands in for the committed memory; the lock calls are no-ops on the host.
        let mut mem: Vec<u64> = alloc::vec![0; SIZE / 8];
        let b = mem.as_mut_ptr() as *mut Block;
        unsafe {
            (*b).header.magic = MAGIC;
            (*b).header.version = VERSION;
            (*b).header.next_seq = 1;
            (*b).header.ready = 1;
        }
        unsafe extern "C" fn nothing(_: u32, _: *const u8, _: usize, _: *const u8, _: usize, _: *mut u8, _: usize, _: *mut usize) -> i32 {
            0
        }
        let mut a = Bus { block: b, me: None };
        let mut c = Bus { block: b, me: None };
        assert_eq!(a.register("mod_a", "1.0", nothing, 100), Some((0, 1)));
        assert_eq!(c.register("mod_c", "2.0", nothing, 100), Some((1, 1)));
        assert_eq!(a.register("mod_a", "1.1", nothing, 200), Some((0, 2)), "a new copy takes over");
        assert_eq!(a.set_exports(&[(KIND_EXPORT, "count", "how many"), (KIND_COMMAND, "tp", "x y z")]), 2);
        assert_eq!(c.set_exports(&[(KIND_EXPORT, "ping", "")]), 1);
        assert_eq!(a.set_exports(&[(KIND_EXPORT, "count", "how many")]), 1, "replaces, doesn't add");
        assert_eq!(c.set_exports(&[(KIND_EXPORT, "ping", ""), (KIND_MENU, "menu_c", "C")]), 2);
        assert!(!a.promote_export(KIND_MENU), "no menu of ours");
        assert_eq!(a.set_exports(&[(KIND_EXPORT, "count", "how many"), (KIND_MENU, "menu_a", "A")]), 2);
        let menus = |b: &Bus| b.exports(1000).into_iter().filter(|e| e.kind == KIND_MENU).map(|e| e.module).collect::<Vec<_>>();
        assert_eq!(menus(&a), ["mod_c", "mod_a"], "c listed its menu first");
        assert!(a.promote_export(KIND_MENU));
        assert_eq!(menus(&a), ["mod_a", "mod_c"], "ours first now");
        assert!(!a.promote_export(KIND_MENU), "already first");
        assert_eq!(c.exports(1000).iter().filter(|e| e.module == "mod_c").count(), 2, "c keeps both exports");
        assert_eq!(c.set_exports(&[(KIND_EXPORT, "ping", "")]), 1);
        assert_eq!(a.set_exports(&[(KIND_EXPORT, "count", "how many")]), 1);
        let ex = a.exports(1000);
        assert_eq!(ex.len(), 2);
        assert!(ex.iter().any(|e| e.module == "mod_a" && e.name == "count" && e.help == "how many" && e.running));
        assert!(!a.exports(100_000).iter().any(|e| e.running), "stale heartbeats");
        let mods = a.mods(1000);
        assert_eq!(mods[0], ("mod_a".into(), "1.1".into(), true));

        let mut seen = a.next_seq();
        assert!(c.post("hello", &Args::new().with(1i64).encode()));
        assert!(!c.post("big", &[0; PAYLOAD_LEN + 1]));
        let (ev, lost) = a.read(&mut seen);
        assert_eq!(lost, 0);
        assert_eq!(ev.len(), 1);
        assert_eq!((ev[0].name.as_str(), ev[0].sender.as_str()), ("hello", "mod_c"));
        assert_eq!(Args::decode(&ev[0].payload).unwrap().int(0), Some(1));
        for i in 0..(EVENT_SLOTS + 10) {
            assert!(a.post("n", &[TAG_INT, i as u8, 0, 0, 0, 0, 0, 0, 0]));
        }
        let (ev, lost) = c.read(&mut seen);
        assert_eq!(lost, 10);
        assert_eq!(ev.len(), EVENT_SLOTS);
        assert_eq!(ev[0].payload[1], 10, "the oldest left in the ring");
        assert_eq!(a.read(&mut seen).0.len(), 0);
    }

    #[test]
    fn menu_block_and_raw_pad_packing() {
        assert_eq!(unpack_raw_pad_state(0, 1000), None);
        let packed = pack_raw_pad_state(0x1001, 5000);
        assert_eq!(unpack_raw_pad_state(packed, 5000), Some(0x1001));
        assert_eq!(unpack_raw_pad_state(packed, 5000 + RAW_PAD_STALE_MS), Some(0x1001));
        assert_eq!(unpack_raw_pad_state(packed, 5000 + RAW_PAD_STALE_MS + 1), None);

        // Exercise atomic menu_block_until_ms + raw_pad_state directly on a Bus header.
        let mut mem: Vec<u64> = alloc::vec![0; SIZE / 8];
        let b = mem.as_mut_ptr() as *mut Block;
        unsafe {
            let slot = AtomicU64::from_ptr(addr_of_mut!((*b).header.menu_block_until_ms));
            slot.fetch_max(1200, Ordering::AcqRel);
            slot.fetch_max(900, Ordering::AcqRel);
            assert_eq!(slot.load(Ordering::Acquire), 1200);
            slot.fetch_max(1500, Ordering::AcqRel);
            assert_eq!(slot.load(Ordering::Acquire), 1500);
        }
    }

    fn claim<'a>(owner: u16, button: u8, priority: u8, label: &'a str, key: &'a str, until_ms: u64) -> PromptClaim<'a> {
        PromptClaim { owner, button, priority, label, key, until_ms }
    }

    #[test]
    fn prompt_arbitration() {
        let mut mem: Vec<u64> = alloc::vec![0; SIZE / 8];
        let b = mem.as_mut_ptr() as *mut Block;
        let bus = Bus { block: b, me: Some(2) };
        assert_eq!(bus.owner_id(), Some(3));
        let r = bus.with_prompts(|t| {
            // Square for mod 1; mod 2 asks for Square at the same priority: the holder keeps it.
            assert_eq!(t.claim(&claim(1, 7, 50, "Kidnap", "E", 1000), 0), ClaimResult::Held);
            assert_eq!(t.claim(&claim(2, 7, 50, "Rob", "R", 1000), 0), ClaimResult::Taken { by: 1 });
            // Another button, but the same keyboard key (any case): taken too.
            assert_eq!(t.claim(&claim(2, 9, 50, "Stash", "e", 1000), 0), ClaimResult::Taken { by: 1 });
            assert_eq!(t.claim(&claim(2, 9, 50, "Open Stash", "L", 1000), 0), ClaimResult::Held);
            // Renewing replaces the label and keeps one slot per (mod, button).
            assert_eq!(t.claim(&claim(1, 7, 50, "Kidnap driver", "E", 2000), 500), ClaimResult::Held);
            let live = t.live(600);
            assert_eq!(live.len(), 2);
            assert_eq!(live.iter().find(|s| s.owner == 1).unwrap().label(), "Kidnap driver");
            // A higher priority evicts the holder.
            assert_eq!(t.claim(&claim(2, 7, 90, "Rob", "R", 2000), 600), ClaimResult::Held);
            assert!(!t.holds(1, 7, 600) && t.holds(2, 7, 600));
            assert_eq!(t.live(600)[0].label(), "Rob", "highest priority first");
            // Claims lapse: mod 1 gets Square back once mod 2's claim has run out.
            assert_eq!(t.claim(&claim(1, 7, 10, "Kidnap", "E", 3000), 2000), ClaimResult::Held);
            assert!(t.release(1, 7) && !t.release(1, 7));
            t.release_owner(2);
            assert!(t.live(0).is_empty());
            for i in 0..PROMPT_SLOTS as u8 {
                assert_eq!(t.claim(&claim(1, i + 1, 1, "x", "", 9000), 0), ClaimResult::Held);
            }
            assert_eq!(t.claim(&claim(2, 99, 1, "y", "", 9000), 0), ClaimResult::Full);
            // Empty keys never clash.
            assert_eq!(t.live(0).len(), PROMPT_SLOTS);
        });
        assert!(r.is_some());
        // Memory that holds something else is left alone.
        unsafe { *((b as usize + PROMPT_TABLE_OFFSET) as *mut u64) = 0x1234 };
        assert!(bus.with_prompts(|_| ()).is_none());
    }

    #[test]
    fn chord_mask_rows() {
        let mut mem: Vec<u64> = alloc::vec![0; SIZE / 8];
        let b = mem.as_mut_ptr() as *mut Block;
        let t = (b as usize + CHORD_TABLE_OFFSET) as *mut ChordTable;
        unsafe {
            assert_eq!(chord_mask_at(t, 0), [0; 4], "zeroed: nothing held");
            assert!(!chord_refresh_at(t, 0, &|_| false, 0), "refresh before set-up is a no-op");
            // Mod 0 fires Ctrl+F9 (VK_CONTROL 0x11, F9 0x78); mod 1 fires Ctrl+K (0x4B).
            chord_mark_at(t, 0, &[0x11, 0x78], 100);
            chord_mark_at(t, 1, &[0x11, 0x4B], 100);
            let has = |m: [u64; 4], vk: u8| m[(vk >> 6) as usize] & (1u64 << (vk & 63)) != 0;
            let m = chord_mask_at(t, 100);
            for vk in [0x11, 0xA2, 0xA3, 0x78, 0x4B] {
                assert!(has(m, vk), "{vk:#x}");
            }
            assert!(!has(m, 0x10) && !has(m, 0xA0), "Shift untouched");
            // F9 released, Ctrl (left side) still down: mod 0 keeps only Ctrl.
            let ctrl_only = |vk: u8| vk == 0xA2;
            assert!(chord_refresh_at(t, 0, &ctrl_only, 150));
            let m = chord_mask_at(t, 150);
            assert!(!has(m, 0x78) && has(m, 0xA2));
            // Ctrl released: mod 0 is empty, but mod 1 still holds Ctrl until it sees the release.
            assert!(!chord_refresh_at(t, 0, &|_| false, 200));
            assert!(has(chord_mask_at(t, 200), 0xA3));
            assert!(!chord_refresh_at(t, 1, &|_| false, 200));
            assert_eq!(chord_mask_at(t, 200), [0; 4]);
            // A row whose mod stops refreshing lapses.
            chord_mark_at(t, 2, &[0x12], 1000);
            assert!(has(chord_mask_at(t, 1000 + CHORD_STALE_MS), 0xA4));
            assert_eq!(chord_mask_at(t, 1001 + CHORD_STALE_MS), [0; 4]);
            chord_clear_at(t, 2);
            chord_mark_at(t, MOD_SLOTS, &[0x41], 5000); // out of range: ignored
            assert_eq!(chord_mask_at(t, 5000), [0; 4]);
        }
        // A new copy of a mod starts with an empty row.
        unsafe extern "C" fn nothing(_: u32, _: *const u8, _: usize, _: *const u8, _: usize, _: *mut u8, _: usize, _: *mut usize) -> i32 {
            0
        }
        let mut a = Bus { block: b, me: None };
        a.register("mod_a", "1", nothing, 10);
        a.chord_mark(&[0x41], 10);
        assert!(chord_held_in(t, 0x41, 10));
        a.register("mod_a", "2", nothing, 20);
        assert!(!chord_held_in(t, 0x41, 20));
        // Memory holding something else is left alone and reads as nothing held.
        unsafe {
            *(t as *mut u64) = 0x1234;
            chord_mark_at(t, 0, &[0x41], 30);
            assert_eq!(chord_mask_at(t, 30), [0; 4]);
            assert_eq!(*(t as *const u64), 0x1234);
        }
    }

    fn chord_held_in(t: *mut ChordTable, vk: u8, now: u64) -> bool {
        unsafe { chord_mask_at(t, now)[(vk >> 6) as usize] & (1u64 << (vk & 63)) != 0 }
    }
}
