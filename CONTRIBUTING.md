# Contributing to undo

Thanks for looking. This is a small tool with a few sharp edges, so the useful
contributions are mostly of two kinds: a filesystem operation that is captured
wrong (or not at all), and a portability bug -- a distribution where the
install, a package, or the musl build does not work. Both are worth an issue
even before a patch.

- **Bug report** -- use the [issue form](https://github.com/YoannDev90/undo-rs/issues/new/choose).
  It asks for `undo doctor`, the distribution and the libc, because those are
  what half of the answers turn out to be.
- **Security problem** -- do not open an issue: [SECURITY.md](SECURITY.md) has
  a private channel and says what is in scope.
- **Idea, or something you want to take on** -- [docs/extending.md](docs/extending.md)
  lists what is missing on purpose and what was tried and did not work.

## Setting up

Rust 1.85 or newer (the workspace is edition 2024). Nothing else to build the
tool; the shell suites want `bash`, and `docker` for the ones that run Alpine.

```sh
cargo build --release
./install.sh --prefix ~/.local          # binary, shim, hooks, completions
echo 'source ~/.local/share/undo/undo.bash' >> ~/.bashrc
undo doctor                             # should say ok, except bpf if unprivileged
```

Without installing anything, `undo run -- <cmd>` arms the shim for one command:

```sh
UNDO_LIB=target/release/libundo.so target/release/undo run -- rm -rf ./tmp
UNDO_BIN=$PWD/target/release/undo UNDO_LIB=$PWD/target/release/libundo.so \
    target/release/undo -y
```

## Before you push

```sh
make lint     # cargo fmt --check, then clippy with -D warnings
make test     # unit tests, the end-to-end suite, the release path
```

`make test` needs nothing outside the repository. The other suites need a
container or a network and are worth running when you touched what they cover:
`make bootstrap` (install on Debian and Alpine), `bash tests/musl.sh` (the musl
build and the Alpine end-to-end), `sh tests/differential.sh` (journal parity,
see below), `bash tests/completions.sh` (zsh and fish). [docs/testing.md](docs/testing.md)
says what each one protects and what CI runs.

Four rules in this codebase are not style preferences; breaking one is how a
safety net stops being one:

1. **The journal stays byte-compatible with the C original.** `undo` here must
   read a store written by [`edaywalid/undo`](https://github.com/edaywalid/undo)
   and the other way round. `tests/differential.sh` compares both shims on the
   same operations. A format change is a conversation first, in an issue.
2. **The shim is not ordinary Rust.** It runs inside someone else's libc call:
   no allocation, no formatting, no panics, no unwinding, and every interposed
   function is reached through its `real!` pointer, never by name. The head of
   `crates/undo-shim/src/lib.rs` has the full list.
3. **The three targets keep building**: `x86_64` and `aarch64` on glibc, and
   `x86_64` on musl. A cast that clippy calls unnecessary may be what makes
   the musl build compile, which is why the shim allows that lint.
4. **`docs/` carries the reference, the README is a front page.** Moving a
   section out of the README means leaving a link behind; `docs/*.md` is what
   ships inside a release tarball.

`make lint` is held at `-D warnings`, so a new warning is a red build. If a
lint is wrong for a specific spot, say why next to the `#[allow(..)]` rather
than changing the lint for the whole crate.

## Pull requests

Small and focused beats complete. A PR that fixes the bug it describes, with a
case in the suite that would have caught it, is what gets merged; a rewrite of
three crates is hard to review and usually does not.

- Say what breaks today, in one paragraph, and how the change fixes it.
- Add the test. `tests/e2e.sh` has one case per row of the
  [capture table](docs/capture.md) -- a new captured operation is a new row and
  a new case, and that is the normal shape of a patch here.
- Keep `cargo fmt` output, and no new `unwrap()` in the shim.
- Commit messages follow what the history already uses: `fix(shim): ...`,
  `feat(conf): ...`, `docs: ...`, `test: ...`, a sentence case subject, then a
  body that explains the why, wrapped at 76 columns.
- Do not bump the version. The release workflow refuses a tag that is not the
  version in `Cargo.toml`, so the bump and the tag are one deliberate commit at
  release time, not part of a feature PR.

The README images are generated, not drawn: `make assets` re-renders the banner
and the two screenshots from `docs/assets/src` with chromium, over the real
output of the release build. Opinions about how they look are welcome; hand
edits to the PNGs are not, since the next `make assets` would overwrite them.

## Where to start

`Good first issue` is not curated, but the honest list is in
[docs/extending.md](docs/extending.md): the pieces left out on purpose (a
captured call that needs a different interception point, a filesystem that
behaves differently), each with why it was left. Anything in there is fair
game, and an issue saying "I am taking this one" saves duplicated work.

This project follows the [Contributor Covenant](CODE_OF_CONDUCT.md).
