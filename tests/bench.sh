#!/usr/bin/env bash
# Measures what the shim costs, per kind of change.
#
#   tests/bench.sh [iterations]        (default 500)
#   BENCH_DIR=/dev/shm tests/bench.sh  (run the loops on another filesystem)
#   BUILD_FILES=200 tests/bench.sh     (size of the build workload, default 60)
#
# Three loops, each run plainly and then with the shim armed exactly as the
# shell hook arms it:
#
#   create     write a file that did not exist      one journal line
#   overwrite  truncate a file that did exist       content backup + line
#   unlink     remove a file that did exist         hardlink backup + line
#   build      make -j over N one-line C files      every child, end to end
#
# The costs differ by an order of magnitude, which is the point: what costs
# is the backup, not the interception. Times are end to end, because that is
# what a user feels.
set -u

here=$(cd "$(dirname "$0")/.." && pwd)
# $0 is not always the path we were invoked by (a wrapper, a pty, `sh -c`);
# fall back to the working directory rather than to some other tree.
[ -f "$here/Cargo.toml" ] || here=$(pwd)
bin=${UNDO_BIN:-$here/target/release/undo}
lib=${UNDO_LIB:-$here/target/release/libundo.so}
n=${1:-500}
cc=${CC:-cc}

[[ -x $bin && -r $lib ]] || {
    echo "build first: cargo build --release" >&2
    echo "  expected $bin and $lib (UNDO_BIN/UNDO_LIB override them)" >&2
    exit 1
}
command -v python3 >/dev/null 2>&1 || { echo "needs python3 for the table" >&2; exit 1; }

# The binary is compiled in a normal directory: tmpfs is often noexec, and
# BENCH_DIR may well be tmpfs.
work=$(mktemp -d)
run=${BENCH_DIR:+$(mktemp -d "$BENCH_DIR/undo-bench.XXXXXX")}
run=${run:-$work}
if [ "$run" = "$work" ]; then
    trap 'rm -rf "$work"' EXIT
else
    trap 'rm -rf "$work" "$run"' EXIT
fi
[ -d "$run" ] || { echo "cannot use BENCH_DIR=$BENCH_DIR" >&2; exit 1; }
export UNDO_DATA_DIR=$run/store

cat >"$work/bench.c" <<'C'
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static double now(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + (double)ts.tv_nsec / 1e9;
}

/* prepare fills a directory with the files the other modes act on. */
static void prepare(long n, int bytes) {
    static char buf[1 << 20];
    memset(buf, 'x', bytes);
    for (long i = 0; i < n; i++) {
        char p[64];
        snprintf(p, sizeof p, "f%ld", i);
        int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        if (fd < 0) { perror("prepare"); exit(1); }
        if (write(fd, buf, bytes) != bytes) { perror("prepare write"); exit(1); }
        close(fd);
    }
}

int main(int argc, char **argv) {
    const char *mode = argv[1];
    long n = atol(argv[2]);
    int bytes = argc > 3 ? atoi(argv[3]) : 4096;
    char buf[4096];
    memset(buf, 'y', sizeof buf);

    if (strcmp(mode, "prepare") == 0) { prepare(n, bytes); return 0; }

    double t0 = now();
    for (long i = 0; i < n; i++) {
        char p[64];
        snprintf(p, sizeof p, "f%ld", i);
        if (strcmp(mode, "create") == 0) {
            int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644);
            if (fd < 0) { perror("open"); return 1; }
            if (write(fd, buf, sizeof buf) != (ssize_t)sizeof buf) { perror("write"); return 1; }
            close(fd);
        } else if (strcmp(mode, "overwrite") == 0) {
            int fd = open(p, O_WRONLY | O_TRUNC);
            if (fd < 0) { perror("open trunc"); return 1; }
            close(fd);
        } else if (strcmp(mode, "unlink") == 0) {
            if (unlink(p) != 0) { perror("unlink"); return 1; }
        } else {
            fprintf(stderr, "unknown mode %s\n", mode);
            return 2;
        }
    }
    printf("%.0f\n", (now() - t0) * 1e9 / (double)n);
    return 0;
}
C

"$cc" -O2 -o "$work/bench" "$work/bench.c" || exit 1

rows=$work/rows
: >"$rows"
for mode in create overwrite unlink; do
    plain=$run/plain-$mode
    armed=$run/armed-$mode
    mkdir -p "$plain" "$armed" || exit 1
    if [ "$mode" != create ]; then
        (cd "$plain" && "$work/bench" prepare "$n")
        (cd "$armed" && "$work/bench" prepare "$n")
    fi
    ns_plain=$(cd "$plain" && "$work/bench" "$mode" "$n")
    sess=$run/session-$mode
    mkdir -p "$sess/data"
    ns_armed=$(cd "$armed" && UNDO_SESSION=$sess LD_PRELOAD=$lib "$work/bench" "$mode" "$n")
    changes=$(grep -c . "$sess/journal" 2>/dev/null || echo 0)
    printf '%s %s %s %s\n' "$mode" "$ns_plain" "$ns_armed" "$changes" >>"$rows"
done

python3 - "$rows" "$n" <<'PY'
import sys
rows = [l.split() for l in open(sys.argv[1]) if l.strip()]
n = int(sys.argv[2])
print(f"{n} iterations per mode")
print(f"  {'mode':<10}{'plain':>10}{'armed':>10}{'delta':>10}  changes")
for mode, plain, armed, changes in rows:
    plain, armed, changes = float(plain), float(armed), int(changes)
    print(
        f"  {mode:<10}{plain / 1000:8.2f}u{armed / 1000:8.2f}u"
        f"{(armed - plain) / 1000:+8.2f}u  {changes}"
    )
print("\n  u = microseconds per iteration; changes = journal lines written")
PY

# ---------------------------------------------------------------- a real build
# The loops above measure one call. This one measures what a build feels like:
# make forks a compiler per file, every child inherits LD_PRELOAD, and the
# object files land in the tree. The compiler's temporaries are journalled
# too, which is the realistic figure; the journal count says how much of the
# cost is ours and how much is cc.
if command -v make >/dev/null 2>&1; then
    files=${BUILD_FILES:-60}
    for side in plain armed; do
        d=$run/build-$side
        mkdir -p "$d" || exit 1
        i=0
        while [ "$i" -lt "$files" ]; do
            printf 'int f%s(void) { return %s; }\n' "$i" "$i" >"$d/f$i.c"
            i=$((i + 1))
        done
        # make's built-in `%.o: %.c` rule does the compiling; naming the
        # objects is all the Makefile needs to do.
        printf 'OBJS = $(patsubst %%.c,%%.o,$(wildcard *.c))\nall: $(OBJS)\n' >"$d/Makefile"
    done
    t0=$(date +%s%N)
    (cd "$run/build-plain" && make -s -j4 >/dev/null 2>&1) || { echo "plain build failed" >&2; exit 1; }
    t1=$(date +%s%N)
    sess=$run/session-build
    mkdir -p "$sess/data"
    t2=$(date +%s%N)
    (cd "$run/build-armed" &&
        UNDO_SESSION=$sess LD_PRELOAD=$lib make -s -j4 >/dev/null 2>&1) ||
        { echo "armed build failed" >&2; exit 1; }
    t3=$(date +%s%N)
    objects=$(find "$run/build-plain" -name '*.o' | wc -l)
    lines=$(grep -c . "$sess/journal" 2>/dev/null || echo 0)
    python3 - "$((t1 - t0))" "$((t3 - t2))" "$objects" "$lines" <<'CALC'
import sys
plain, armed, objects, lines = (int(v) for v in sys.argv[1:5])
print(f"\n  make -j4 of {objects} one-line C files")
print(f"    plain   {plain / 1e6:8.1f} ms")
print(f"    armed   {armed / 1e6:8.1f} ms   ({armed / plain:.2f}x)")
if objects:
    print(
        f"    {lines} changes recorded,"
        f" {(armed - plain) / 1e6 / objects:+.2f} ms per object file"
    )
CALC
fi
