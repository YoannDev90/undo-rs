#!/bin/sh
# Differential test: run one command under the C shim and under the Rust
# shim, and require the two journals to be identical once paths and the
# random parts of a backup name are normalised.
#
# This is the test that keeps the port honest. It found the one real
# divergence in the rewrite: mkdir used to be journaled as `create`, which
# undoes with unlink instead of rmdir.
#
# Needs gcc and the C shim from the original project. It looks for it in
# $UNDO_C_SHIM, then in a sibling checkout of the Go project (where this port
# started), and skips cleanly when it finds neither. CI passes $UNDO_C_SHIM,
# because a skip that nobody reads is a test that never runs.

set -u

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
repo=$(cd "$root/.." && pwd)
cshim=$root/target/debug/libundo_c.so
rustshim=${UNDO_LIB:-$root/target/debug/libundo.so}
work=${TMPDIR:-/tmp}/undo-differential

csrc=${UNDO_C_SHIM:-}
if [ -z "$csrc" ]; then
    for f in "$repo/shim/undo_shim.c" "$repo/undo_shim.c"; do
        [ -f "$f" ] && csrc=$f && break
    done
fi

command -v gcc >/dev/null 2>&1 || { echo "skip: gcc not found"; exit 0; }
[ -n "$csrc" ] || { echo "skip: no C shim to compare against"; exit 0; }
[ -f "$rustshim" ] || { echo "run 'cargo build' first"; exit 1; }

rm -rf "$work"
mkdir -p "$work"
gcc -shared -fPIC -O2 -o "$cshim" "$csrc" -ldl || exit 1

pass=0
fail=0

norm() {
    sed -E \
        -e "s#$work/(a|b)/#$work/W/#g" \
        -e "s#$work/s(a|b)/s1/data/[0-9]+-[0-9]+#$work/S/data/B#g" \
        -e "s#/sed[A-Za-z0-9]{6}#/sedXXXXXX#g" \
        -e "s#\.tmp\.[A-Za-z0-9]+#.tmp.XXXXXX#g" \
        "$1"
}

case_run() {
    name=$1 setup=$2 cmd=$3
    for side in a b; do
        rm -rf "$work/$side" "$work/s$side"
        mkdir -p "$work/$side"
        ( cd "$work/$side" && eval "$setup" )
    done
    for side in a b; do
        lib=$cshim
        [ "$side" = b ] && lib=$rustshim
        ( cd "$work/$side" \
            && UNDO_DATA_DIR="$work/s$side" UNDO_SESSION="$work/s$side/s1" \
            sh -c "mkdir -p \$UNDO_SESSION/data; LD_PRELOAD=$lib sh -c '$cmd'" ) 2>/dev/null
    done
    : >"$work/ja"
    : >"$work/jb"
    [ -f "$work/sa/s1/journal" ] && norm "$work/sa/s1/journal" >"$work/ja"
    [ -f "$work/sb/s1/journal" ] && norm "$work/sb/s1/journal" >"$work/jb"
    if cmp -s "$work/ja" "$work/jb"; then
        pass=$((pass + 1))
        printf 'same  %s\n' "$name"
    else
        fail=$((fail + 1))
        printf 'DIFF  %s\n--- C shim:\n' "$name"
        cat "$work/ja"
        printf -- '--- Rust shim:\n'
        cat "$work/jb"
    fi
}

case_run "rm file"          'printf "hello\n" > f.txt'              'rm f.txt'
case_run "truncate"         'printf "hello\n" > f.txt'              'printf "new\n" > f.txt'
case_run "append"           'printf "one\n" > f.txt'                'printf "two\n" >> f.txt'
case_run "mv over"          'echo A > a.txt; echo B > b.txt'        'mv a.txt b.txt'
case_run "mv"               'echo A > a.txt'                        'mv a.txt b.txt'
case_run "mkdir -p"         'true'                                  'mkdir -p d/e/f'
case_run "chmod"            'echo x > f.txt'                        'chmod 600 f.txt'
case_run "chmod -R"         'mkdir -p d; echo x > d/f'              'chmod -R 700 d'
case_run "symlink create"   'echo t > t.txt'                        'ln -s t.txt l'
case_run "symlink rm"       'echo t > t.txt; ln -s t.txt l'         'rm l'
case_run "hardlink"         'echo x > f.txt'                        'ln f.txt hard'
case_run "rm -rf tree"      'mkdir -p tree/x; echo 1 > tree/x/a'    'rm -rf tree'
case_run "rm symlink tree"  'mkdir -p d; echo t > d/t; ln -s t d/l' 'rm -rf d'
case_run "truncate -s 0"    'printf "hello\n" > f.txt'              'truncate -s 0 f.txt'
case_run "sed -i"           'printf "one\ntwo\n" > f.txt'           'sed -i s/one/ONE/ f.txt'
case_run "cp over"          'echo A > a.txt; echo B > b.txt'        'cp a.txt b.txt'

echo
echo "$pass same, $fail different"
[ "$fail" -eq 0 ]
