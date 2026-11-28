#!/usr/bin/env bash
# Runs the suite under musl, in Alpine. Needs docker.
#
#   tests/musl.sh            # build, check the shim, e2e, release path
#   tests/musl.sh --dist     # also stage the musl release tarball into dist/
#
# It builds inside the container because a musl shim has to be built on musl:
# the cross case needs a musl toolchain and `-C linker=musl-gcc`, and the
# default `cc` on a glibc host quietly produces a glibc-linked .so.
#
# UNDO_DOCKER_ARGS adds flags to `docker run`. CI needs none; a sandbox whose
# containers have no DNS does (`UNDO_DOCKER_ARGS=--network\ host`).
#
# RUSTFLAGS is the other half of the reason this script exists. rustc *drops*
# the `cdylib` crate type for a statically linked musl target with nothing but
# a warning, so a build that forgets it succeeds and installs a shim-less
# tree. The check below is what makes that failure loud.
set -eu

here=$(cd "$(dirname "$0")/.." && pwd)
stage=
case ${1-} in
--dist) stage=dist ;;
-v | --verbose) set -x ;;
"") ;;
*)
    printf 'usage: %s [--dist]\n' "$0" >&2
    exit 2
    ;;
esac

command -v docker >/dev/null 2>&1 ||
    {
        printf 'musl.sh: docker is needed to run the suite under musl\n' >&2
        exit 2
    }

if [ "$stage" = dist ]; then
    out=$here/dist
    mkdir -p "$out"
    tmpout=
else
    tmpout=$(mktemp -d)
    out=$tmpout
fi
bare=$(mktemp -d)
trap 'rm -rf "$bare" ${tmpout:+"$tmpout"}' EXIT

docker run --rm ${UNDO_DOCKER_ARGS:-} -v "$here":/src -v "$out":/out -w /src \
    -e CARGO_TARGET_DIR=/tmp/target \
    -e RUSTFLAGS="-C target-feature=-crt-static" \
    rust:alpine sh -c '
    set -eu
    apk add --no-cache bash python3 coreutils findutils grep sed \
        util-linux-misc binutils curl >/dev/null
    cargo build --release --locked
    readelf -d /tmp/target/release/libundo.so | grep -q libc.musl- || {
        echo "libundo.so is not a musl dynamic object:" >&2
        readelf -d /tmp/target/release/libundo.so >&2
        exit 1
    }
    /tmp/target/release/undo --version
    UNDO_BIN=/tmp/target/release/undo UNDO_LIB=/tmp/target/release/libundo.so \
        bash tests/e2e.sh
    UNDO_BIN=/tmp/target/release/undo UNDO_LIB=/tmp/target/release/libundo.so \
        bash tests/release.sh
    sh packaging/dist.sh x86_64-unknown-linux-musl \
        --out /out \
        --bin /tmp/target/release/undo \
        --lib /tmp/target/release/libundo.so
'

# The tarball, on a bare Alpine: no bash, no coreutils, no rust. The one
# package it says it needs in the README -- libgcc, for the unwinder a
# dynamic musl build links against -- is the only thing installed here, and
# then a capture has to work for real.
tar xzf "$out"/undo-*-musl.tar.gz -C "$bare"
docker run --rm ${UNDO_DOCKER_ARGS:-} -v "$bare":/out:ro alpine:3.24 sh -c '
    set -eu
    dir=$(ls -d /out/undo-*-musl)
    apk add --no-cache libgcc >/dev/null
    "$dir/undo" --version
    mkdir -p /c && cd /c && printf old > f
    UNDO_LIB="$dir/libundo.so" UNDO_DATA_DIR=/s \
        "$dir/undo" run -- sh -c "printf new > f" >/dev/null
    UNDO_LIB="$dir/libundo.so" UNDO_DATA_DIR=/s "$dir/undo" -y >/dev/null
    [ "$(cat f)" = old ] && echo "bare Alpine: the shim captures and undoes"
'
