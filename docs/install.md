# Build, install, uninstall

## From source

```sh
cargo build --release          # target/release/{undo,libundo.so}
./install.sh --prefix ~/.local # binary, shim, hooks, completions, manifest
make install PREFIX=~/.local   # the same thing through make
make dist                      # a release tarball + sha256, for this machine
undo uninstall                 # remove exactly what install.sh wrote
```

`cargo build` alone gives you two files and nothing else: run
`target/release/undo` and point `shim` in the settings at
`target/release/libundo.so` if you do not want an install at all.

The test targets are in [testing.md](testing.md).

## Installing without a Rust toolchain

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

`install.sh` also writes `~/.config/undo/undo.conf` if it is not there yet
(all commented, so it changes nothing until you edit it) and leaves it out of
its manifest: `undo uninstall` removes the program, never your settings.

## Shell hooks

Then add the hook for your shell and open a new terminal:

```sh
echo 'source ~/.local/share/undo/undo.bash' >> ~/.bashrc   # bash 5+
echo 'source ~/.local/share/undo/undo.zsh'  >> ~/.zshrc    # zsh
echo 'source ~/.local/share/undo/undo.fish' >> ~/.config/fish/config.fish
undo doctor
```

## musl

On musl the shim has to be built against the dynamic target, since a
`cdylib` cannot be static-linked into someone else's process:

```sh
# on Alpine (or in a container), which is what CI and the release do
RUSTFLAGS="-C target-feature=-crt-static" cargo build --release --locked
```

That flag is not optional: rustc *drops* the `cdylib` for a statically linked
musl target with nothing but a warning -- no `.so`, no error, and an install
that looks fine. `tests/musl.sh` therefore asserts both that the shim exists
and that it is a musl object.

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
