//! Replays a session journal in either direction.
//!
//! The journal is bidirectional: undo walks it newest-first putting backups
//! back, redo walks it oldest-first re-applying the command's effect. Both
//! directions preserve data -- files are swapped with, or parked in, the
//! session store, never deleted -- so a session toggles between undone and
//! applied as many times as you like.

use std::ffi::{CString, OsStr, c_void};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};

use crate::journal::Op;
use crate::session::{Progress, Session};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Undo,
    Redo,
}

#[derive(Default, Clone, Debug)]
pub struct Options {
    pub dry_run: bool,
    /// Clobber files that changed after the session was recorded.
    pub force: bool,
    /// Journal indices to touch; None means all of them.
    pub only: Option<Vec<bool>>,
    /// Positions in replay order to skip, for resuming an interrupted run.
    pub start: usize,
}

#[derive(Default, Debug)]
pub struct Outcome {
    pub done: usize,
    pub skipped: Vec<String>,
    /// Things that were done but not exactly: an owner left behind because
    /// this run may not chown, for instance.
    pub notes: Vec<String>,
    pub actions: Vec<String>,
    /// Number of replay positions skipped because a previous run did them.
    pub start: usize,
}

#[derive(PartialEq, Eq, Debug)]
enum Step {
    /// The change was replayed (or would have been, on a dry run).
    Applied,
    /// Nothing to do: the world is already in the target state.
    Nothing,
    /// Refused or impossible; `Outcome::skipped` says why.
    Skipped,
}

fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Renames src onto dst, copying across filesystems when the store lives on
/// a different device than the touched path.
fn move_any(src: &Path, dst: &Path) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let meta = fs::metadata(src)?;
    fs::copy(src, dst)?;
    fs::set_permissions(dst, fs::Permissions::from_mode(meta.mode() & 0o7777))?;
    set_times(dst, &meta);
    fs::remove_file(src)
}

fn set_times(path: &Path, meta: &fs::Metadata) {
    let Ok(c) = CString::new(path.as_os_str().as_encoded_bytes()) else {
        return;
    };
    let times = [
        libc::timespec {
            tv_sec: meta.atime(),
            tv_nsec: meta.atime_nsec(),
        },
        libc::timespec {
            tv_sec: meta.mtime(),
            tv_nsec: meta.mtime_nsec(),
        },
    ];
    unsafe {
        libc::utimensat(libc::AT_FDCWD, c.as_ptr(), times.as_ptr(), 0);
    }
}

/// Exchanges the contents of a and b, tolerating one side being absent.
/// Copies the extended attributes of `src` onto `dst`, so an ACL or a label
/// survives being materialised out of a shared backup.
fn xattrs(src: &Path, dst: &Path) -> bool {
    let (Ok(cs), Ok(cd)) = (cpath(src), cpath(dst)) else {
        return false;
    };
    let mut names = vec![0u8; 4096];
    let n = unsafe {
        libc::llistxattr(
            cs.as_ptr(),
            names.as_mut_ptr() as *mut libc::c_char,
            names.len(),
        )
    };
    if n <= 0 {
        return true;
    }
    let n = n as usize;
    let mut value = vec![0u8; 8192];
    let mut i = 0;
    while i < n {
        let Some(end) = names[i..n].iter().position(|&c| c == 0) else {
            break;
        };
        let name = &names[i..i + end + 1];
        let vn = unsafe {
            libc::lgetxattr(
                cs.as_ptr(),
                name.as_ptr() as *const libc::c_char,
                value.as_mut_ptr() as *mut c_void,
                value.len(),
            )
        };
        if vn >= 0 {
            unsafe {
                libc::lsetxattr(
                    cd.as_ptr(),
                    name.as_ptr() as *const libc::c_char,
                    value.as_ptr() as *const c_void,
                    vn as usize,
                    0,
                );
            }
        }
        i += end + 1;
    }
    true
}

/// The owner a copy could not take at capture time, recorded next to it by
/// the shim when `fchown` failed.
fn saved_owner(backup: &Path) -> Option<(u32, u32)> {
    let text = fs::read_to_string(PathBuf::from(format!("{}.meta", backup.display()))).ok()?;
    let (uid, gid) = text.trim().split_once(':')?;
    Some((uid.trim().parse().ok()?, gid.trim().parse().ok()?))
}

/// Applies a recorded owner when this run is allowed to. A note comes back
/// when it is not, because ownership is part of what a file *is*.
fn restore_owner(path: &Path) -> Option<String> {
    let (uid, gid) = saved_owner(path)?;
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.uid() == uid && meta.gid() == gid {
        return None;
    }
    let ok = match cpath(path) {
        Ok(c) => (unsafe { libc::chown(c.as_ptr(), uid, gid) }) == 0,
        Err(_) => false,
    };
    (!ok).then(|| {
        format!(
            "could not restore owner {uid}:{gid} of {} (needs root)",
            path.display()
        )
    })
}

/// Reflink where the filesystem has it, else copy only the data extents so a
/// hole stays a hole, else a plain copy.
fn copy_content(src: &Path, dst: &Path) -> io::Result<()> {
    const FICLONE: libc::c_ulong = 0x4004_9409;
    let cs = cpath(src)?;
    let cd = cpath(dst)?;
    let inf = unsafe { libc::open(cs.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if inf < 0 {
        return Err(io::Error::last_os_error());
    }
    let outf = unsafe {
        libc::open(
            cd.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600,
        )
    };
    if outf < 0 {
        unsafe { libc::close(inf) };
        return Err(io::Error::last_os_error());
    }
    // the request is c_int on musl and c_ulong on glibc
    let mut ok = unsafe { libc::ioctl(outf, FICLONE as _, inf) } == 0;
    if !ok {
        let mut st: libc::stat = unsafe { core::mem::zeroed() };
        ok = unsafe { libc::fstat(inf, &mut st) } == 0
            && unsafe { libc::ftruncate(outf, st.st_size) } == 0
            && copy_extents(inf, outf);
    }
    unsafe {
        libc::close(inf);
        libc::close(outf);
    }
    if ok {
        return Ok(());
    }
    let _ = fs::remove_file(dst);
    fs::copy(src, dst).map(|_| ())
}

fn copy_extents(inf: libc::c_int, outf: libc::c_int) -> bool {
    let mut buf = vec![0u8; 1 << 16];
    let mut pos: libc::off_t = 0;
    loop {
        let data = unsafe { libc::lseek(inf, pos, libc::SEEK_DATA) };
        if data < 0 {
            return unsafe { *libc::__errno_location() } == libc::ENXIO;
        }
        let hole = unsafe { libc::lseek(inf, data, libc::SEEK_HOLE) };
        if hole < 0 {
            return false;
        }
        let mut off = data;
        while off < hole {
            let want = ((hole - off) as usize).min(buf.len());
            let n = unsafe { libc::pread(inf, buf.as_mut_ptr() as *mut c_void, want, off) };
            if n <= 0 {
                return false;
            }
            let n = n as i64;
            let mut done = 0i64;
            while done < n {
                let w = unsafe {
                    libc::pwrite(
                        outf,
                        buf[done as usize..].as_ptr() as *const c_void,
                        (n - done) as usize,
                        off + done,
                    )
                };
                if w <= 0 {
                    return false;
                }
                done += w as i64;
            }
            off += n;
        }
        pos = hole;
    }
}

/// A backup that is a hardlink into the content store, or into another
/// session, cannot be renamed into place: the live file would then share its
/// inode with every session holding the same bytes, and the next in-place
/// write would rewrite their backups too. Replace the link with a private
/// copy first (keeping holes and ownership); the other links keep the content.
fn unshare(backup: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(backup)?;
    if meta.nlink() <= 1 || !meta.is_file() {
        return Ok(());
    }
    let tmp = PathBuf::from(format!("{}.undo-copy", backup.display()));
    let _ = fs::remove_file(&tmp);
    copy_content(backup, &tmp)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(meta.mode() & 0o7777))?;
    if let Ok(c) = cpath(&tmp) {
        unsafe { libc::chown(c.as_ptr(), meta.uid(), meta.gid()) };
    }
    set_times(&tmp, &meta);
    xattrs(backup, &tmp);
    fs::rename(&tmp, backup)
}

fn swap_any(a: &Path, b: &Path) -> io::Result<()> {
    match (exists(a), exists(b)) {
        (false, false) => Err(io::Error::other(format!(
            "both {} and its backup are gone",
            a.display()
        ))),
        (false, true) => move_any(b, a),
        (true, false) => move_any(a, b),
        (true, true) => {
            let tmp = PathBuf::from(format!("{}.undo-swap", a.display()));
            fs::rename(a, &tmp)?;
            if let Err(e) = move_any(b, a) {
                let _ = fs::rename(&tmp, a);
                return Err(e);
            }
            move_any(&tmp, b)
        }
    }
}

/// Where undo parks things it removes (created files, forced directory
/// deletions), keyed by journal index.
fn slot(s: &Session, i: usize) -> PathBuf {
    s.dir.join("data").join(format!("undo-{i}"))
}

/// Recreates a fifo, a socket or a device node for a redo. `mknod` takes the
/// file type in its mode and needs no privilege except for devices, and the
/// mode is set again afterwards because the umask may have changed since.
fn make_node(path: &Path, kind: u8, mode: u32, rdev: u64) -> io::Result<()> {
    let extra: libc::mode_t = match kind {
        b'r' => libc::S_IFREG,
        b's' => libc::S_IFSOCK,
        b'c' => libc::S_IFCHR,
        b'b' => libc::S_IFBLK,
        _ => libc::S_IFIFO,
    };
    let c = cpath(path)?;
    let rc = unsafe {
        libc::mknod(
            c.as_ptr(),
            extra | mode as libc::mode_t,
            rdev as libc::dev_t,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777))
}

// ------------------------------------------------------- fallocate ranges
fn fallocate(fd: RawFd, mode: i32, off: u64, len: u64) -> io::Result<()> {
    let rc = unsafe { libc::fallocate(fd, mode, off as libc::off_t, len as libc::off_t) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Puts back the bytes a punch or a zero range cleared. The backup holds only
/// the cleared range, with the holes it had, so the target gets its holes
/// back as holes rather than as written zeros.
fn splice_back(
    target: &Path,
    off: u64,
    len: u64,
    old: u64,
    backup: Option<&Path>,
) -> io::Result<()> {
    let file = fs::OpenOptions::new().write(true).open(target)?;
    let fd = file.as_raw_fd();
    // a zero range may have grown the file; the tail it added is not ours
    if file.metadata()?.len() > old {
        file.set_len(old)?;
    }
    let end = (off + len).min(old);
    if end <= off {
        return Ok(());
    }
    // Clear the range first: what is there now is the hole the command left,
    // and the backup only knows the bytes that were allocated. If the
    // filesystem cannot punch, the zeros stay zeros, which is still what the
    // range held.
    let _ = fallocate(
        fd,
        libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
        off,
        end - off,
    );
    match backup {
        Some(bak) => copy_at(bak, fd, off, end - off)?,
        None => {}
    }
    // a collapse shortened the file and an insert lengthened it; the saved
    // window holds the size it had, and the copy above keeps holes, so the
    // size is set rather than assumed
    file.set_len(old)
}

/// Re-applies the clearing for a redo. A later full copy of the same file, if
/// the session has one, wins by swapping in the whole content afterwards, so
/// replaying the recorded call is what puts the state back.
fn replay_range(target: &Path, off: u64, len: u64, mode: u64) -> io::Result<()> {
    let file = fs::OpenOptions::new().write(true).open(target)?;
    fallocate(file.as_raw_fd(), mode as i32, off, len)
}

/// Copies a file into an open descriptor at an offset, skipping the holes in
/// the source so they stay holes in the target.
fn copy_at(src: &Path, dst: RawFd, at: u64, len: u64) -> io::Result<()> {
    let file = fs::File::open(src)?;
    let in_fd = file.as_raw_fd();
    let mut buf = vec![0u8; 1 << 16];
    let mut pos = 0u64;
    while pos < len {
        let data = unsafe { libc::lseek(in_fd, pos as libc::off_t, libc::SEEK_DATA) };
        if data < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO) {
                return Ok(());
            }
            // no extent map here: write the range out as it stands
            return copy_span(in_fd, dst, 0, at, len, &mut buf);
        }
        if data as u64 >= len {
            return Ok(());
        }
        let hole = unsafe { libc::lseek(in_fd, data, libc::SEEK_HOLE) };
        if hole < 0 {
            return Err(io::Error::last_os_error());
        }
        let stop = (hole as u64).min(len);
        copy_span(
            in_fd,
            dst,
            data as u64,
            at + data as u64,
            stop - data as u64,
            &mut buf,
        )?;
        pos = stop;
    }
    Ok(())
}

/// Copies `len` bytes at `from` to `to`, a chunk at a time.
fn copy_span(
    in_fd: RawFd,
    out_fd: RawFd,
    from: u64,
    to: u64,
    len: u64,
    buf: &mut [u8],
) -> io::Result<()> {
    let mut done = 0u64;
    while done < len {
        let want = ((len - done) as usize).min(buf.len());
        let n = unsafe {
            libc::pread(
                in_fd,
                buf.as_mut_ptr() as *mut c_void,
                want,
                (from + done) as libc::off_t,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n == 0 {
            return Ok(());
        }
        let mut wrote = 0usize;
        while wrote < n as usize {
            let w = unsafe {
                libc::pwrite(
                    out_fd,
                    buf[wrote..].as_ptr() as *const c_void,
                    n as usize - wrote,
                    (to + done + wrote as u64) as libc::off_t,
                )
            };
            if w <= 0 {
                return Err(io::Error::last_os_error());
            }
            wrote += w as usize;
        }
        done += n as u64;
    }
    Ok(())
}

fn parse_mode(bytes: &[u8]) -> Option<u32> {
    u32::from_str_radix(std::str::from_utf8(bytes).ok()?.trim(), 8).ok()
}

fn cpath(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_encoded_bytes())
        .map_err(|_| io::Error::other("path contains a NUL byte"))
}

fn parse_ids(spec: &[u8]) -> Option<(u32, u32)> {
    let (uid, gid) = std::str::from_utf8(spec).ok()?.split_once(':')?;
    Some((uid.trim().parse().ok()?, gid.trim().parse().ok()?))
}

fn parse_ts(spec: &[u8]) -> Option<libc::timespec> {
    let s = std::str::from_utf8(spec).ok()?;
    let (sec, nsec) = s.split_once('.').unwrap_or((s, "0"));
    Some(libc::timespec {
        tv_sec: sec.trim().parse().ok()?,
        tv_nsec: nsec.trim().parse().ok()?,
    })
}

/// Installs the recorded attribute value, or removes the attribute when the
/// journal says it did not exist.
fn apply_xattr(path: &Path, name: &[u8], bak: &[u8]) -> io::Result<()> {
    let c = cpath(path)?;
    let cname = CString::new(name).map_err(|_| io::Error::other("xattr name has a NUL byte"))?;
    if bak.is_empty() || bak == b"-" {
        if unsafe { libc::lremovexattr(c.as_ptr(), cname.as_ptr()) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        return match e.raw_os_error() {
            Some(libc::ENODATA) => Ok(()),
            _ => Err(e),
        };
    }
    let value = fs::read(Path::new(OsStr::from_bytes(bak)))?;
    let rc = unsafe {
        libc::lsetxattr(
            c.as_ptr(),
            cname.as_ptr(),
            value.as_ptr() as *const c_void,
            value.len(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn run(s: &Session, dir: Direction, opts: &Options) -> io::Result<Outcome> {
    let redo = dir == Direction::Redo;
    let track = !opts.dry_run && opts.only.is_none() && !s.entries.is_empty();
    let indices: Vec<usize> = if dir == Direction::Undo {
        (0..s.entries.len()).rev().collect()
    } else {
        (0..s.entries.len()).collect()
    };
    let start = opts.start.min(indices.len());
    let mut out = Outcome {
        start,
        ..Outcome::default()
    };
    for (pos, i) in indices.iter().copied().enumerate().skip(start) {
        if track {
            s.write_progress(Progress {
                redo,
                inflight: true,
                cursor: pos,
            })?;
        }
        match apply_one(s, i, dir, opts, &mut out) {
            Ok(Step::Applied) => out.done += 1,
            Ok(_) => {}
            Err(e) => {
                // Leave the record at this entry, not past it, so a rerun
                // retries the one that failed.
                if track {
                    let _ = s.write_progress(Progress {
                        redo,
                        inflight: false,
                        cursor: pos,
                    });
                }
                return Err(e);
            }
        }
    }
    if track {
        s.write_progress(Progress {
            redo,
            inflight: false,
            cursor: indices.len(),
        })?;
    }
    // Selective replays leave the session state alone: the journal stays
    // consistent either way, and full undo/redo still works.
    if !opts.dry_run && opts.only.is_none() {
        let touched = out.done > 0 || start > 0;
        if touched {
            if dir == Direction::Undo && !s.undone {
                s.mark_undone()?;
            } else if dir == Direction::Redo && s.undone {
                s.clear_undone()?;
            }
        }
    }
    if track {
        s.clear_progress();
    }
    Ok(out)
}

fn apply_one(
    s: &Session,
    i: usize,
    dir: Direction,
    opts: &Options,
    out: &mut Outcome,
) -> io::Result<Step> {
    let e = &s.entries[i];
    let undo = dir == Direction::Undo;
    let verb = if undo { "revert" } else { "redo" };

    macro_rules! skip {
        ($why:expr) => {{
            out.skipped.push(format!("{}: {}", e.describe(), $why));
            return Ok(Step::Skipped);
        }};
    }
    macro_rules! nothing {
        () => {
            return Ok(Step::Nothing)
        };
    }
    macro_rules! act {
        () => {{
            if opts.dry_run {
                out.actions
                    .push(format!("would {}: {}", verb, e.describe()));
                return Ok(Step::Nothing);
            }
        }};
    }

    let p = |n: usize| e.path(n).unwrap_or(Path::new(""));

    match e.op {
        Op::Create => {
            if undo {
                if !exists(p(0)) {
                    nothing!();
                }
                act!();
                move_any(p(0), &slot(s, i))?;
            } else {
                if exists(p(0)) {
                    nothing!();
                }
                let saved = slot(s, i);
                if !exists(&saved) {
                    skip!("no saved copy to restore");
                }
                act!();
                move_any(&saved, p(0))?;
            }
        }

        Op::Unlink => {
            if undo {
                if exists(p(0)) && !opts.force {
                    skip!("path exists again, use --force to overwrite");
                }
                act!();
                if exists(p(0)) {
                    let _ = fs::remove_file(p(0));
                }
                move_any(p(1), p(0))?;
            } else {
                if !exists(p(0)) {
                    nothing!();
                }
                act!();
                move_any(p(0), p(1))?;
            }
        }

        Op::Rmlink => {
            if undo {
                if exists(p(0)) && !opts.force {
                    skip!("path exists again, use --force to overwrite");
                }
                act!();
                let _ = fs::remove_file(p(0));
                std::os::unix::fs::symlink(p(1), p(0))?;
            } else {
                if !exists(p(0)) {
                    nothing!();
                }
                act!();
                fs::remove_file(p(0))?;
            }
        }

        // symmetric: swap the on-disk file with the backup
        Op::Mod => {
            act!();
            if let Some(note) = restore_owner(p(1)) {
                out.notes.push(note);
            }
            unshare(p(1))?;
            swap_any(p(0), p(1))?;
        }

        // A punch or a zero range only clears bytes, so the journal carries
        // the cleared range rather than a copy of the file.
        Op::Range => {
            let field = |n: usize| {
                std::str::from_utf8(e.field(n))
                    .ok()
                    .and_then(|t| t.trim().parse::<u64>().ok())
            };
            let (Some(off), Some(len), Some(old), Some(mode)) =
                (field(1), field(2), field(3), field(4))
            else {
                skip!("unreadable range entry");
            };
            // the length of the saved window, which is the call's length for a
            // punch but the whole tail for a collapse or an insert; entries
            // written before that field existed fall back to the old reading
            let saved = field(6).unwrap_or_else(|| len.min(old.saturating_sub(off)));
            let has_bak = !e.field(5).is_empty() && e.field(5) != b"-";
            if undo {
                if !exists(p(0)) {
                    skip!("file is gone");
                }
                act!();
                splice_back(p(0), off, saved, old, has_bak.then(|| p(5)))?;
            } else {
                if !exists(p(0)) {
                    skip!("file is gone");
                }
                act!();
                replay_range(p(0), off, len, mode)?;
            }
        }

        Op::Node => {
            let kind = e.field(1).first().copied().unwrap_or(b'p');
            let mode = parse_mode(e.field(2));
            let rdev = e.text(3).parse::<u64>().ok();
            let (Some(mode), Some(rdev)) = (mode, rdev) else {
                skip!("unreadable node entry");
            };
            if undo {
                if !exists(p(0)) {
                    nothing!();
                }
                act!();
                fs::remove_file(p(0))?;
            } else {
                if exists(p(0)) {
                    nothing!();
                }
                act!();
                make_node(p(0), kind, mode, rdev)?;
            }
        }

        Op::Rename => {
            let (old, new) = (p(0), p(1));
            let has_bak = !e.field(2).is_empty() && e.field(2) != b"-";
            if undo {
                if exists(old) && !opts.force {
                    skip!("original path occupied, use --force to overwrite");
                }
                if !exists(new) {
                    skip!("moved file is gone");
                }
                act!();
                if exists(old) {
                    let _ = fs::remove_file(old);
                }
                move_any(new, old)?;
                if has_bak {
                    move_any(p(2), new)?;
                }
            } else {
                if !exists(old) {
                    skip!("file to move is gone");
                }
                if exists(new) && !has_bak && !opts.force {
                    skip!("target occupied, use --force to overwrite");
                }
                act!();
                if exists(new) {
                    if has_bak {
                        move_any(new, p(2))?;
                    } else {
                        fs::remove_file(new)?;
                    }
                }
                move_any(old, new)?;
            }
        }

        Op::Exchange => {
            if !exists(p(0)) || !exists(p(1)) {
                skip!("one side is gone");
            }
            act!();
            swap_any(p(0), p(1))?;
        }

        Op::Mkdir => {
            if undo {
                if !exists(p(0)) {
                    nothing!();
                }
                act!();
                match fs::remove_dir(p(0)) {
                    Ok(()) => {}
                    Err(_) if !opts.force => {
                        skip!("directory not empty, use --force to move it aside");
                    }
                    Err(_) => fs::rename(p(0), slot(s, i))?,
                }
            } else {
                if exists(p(0)) {
                    nothing!();
                }
                act!();
                let saved = slot(s, i);
                if exists(&saved) {
                    fs::rename(&saved, p(0))?;
                } else {
                    fs::create_dir(p(0))?;
                }
            }
        }

        Op::Rmdir => {
            if undo {
                if exists(p(0)) {
                    nothing!();
                }
                act!();
                let mode = parse_mode(e.field(1)).unwrap_or(0o755);
                fs::create_dir_all(p(0))?;
                fs::set_permissions(p(0), fs::Permissions::from_mode(mode))?;
            } else {
                if !exists(p(0)) {
                    nothing!();
                }
                act!();
                if fs::remove_dir(p(0)).is_err() {
                    skip!("directory not empty");
                }
            }
        }

        Op::Chmod => {
            if !exists(p(0)) {
                nothing!();
            }
            let target = if undo { e.field(1) } else { e.field(2) };
            let Some(mode) = parse_mode(target) else {
                skip!("bad mode in journal");
            };
            act!();
            fs::set_permissions(p(0), fs::Permissions::from_mode(mode))?;
        }

        Op::Chown => {
            if !exists(p(0)) {
                nothing!();
            }
            let spec = if undo { e.field(1) } else { e.field(2) };
            let Some((uid, gid)) = parse_ids(spec) else {
                skip!("bad owner in journal");
            };
            act!();
            let c = cpath(p(0))?;
            if unsafe { libc::lchown(c.as_ptr(), uid, gid) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }

        Op::Utime => {
            if !exists(p(0)) {
                nothing!();
            }
            let (a, m) = if undo {
                (e.field(1), e.field(2))
            } else {
                (e.field(3), e.field(4))
            };
            let (Some(atime), Some(mtime)) = (parse_ts(a), parse_ts(m)) else {
                skip!("bad times in journal");
            };
            act!();
            let c = cpath(p(0))?;
            let times = [atime, mtime];
            let rc = unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    c.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
        }

        Op::Xattr => {
            if !exists(p(0)) {
                nothing!();
            }
            let bak = if undo { e.field(2) } else { e.field(3) };
            act!();
            apply_xattr(p(0), e.field(1), bak)?;
        }

        Op::Lost => {
            if undo {
                skip!("the shim could not save a backup (too big or unlinkable)");
            }
            nothing!();
        }

        Op::Other(_) => skip!("unknown journal op"),
    }
    Ok(Step::Applied)
}
