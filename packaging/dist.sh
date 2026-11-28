#!/bin/sh
# dist.sh - stage a release tarball for one target triple.
#
#   sh packaging/dist.sh x86_64-unknown-linux-gnu
#   sh packaging/dist.sh <target> --bin target/<target>/release/undo \
#                                 --lib target/<target>/release/libundo.so \
#                                 --out dist
#
# The tree it writes is the repository layout with the built binary and shim
# at the root instead of under target/, plus the sidecars they are installed
# with. That is deliberate: unwrap the tarball, run ./install.sh, and it
# installs with no cargo, no source and no network -- install.sh picks up the
# pair next to itself. `install.sh --version` does exactly that after checking
# the tarball's own sha256.
set -eu

out=dist
bin=
lib=
target=
explicit=0

while [ $# -gt 0 ]; do
    case $1 in
    --bin)
        bin=${2:?--bin needs a path}
        explicit=1
        shift 2
        ;;
    --lib)
        lib=${2:?--lib needs a path}
        explicit=1
        shift 2
        ;;
    --out)
        out=${2:?--out needs a directory}
        shift 2
        ;;
    -h | --help)
        sed -n '2,/^set -eu/p' "$0" | sed 's/^# \{0,1\}//; $d'
        exit 0
        ;;
    -*) printf 'dist.sh: unknown option %s\n' "$1" >&2; exit 1 ;;
    *)
        [ -n "$target" ] && { printf 'dist.sh: one target at a time\n' >&2; exit 1; }
        target=$1
        shift
        ;;
    esac
done

die() {
    printf 'dist.sh: %s\n' "$*" >&2
    exit 1
}

[ -n "$target" ] || die "no target triple given (see --help)"
here=$(cd "$(dirname "$0")/.." && pwd)
cd "$here"

ver=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
[ -n "$ver" ] || die "no version in Cargo.toml"

bin=${bin:-$here/target/$target/release/undo}
lib=${lib:-$here/target/$target/release/libundo.so}

# A plain `cargo build --release` writes target/release/; the triple only
# shows up under `--target`. Both are legitimate, so when nothing was named
# and the triple path is not there, the host layout is what was meant -- that
# is the case `make dist` and the release workflow are in.
#
# The triple is guessed the way install.sh guesses it, from uname and ldd, and
# not from `rustc -vV`: rustup can be installed with no default toolchain, and
# then rustc is an error rather than an answer.
host_triple() {
    case $(uname -m) in
    x86_64 | aarch64) m=$(uname -m) ;;
    *) return 1 ;;
    esac
    if ldd --version 2>&1 | grep -qi musl; then
        printf '%s-unknown-linux-musl\n' "$m"
    else
        printf '%s-unknown-linux-gnu\n' "$m"
    fi
}

if [ "$explicit" = 0 ] && [ ! -x "$bin" ] && host=$(host_triple) &&
    [ "$target" = "$host" ] && [ -x "$here/target/release/undo" ]; then
    bin=$here/target/release/undo
    lib=$here/target/release/libundo.so
fi

[ -x "$bin" ] || die "$bin is not an executable"
[ -r "$lib" ] || die "$lib is unreadable"

mkdir -p "$out"
out=$(cd "$out" && pwd)
name=undo-$ver-$target
stage=$out/$name
rm -rf "$stage" "$out/$name.tar.gz" "$out/$name.tar.gz.sha256"
mkdir -p "$stage/shell" "$stage/completions"

install -m 0755 "$bin" "$stage/undo"
install -m 0755 "$lib" "$stage/libundo.so"
install -m 0755 install.sh "$stage/install.sh"
for f in undo.bash undo.zsh undo.fish; do
    install -m 0644 "shell/$f" "$stage/shell/$f"
done
install -m 0644 completions/undo.bash "$stage/completions/undo.bash"
install -m 0644 completions/_undo "$stage/completions/_undo"
install -m 0644 completions/undo.fish "$stage/completions/undo.fish"
install -m 0644 README.md "$stage/README.md"
install -m 0644 LICENSE "$stage/LICENSE"
# the README links into docs/, so a released tree has to carry it
mkdir -p "$stage/docs"
for f in docs/*.md; do
    install -m 0644 "$f" "$stage/$f"
done

tar czf "$out/$name.tar.gz" -C "$out" "$name"
(cd "$out" && sha256sum "$name.tar.gz" >"$name.tar.gz.sha256")
rm -rf "$stage"

printf '%s\n' "$out/$name.tar.gz" "$out/$name.tar.gz.sha256"
