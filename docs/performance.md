# What it costs

Interception is cheap; the backup is the cost, and it costs exactly what a
backup costs. On this container's filesystem the numbers are:

`tests/bench.sh` runs three loops plainly and then with the shim armed the
way the hook arms it. On this container's overlayfs, 400 iterations each:

| mode      | plain   | armed   | delta    | journal lines |
|-----------|---------|---------|----------|---------------|
| create    | 46.4 µs | 54.2 µs | +7.8 µs  | 400           |
| overwrite | 20.7 µs | 206.8 µs| +186.1 µs| 400           |
| unlink    | 18.4 µs | 63.3 µs | +44.9 µs | 400           |

Intercepting a call costs a handful of instructions -- the write hooks ask a
per-thread cache whether the descriptor is already known, and `open` puts it
there -- so creating a file costs little more than the one appended journal
line. What costs is the backup, and it costs
exactly what a backup costs: an overwrite copies the old content into the
store (open twice, read, write, hash, `fchmod`/`futimens`/`fchown`, xattrs,
rename, link) and a removal is a hardlink. Around twenty syscalls either
way, which is ~190 µs on an overlay and a few µs on ext4 — per *change*,
not per byte: 4 KiB and 512 KiB cost the same order of magnitude, because
the file is copied once in 64 KiB reads.

A real build says the same thing from the outside. `make -j4` over 200
one-line C files, twice each way: 996 ms plain, 1057 and 1077 ms armed, so
+6 to +8% for 600 recorded changes. The compiler costs ~5 ms per file and
the shim adds ~0.35 ms, which is a rounding error next to `cc` — and on a
filesystem with reflinks it is closer to nothing, since the backup is a
clone rather than a copy. What that leaves unmeasured is the build where a
single file is large (a 2 MiB object rebuilt per edit copies 2 MiB per
edit), which is where compression or a wider use of reflinks would pay.

Two ways to cut that were considered and dropped. Caching the working
directory to save the `getcwd` on relative paths is a per-thread cache of
process-wide state: one thread in `chdir`, or a `chdir` performed by a raw
syscall inside a library, and every later path in the session is wrong, in
a tool whose whole job is to name paths correctly. Batching the budget
file's `flock`+`pread`+`pwrite` would weaken the byte cap that stops a
runaway `cp` from filling the disk, which is the one thing the shim must
not get wrong.

The numbers move with the filesystem: an overlay pays ~190 us for a copy that
ext4 does in a few us. Nothing here is a constant of the shim.
