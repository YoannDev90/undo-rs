//! libundo.so -- an `LD_PRELOAD` shim that journals destructive libc calls
//! so the `undo` CLI can revert them.
//!
//! Armed only when `UNDO_SESSION` points at a session directory. For every
//! destructive call it saves the affected file into `$UNDO_SESSION/data/`
//! (hardlink, reflink or copy) and appends a record to the journal.
//!
//! Rules for anything added here: no allocation, no formatting, no panics,
//! and every libc function this file interposes must be called through its
//! `real!` pointer, never by name.

#![allow(non_snake_case)]
// every function here is an `unsafe extern "C"` entry point; wrapping each
// body again in `unsafe {}` would add noise without adding a check
#![allow(unsafe_op_in_unsafe_fn)]
// The interposed functions carry libc's contract, not one of their own: a
// safety note on each would be a hundred copies of "same as libc's unlink".
// The casts are what lets this file build where `mode_t`, `off_t` or `size_t`
// are not the host's width, which is why clippy calls them unnecessary here.
// The helpers take the parameters the libc calls take.
#![allow(
    clippy::missing_safety_doc,
    clippy::unnecessary_cast,
    clippy::too_many_arguments
)]

mod blob;
mod meta;
mod store;
mod sys;

use core::ffi::{c_char, c_int, c_void};
use libc::{c_uint, dev_t, mode_t, off_t, size_t, ssize_t};

use store::{
    XKind, created_seen, ignored, jwrite, mark_created, mod_seen, save_file, save_range, save_xattr,
};
use sys::{AT_FDCWD, PMAX, Reentry, abs_path, armed, cbytes, errno, fd_path, fmt_octal, tls};

type OpenAtFn = unsafe extern "C" fn(c_int, *const c_char, c_int, ...) -> c_int;

const RENAME_EXCHANGE: c_int = 1 << 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Skip,
    /// regular file, backup taken
    Saved,
    /// symlink, target recorded
    Symlink,
    /// existed but could not be saved
    Lost,
    /// did not exist and is being created
    Created,
    Renamed,
    RenamedBak,
    Exchange,
}

fn is_reg(st: &libc::stat) -> bool {
    (st.st_mode as u32 & libc::S_IFMT) == libc::S_IFREG
}

fn is_lnk(st: &libc::stat) -> bool {
    (st.st_mode as u32 & libc::S_IFMT) == libc::S_IFLNK
}

fn is_dir(st: &libc::stat) -> bool {
    (st.st_mode as u32 & libc::S_IFMT) == libc::S_IFDIR
}

fn lstat(path: &[u8; PMAX]) -> Option<libc::stat> {
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    let rc = unsafe { libc::lstat(path.as_ptr() as *const c_char, &mut st) };
    (rc == 0).then_some(st)
}

// ------------------------------------------------------------ unlink

fn unlink_pre(
    dirfd: c_int,
    path: *const c_char,
    abs: &mut [u8; PMAX],
    bak: &mut [u8; PMAX],
    lnk: &mut [u8; PMAX],
) -> Kind {
    if abs_path(dirfd, path, abs).is_none() {
        return Kind::Skip;
    }
    let Some(st) = lstat(abs) else {
        return Kind::Skip;
    };
    if is_lnk(&st) {
        let n = unsafe {
            libc::readlink(
                abs.as_ptr() as *const c_char,
                lnk.as_mut_ptr() as *mut c_char,
                PMAX - 1,
            )
        };
        if n >= 0 {
            lnk[n as usize] = 0;
            return Kind::Symlink;
        }
        return Kind::Skip;
    }
    if is_reg(&st) {
        if ignored(cbytes(abs)) {
            return Kind::Skip;
        }
        return if save_file(abs, false, bak) {
            Kind::Saved
        } else {
            Kind::Lost
        };
    }
    Kind::Skip
}

fn unlink_post(rc: c_int, abs: &[u8; PMAX], bak: &[u8; PMAX], lnk: &[u8; PMAX], kind: Kind) {
    if rc == 0 {
        match kind {
            Kind::Saved => jwrite(b"unlink", &[cbytes(abs), cbytes(bak)]),
            Kind::Symlink => jwrite(b"rmlink", &[cbytes(abs), cbytes(lnk)]),
            Kind::Lost => jwrite(b"lost", &[cbytes(abs), b"unlink"]),
            _ => {}
        }
    } else if kind == Kind::Saved {
        unsafe { libc::unlink(bak.as_ptr() as *const c_char) };
    }
}

fn rmdir_pre(dirfd: c_int, path: *const c_char, abs: &mut [u8; PMAX], mode: &mut [u8; 8]) -> usize {
    if abs_path(dirfd, path, abs).is_none() {
        return 0;
    }
    let Some(st) = lstat(abs) else { return 0 };
    if !is_dir(&st) || ignored(cbytes(abs)) {
        return 0;
    }
    fmt_octal(st.st_mode as u32 & 0o7777, mode)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn unlink(path: *const c_char) -> c_int {
    let real = real!(b"unlink\0", unsafe extern "C" fn(*const c_char) -> c_int);
    if !armed() {
        return real(path);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path),
    };
    let mut abs = [0u8; PMAX];
    let mut bak = [0u8; PMAX];
    let mut lnk = [0u8; PMAX];
    let kind = unlink_pre(AT_FDCWD, path, &mut abs, &mut bak, &mut lnk);
    let rc = real(path);
    unlink_post(rc, &abs, &bak, &lnk, kind);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn unlinkat(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int {
    let real = real!(
        b"unlinkat\0",
        unsafe extern "C" fn(c_int, *const c_char, c_int) -> c_int
    );
    if !armed() {
        return real(dirfd, path, flags);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(dirfd, path, flags),
    };
    let mut abs = [0u8; PMAX];
    let mut bak = [0u8; PMAX];
    let mut lnk = [0u8; PMAX];
    let mut mode = [0u8; 8];
    let mut mlen = 0;
    let mut kind = Kind::Skip;
    let mut acls: Option<DirAcls> = None;
    if flags & libc::AT_REMOVEDIR != 0 {
        mlen = rmdir_pre(dirfd, path, &mut abs, &mut mode);
        if mlen > 0 {
            acls = Some(save_dir_acls(&abs));
        }
    } else {
        kind = unlink_pre(dirfd, path, &mut abs, &mut bak, &mut lnk);
    }
    let rc = real(dirfd, path, flags);
    if flags & libc::AT_REMOVEDIR != 0 {
        if rc == 0 && mlen > 0 {
            if let Some(a) = &acls {
                journal_acls(&abs, a, false);
            }
            jwrite(b"rmdir", &[cbytes(&abs), &mode[..mlen]]);
        } else if let Some(a) = &acls {
            drop_dir_acls(a);
        }
    } else {
        unlink_post(rc, &abs, &bak, &lnk, kind);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rmdir(path: *const c_char) -> c_int {
    let real = real!(b"rmdir\0", unsafe extern "C" fn(*const c_char) -> c_int);
    if !armed() {
        return real(path);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path),
    };
    let mut abs = [0u8; PMAX];
    let mut mode = [0u8; 8];
    let mlen = rmdir_pre(AT_FDCWD, path, &mut abs, &mut mode);
    let acls = if mlen > 0 {
        Some(save_dir_acls(&abs))
    } else {
        None
    };
    let rc = real(path);
    if rc == 0 && mlen > 0 {
        if let Some(a) = &acls {
            journal_acls(&abs, a, false);
        }
        jwrite(b"rmdir", &[cbytes(&abs), &mode[..mlen]]);
    } else if let Some(a) = &acls {
        drop_dir_acls(a);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remove(path: *const c_char) -> c_int {
    let real = real!(b"remove\0", unsafe extern "C" fn(*const c_char) -> c_int);
    if !armed() {
        return real(path);
    }
    let mut abs = [0u8; PMAX];
    let is_directory = abs_path(AT_FDCWD, path, &mut abs).is_some()
        && lstat(&abs).map(|st| is_dir(&st)).unwrap_or(false);
    if is_directory {
        return rmdir(path);
    }
    unlink(path)
}

// ------------------------------------------------------------ rename

fn rename_pre(
    ofd: c_int,
    oldp: *const c_char,
    nfd: c_int,
    newp: *const c_char,
    flags: c_int,
    absold: &mut [u8; PMAX],
    absnew: &mut [u8; PMAX],
    bak: &mut [u8; PMAX],
) -> Kind {
    if abs_path(ofd, oldp, absold).is_none() || abs_path(nfd, newp, absnew).is_none() {
        return Kind::Skip;
    }
    // Skip only when the move stays entirely inside ignored trees; a move
    // that rescues a file out of one must stay recoverable.
    if ignored(cbytes(absold)) && ignored(cbytes(absnew)) {
        return Kind::Skip;
    }
    if flags & RENAME_EXCHANGE != 0 {
        return Kind::Exchange;
    }
    if let Some(st) = lstat(absnew) {
        if is_reg(&st) && save_file(absnew, false, bak) {
            return Kind::RenamedBak;
        }
    }
    Kind::Renamed
}

fn rename_post(rc: c_int, absold: &[u8; PMAX], absnew: &[u8; PMAX], bak: &[u8; PMAX], kind: Kind) {
    if rc == 0 {
        match kind {
            Kind::Renamed => jwrite(b"rename", &[cbytes(absold), cbytes(absnew), b"-"]),
            Kind::RenamedBak => jwrite(b"rename", &[cbytes(absold), cbytes(absnew), cbytes(bak)]),
            Kind::Exchange => jwrite(b"exchange", &[cbytes(absold), cbytes(absnew)]),
            _ => {}
        }
    } else if kind == Kind::RenamedBak {
        unsafe { libc::unlink(bak.as_ptr() as *const c_char) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rename(oldp: *const c_char, newp: *const c_char) -> c_int {
    let real = real!(
        b"rename\0",
        unsafe extern "C" fn(*const c_char, *const c_char) -> c_int
    );
    if !armed() {
        return real(oldp, newp);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(oldp, newp),
    };
    let mut absold = [0u8; PMAX];
    let mut absnew = [0u8; PMAX];
    let mut bak = [0u8; PMAX];
    let kind = rename_pre(
        AT_FDCWD,
        oldp,
        AT_FDCWD,
        newp,
        0,
        &mut absold,
        &mut absnew,
        &mut bak,
    );
    let rc = real(oldp, newp);
    rename_post(rc, &absold, &absnew, &bak, kind);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn renameat(
    ofd: c_int,
    oldp: *const c_char,
    nfd: c_int,
    newp: *const c_char,
) -> c_int {
    let real = real!(
        b"renameat\0",
        unsafe extern "C" fn(c_int, *const c_char, c_int, *const c_char) -> c_int
    );
    if !armed() {
        return real(ofd, oldp, nfd, newp);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(ofd, oldp, nfd, newp),
    };
    let mut absold = [0u8; PMAX];
    let mut absnew = [0u8; PMAX];
    let mut bak = [0u8; PMAX];
    let kind = rename_pre(ofd, oldp, nfd, newp, 0, &mut absold, &mut absnew, &mut bak);
    let rc = real(ofd, oldp, nfd, newp);
    rename_post(rc, &absold, &absnew, &bak, kind);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn renameat2(
    ofd: c_int,
    oldp: *const c_char,
    nfd: c_int,
    newp: *const c_char,
    flags: c_int,
) -> c_int {
    let real = real!(
        b"renameat2\0",
        unsafe extern "C" fn(c_int, *const c_char, c_int, *const c_char, c_int) -> c_int
    );
    if !armed() {
        return real(ofd, oldp, nfd, newp, flags);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(ofd, oldp, nfd, newp, flags),
    };
    let mut absold = [0u8; PMAX];
    let mut absnew = [0u8; PMAX];
    let mut bak = [0u8; PMAX];
    let kind = rename_pre(
        ofd,
        oldp,
        nfd,
        newp,
        flags,
        &mut absold,
        &mut absnew,
        &mut bak,
    );
    let rc = real(ofd, oldp, nfd, newp, flags);
    rename_post(rc, &absold, &absnew, &bak, kind);
    rc
}

// ------------------------------------------------------------- create

fn journal_created(dirfd: c_int, path: *const c_char) {
    let mut abs = [0u8; PMAX];
    if abs_path(dirfd, path, &mut abs).is_some() && !ignored(cbytes(&abs)) {
        jwrite(b"create", &[cbytes(&abs)]);
    }
}

// ------------------------------------------------- special files

/// A fifo, a socket or a device node has no content to copy and no `open` to
/// hang a backup on, so the journal keeps what it takes to make one again:
/// the path, the file type and the mode. `mknod` is allowed unprivileged for
/// everything but character and block devices.
fn node_kind(mode: u32) -> Option<(u8, u32)> {
    let bit = match mode & libc::S_IFMT as u32 {
        m if m == libc::S_IFIFO as u32 => b'p',
        m if m == libc::S_IFSOCK as u32 => b's',
        m if m == libc::S_IFCHR as u32 => b'c',
        m if m == libc::S_IFBLK as u32 => b'b',
        m if m == libc::S_IFREG as u32 => b'r',
        _ => return None,
    };
    Some((bit, mode & 0o7777))
}

fn journal_node_abs(abs: &[u8; PMAX], rdev: u64) {
    let Some(st) = lstat(abs) else { return };
    if ignored(cbytes(abs)) {
        return;
    }
    let Some((kind, mode)) = node_kind(st.st_mode as u32) else {
        return;
    };
    let mut oct = [0u8; 8];
    let n = fmt_octal(mode, &mut oct);
    let mut dev = [0u8; 24];
    let d = sys::fmt_u64(rdev, &mut dev);
    jwrite(b"node", &[cbytes(abs), &[kind], &oct[..n], &dev[..d]]);
}

fn journal_node(dirfd: c_int, path: *const c_char, rdev: u64) {
    let mut abs = [0u8; PMAX];
    if abs_path(dirfd, path, &mut abs).is_some() {
        journal_node_abs(&abs, rdev);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkfifo(path: *const c_char, mode: mode_t) -> c_int {
    let real = real!(
        b"mkfifo\0",
        unsafe extern "C" fn(*const c_char, mode_t) -> c_int
    );
    if !armed() {
        return real(path, mode);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path, mode),
    };
    let rc = real(path, mode);
    if rc == 0 {
        journal_node(AT_FDCWD, path, 0);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkfifoat(dirfd: c_int, path: *const c_char, mode: mode_t) -> c_int {
    let real = real!(
        b"mkfifoat\0",
        unsafe extern "C" fn(c_int, *const c_char, mode_t) -> c_int
    );
    if !armed() {
        return real(dirfd, path, mode);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(dirfd, path, mode),
    };
    let rc = real(dirfd, path, mode);
    if rc == 0 {
        journal_node(dirfd, path, 0);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mknod(path: *const c_char, mode: mode_t, dev: dev_t) -> c_int {
    let real = real!(
        b"mknod\0",
        unsafe extern "C" fn(*const c_char, mode_t, dev_t) -> c_int
    );
    if !armed() {
        return real(path, mode, dev);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path, mode, dev),
    };
    let rc = real(path, mode, dev);
    if rc == 0 {
        journal_node(AT_FDCWD, path, dev as u64);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mknodat(
    dirfd: c_int,
    path: *const c_char,
    mode: mode_t,
    dev: dev_t,
) -> c_int {
    let real = real!(
        b"mknodat\0",
        unsafe extern "C" fn(c_int, *const c_char, mode_t, dev_t) -> c_int
    );
    if !armed() {
        return real(dirfd, path, mode, dev);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(dirfd, path, mode, dev),
    };
    let rc = real(dirfd, path, mode, dev);
    if rc == 0 {
        journal_node(dirfd, path, dev as u64);
    }
    rc
}

/// The path of a unix socket address, if it is a pathname one.
unsafe fn unix_path(addr: *const libc::sockaddr, len: libc::socklen_t) -> Option<*const c_char> {
    if addr.is_null() || (len as usize) < core::mem::size_of::<libc::sa_family_t>() {
        return None;
    }
    let family = unsafe { *(addr as *const libc::sa_family_t) };
    if family != libc::AF_UNIX as libc::sa_family_t {
        return None;
    }
    let un = addr as *const libc::sockaddr_un;
    let at = unsafe { (*un).sun_path.as_ptr() };
    // an abstract socket starts with a NUL and leaves nothing on disk
    if unsafe { *at } == 0 {
        return None;
    }
    Some(at)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bind(
    fd: c_int,
    addr: *const libc::sockaddr,
    len: libc::socklen_t,
) -> c_int {
    let real = real!(
        b"bind\0",
        unsafe extern "C" fn(c_int, *const libc::sockaddr, libc::socklen_t) -> c_int
    );
    if !armed() {
        return real(fd, addr, len);
    }
    // read the address before the call: binding moves it into the socket
    let at = unsafe { unix_path(addr, len) };
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, addr, len),
    };
    let rc = real(fd, addr, len);
    if rc == 0 {
        if let Some(at) = at {
            journal_node(AT_FDCWD, at, 0);
        }
    }
    rc
}

// ------------------------------------------------------- directory ACLs

const ACL_ACCESS: &[u8] = b"system.posix_acl_access";
const ACL_ACCESS_C: &[u8] = b"system.posix_acl_access\0";
const ACL_DEFAULT: &[u8] = b"system.posix_acl_default";
const ACL_DEFAULT_C: &[u8] = b"system.posix_acl_default\0";

/// The two ACLs a directory can carry, saved as xattr backups. `chmod`
/// cannot lose named entries, but recreating a directory from its mode can.
struct DirAcls {
    access: [u8; PMAX],
    access_saved: bool,
    default: [u8; PMAX],
    default_saved: bool,
}

fn save_dir_acls(abs: &[u8; PMAX]) -> DirAcls {
    let mut a = DirAcls {
        access: [0u8; PMAX],
        access_saved: false,
        default: [0u8; PMAX],
        default_saved: false,
    };
    a.access_saved = save_xattr(
        abs,
        ACL_ACCESS_C.as_ptr() as *const c_char,
        false,
        &mut a.access,
    ) == XKind::Saved;
    a.default_saved = save_xattr(
        abs,
        ACL_DEFAULT_C.as_ptr() as *const c_char,
        false,
        &mut a.default,
    ) == XKind::Saved;
    a
}

fn drop_dir_acls(a: &DirAcls) {
    let slots = [(&a.access, a.access_saved), (&a.default, a.default_saved)];
    for (bak, saved) in slots {
        if saved {
            unsafe { libc::unlink(bak.as_ptr() as *const c_char) };
        }
    }
}

fn journal_acls(abs: &[u8; PMAX], a: &DirAcls, added: bool) {
    let slots = [
        (&a.access, a.access_saved, ACL_ACCESS),
        (&a.default, a.default_saved, ACL_DEFAULT),
    ];
    for (bak, saved, name) in slots {
        if !saved {
            continue;
        }
        if added {
            jwrite(b"xattr", &[cbytes(abs), name, b"-", cbytes(bak)]);
        } else {
            jwrite(b"xattr", &[cbytes(abs), name, cbytes(bak), b"-"]);
        }
    }
}

/// A directory is undone with rmdir, not unlink, so it gets its own op the
/// way the C shim does it.
///
/// An ACL survives as two `xattr` entries rather than as new op fields: a
/// directory recreated from its mode alone would otherwise lose an access
/// ACL inherited from the parent's default ACL. Writing them after the
/// `mkdir` line makes reverse replay remove the ACL before the rmdir and
/// redo set it after the mkdir.
///
/// The mode needs the same treatment when the caller asked for one: redo
/// recreates the directory with `0777 & ~umask`. A caller that passed 0777
/// gets exactly that, so nothing is written and the journal stays identical
/// to the original's; anything else gets a `chmod` entry with the mode the
/// directory actually ended up with.
fn journal_dir_created(dirfd: c_int, path: *const c_char, mode: mode_t) {
    let mut abs = [0u8; PMAX];
    if abs_path(dirfd, path, &mut abs).is_some() && !ignored(cbytes(&abs)) {
        jwrite(b"mkdir", &[cbytes(&abs)]);
        if mode & 0o777 != 0o777 {
            if let Some(st) = lstat(&abs) {
                let mut buf = [0u8; 8];
                let n = fmt_octal(st.st_mode as u32 & 0o7777, &mut buf);
                jwrite(b"chmod", &[cbytes(&abs), &buf[..n], &buf[..n]]);
            }
        }
        let acls = save_dir_acls(&abs);
        journal_acls(&abs, &acls, true);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkdir(path: *const c_char, mode: mode_t) -> c_int {
    let real = real!(
        b"mkdir\0",
        unsafe extern "C" fn(*const c_char, mode_t) -> c_int
    );
    if !armed() {
        return real(path, mode);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path, mode),
    };
    let rc = real(path, mode);
    if rc == 0 {
        journal_dir_created(AT_FDCWD, path, mode);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkdirat(dirfd: c_int, path: *const c_char, mode: mode_t) -> c_int {
    let real = real!(
        b"mkdirat\0",
        unsafe extern "C" fn(c_int, *const c_char, mode_t) -> c_int
    );
    if !armed() {
        return real(dirfd, path, mode);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(dirfd, path, mode),
    };
    let rc = real(dirfd, path, mode);
    if rc == 0 {
        journal_dir_created(dirfd, path, mode);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn symlink(target: *const c_char, linkpath: *const c_char) -> c_int {
    let real = real!(
        b"symlink\0",
        unsafe extern "C" fn(*const c_char, *const c_char) -> c_int
    );
    if !armed() {
        return real(target, linkpath);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(target, linkpath),
    };
    let rc = real(target, linkpath);
    if rc == 0 {
        journal_created(AT_FDCWD, linkpath);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn symlinkat(
    target: *const c_char,
    dirfd: c_int,
    linkpath: *const c_char,
) -> c_int {
    let real = real!(
        b"symlinkat\0",
        unsafe extern "C" fn(*const c_char, c_int, *const c_char) -> c_int
    );
    if !armed() {
        return real(target, dirfd, linkpath);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(target, dirfd, linkpath),
    };
    let rc = real(target, dirfd, linkpath);
    if rc == 0 {
        journal_created(dirfd, linkpath);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn link(oldp: *const c_char, newp: *const c_char) -> c_int {
    let real = real!(
        b"link\0",
        unsafe extern "C" fn(*const c_char, *const c_char) -> c_int
    );
    if !armed() {
        return real(oldp, newp);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(oldp, newp),
    };
    let rc = real(oldp, newp);
    if rc == 0 {
        journal_created(AT_FDCWD, newp);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn linkat(
    ofd: c_int,
    oldp: *const c_char,
    nfd: c_int,
    newp: *const c_char,
    flags: c_int,
) -> c_int {
    let real = real!(
        b"linkat\0",
        unsafe extern "C" fn(c_int, *const c_char, c_int, *const c_char, c_int) -> c_int
    );
    if !armed() {
        return real(ofd, oldp, nfd, newp, flags);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(ofd, oldp, nfd, newp, flags),
    };
    let rc = real(ofd, oldp, nfd, newp, flags);
    if rc == 0 {
        journal_created(nfd, newp);
    }
    rc
}

// -------------------------------------------------------------- chmod

fn chmod_pre(dirfd: c_int, path: *const c_char, abs: &mut [u8; PMAX], mode: &mut [u8; 8]) -> usize {
    if abs_path(dirfd, path, abs).is_none() || ignored(cbytes(abs)) {
        return 0;
    }
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::stat(abs.as_ptr() as *const c_char, &mut st) } != 0 {
        return 0;
    }
    fmt_octal(st.st_mode as u32 & 0o7777, mode)
}

fn chmod_post(rc: c_int, abs: &[u8; PMAX], oldmode: &[u8], newmode: u32, ok: bool) {
    if rc != 0 || !ok {
        return;
    }
    let mut buf = [0u8; 8];
    let n = fmt_octal(newmode & 0o7777, &mut buf);
    if oldmode != &buf[..n] {
        jwrite(b"chmod", &[cbytes(abs), oldmode, &buf[..n]]);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn chmod(path: *const c_char, mode: mode_t) -> c_int {
    let real = real!(
        b"chmod\0",
        unsafe extern "C" fn(*const c_char, mode_t) -> c_int
    );
    if !armed() {
        return real(path, mode);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path, mode),
    };
    let mut abs = [0u8; PMAX];
    let mut oldmode = [0u8; 8];
    let n = chmod_pre(AT_FDCWD, path, &mut abs, &mut oldmode);
    let rc = real(path, mode);
    chmod_post(rc, &abs, &oldmode[..n], mode, n > 0);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fchmodat(
    dirfd: c_int,
    path: *const c_char,
    mode: mode_t,
    flags: c_int,
) -> c_int {
    let real = real!(
        b"fchmodat\0",
        unsafe extern "C" fn(c_int, *const c_char, mode_t, c_int) -> c_int
    );
    if !armed() {
        return real(dirfd, path, mode, flags);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(dirfd, path, mode, flags),
    };
    let mut abs = [0u8; PMAX];
    let mut oldmode = [0u8; 8];
    let n = chmod_pre(dirfd, path, &mut abs, &mut oldmode);
    let rc = real(dirfd, path, mode, flags);
    chmod_post(rc, &abs, &oldmode[..n], mode, n > 0);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fchmod(fd: c_int, mode: mode_t) -> c_int {
    let real = real!(b"fchmod\0", unsafe extern "C" fn(c_int, mode_t) -> c_int);
    if !armed() {
        return real(fd, mode);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, mode),
    };
    let mut abs = [0u8; PMAX];
    let mut oldmode = [0u8; 8];
    let mut n = 0;
    if fd_path(fd, &mut abs).is_some() && !ignored(cbytes(&abs)) {
        let mut st: libc::stat = unsafe { core::mem::zeroed() };
        if unsafe { libc::stat(abs.as_ptr() as *const c_char, &mut st) } == 0 {
            n = fmt_octal(st.st_mode as u32 & 0o7777, &mut oldmode);
        }
    }
    let rc = real(fd, mode);
    chmod_post(rc, &abs, &oldmode[..n], mode, n > 0);
    rc
}

// ----------------------------------------------------------- truncate

fn backup_for_mod(abs: &[u8; PMAX], bak: &mut [u8; PMAX], dir: &[u8]) -> bool {
    let Some(st) = lstat(abs) else { return false };
    if !is_reg(&st) || ignored(cbytes(abs)) || mod_seen(cbytes(abs), dir) {
        return false;
    }
    save_file(abs, true, bak)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn truncate(path: *const c_char, length: off_t) -> c_int {
    let real = real!(
        b"truncate\0",
        unsafe extern "C" fn(*const c_char, off_t) -> c_int
    );
    if !armed() {
        return real(path, length);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path, length),
    };
    let mut abs = [0u8; PMAX];
    let mut bak = [0u8; PMAX];
    let mut have = false;
    if let Some(dir) = sys::session_dir() {
        if abs_path(AT_FDCWD, path, &mut abs).is_some() {
            have = backup_for_mod(&abs, &mut bak, dir);
        }
    }
    let rc = real(path, length);
    if rc == 0 && have {
        jwrite(b"mod", &[cbytes(&abs), cbytes(&bak)]);
    } else if have {
        libc::unlink(bak.as_ptr() as *const c_char);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn truncate64(path: *const c_char, length: i64) -> c_int {
    truncate(path, length as off_t)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ftruncate(fd: c_int, length: off_t) -> c_int {
    let real = real!(b"ftruncate\0", unsafe extern "C" fn(c_int, off_t) -> c_int);
    if !armed() {
        return real(fd, length);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, length),
    };
    let mut abs = [0u8; PMAX];
    let mut bak = [0u8; PMAX];
    let mut have = false;
    if let Some(dir) = sys::session_dir() {
        if fd_path(fd, &mut abs).is_some() {
            have = backup_for_mod(&abs, &mut bak, dir);
        }
    }
    let rc = real(fd, length);
    if rc == 0 && have {
        jwrite(b"mod", &[cbytes(&abs), cbytes(&bak)]);
    } else if have {
        libc::unlink(bak.as_ptr() as *const c_char);
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ftruncate64(fd: c_int, length: i64) -> c_int {
    ftruncate(fd, length as off_t)
}

// ---------------------------------------------------------- fallocate

/// `fallocate` deletes data with `PUNCH_HOLE` and `ZERO_RANGE`, and moves it
/// with `COLLAPSE_RANGE` and `INSERT_RANGE`; all four need a backup. Plain
/// allocation changes no content and is left alone.
fn fallocate_destructive(mode: c_int) -> bool {
    mode & (libc::FALLOC_FL_PUNCH_HOLE
        | libc::FALLOC_FL_ZERO_RANGE
        | libc::FALLOC_FL_COLLAPSE_RANGE
        | libc::FALLOC_FL_INSERT_RANGE)
        != 0
}

/// The two modes that only ever clear a window keep their sparseness by
/// clearing it: those are journalled as a range, not as a copy of the file.
/// Collapsing and inserting move data around, so they take the file copy.
fn fallocate_clears_window(mode: c_int) -> bool {
    mode & (libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_ZERO_RANGE) != 0
        && mode & (libc::FALLOC_FL_COLLAPSE_RANGE | libc::FALLOC_FL_INSERT_RANGE) == 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fallocate(fd: c_int, mode: c_int, offset: off_t, len: off_t) -> c_int {
    let real = real!(
        b"fallocate\0",
        unsafe extern "C" fn(c_int, c_int, off_t, off_t) -> c_int
    );
    if !armed() || !fallocate_destructive(mode) {
        return real(fd, mode, offset, len);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, mode, offset, len),
    };
    let Some(dir) = sys::session_dir() else {
        return real(fd, mode, offset, len);
    };
    let mut abs = [0u8; PMAX];
    let mut bak = [0u8; PMAX];
    let mut have = false;
    let clearing = fallocate_clears_window(mode);
    // start, saved, len, old size: what the journal needs to put it back
    let mut window = None;
    if fd_path(fd, &mut abs).is_none() {
        return real(fd, mode, offset, len);
    }
    if let Some(st) = lstat(&abs) {
        // A full copy of this file already in the session covers the window
        // too, and its swap restores it on undo and redo alike, so the window
        // is not saved a second time.
        if !ignored(cbytes(&abs)) && !mod_seen(cbytes(&abs), dir) {
            let start = offset.max(0) as u64;
            let want = len.max(0) as u64;
            let old = st.st_size.max(0) as u64;
            let tail = old.saturating_sub(start);
            // A punch or a zero range clears one window; a collapse or an
            // insert moves everything that follows the offset, so the saved
            // window is the tail.
            let saved = if clearing { want.min(tail) } else { tail };
            if saved > 0 {
                have = save_range(&abs, start, saved, &mut bak);
            }
            window = Some((start, saved, want, old));
        }
    }
    let rc = real(fd, mode, offset, len);
    if rc != 0 {
        if have {
            libc::unlink(bak.as_ptr() as *const c_char);
        }
        return rc;
    }
    match window {
        // The window held data and it could not be saved: say so rather than
        // journal a range whose backup is missing, which would make undo
        // punch out bytes it never kept.
        Some((_, saved, _, _)) if !have && saved > 0 => {
            jwrite(b"lost", &[cbytes(&abs), b"fallocate"]);
        }
        Some((start, saved, want, old)) => {
            let mut n_off = [0u8; 24];
            let mut n_len = [0u8; 24];
            let mut n_sav = [0u8; 24];
            let mut n_old = [0u8; 24];
            let mut n_mode = [0u8; 24];
            let lo = sys::fmt_u64(start, &mut n_off);
            let ll = sys::fmt_u64(want, &mut n_len);
            let ls = sys::fmt_u64(saved, &mut n_sav);
            let lb = sys::fmt_u64(old, &mut n_old);
            let lm = sys::fmt_u64(mode as u32 as u64, &mut n_mode);
            jwrite(
                b"range",
                &[
                    cbytes(&abs),
                    &n_off[..lo],
                    &n_len[..ll],
                    &n_old[..lb],
                    &n_mode[..lm],
                    if have { cbytes(&bak) } else { &b"-"[..] },
                    &n_sav[..ls],
                ],
            );
        }
        None => {
            if have {
                jwrite(b"mod", &[cbytes(&abs), cbytes(&bak)]);
            }
        }
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fallocate64(fd: c_int, mode: c_int, offset: i64, len: i64) -> c_int {
    fallocate(fd, mode, offset as off_t, len as off_t)
}

// ------------------------------------------------------------- writes

/// A write through a descriptor this session did not open. The content has to
/// be kept before the first byte lands, and the entry written only after a
/// write that worked, because a failed write changed nothing. The descriptor
/// is resolved once, not per write: what it points at cannot change without
/// `close` or `dup2`, which forget it.
fn write_before(fd: c_int) -> bool {
    // called holding the reentry guard, so `armed()` -- which asks whether the
    // thread is inside the shim -- would answer no
    tls(|t| {
        if t.is_clean(fd) {
            return false;
        }
        t.mark_clean(fd);
        let Some(dir) = sys::session_dir() else {
            return false;
        };
        let abs = &mut t.wabs;
        let bak = &mut t.wbak;
        if fd_path(fd, abs).is_none() {
            return false;
        }
        let Some(st) = lstat(abs) else {
            return false;
        };
        if !is_reg(&st) || ignored(cbytes(abs)) {
            return false;
        }
        // a file this session created is removed on undo, and a file whose
        // content is already kept needs nothing more
        if created_seen(cbytes(abs), dir) || mod_seen(cbytes(abs), dir) {
            return false;
        }
        if save_file(abs, true, bak) {
            return true;
        }
        jwrite(b"lost", &[cbytes(abs), b"write"]);
        false
    })
}

fn write_after(pending: bool, ok: bool) {
    if !pending {
        return;
    }
    tls(|t| {
        if ok {
            jwrite(b"mod", &[cbytes(&t.wabs), cbytes(&t.wbak)]);
        } else {
            unsafe { libc::unlink(t.wbak.as_ptr() as *const c_char) };
        }
    });
}

type WriteFn = unsafe extern "C" fn(c_int, *const c_void, size_t) -> ssize_t;
type WritevFn = unsafe extern "C" fn(c_int, *const libc::iovec, c_int) -> ssize_t;
type PwriteFn = unsafe extern "C" fn(c_int, *const c_void, size_t, off_t) -> ssize_t;
type PwritevFn = unsafe extern "C" fn(c_int, *const libc::iovec, c_int, off_t) -> ssize_t;
type Pwritev2Fn = unsafe extern "C" fn(c_int, *const libc::iovec, c_int, off_t, c_int) -> ssize_t;
type SendfileFn = unsafe extern "C" fn(c_int, c_int, *mut off_t, size_t) -> ssize_t;
type CopyRangeFn =
    unsafe extern "C" fn(c_int, *mut i64, c_int, *mut i64, size_t, c_uint) -> ssize_t;
type SpliceFn = unsafe extern "C" fn(c_int, *mut i64, c_int, *mut i64, size_t, c_uint) -> ssize_t;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn write(fd: c_int, buf: *const c_void, n: size_t) -> ssize_t {
    let real = real!(b"write\0", WriteFn);
    if !armed() {
        return real(fd, buf, n);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, buf, n),
    };
    let pending = write_before(fd);
    let rc = real(fd, buf, n);
    write_after(pending, rc >= 0);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn writev(fd: c_int, iov: *const libc::iovec, n: c_int) -> ssize_t {
    let real = real!(b"writev\0", WritevFn);
    if !armed() {
        return real(fd, iov, n);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, iov, n),
    };
    let pending = write_before(fd);
    let rc = real(fd, iov, n);
    write_after(pending, rc >= 0);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pwrite(fd: c_int, buf: *const c_void, n: size_t, off: off_t) -> ssize_t {
    // `pwrite`, not the `pwrite64` alias: musl exports only the base name, and
    // resolving a symbol that is not there makes the hook fail with ENOSYS,
    // which is how every backup made by a copy came out as `lost` on musl. On
    // amd64 and arm64 the two are the same call, so the base name is the
    // right resolution for both.
    let real = real!(b"pwrite\0", PwriteFn);
    if !armed() {
        return real(fd, buf, n, off);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, buf, n, off),
    };
    let pending = write_before(fd);
    let rc = real(fd, buf, n, off);
    write_after(pending, rc >= 0);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pwrite64(fd: c_int, buf: *const c_void, n: size_t, off: off_t) -> ssize_t {
    pwrite(fd, buf, n, off)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pwritev(
    fd: c_int,
    iov: *const libc::iovec,
    n: c_int,
    off: off_t,
) -> ssize_t {
    let real = real!(b"pwritev\0", PwritevFn);
    if !armed() {
        return real(fd, iov, n, off);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, iov, n, off),
    };
    let pending = write_before(fd);
    let rc = real(fd, iov, n, off);
    write_after(pending, rc >= 0);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pwritev2(
    fd: c_int,
    iov: *const libc::iovec,
    n: c_int,
    off: off_t,
    flags: c_int,
) -> ssize_t {
    let real = real!(b"pwritev2\0", Pwritev2Fn);
    if !armed() {
        return real(fd, iov, n, off, flags);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd, iov, n, off, flags),
    };
    let pending = write_before(fd);
    let rc = real(fd, iov, n, off, flags);
    write_after(pending, rc >= 0);
    rc
}

// ----------------------------------------------------------- mappings

/// A shared writable mapping changes the file without another call: the
/// program stores into a page and the kernel writes it back. Nothing happens
/// between the map and the page that a hook could see, so the content has to
/// be kept when the mapping is made, before the first store can land.
fn map_before(fd: c_int) {
    tls(|t| {
        if t.is_clean(fd) {
            return;
        }
        t.mark_clean(fd);
        let Some(dir) = sys::session_dir() else {
            return;
        };
        let abs = &mut t.wabs;
        let bak = &mut t.wbak;
        if fd_path(fd, abs).is_none() {
            return;
        }
        let Some(st) = lstat(abs) else {
            return;
        };
        if !is_reg(&st) || ignored(cbytes(abs)) {
            return;
        }
        if created_seen(cbytes(abs), dir) || mod_seen(cbytes(abs), dir) {
            return;
        }
        if save_file(abs, true, bak) {
            jwrite(b"mod", &[cbytes(abs), cbytes(bak)]);
        } else {
            jwrite(b"lost", &[cbytes(abs), b"mmap"]);
        }
    })
}

type MmapFn = unsafe extern "C" fn(*mut c_void, size_t, c_int, c_int, c_int, off_t) -> *mut c_void;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mmap(
    addr: *mut c_void,
    len: size_t,
    prot: c_int,
    flags: c_int,
    fd: c_int,
    off: off_t,
) -> *mut c_void {
    let real = real!(b"mmap\0", MmapFn);
    let writes_back = prot & libc::PROT_WRITE != 0
        && flags & libc::MAP_SHARED != 0
        && flags & libc::MAP_ANONYMOUS == 0
        && fd >= 0;
    if !writes_back || !armed() {
        return real(addr, len, prot, flags, fd, off);
    }
    if let Some(_g) = Reentry::acquire() {
        map_before(fd);
    }
    real(addr, len, prot, flags, fd, off)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mmap64(
    addr: *mut c_void,
    len: size_t,
    prot: c_int,
    flags: c_int,
    fd: c_int,
    off: i64,
) -> *mut c_void {
    mmap(addr, len, prot, flags, fd, off as off_t)
}

// The descriptor that receives the bytes is the one whose file changes, and
// it is the only one that needs keeping; the source is only read.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sendfile(out: c_int, infd: c_int, off: *mut off_t, n: size_t) -> ssize_t {
    let real = real!(b"sendfile\0", SendfileFn);
    if !armed() {
        return real(out, infd, off, n);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(out, infd, off, n),
    };
    let pending = write_before(out);
    let rc = real(out, infd, off, n);
    write_after(pending, rc >= 0);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sendfile64(out: c_int, infd: c_int, off: *mut i64, n: size_t) -> ssize_t {
    sendfile(out, infd, off as *mut off_t, n)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn copy_file_range(
    fd_in: c_int,
    off_in: *mut i64,
    fd_out: c_int,
    off_out: *mut i64,
    n: size_t,
    flags: c_uint,
) -> ssize_t {
    let real = real!(b"copy_file_range\0", CopyRangeFn);
    if !armed() {
        return real(fd_in, off_in, fd_out, off_out, n, flags);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd_in, off_in, fd_out, off_out, n, flags),
    };
    let pending = write_before(fd_out);
    let rc = real(fd_in, off_in, fd_out, off_out, n, flags);
    write_after(pending, rc >= 0);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn splice(
    fd_in: c_int,
    off_in: *mut i64,
    fd_out: c_int,
    off_out: *mut i64,
    n: size_t,
    flags: c_uint,
) -> ssize_t {
    let real = real!(b"splice\0", SpliceFn);
    if !armed() {
        return real(fd_in, off_in, fd_out, off_out, n, flags);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd_in, off_in, fd_out, off_out, n, flags),
    };
    let pending = write_before(fd_out);
    let rc = real(fd_in, off_in, fd_out, off_out, n, flags);
    write_after(pending, rc >= 0);
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tee(fd_in: c_int, fd_out: c_int, n: size_t, flags: c_uint) -> ssize_t {
    let real = real!(
        b"tee\0",
        unsafe extern "C" fn(c_int, c_int, size_t, c_uint) -> ssize_t
    );
    if !armed() {
        return real(fd_in, fd_out, n, flags);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(fd_in, fd_out, n, flags),
    };
    let pending = write_before(fd_out);
    let rc = real(fd_in, fd_out, n, flags);
    write_after(pending, rc >= 0);
    rc
}

// A descriptor number outlives the file behind it only until it is closed, so
// the two calls that can point it somewhere else forget what was learned.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn close(fd: c_int) -> c_int {
    let real = real!(b"close\0", unsafe extern "C" fn(c_int) -> c_int);
    let rc = real(fd);
    if rc == 0 && armed() {
        tls(|t| t.forget(fd));
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn close_range(first: c_uint, last: c_uint, flags: c_int) -> c_int {
    let real = real!(
        b"close_range\0",
        unsafe extern "C" fn(c_uint, c_uint, c_int) -> c_int
    );
    let rc = real(first, last, flags);
    if rc == 0 && armed() {
        tls(|t| t.forget_all());
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dup2(old: c_int, new: c_int) -> c_int {
    let real = real!(b"dup2\0", unsafe extern "C" fn(c_int, c_int) -> c_int);
    let rc = real(old, new);
    if rc >= 0 && armed() {
        tls(|t| t.forget(new));
    }
    rc
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dup3(old: c_int, new: c_int, flags: c_int) -> c_int {
    let real = real!(
        b"dup3\0",
        unsafe extern "C" fn(c_int, c_int, c_int) -> c_int
    );
    let rc = real(old, new, flags);
    if rc >= 0 && armed() {
        tls(|t| t.forget(new));
    }
    rc
}
// --------------------------------------------------------------- open

fn open_pre(
    dir: &[u8],
    dirfd: c_int,
    path: *const c_char,
    flags: c_int,
    abs: &mut [u8; PMAX],
    bak: &mut [u8; PMAX],
) -> Kind {
    if (flags & libc::O_TMPFILE) == libc::O_TMPFILE {
        return Kind::Skip;
    }
    let writes = (flags & (libc::O_WRONLY | libc::O_RDWR)) != 0;
    if !writes && (flags & libc::O_CREAT) == 0 {
        return Kind::Skip;
    }
    if abs_path(dirfd, path, abs).is_none() {
        return Kind::Skip;
    }
    let mut have = lstat(abs);
    if let Some(st) = &have {
        if is_lnk(st) {
            // writing through a symlink modifies the target; journal the
            // target so restore swaps content instead of clobbering the link
            let mut rp = [0u8; PMAX];
            let r = unsafe {
                libc::realpath(
                    abs.as_ptr() as *const c_char,
                    rp.as_mut_ptr() as *mut c_char,
                )
            };
            if r.is_null() {
                return Kind::Skip;
            }
            let n = unsafe { libc::strlen(rp.as_ptr() as *const c_char) };
            abs[..n].copy_from_slice(&rp[..n]);
            abs[n] = 0;
            have = lstat(abs);
        }
    }
    if ignored(cbytes(abs)) {
        return Kind::Skip;
    }
    match have {
        Some(st) => {
            if writes && is_reg(&st) {
                if mod_seen(cbytes(abs), dir) {
                    return Kind::Skip;
                }
                if save_file(abs, true, bak) {
                    Kind::Saved
                } else {
                    Kind::Lost
                }
            } else {
                Kind::Skip
            }
        }
        None => {
            if errno() == libc::ENOENT && (flags & libc::O_CREAT) != 0 {
                Kind::Created
            } else {
                Kind::Skip
            }
        }
    }
}

fn open_post(ok: bool, abs: &[u8; PMAX], bak: &[u8; PMAX], kind: Kind) {
    if ok {
        match kind {
            Kind::Saved => jwrite(b"mod", &[cbytes(abs), cbytes(bak)]),
            Kind::Created => {
                if let Some(dir) = sys::session_dir() {
                    mark_created(cbytes(abs), dir);
                }
                jwrite(b"create", &[cbytes(abs)]);
            }
            Kind::Lost => jwrite(b"lost", &[cbytes(abs), b"write"]),
            _ => {}
        }
    } else if kind == Kind::Saved {
        unsafe { libc::unlink(bak.as_ptr() as *const c_char) };
    }
}

fn open_common(dirfd: c_int, path: *const c_char, flags: c_int, mode: mode_t) -> c_int {
    let real = real!(b"openat\0", OpenAtFn);
    if !armed() {
        return unsafe { real(dirfd, path, flags, mode) };
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return unsafe { real(dirfd, path, flags, mode) },
    };
    let mut abs = [0u8; PMAX];
    let mut bak = [0u8; PMAX];
    let kind = match sys::session_dir() {
        Some(dir) => open_pre(dir, dirfd, path, flags, &mut abs, &mut bak),
        None => Kind::Skip,
    };
    let fd = unsafe { real(dirfd, path, flags, mode) };
    open_post(fd >= 0, &abs, &bak, kind);
    // a file whose backup is taken here, or one this session created, needs
    // nothing from the write hooks: say so once, at the descriptor
    if fd >= 0 && matches!(kind, Kind::Created | Kind::Saved) {
        tls(|t| t.mark_clean(fd));
    }
    fd
}

// `open` is variadic in C. Rust cannot define a C-variadic function on
// stable, so this takes the mode unconditionally; the caller only passes it
// when O_CREAT or O_TMPFILE is set, and it is only read in that case. The
// ABI leaves the register unread otherwise, on every target we support.
#[allow(invalid_runtime_symbol_definitions)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn open(path: *const c_char, flags: c_int, mode: mode_t) -> c_int {
    open_common(AT_FDCWD, path, flags, mode)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn open64(path: *const c_char, flags: c_int, mode: mode_t) -> c_int {
    open_common(AT_FDCWD, path, flags | libc::O_LARGEFILE, mode)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn openat(
    dirfd: c_int,
    path: *const c_char,
    flags: c_int,
    mode: mode_t,
) -> c_int {
    open_common(dirfd, path, flags, mode)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn openat64(
    dirfd: c_int,
    path: *const c_char,
    flags: c_int,
    mode: mode_t,
) -> c_int {
    open_common(dirfd, path, flags | libc::O_LARGEFILE, mode)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn creat(path: *const c_char, mode: mode_t) -> c_int {
    open_common(
        AT_FDCWD,
        path,
        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
        mode,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn creat64(path: *const c_char, mode: mode_t) -> c_int {
    open_common(
        AT_FDCWD,
        path,
        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_LARGEFILE,
        mode,
    )
}

// fortified entry points used when the flags are not constant
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __open_2(path: *const c_char, flags: c_int) -> c_int {
    open_common(AT_FDCWD, path, flags, 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __open64_2(path: *const c_char, flags: c_int) -> c_int {
    open_common(AT_FDCWD, path, flags | libc::O_LARGEFILE, 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __openat_2(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int {
    open_common(dirfd, path, flags, 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __openat64_2(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int {
    open_common(dirfd, path, flags | libc::O_LARGEFILE, 0)
}

// --------------------------------------------------------------- fopen
//
// glibc's fopen calls open internally, and internal calls do not go through
// the PLT, so it has to be interposed on its own.

fn fopen_flags(mode: *const c_char) -> c_int {
    if mode.is_null() {
        return libc::O_RDONLY;
    }
    let m = unsafe { core::ffi::CStr::from_ptr(mode) }.to_bytes();
    let plus = m.contains(&b'+');
    match m.first() {
        Some(b'w') => {
            (if plus { libc::O_RDWR } else { libc::O_WRONLY }) | libc::O_CREAT | libc::O_TRUNC
        }
        Some(b'a') => {
            (if plus { libc::O_RDWR } else { libc::O_WRONLY }) | libc::O_CREAT | libc::O_APPEND
        }
        Some(b'r') => {
            if plus {
                libc::O_RDWR
            } else {
                libc::O_RDONLY
            }
        }
        _ => libc::O_RDONLY,
    }
}

type FopenFn = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut libc::FILE;

fn fopen_common(real: FopenFn, path: *const c_char, mode: *const c_char) -> *mut libc::FILE {
    if !armed() {
        return unsafe { real(path, mode) };
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return unsafe { real(path, mode) },
    };
    let mut abs = [0u8; PMAX];
    let mut bak = [0u8; PMAX];
    let flags = fopen_flags(mode);
    let kind = match sys::session_dir() {
        Some(dir) => open_pre(dir, AT_FDCWD, path, flags, &mut abs, &mut bak),
        None => Kind::Skip,
    };
    let f = unsafe { real(path, mode) };
    open_post(!f.is_null(), &abs, &bak, kind);
    f
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> *mut libc::FILE {
    let real = real_opt!(b"fopen\0", FopenFn);
    fopen_common(real, path, mode)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fopen64(path: *const c_char, mode: *const c_char) -> *mut libc::FILE {
    // Same reason as `pwrite64`: the base name is the one musl exports, and a
    // null `real` here would be a call through a null pointer.
    fopen(path, mode)
}

type FreopenFn =
    unsafe extern "C" fn(*const c_char, *const c_char, *mut libc::FILE) -> *mut libc::FILE;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn freopen(
    path: *const c_char,
    mode: *const c_char,
    stream: *mut libc::FILE,
) -> *mut libc::FILE {
    let real = real_opt!(b"freopen\0", FreopenFn);
    if !armed() || path.is_null() {
        return real(path, mode, stream);
    }
    let _g = match Reentry::acquire() {
        Some(g) => g,
        None => return real(path, mode, stream),
    };
    let mut abs = [0u8; PMAX];
    let mut bak = [0u8; PMAX];
    let flags = fopen_flags(mode);
    let kind = match sys::session_dir() {
        Some(dir) => open_pre(dir, AT_FDCWD, path, flags, &mut abs, &mut bak),
        None => Kind::Skip,
    };
    let f = real(path, mode, stream);
    open_post(!f.is_null(), &abs, &bak, kind);
    f
}

/// Keeps the linker from dropping the symbols we only export for `dlsym`.
#[unsafe(no_mangle)]
pub extern "C" fn undo_shim_abi_version() -> c_int {
    let _ = core::mem::size_of::<*mut c_void>();
    unsafe { libc::getpid() as c_int }
}
