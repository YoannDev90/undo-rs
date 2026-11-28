//! Raw plumbing: symbol resolution, path handling, environment.
//!
//! Everything here runs inside an interposed libc call, so: no allocation,
//! no formatting, no panics.

use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char, c_int, c_void};

pub const PMAX: usize = 4096;
pub const AT_FDCWD: c_int = -100;

pub fn errno() -> c_int {
    unsafe { *libc::__errno_location() }
}

pub fn set_errno(e: c_int) {
    unsafe { *libc::__errno_location() = e }
}

pub fn fail(e: c_int) -> c_int {
    set_errno(e);
    -1
}

pub fn dlsym(name: &'static [u8]) -> *mut c_void {
    unsafe { libc::dlsym(libc::RTLD_NEXT, name.as_ptr() as *const c_char) }
}

/// `real!(b"unlink\0", fn type)` resolves the libc implementation once per
/// call site and returns -1/ENOSYS if the symbol is missing.
///
/// Each expansion gets its own block-scoped cache, so there is no shared
/// table to collide in and no lock on the hot path.
#[macro_export]
macro_rules! real {
    ($name:literal, $t:ty) => {{
        static CACHE: core::sync::atomic::AtomicPtr<core::ffi::c_void> =
            core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());
        let mut p = CACHE.load(core::sync::atomic::Ordering::Relaxed);
        if p.is_null() {
            p = $crate::sys::dlsym($name);
            if p.is_null() {
                // `as _` so that a hook returning ssize_t fails with -1 and
                // one returning int fails with -1 alike
                return $crate::sys::fail(libc::ENOSYS) as _;
            }
            CACHE.store(p, core::sync::atomic::Ordering::Relaxed);
        }
        unsafe { core::mem::transmute::<*mut core::ffi::c_void, $t>(p) }
    }};
}

/// Same, for functions that return a pointer.
#[macro_export]
macro_rules! real_opt {
    ($name:literal, $t:ty) => {{
        static CACHE: core::sync::atomic::AtomicPtr<core::ffi::c_void> =
            core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());
        let mut p = CACHE.load(core::sync::atomic::Ordering::Relaxed);
        if p.is_null() {
            p = $crate::sys::dlsym($name);
            if p.is_null() {
                return core::ptr::null_mut();
            }
            CACHE.store(p, core::sync::atomic::Ordering::Relaxed);
        }
        unsafe { core::mem::transmute::<*mut core::ffi::c_void, $t>(p) }
    }};
}

/// Same, but returns `Option` so it can be used from functions that do not
/// return `c_int`.
#[macro_export]
macro_rules! real_sym {
    ($name:literal, $t:ty) => {{
        static CACHE: core::sync::atomic::AtomicPtr<core::ffi::c_void> =
            core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());
        let mut p = CACHE.load(core::sync::atomic::Ordering::Relaxed);
        if p.is_null() {
            p = $crate::sys::dlsym($name);
            if !p.is_null() {
                CACHE.store(p, core::sync::atomic::Ordering::Relaxed);
            }
        }
        if p.is_null() {
            None
        } else {
            Some(unsafe { core::mem::transmute::<*mut core::ffi::c_void, $t>(p) })
        }
    }};
}

pub fn getenv(name: &'static CStr) -> Option<&'static [u8]> {
    let p = unsafe { libc::getenv(name.as_ptr()) };
    if p.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(p) }.to_bytes())
}

/// Size-valued environment variable: `1048576`, `512M`, `1GiB`.
pub fn getenv_size(name: &'static CStr) -> Option<u64> {
    let s = getenv(name)?;
    let end = s
        .iter()
        .position(|c| !c.is_ascii_digit())
        .unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    let mut n: u64 = 0;
    for &c in &s[..end] {
        n = n.checked_mul(10)?.checked_add(u64::from(c - b'0'))?;
    }
    let suffix = &s[end..];
    let mut low = [0u8; 4];
    if suffix.len() > low.len() {
        return None;
    }
    for (i, &c) in suffix.iter().enumerate() {
        low[i] = c.to_ascii_lowercase();
    }
    let mult: u64 = match &low[..suffix.len()] {
        b"" | b"b" => 1,
        b"k" | b"kb" | b"kib" => 1 << 10,
        b"m" | b"mb" | b"mib" => 1 << 20,
        b"g" | b"gb" | b"gib" => 1 << 30,
        b"t" | b"tb" | b"tib" => 1u64 << 40,
        _ => return None,
    };
    n.checked_mul(mult)
}

/// The session this process was armed with, if any.
pub fn session_dir() -> Option<&'static [u8]> {
    let s = getenv(c"UNDO_SESSION")?;
    if s.first() != Some(&b'/') {
        return None;
    }
    Some(s)
}

/// Bytes of a NUL-terminated stack buffer.
pub fn cbytes(buf: &[u8; PMAX]) -> &[u8] {
    let n = buf.iter().position(|&b| b == 0).unwrap_or(PMAX);
    &buf[..n]
}

pub fn copy_into(dst: &mut [u8; PMAX], src: &[u8]) -> Option<usize> {
    if src.len() >= PMAX {
        return None;
    }
    dst[..src.len()].copy_from_slice(src);
    dst[src.len()] = 0;
    Some(src.len())
}

/// Absolute path for `(dirfd, path)`. Writes a NUL-terminated path.
pub fn abs_path(dirfd: c_int, path: *const c_char, out: &mut [u8; PMAX]) -> Option<usize> {
    if path.is_null() {
        return None;
    }
    let p = unsafe { CStr::from_ptr(path) }.to_bytes();
    if p.is_empty() {
        return None;
    }
    if p[0] == b'/' {
        return copy_into(out, p);
    }
    let mut base = [0u8; PMAX];
    let blen = if dirfd == AT_FDCWD {
        let r = unsafe { libc::getcwd(base.as_mut_ptr() as *mut c_char, PMAX) };
        if r.is_null() {
            return None;
        }
        unsafe { libc::strlen(base.as_ptr() as *const c_char) }
    } else {
        fd_path(dirfd, &mut base)?
    };
    let total = blen + 1 + p.len();
    if total >= PMAX - 1 {
        return None;
    }
    out[..blen].copy_from_slice(&base[..blen]);
    out[blen] = b'/';
    out[blen + 1..blen + 1 + p.len()].copy_from_slice(p);
    out[total] = 0;
    Some(total)
}

/// The path behind an open descriptor, via /proc. Only an absolute path is
/// useful to restore: a pipe reads back as "pipe:[...]" and an already
/// unlinked file as "... (deleted)".
pub fn fd_path(fd: c_int, out: &mut [u8; PMAX]) -> Option<usize> {
    if fd < 0 {
        return None;
    }
    let mut proc = [0u8; 64];
    let prefix = b"/proc/self/fd/";
    proc[..prefix.len()].copy_from_slice(prefix);
    let mut i = prefix.len();
    i += fmt_u64(fd as u64, &mut proc[i..]);
    proc[i] = 0;
    let n = unsafe {
        libc::readlink(
            proc.as_ptr() as *const c_char,
            out.as_mut_ptr() as *mut c_char,
            PMAX - 1,
        )
    };
    if n < 0 {
        return None;
    }
    let n = n as usize;
    out[n] = 0;
    if out[0] != b'/' {
        return None;
    }
    const DEL: &[u8] = b" (deleted)";
    if n >= DEL.len() && &out[n - DEL.len()..n] == DEL {
        return None;
    }
    Some(n)
}

pub fn fmt_u64(mut v: u64, out: &mut [u8]) -> usize {
    let mut tmp = [0u8; 20];
    let mut n = 0;
    loop {
        tmp[n] = b'0' + (v % 10) as u8;
        n += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    for k in 0..n {
        out[k] = tmp[n - 1 - k];
    }
    n
}

pub fn fmt_octal(v: u32, out: &mut [u8; 8]) -> usize {
    let mut tmp = [0u8; 8];
    let mut n = 0;
    let mut v = v;
    loop {
        tmp[n] = b'0' + (v & 7) as u8;
        n += 1;
        v >>= 3;
        if v == 0 {
            break;
        }
    }
    for k in 0..n {
        out[k] = tmp[n - 1 - k];
    }
    out[n] = 0;
    n
}

/// Concatenates a directory and a suffix into a NUL-terminated buffer.
pub fn join(dir: &[u8], suffix: &[u8], out: &mut [u8; PMAX]) -> Option<usize> {
    if dir.len() + suffix.len() >= PMAX {
        return None;
    }
    out[..dir.len()].copy_from_slice(dir);
    out[dir.len()..dir.len() + suffix.len()].copy_from_slice(suffix);
    out[dir.len() + suffix.len()] = 0;
    Some(dir.len() + suffix.len())
}

// ---------------------------------------------------------------- reentry

/// How many descriptors a thread remembers as needing no capture. A write
/// loop touches a handful; running past this only costs a probe.
const CLEAN_FDS: usize = 24;

/// Per-thread state. `thread_local!` with a const initialiser allocates
/// nothing and registers no destructor, which is what makes it safe to
/// touch from inside `open()`.
pub struct Tls {
    pub in_shim: bool,
    pub jfd: c_int,
    pub jdir: [u8; PMAX],
    pub jlen: usize,
    pub bfd: c_int,
    pub bdir: [u8; PMAX],
    pub blen: usize,
    /// descriptors whose file needs nothing kept: the file behind a
    /// descriptor cannot change without `close` or `dup2`, and both forget it
    clean: [c_int; CLEAN_FDS],
    nclean: usize,
    slot: usize,
    /// scratch for the write hooks, which need a path and a backup path
    pub wabs: [u8; PMAX],
    pub wbak: [u8; PMAX],
}

impl Tls {
    const fn new() -> Tls {
        Tls {
            in_shim: false,
            jfd: -1,
            jdir: [0; PMAX],
            jlen: 0,
            bfd: -1,
            bdir: [0; PMAX],
            blen: 0,
            clean: [-1; CLEAN_FDS],
            nclean: 0,
            slot: 0,
            wabs: [0; PMAX],
            wbak: [0; PMAX],
        }
    }

    pub fn is_clean(&self, fd: c_int) -> bool {
        self.clean[..self.nclean].contains(&fd)
    }

    pub fn mark_clean(&mut self, fd: c_int) {
        if self.is_clean(fd) {
            return;
        }
        if self.nclean < CLEAN_FDS {
            self.clean[self.nclean] = fd;
            self.nclean += 1;
        } else {
            self.clean[self.slot] = fd;
            self.slot = (self.slot + 1) % CLEAN_FDS;
        }
    }

    pub fn forget(&mut self, fd: c_int) {
        for i in 0..self.nclean {
            if self.clean[i] == fd {
                self.nclean -= 1;
                self.clean[i] = self.clean[self.nclean];
                return;
            }
        }
    }

    pub fn forget_all(&mut self) {
        self.nclean = 0;
        self.slot = 0;
    }
}

thread_local! {
    static TLS: UnsafeCell<Tls> = const { UnsafeCell::new(Tls::new()) };
}

/// A static cell written once at startup and read many times afterwards.
pub struct SyncCell<T>(UnsafeCell<T>);

// SAFETY: every use either initialises the contents once (racing writers
// store the same value) or only reads them.
unsafe impl<T> Sync for SyncCell<T> {}

impl<T> SyncCell<T> {
    pub const fn new(v: T) -> Self {
        SyncCell(UnsafeCell::new(v))
    }

    pub fn get(&self) -> *mut T {
        self.0.get()
    }
}

pub fn tls<R>(f: impl FnOnce(&mut Tls) -> R) -> R {
    TLS.with(|c| f(unsafe { &mut *c.get() }))
}

/// Armed when a session is set and this thread is not already inside the shim.
pub fn armed() -> bool {
    if session_dir().is_none() {
        return false;
    }
    tls(|t| !t.in_shim)
}

pub struct Reentry;

impl Reentry {
    pub fn acquire() -> Option<Reentry> {
        tls(|t| {
            if t.in_shim {
                None
            } else {
                t.in_shim = true;
                Some(Reentry)
            }
        })
    }
}

impl Drop for Reentry {
    fn drop(&mut self) {
        tls(|t| t.in_shim = false);
    }
}
