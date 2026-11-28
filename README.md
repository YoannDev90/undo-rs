# undo (Rust)

[![CI](https://github.com/YoannDev90/undo-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/YoannDev90/undo-rs/actions/workflows/ci.yml)

Revert what the last shell command did to the filesystem.

A Rust implementation of [`edaywalid/undo`](https://github.com/edaywalid/undo):
the same idea, the same on-disk journal, the same shell hooks, rewritten as a
Rust workspace with one binary and one `cdylib` shim.

```console
$ touch x
$ rm x
$ undo
$ cat x          # back
```

Step back further, or keep a session around:

```console
$ undo undo 3                 # revert the last three commands, newest first
$ undo log --since 2h         # what changed this afternoon
$ undo pin 1795813414560827   # keep this session out of `undo gc`
$ undo unpin 1795813414560827
$ undo checkpoint before-cleanup   # name the state before the last command
$ undo restore before-cleanup      # go back to it, undoing newer commands too
```

## Status

Working, and tested against real filesystem operations:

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

`undo`, `undo redo`, `undo list`, `undo log`, `undo show`, `undo diff`,
`undo apply`, `undo run`, `undo shell`, `undo gc`, `undo purge`, `undo pin`,
`undo unpin`, `undo uninstall`, `undo undo <N>`, `undo checkpoint`,
`undo checkpoints`, `undo restore`, `undo uncheckpoint`, `undo config`,
`undo doctor`, `undo mcp` and `undo -i` are implemented, with `-n/--dry-run`,
`-y/--yes`, `--force` and `--json`.
`undo run --json` prints one JSON line describing the capture, `--json` also
works for `list`, `log`, `show`, `diff`, `checkpoints`, `config`, `gc` and
`doctor`
so a script never has to parse a table, and `undo mcp` serves the same
operations to agents over [MCP](#mcp-server).

A full undo or redo that is interrupted resumes where it stopped: the next
run picks up at the change after the one that was in flight, and `gc` leaves
half-replayed sessions alone. `undo list` and `undo log` are served from a
small index at the store root, so a store with hundreds of sessions stays a
directory scan instead of a journal parse per session. Backups copy a file
extent by extent, so a sparse file comes back sparse, and a directory
recreated by undo gets its POSIX ACLs back. Copies are content-addressed, so
the same bytes are stored once however many sessions saved them, and the
size accounting counts a shared inode once — `undo list`, `undo log` and
the `gc` cap all report what the store really occupies, blobs included.

Ported since: `install.sh`, `uninstall` and the bash/zsh/fish completions.
Not ported (yet): `upgrade` (it needs releases to upgrade from, and there
are none), packaging (deb/rpm/homebrew), and the website. None of them are
interesting for a port; see [Extending](#extending).

## Why Rust

The shim is the hard part, and Rust changes what is cheap to do there:

- **One language for both halves.** The CLI and the `LD_PRELOAD` library are
  two crates in one workspace, built by one `cargo build`. No C compiler in
  the loop, no header duplication, no `cgo`.
- **`cdylib` is a first-class artifact.** `libundo.so` is 319 KB in release,
  with no runtime and no allocator of its own.
- **The journal is a type.** `Op` is an enum, so "unknown op written by a
  newer shim" is a match arm the compiler makes you handle, not a string
  comparison you can forget.
- **The shim is portable C ABI and nothing else.** It type-checks against
  musl and against arm64 (`cargo check --target ...`, both in CI), which is
  what a shim injected into other people's processes has to do. musl is not
  only checked: CI builds it in an Alpine container and runs the whole
  end-to-end suite there, where every program the shim preloads is musl too.
  That needs `-C target-feature=-crt-static`, because rustc *drops* a
  `cdylib` for a statically linked musl target with nothing but a warning --
  no `.so`, no error, and an install that looks fine. Running it also found
  a real bug: musl exports `pwrite`, not the `pwrite64` alias glibc has, so
  every backup the shim made by copying came out as `lost`.
- **Bytes are bytes.** Paths are `Vec<u8>` end to end, so a filename that is
  not UTF-8 is not a special case; there is a test for it.

What Rust does *not* make easier: the shim still runs inside someone else's
`open()`. It must not allocate, must not panic, must not call a symbol it
interposes, and must survive being re-entered. Those rules are at the top of
`crates/undo-shim/src/lib.rs` and every function there obeys them.

## How it works

No daemon, no snapshotting, nothing runs between your commands.

1. **Hook.** A shell hook (bash, zsh, fish) arms the shim around every
   command: `LD_PRELOAD=libundo.so` plus `UNDO_SESSION=<dir>`. `undo shell`
   arms one for you: it starts bash, zsh or fish from a throwaway rc file
   that sources yours first and then the hook, so every command in that
   shell is captured without editing `~/.bashrc`. It needs a terminal, and
   it cannot retrofit a shell that is already running — that is the
   [kernel capture issue](https://github.com/YoannDev90/undo-rs/issues/2);
   `undo run -- <cmd>` remains the way to capture a single command. The hook
   takes its settings from [`undo.conf`](#configuration), not from exported
   variables.
2. **Journal.** While armed, the shim intercepts the destructive libc calls
   in the table above. Before each one goes through it saves the affected
   file into the session and appends a line to the journal. A deletion is
   saved by **hardlink**, so `rm -rf` on gigabytes copies nothing.
3. **Replay.** `undo` reads the journal and walks it in reverse: relink
   deleted files, move renames back, swap truncated files with their
   backups, remove accidental creations, recreate directories with their
   modes.

```
$UNDO_DATA_DIR/sessions/           (mode 0700)
└── 1795813414560827/
    ├── cmd        sh -c rm a.txt
    ├── journal    one line per change, replayed in reverse
    ├── data/      1599-1  = a.txt  (hardlink)
    ├── pid        owning process
    ├── done       written when the command finished
    ├── undone     RFC3339 time of the last undo
    ├── pinned     marker: `undo gc` leaves this session alone
    ├── degraded   why recording stopped, if it did
    ├── progress   how far an interrupted undo got (see crash safety)
    └── budget     bytes stored so far, shared by the whole session

$UNDO_DATA_DIR/index              cache behind `undo list` and `undo log`
$UNDO_DATA_DIR/checkpoints/        (mode 0700)
└── before-cleanup                 session id named by `undo checkpoint`
```

The journal and the session layout are the original's format, byte for byte:
`undo list`, `undo show` and `undo` from the Go implementation read a store
written by this one and the other way round. Only `budget` differs (see
below), and `checkpoints/`, `progress` and `index` are ours: the Go CLI does
not look at them, and deleting `index` costs one slower listing.

## Crates

| Path | What it is |
| --- | --- |
| `crates/undo-core` | journal parse/encode, session directories, replay engine, limits |
| `crates/undo-cli` | the `undo` binary: subcommands, prompts, unified diff, MCP server |
| `crates/undo-shim` | `libundo.so`: the interposers, backups, ignore rules, budgets |

## Configuration

One file, `~/.config/undo/undo.conf` (`$XDG_CONFIG_HOME` is honoured, and
`$UNDO_CONFIG` names a different path), so a dotfiles manager can carry the
whole setup:

```text
# ~/.config/undo/undo.conf
keep      = 50
max_store = 2G
data_dir  = ~/.cache/undo
ignore    = target:node_modules:build
```

It is `key = value` lines, `#` comments, sizes with a K/M/G suffix, `~` and
relative paths expanded (relative to the file's own directory), and `ignore`
may be repeated. A typo is an error with a line number instead of a silently
ignored line, which is what a shell variable could never give you.

```sh
undo config              # every setting, its value, and where it came from
undo config init         # write the commented template, never overwriting
undo config check        # parse the file, warn about paths that do not exist
undo config edit         # open it in $VISUAL or $EDITOR
undo config path         # where it is
```

| key | environment | default | meaning |
| --- | --- | --- | --- |
| `keep` | `UNDO_KEEP` | `30` | how many commands are kept, not files |
| `max_store` | `UNDO_MAX_STORE` | 1 GiB | total store budget, oldest pruned first |
| `max_bytes` | `UNDO_MAX_BYTES` | 256 MiB | largest file the shim will back up |
| `min_free` | `UNDO_MIN_FREE` | 2 GiB | stop recording below this much free space; `0` disables |
| `max_session` | `UNDO_MAX_SESSION` | half of `max_store` | how much one command may store; `0` disables |
| `data_dir` | `UNDO_DATA_DIR` | `~/.local/share/undo` | where sessions live |
| `ignore` | `UNDO_IGNORE` | empty | extra ignore patterns, `:` or `,` separated |
| `ignore_file` | `UNDO_IGNORE_FILE` | `~/.config/undo/ignore` | a plain list, used when `ignore` is empty |
| `default_ignore` | `UNDO_DEFAULT_IGNORE` | on | skip `node_modules`, `.git`, `target`, `.cache`, ... |
| `shim` | `UNDO_LIB` | searched for | which `libundo.so` to preload |
| `shell` | `UNDO_SHELL` | `$SHELL` | which shell `undo shell` starts |
| `capture_shell` | `UNDO_CAPTURE_SHELL` | off | re-exec the shell once with the shim loaded |

The environment still wins over the file, and it keeps the original's names,
because it is how the values reach a process that has to act inside
`open()`: the hooks read the file once with `undo config --sh` (fish uses
`--fish`) and export what it says, and `undo run`, `undo shell` and the MCP
server do the same for the commands they spawn. So `UNDO_DATA_DIR=/tmp/x
undo list` still works for a one-off, and the normal path never exports
anything by hand. `UNDO_SESSION` is not in this list on purpose: it is
runtime state, set per command by the hook, not configuration.

`capture_shell = on` restarts the shell once with the shim already in
`LD_PRELOAD`, which is what makes the shell's *own* work captured —
`echo x > file`, a builtin, a redirection the shell does without a child
process. The cost is one shell restart at startup; `undo shell` is the same
thing for a single shell, without touching your rc. The bash hook only
re-execs when it is sourced from `.bashrc`, since a re-exec'd interactive
bash reads `.bashrc` again but would not read any other file it might have
been sourced from.

### A file per project

A directory may carry a `.undo.conf` of its own, which applies to the tree
under it. `undo` looks for one from the working directory upward, and the
nearest one wins; a monorepo can therefore leave one project's build output
alone without moving the settings of the others:

```text
# ~/src/bigrepo/.undo.conf
ignore = corpus:snapshots
```

Such a file may set only `ignore`, `ignore_file` and `default_ignore`. The
rest is refused with a line number, and that is a security decision rather
than a taste one: a project file arrives with a clone, and `shim` would let a
repository point `LD_PRELOAD` at a library it ships, `data_dir` would let it
move or fill the store, and the size limits would let it stop keeping
anything -- silently, because a skipped file looks exactly like a file that
never changed. What a repository may say is what to leave alone.

`undo config` shows the project files it applied and attributes each key to
the file and line that set it. The shell hooks reread the ignore list after a
`cd` (`undo config --sh --ignore`, or `--fish --ignore`), so walking into a
project applies its file to the commands run there, and walking out of it
stops. A settings edit while you stay in the same directory takes effect at
the next `cd` or the next shell. `UNDO_NO_PROJECT=1` turns the search off,
which is what the test suite does so that a `.undo.conf` above `/tmp` cannot
change what it is testing.

## Differences from the Go implementation

Four things are deliberately not a straight translation.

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

## Limits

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

On musl the shim has to be built against the dynamic target, since a
`cdylib` cannot be static-linked into someone else's process:

```sh
# on Alpine (or in a container), which is what CI and the release do
RUSTFLAGS="-C target-feature=-crt-static" cargo build --release --locked
```

`make musl` does that in an Alpine container, checks the shim came out as a
musl object, runs the whole end-to-end suite there, and -- with
`MUSL_ARGS=--dist` -- stages the musl tarball. On a bare Alpine the tarball
needs `apk add libgcc`: a dynamic musl build links the unwinder against
`libgcc_s.so.1`, which `busybox` does not bring along. `install.sh` says so
if the binary it just installed cannot start.

Cross-building the musl pair from a glibc host needs a musl toolchain and
`-C linker=musl-gcc`; the default `cc` there quietly produces a glibc-linked
`.so`, which loads into nothing on Alpine. `install.sh --version` picks the
pair that matches the libc that is running, so a release install on Alpine
gets the musl tarball.

### What it costs

`tests/bench.sh` runs three loops plainly and then with the shim armed the
way the hook arms it. On this container's overlayfs, 400 iterations each:

| mode      | plain   | armed   | delta    | journal lines |
|-----------|---------|---------|----------|---------------|
| create    | 46.4 µs | 54.2 µs | +7.8 µs  | 400           |
| overwrite | 20.7 µs | 206.8 µs| +186.1 µs| 400           |
| unlink    | 18.4 µs | 63.3 µs | +44.9 µs | 400           |

Intercepting a call costs a handful of instructions -- the write hooks ask a
per-thread cache whether the descriptor is already known, and `open` puts it
there -- so creating a file costs little more than the one appended journal
line. What costs is the backup, and it costs
exactly what a backup costs: an overwrite copies the old content into the
store (open twice, read, write, hash, `fchmod`/`futimens`/`fchown`, xattrs,
rename, link) and a removal is a hardlink. Around twenty syscalls either
way, which is ~190 µs on an overlay and a few µs on ext4 — per *change*,
not per byte: 4 KiB and 512 KiB cost the same order of magnitude, because
the file is copied once in 64 KiB reads.

A real build says the same thing from the outside. `make -j4` over 200
one-line C files, twice each way: 996 ms plain, 1057 and 1077 ms armed, so
+6 to +8% for 600 recorded changes. The compiler costs ~5 ms per file and
the shim adds ~0.35 ms, which is a rounding error next to `cc` — and on a
filesystem with reflinks it is closer to nothing, since the backup is a
clone rather than a copy. What that leaves unmeasured is the build where a
single file is large (a 2 MiB object rebuilt per edit copies 2 MiB per
edit), which is where compression or a wider use of reflinks would pay.

Two ways to cut that were considered and dropped. Caching the working
directory to save the `getcwd` on relative paths is a per-thread cache of
process-wide state: one thread in `chdir`, or a `chdir` performed by a raw
syscall inside a library, and every later path in the session is wrong, in
a tool whose whole job is to name paths correctly. Batching the budget
file's `flock`+`pread`+`pwrite` would weaken the byte cap that stops a
runaway `cp` from filling the disk, which is the one thing the shim must
not get wrong.

## Build, test, install

```sh
cargo build --release          # target/release/{undo,libundo.so}
cargo test                     # unit tests
make test                      # unit tests + tests/e2e.sh against a temp store
make differential UNDO_C_SHIM=../undo/shim/undo_shim.c   # journal parity with the C shim
make e2e                       # the end-to-end suite against the release build
tests/bench.sh                 # what the shim costs, per kind of change
make completions               # bash, zsh and fish, each asked what it offers
make dist                      # a release tarball + sha256, for this machine
./install.sh --prefix ~/.local # binary, shim, hooks, completions, manifest
undo uninstall                 # remove exactly what install.sh wrote
```

### Installing without a Rust toolchain

Every `v*` tag publishes `undo-<version>-<target>.tar.gz` with a `.sha256`
next to it, plus a `SHA256SUMS`, for `x86_64` and `aarch64`, gnu and musl.
`install.sh` knows how to fetch one:

```sh
./install.sh --version v0.1.0            # into ~/.local, checks the checksum
./install.sh --version v0.1.0 --prefix /usr/local
```

It works out the triple from `uname -m` and from the libc that is
*running* (`ldd --version`, so a machine with musl-tools installed next to
glibc still gets the glibc pair), downloads the tarball and its checksum,
refuses to unpack if they disagree, and then runs the `install.sh` from
inside the tarball. Untar one by hand and `./install.sh` works too: a
released tree carries the built pair at its root, so it needs no cargo, no
source and no network. `UNDO_REPO` and `UNDO_RELEASE_BASE` point it at a
fork or a mirror, and `tests/release.sh` uses the latter with `file://` to
run the whole path -- stage, download, checksum, install, manifest,
uninstall, and the two refusals -- without a network.

`packaging/dist.sh <target>` is what the release workflow calls per target:
it stages the tarball from `target/<target>/release/`, and it is the same
tree `make dist` produces locally. The workflow refuses a tag that does not
match the version in `Cargo.toml`, smoke-tests each binary (under qemu for
arm64), and then installs the published release with `install.sh --version`
as its last step -- the one check that the download path works where users
will actually point it.

`install.sh` builds the release profile unless `--no-build` (with `--bin`
and `--lib` it installs what you point it at), copies the binary, the shim,
the three hooks and the bash/zsh/fish completions into the prefix, and
writes `share/undo/install-manifest`, the list of absolute paths it
installed. `undo uninstall` reads that manifest, so it removes those files
and nothing else, prunes the directories it emptied but never above the
prefix, and stops there: your sessions are your data, so `--purge` is what
deletes them. `make install PREFIX=…` and `make uninstall` call the same
path.

`tests/e2e.sh` arms the shim exactly as the hooks do and checks real
deletions, `rm -rf` of a tree, `>` truncation, `mv` over an existing file,
`mkdir`, `chmod`, symlinks, dedup of repeated writes, ignored trees, redo
toggling, a non-UTF-8 filename, mtime restore, xattr restore (including
through a truncation, which exercises the attribute copy), no-op `chown`,
exit-code passthrough, `--json`, `log --since/--limit`, `pin` surviving `gc`,
`undo undo <n>` (including dry-run and a bad count), `doctor`, checkpoints
and `run --json`, then the MCP handshake, tool listing, a dry-run, a revert,
an unknown tool, and checkpoint/restore through the server. It also
simulates a crash mid-undo and checks that the next `undo` resumes at the
right change, plus `gc` keeping a session with a progress record. It also
checks the `list`/`log` index: written, left alone when warm, rebuilt when
missing or corrupt, and bypassed for flags like `undone`. The last block
covers ACLs on `mkdir`/`rmdir` (restored through undo and redo) and a
`fallocate` punch hole, checking that the data comes back and the file is
sparse again. The punch is also tested through a descriptor that exists
before the session is armed, where nothing has copied the file: the session
must then hold one window (64 KiB for a 4 MiB file), undo must restore the
data, and redo must punch it out again. A collapse and an insert go through
the same descriptor: the session holds the tail from the offset (12 KiB for a
16 KiB file), undo puts the tail back with the size the file had, and redo
moves it again. The last of those blocks writes through five descriptors
opened before `UNDO_SESSION` is set -- three `write`s, a `writev`, a
`pwrite`, a `sendfile` and a `copy_file_range` -- and checks that the four
files come back with one entry each, that the descriptor number being reused
after `close` does not lose the second file, that the source of a copy is
left alone, and that a file the session created is not copied twice. The content store has its own block: identical files stored
once and shared, the content hash as the blob name, a restore that
materialises a private copy, metadata that differs not being deduplicated,
and `purge` emptying `blobs/`. Sparse files now go through the store: a
1 MiB file with a 4 KiB extent is stored as one 4 KiB blob, the blob name
carries a `.s` suffix, and undo hands back a file with the same holes; a
dense twin of the same bytes gets its own blob. Ownership is checked too: a
copy that cannot `fchown` records the ids in a `.meta` sidecar and undo
applies them or says it could not. Two hardlinks of one inode are charged
once by `gc`, and a checkpoint made with `--ttl` is dropped by `gc` when it
runs out. `install.sh`/`undo uninstall` and the completions have their own
block, including the bash completion answering `undo res` with `restore`.
`tests/completions.sh` does the same for all three shells (it needs zsh and
fish installed, and says so rather than passing quietly); writing it found
two bugs in this repo — zsh read `$words[1]`, which is `undo` itself, so
`undo restore` offered session ids instead of checkpoint names, and fish
offered every flag of every verb.

`install.sh` also writes `~/.config/undo/undo.conf` if it is not there yet
(all commented, so it changes nothing until you edit it) and leaves it out of
its manifest: `undo uninstall` removes the program, never your settings.

Then add the hook for your shell and open a new terminal:

```sh
echo 'source ~/.local/share/undo/undo.bash' >> ~/.bashrc   # bash 5+
echo 'source ~/.local/share/undo/undo.zsh'  >> ~/.zshrc    # zsh
echo 'source ~/.local/share/undo/undo.fish' >> ~/.config/fish/config.fish
undo doctor
```

## MCP server

`undo mcp` speaks the Model Context Protocol over stdin/stdout, so an agent
can inspect the store, run a command under capture, and revert its own last
command. It is the CLI behind ten tools, not a second implementation:

| Tool | What it does |
| --- | --- |
| `undo_list` | recent sessions, newest first (`limit`) |
| `undo_log` | recent commands, oldest first (`since`, `limit`) |
| `undo_show` | what a session changed (`id`, defaults to the latest) |
| `undo_diff` | the same, with unified content diffs |
| `undo_revert` | revert a session or the latest undoable one (`id`, `dry_run`, `force`) |
| `undo_redo` | re-apply an undone session (`id`, `dry_run`, `force`) |
| `undo_checkpoint` | name the state before a session (`name`, `id`) |
| `undo_checkpoints` | list named checkpoints |
| `undo_run` | run a command under capture (`command`, `cwd`), return its output, exit code and session id |
| `undo_restore` | go back to a checkpoint (`name`, `dry_run`) |

Register it with any MCP client:

```json
{
  "mcpServers": {
    "undo": {
      "command": "undo",
      "args": ["mcp"]
    }
  }
}
```

`undo_run` is the one tool that executes something, and it exists for a
reason: an agent that does not live inside the hooked shell has no other way
to get its own changes recorded. Everything else inspects or reverts, so an
agent can keep using its own shell and call `undo_revert` when the result
was not what it wanted. Pass a `progressToken` in `_meta` and the command's
output arrives as `notifications/progress` while it runs, instead of in one
lump at the end.

Sessions are also exposed as resources: `resources/list` returns one
`undo://session/<id>` per session (newest first, 25 per page, with
`nextCursor`) and `resources/read` returns what `undo show` prints, so a
client can put the store in a sidebar instead of calling a tool.
`resources/subscribe` is real: after any tool call that changes the store,
the server sends `notifications/resources/updated` for the subscribed URIs.
There is no watcher thread, so those notifications only arrive while the
server is answering a request, which is when a client can act on them
anyway. Every tool runs against the store selected by `UNDO_DATA_DIR` in the
server's environment, and `undo doctor` checks that store before the agent
starts.

`undo-cli` links `serde_json` for the JSON-RPC transport; `undo-core` and
the shim still depend on `libc` alone.

## Extending

The interesting extensions are the ones the current architecture cannot do,
not more CLI verbs.

**1. Capture that does not need libc.** Not written, and deliberately so:
`LD_PRELOAD` is why Go binaries and `sudo` are invisible, and an eBPF
collector would close that, but a collector that cannot be run and tested
is worse than none. `undo doctor` now probes the whole path instead of
promising it: kernel release, BTF, `unprivileged_bpf_disabled`, `CAP_BPF`
and `CAP_SYS_ADMIN`, and finally a real `bpf(BPF_MAP_CREATE)` — the only
answer that matters. On a normal container that reads
`bpf capture unavailable (bpf(BPF_MAP_CREATE): EPERM (no CAP_BPF),
unprivileged_bpf_disabled=2, ...)`, which is the state of every CI runner
and most laptop shells.

The shape it would take: an `aya` program attached to `vfs_unlink`,
`vfs_rename`, `vfs_write` and the open path, filtering on a cgroup or on the
process tree of the hooked shell, with paths resolved in userspace from
`/proc/<pid>/fd` and `d_path` on the dentry the way `bpftrace` does. Every
event goes through the same journal ops the shim writes, so the store, the
replayer and the CLI do not change at all — only the producer does. The
backup still has to happen before the write, which is why the write-side
hooks need a `BPF_PROG_TYPE_LSM` hook (`file_permission`) that can block
until userspace answers, or a `fanotify` permission event; tracepoints alone
can only report after the fact. That, the `CAP_BPF` requirement, and the
root-installed loader are the reason this stays an opt-in mode
(`undo capture --mode=ebpf`) rather than the default.

**2. A content-addressed store.** In: a dense copy lands in
`blobs/<xx>/<sha256>` and is hardlinked into the session, so identical bytes
are stored once and shared across commands and files. The journal does not
change, only `data/`, and `undo gc` sweeps the entries nothing links to any
more. Because the backup inode is what undo swaps in, a blob is only reused
for a file that is identical in mode, timestamps and xattrs, and a shared
backup is materialised into a private copy before it goes back into place;
sparse files keep the extent copy. What is left is compression (a blob is
stored verbatim, where zstd would shrink text several times over) and the
cross-device case, which still copies once before it can dedup.

**3. Crash safety.** A full undo or redo writes `progress` before each
entry, so an interrupted replay resumes at the next change instead of
starting over, and `gc` keeps the session until it finishes. What is left is
the power-loss side: the record is not fsync'd, and the entry that was in
flight is assumed to have landed rather than verified. Per-op state checks,
or a recorded hash for `mod` and `exchange`, would close that window.

**4. ACLs and sparse holes.** In, without a new op. A directory only has a
mode in the original's journal, so `mkdir` and `rmdir` record the two ACLs a
directory can carry as `xattr` entries around the op; changing an ACL with
`setfacl` was already covered, and `chmod` cannot lose named entries because
the mode it records is the mask. Backups are copied extent by extent
(`SEEK_DATA`/`SEEK_HOLE`), so a sparse file stays sparse through an undo, and
`fallocate` with `PUNCH_HOLE` or `ZERO_RANGE` is captured as a `range` entry
that holds the cleared window only, so a punch in a 4 GiB file saves 64 KiB
rather than the file, and the entry re-applies the same call on redo.
`COLLAPSE_RANGE` and `INSERT_RANGE` use the same entry with the tail from the
offset as its window, plus the size the file had, because those two calls
also change the size. The journal op is an addition the original never
wrote, and `undo` only ever reads journals it wrote itself.

**5. Named checkpoints.** In: `undo checkpoint <name> [id] [--ttl 7d]` writes
the session id into `checkpoints/<name>` and, with a ttl, an expiry line;
`undo restore <name>` undoes that session and every newer command still
applied; `undo gc` keeps checkpointed sessions and drops the ones whose ttl
ran out, which needs no daemon because `gc` already prunes. `undo
checkpoints --json` gives scripts the expiry as a unix timestamp. Nothing is
left here that this design wants.

**6. An index for `list` and `log`.** In, as a cache rather than a source of
truth: `index` at the store root records `(id, cmd, changes, bytes)` per
session, keyed by the journal's mtime and size plus the `data/` mtime. A
listing is then a directory scan, one small read per session for the flags
that change without touching either (`undone`, `pinned`, `done`), and a
journal parse plus a `data/` walk only for sessions that moved. On a store
of 800 sessions with 40 changes each, `undo log` went from 172 ms to 27 ms
and `undo list` from 55 ms to 28 ms; the first listing after the cache is
cold pays for both, at 175 ms. It is always safe to delete `index`, and
`gc` drops it after removing sessions. What would still help is a writer in
the shim, which would make the cache unnecessary for the sessions the shell
hook creates; that is not worth the allocator-free constraint today.

**7. Agent integration.** In: `undo run --json`, `undo mcp`, the `undo_run`
tool that captures a command the agent asks for, sessions exposed as
`undo://session/<id>` resources with pagination, `notifications/progress`
streamed line by line while the command runs, and `resources/subscribe`
answered with `notifications/resources/updated` after every mutating tool
call. What is left is nothing specific: the next step is whatever an agent
asks for.

**8. Performance.** Measured, not guessed: `tests/bench.sh` and the table in
[What it costs](#what-it-costs). Intercepting a call turned out to be free at
that resolution, so the `getenv`, the TLS lookup and the ignore scan that a
suspicious reader would optimize first are not where the time goes; what is
left is the backup, which is what it is. That closes the two ideas that
looked obvious in the abstract — `statx(AT_STATX_DONT_SYNC)` instead of
`lstat`, and per-directory ignore verdicts — as unmeasured micro-wins on a
path that does not show up, and it is why the cwd cache was rejected rather
than written. The build workload is measured too, and it costs single-digit
percentages (+6 to +8% on `make -j4` over 200 files). What is left is the
large-file case: a rebuild copies each object file whole, so on a filesystem
without reflinks a 2 MiB `.o` pays 2 MiB per rebuild, and that is where
compression of the store would earn its place.

## License

MIT. The journal format, the session layout and the shell hooks are adapted
from [`edaywalid/undo`](https://github.com/edaywalid/undo) (MIT), which this
project is a port of.
