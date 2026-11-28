# Design notes

Why this is a Rust port, and the places where it is deliberately not a
straight translation of [`edaywalid/undo`](https://github.com/edaywalid/undo).

## Why Rust

The shim is the hard part, and Rust changes what is cheap to do there:

- **One language for both halves.** The CLI and the `LD_PRELOAD` library are
  two crates in one workspace, built by one `cargo build`. No C compiler in
  the loop, no header duplication, no `cgo`.
- **`cdylib` is a first-class artifact.** `libundo.so` is under 400 KB in
  release, with no runtime and no allocator of its own.
- **The journal is a type.** `Op` is an enum, so "unknown op written by a
  newer shim" is a match arm the compiler makes you handle, not a string
  comparison you can forget.
- **The shim is portable C ABI and nothing else.** It builds, and runs,
  against both glibc and musl, and against arm64 under qemu, which is what a
  shim injected into other people's processes has to do. Running it on musl rather than type-checking it found
  a real bug: musl exports `pwrite`, not the `pwrite64` alias glibc has, so
  every backup the shim made by copying came out as `lost`. How it is built
  is in [install.md](install.md#musl).
- **Bytes are bytes.** Paths are `Vec<u8>` end to end, so a filename that is
  not UTF-8 is not a special case; there is a test for it.

What Rust does *not* make easier: the shim still runs inside someone else's
`open()`. It must not allocate, must not panic, must not call a symbol it
interposes, and must survive being re-entered. Those rules are at the top of
`crates/undo-shim/src/lib.rs` and every function there obeys them.

## Differences from the Go implementation

None of these is a straight translation, and each one is a case where the
straight translation would have been the wrong answer.

**Reflink backups.** When a file is rewritten in place, the old bytes have to
be copied. On btrfs and xfs the shim asks the kernel for a reflink
(`ioctl(FICLONE)`) first, so the backup shares extents and costs no data
blocks; everywhere else it falls back to a plain copy. A `>` truncation of a
2 GB log is then free to undo instead of 2 GB of new disk.

**The budget counter is a file with a lock.** The original maps a struct
shared and uses atomics, which is faster but leaks a mapping per thread and
can be reset by a racing `ftruncate`. This one is an 8-byte file read and
written under `flock`; one extra syscall pair per backup, and no mapping to
own.

**Ignore rules are matched without allocating.** Same semantics (whole path
component, or absolute prefix for patterns starting with `/`), same built-in
list, but the pattern list is copied into a static buffer once instead of
being `strdup`ed inside `open()`.

**Metadata beyond mode.** The original records `chmod` and stops there, so
`touch -d`, `chown` and `setfattr` were all silently lost. Three new journal
ops fix that: `chown`, `utime` and `xattr`, each recording the old *and* the
new value, so redo is exact too. A backup taken by copy now carries the
source's extended attributes along (`copy_xattrs`), which matters the moment
a file is truncated rather than deleted. Attribute values are read with a
sized `getxattr` first, so an 8 KiB cap costs nothing on the common case and
a value too large is reported rather than silently dropped.

**ACLs.** `chmod` cannot lose the named entries of an access ACL, and the
mode it records is the mask, so the mode is already an exact record of what
`chmod` changed. A directory has no content to copy, though: recreating one
from its mode alone drops an access ACL inherited from the parent's default
ACL. `mkdir` and `rmdir` therefore read `system.posix_acl_access` and
`system.posix_acl_default` and write them as ordinary `xattr` entries after
the `mkdir` line and before the `rmdir` line. Keeping the original's op set
means the Go implementation replays our journals unchanged, and the ordering
makes reverse replay remove the ACL before the rmdir and redo set it after
the mkdir.

**Ownership.** A backup copy is made by whoever runs the command, so it
starts out owned by them. `fchown` puts the original ids on the copy, which
works when that is the same user or when the command ran as root. When it
does not, the ids are written next to the backup as `data/<n>-1.meta`, and
the replayer applies them at undo time if *it* may chown; if it may not, the
content still comes back and `undo` says so on stderr
(`note: could not restore owner 0:0 of … (needs root)`) instead of losing the
owner silently. Such a file also never joins the content store, since a blob
can only carry this process's ownership.

**Content-addressed backups.** A copy is stored once under
`blobs/<xx>/<sha256>` and hardlinked into the session's `data/`, so storing
the same bytes twice costs a link instead of a second copy: two sessions
that back up the same file share one inode, and only the first pays for it.
An existing blob is only reused when the file is identical down to mode,
timestamps and extended attributes, because the backup inode is what gets
swapped back in and a shared inode cannot carry two different metadata sets;
when they differ, the content is copied again and the newer variant replaces
the blob entry while earlier links keep their inode. A file that is already
a link into the store is always copied, since the command is about to write
to it in place.

That last point is the whole reason `unshare` exists in the replayer: a
backup that is one link of a shared inode cannot be renamed into place, or
the live file would share an inode with every session holding the same
bytes and the next in-place write would rewrite their backups. Undo
materialises a private copy first (reflink where the filesystem has one) and
moves the live file into the backup slot as usual, so the toggle stays
symmetric. A blob is garbage when its only remaining link is the entry
itself; `undo gc` drops those, `undo purge` wipes the directory outright,
and `undo doctor` reports how many are waiting.

**Sparse files.** A backup taken by copy asks `SEEK_DATA`/`SEEK_HOLE` for the
source's extents, so a mostly-empty file costs only its real blocks and undo
gives the holes back instead of a fully allocated copy of zeros.
`fallocate` deletes or moves data without a `write` or a `truncate` to hang
it on. A punch or a zero range only clears a window, so only that window is
saved, extent by extent: a 4 MiB file with 64 KiB punched costs 64 KiB in the
session, and undo writes the window back with its holes and truncates the
file if the call had grown it. The other two modes move everything after the
offset, so `COLLAPSE_RANGE` and `INSERT_RANGE` save the tail from that offset:
a collapse of 4 KiB into a 1 GiB file costs the file minus 4 KiB, and an
insert costs the file minus the offset. Undo writes the tail back at the
offset and sets the size the file had, which is what the two calls change.
Plain allocation changes no content and is left alone. One case is skipped on
purpose: when the session already holds a full copy of the file,
that copy restores the window too, so no second backup is taken. Sparse files
skip the content store, whose copy is a plain write of the logical bytes and
would fill their holes back in.

**`undo diff` does not shell out.** A small LCS-based unified diff renderer
lives in `crates/undo-cli/src/diff.rs`, so `undo diff` works on a machine
with no `diff(1)`, and handles non-UTF-8 content by replacing invalid bytes
rather than refusing.

The journal and session layout stay the original's, so a store written here
is readable there, and the other way round; [internals.md](internals.md) has
the layout.
