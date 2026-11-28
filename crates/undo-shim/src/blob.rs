//! Content-addressed backups.
//!
//! A backup taken by copy is stored once under `blobs/<xx>/<sha256>` and
//! hardlinked into the session's `data/` directory, so storing the same
//! content twice costs one link instead of a second copy. The blob entry
//! itself is just another link: when the last session and live file let go
//! of the inode, `undo gc` finds the entry with a link count of one and
//! unlinks it.
//!
//! Sparse files take part too: the digest covers the logical bytes (holes
//! hash as zeros) and the name carries a `.s` suffix, so the copy can be
//! made extent by extent and a hole in the source stays a hole in the blob.
//! A dense file with the same bytes hashes the same but gets no suffix and
//! therefore its own blob, because linking it into a sparse session would
//! allocate what the session deliberately left unallocated.
//!
//! Dedup only happens between files that are identical down to mode,
//! timestamps and extended attributes. A session's backup inode is what
//! gets swapped back in on undo, so sharing one between two files that
//! differ in metadata would restore the wrong metadata. When they differ
//! the content is copied again and the newer variant replaces the blob
//! entry; earlier links keep their own inode, so nothing already recorded
//! changes meaning.

#![allow(non_snake_case)]

use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicU64, Ordering};

use crate::store::copy_xattrs;
use crate::sys::{PMAX, errno, fmt_u64, join};

const XATTR_CAP: usize = 8192;
const NAMES_CAP: usize = 4096;
const HEX: &[u8; 16] = b"0123456789abcdef";

static TMP: AtomicU64 = AtomicU64::new(0);

/// Stores `src` as a blob and links it to `dst`. `Some(true)` when the
/// content was new (the caller charges it to the session budget),
/// `Some(false)` when an identical blob was already there, `None` when the
/// content could not be stored at all (the caller falls back to a copy).
pub fn store(src: &[u8; PMAX], dst: &[u8; PMAX], st: &libc::stat) -> Option<bool> {
    let mut root = [0u8; PMAX];
    let rlen = root_of(&mut root)?;
    let mut dir = [0u8; PMAX];
    let dlen = join(&root[..rlen], b"/blobs", &mut dir)?;
    mkdir(&dir[..dlen])?;

    let mut tdir = [0u8; PMAX];
    let tlen = join(&dir[..dlen], b"/tmp", &mut tdir)?;
    mkdir(&tdir[..tlen])?;

    let mut tmp = [0u8; PMAX];
    let tmplen = tmp_name(&tdir[..tlen], &mut tmp)?;

    let sparse = is_sparse(st);
    let mut digest = [0u8; 32];
    copy_hashed(src, &tmp[..tmplen], st, sparse, &mut digest)?;

    let mut hexbuf = [0u8; 72];
    hex(&digest, &mut hexbuf[..64]);
    let mut hlen = 64;
    if sparse {
        hexbuf[64] = b'.';
        hexbuf[65] = b's';
        hlen = 66;
    }

    let mut sub = [0u8; PMAX];
    let sublen = push(&dir[..dlen], b"/", &mut sub)?;
    let sublen = push_in(&mut sub, sublen, &hexbuf[..2])?;
    mkdir(&sub[..sublen])?;

    let mut blob = [0u8; PMAX];
    let blen = push(&sub[..sublen], b"/", &mut blob)?;
    let blen = push_in(&mut blob, blen, &hexbuf[..hlen])?;
    let blob = &blob[..blen];

    // A source that is already a link into the store (a file an earlier undo
    // restored from a blob) must not share the backup inode: the command is
    // about to write to it in place. Copy instead, even though the content
    // is already there.
    let mut bst: libc::stat = unsafe { core::mem::zeroed() };
    if st.st_nlink == 1
        && unsafe { libc::lstat(blob.as_ptr() as *const c_char, &mut bst) } == 0
        && bst.st_size == st.st_size
        && same_meta(st, &bst)
        && xattrs_equal(src, blob)
    {
        let _ = unsafe { libc::unlink(tmp.as_ptr() as *const c_char) };
        return link(blob, dst).then_some(false);
    }

    // The blob gets the backup's own mode, times and attributes, so every
    // link to it sees exactly what the source had.
    if !set_meta(src, &tmp[..tmplen], st) {
        let _ = unsafe { libc::unlink(tmp.as_ptr() as *const c_char) };
        return None;
    }
    if rename(&tmp[..tmplen], blob).is_none() {
        let _ = unsafe { libc::unlink(tmp.as_ptr() as *const c_char) };
        return None;
    }
    link(blob, dst).then_some(true)
}

/// `$UNDO_DATA_DIR`, or the session directory with `/sessions/<id>` cut off.
fn root_of(out: &mut [u8; PMAX]) -> Option<usize> {
    if let Some(d) = crate::sys::getenv(c"UNDO_DATA_DIR") {
        if d.first() == Some(&b'/') {
            return crate::sys::copy_into(out, d);
        }
    }
    let s = crate::sys::session_dir()?;
    let id = s.iter().rposition(|&b| b == b'/')?;
    let sessions = s[..id].iter().rposition(|&b| b == b'/')?;
    crate::sys::copy_into(out, &s[..sessions])
}

/// Copies `[off, off+len)` of `src` into the new file `dst`, leaving the
/// holes of that range as holes. A `fallocate` clears part of a file, so the
/// range is all that needs keeping, and a hole in it has to come back a hole
/// rather than as written zeros. `dst` is the NUL-terminated path.
pub fn copy_range(src: &[u8; PMAX], off: u64, len: u64, dst: &[u8; PMAX]) -> Option<()> {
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
    let mut buf = [0u8; 1 << 15];
    let ok = unsafe { libc::ftruncate(out_fd, len as libc::off_t) } == 0
        && copy_spans(in_fd, out_fd, off, len, &mut buf);
    unsafe {
        libc::close(in_fd);
        libc::close(out_fd);
    }
    ok.then_some(())
}

fn copy_spans(in_fd: c_int, out_fd: c_int, off: u64, len: u64, buf: &mut [u8]) -> bool {
    let end = (off + len) as libc::off_t;
    let mut pos = off as libc::off_t;
    while pos < end {
        let data = unsafe { libc::lseek(in_fd, pos, libc::SEEK_DATA) };
        if data < 0 {
            // ENXIO: the rest of the range is a hole. Anything else means this
            // filesystem cannot report extents, so copy the range verbatim.
            if errno() == libc::ENXIO {
                return true;
            }
            return span(in_fd, out_fd, off, 0, len, buf);
        }
        if data >= end {
            return true;
        }
        let hole = unsafe { libc::lseek(in_fd, data, libc::SEEK_HOLE) };
        if hole < 0 {
            return false;
        }
        let stop = hole.min(end);
        let data = data as u64;
        if !span(in_fd, out_fd, data, data - off, stop as u64 - data, buf) {
            return false;
        }
        pos = stop;
    }
    true
}

/// Copies `len` bytes at `from` to `to`, a chunk at a time.
fn span(in_fd: c_int, out_fd: c_int, from: u64, to: u64, len: u64, buf: &mut [u8]) -> bool {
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
            return false;
        }
        if n == 0 {
            return true;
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
                return false;
            }
            wrote += w as usize;
        }
        done += n as u64;
    }
    true
}

fn tmp_name(dir: &[u8], out: &mut [u8; PMAX]) -> Option<usize> {
    let mut name = [0u8; 40];
    let pid = unsafe { libc::getpid() } as u64;
    let mut len = fmt_u64(pid.wrapping_mul(1_000_003), &mut name);
    name[len] = b'-';
    len += 1;
    len += fmt_u64(TMP.fetch_add(1, Ordering::Relaxed), &mut name[len..]);
    let mut path = [0u8; PMAX];
    let plen = push(dir, b"/", &mut path)?;
    let plen = push_in(&mut path, plen, &name[..len])?;
    crate::sys::copy_into(out, &path[..plen])
}

fn push(base: &[u8], extra: &[u8], out: &mut [u8; PMAX]) -> Option<usize> {
    let len = base.len() + extra.len();
    if len >= PMAX {
        return None;
    }
    out[..base.len()].copy_from_slice(base);
    out[base.len()..len].copy_from_slice(extra);
    out[len] = 0;
    Some(len)
}

fn push_in(buf: &mut [u8; PMAX], base: usize, extra: &[u8]) -> Option<usize> {
    let len = base + extra.len();
    if len >= PMAX {
        return None;
    }
    buf[base..len].copy_from_slice(extra);
    buf[len] = 0;
    Some(len)
}

fn mkdir(path: &[u8]) -> Option<()> {
    let real = crate::real_sym!(
        b"mkdir\0",
        unsafe extern "C" fn(*const c_char, libc::mode_t) -> c_int
    )?;
    if unsafe { real(path.as_ptr() as *const c_char, 0o700) } == 0 || errno() == libc::EEXIST {
        Some(())
    } else {
        None
    }
}

fn link(from: &[u8], to: &[u8]) -> bool {
    let Some(real) = crate::real_sym!(
        b"link\0",
        unsafe extern "C" fn(*const c_char, *const c_char) -> c_int
    ) else {
        return false;
    };
    (unsafe { real(from.as_ptr() as *const c_char, to.as_ptr() as *const c_char) }) == 0
}

fn rename(from: &[u8], to: &[u8]) -> Option<()> {
    let real = crate::real_sym!(
        b"rename\0",
        unsafe extern "C" fn(*const c_char, *const c_char) -> c_int
    )?;
    (unsafe { real(from.as_ptr() as *const c_char, to.as_ptr() as *const c_char) } == 0)
        .then_some(())
}

/// A file whose allocation is smaller than its size has holes.
fn is_sparse(st: &libc::stat) -> bool {
    (st.st_blocks as u64).saturating_mul(512) < st.st_size.unsigned_abs()
}

/// Copies `src` into `tmp` while hashing it, so a content that is already
/// stored costs one read and a discarded temp file rather than a second
/// copy the session keeps. Sparse files are copied extent by extent and
/// hashed over their logical bytes, without ever writing the holes.
fn copy_hashed(
    src: &[u8; PMAX],
    tmp: &[u8],
    st: &libc::stat,
    sparse: bool,
    digest: &mut [u8; 32],
) -> Option<()> {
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
            tmp.as_ptr() as *const c_char,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if out_fd < 0 {
        unsafe { libc::close(in_fd) };
        return None;
    }

    let mut h = Sha256::new();
    let mut buf = [0u8; 1 << 15];
    let ok = if sparse {
        (unsafe { libc::ftruncate(out_fd, st.st_size) }) == 0
            && copy_sparse_hashed(in_fd, out_fd, st.st_size, &mut buf, &mut h)
    } else {
        copy_dense_hashed(in_fd, out_fd, &mut buf, &mut h)
    };
    unsafe {
        libc::close(in_fd);
        libc::close(out_fd);
    }
    ok.then(|| *digest = h.finish())
}

fn copy_dense_hashed(in_fd: c_int, out_fd: c_int, buf: &mut [u8], h: &mut Sha256) -> bool {
    let mut off = 0u64;
    loop {
        let n = unsafe {
            libc::pread(
                in_fd,
                buf.as_mut_ptr() as *mut c_void,
                buf.len(),
                off as libc::off_t,
            )
        };
        if n < 0 {
            break false;
        }
        if n == 0 {
            break true;
        }
        let n = n as usize;
        h.update(&buf[..n]);
        let mut done = 0usize;
        while done < n {
            let w = unsafe {
                libc::pwrite(
                    out_fd,
                    buf[done..].as_ptr() as *const c_void,
                    n - done,
                    (off as usize + done) as libc::off_t,
                )
            };
            if w <= 0 {
                break;
            }
            done += w as usize;
        }
        if done < n {
            break false;
        }
        off += n as u64;
    }
}

/// Walks the data extents, hashes them, and hashes the holes as zeros
/// without reading or writing them.
fn copy_sparse_hashed(
    in_fd: c_int,
    out_fd: c_int,
    size: libc::off_t,
    buf: &mut [u8],
    h: &mut Sha256,
) -> bool {
    let zeros = [0u8; 4096];
    let mut pos: libc::off_t = 0;
    while pos < size {
        let data = unsafe { libc::lseek(in_fd, pos, libc::SEEK_DATA) };
        if data < 0 {
            if errno() != libc::ENXIO {
                return false;
            }
            feed_zeros(h, &zeros, size - pos);
            return true;
        }
        let hole = unsafe { libc::lseek(in_fd, data, libc::SEEK_HOLE) };
        if hole < 0 {
            return false;
        }
        feed_zeros(h, &zeros, data - pos);
        let mut off = data;
        while off < hole {
            let want = ((hole - off) as usize).min(buf.len());
            let n = unsafe { libc::pread(in_fd, buf.as_mut_ptr() as *mut c_void, want, off) };
            if n <= 0 {
                return false;
            }
            let n = n as usize;
            h.update(&buf[..n]);
            let mut done = 0usize;
            while done < n {
                let w = unsafe {
                    libc::pwrite(
                        out_fd,
                        buf[done..].as_ptr() as *const c_void,
                        n - done,
                        off + done as libc::off_t,
                    )
                };
                if w <= 0 {
                    return false;
                }
                done += w as usize;
            }
            off += n as libc::off_t;
        }
        pos = hole;
    }
    true
}

fn feed_zeros(h: &mut Sha256, zeros: &[u8], mut n: libc::off_t) {
    while n > 0 {
        let take = (n as usize).min(zeros.len());
        h.update(&zeros[..take]);
        n -= take as libc::off_t;
    }
}

fn set_meta(src: &[u8; PMAX], tmp: &[u8], st: &libc::stat) -> bool {
    let Some(real_open) = crate::real_sym!(
        b"open\0",
        unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int
    ) else {
        return false;
    };
    let fd = unsafe {
        real_open(
            tmp.as_ptr() as *const c_char,
            libc::O_RDONLY | libc::O_CLOEXEC,
            0 as libc::c_uint,
        )
    };
    if fd < 0 {
        return false;
    }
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
    let ok = unsafe {
        libc::fchown(fd, st.st_uid, st.st_gid) == 0
            && libc::fchmod(fd, st.st_mode & 0o7777) == 0
            && libc::futimens(fd, times.as_ptr()) == 0
    };
    unsafe { libc::close(fd) };
    if !ok {
        return false;
    }
    copy_xattrs(&src[..], tmp);
    true
}

/// Same mode, size and timestamps; the content is implied by the digest.
/// Ownership is not compared because every blob is created by this
/// process, exactly like a private copy.
fn same_meta(a: &libc::stat, b: &libc::stat) -> bool {
    a.st_mode == b.st_mode
        && a.st_size == b.st_size
        && a.st_atime == b.st_atime
        && a.st_atime_nsec == b.st_atime_nsec
        && a.st_mtime == b.st_mtime
        && a.st_mtime_nsec == b.st_mtime_nsec
}

fn list_xattrs(path: &[u8], out: &mut [u8; NAMES_CAP]) -> Option<usize> {
    let n = unsafe {
        libc::llistxattr(
            path.as_ptr() as *const c_char,
            out.as_mut_ptr() as *mut c_char,
            NAMES_CAP,
        )
    };
    (n >= 0).then_some(n as usize)
}

fn get_xattr(path: &[u8], name: &[u8], out: &mut [u8; XATTR_CAP]) -> Option<usize> {
    let n = unsafe {
        libc::lgetxattr(
            path.as_ptr() as *const c_char,
            name.as_ptr() as *const c_char,
            out.as_mut_ptr() as *mut c_void,
            XATTR_CAP,
        )
    };
    (n >= 0).then_some(n as usize)
}

fn xattrs_equal(a: &[u8], b: &[u8]) -> bool {
    let mut na = [0u8; NAMES_CAP];
    let mut nb = [0u8; NAMES_CAP];
    let (Some(la), Some(lb)) = (list_xattrs(a, &mut na), list_xattrs(b, &mut nb)) else {
        return false;
    };
    if la != lb {
        return false;
    }
    let mut va = [0u8; XATTR_CAP];
    let mut vb = [0u8; XATTR_CAP];
    let mut i = 0;
    while i < la {
        let Some(end) = na[i..la].iter().position(|&c| c == 0) else {
            return false;
        };
        let name = &na[i..i + end + 1];
        let (Some(x), Some(y)) = (get_xattr(a, name, &mut va), get_xattr(b, name, &mut vb)) else {
            return false;
        };
        if x != y || va[..x] != vb[..y] {
            return false;
        }
        i += end + 1;
    }
    true
}

fn hex(digest: &[u8; 32], out: &mut [u8]) {
    for (i, b) in digest.iter().enumerate() {
        out[i * 2] = HEX[usize::from(b >> 4)];
        out[i * 2 + 1] = HEX[usize::from(b & 0x0f)];
    }
}

/// SHA-256: the shim may not allocate, and the blob name has to be the
/// content's identity rather than a guess.
struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    used: usize,
    total: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    fn new() -> Self {
        Sha256 {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            used: 0,
            total: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.used > 0 {
            let take = (64 - self.used).min(data.len());
            self.buf[self.used..self.used + take].copy_from_slice(&data[..take]);
            self.used += take;
            data = &data[take..];
            if self.used == 64 {
                let block = self.buf;
                self.compress(&block);
                self.used = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.used = data.len();
        }
    }

    fn finish(mut self) -> [u8; 32] {
        let bits = self.total.wrapping_mul(8);
        let mut pad = [0u8; 128];
        pad[..self.used].copy_from_slice(&self.buf[..self.used]);
        pad[self.used] = 0x80;
        let len = if self.used < 56 { 64 } else { 128 };
        pad[len - 8..len].copy_from_slice(&bits.to_be_bytes());
        for chunk in pad[..len].chunks_exact(64) {
            let mut block = [0u8; 64];
            block.copy_from_slice(chunk);
            self.compress(&block);
        }
        let mut out = [0u8; 32];
        for (i, v) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut a = self.h[0];
        let mut b = self.h[1];
        let mut c = self.h[2];
        let mut d = self.h[3];
        let mut e = self.h[4];
        let mut f = self.h[5];
        let mut g = self.h[6];
        let mut h = self.h[7];
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.h[0] = self.h[0].wrapping_add(a);
        self.h[1] = self.h[1].wrapping_add(b);
        self.h[2] = self.h[2].wrapping_add(c);
        self.h[3] = self.h[3].wrapping_add(d);
        self.h[4] = self.h[4].wrapping_add(e);
        self.h[5] = self.h[5].wrapping_add(f);
        self.h[6] = self.h[6].wrapping_add(g);
        self.h[7] = self.h[7].wrapping_add(h);
    }
}
