# Build, install, uninstall

## Any distribution

`bootstrap.sh` is the install path for a machine that has nothing on it yet: it
reads `/etc/os-release`, installs the packages that are missing, and hands over
to `install.sh`.

```sh
curl -fsSL https://raw.githubusercontent.com/YoannDev90/undo-rs/main/bootstrap.sh | sh
```

That is the whole install on a machine with nothing on it: it resolves the
latest release, installs the packages the download needs, and hands over to
`install.sh`. In a checkout, the same script installs the tree instead:

```sh
./bootstrap.sh                    # this tree: build it, install into ~/.local
./bootstrap.sh --version v0.1.0   # a published release; no Rust, no build
./bootstrap.sh --version latest    # the newest release there is
./bootstrap.sh --prefix /usr/local
./bootstrap.sh --deps-only        # the packages, then stop
./bootstrap.sh --no-deps          # the packages are already there (Nix, an
                                  # immutable image, a policy that says no)
./bootstrap.sh --dry-run          # print every command, run none
```

Two sets of packages, and which one you get is the point of the split:

| Distribution | Manager | Install | Runtime | Build, from source |
| --- | --- | --- | --- | --- |
| Debian, Ubuntu, Mint | apt | `apt-get install -y --no-install-recommends` | curl ca-certificates tar coreutils | build-essential |
| Fedora, RHEL 9+, Rocky | dnf | `dnf install -y --setopt=install_weak_deps=False` | same | gcc glibc-devel |
| RHEL 7, 8, CentOS | yum | `yum install -y` | same | gcc glibc-devel |
| Arch, Manjaro | pacman | `pacman -S --needed --noconfirm` | same | gcc |
| openSUSE, SLES | zypper | `zypper --non-interactive install --no-recommends` | same | gcc glibc-devel |
| Alpine, postmarketOS | apk | `apk add --no-cache` | same, plus libgcc | gcc musl-dev |
| Void | xbps | `xbps-install -Sy` | same | base-devel |

The runtime set is what `install.sh --version` needs to download, verify and
unpack a tarball. `libgcc` rides with it on musl, because the released binary
links the unwinder dynamically and a base Alpine does not have it -- which is
otherwise the first thing a new user sees, as `error while loading shared
libraries`.

Detection reads `ID` and `ID_LIKE` from `/etc/os-release`, so a derivative
lands on its parent's row without being named (Mint on apt, Rocky on dnf,
postmarketOS on apk, Artix on pacman). `--pm apt|dnf|yum|pacman|zypper|apk|xbps`
names one for anything the file does not recognise, and the script falls back
to the managers it finds in `PATH` before giving up.

Packages go in with `sudo` when the script is not root, with `--no-recommends`
or the equivalent, never as an upgrade, and with `DEBIAN_FRONTEND=noninteractive`
on apt so a debconf dialog cannot block a container. Nothing else is touched:
the store, the settings file and your shell rc files are `install.sh`'s
business, and `undo uninstall` reverses it.

Rust is the reason the build half is separate. `--rust=rustup` (the default)
installs a minimal toolchain through rustup when `cargo` is missing;
`--rust=package` takes the distribution's, which is often older than edition
2024 allows; `--rust=none` installs nothing and lets you bring your own. The
workspace names `rust-version = "1.85"`, so even the distribution package fails
with "requires rustc 1.85" instead of on the first piece of syntax it has never
seen.

Piped from `curl` there is no tree next to the script, so with no `--version`
the default there is the latest release, and `install.sh` comes from the same
tag. The tag itself is whatever `github.com/<repo>/releases/latest` redirects
to -- the last segment of the effective URL, so there is no JSON to parse and
nothing that starts failing when the API rate-limits. No releases at all is an
error that says so, and suggests `--version <tag>`.

Pinning is what a script should do, and it never asks for `/latest`:

```sh
curl -fsSL https://raw.githubusercontent.com/YoannDev90/undo-rs/main/bootstrap.sh \
    | sh -s -- --version v0.1.0
```

A private fork, or any mirror, is the same two knobs as the test uses:
`UNDO_REPO=me/undo` names it, and `UNDO_RELEASE_BASE` overrides where the
tarballs live. GitHub's own `releases/download/...` URL answers 404 for a
private repository whatever token you send -- only its API reaches the bytes --
so for a private release, pull it first and install from the directory:

```sh
gh release download v0.1.0 -D dist/published/v0.1.0
UNDO_RELEASE_BASE=file://$PWD/dist/published ./install.sh --version v0.1.0
```

`--prefix DIR` (or `PREFIX=DIR`) installs somewhere else, and four variables
point the whole thing at a mirror or at a local directory, which is also how
the test runs it: `UNDO_REPO`, `UNDO_LATEST_URL`, `UNDO_RAW_BASE` (the tag's
directory, where `install.sh` is fetched from) and `UNDO_RELEASE_BASE` (the
prefix under which `<tag>/` holds the tarball).

`tests/bootstrap.sh` is the test of all this: a dry run per manager, with the
exact command checked as a string, then `--deps-only` in Alpine and Debian
containers, then a Debian container that installs a tarball over `file://` and
runs `undo`.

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
