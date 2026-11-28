# Ideas and what is left

The interesting extensions are the ones the current architecture cannot do,
not more CLI verbs. Each item says where it landed when it did, so this is
both a roadmap and a record of why the design is what it is.

## Ported, and not ported

Ported since: `install.sh`, `uninstall` and the bash/zsh/fish completions.
Not ported (yet): `upgrade` (it needs releases to upgrade from, and there are
none), packaging (deb/rpm/homebrew), and the website. None of them are
interesting for a port; what is interesting is below.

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
[performance.md](performance.md). Intercepting a call turned out to be free at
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
