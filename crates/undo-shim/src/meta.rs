//! Ownership, timestamps and extended attributes.
//!
//! The original covers `chmod` and nothing else, which is the one metadata
//! field you notice. These three are the rest of what a command can change
//! without touching content, and all three are recoverable: the old value is
//! recorded next to the new one, so undo and redo are both exact.

#![allow(non_snake_case)]

use crate::real;

use core::ffi::{CStr, c_char, c_int};
use libc::{gid_t, uid_t};

use crate::store::{XKind, ignored, jwrite, save_xattr};
use crate::sys::{AT_FDCWD, PMAX, Reentry, abs_path, armed, cbytes, fd_path, fmt_u64};

const IDS_CAP: usize = 24;
const TS_CAP: usize = 40;

fn fmt_ids(uid: u32, gid: u32, out: &mut [u8; IDS_CAP]) -> usize {
    let mut n = fmt_u64(u64::from(uid), out);
    out[n] = b':';
    n += 1;
    n + fmt_u64(u64::from(gid), &mut out[n..])
}

/// `sec.nsec`, the form the journal and the replayer agree on.
fn fmt_ts(sec: i64, nsec: i64, out: &mut [u8; TS_CAP]) -> usize {
    let mut n = if sec < 0 {
        out[0] = b'-';
        1 + fmt_u64(sec.unsigned_abs(), &mut out[1..])
    } else {
        fmt_u64(sec as u64, out)
    };
    out[n] = b'.';
    n += 1;
    n + fmt_u64(nsec.max(0) as u64, &mut out[n..])
}

fn stat_of(path: &[u8; PMAX], nofollow: bool) -> Option<libc::stat> {
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    let rc = unsafe {
        if nofollow {
            libc::lstat(path.as_ptr() as *const c_char, &mut st)
        } else {
            libc::stat(path.as_ptr() as *const c_char, &mut st)
        }
    };
    (rc == 0).then_some(st)
}

// ------------------------------------------------------------- ownership

fn chown_pre(
    dirfd: c_int,
    path: *const c_char,
    uid: uid_t,
    gid: gid_t,
    abs: &mut [u8; PMAX],
    old: &mut [u8; IDS_CAP],
    new: &mut [u8; IDS_CAP],
) -> (usize, usize, bool) {
    if abs_path(dirfd, path, abs).is_none() || ignored(cbytes(abs)) {
        return (0, 0, false);
    }
    let Some(st) = stat_of(abs, true) else {
        return (0, 0, false);
    };
    let olen = fmt_ids(st.st_uid, st.st_gid, old);
    let nlen = fmt_ids(uid, gid, new);
    (olen, nlen, true)
}

fn chown_post(rc: c_int, abs: &[u8; PMAX], old: &[u8], new: &[u8], ok: bool) {
    if rc != 0 || !ok || old == new {
        return;
    }
    jwrite(b"chown", &[cbytes(abs), old, new]);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn chown(path: *const c_char, uid: uid_t, gid: gid_t) -> c_int {
    let real = real!(
        b"chown\0",
        unsafe extern "C" fn(*const c_char, uid_t, gid_t) -> c_int
    );
    if !armed() {
        return real(path, uid, gid);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path, uid, gid),
    };
    let mut abs = [0u8; PMAX];
    let mut old = [0u8; IDS_CAP];
    let mut new = [0u8; IDS_CAP];
    let (olen, nlen, ok) = chown_pre(AT_FDCWD, path, uid, gid, &mut abs, &mut old, &mut new);
    let rc = real(path, uid, gid);
    chown_post(rc, &abs, &old[..olen], &new[..nlen], ok);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn lchown(path: *const c_char, uid: uid_t, gid: gid_t) -> c_int {
    let real = real!(
        b"lchown\0",
        unsafe extern "C" fn(*const c_char, uid_t, gid_t) -> c_int
    );
    if !armed() {
        return real(path, uid, gid);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path, uid, gid),
    };
    let mut abs = [0u8; PMAX];
    let mut old = [0u8; IDS_CAP];
    let mut new = [0u8; IDS_CAP];
    let (olen, nlen, ok) = chown_pre(AT_FDCWD, path, uid, gid, &mut abs, &mut old, &mut new);
    let rc = real(path, uid, gid);
    chown_post(rc, &abs, &old[..olen], &new[..nlen], ok);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fchownat(
    dirfd: c_int,
    path: *const c_char,
    uid: uid_t,
    gid: gid_t,
    flags: c_int,
) -> c_int {
    let real = real!(
        b"fchownat\0",
        unsafe extern "C" fn(c_int, *const c_char, uid_t, gid_t, c_int) -> c_int
    );
    if !armed() {
        return real(dirfd, path, uid, gid, flags);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(dirfd, path, uid, gid, flags),
    };
    let mut abs = [0u8; PMAX];
    let mut old = [0u8; IDS_CAP];
    let mut new = [0u8; IDS_CAP];
    let (olen, nlen, ok) = chown_pre(dirfd, path, uid, gid, &mut abs, &mut old, &mut new);
    let rc = real(dirfd, path, uid, gid, flags);
    chown_post(rc, &abs, &old[..olen], &new[..nlen], ok);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fchown(fd: c_int, uid: uid_t, gid: gid_t) -> c_int {
    let real = real!(
        b"fchown\0",
        unsafe extern "C" fn(c_int, uid_t, gid_t) -> c_int
    );
    if !armed() {
        return real(fd, uid, gid);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, uid, gid),
    };
    let mut abs = [0u8; PMAX];
    let mut old = [0u8; IDS_CAP];
    let mut new = [0u8; IDS_CAP];
    let mut olen = 0;
    let mut nlen = 0;
    let mut ok = false;
    if fd_path(fd, &mut abs).is_some() && !ignored(cbytes(&abs)) {
        let mut st: libc::stat = unsafe { core::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } == 0 {
            olen = fmt_ids(st.st_uid, st.st_gid, &mut old);
            nlen = fmt_ids(uid, gid, &mut new);
            ok = true;
        }
    }
    let rc = real(fd, uid, gid);
    chown_post(rc, &abs, &old[..olen], &new[..nlen], ok);
    rc
}

// ------------------------------------------------------------ timestamps

fn utime_post(rc: c_int, abs: &[u8; PMAX], before: &libc::stat, nofollow: bool) {
    if rc != 0 {
        return;
    }
    // Stat after the call rather than decoding the arguments: it handles
    // UTIME_NOW, UTIME_OMIT and a NULL times array for free.
    let Some(after) = stat_of(abs, nofollow) else {
        return;
    };
    if after.st_atime == before.st_atime
        && after.st_atime_nsec == before.st_atime_nsec
        && after.st_mtime == before.st_mtime
        && after.st_mtime_nsec == before.st_mtime_nsec
    {
        return;
    }
    let mut oa = [0u8; TS_CAP];
    let mut om = [0u8; TS_CAP];
    let mut na = [0u8; TS_CAP];
    let mut nm = [0u8; TS_CAP];
    let oan = fmt_ts(before.st_atime, before.st_atime_nsec, &mut oa);
    let omn = fmt_ts(before.st_mtime, before.st_mtime_nsec, &mut om);
    let nan = fmt_ts(after.st_atime, after.st_atime_nsec, &mut na);
    let nmn = fmt_ts(after.st_mtime, after.st_mtime_nsec, &mut nm);
    jwrite(
        b"utime",
        &[cbytes(abs), &oa[..oan], &om[..omn], &na[..nan], &nm[..nmn]],
    );
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn utimensat(
    dirfd: c_int,
    path: *const c_char,
    times: *const libc::timespec,
    flags: c_int,
) -> c_int {
    let real = real!(
        b"utimensat\0",
        unsafe extern "C" fn(c_int, *const c_char, *const libc::timespec, c_int) -> c_int
    );
    if !armed() || path.is_null() {
        return real(dirfd, path, times, flags);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(dirfd, path, times, flags),
    };
    let nofollow = flags & libc::AT_SYMLINK_NOFOLLOW != 0;
    let mut abs = [0u8; PMAX];
    let mut before: libc::stat = unsafe { core::mem::zeroed() };
    let mut have = false;
    if abs_path(dirfd, path, &mut abs).is_some() && !ignored(cbytes(&abs)) {
        if let Some(st) = stat_of(&abs, nofollow) {
            before = st;
            have = true;
        }
    }
    let rc = real(dirfd, path, times, flags);
    if have {
        utime_post(rc, &abs, &before, nofollow);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn futimens(fd: c_int, times: *const libc::timespec) -> c_int {
    let real = real!(
        b"futimens\0",
        unsafe extern "C" fn(c_int, *const libc::timespec) -> c_int
    );
    if !armed() {
        return real(fd, times);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, times),
    };
    let mut abs = [0u8; PMAX];
    let mut before: libc::stat = unsafe { core::mem::zeroed() };
    let mut have = false;
    if fd_path(fd, &mut abs).is_some() && !ignored(cbytes(&abs)) {
        if unsafe { libc::fstat(fd, &mut before) } == 0 {
            have = true;
        }
    }
    let rc = real(fd, times);
    if have {
        utime_post(rc, &abs, &before, false);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn utimes(path: *const c_char, times: *const libc::timeval) -> c_int {
    let real = real!(
        b"utimes\0",
        unsafe extern "C" fn(*const c_char, *const libc::timeval) -> c_int
    );
    if !armed() || path.is_null() {
        return real(path, times);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path, times),
    };
    let mut abs = [0u8; PMAX];
    let mut before: libc::stat = unsafe { core::mem::zeroed() };
    let mut have = false;
    if abs_path(AT_FDCWD, path, &mut abs).is_some() && !ignored(cbytes(&abs)) {
        if let Some(st) = stat_of(&abs, true) {
            before = st;
            have = true;
        }
    }
    let rc = real(path, times);
    if have {
        utime_post(rc, &abs, &before, true);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn utime(path: *const c_char, times: *const libc::utimbuf) -> c_int {
    let real = real!(
        b"utime\0",
        unsafe extern "C" fn(*const c_char, *const libc::utimbuf) -> c_int
    );
    if !armed() || path.is_null() {
        return real(path, times);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path, times),
    };
    let mut abs = [0u8; PMAX];
    let mut before: libc::stat = unsafe { core::mem::zeroed() };
    let mut have = false;
    if abs_path(AT_FDCWD, path, &mut abs).is_some() && !ignored(cbytes(&abs)) {
        if let Some(st) = stat_of(&abs, true) {
            before = st;
            have = true;
        }
    }
    let rc = real(path, times);
    if have {
        utime_post(rc, &abs, &before, true);
    }
    rc
}

// --------------------------------------------------- extended attributes

fn xattr_pre(
    dirfd: c_int,
    path: *const c_char,
    name: *const c_char,
    nofollow: bool,
    abs: &mut [u8; PMAX],
    old: &mut [u8; PMAX],
) -> XKind {
    if abs_path(dirfd, path, abs).is_none() || ignored(cbytes(abs)) {
        return XKind::Failed;
    }
    save_xattr(abs, name, nofollow, old)
}

fn xattr_post(
    rc: c_int,
    abs: &[u8; PMAX],
    name: *const c_char,
    nofollow: bool,
    old: &[u8; PMAX],
    old_kind: XKind,
) {
    if rc != 0 || old_kind == XKind::Failed {
        return;
    }
    let mut newbak = [0u8; PMAX];
    let new_kind = save_xattr(abs, name, nofollow, &mut newbak);
    // Without both sides the pair cannot be replayed in both directions, so
    // an attribute we could not read is simply not claimed.
    if new_kind == XKind::Failed {
        return;
    }
    if old_kind == XKind::Absent && new_kind == XKind::Absent {
        return;
    }
    let attr = unsafe { CStr::from_ptr(name) }.to_bytes();
    let old_field: &[u8] = if old_kind == XKind::Saved {
        cbytes(old)
    } else {
        b"-"
    };
    let new_field: &[u8] = if new_kind == XKind::Saved {
        cbytes(&newbak)
    } else {
        b"-"
    };
    jwrite(b"xattr", &[cbytes(abs), attr, old_field, new_field]);
}

type SetFn = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    *const core::ffi::c_void,
    libc::size_t,
    c_int,
) -> c_int;
type RemoveFn = unsafe extern "C" fn(*const c_char, *const c_char) -> c_int;

fn set_path(
    real: SetFn,
    dirfd: c_int,
    path: *const c_char,
    name: *const c_char,
    value: *const core::ffi::c_void,
    size: libc::size_t,
    flags: c_int,
    nofollow: bool,
) -> c_int {
    if !armed() {
        return unsafe { real(path, name, value, size, flags) };
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return unsafe { real(path, name, value, size, flags) },
    };
    let mut abs = [0u8; PMAX];
    let mut old = [0u8; PMAX];
    let old_kind = xattr_pre(dirfd, path, name, nofollow, &mut abs, &mut old);
    let rc = unsafe { real(path, name, value, size, flags) };
    xattr_post(rc, &abs, name, nofollow, &old, old_kind);
    rc
}

fn remove_path(
    real: RemoveFn,
    dirfd: c_int,
    path: *const c_char,
    name: *const c_char,
    nofollow: bool,
) -> c_int {
    if !armed() {
        return unsafe { real(path, name) };
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return unsafe { real(path, name) },
    };
    let mut abs = [0u8; PMAX];
    let mut old = [0u8; PMAX];
    let old_kind = xattr_pre(dirfd, path, name, nofollow, &mut abs, &mut old);
    let rc = unsafe { real(path, name) };
    xattr_post(rc, &abs, name, nofollow, &old, old_kind);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn setxattr(
    path: *const c_char,
    name: *const c_char,
    value: *const core::ffi::c_void,
    size: libc::size_t,
    flags: c_int,
) -> c_int {
    let real = real!(b"setxattr\0", SetFn);
    set_path(real, AT_FDCWD, path, name, value, size, flags, false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsetxattr(
    path: *const c_char,
    name: *const c_char,
    value: *const core::ffi::c_void,
    size: libc::size_t,
    flags: c_int,
) -> c_int {
    let real = real!(b"lsetxattr\0", SetFn);
    set_path(real, AT_FDCWD, path, name, value, size, flags, true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn removexattr(path: *const c_char, name: *const c_char) -> c_int {
    let real = real!(b"removexattr\0", RemoveFn);
    remove_path(real, AT_FDCWD, path, name, false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn lremovexattr(path: *const c_char, name: *const c_char) -> c_int {
    let real = real!(b"lremovexattr\0", RemoveFn);
    remove_path(real, AT_FDCWD, path, name, true)
}

/// Both fd variants go through the same two helpers with the descriptor
/// resolved to a name first.
fn fd_xattr_path(fd: c_int, abs: &mut [u8; PMAX]) -> bool {
    fd_path(fd, abs).is_some() && !ignored(cbytes(abs))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fsetxattr(
    fd: c_int,
    name: *const c_char,
    value: *const core::ffi::c_void,
    size: libc::size_t,
    flags: c_int,
) -> c_int {
    type FdSetFn = unsafe extern "C" fn(
        c_int,
        *const c_char,
        *const core::ffi::c_void,
        libc::size_t,
        c_int,
    ) -> c_int;
    let real = real!(b"fsetxattr\0", FdSetFn);
    if !armed() {
        return real(fd, name, value, size, flags);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, name, value, size, flags),
    };
    let mut abs = [0u8; PMAX];
    let mut old = [0u8; PMAX];
    let mut old_kind = XKind::Failed;
    if fd_xattr_path(fd, &mut abs) {
        old_kind = save_xattr(&abs, name, false, &mut old);
    }
    let rc = real(fd, name, value, size, flags);
    xattr_post(rc, &abs, name, false, &old, old_kind);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fremovexattr(fd: c_int, name: *const c_char) -> c_int {
    type FdRemoveFn = unsafe extern "C" fn(c_int, *const c_char) -> c_int;
    let real = real!(b"fremovexattr\0", FdRemoveFn);
    if !armed() {
        return real(fd, name);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, name),
    };
    let mut abs = [0u8; PMAX];
    let mut old = [0u8; PMAX];
    let mut old_kind = XKind::Failed;
    if fd_xattr_path(fd, &mut abs) {
        old_kind = save_xattr(&abs, name, false, &mut old);
    }
    let rc = real(fd, name);
    xattr_post(rc, &abs, name, false, &old, old_kind);
    rc
}
