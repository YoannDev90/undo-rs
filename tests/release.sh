#!/usr/bin/env bash
# The release path, end to end and offline.
#
#   tests/release.sh
#
# packaging/dist.sh stages a tarball from the build in target/, and
# install.sh --version downloads it again over the file:// scheme, so the
# whole path runs here: the checksum, the unpack, the install, the manifest,
# uninstall, and the refusals (a corrupted checksum, a tag that is not there).
# Needs no network; the release workflow runs the same install.sh --version
# against the real GitHub after publishing.
set -u

here=$(cd "$(dirname "$0")/.." && pwd)
cd "$here" || exit 1
ok=0
failed=0

ok() {
    printf 'ok   %s\n' "$1"
    ok=$((ok + 1))
}
no() {
    printf 'FAIL %s\n' "$1"
    failed=$((failed + 1))
}
die() {
    printf 'release.sh: %s\n' "$*" >&2
    exit 2
}

bin=${UNDO_BIN:-$here/target/release/undo}
lib=${UNDO_LIB:-$here/target/release/libundo.so}
[ -x "$bin" ] || die "no $bin; run cargo build --release first"
[ -r "$lib" ] || die "no $lib; run cargo build --release first"
target=${UNDO_TARGET:-$(rustc -vV | sed -n 's/^host: //p')}
[ -n "$target" ] || die "could not work out the host triple"
ver=$("$bin" --version | sed 's/^undo //')
[ -n "$ver" ] || die "could not read the version from $bin"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export HOME=$work/home
export XDG_CONFIG_HOME=$work/xdg
mkdir -p "$HOME"
unset UNDO_CONFIG UNDO_DATA_DIR UNDO_LIB UNDO_SESSION

# ---------------------------------------------------------------- the tarball

# The layout a release has on GitHub: <base>/<tag>/<asset>.
base=$work/release
if out=$(sh packaging/dist.sh "$target" --bin "$bin" --lib "$lib" --out "$base/v$ver" 2>&1); then
    ok "dist.sh stages $target"
else
    no "dist.sh stages $target: $out"
    exit 1
fi
tgz=$base/v$ver/undo-$ver-$target.tar.gz
[[ -f $tgz ]] && ok "the tarball is named after the version and the target" ||
    no "the tarball is named after the version and the target"
[[ -f $tgz.sha256 ]] && ok "a checksum is written beside it" || no "a checksum is written beside it"

# `sh packaging/dist.sh <host>` with nothing else is what the release workflow
# runs, and a plain `cargo build --release` puts its output in target/release/,
# not target/<triple>/release/. The first release failed on exactly that. Only
# meaningful when the build really is there: tests/musl.sh builds into
# CARGO_TARGET_DIR, and points --bin/--lib at it.
if [ -x "$here/target/release/undo" ]; then
    if out=$(sh packaging/dist.sh "$target" --out "$work/plain" 2>&1); then
        ok 'dist.sh finds target/release when the target is this machine'
    else
        no "dist.sh without --bin/--lib failed: $out"
    fi
fi
if out=$(sh packaging/dist.sh "$target" --out "$work/missing" \
    --bin "$work/nope" --lib "$work/nope.so" 2>&1); then
    no 'dist.sh should refuse a --bin that is not there'
else
    ok 'dist.sh still refuses a path that does not exist'
fi

listing=$(tar tzf "$tgz")
for f in undo libundo.so install.sh shell/undo.bash completions/_undo README.md \
    docs/commands.md docs/capture.md; do
    [[ $listing == *"undo-$ver-$target/$f"* ]] && ok "it carries $f" || no "it carries $f"
done
[[ $listing != *"/target/"* ]] && ok "it carries no build tree" || no "it carries no build tree"
[[ $listing != *".png"* ]] && ok "it leaves the README images out" || no "it leaves the README images out"

# The README embeds the banner and the screenshots, which dist.sh does not
# ship: what matters is that the files they point at exist in the tree.
missing=
for img in $(grep -o 'src="docs/[^"]*"' README.md | cut -d'"' -f2); do
    [ -f "$img" ] || missing="$missing $img"
done
[ -z "$missing" ] && ok "every image the README embeds is there" ||
    no "missing image:$missing"

# ------------------------------------------------------------- installed it

prefix=$work/prefix
if out=$(UNDO_RELEASE_BASE="file://$base" sh ./install.sh --version "v$ver" \
    --prefix "$prefix" 2>&1); then
    ok "install.sh --version downloads and installs it"
else
    no "install.sh --version: $out"
    printf '%s\n' "$out"
    exit 1
fi
[[ -x $prefix/bin/undo ]] && ok "the binary lands in the prefix" || no "the binary lands in the prefix"
[[ -r $prefix/lib/undo/libundo.so ]] && ok "the shim lands next to it" || no "the shim lands next to it"
[[ -r $prefix/share/undo/undo.bash ]] && ok "the hooks come along" || no "the hooks come along"
[[ -r $prefix/share/bash-completion/completions/undo ]] && ok "so do the completions" ||
    no "so do the completions"
got=$("$prefix/bin/undo" --version 2>&1)
[[ $got == "undo $ver" ]] && ok "the installed binary runs ($got)" || no "the installed binary runs (got $got)"
[[ -f $prefix/share/undo/install-manifest ]] && ok "the manifest is written" || no "the manifest is written"
[[ -f $XDG_CONFIG_HOME/undo/undo.conf ]] && ok "the settings template is written once" ||
    no "the settings template is written once"
[[ ! -s $XDG_CONFIG_HOME/undo/install-manifest ]] || no "the settings file stays out of the manifest"

# The settings file outlives the program: uninstall takes back what install
# put there and nothing else.
if out=$("$prefix/bin/undo" uninstall -y 2>&1); then
    ok "undo uninstall removes the install"
else
    no "undo uninstall: $out"
fi
[[ ! -e $prefix/bin/undo ]] && ok "the binary is gone" || no "the binary is gone"
[[ ! -e $prefix/lib/undo/libundo.so ]] && ok "the shim is gone" || no "the shim is gone"
[[ -f $XDG_CONFIG_HOME/undo/undo.conf ]] && ok "the settings file is left alone" ||
    no "the settings file is left alone"

# ------------------------------------------------------- an unpacked tarball

tar xzf "$tgz" -C "$work"
if out=$(sh "$work/undo-$ver-$target/install.sh" --prefix "$work/unpacked" 2>&1); then
    ok "an unpacked tarball installs with no cargo"
else
    no "an unpacked tarball installs with no cargo: $out"
fi
[[ -x $work/unpacked/bin/undo ]] && ok "the unpacked install has the binary" ||
    no "the unpacked install has the binary"

# --------------------------------------------------------------- refusals

cp "$tgz.sha256" "$work/good.sha256"
printf '%s  %s\n' \
    "0000000000000000000000000000000000000000000000000000000000000000" \
    "undo-$ver-$target.tar.gz" >"$tgz.sha256"
out=$(UNDO_RELEASE_BASE="file://$base" sh ./install.sh --version "v$ver" \
    --prefix "$work/bad" 2>&1)
rc=$?
[[ $rc -ne 0 && $out == *"checksum mismatch"* ]] &&
    ok "a corrupted download is refused" || no "a corrupted download is refused (rc=$rc)"
[[ ! -e $work/bad/bin/undo ]] && ok "and nothing is installed from it" ||
    no "and nothing is installed from it"
cp "$work/good.sha256" "$tgz.sha256"

out=$(UNDO_RELEASE_BASE="file://$base" sh ./install.sh --version v9.9.9 \
    --prefix "$work/none" 2>&1)
rc=$?
[[ $rc -ne 0 && $out == *"could not download"* ]] &&
    ok "a tag that is not there says so" || no "a tag that is not there says so (rc=$rc)"

out=$(sh ./install.sh --version "v$ver" --bin "$bin" 2>&1)
rc=$?
[[ $rc -ne 0 && $out == *"do not pass --bin"* ]] &&
    ok "--version refuses a local binary" || no "--version refuses a local binary (rc=$rc)"

printf '\n%d ok, %d failed\n' "$ok" "$failed"
[[ $failed -eq 0 ]] || exit 1
