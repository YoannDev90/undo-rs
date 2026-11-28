# What is captured

`LD_PRELOAD` puts a shim in front of the libc calls that destroy data, so every
one of them can be undone. This is the list, and then the list of what gets
past it.

| Operation | Captured | Reverted |
| --- | --- | --- |
| `unlink`, `unlinkat`, `remove` | hardlink or reflink backup | relinked |
| `rmdir`, `unlinkat(AT_REMOVEDIR)` | mode and both directory ACLs | directory recreated with its ACLs |
| `open(O_WRONLY/O_RDWR)`, `creat`, `fopen("w")` | copy or reflink of the old bytes, holes kept | swapped back |
| `open(O_CREAT)` on a missing path | path recorded | removed |
| `rename`, `renameat`, `renameat2` | old name, new name, clobbered target | moved back |
| `renameat2(RENAME_EXCHANGE)` | both names | swapped back |
| `truncate`, `truncate64`, `ftruncate`, `ftruncate64` | copy or reflink, holes kept | restored |
| `fallocate(PUNCH_HOLE, ZERO_RANGE)` | the cleared window, holes kept | window written back |
| `fallocate(COLLAPSE_RANGE, INSERT_RANGE)` | the tail from the offset | restored |
| `write`, `writev`, `pwrite`, `pwrite64`, `pwritev`, `pwritev2` | copy or reflink, once per descriptor | restored |
| `sendfile`, `copy_file_range`, `splice`, `tee` | copy or reflink of the file written into | restored |
| `mkdir`, `mkdirat` | path, inherited ACLs and an explicit mode | removed |
| `symlink`, `symlinkat`, `link`, `linkat` | path recorded | removed |
| `mkfifo`, `mkfifoat`, `mknod`, `mknodat`, `bind` on a unix socket | path, file type, mode, rdev | removed, or made again |
| `chmod`, `fchmod`, `fchmodat` | old mode | mode restored |
| `chown`, `lchown`, `fchown`, `fchownat` | old uid:gid | owner restored, with a note when it needs root |
| `utimensat`, `utimes`, `utime`, `futimens` | old and new atime/mtime | times restored |
| `setxattr`, `lsetxattr`, `fsetxattr` | old and new value | value restored |
| `removexattr`, `lremovexattr`, `fremovexattr` | old value | attribute back |
| anything too big, or unlinkable | `lost` entry | reported, not silently ignored |

`mkdir` with an explicit mode gets a `chmod` entry after it, since redo
recreates the directory with `0777 & ~umask`; a plain `mkdir` writes exactly
what the original writes.

Every row here has a case in the end-to-end suite, including the ones that are
easy to get wrong; see [testing.md](testing.md).

## What is not captured

`LD_PRELOAD` only reaches dynamically linked programs that go through libc.
Not covered: static binaries and raw-syscall programs (Go binaries), `sudo`
and setuid programs, and a mapping that already existed when the session
started -- a program that inherits one, or maps a file in a parent process
and then writes the pages, has no call left to hook.

A `write`, a `pwrite`, `writev`, `sendfile`, `copy_file_range` or a `splice`
through a descriptor opened before the session is captured: the file is
copied just before the first byte lands, and the descriptor is resolved once
rather than on every call.

A shared writable mapping (`mmap` with `PROT_WRITE` and `MAP_SHARED`, which
is how databases and some editors write) is captured when the mapping is
made, because there is nothing between the map and the page that changes:
the file is kept up front, once, and the mapping then does what it likes.
That costs one copy of the file at map time, which is the price of not
losing what the pages write later. `MAP_PRIVATE` mappings write nothing
back and are not kept.

Anything run outside the hooked shell is not captured at all (use `undo run`
there). This is a safety net, not a backup.

Same platform support as the original: Linux, glibc or musl, amd64 and arm64.
macOS is out because SIP strips injection into system binaries.

Building the shim on musl, and what a musl install needs, is in
[install.md](install.md#musl).

How a backup is actually made -- hardlink, reflink, content store, sparse
extents -- is in [design.md](design.md).
