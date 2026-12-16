//! Calling the game's script command handlers directly.
//!
//! Each script command the game offers its scripts is a handler `void handler(Ctx*)` (see
//! [`viper_layout::game::command_ctx`] for the context). VIper builds the context the way the
//! script VM does: a buffer of 8-byte argument slots, a buffer for the result, and the two counts.
//!
//! **Threads and locks.** A handler takes the game's script lock itself, for its own duration
//! only; nothing else in the game holds that lock, so a call from VIper's home thread waits at
//! most for one other command to finish. The commands VIper wraps read no script-thread state
//! (no "current script" thread-local), which is why they are safe outside a script. Commands that
//! act on behalf of a script (creating or deleting script-owned entities, script events) are not
//! wrapped: without a current script they do nothing or are unsafe.
//!
//! **Arguments.** Integers, floats and booleans take the low bytes of one slot (the rest zero), a
//! vector or an entity handle two slots. A string is a pointer to NUL-terminated UTF-8 that must
//! outlive the call.

use crate::link::game_addr;
use crate::math::Vec3;
use viper_layout::game as g;
use viper_layout::Command;

/// Most argument slots a call can pass.
pub const MAX_ARGS: usize = 32;
/// Most result slots a call can take.
pub const MAX_RESULT: usize = 8;

/// The game's own 16-byte handle for an entity: what its script commands take and return (all
/// zero: no entity).
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Handle(pub [u64; 2]);

impl Handle {
    /// The "no entity" handle.
    pub const NONE: Handle = Handle([0, 0]);
    pub fn is_none(&self) -> bool {
        self.0[0] == 0
    }
}

/// The argument slots of one call.
#[repr(C, align(16))]
#[derive(Clone)]
pub struct Args {
    slots: [u64; MAX_ARGS],
    len: usize,
}

impl Default for Args {
    fn default() -> Self {
        Self::new()
    }
}

impl Args {
    pub const fn new() -> Self {
        Self { slots: [0; MAX_ARGS], len: 0 }
    }

    /// The slots pushed so far.
    pub fn slots(&self) -> &[u64] {
        &self.slots[..self.len]
    }

    /// Appends raw slots. Panics past [`MAX_ARGS`] (a programming error in a wrapper).
    pub fn push_slots(&mut self, v: &[u64]) -> &mut Self {
        assert!(self.len + v.len() <= MAX_ARGS, "too many command arguments");
        self.slots[self.len..self.len + v.len()].copy_from_slice(v);
        self.len += v.len();
        self
    }

    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.push_slots(&[v])
    }
    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.u64(v as u32 as u64)
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.u64(v as u64)
    }
    pub fn f32(&mut self, v: f32) -> &mut Self {
        self.u64(v.to_bits() as u64)
    }
    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.u64(v as u64)
    }
    /// A pointer (to a buffer the command reads or writes, or a NUL-terminated string).
    pub fn ptr<T>(&mut self, p: *const T) -> &mut Self {
        self.u64(p as usize as u64)
    }
    pub fn vec3(&mut self, v: Vec3) -> &mut Self {
        self.push_slots(&vec3_slots(v))
    }
    pub fn handle(&mut self, h: Handle) -> &mut Self {
        self.push_slots(&h.0)
    }
}

/// `x, y, z, 0` as four `f32`s in two slots.
pub fn vec3_slots(v: Vec3) -> [u64; 2] {
    [
        v.x.to_bits() as u64 | (v.y.to_bits() as u64) << 32,
        v.z.to_bits() as u64,
    ]
}

/// The result slots of one call.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Results(pub [u64; MAX_RESULT]);

impl Results {
    pub fn u64(&self) -> u64 {
        self.0[0]
    }
    pub fn i32(&self) -> i32 {
        self.0[0] as u32 as i32
    }
    pub fn u32(&self) -> u32 {
        self.0[0] as u32
    }
    pub fn f32(&self) -> f32 {
        f32::from_bits(self.0[0] as u32)
    }
    pub fn bool(&self) -> bool {
        self.0[0] as u32 != 0
    }
    pub fn vec3(&self) -> Vec3 {
        let (a, b) = (self.0[0], self.0[1]);
        Vec3::new(f32::from_bits(a as u32), f32::from_bits((a >> 32) as u32), f32::from_bits(b as u32))
    }
    pub fn handle(&self) -> Handle {
        Handle([self.0[0], self.0[1]])
    }
}

#[repr(C)]
struct Ctx {
    args: *mut u64,
    result: *mut u64,
    arg_count: u32,
    result_count: u32,
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(offset_of!(Ctx, args) == g::command_ctx::ARGS);
    assert!(offset_of!(Ctx, result) == g::command_ctx::RESULT);
    assert!(offset_of!(Ctx, arg_count) == g::command_ctx::ARG_COUNT);
    assert!(offset_of!(Ctx, result_count) == g::command_ctx::RESULT_COUNT);
    assert!(size_of::<Ctx>() == g::command_ctx::SIZE);
};

/// Calls the handler at `handler` with `args`; `result_slots` is what the command returns (the
/// result buffer is always [`MAX_RESULT`] slots, zeroed).
///
/// # Safety
/// `handler` must be a script command handler of this build, the arguments must be what it
/// expects (pointers valid for what it does with them), and the call must happen inside the hook.
pub unsafe fn invoke(handler: usize, args: &Args, result_slots: u32) -> Results {
    // The handler may write through the argument pointer (and a negative count makes it store its
    // hash there), so it gets its own copy.
    let mut a = args.clone();
    let mut r = Results([0; MAX_RESULT]);
    let mut ctx = Ctx {
        args: a.slots.as_mut_ptr(),
        result: r.0.as_mut_ptr(),
        arg_count: args.len as u32,
        result_count: result_slots.min(MAX_RESULT as u32),
    };
    let f: extern "C" fn(*mut Ctx) = core::mem::transmute(handler);
    f(&mut ctx);
    r
}

/// Calls a command from the verified table ([`viper_layout::game::COMMANDS`]).
///
/// # Safety
/// As [`invoke`]: the arguments must be what the command expects.
pub unsafe fn call(c: &Command, args: &Args, result_slots: u32) -> Results {
    debug_assert!(c.handler.is_known());
    invoke(game_addr(c.handler.rva), args, result_slots)
}

/// The entity behind a script handle (0 if none).
///
/// # Safety
/// Inside the hook.
pub unsafe fn entity_from_handle(h: Handle) -> usize {
    crate::engine::entity_from_script_handle(h.0)
}

// --- Finding handlers by hash ------------------------------------------------------------------

/// Bytes at the start of a function searched for the argument-count check.
const PROLOGUE_WINDOW: usize = 64;
/// Bytes at the check's branch target searched for the hash store.
const ID_WINDOW: usize = 40;

/// If the function at `rva` is a command handler, its hash and the RVA of its `movabs` storing it.
///
/// A handler starts by checking its context's argument count (`cmp dword [rcx+0x10], 0`, then
/// `js`, possibly after one 3-byte `mov`); the branch target stores the hash with a
/// `movabs reg, imm64`. This only reads code; it never calls it (calling a handler to make it
/// identify itself would also run the command).
pub fn decode_handler(img: &dyn viper_layout::Image, rva: u32) -> Option<(u64, u32)> {
    let b = img.read(rva, PROLOGUE_WINDOW + 4 + 3 + 6)?;
    let i = b[..PROLOGUE_WINDOW + 4].windows(4).position(|w| w == [0x83, 0x79, 0x10, 0x00])?;
    let j = i + 4;
    let mut target = None;
    for k in [j, j + 3] {
        if b[k] == 0x78 {
            target = Some(rva as i64 + k as i64 + 2 + b[k + 1] as i8 as i64);
            break;
        }
        if b[k] == 0x0f && b[k + 1] == 0x88 {
            let d = i32::from_le_bytes([b[k + 2], b[k + 3], b[k + 4], b[k + 5]]);
            target = Some(rva as i64 + k as i64 + 6 + d as i64);
            break;
        }
    }
    let t = u32::try_from(target?).ok()?;
    let c = img.read(t, ID_WINDOW + 10)?;
    (0..ID_WINDOW).find_map(|m| {
        let ok = matches!(c[m], 0x48 | 0x49) && (0xb8..=0xbf).contains(&c[m + 1]);
        ok.then(|| {
            let mut h = [0u8; 8];
            h.copy_from_slice(&c[m + 2..m + 10]);
            (u64::from_le_bytes(h), t + m as u32)
        })
    })
}

/// Every command handler among the functions of an exception table (`(begin, end, unwind)` RVA
/// triples at `pdata`, `count` of them) whose start is below `limit`: `(hash, handler rva)`,
/// sorted by hash. A hash found at two addresses is dropped (ambiguous).
pub fn index_handlers(img: &dyn viper_layout::Image, pdata: u32, count: u32, limit: u32) -> alloc::vec::Vec<(u64, u32)> {
    let mut out = alloc::vec::Vec::new();
    for n in 0..count {
        let Some(e) = img.read(pdata + 12 * n, 4) else { break };
        let begin = u32::from_le_bytes([e[0], e[1], e[2], e[3]]);
        if begin == 0 || begin >= limit {
            continue;
        }
        if let Some((h, _)) = decode_handler(img, begin) {
            out.push((h, begin));
        }
    }
    out.sort_unstable();
    let mut i = 0;
    while i < out.len() {
        let mut j = i + 1;
        while j < out.len() && out[j].0 == out[i].0 {
            j += 1;
        }
        if j - i > 1 && out[i..j].iter().any(|e| e.1 != out[i].1) {
            out.drain(i..j);
        } else {
            out.drain(i + 1..j);
            i += 1;
        }
    }
    out
}

/// The running game image: code reads inside `[code_start, size)`, plus the exception table.
pub struct GameImage {
    base: usize,
    code_start: u32,
    size: u32,
    /// `(rva, entries)` of the exception table.
    pdata: (u32, u32),
}

impl GameImage {
    /// Builds a [`GameImage`] by reading the PE headers mapped at `base` (DOS -> NT -> OptionalHeader
    /// exception directory and executable code section bounds). Works on any x86-64 PE build.
    ///
    /// # Safety
    /// `base` must point to a mapped PE image in memory.
    pub unsafe fn from_pe_base(base: usize) -> Option<Self> {
        if base == 0 {
            return None;
        }
        let hdr = unsafe { core::slice::from_raw_parts(base as *const u8, 0x1000) };
        if hdr.get(0..2) != Some(b"MZ") {
            return None;
        }
        let nt = u32::from_le_bytes(hdr.get(0x3c..0x40)?.try_into().ok()?) as usize;
        if nt.checked_add(24 + 240)? > hdr.len() || hdr.get(nt..nt + 4) != Some(b"PE\0\0") {
            return None;
        }
        let nsec = u16::from_le_bytes(hdr.get(nt + 6..nt + 8)?.try_into().ok()?) as usize;
        let opt_size = u16::from_le_bytes(hdr.get(nt + 20..nt + 22)?.try_into().ok()?) as usize;
        let opt = nt + 24;
        if u16::from_le_bytes(hdr.get(opt..opt + 2)?.try_into().ok()?) != 0x20B {
            return None;
        }
        let num_dirs = u32::from_le_bytes(hdr.get(opt + 108..opt + 112)?.try_into().ok()?) as usize;
        if num_dirs <= 3 {
            return None;
        }
        let exc_off = opt + 112 + 8 * 3;
        let pdata_rva = u32::from_le_bytes(hdr.get(exc_off..exc_off + 4)?.try_into().ok()?);
        let pdata_size = u32::from_le_bytes(hdr.get(exc_off + 4..exc_off + 8)?.try_into().ok()?);
        if pdata_rva == 0 || pdata_size < 12 {
            return None;
        }
        let sec_table = opt + opt_size;
        let mut code_start = u32::MAX;
        let mut code_end = 0u32;
        for i in 0..nsec {
            let s = sec_table + 40 * i;
            let Some(sh) = hdr.get(s..s + 40) else { break };
            let flags = u32::from_le_bytes(sh[36..40].try_into().ok()?);
            // IMAGE_SCN_MEM_EXECUTE (0x2000_0000), skip `.viper` section if present.
            if (flags & 0x2000_0000) != 0 && &sh[0..6] != b".viper" {
                let va = u32::from_le_bytes(sh[12..16].try_into().ok()?);
                let vsize = u32::from_le_bytes(sh[8..12].try_into().ok()?);
                let raw = u32::from_le_bytes(sh[16..20].try_into().ok()?);
                let end = va.saturating_add(vsize.max(raw));
                if va < code_start {
                    code_start = va;
                }
                if end > code_end {
                    code_end = end;
                }
            }
        }
        if code_start >= code_end {
            return None;
        }
        Some(Self {
            base,
            code_start,
            size: code_end,
            pdata: (pdata_rva, pdata_size / 12),
        })
    }

    fn slice(&self, rva: u32, len: usize) -> &[u8] {
        // SAFETY: callers keep inside a mapped section of the verified image.
        unsafe { core::slice::from_raw_parts((self.base + rva as usize) as *const u8, len) }
    }

    /// Bytes anywhere in the code section or the exception table.
    fn read_any(&self, rva: u32, len: usize) -> Option<&[u8]> {
        let end = (rva as usize).checked_add(len)?;
        let (p, n) = self.pdata;
        let in_code = rva >= self.code_start && end <= self.size as usize;
        let in_pdata = rva >= p && end <= p as usize + 12 * n as usize;
        (self.base != 0 && (in_code || in_pdata)).then(|| self.slice(rva, len))
    }
}

impl viper_layout::Image for GameImage {
    fn read(&self, rva: u32, len: usize) -> Option<&[u8]> {
        self.read_any(rva, len)
    }
}

/// Every command handler in the running game, `(hash, rva)` sorted by hash (about 6800). Takes about
/// 50 ms in the game; keep the result. Reads `.pdata` and executable code bounds from [`GameTable`]
/// or the running image's PE headers so it works across builds.
///
/// # Safety
/// Inside a patched, verified game.
pub unsafe fn index_running_game() -> alloc::vec::Vec<(u64, u32)> {
    let base = crate::link::game_base();
    let img = if let Some(t) = crate::link::game_table().filter(|t| t.code_start < t.code_end && t.pdata_rva != 0 && t.pdata_entries != 0) {
        GameImage {
            base,
            code_start: t.code_start,
            size: t.code_end,
            pdata: (t.pdata_rva, t.pdata_entries),
        }
    } else if let Some(pe_img) = unsafe { GameImage::from_pe_base(base) } {
        pe_img
    } else {
        GameImage {
            base,
            code_start: g::CODE_START,
            size: g::CODE_END,
            pdata: (g::EXCEPTION_TABLE.rva, g::EXCEPTION_TABLE_ENTRIES),
        }
    };
    index_image(&img)
}

/// Indexes all command handlers in `img` using its exception table and executable code bounds.
pub fn index_image(img: &GameImage) -> alloc::vec::Vec<(u64, u32)> {
    let (rva, n) = img.pdata;
    if rva == 0 || n == 0 || img.code_start >= img.size {
        return alloc::vec::Vec::new();
    }
    index_handlers(img, rva, n, img.size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_follow_the_vm_layout() {
        let mut a = Args::new();
        a.i32(-1).f32(1.5).bool(true).vec3(Vec3::new(1.0, 2.0, 3.0)).handle(Handle([7, 8])).u32(5);
        let s = a.slots();
        assert_eq!(s.len(), 8);
        assert_eq!(s[0], 0xFFFF_FFFF, "an int fills the low half only");
        assert_eq!(s[1], 1.5f32.to_bits() as u64);
        assert_eq!(s[2], 1);
        assert_eq!(s[3], 1.0f32.to_bits() as u64 | (2.0f32.to_bits() as u64) << 32);
        assert_eq!(s[4], 3.0f32.to_bits() as u64);
        assert_eq!(&s[5..7], &[7, 8]);
        assert_eq!(s[7], 5);
    }

    #[test]
    fn results_decode() {
        let mut r = Results([0; MAX_RESULT]);
        r.0[0] = (-3i32) as u32 as u64 | 0xdead_0000_0000;
        assert_eq!(r.i32(), -3);
        assert!(r.bool());
        let v = vec3_slots(Vec3::new(-1.0, 0.5, 9.0));
        r.0[..2].copy_from_slice(&v);
        assert_eq!(r.vec3(), Vec3::new(-1.0, 0.5, 9.0));
        assert_eq!(r.handle(), Handle(v));
        r.0[0] = 2.5f32.to_bits() as u64;
        assert_eq!(r.f32(), 2.5);
    }

    #[test]
    #[should_panic(expected = "too many")]
    fn argument_overflow_is_caught() {
        let mut a = Args::new();
        for _ in 0..=MAX_ARGS {
            a.u64(0);
        }
    }

    /// A stand-in handler with the game's shape: stores its hash on a negative count, adds its
    /// two int arguments and writes a vector result.
    extern "C" fn fake(ctx: *mut Ctx) {
        unsafe {
            let c = &mut *ctx;
            if (c.arg_count as i32) < 0 {
                *c.args = 0x1234;
            }
            let a = *c.args as u32 as i32;
            let b = *c.args.add(1) as u32 as i32;
            *c.result = (a + b) as u32 as u64;
            *c.result.add(1) = c.arg_count as u64 | (c.result_count as u64) << 32;
        }
    }

    #[test]
    fn invoke_builds_the_context() {
        let mut a = Args::new();
        a.i32(40).i32(2);
        let r = unsafe { invoke(fake as extern "C" fn(*mut Ctx) as usize, &a, 1) };
        assert_eq!(r.i32(), 42);
        assert_eq!(r.0[1], 2 | 1 << 32, "counts in slots");
        assert_eq!(a.slots(), &[40, 2], "the caller's arguments are not written");
    }

    /// A fake image: RVA = offset into a byte vector.
    struct Fake(alloc::vec::Vec<u8>);
    impl viper_layout::Image for Fake {
        fn read(&self, rva: u32, len: usize) -> Option<&[u8]> {
            self.0.get(rva as usize..rva as usize + len)
        }
    }

    /// Writes a handler shaped like the game's at `at`: `push rsi; sub rsp, 0x20; cmp dword
    /// [rcx+0x10], 0; mov rsi, rcx; js +N` with the hash store at the target.
    fn handler(img: &mut [u8], at: usize, hash: u64, long_js: bool) {
        let mut c = alloc::vec![0x56, 0x48, 0x83, 0xec, 0x20, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xce];
        if long_js {
            c.extend([0x0f, 0x88, 0x20, 0, 0, 0]);
        } else {
            c.extend([0x78, 0x20]);
        }
        img[at..at + c.len()].copy_from_slice(&c);
        let t = at + c.len() + 0x20;
        img[t..t + 3].copy_from_slice(&[0x48, 0x8b, 0x06]); // mov rax, [rsi]
        img[t + 3] = 0x48;
        img[t + 4] = 0xb9;
        img[t + 5..t + 13].copy_from_slice(&hash.to_le_bytes());
    }

    #[test]
    fn handlers_are_found_by_reading_code() {
        let mut b = alloc::vec![0xccu8; 0x2000];
        handler(&mut b, 0x100, 0x1111_2222_3333_4444, false);
        handler(&mut b, 0x200, 0x5555_6666_7777_8888, true);
        handler(&mut b, 0x300, 0x5555_6666_7777_8888, false); // same hash twice: ambiguous
        handler(&mut b, 0x1800, 0x9999, false); // above the limit (a mod's own code)
        b[0x400..0x404].copy_from_slice(&[0x83, 0x79, 0x10, 0x00]); // a check but no js
        // Exception table at 0x1000: entries for each, plus an empty one.
        for (n, f) in [0x100u32, 0x200, 0x300, 0x400, 0, 0x1800].iter().enumerate() {
            let e = 0x1000 + 12 * n;
            b[e..e + 4].copy_from_slice(&f.to_le_bytes());
        }
        let img = Fake(b);
        assert_eq!(decode_handler(&img, 0x100), Some((0x1111_2222_3333_4444, 0x100 + 14 + 0x20 + 3)));
        assert_eq!(decode_handler(&img, 0x200).map(|d| d.0), Some(0x5555_6666_7777_8888));
        assert_eq!(decode_handler(&img, 0x400), None);
        assert_eq!(decode_handler(&img, 0x1ff0), None, "reads past the end are refused");
        let idx = index_handlers(&img, 0x1000, 6, 0x1000);
        assert_eq!(idx, alloc::vec![(0x1111_2222_3333_4444, 0x100)]);
    }

    /// With `VIPER_GAME_EXE` naming the supported game executable: the index finds every handler
    /// of the verified table at its RVA.
    #[test]
    fn index_the_real_executable() {
        let Ok(path) = std::env::var("VIPER_GAME_EXE") else { return };
        let f = std::fs::read(path).unwrap();
        let rd = |o: usize| u32::from_le_bytes(f[o..o + 4].try_into().unwrap()) as usize;
        let pe = rd(0x3c);
        let (nsec, optsz) = (u16::from_le_bytes([f[pe + 6], f[pe + 7]]) as usize, u16::from_le_bytes([f[pe + 20], f[pe + 21]]) as usize);
        let mut img = alloc::vec![0u8; g::SIZE_OF_IMAGE as usize];
        img[..0x1000].copy_from_slice(&f[..0x1000]);
        for i in 0..nsec {
            let sh = pe + 24 + optsz + 40 * i;
            let (va, raw, ptr) = (rd(sh + 12), rd(sh + 16), rd(sh + 20));
            if raw > 0 && va + raw <= img.len() {
                img[va..va + raw].copy_from_slice(&f[ptr..ptr + raw]);
            }
        }
        let gi = unsafe { GameImage::from_pe_base(img.as_ptr() as usize) }.expect("PE headers parse");
        let idx = index_image(&gi);
        assert!(idx.len() > 6700, "{}", idx.len());
        for c in g::COMMANDS {
            let found = idx.binary_search_by_key(&c.hash, |e| e.0).map(|i| idx[i].1);
            assert_eq!(found, Ok(c.handler.rva), "{}", c.name);
        }
    }
}
