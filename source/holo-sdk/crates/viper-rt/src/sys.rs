//! The OS and CRT, called through the game's own import slots.
//!
//! Nothing here links against a system library: each call loads the function pointer from the
//! game's IAT slot recorded in the link block. The symbols a freestanding image must define
//! (`memcpy` and friends, the allocator, `__chkstk`) are emitted into the mod by
//! `viper::register!`, which forwards to the functions here.

use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ops::{Deref, DerefMut};

use viper_layout::Imp;

use crate::link::import;

macro_rules! imp {
    ($i:ident : fn($($a:ty),*) $(-> $r:ty)?) => {{
        let f = import(Imp::$i);
        // SAFETY: the patcher resolved this slot to the named import of the game.
        #[allow(unused_unsafe)]
        let f = unsafe { core::mem::transmute::<usize, unsafe extern "system" fn($($a),*) $(-> $r)?>(f) };
        f
    }};
}

// --- CRT -------------------------------------------------------------------------------------------

/// Ends the process through the CRT's `abort`.
pub fn abort() -> ! {
    unsafe { imp!(ABORT: fn())() };
    loop {
        core::hint::spin_loop();
    }
}

/// # Safety
/// As C `memcpy`.
pub unsafe fn memcpy(d: *mut c_void, s: *const c_void, n: usize) -> *mut c_void {
    imp!(MEMCPY: fn(*mut c_void, *const c_void, usize) -> *mut c_void)(d, s, n)
}
/// # Safety
/// As C `memmove`.
pub unsafe fn memmove(d: *mut c_void, s: *const c_void, n: usize) -> *mut c_void {
    imp!(MEMMOVE: fn(*mut c_void, *const c_void, usize) -> *mut c_void)(d, s, n)
}
/// # Safety
/// As C `memset`.
pub unsafe fn memset(d: *mut c_void, c: i32, n: usize) -> *mut c_void {
    imp!(MEMSET: fn(*mut c_void, i32, usize) -> *mut c_void)(d, c, n)
}
/// # Safety
/// As C `memcmp`.
pub unsafe fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
    imp!(MEMCMP: fn(*const c_void, *const c_void, usize) -> i32)(a, b, n)
}
/// # Safety
/// As MSVC's `__CxxFrameHandler3`.
pub unsafe fn cxx_frame_handler3(rec: *mut c_void, frame: *mut c_void, ctx: *mut c_void, dctx: *mut c_void) -> i32 {
    imp!(CXX_FRAME_HANDLER3: fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> i32)(rec, frame, ctx, dctx)
}

/// The game's CRT heap as a Rust allocator. `malloc` is 16-byte aligned on x64; larger alignments
/// over-allocate and keep the original pointer just below the returned block.
pub struct GameHeap;

unsafe impl GlobalAlloc for GameHeap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if l.align() <= 16 {
            return imp!(MALLOC: fn(usize) -> *mut u8)(l.size().max(1));
        }
        let raw = imp!(MALLOC: fn(usize) -> *mut u8)(l.size() + l.align() + 8);
        if raw.is_null() {
            return raw;
        }
        let p = ((raw as usize + 8 + l.align() - 1) & !(l.align() - 1)) as *mut u8;
        (p as *mut *mut u8).sub(1).write(raw);
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let raw = if l.align() <= 16 { p } else { (p as *mut *mut u8).sub(1).read() };
        imp!(FREE: fn(*mut u8))(raw)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        if l.align() <= 16 {
            return imp!(REALLOC: fn(*mut u8, usize) -> *mut u8)(p, new.max(1));
        }
        let n = self.alloc(Layout::from_size_align_unchecked(new, l.align()));
        if !n.is_null() {
            memcpy(n as *mut c_void, p as *const c_void, l.size().min(new));
            self.dealloc(p, l);
        }
        n
    }
}

// --- Threads, locks, time ----------------------------------------------------------------------------

/// Starts an OS thread running `f(arg)`. Returns whether it started.
///
/// Mods run their actions inside the hook; a thread is only for work that must not block it
/// (writing a large file, for example). It must not touch game state.
///
/// # Safety
/// `f` must be sound to run on another thread with `arg`, which must stay valid for as long as `f`
/// uses it.
pub unsafe fn spawn_thread(f: unsafe extern "system" fn(*mut c_void) -> u32, arg: *mut c_void) -> bool {
    let h = unsafe {
        imp!(CREATE_THREAD: fn(*mut c_void, usize, unsafe extern "system" fn(*mut c_void) -> u32, *mut c_void, u32, *mut u32) -> *mut c_void)(
            core::ptr::null_mut(),
            0,
            f,
            arg,
            0,
            core::ptr::null_mut(),
        )
    };
    if !h.is_null() {
        unsafe { imp!(CLOSE_HANDLE: fn(*mut c_void) -> i32)(h) };
    }
    !h.is_null()
}

pub fn sleep_ms(ms: u32) {
    unsafe { imp!(SLEEP: fn(u32))(ms) }
}

pub fn thread_id() -> u32 {
    unsafe { imp!(GET_CURRENT_THREAD_ID: fn() -> u32)() }
}

/// Milliseconds on a monotonic clock (arbitrary origin).
pub fn now_ms() -> u64 {
    now_us() / 1000
}

/// Microseconds on the same monotonic clock as [`now_ms`].
pub fn now_us() -> u64 {
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        imp!(QPC: fn(*mut i64) -> i32)(&mut c);
        imp!(QPF: fn(*mut i64) -> i32)(&mut f);
    }
    if f <= 0 {
        return 0;
    }
    ((c as i128 * 1_000_000) / f as i128) as u64
}

/// A mutex on the game's slim reader/writer lock imports (`SRWLOCK_INIT` is all zeroes, so it can
/// be a `static`).
pub struct Mutex<T> {
    lock: UnsafeCell<usize>,
    value: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for Mutex<T> {}
unsafe impl<T: Send> Send for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(v: T) -> Self {
        Self {
            lock: UnsafeCell::new(0),
            value: UnsafeCell::new(v),
        }
    }
    pub fn lock(&self) -> MutexGuard<'_, T> {
        unsafe { imp!(ACQUIRE_SRW_EXCLUSIVE: fn(*mut usize))(self.lock.get()) };
        MutexGuard { m: self }
    }
}

/// Takes a slim reader/writer lock (exclusive) that lives anywhere, e.g. in memory mods share.
///
/// # Safety
/// `lock` must point at an SRWLOCK (a zero-initialised pointer-sized word) that stays valid.
pub unsafe fn srw_acquire(lock: *mut usize) {
    #[cfg(not(test))]
    imp!(ACQUIRE_SRW_EXCLUSIVE: fn(*mut usize))(lock);
    #[cfg(test)]
    let _ = lock;
}

/// Releases a lock taken with [`srw_acquire`].
///
/// # Safety
/// The calling thread must hold `lock`.
pub unsafe fn srw_release(lock: *mut usize) {
    #[cfg(not(test))]
    imp!(RELEASE_SRW_EXCLUSIVE: fn(*mut usize))(lock);
    #[cfg(test)]
    let _ = lock;
}

pub struct MutexGuard<'a, T> {
    m: &'a Mutex<T>,
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.m.value.get() }
    }
}
impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.m.value.get() }
    }
}
impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        unsafe { imp!(RELEASE_SRW_EXCLUSIVE: fn(*mut usize))(self.m.lock.get()) };
    }
}

// --- Debug output and files ----------------------------------------------------------------------------

/// Sends a NUL-terminated string to the debugger channel.
pub fn debug_string(s: &[u8]) {
    debug_assert_eq!(s.last(), Some(&0));
    unsafe { imp!(OUTPUT_DEBUG_STRING_A: fn(*const u8))(s.as_ptr()) }
}

type Handle = *mut c_void;
const INVALID_HANDLE: isize = -1;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
/// Others may read, write, rename and delete the files VIper opens: a log can be followed,
/// rotated or removed while the game runs, and a mod loaded again by a tool can reopen its log.
const FILE_SHARE_ALL: u32 = 1 | 2 | 4;
const CREATE_ALWAYS: u32 = 2;
const OPEN_ALWAYS: u32 = 4;
const FILE_APPEND_DATA: u32 = 0x0004;
const OPEN_EXISTING: u32 = 3;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

/// A NUL-terminated UTF-16 path.
#[derive(Clone)]
pub struct WidePath(Vec<u16>);

impl WidePath {
    /// The path plus `suffix` (e.g. `".tmp"`).
    pub fn with_suffix(&self, suffix: &str) -> Self {
        let mut v = self.0.clone();
        v.pop();
        v.extend(suffix.encode_utf16());
        v.push(0);
        Self(v)
    }

    /// The path without its terminating NUL.
    pub fn units(&self) -> &[u16] {
        &self.0[..self.0.len() - 1]
    }

    /// Joins UTF-16 parts and a UTF-8 tail.
    pub fn join(parts: &[&[u16]], tail: &str) -> Self {
        let mut v: Vec<u16> = parts.iter().flat_map(|p| p.iter().copied()).collect();
        v.extend(tail.encode_utf16());
        v.push(0);
        Self(v)
    }
}

/// An open file.
pub struct File(Handle);

unsafe impl Send for File {}

impl File {
    fn open(path: &WidePath, access: u32, disposition: u32) -> Option<Self> {
        let h = unsafe {
            imp!(CREATE_FILE_W: fn(*const u16, u32, u32, *mut c_void, u32, u32, Handle) -> Handle)(
                path.0.as_ptr(),
                access,
                FILE_SHARE_ALL,
                core::ptr::null_mut(),
                disposition,
                FILE_ATTRIBUTE_NORMAL,
                core::ptr::null_mut(),
            )
        };
        (h as isize != INVALID_HANDLE && !h.is_null()).then_some(Self(h))
    }

    /// Creates (or truncates) a file for writing.
    pub fn create(path: &WidePath) -> Option<Self> {
        Self::open(path, GENERIC_WRITE, CREATE_ALWAYS)
    }

    /// Opens a file for appending, creating it if needed: every write goes to the end, also when
    /// another handle (or process) appends to the same file.
    pub fn append(path: &WidePath) -> Option<Self> {
        Self::open(path, FILE_APPEND_DATA, OPEN_ALWAYS)
    }

    /// Writes all of `data`. Returns whether it worked.
    pub fn write(&mut self, data: &[u8]) -> bool {
        let mut written = 0u32;
        let ok = unsafe {
            imp!(WRITE_FILE: fn(Handle, *const u8, u32, *mut u32, *mut c_void) -> i32)(
                self.0,
                data.as_ptr(),
                data.len() as u32,
                &mut written,
                core::ptr::null_mut(),
            )
        };
        ok != 0 && written as usize == data.len()
    }

    pub fn flush(&mut self) {
        unsafe { imp!(FLUSH_FILE_BUFFERS: fn(Handle) -> i32)(self.0) };
    }
}

impl Drop for File {
    fn drop(&mut self) {
        unsafe { imp!(CLOSE_HANDLE: fn(Handle) -> i32)(self.0) };
    }
}

/// Why [`read_file_checked`] returned no data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// The file doesn't exist or can't be opened.
    NotFound,
    /// The file is longer than the caller's limit. `size` is its length in bytes (when the size
    /// can't be asked for up front, the bytes read before giving up: more than `max`).
    TooBig { size: u64, max: usize },
}

impl core::fmt::Display for ReadError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        const MIB: u64 = 1024 * 1024;
        match *self {
            Self::NotFound => f.write_str("not found"),
            Self::TooBig { size, max } if max as u64 >= MIB => {
                write!(f, "is {} MB; the limit is {} MB", size.div_ceil(MIB), max as u64 / MIB)
            }
            Self::TooBig { size, max } => write!(f, "is {size} bytes; the limit is {max} bytes"),
        }
    }
}

/// Reads a whole file of at most `max` bytes. A longer file is an error ([`ReadError::TooBig`]),
/// never a cut-off copy.
pub fn read_file_checked(path: &WidePath, max: usize) -> Result<Vec<u8>, ReadError> {
    let f = File::open(path, GENERIC_READ, OPEN_EXISTING).ok_or(ReadError::NotFound)?;
    read_capped(file_stamp(path).map(|(size, _)| size), max, |buf| {
        let mut n = 0u32;
        let ok = unsafe {
            imp!(READ_FILE: fn(Handle, *mut u8, u32, *mut u32, *mut c_void) -> i32)(
                f.0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut n,
                core::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(n as usize)
    })
}

/// The read loop of [`read_file_checked`]: `known` is the file's size if it could be asked for,
/// `read` fills a buffer and returns how many bytes it got (`None` on an error, 0 at the end).
fn read_capped(
    known: Option<u64>,
    max: usize,
    mut read: impl FnMut(&mut [u8]) -> Option<usize>,
) -> Result<Vec<u8>, ReadError> {
    if let Some(size) = known.filter(|&s| s > max as u64) {
        return Err(ReadError::TooBig { size, max });
    }
    const CHUNK: usize = 1 << 20;
    let mut out: Vec<u8> = Vec::with_capacity(known.map_or(0, |s| s as usize + 1));
    let mut buf = alloc::vec![0u8; CHUNK.min(max.saturating_add(1))];
    loop {
        // One byte past `max` tells "exactly max" from "longer".
        let want = buf.len().min(max.saturating_add(1) - out.len());
        let n = match read(&mut buf[..want]) {
            Some(n) if n > 0 => n.min(want),
            _ => break,
        };
        out.extend_from_slice(&buf[..n]);
        if out.len() > max {
            return Err(ReadError::TooBig { size: known.unwrap_or(0).max(out.len() as u64), max });
        }
    }
    Ok(out)
}

/// Reads a whole small file of at most `max` bytes. `None` if it can't be opened or is longer
/// than `max` (use [`read_file_checked`] to tell the two apart).
pub fn read_file(path: &WidePath, max: usize) -> Option<Vec<u8>> {
    read_file_checked(path, max).ok()
}

/// The game executable's folder, UTF-16 with a trailing separator (empty if unknown).
pub fn exe_dir() -> Vec<u16> {
    let mut buf = [0u16; 520];
    let n = unsafe {
        imp!(GET_MODULE_FILE_NAME_W: fn(*mut c_void, *mut u16, u32) -> u32)(core::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32)
    } as usize;
    if n == 0 || n >= buf.len() {
        return Vec::new();
    }
    let cut = buf[..n]
        .iter()
        .rposition(|&c| c == b'\\' as u16 || c == b'/' as u16)
        .map_or(0, |i| i + 1);
    buf[..cut].to_vec()
}

// --- Optional imports ------------------------------------------------------------------------------

/// A game import that is not in the link block, looked up by name once (see
/// [`crate::link::optional_import`]) and cached. `None` when the game doesn't import it.
macro_rules! opt_imp {
    ($name:literal : fn($($a:ty),*) $(-> $r:ty)?) => {{
        use core::sync::atomic::{AtomicUsize, Ordering};
        static CACHE: AtomicUsize = AtomicUsize::new(0);
        let mut f = CACHE.load(Ordering::Relaxed);
        if f == 0 && crate::link::is_linked() {
            f = crate::link::optional_import($name).unwrap_or(1);
            CACHE.store(f, Ordering::Relaxed);
        }
        if f <= 1 {
            None
        } else {
            // SAFETY: the game's import slot for this name; the signature is the documented one.
            Some(unsafe { core::mem::transmute::<usize, unsafe extern "system" fn($($a),*) $(-> $r)?>(f) })
        }
    }};
}

const INVALID_ATTRIBUTES: u32 = u32::MAX;
const ATTRIBUTE_DIRECTORY: u32 = 0x10;

/// The file's attributes, `None` if it doesn't exist (or the game imports no `GetFileAttributesW`).
pub fn file_attributes(path: &WidePath) -> Option<u32> {
    let f = opt_imp!("GetFileAttributesW": fn(*const u16) -> u32)?;
    let a = unsafe { f(path.0.as_ptr()) };
    (a != INVALID_ATTRIBUTES).then_some(a)
}

/// Whether `path` exists and is a folder.
pub fn is_dir(path: &WidePath) -> bool {
    file_attributes(path).is_some_and(|a| a & ATTRIBUTE_DIRECTORY != 0)
}

/// Creates a folder (its parent must exist). True if it exists afterwards.
pub fn create_dir(path: &WidePath) -> bool {
    if is_dir(path) {
        return true;
    }
    let Some(f) = opt_imp!("CreateDirectoryW": fn(*const u16, *mut c_void) -> i32) else { return false };
    unsafe { f(path.0.as_ptr(), core::ptr::null_mut()) };
    is_dir(path)
}

/// Deletes a file. True if it is gone afterwards.
pub fn delete_file(path: &WidePath) -> bool {
    if let Some(f) = opt_imp!("DeleteFileW": fn(*const u16) -> i32) {
        unsafe { f(path.0.as_ptr()) };
    }
    file_attributes(path).is_none()
}

/// Renames `from` to `to`, replacing `to` if it exists. Returns whether it worked.
pub fn rename_replace(from: &WidePath, to: &WidePath) -> bool {
    const REPLACE_EXISTING: u32 = 1;
    const WRITE_THROUGH: u32 = 8;
    let Some(f) = opt_imp!("MoveFileExW": fn(*const u16, *const u16, u32) -> i32) else { return false };
    unsafe { f(from.0.as_ptr(), to.0.as_ptr(), REPLACE_EXISTING | WRITE_THROUGH) != 0 }
}

/// Writes a whole file so that a reader (or a crash) sees either the old or the new contents: the
/// data goes to `<path>.tmp`, which then replaces `path`. Without `MoveFileExW` in the game, the
/// file is written in place. Returns whether it worked.
pub fn write_file_atomic(path: &WidePath, data: &[u8]) -> bool {
    let tmp = path.with_suffix(".tmp");
    let written = File::create(&tmp).is_some_and(|mut f| {
        let ok = f.write(data);
        f.flush();
        ok
    });
    if written && rename_replace(&tmp, path) {
        return true;
    }
    delete_file(&tmp);
    File::create(path).is_some_and(|mut f| {
        let ok = f.write(data);
        f.flush();
        ok
    })
}

/// One entry of a folder listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: alloc::string::String,
    pub is_dir: bool,
    pub size: u64,
    /// Last-write time (a Windows `FILETIME`: 100 ns units).
    pub modified: u64,
}

/// The entries of the folder `dir` (`.` and `..` left out). `None` if it can't be listed.
pub fn list_dir(dir: &WidePath) -> Option<Vec<DirEntry>> {
    let first = opt_imp!("FindFirstFileW": fn(*const u16, *mut u8) -> Handle)?;
    let next = opt_imp!("FindNextFileW": fn(Handle, *mut u8) -> i32)?;
    let close = opt_imp!("FindClose": fn(Handle) -> i32)?;
    let mut pattern: Vec<u16> = dir.units().to_vec();
    if !matches!(pattern.last(), Some(&c) if c == b'\\' as u16 || c == b'/' as u16) {
        pattern.push(b'\\' as u16);
    }
    pattern.extend("*".encode_utf16());
    pattern.push(0);
    // WIN32_FIND_DATAW: attributes (0), last write low (20) and high (24), size high (28) and low
    // (32), name (44, 260 units); 592 bytes.
    let mut data = [0u8; 640];
    let h = unsafe { first(pattern.as_ptr(), data.as_mut_ptr()) };
    if h as isize == INVALID_HANDLE || h.is_null() {
        return None;
    }
    let mut out = Vec::new();
    loop {
        let rd = |o: usize| u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
        let units: Vec<u16> = (0..260)
            .map(|i| u16::from_le_bytes([data[44 + 2 * i], data[45 + 2 * i]]))
            .take_while(|&c| c != 0)
            .collect();
        let name = alloc::string::String::from_utf16_lossy(&units);
        if name != "." && name != ".." {
            out.push(DirEntry {
                name,
                is_dir: rd(0) & ATTRIBUTE_DIRECTORY != 0,
                size: ((rd(28) as u64) << 32) | rd(32) as u64,
                modified: ((rd(24) as u64) << 32) | rd(20) as u64,
            });
        }
        if unsafe { next(h, data.as_mut_ptr()) } == 0 || out.len() >= 4096 {
            break;
        }
    }
    unsafe { close(h) };
    Some(out)
}

/// `(size, last-write time)` of the file at `path` (no wildcards), `None` if it doesn't exist.
pub fn file_stamp(path: &WidePath) -> Option<(u64, u64)> {
    let first = opt_imp!("FindFirstFileW": fn(*const u16, *mut u8) -> Handle)?;
    let close = opt_imp!("FindClose": fn(Handle) -> i32)?;
    let mut data = [0u8; 640];
    let h = unsafe { first(path.0.as_ptr(), data.as_mut_ptr()) };
    if h as isize == INVALID_HANDLE || h.is_null() {
        return None;
    }
    unsafe { close(h) };
    let rd = |o: usize| u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]) as u64;
    Some(((rd(28) << 32) | rd(32), (rd(24) << 32) | rd(20)))
}

// --- Loading DLLs ----------------------------------------------------------------------------------

/// Which loader mapped a DLL in [`load_library_ex`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryLoader {
    /// The game's own `LoadLibraryExW` import.
    GameW,
    /// The game's own `LoadLibraryExA` import.
    GameA,
    /// The host's real `LoadLibraryExW` resolved from `kernelbase.dll` (else `kernel32.dll`)
    /// via `PEB.Ldr`, used when a runtime's HLE `LoadLibraryEx*` refuses full paths (e.g. Darner).
    HostW,
}

impl LibraryLoader {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GameW => "game LoadLibraryExW",
            Self::GameA => "game LoadLibraryExA",
            Self::HostW => "host LoadLibraryExW",
        }
    }
}

/// Details from a failed [`load_library_ex`] attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadLibraryError {
    /// Win32 `GetLastError()` immediately after the host `LoadLibraryExW` fallback returned 0,
    /// or `None` if the host fallback could not be resolved.
    pub host_last_error: Option<u32>,
}

fn host_load_library_ex_w() -> Option<unsafe extern "system" fn(*const u16, usize, u32) -> usize> {
    use core::sync::atomic::{AtomicUsize, Ordering};
    static CACHE: AtomicUsize = AtomicUsize::new(0);
    let mut f = CACHE.load(Ordering::Relaxed);
    if f == 0 {
        // SAFETY: walks PEB.Ldr on Windows x64; safe no-op stub on other targets.
        let ptr = unsafe {
            crate::win32::resolve_proc("kernelbase.dll", "LoadLibraryExW")
                .or_else(|| crate::win32::resolve_proc("kernel32.dll", "LoadLibraryExW"))
        };
        f = ptr.map_or(1, |p| p as usize);
        CACHE.store(f, Ordering::Relaxed);
    }
    if f <= 1 {
        None
    } else {
        // SAFETY: resolved `LoadLibraryExW` export from `kernelbase.dll` or `kernel32.dll`.
        Some(unsafe { core::mem::transmute::<usize, unsafe extern "system" fn(*const u16, usize, u32) -> usize>(f) })
    }
}

fn host_get_last_error() -> Option<u32> {
    use core::sync::atomic::{AtomicUsize, Ordering};
    static CACHE: AtomicUsize = AtomicUsize::new(0);
    let mut f = CACHE.load(Ordering::Relaxed);
    if f == 0 {
        // SAFETY: pure memory reads over PEB.Ldr/PE headers; does not clobber TEB LastErrorValue.
        let ptr = unsafe {
            crate::win32::resolve_proc("kernelbase.dll", "GetLastError")
                .or_else(|| crate::win32::resolve_proc("kernel32.dll", "GetLastError"))
        };
        f = ptr.map_or(1, |p| p as usize);
        CACHE.store(f, Ordering::Relaxed);
    }
    if f <= 1 {
        None
    } else {
        // SAFETY: resolved `GetLastError` export from `kernelbase.dll` or `kernel32.dll`.
        let get_err = unsafe { core::mem::transmute::<usize, unsafe extern "system" fn() -> u32>(f) };
        Some(unsafe { get_err() })
    }
}

/// Loads the DLL at `path`, returning `(base, loader)` on success.
///
/// Tries the game's own `LoadLibraryExW` and `LoadLibraryExA` imports first (keeping VIctory
/// behaviour unchanged). Only if both return 0 (for example under Darner, whose HLE
/// `LoadLibraryEx*` only loads allow-listed DLLs from System32 and refuses full paths in
/// `hotreload\`), falls back to the host's real `LoadLibraryExW` resolved from `kernelbase.dll`
/// (else `kernel32.dll`) via [`crate::win32::resolve_proc`] with `flags = 0`.
pub fn load_library_ex(path: &WidePath, ansi: Option<&[u8]>) -> Result<(usize, LibraryLoader), LoadLibraryError> {
    if let Some(f) = opt_imp!("LoadLibraryExW": fn(*const u16, usize, u32) -> usize) {
        let m = unsafe { f(path.0.as_ptr(), 0, 0) };
        if m != 0 {
            return Ok((m, LibraryLoader::GameW));
        }
    }
    if let (Some(a), Some(f)) = (ansi, opt_imp!("LoadLibraryExA": fn(*const u8, usize, u32) -> usize)) {
        let mut z = a.to_vec();
        z.push(0);
        let m = unsafe { f(z.as_ptr(), 0, 0) };
        if m != 0 {
            return Ok((m, LibraryLoader::GameA));
        }
    }
    if let Some(f) = host_load_library_ex_w() {
        let m = unsafe { f(path.0.as_ptr(), 0, 0) };
        if m != 0 {
            return Ok((m, LibraryLoader::HostW));
        }
        return Err(LoadLibraryError {
            host_last_error: host_get_last_error(),
        });
    }
    Err(LoadLibraryError { host_last_error: None })
}

/// Loads the DLL at `path` via [`load_library_ex`] and returns its base address. The system loader
/// maps it, applies its relocations and registers its unwind data; a VIper mod image has no imports
/// and no entry point, so nothing of it runs. `None` if it couldn't be loaded. Used by hot reload
/// (`viper::hot`); there is no way to unload a DLL again.
pub fn load_library(path: &WidePath, ansi: Option<&[u8]>) -> Option<usize> {
    load_library_ex(path, ansi).ok().map(|(m, _)| m)
}

// --- Process-wide memory ---------------------------------------------------------------------------

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_READWRITE: u32 = 0x04;

/// Commits `size` bytes of zeroed read-write memory at exactly `addr`. `false` if that range is
/// taken (by anything) or the game imports no `VirtualAlloc`.
pub fn alloc_at(addr: usize, size: usize) -> bool {
    let Some(f) = opt_imp!("VirtualAlloc": fn(usize, usize, u32, u32) -> usize) else { return false };
    unsafe { f(addr, size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) == addr }
}

/// What the OS says about the page at `addr`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub base: usize,
    pub size: usize,
    pub committed: bool,
    /// Page protection (`PAGE_*`).
    pub protect: u32,
}

impl Region {
    pub fn readable(&self) -> bool {
        self.committed && self.protect & 0x100 == 0 && self.protect & 0xEE != 0
    }
    pub fn writable(&self) -> bool {
        self.committed && self.protect & 0x100 == 0 && self.protect & 0xCC != 0
    }
    pub fn executable(&self) -> bool {
        self.committed && self.protect & 0x100 == 0 && self.protect & 0xF0 != 0
    }
}

/// The region `addr` lies in (`VirtualQueryEx` on this process).
pub fn query(addr: usize) -> Option<Region> {
    let q = opt_imp!("VirtualQueryEx": fn(Handle, usize, *mut u8, usize) -> usize)?;
    let me = opt_imp!("GetCurrentProcess": fn() -> Handle)?;
    // MEMORY_BASIC_INFORMATION: base (0), region size (24), state (32), protect (36); 48 bytes.
    let mut m = [0u8; 48];
    if unsafe { q(me(), addr, m.as_mut_ptr(), m.len()) } < 40 {
        return None;
    }
    let u64_at = |o: usize| u64::from_le_bytes(m[o..o + 8].try_into().unwrap_or([0; 8]));
    let u32_at = |o: usize| u32::from_le_bytes(m[o..o + 4].try_into().unwrap_or([0; 4]));
    Some(Region {
        base: u64_at(0) as usize,
        size: u64_at(24) as usize,
        committed: u32_at(32) == MEM_COMMIT,
        protect: u32_at(36),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(data: &[u8], step: usize) -> impl FnMut(&mut [u8]) -> Option<usize> + '_ {
        let mut pos = 0;
        move |buf| {
            let n = buf.len().min(step).min(data.len() - pos);
            buf[..n].copy_from_slice(&data[pos..pos + n]);
            pos += n;
            Some(n)
        }
    }

    #[test]
    fn read_capped_reads_whole_files_up_to_the_limit() {
        let data: Vec<u8> = (0..3_000_000u32).map(|i| i as u8).collect();
        assert_eq!(read_capped(Some(3_000_000), 3_000_000, chunks(&data, 70_000)).unwrap(), data);
        assert_eq!(read_capped(None, 3_000_000, chunks(&data, 1 << 20)).unwrap(), data);
        assert_eq!(read_capped(None, 10, chunks(&[], 4)).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn read_capped_never_truncates() {
        let data = alloc::vec![7u8; 40 << 20];
        // Size known up front: refused without reading.
        let err = read_capped(Some(data.len() as u64), 32 << 20, |_| panic!("read")).unwrap_err();
        assert_eq!(err, ReadError::TooBig { size: 40 << 20, max: 32 << 20 });
        assert_eq!(alloc::format!("{err}"), "is 40 MB; the limit is 32 MB");
        // Size unknown (or the file grew): found out while reading.
        let err = read_capped(None, 32 << 20, chunks(&data, 1 << 20)).unwrap_err();
        assert!(matches!(err, ReadError::TooBig { size, max: 0x200_0000 } if size > 32 << 20));
        // One byte over is still too big.
        let err = read_capped(None, data.len() - 1, chunks(&data, 1 << 20)).unwrap_err();
        assert!(matches!(err, ReadError::TooBig { .. }));
        assert_eq!(alloc::format!("{}", ReadError::TooBig { size: 70_000, max: 65_536 }), "is 70000 bytes; the limit is 65536 bytes");
        assert_eq!(alloc::format!("{}", ReadError::TooBig { size: 74 * 1024 * 1024 + 1, max: 256 << 20 }), "is 75 MB; the limit is 256 MB");
    }

    #[test]
    fn library_loader_labels_are_distinct() {
        assert_eq!(LibraryLoader::GameW.as_str(), "game LoadLibraryExW");
        assert_eq!(LibraryLoader::GameA.as_str(), "game LoadLibraryExA");
        assert_eq!(LibraryLoader::HostW.as_str(), "host LoadLibraryExW");
    }

    #[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
    #[test]
    fn load_library_ex_returns_unavailable_on_non_windows_host() {
        let path = WidePath::join(&[], "nonexistent.dll");
        assert_eq!(
            load_library_ex(&path, Some(b"nonexistent.dll")),
            Err(LoadLibraryError { host_last_error: None })
        );
        assert_eq!(load_library(&path, None), None);
    }
}
