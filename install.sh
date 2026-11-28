#!/bin/sh
# install.sh - build and install undo into a prefix.
#
#   ./install.sh                     build release, install into ~/.local
#   ./install.sh --prefix /usr/local build release, install there
#   ./install.sh --no-build --bin target/debug/undo --lib target/debug/libundo.so
#   ./install.sh --version v0.1.0    download that release and install it
#
# Inside an unpacked release tarball the built pair sits next to this script,
# so ./install.sh there installs it without cargo or a source tree.
#
# --version downloads <repo>/releases/download/<tag>/undo-<ver>-<target>.tar.gz
# and its .sha256, checks the checksum, and runs the install.sh from inside
# it. UNDO_REPO (default YoannDev90/undo-rs) and UNDO_RELEASE_BASE (a URL
# prefix under which <tag>/ lives) point it elsewhere, which is also how the
# tests exercise it offline.
#
# Everything it installs is listed in share/undo/install-manifest, which is
# what `undo uninstall` reads, so a later uninstall removes exactly these
# files and nothing else. Sessions live in the data directory and are never
# touched by either side.
set -eu

prefix=${PREFIX:-$HOME/.local}
destdir=${DESTDIR:-}
bin=
lib=
build=1
version=

die() {
    printf 'install.sh: %s\n' "$*" >&2
    exit 1
}

while [ $# -gt 0 ]; do
    case $1 in
    --prefix)
        prefix=${2:?--prefix needs a directory}
        shift 2
        ;;
    --destdir)
        destdir=${2:?--destdir needs a directory}
        shift 2
        ;;
    --bin)
        bin=${2:?--bin needs a path}
        shift 2
        ;;
    --lib)
        lib=${2:?--lib needs a path}
        shift 2
        ;;
    --no-build)
        build=0
        shift
        ;;
    --version)
        version=${2:?--version needs a tag such as v0.1.0}
        shift 2
        ;;
    -h | --help)
        sed -n '2,/^set -eu/p' "$0" | sed 's/^# \{0,1\}//; $d'
        exit 0
        ;;
    *) die "unknown option $1" ;;
    esac
done

here=$(cd "$(dirname "$0")" && pwd)

# ------------------------------------------------------------- a release

# curl and wget are both optional; whichever is there downloads, and the
# checksum is checked before anything is unpacked.
fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL -o "$2" "$1" || die "could not download $1"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$2" "$1" || die "could not download $1"
    else
        die "need curl or wget to download a release"
    fi
}

check_sum() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum -c "$1.sha256" >/dev/null 2>&1 || die "checksum mismatch for $1"
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 -c "$1.sha256" >/dev/null 2>&1 || die "checksum mismatch for $1"
    else
        die "need sha256sum or shasum to check the download"
    fi
}

# Which prebuilt pair suits this machine. amd64 and arm64 only, because those
# are the two the C original supports and the two the shim is built for.
release_target() {
    [ "$(uname -s)" = Linux ] || return 1
    case $(uname -m) in
    x86_64 | amd64) m=x86_64 ;;
    aarch64 | arm64) m=aarch64 ;;
    *) return 1 ;;
    esac
    # Ask the libc that is running, not the one that happens to be installed:
    # musl-tools drops /lib/ld-musl-*.so.1 on a glibc machine, and picking the
    # musl pair there would install a shim nothing can preload.
    if ldd --version 2>&1 | grep -qi musl; then
        libc=musl
    elif ldd --version 2>&1 | grep -qi 'glibc\|gnu libc'; then
        libc=gnu
    elif [ -e "/lib/ld-musl-$m.so.1" ]; then
        libc=musl
    else
        libc=gnu
    fi
    printf '%s-unknown-linux-%s\n' "$m" "$libc"
}

if [ -n "$version" ]; then
    [ -z "$bin$lib" ] || die "--version fetches a release; do not pass --bin or --lib"
    target=$(release_target) ||
        die "no prebuilt binary for $(uname -s) $(uname -m); build from source with ./install.sh"
    ver=${version#v}
    name=undo-$ver-$target.tar.gz
    base=${UNDO_RELEASE_BASE:-https://github.com/${UNDO_REPO:-YoannDev90/undo-rs}/releases/download}
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT INT TERM
    printf 'downloading %s/%s/%s\n' "$base" "$version" "$name"
    cd "$tmp"
    fetch "$base/$version/$name" "$name"
    fetch "$base/$version/$name.sha256" "$name.sha256"
    check_sum "$name"
    tar xzf "$name"
    [ -x "$tmp/undo-$ver-$target/install.sh" ] ||
        die "$name does not contain undo-$ver-$target/install.sh"
    set -- --no-build --prefix "$prefix"
    if [ -n "$destdir" ]; then
        set -- "$@" --destdir "$destdir"
    fi
    exec sh "$tmp/undo-$ver-$target/install.sh" "$@"
fi

# A released tree carries the built pair at its root; a source tree does not.
if [ -z "$bin" ] || [ -z "$lib" ]; then
    if [ -x "$here/undo" ] && [ -r "$here/libundo.so" ]; then
        bin=$here/undo
        lib=$here/libundo.so
    fi
fi

if [ -z "$bin" ] || [ -z "$lib" ]; then
    [ "$build" = 1 ] || die "no --bin/--lib given and --no-build set"
    command -v cargo >/dev/null 2>&1 || die "cargo not found; install Rust or pass --bin/--lib"
    printf 'building...\n'
    (cd "$here" && cargo build --release --locked) || die "cargo build failed"
    bin=${bin:-$here/target/release/undo}
    lib=${lib:-$here/target/release/libundo.so}
fi
[ -x "$bin" ] || die "$bin is not an executable"
[ -r "$lib" ] || die "$lib is not readable"

bindir=$destdir$prefix/bin
libdir=$destdir$prefix/lib/undo
sharedir=$destdir$prefix/share/undo
bashdir=$destdir$prefix/share/bash-completion/completions
zshdir=$destdir$prefix/share/zsh/site-functions
fishdir=$destdir$prefix/share/fish/vendor_completions.d

install -d "$bindir" "$libdir" "$sharedir" "$bashdir" "$zshdir" "$fishdir"
install -m 0755 "$bin" "$bindir/undo"
install -m 0755 "$lib" "$libdir/libundo.so"
for f in undo.bash undo.zsh undo.fish; do
    install -m 0644 "$here/shell/$f" "$sharedir/$f"
done
install -m 0644 "$here/completions/undo.bash" "$bashdir/undo"
install -m 0644 "$here/completions/_undo" "$zshdir/_undo"
install -m 0644 "$here/completions/undo.fish" "$fishdir/undo.fish"

manifest=$sharedir/install-manifest
{
    printf '# undo install manifest: one absolute path per line\n'
    printf '%s\n' "$bindir/undo" "$libdir/libundo.so"
    for f in undo.bash undo.zsh undo.fish; do printf '%s\n' "$sharedir/$f"; done
    printf '%s\n' "$bashdir/undo" "$zshdir/_undo" "$fishdir/undo.fish"
} >"$manifest"
chmod 0644 "$manifest"

# The settings file is the one place configuration lives. It is written once,
# from a fully commented template, and deliberately left out of the manifest:
# a later uninstall removes what this script installed, not your settings.
if [ -z "$destdir" ]; then
    "$bindir/undo" config init --quiet 2>/dev/null || true
fi

# A dynamic musl build needs libgcc_s for the unwinder, and a bare Alpine
# does not ship it. Say so here rather than let `error while loading shared
# libraries` be the first thing the user sees.
got=$("$bin" --version 2>/dev/null) || got=
if [ -z "$got" ]; then
    printf 'installed undo, but it does not start here:\n\n' >&2
    "$bin" --version 2>&1 | sed 's/^/  /' >&2 || true
    printf '\nnote: on musl that is usually libgcc_s; `apk add libgcc` provides it\n' >&2
else
    printf 'installed undo %s\n' "${got#undo }"
fi
printf '  binary       %s\n' "$bindir/undo"
printf '  shim         %s\n' "$libdir/libundo.so"
printf '  hooks        %s/undo.{bash,zsh,fish}\n' "$sharedir"
printf '  completions  bash, zsh, fish\n'
printf '  settings     %s\n' "$(cd "$bindir" && ./undo config path 2>/dev/null || echo "$prefix/share/undo/undo.conf")"
printf '\n'
case :$PATH: in
*:$bindir:*) ;;
*) printf 'note: %s is not on your PATH\n\n' "$bindir" ;;
esac
printf 'capture every command in a new shell without touching your rc files:\n'
printf '  %s shell\n\n' "$bindir/undo"
printf 'or source the hook from your rc:\n'
printf '  bash  source %s/undo.bash\n' "$sharedir"
printf '  zsh   source %s/undo.zsh\n' "$sharedir"
printf '  fish  source %s/undo.fish\n' "$sharedir"
printf '\nthen run: undo doctor\n'
printf 'to remove it again: undo uninstall\n'
