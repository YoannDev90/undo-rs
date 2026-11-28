//! The recording side: journal lines, backups, ignore rules, budgets.
//!
//! No allocation anywhere in this module. The shim runs inside `open()` and
//! `unlink()`, and a malloc there is a hazard of its own: it can take a lock
//! the interrupted caller already holds.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::sys::{self, PMAX, errno, join, set_errno};

const DEFAULT_MAX_BYTES: u64 = 256 << 20;
const DEFAULT_MIN_FREE: u64 = 2 << 30;
const DEFAULT_MAX_STORE: u64 = 1 << 30;
/// Bytes of backup allowed between two statvfs calls.
const FREE_CHECK_INTERVAL: u64 = 64 << 20;
/// ioctl request that makes the kernel share extents instead of copying.
const FICLONE: libc::c_ulong = 0x4004_9409;

static STOPPED: AtomicBool = AtomicBool::new(false);

fn cached(cell: &AtomicU64, name: &'static CStr, default: u64) -> u64 {
    let v = cell.load(Ordering::Relaxed);
    if v != u64::MAX {
        return v;
    }
    let v = sys::getenv_size(name).unwrap_or(default);
    cell.store(v, Ordering::Relaxed);
    v
}

fn max_bytes() -> u64 {
    static V: AtomicU64 = AtomicU64::new(u64::MAX);
    cached(&V, c"UNDO_MAX_BYTES", DEFAULT_MAX_BYTES)
}

fn min_free() -> u64 {
    static V: AtomicU64 = AtomicU64::new(u64::MAX);
    cached(&V, c"UNDO_MIN_FREE", DEFAULT_MIN_FREE)
}

fn max_session() -> u64 {
    static V: AtomicU64 = AtomicU64::new(u64::MAX);
    cached(&V, c"UNDO_MAX_SESSION", DEFAULT_MAX_STORE / 2)
}

// ------------------------------------------------------------- journal

fn journal_fd(dir: &[u8]) -> c_int {
    sys::tls(|t| {
        if t.jfd >= 0 && t.jlen == dir.len() && &t.jdir[..t.jlen] == dir {
            return t.jfd;
        }
        if t.jfd >= 0 {
            unsafe { libc::close(t.jfd) };
            t.jfd = -1;
        }
        let mut path = [0u8; PMAX];
        if join(dir, b"/journal", &mut path).is_none() {
            return -1;
        }
        let Some(real_open) = crate::real_sym!(
            b"open\0",
            unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int
        ) else {
            return -1;
        };
        let fd = unsafe {
            real_open(
                path.as_ptr() as *const c_char,
                libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd >= 0 {
            t.jdir[..dir.len()].copy_from_slice(dir);
            t.jdir[dir.len()] = 0;
            t.jlen = dir.len();
            t.jfd = fd;
        }
        fd
    })
}

fn enc(out: &mut [u8], n: &mut usize, s: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in s {
        if b == b'%' || b < 0x20 || b == 0x7f {
            if *n + 3 > out.len() {
                return;
            }
            out[*n] = b'%';
            out[*n + 1] = HEX[(b >> 4) as usize];
            out[*n + 2] = HEX[(b & 0xf) as usize];
            *n += 3;
        } else {
            if *n + 1 > out.len() {
                return;
            }
            out[*n] = b;
            *n += 1;
        }
    }
}

pub fn jwrite(op: &[u8], fields: &[&[u8]]) {
    let Some(dir) = sys::session_dir() else {
        return;
    };
    // Once a ceiling has been hit the journal stops growing too: a record of
    // changes whose backups were never taken is not worth the bytes.
    if STOPPED.load(Ordering::Relaxed) {
        return;
    }
    let fd = journal_fd(dir);
    if fd < 0 {
        return;
    }
    let mut line = [0u8; 8192];
    let mut n = 0;
    enc(&mut line, &mut n, op);
    for f in fields {
        if n < line.len() {
            line[n] = b'\t';
            n += 1;
        }
        enc(&mut line, &mut n, f);
    }
    if n < line.len() {
        line[n] = b'\n';
        n += 1;
    }
    unsafe {
        libc::write(fd, line.as_ptr() as *const c_void, n);
    }
}

// -------------------------------------------------------------- budget

fn budget_fd(dir: &[u8]) -> c_int {
    sys::tls(|t| {
        if t.bfd >= 0 && t.blen == dir.len() && &t.bdir[..t.blen] == dir {
            return t.bfd;
        }
        if t.bfd >= 0 {
            unsafe { libc::close(t.bfd) };
            t.bfd = -1;
        }
        let mut path = [0u8; PMAX];
        if join(dir, b"/budget", &mut path).is_none() {
            return -1;
        }
        let Some(real_open) = crate::real_sym!(
            b"open\0",
            unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int
        ) else {
            return -1;
        };
        let fd = unsafe {
            real_open(
                path.as_ptr() as *const c_char,
                libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd >= 0 {
            // the C side mmaps sizeof(struct budget); keep the file that size
            unsafe { libc::ftruncate(fd, BUDGET_LEN) };
            t.bdir[..dir.len()].copy_from_slice(dir);
            t.bdir[dir.len()] = 0;
            t.blen = dir.len();
            t.bfd = fd;
        }
        fd
    })
}

/// The budget file keeps the C struct's exact layout, so a session written
/// by either implementation is readable by the other:
///
/// ```text
/// 0   u64  saved        bytes of backups written by every process
/// 8   u64  since_check  bytes since the last statvfs
/// 16  u32  stopped      set once, by whoever trips a ceiling first
/// ```
///
/// The original maps it shared and uses atomics; this takes a `flock` around
/// the read-modify-write, one syscall pair more per backup, with no mapping
/// to leak per thread and nothing that a racing `ftruncate` can reset.
const BUDGET_LEN: i64 = 24;
const BUDGET_STOPPED: i64 = 16;

struct Budget {
    saved: u64,
    since_check: u64,
    stopped: bool,
}

fn le_u64(b: &[u8]) -> u64 {
    let mut v = 0u64;
    let mut i = 0;
    while i < 8 {
        v |= (b[i] as u64) << (8 * i);
        i += 1;
    }
    v
}

fn le_u32(b: &[u8]) -> u32 {
    let mut v = 0u32;
    let mut i = 0;
    while i < 4 {
        v |= (b[i] as u32) << (8 * i);
        i += 1;
    }
    v
}

fn budget_load(fd: c_int) -> Budget {
    let mut buf = [0u8; BUDGET_LEN as usize];
    let n = unsafe { libc::pread(fd, buf.as_mut_ptr() as *mut c_void, buf.len(), 0) };
    let mut b = Budget {
        saved: 0,
        since_check: 0,
        stopped: false,
    };
    if n >= 16 {
        b.saved = le_u64(&buf[0..8]);
        b.since_check = le_u64(&buf[8..16]);
    }
    if n >= 20 {
        b.stopped = le_u32(&buf[16..20]) != 0;
    }
    b
}

fn budget_store(fd: c_int, b: &Budget) {
    let saved = b.saved.to_le_bytes();
    let since = b.since_check.to_le_bytes();
    unsafe {
        libc::pwrite(fd, saved.as_ptr() as *const c_void, 8, 0);
        libc::pwrite(fd, since.as_ptr() as *const c_void, 8, 8);
        if b.stopped {
            let flag = 1u32.to_le_bytes();
            libc::pwrite(fd, flag.as_ptr() as *const c_void, 4, BUDGET_STOPPED);
        }
    }
}

fn budget_add(dir: &[u8], n: u64) {
    let fd = budget_fd(dir);
    if fd < 0 {
        return;
    }
    unsafe {
        libc::flock(fd, libc::LOCK_EX);
        let mut b = budget_load(fd);
        b.saved = b.saved.saturating_add(n);
        budget_store(fd, &b);
        libc::flock(fd, libc::LOCK_UN);
    }
}

fn stop(msg: &[u8]) {
    if STOPPED.swap(true, Ordering::Relaxed) {
        return;
    }
    let Some(dir) = sys::session_dir() else {
        return;
    };
    let bfd = budget_fd(dir);
    if bfd >= 0 {
        unsafe {
            libc::flock(bfd, libc::LOCK_EX);
            let mut b = budget_load(bfd);
            b.stopped = true;
            budget_store(bfd, &b);
            libc::flock(bfd, libc::LOCK_UN);
        }
    }
    let mut path = [0u8; PMAX];
    if join(dir, b"/degraded", &mut path).is_none() {
        return;
    }
    let Some(real_open) = crate::real_sym!(
        b"open\0",
        unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int
    ) else {
        return;
    };
    // O_EXCL so this really is once per session even across processes.
    let fd = unsafe {
        real_open(
            path.as_ptr() as *const c_char,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return;
    }
    unsafe {
        libc::write(fd, msg.as_ptr() as *const c_void, msg.len());
        libc::write(fd, b"\n".as_ptr() as *const c_void, 1);
        libc::close(fd);
    }
}

fn stop_with(prefix: &[u8], mb: u64, suffix: &[u8]) {
    let mut msg = [0u8; 256];
    let mut n = prefix.len().min(msg.len());
    msg[..n].copy_from_slice(&prefix[..n]);
    n += sys::fmt_u64(mb, &mut msg[n..]);
    let room = msg.len() - n;
    let tail = suffix.len().min(room);
    msg[n..n + tail].copy_from_slice(&suffix[..tail]);
    n += tail;
    stop(&msg[..n]);
}

fn budget_ok(dir: &[u8], want: u64) -> bool {
    if STOPPED.load(Ordering::Relaxed) {
        return false;
    }
    let fd = budget_fd(dir);
    // Charge the bytes and decide whether a statvfs is due, in one locked
    // read-modify-write. The first backup of a session always checks.
    let (used, due) = if fd < 0 {
        (0, true)
    } else {
        unsafe {
            libc::flock(fd, libc::LOCK_EX);
            let mut b = budget_load(fd);
            let due = b.saved == 0 || b.since_check >= FREE_CHECK_INTERVAL;
            b.since_check = if due {
                0
            } else {
                b.since_check.saturating_add(want)
            };
            budget_store(fd, &b);
            libc::flock(fd, libc::LOCK_UN);
            (b.saved, due)
        }
    };

    let cap = max_session();
    if cap > 0 && used.saturating_add(want) > cap {
        stop_with(
            b"stopped recording: session reached the ",
            (cap + (1 << 19)) >> 20,
            b" MB budget (UNDO_MAX_SESSION)",
        );
        return false;
    }

    let floor = min_free();
    if floor == 0 {
        return true;
    }
    // statvfs on every backup would be wasteful and on none would be
    // useless, so amortise it over the bytes actually written. The first
    // backup of a session always checks.
    if !due {
        return true;
    }

    let mut vfs: libc::statvfs = unsafe { core::mem::zeroed() };
    let mut path = [0u8; PMAX];
    if join(dir, b"", &mut path).is_none() {
        return true;
    }
    if unsafe { libc::statvfs(path.as_ptr() as *const c_char, &mut vfs) } != 0 {
        return true; // cannot tell: let the session budget do the limiting
    }
    let avail = (vfs.f_bavail as u64).saturating_mul(vfs.f_frsize as u64);
    if avail < floor.saturating_add(want) {
        stop_with(
            b"stopped recording: only ",
            (avail + (1 << 19)) >> 20,
            b" MB free on the store's filesystem (UNDO_MIN_FREE)",
        );
        return false;
    }
    true
}

// ------------------------------------------------------------ backups

fn backup_name(dir: &[u8], out: &mut [u8; PMAX]) -> bool {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
    let mut suffix = [0u8; 48];
    let mut i = 0;
    for &b in b"/data/" {
        suffix[i] = b;
        i += 1;
    }
    i += sys::fmt_u64(unsafe { libc::getpid() } as u64, &mut suffix[i..]);
    suffix[i] = b'-';
    i += 1;
    i += sys::fmt_u64(n, &mut suffix[i..]);
    join(dir, &suffix[..i], out).is_some()
}

/// Reads and writes the whole file. Used when the filesystem cannot report
/// extents.
fn copy_plain(in_fd: c_int, out_fd: c_int) -> bool {
    unsafe {
        if libc::ftruncate(out_fd, 0) != 0
            || libc::lseek(in_fd, 0, libc::SEEK_SET) < 0
            || libc::lseek(out_fd, 0, libc::SEEK_SET) < 0
        {
            return false;
        }
    }
    let mut buf = [0u8; 1 << 16];
    loop {
        let n = unsafe { libc::read(in_fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
        if n < 0 {
            return false;
        }
        if n == 0 {
            return true;
        }
        let mut off = 0usize;
        while off < n as usize {
            let w = unsafe {
                libc::write(
                    out_fd,
                    buf[off..].as_ptr() as *const c_void,
                    n as usize - off,
                )
            };
            if w <= 0 {
                return false;
            }
            off += w as usize;
        }
    }
}

/// Copies only the data extents, so a sparse source produces a sparse backup
/// and undo gives the holes back instead of materialising zeros. Returns
/// `None` when the filesystem does not implement `SEEK_DATA`.
fn copy_sparse(in_fd: c_int, out_fd: c_int) -> Option<bool> {
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::fstat(in_fd, &mut st) } != 0 {
        return None;
    }
    let size = st.st_size;
    if size > 0 {
        let probe = unsafe { libc::lseek(in_fd, 0, libc::SEEK_DATA) };
        if probe < 0 && unsafe { *libc::__errno_location() } != libc::ENXIO {
            return None;
        }
    }
    if unsafe { libc::ftruncate(out_fd, size) } != 0 {
        return Some(false);
    }
    let mut buf = [0u8; 1 << 16];
    let mut pos: libc::off_t = 0;
    while pos < size {
        let data = unsafe { libc::lseek(in_fd, pos, libc::SEEK_DATA) };
        if data < 0 {
            return Some(unsafe { *libc::__errno_location() } == libc::ENXIO);
        }
        let hole = unsafe { libc::lseek(in_fd, data, libc::SEEK_HOLE) };
        if hole < 0 {
            return Some(false);
        }
        let mut off = data;
        while off < hole {
            let want = core::cmp::min(hole - off, buf.len() as libc::off_t) as usize;
            let n = unsafe { libc::pread(in_fd, buf.as_mut_ptr() as *mut c_void, want, off) };
            if n <= 0 {
                return Some(false);
            }
            let mut done = 0isize;
            while done < n {
                let w = unsafe {
                    libc::pwrite(
                        out_fd,
                        buf[done as usize..].as_ptr() as *const c_void,
                        (n - done) as usize,
                        off + done as libc::off_t,
                    )
                };
                if w <= 0 {
                    return Some(false);
                }
                done += w;
            }
            off += n as libc::off_t;
        }
        pos = hole;
    }
    Some(true)
}

/// Copies src to dst, asking the kernel for a reflink first. On btrfs and
/// xfs that makes the backup cost no data blocks, so an in-place overwrite
/// becomes as cheap to undo as a delete. Everywhere else it falls back to a
/// copy that keeps the source's holes.
/// Copies `src` into a fresh `dst`: a reflink when the filesystem has one,
/// then the content-addressed store, which dedupes and needs no copy at all
/// when the bytes are already there, then a plain extent copy. `Some(charge)`
/// says whether the bytes should count against the session budget.
fn copy_file(src: &[u8; PMAX], dst: &[u8; PMAX], st: &libc::stat) -> Option<bool> {
    if clone_file(src, dst, st) {
        return Some(true);
    }
    // Sparse files keep their own path: the blob is a plain write of the
    // logical bytes, so a hole would come back allocated. Dedup is for the
    // dense files that make up most of a store.
    // A blob is created by this process, so it can only carry this
    // process's ownership; a file that belongs to someone else keeps its own
    // copy (and its sidecar) instead of joining the store. Sparse files are
    // welcome: the blob is copied extent by extent, under its own tag.
    let ours = st.st_uid == unsafe { libc::geteuid() } && st.st_gid == unsafe { libc::getegid() };
    if ours {
        if let Some(new) = crate::blob::store(src, dst, st) {
            return Some(new);
        }
    }
    copy_fresh(src, dst, st).then_some(true)
}

fn open_pair(src: &[u8; PMAX], dst: &[u8; PMAX]) -> Option<(c_int, c_int)> {
    let real_open = crate::real_sym!(
        b"open\0",
        unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int
    )?;
    let in_fd = unsafe {
        real_open(
            src.as_ptr() as *const c_char,
            libc::O_RDONLY | libc::O_CLOEXEC,
            0 as libc::c_uint,
        )
    };
    if in_fd < 0 {
        return None;
    }
    let out_fd = unsafe {
        real_open(
            dst.as_ptr() as *const c_char,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if out_fd < 0 {
        unsafe { libc::close(in_fd) };
        return None;
    }
    Some((in_fd, out_fd))
}

/// Records the owner a copy could not take, next to the backup, so that a
/// replay running as root can put it back. Only a privileged process may
/// chown to someone else's ids, and losing ownership silently would be a
/// fidelity hole nobody notices until it matters.
fn note_owner(dst: &[u8; PMAX], uid: u32, gid: u32) {
    let Some(real_open) = crate::real_sym!(
        b"open\0",
        unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int
    ) else {
        return;
    };
    let mut path = [0u8; PMAX];
    let len = dst.iter().position(|&b| b == 0).unwrap_or(PMAX);
    if len + 6 >= PMAX {
        return;
    }
    path[..len].copy_from_slice(&dst[..len]);
    path[len..len + 5].copy_from_slice(b".meta");
    path[len + 5] = 0;
    let fd = unsafe {
        real_open(
            path.as_ptr() as *const c_char,
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return;
    }
    let mut buf = [0u8; 32];
    let mut n = crate::sys::fmt_u64(uid as u64, &mut buf);
    buf[n] = b':';
    n += 1;
    n += crate::sys::fmt_u64(gid as u64, &mut buf[n..]);
    buf[n] = b'\n';
    n += 1;
    unsafe {
        libc::write(fd, buf.as_ptr() as *const c_void, n);
        libc::close(fd);
    }
}

/// The copy has its own inode, so mode, times and attributes come along.
fn set_copy_meta(fd: c_int, src: &[u8; PMAX], dst: &[u8; PMAX], st: &libc::stat) {
    let times = [
        libc::timespec {
            tv_sec: st.st_atime,
            tv_nsec: st.st_atime_nsec,
        },
        libc::timespec {
            tv_sec: st.st_mtime,
            tv_nsec: st.st_mtime_nsec,
        },
    ];
    // chown first: it clears the setuid and setgid bits
    let owned = unsafe { libc::fchown(fd, st.st_uid, st.st_gid) } == 0;
    unsafe {
        libc::fchmod(fd, st.st_mode & 0o7777);
        libc::futimens(fd, times.as_ptr());
    }
    if !owned {
        note_owner(dst, st.st_uid, st.st_gid);
    }
    copy_xattrs(&src[..], &dst[..]);
}

fn clone_file(src: &[u8; PMAX], dst: &[u8; PMAX], st: &libc::stat) -> bool {
    let Some((in_fd, out_fd)) = open_pair(src, dst) else {
        return false;
    };
    if unsafe { libc::ioctl(out_fd, FICLONE as _, in_fd) } != 0 {
        unsafe {
            libc::close(in_fd);
            libc::close(out_fd);
            libc::unlink(dst.as_ptr() as *const c_char);
        }
        return false;
    }
    set_copy_meta(out_fd, src, dst, st);
    unsafe {
        libc::close(in_fd);
        libc::close(out_fd);
    }
    true
}

fn copy_fresh(src: &[u8; PMAX], dst: &[u8; PMAX], st: &libc::stat) -> bool {
    let Some((in_fd, out_fd)) = open_pair(src, dst) else {
        return false;
    };
    let ok = copy_sparse(in_fd, out_fd).unwrap_or_else(|| copy_plain(in_fd, out_fd));
    if ok {
        set_copy_meta(out_fd, src, dst, st);
    }
    unsafe {
        libc::close(in_fd);
        libc::close(out_fd);
        if !ok {
            libc::unlink(dst.as_ptr() as *const c_char);
        }
    }
    ok
}

/// Saves `abs` before it is destroyed. When the inode survives untouched
/// (unlink, rename target) a hardlink is enough; when the data is rewritten
/// in place (O_TRUNC, plain write opens) it has to be a real copy.
pub fn save_file(abs: &[u8; PMAX], need_copy: bool, bak: &mut [u8; PMAX]) -> bool {
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::lstat(abs.as_ptr() as *const c_char, &mut st) } != 0 {
        return false;
    }
    if (st.st_mode as u32 & libc::S_IFMT) != libc::S_IFREG {
        return false;
    }
    // A hardlink costs no new blocks, but it is exactly what stops the
    // original blocks being freed on unlink, so both paths are charged.
    let size = st.st_size as u64;
    if size > max_bytes() {
        set_errno(libc::EFBIG);
        return false;
    }
    let Some(dir) = sys::session_dir() else {
        return false;
    };
    if !budget_ok(dir, size) {
        set_errno(libc::ENOSPC);
        return false;
    }

    for _ in 0..1000 {
        if !backup_name(dir, bak) {
            return false;
        }
        if !need_copy {
            let Some(real_link) = crate::real_sym!(
                b"link\0",
                unsafe extern "C" fn(*const c_char, *const c_char) -> c_int
            ) else {
                return false;
            };
            if unsafe { real_link(abs.as_ptr() as *const c_char, bak.as_ptr() as *const c_char) }
                == 0
            {
                budget_add(dir, size);
                return true;
            }
            if errno() == libc::EEXIST {
                continue;
            }
        }
        if let Some(charge) = copy_file(abs, bak, &st) {
            if charge {
                budget_add(dir, size);
            }
            return true;
        }
        if errno() != libc::EEXIST {
            break;
        }
    }
    false
}

/// Saves `[off, off+len)` of a file. A `fallocate` punch or zero range only
/// clears that window, so the window is what goes into the session; the file
/// itself is not copied.
pub fn save_range(abs: &[u8; PMAX], off: u64, len: u64, bak: &mut [u8; PMAX]) -> bool {
    let Some(dir) = sys::session_dir() else {
        return false;
    };
    if len > max_bytes() {
        set_errno(libc::EFBIG);
        return false;
    }
    if !budget_ok(dir, len) {
        set_errno(libc::ENOSPC);
        return false;
    }
    for _ in 0..1000 {
        if !backup_name(dir, bak) {
            return false;
        }
        if crate::blob::copy_range(abs, off, len, bak).is_some() {
            budget_add(dir, len);
            return true;
        }
        if errno() != libc::EEXIST {
            break;
        }
    }
    false
}

// -------------------------------------------------------------- ignore

const DEFAULT_IGNORES: [&[u8]; 4] = [
    b"node_modules",
    b"__pycache__",
    b"test-results",
    b"playwright-report",
];

const DEFAULT_DOT_IGNORES: [&[u8]; 17] = [
    b".git",
    b".cache",
    b".turbo",
    b".next",
    b".nuxt",
    b".vite",
    b".svelte-kit",
    b".parcel-cache",
    b".angular",
    b".nx",
    b".tox",
    b".pytest_cache",
    b".mypy_cache",
    b".ruff_cache",
    b".gradle",
    b".terraform",
    b".dart_tool",
];

static IGN_LOADED: AtomicBool = AtomicBool::new(false);
static IGN_DEFAULT: AtomicBool = AtomicBool::new(true);
static IGN_LEN: AtomicUsize = AtomicUsize::new(0);
static IGN_BUF: sys::SyncCell<[u8; 8192]> = sys::SyncCell::new([0; 8192]);

fn load_ignores() {
    if IGN_LOADED.swap(true, Ordering::Relaxed) {
        return;
    }
    let buf = unsafe { &mut *IGN_BUF.get() };
    if let Some(s) = sys::getenv(c"UNDO_IGNORE") {
        let n = s.len().min(buf.len());
        buf[..n].copy_from_slice(&s[..n]);
        IGN_LEN.store(n, Ordering::Relaxed);
    }
    if let Some(v) = sys::getenv(c"UNDO_DEFAULT_IGNORE") {
        if matches!(v.first(), Some(b'0' | b'n' | b'N')) {
            IGN_DEFAULT.store(false, Ordering::Relaxed);
        }
    }
}

/// True when `seg` appears in `abs` as a whole path component.
fn seg_match(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || hay.len() < needle.len() {
        return false;
    }
    for i in 0..=hay.len() - needle.len() {
        if &hay[i..i + needle.len()] != needle {
            continue;
        }
        let before = if i == 0 { b'/' } else { hay[i - 1] };
        let after = hay.get(i + needle.len()).copied().unwrap_or(0);
        if before == b'/' && (after == b'/' || after == 0) {
            return true;
        }
    }
    false
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len() && hay.windows(needle.len()).any(|w| w == needle)
}

pub fn ignored(abs: &[u8]) -> bool {
    load_ignores();
    if IGN_DEFAULT.load(Ordering::Relaxed) {
        for pat in DEFAULT_IGNORES {
            if seg_match(abs, pat) {
                return true;
            }
        }
        // one strstr-ish scan to skip the whole dot-directory list
        if contains(abs, b"/.") {
            for pat in DEFAULT_DOT_IGNORES {
                if seg_match(abs, pat) {
                    return true;
                }
            }
        }
    }
    let len = IGN_LEN.load(Ordering::Relaxed);
    if len == 0 {
        return false;
    }
    let buf = unsafe { &*IGN_BUF.get() };
    for pat in buf[..len].split(|&b| b == b':') {
        if pat.is_empty() {
            continue;
        }
        if pat[0] == b'/' {
            if abs.starts_with(pat) && matches!(abs.get(pat.len()), None | Some(b'/')) {
                return true;
            }
        } else if seg_match(abs, pat) {
            return true;
        }
    }
    false
}

// --------------------------------------------------------------- dedup

const DEDUP_CAP: usize = 16384;

static DH1: [AtomicU64; DEDUP_CAP] = [const { AtomicU64::new(0) }; DEDUP_CAP];
static DH2: [AtomicU64; DEDUP_CAP] = [const { AtomicU64::new(0) }; DEDUP_CAP];
static DEDUP_COUNT: AtomicUsize = AtomicUsize::new(0);

// Paths this session created: they are removed on undo, so a later write to
// one needs nothing kept, and the write hooks must not copy it.
static CH1: [AtomicU64; DEDUP_CAP] = [const { AtomicU64::new(0) }; DEDUP_CAP];
static CH2: [AtomicU64; DEDUP_CAP] = [const { AtomicU64::new(0) }; DEDUP_CAP];
static CREATED_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Two hashes of different shape, salted with the session directory. The
/// salt means an entry left over from an earlier command can never match:
/// a collision here would not cost an extra backup, it would drop one.
fn path_hash(abs: &[u8], dir: &[u8]) -> (u64, u64) {
    let mut a: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in dir.iter().chain(abs) {
        a ^= u64::from(b);
        a = a.wrapping_mul(0x1000_0000_01b3);
    }
    let mut b: u64 = 5381;
    for &c in dir.iter().chain(abs) {
        b = b.wrapping_mul(33).wrapping_add(u64::from(c));
    }
    b = b.wrapping_add(0x9e37_79b9_7f4a_7c15);
    b = (b ^ (b >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    b = (b ^ (b >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    b ^= b >> 31;
    (if a == 0 { 1 } else { a }, b)
}

/// True when this path already has a backup in this command, so a build
/// rewriting the same file a thousand times saves it once. Best effort: when
/// the table fills we stop deduping, which costs extra backups, never a
/// missed one.
/// Records that this session created `abs`.
pub fn mark_created(abs: &[u8], dir: &[u8]) {
    if CREATED_COUNT.load(Ordering::Relaxed) * 4 >= DEDUP_CAP * 3 {
        return;
    }
    let (h1, h2) = path_hash(abs, dir);
    let mut i = (h1 as usize) & (DEDUP_CAP - 1);
    for _ in 0..DEDUP_CAP {
        let cur = CH1[i].load(Ordering::Relaxed);
        if cur == 0 {
            if CH1[i]
                .compare_exchange(0, h1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                CH2[i].store(h2, Ordering::Relaxed);
                CREATED_COUNT.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        if cur == h1 && CH2[i].load(Ordering::Relaxed) == h2 {
            return;
        }
        i = (i + 1) & (DEDUP_CAP - 1);
    }
}

/// Whether this session created `abs`. Reads only: the write hooks ask it
/// about files they are about to touch, and most of those they did not create.
pub fn created_seen(abs: &[u8], dir: &[u8]) -> bool {
    let (h1, h2) = path_hash(abs, dir);
    let mut i = (h1 as usize) & (DEDUP_CAP - 1);
    for _ in 0..DEDUP_CAP {
        let cur = CH1[i].load(Ordering::Relaxed);
        if cur == 0 {
            return false;
        }
        if cur == h1 && CH2[i].load(Ordering::Relaxed) == h2 {
            return true;
        }
        i = (i + 1) & (DEDUP_CAP - 1);
    }
    false
}

pub fn mod_seen(abs: &[u8], dir: &[u8]) -> bool {
    if DEDUP_COUNT.load(Ordering::Relaxed) * 4 >= DEDUP_CAP * 3 {
        return false;
    }
    let (h1, h2) = path_hash(abs, dir);
    let mut i = (h1 as usize) & (DEDUP_CAP - 1);
    for _ in 0..DEDUP_CAP {
        let cur = DH1[i].load(Ordering::Relaxed);
        if cur == 0 {
            if DH1[i]
                .compare_exchange(0, h1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                DH2[i].store(h2, Ordering::Relaxed);
                DEDUP_COUNT.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            continue;
        }
        if cur == h1 && DH2[i].load(Ordering::Relaxed) == h2 {
            return true;
        }
        i = (i + 1) & (DEDUP_CAP - 1);
    }
    false
}

// -------------------------------------------------------------- xattrs

/// Largest attribute value kept. XATTR_SIZE_MAX is 64 KiB, but a value that
/// big is not the small metadata this exists for, and it would have to live
/// on the stack inside someone else's syscall.
const XATTR_CAP: usize = 8192;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum XKind {
    /// The attribute does not exist, which is itself the state to restore.
    Absent,
    /// Value copied into the session; `out` holds the backup path.
    Saved,
    /// Could not be read or stored, so the change cannot be represented.
    Failed,
}

fn get_xattr(
    path: &[u8; PMAX],
    name: *const c_char,
    nofollow: bool,
    buf: *mut c_void,
    len: usize,
) -> isize {
    unsafe {
        if nofollow {
            libc::lgetxattr(path.as_ptr() as *const c_char, name, buf, len)
        } else {
            libc::getxattr(path.as_ptr() as *const c_char, name, buf, len)
        }
    }
}

pub fn save_xattr(
    path: &[u8; PMAX],
    name: *const c_char,
    nofollow: bool,
    out: &mut [u8; PMAX],
) -> XKind {
    let size = get_xattr(path, name, nofollow, core::ptr::null_mut(), 0);
    if size < 0 {
        return if errno() == libc::ENODATA {
            XKind::Absent
        } else {
            XKind::Failed
        };
    }
    if size as usize > XATTR_CAP {
        return XKind::Failed;
    }
    let mut value = [0u8; XATTR_CAP];
    let n = get_xattr(
        path,
        name,
        nofollow,
        value.as_mut_ptr() as *mut c_void,
        size as usize,
    );
    if n < 0 {
        return XKind::Failed;
    }
    let n = n as usize;

    let Some(dir) = sys::session_dir() else {
        return XKind::Failed;
    };
    if !backup_name(dir, out) {
        return XKind::Failed;
    }
    let Some(real_open) = crate::real_sym!(
        b"open\0",
        unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int
    ) else {
        return XKind::Failed;
    };
    let fd = unsafe {
        real_open(
            out.as_ptr() as *const c_char,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return XKind::Failed;
    }
    let w = unsafe { libc::write(fd, value.as_ptr() as *const c_void, n) };
    unsafe { libc::close(fd) };
    if w as usize == n {
        XKind::Saved
    } else {
        unsafe { libc::unlink(out.as_ptr() as *const c_char) };
        XKind::Failed
    }
}

/// Copies every extended attribute from src to dst, so a backup taken by
/// copy keeps the labels and user attributes the original had.
pub fn copy_xattrs(src: &[u8], dst: &[u8]) {
    let mut names = [0u8; 4096];
    let n = unsafe {
        libc::llistxattr(
            src.as_ptr() as *const c_char,
            names.as_mut_ptr() as *mut c_char,
            names.len(),
        )
    };
    if n <= 0 {
        return;
    }
    let n = n as usize;
    let mut value = [0u8; XATTR_CAP];
    let mut i = 0;
    while i < n {
        let end = match names[i..n].iter().position(|&b| b == 0) {
            Some(p) => i + p,
            None => break,
        };
        if end > i {
            let name = names[i..end].as_ptr() as *const c_char;
            let vn = unsafe {
                libc::lgetxattr(
                    src.as_ptr() as *const c_char,
                    name,
                    value.as_mut_ptr() as *mut c_void,
                    value.len(),
                )
            };
            if vn >= 0 {
                unsafe {
                    libc::lsetxattr(
                        dst.as_ptr() as *const c_char,
                        name,
                        value.as_ptr() as *const c_void,
                        vn as usize,
                        0,
                    );
                }
            }
        }
        i = end + 1;
    }
}
