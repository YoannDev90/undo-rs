# How it works

No daemon, no snapshotting, nothing runs between your commands.

1. **Hook.** A shell hook (bash, zsh, fish) arms the shim around every
   command: `LD_PRELOAD=libundo.so` plus `UNDO_SESSION=<dir>`. `undo shell`
   arms one for you: it starts bash, zsh or fish from a throwaway rc file
   that sources yours first and then the hook, so every command in that
   shell is captured without editing `~/.bashrc`. It needs a terminal, and
   it cannot retrofit a shell that is already running — that is the
   [kernel capture issue](https://github.com/YoannDev90/undo-rs/issues/2);
   `undo run -- <cmd>` remains the way to capture a single command. The hook
   takes its settings from [`undo.conf`](configuration.md), not from exported
   variables.
2. **Journal.** While armed, the shim intercepts the destructive libc calls
   in the [capture table](capture.md). Before each one goes through it saves the affected
   file into the session and appends a line to the journal. A deletion is
   saved by **hardlink**, so `rm -rf` on gigabytes copies nothing.
3. **Replay.** `undo` reads the journal and walks it in reverse: relink
   deleted files, move renames back, swap truncated files with their
   backups, remove accidental creations, recreate directories with their
   modes.

```
$UNDO_DATA_DIR/sessions/           (mode 0700)
└── 1795813414560827/
    ├── cmd        sh -c rm a.txt
    ├── journal    one line per change, replayed in reverse
    ├── data/      1599-1  = a.txt  (hardlink)
    ├── pid        owning process
    ├── done       written when the command finished
    ├── undone     RFC3339 time of the last undo
    ├── pinned     marker: `undo gc` leaves this session alone
    ├── degraded   why recording stopped, if it did
    ├── progress   how far an interrupted undo got (see crash safety)
    └── budget     bytes stored so far, shared by the whole session

$UNDO_DATA_DIR/index              cache behind `undo list` and `undo log`
$UNDO_DATA_DIR/checkpoints/        (mode 0700)
└── before-cleanup                 session id named by `undo checkpoint`
```

The journal and the session layout are the original's format, byte for byte:
`undo list`, `undo show` and `undo` from the Go implementation read a store
written by this one and the other way round. Only `budget` differs (see
[design.md](design.md)), and `checkpoints/`, `progress` and `index` are ours: the Go CLI does
not look at them, and deleting `index` costs one slower listing.

A full undo or redo that is interrupted resumes where it stopped: the next
run picks up at the change after the one that was in flight, and `gc` leaves
half-replayed sessions alone. `undo list` and `undo log` are served from a
small index at the store root, so a store with hundreds of sessions stays a
directory scan instead of a journal parse per session. Backups copy a file
extent by extent, so a sparse file comes back sparse, and a directory
recreated by undo gets its POSIX ACLs back. Copies are content-addressed, so
the same bytes are stored once however many sessions saved them, and the
size accounting counts a shared inode once — `undo list`, `undo log` and
the `gc` cap all report what the store really occupies, blobs included.

## Crates

| Path | What it is |
| --- | --- |
| `crates/undo-core` | journal parse/encode, session directories, replay engine, limits |
| `crates/undo-cli` | the `undo` binary: subcommands, prompts, unified diff, MCP server |
| `crates/undo-shim` | `libundo.so`: the interposers, backups, ignore rules, budgets |

Three crates and one artifact of each: `cargo build --release` produces
`target/release/undo` and `target/release/libundo.so`, and the second is the
library `undo` names in `LD_PRELOAD` for the commands it wraps. Nothing there
depends on anything but `libc`, except `serde_json` in the CLI, which is the
MCP transport.

The rules the shim runs under -- no allocation, no panic, no call to a symbol
it interposes -- are at the top of `crates/undo-shim/src/lib.rs`, and
[design.md](design.md) explains what the journal ops are for.
