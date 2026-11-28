#!/bin/sh
# install.sh - build and install undo into a prefix.
#
#   ./install.sh                     build release, install into ~/.local
#   ./install.sh --prefix /usr/local build release, install there
#   ./install.sh --no-build --bin target/debug/undo --lib target/debug/libundo.so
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
    -h | --help)
        sed -n '2,/^set -eu/p' "$0" | sed 's/^# \{0,1\}//; $d'
        exit 0
        ;;
    *) die "unknown option $1" ;;
    esac
done

here=$(cd "$(dirname "$0")" && pwd)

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

printf 'installed undo %s\n' "$("$bin" --version 2>/dev/null | sed 's/^undo //')"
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
