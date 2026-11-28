# AGENTS.md

Rust port of [`edaywalid/undo`](https://github.com/edaywalid/undo). One Cargo
workspace, three crates, no runtime dependencies beyond `libc`.

## Build and test

```sh
cargo build --release      # target/release/{undo,libundo.so}
cargo test                 # unit + journal/metadata tests
make e2e                   # end-to-end suite against the release build
UNDO_C_SHIM=/path/to/undo/shim/undo_shim.c \
  sh tests/differential.sh   # journal parity with the C shim; skips if absent
```

`make lint` is `cargo fmt --check` then clippy over all targets at
`-D warnings`; it and `make test` are the two things CI runs first, as separate
jobs. The shim allows three lints at the crate level (`missing_safety_doc`,
`unnecessary_cast`, `too_many_arguments`) for reasons written at the head of
`crates/undo-shim/src/lib.rs`; anywhere else a warning is a red build, and an
`#[allow]` carries its reason on the spot. A new stable clippy may add a lint
and turn `main` red on a day nothing changed -- fix it or allow it, do not
lower the gate.

`make test` runs the unit tests, a debug build, `tests/e2e.sh` and
`tests/release.sh`. `tests/e2e.sh` honours `UNDO_BIN` and `UNDO_LIB`, so CI
points it at the release artifacts.

`tests/release.sh` stages a tarball with `packaging/dist.sh` and installs it
back through `install.sh --version` over a `file://` base, so the release
path is covered without a network.

`make bootstrap` runs `tests/bootstrap.sh`: a `--dry-run` per package manager
while checking the exact command as a string, then `bootstrap.sh --deps-only`
in Alpine and Debian containers, then a full install in Debian from a
`file://` base. The containers need docker and a network -- a sandbox without
one needs `UNDO_DOCKER_ARGS="--network host"`, and the test skips rather than
fails there, except under `CI`. Pushing a `v*` tag runs
`.github/workflows/release.yml`, which refuses a tag that is not the version
in `Cargo.toml`, builds each target, and finishes by installing the
published release the way a user would. A release needs no changelog file:
`gh` generates the notes from the commits.

## Layout

- `crates/undo-core` — journal encoding, session directories, replay engine,
  limits. No FFI; safe to unit test.
- `crates/undo-cli` — the `undo` binary and the unified diff renderer.
- `crates/undo-shim` — `libundo.so`, built as a `cdylib`. Interposes libc
  calls, writes backups and journal lines.
- `shell/` — bash, zsh and fish hooks. They arm `LD_PRELOAD` and
  `UNDO_SESSION` around each command.
- `tests/` — `e2e.sh` (behaviour), `differential.sh` (byte parity with the
  C implementation), `release.sh` (the tarball/download/install path).
- `packaging/dist.sh` — stages one release tarball from `target/<triple>/release/`.
- `install.sh` — the source of truth for what an install contains and for the
  manifest `undo uninstall` reads; `--version <tag>` downloads a release.
- `bootstrap.sh` — the same install for a machine with nothing: one branch per
  package manager (apt, dnf, yum, pacman, zypper, apk, xbps) to get the
  packages, Rust from rustup, then `exec install.sh`. It installs packages and
  nothing else; the store and the settings are not its business. Piped from
  `curl` it is the whole one-line install, so with no `--version` and no tree
  it resolves the newest release from the `releases/latest` redirect and takes
  `install.sh` from that tag.
- `docs/assets/` — the banner and the two README screenshots. The PNGs are
  what GitHub shows; their sources are the HTML in `docs/assets/src/`, and
  `make assets` re-renders them with chromium. The screenshots are not mockups:
  `build.py` runs `target/release/undo` in `/tmp/undo-shot/app` and paints that
  output, so a rerun produces the same picture on any machine. `banner.png` is
  1280×640, the size GitHub asks for in Settings → Social preview, which is the
  one part of this that has to be uploaded by hand.
- `CONTRIBUTING.md` — setup, the suites to run, the four invariants a patch
  must not break, and the shape of a commit. `SECURITY.md` is the report a shim
  or a replay bug goes to, and lists the trust boundaries (journal, MCP input,
  `.undo.conf`); `CODE_OF_CONDUCT.md` is the Contributor Covenant, unmodified
  except for the contact. `.github/ISSUE_TEMPLATE/` has the three forms --
  revert wrong, capture gap, idea -- and the bug form asks for `undo doctor`
  for the same reason the doctor exists.
- `README.md` — a front page: what it is, install, the everyday verbs, and a
  link per subject. Reference material lives in `docs/`, one file per subject
  (`commands`, `configuration`, `capture`, `internals`, `design`, `install`,
  `testing`, `performance`, `mcp`, `extending`). Moving a section there means
  leaving a link behind and keeping the anchors working: `tests/release.sh`
  builds a tarball from `packaging/dist.sh`, which ships `docs/*.md` because
  the README's links would be dead without it. The images under
  `docs/assets/` stay out: a tarball is not a web page.

## Rules for the shim

Everything in `crates/undo-shim` runs inside someone else's libc call:

- no allocation, no formatting, no panics, no unwinding;
- never call a symbol the crate interposes — resolve the real one with
  `real!`/`real_sym!`;
- paths are `[u8; PMAX]`/`&[u8]`, never `String`; filenames need not be UTF-8;
- the journal format and session layout must stay byte-compatible with the
  Go implementation; `tests/differential.sh` is the guard.
- a hook that cannot see the write has to save before it can happen. A shared
  writable mapping is kept at `mmap` time, because the stores that follow are
  page stores with no call to intercept; `MAP_PRIVATE` writes nothing back and
  is not kept. Anything inherited already mapped cannot be caught at all.
- never resolve a symbol musl does not export. musl has `pwrite`, `fopen`,
  `stat` and `ftruncate`, not the `*64` aliases glibc adds for LFS; resolving
  `pwrite64` there gave ENOSYS, so every backup made by copying was
  journalled as `lost` while the build and the `cargo check` stayed green.
  Resolve the name both libcs export and let the alias delegate to it.

musl is built and run, not only type-checked: `tests/musl.sh` builds in an
Alpine container with `-C target-feature=-crt-static` (without it rustc drops
the `cdylib` with only a warning), asserts `libundo.so` is a musl dynamic
object, then runs `tests/e2e.sh`, `tests/release.sh` and the staged tarball
on a bare Alpine. CI and the release both call that script.

## Settings

- `crates/undo-core/src/conf.rs` owns the format; the environment still wins
  over the file, and every key must exist in `KEYS`, `ENV` and the template.
- a project file (`.undo.conf`, found by walking up from the working
  directory) may set only `PROJECT_KEYS`. It arrives with a clone, so nothing
  that decides what runs (`shim`) or where data goes (`data_dir`) may come
  from one; the rest is refused with a line number.
- the shell hooks reread only the ignore list after a `cd` (`undo config
  --sh --ignore`), because that is the one key a project file changes as the
  shell moves around. Adding another key to `PROJECT_KEYS` means adding it
  there too.
- `UNDO_NO_PROJECT=1` turns discovery off; `tests/e2e.sh` sets it so the suite
  does not depend on what is above its temp directory.

## Conventions

- Edition 2024, `panic = "abort"` in every profile; `libc` is the only
  dependency of `undo-core` and `undo-shim`, `undo-cli` also uses
  `serde_json` for the MCP transport.
- `cargo fmt --check` is enforced in CI; build with `RUSTFLAGS=-D warnings`.
- Keep user-facing messages in the CLI (`crates/undo-cli`), not in the shim.
- The MCP server shells out to its own binary so tool output matches the CLI;
  keep the tool mappings thin and do not add logic there.
- `checkpoints/` sits next to `sessions/` and is our own addition: any command
  that removes sessions (`gc`, `purge`) must keep or prune the checkpoints
  that name them.
- A full replay writes `progress` (10 bytes: direction, in-flight flag, cursor
  as u64) before each entry, and `gc` keeps any session that has one. A resume
  assumes the in-flight entry landed; never turn that into a re-apply, since
  `mod` and `exchange` swap back instead of forward.
- `index` at the store root is a cache, never a source of truth: its entries
  are validated against the journal's mtime+size and the `data/` mtime, and
  everything else (`undone`, `pinned`, `done`, `degraded`) is read from disk
  on each listing. Treat a read failure or a malformed line as a miss.
- `mkdir` with an explicit mode journals a `chmod` right after the `mkdir`
  line, because redo recreates the directory with `0777 & ~umask`. A caller
  that passed 0777 writes nothing, which is what keeps that journal entry
  identical to the original's.
- A directory's ACLs are journaled as `xattr` entries, not as new `mkdir`/
  `rmdir` fields: after the `mkdir` line and before the `rmdir` line, which
  is what makes reverse replay remove the ACL before the rmdir and redo set
  it after the mkdir. `journal_acls`/`save_dir_acls` in the shim own that
  ordering; do not "simplify" it into one line.
- File backups are copied extent by extent so holes survive. `copy_plain` is
  the fallback for filesystems that answer `EINVAL` to `SEEK_DATA`; keep it.
  Sparse files skip the content store: its copy is a plain write of the
  logical bytes and would allocate the holes.
- A dense copy is stored once in `blobs/<xx>/<sha256>` and hardlinked into
  the session. Reuse an existing blob only when the source is private
  (`nlink == 1`) and identical in mode, times and xattrs; the backup inode is
  what undo swaps back in, so a shared inode cannot carry two metadata sets.
- Never rename a backup with `nlink() > 1` into a live path: `unshare()` in
  `restore.rs` materialises a private copy first. Without it, an in-place
  write to the restored file rewrites every other session's backup — there
  is an e2e test named for exactly that.
- Blob entries are hardlinks, so garbage is an entry with `nlink() == 1`:
  `gc` sweeps those after removing sessions and `purge` wipes `blobs/`.
- A copy takes the source's uid/gid with `fchown`. When that fails (not
  root, not the owner) the ids go to `<backup>.meta` and `restore_owner` in
  `restore.rs` applies them before the swap, reporting a `note:` when it
  cannot. The sidecar must stay next to the backup across swaps, and code
  that moves a backup elsewhere has to move it too. Never dedup a file that
  belongs to someone else: a blob can only carry this process's ownership.
- Disk accounting goes through `session::Usage`, which keys inodes by
  `(dev, ino)` and counts blobs, so a shared copy is charged once and a
  removal frees only the inodes nothing else references. `dir_size` dedupes
  within one session for the same reason; keep both inode-aware.
- `install.sh` owns the install: it copies the files and writes
  `share/undo/install-manifest`, then `undo uninstall` removes exactly what
  the manifest lists and prunes the directories it emptied. Add a new
  installed file to *both* halves, or it becomes a file uninstall cannot
  remove. Any path derived from `current_exe()` must be canonicalized before
  it is used to walk up to a prefix: `bin/../share` silently defeats an
  equality check and the pruning then climbs past the prefix.
- Completions live in `completions/` (bash, zsh, fish) and are installed to
  the prefix's completion directories. `tests/e2e.sh` covers the bash one;
  `tests/completions.sh` covers all three (`make completions`, needs zsh and
  fish) and CI runs it in its own job. In zsh, `$words[1]` is the command
  itself — the verb is `$words[2]`; and in fish every flag completion needs
  `__fish_seen_subcommand_from`, or every verb offers every flag.
- Configuration is one file, `~/.config/undo/undo.conf`, parsed by
  `crates/undo-core/src/conf.rs`. Adding a setting means touching `KEYS`,
  `ENV`, `Settings`, the parser arm, `env_pairs`, `TEMPLATE` and the README
  table in the same commit: `KEYS`/`ENV` are positional, and a key in one and
  not the other indexes the wrong variable. The environment still overrides
  the file and keeps the original's names, because the shim reads variables
  inside `open()` and cannot read a file there; the hooks materialise the
  file with `undo config --sh` (`--fish` for fish) and `undo run`,
  `undo shell` and the MCP server do it with `conf_env`. Never make the shim
  parse the conf: a `read()` from inside an interposed `open()` is how you
  deadlock on the loader's lock or recurse into our own hook.
- `undo config init` writes a template in which every line is commented out,
  so writing it changes nothing; it refuses to overwrite without `--force`,
  and `install.sh` calls it with `--quiet` only when `DESTDIR` is empty. The
  config is deliberately **not** in the install manifest: uninstall removes
  what install.sh put there, never the user's settings.
- `capture_shell = on` makes the hook re-exec the shell once with the shim in
  `LD_PRELOAD`, so writes the shell performs itself (`echo x > file`) are
  captured. The guard is the `LD_PRELOAD` check, not an env marker, so a
  second source of the hook cannot loop; the bash hook additionally requires
  `BASH_SOURCE[0]` to be `.bashrc`, because that is the only file a re-exec'd
  interactive bash re-reads.
- `tests/bench.sh` measures the shim per kind of change (create, overwrite,
  unlink) by compiling a small C loop and running it plainly and armed. Keep
  the numbers in the README honest by re-running it rather than quoting the
  existing table: the overhead is syscall-bound, so it depends on the
  filesystem (`BENCH_DIR` picks one) and on the container's I/O.
- MCP: `undo_run` streams the child's output as
  `notifications/progress` when the client sends a `progressToken`, and a
  mutating tool call emits `notifications/resources/updated` for whatever
  is subscribed. Resources page at 25 with an index cursor.
- The MCP server is a thin wrapper: `undo_run` is the only tool that spawns
  something, and it reuses `find_shim`/`preload` from `main.rs` rather than
  reimplementing capture. A new tool should map to a CLI verb the same way.
  `fallocate(PUNCH_HOLE|ZERO_RANGE)` is captured as a `range` entry holding
  only the cleared window; `COLLAPSE_RANGE`/`INSERT_RANGE` use the same entry
  with the tail from the offset, and its last field is the length of that
  window, because those calls change the size too and the saved window is not
  the length the call named. An older entry without that field falls back to
  `min(len, old - off)`, its only possible reading then. A `range` is skipped when a full copy of the file is already
  in the session, because that copy's swap restores the window anyway, and
  `range` and `node` are the ops the C original never wrote (its journal
  reader cannot read ours, and ours never has to read theirs).
- The write hooks (`write`, `writev`, `pwrite*`, `sendfile`,
  `copy_file_range`, `splice`, `tee`) exist for descriptors the session did
  not open: they copy the file just before the first byte, journal `mod`
  after the call returned, and remember the descriptor so the next write to
  it costs a cache probe. Two consequences worth keeping: the hooks must not
  ask `armed()` once the reentry guard is held -- it answers no, because
  "armed" means "this thread is not inside the shim" -- and the cache has to
  forget a descriptor on `close`, `close_range`, `dup2` and `dup3`, or a
  reused number silently skips the next file. `mark_created`/`created_seen`
  keep the hooks from copying a file the session itself created, which its
  own `create` entry already removes on undo.
- `mkfifo`/`mknod`/`bind` are hooked directly because glibc's `mkfifo` calls
  an internal alias of `mknod`, not the exported one: interposing `mknod`
  alone catches neither `mkfifo` nor `os.mkfifo`. A `node` entry is written
  only after the call succeeded, so the path was necessarily new, and undo is
  a plain unlink; redo is `mknod` with the recorded type plus a chmod, since
  the umask may differ by then.
