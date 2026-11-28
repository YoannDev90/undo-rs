# Tests

Every script runs offline from a checkout, and each one says `skip` out loud
when it cannot run, instead of passing quietly.

```sh
cargo test                       # unit tests, no filesystem tricks
make test                        # unit + release build + e2e + release path
make e2e                         # the end-to-end suite against the release build
make differential UNDO_C_SHIM=../undo/shim/undo_shim.c   # journal parity with C
make completions                 # all three shells, asked what they offer
make musl                        # the whole suite in Alpine, under docker
make bootstrap                   # the install path, per distribution
tests/bench.sh                   # what the shim costs, per kind of change
```

## Unit tests

`cargo test` covers the parts that are pure logic: journal encode and parse,
the settings file (format, key restriction, project discovery, precedence with
the environment), session metadata, the diff renderer, and the reference-count
rules of the content store.

## End-to-end

`tests/e2e.sh` arms the shim exactly as the hooks do -- `LD_PRELOAD` plus
`UNDO_SESSION` in a fresh temp store -- and drives the real binary. It is the
suite that catches a regression in what the shim claims to do.

### Capture

Real deletions, `rm -rf` of a tree, `>` truncation, `mv` over an existing
file, `mkdir`, `chmod`, symlinks, a non-UTF-8 filename, dedup of repeated
writes, an ignored tree, mtime restore, xattr restore (including through a
truncation, which exercises the attribute copy), a no-op `chown`, and exit-code
passthrough.

Writes and copies through descriptors that exist *before* the session is
armed: three `write`s, a `writev`, a `pwrite`, a `sendfile` and a
`copy_file_range` into four files. It checks that each file gets one entry,
that a descriptor number reused after `close` does not lose the second file,
that the source of a copy is left alone, and that a file the session created
is not copied twice.

A shared writable mapping is kept at `mmap` time: the mapping changes the file,
undo restores it, and a `MAP_PRIVATE` mapping is left alone because it writes
nothing back.

### Undo, redo, and being interrupted

Redo toggling, `undo undo <n>` (including a dry run and a bad count), and a
simulated crash mid-undo: the next `undo` resumes at the change after the one
that was in flight, and `gc` leaves a session with a progress record alone.

### Metadata a copy has to carry

ACLs on `mkdir`/`rmdir`, restored through undo and redo. A `fallocate` punch
hole comes back with the data, and the file is sparse again. After a bare
`chmod`, the mode is what returns.

### `fallocate` through a descriptor from before the session

Nothing has copied the file, so the session must hold the window alone -- 64
KiB for a 4 MiB file -- undo must restore the data, and redo must punch it out
again. A collapse and an insert go through the same descriptor: the session
holds the tail from the offset (12 KiB of a 16 KiB file), undo puts the tail
back with the size the file had, and redo moves it again.

### The store

The content store has its own block: identical files stored once and shared,
the content hash as the blob name, a restore that materialises a private copy,
metadata that differs not being deduplicated, and `purge` emptying `blobs/`.
Sparse files go through the store too: a 1 MiB file with a 4 KiB extent is one
4 KiB blob, the blob name carries a `.s` suffix, undo hands back a file with
the same holes, and a dense twin of the same bytes gets its own blob.

Ownership: a copy that cannot `fchown` records the ids in a `.meta` sidecar,
and undo applies them or says it could not. Two hardlinks of one inode are
charged once by `gc`, and a checkpoint made with `--ttl` is dropped by `gc` when
it runs out.

### `list`, `log` and the index

The index is written, left alone when warm, rebuilt when missing or corrupt,
and bypassed for flags like `undone`. `log --since/--limit`, `--json` for
`list`/`log`/`show`/`diff`/`config`/`gc`/`doctor`, `pin` surviving `gc`,
checkpoints and `run --json` are all in there, as is `doctor`.

### Settings

The settings file is read, and so is a project file: the ignore list reaches
the shim through `undo run` and through the hook after a `cd`, the output names
the file and line, and a key a project file may not set is refused. The hook
reads the file, and `capture_shell` re-execs once rather than on every command.

### MCP

The handshake, the tool listing, a dry run, a revert, an unknown tool, and
checkpoint/restore through the server.

## Completions

`tests/completions.sh` asks bash, zsh and fish what they offer (it needs both
zsh and fish installed, and says so). Writing it found two bugs in this repo:
zsh read `$words[1]`, which is `undo` itself, so `undo restore` offered session
ids instead of checkpoint names, and fish offered every flag of every verb.
`tests/e2e.sh` also drives the bash completion, including `undo res` answering
`restore`.

## Journal parity

`tests/differential.sh` runs the same operations through the C shim of
[`edaywalid/undo`](https://github.com/edaywalid/undo) and through this one and
diffs the journals. It skips when `UNDO_C_SHIM` is not set; CI fetches the
original at a pinned commit and fails if the script skips.

## The release path

`tests/release.sh` stages a tarball with `packaging/dist.sh`, serves it from a
`file://` base through `UNDO_RELEASE_BASE`, and runs the whole install path:
download, checksum, install, manifest, uninstall, and the refusals (a
corrupted download, a missing tag, `--version` against a local binary). No
network, no cargo.

## The install path, per distribution

`tests/bootstrap.sh` has three parts. The first is a `--dry-run` per package
manager -- apt, dnf, yum, pacman, zypper, apk, xbps -- where the command is
checked as a string, so a flag added to one family does not silently land in
another. It also pins the split the script exists for: a release install must
not mention Rust, and `libgcc` must be there on Alpine and absent on glibc.

Between the two sits the one-line install: a stand-in GitHub (a `python3`
server where `/latest` redirects, the tag serves `install.sh`, the release
serves a tarball staged by `dist.sh`) is asked for it by `curl ... | sh` with
no argument at all, and its request log proves the tag came from the redirect
and the bytes came over the wire. Pinned `--version` must never touch
`/latest`, and a repo with no releases must say so instead of failing in curl.

The second half runs it for real: `--deps-only` in `alpine:3.24` and `debian:12`
(twice on Alpine, because a second run is what a user does after a failure),
then a Debian container with nothing on it that installs a release tarball over
`file://` and runs `undo --version`. The containers need docker and a network;
elsewhere the container half skips, except under `CI`, where it fails.

## CI

`.github/workflows/ci.yml` runs the format check, the unit tests, the end-to-end
suite, the differential test, the release path, the completions, the whole
suite again on musl in Alpine (`tests/musl.sh`), an arm64 build that links and
runs `--version` under qemu, and the install path in Alpine and Debian
containers (`tests/bootstrap.sh`). `release.yml` publishes the tarballs for
`x86_64`/`aarch64` on gnu and musl, smoke-tests each binary, and installs the
published release with `install.sh --version` as its last step.

Performance measurements and the two optimisations that were rejected live in
[performance.md](performance.md).
