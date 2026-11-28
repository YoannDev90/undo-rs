# undo (Rust)

<p align="center">
  <img src="docs/assets/banner.png" width="100%" alt="undo: revert what the last command did to your filesystem">
</p>

<p align="center">
  <a href="https://github.com/YoannDev90/undo-rs/actions/workflows/ci.yml"><img
     src="https://github.com/YoannDev90/undo-rs/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/YoannDev90/undo-rs/releases"><img
     src="https://img.shields.io/github/v/release/YoannDev90/undo-rs?color=f0a05a&label=release" alt="Release"></a>
  <img src="https://img.shields.io/github/license/YoannDev90/undo-rs?color=f0a05a" alt="MIT">
  <img src="https://img.shields.io/badge/rust-1.85%2B-f0a05a?logo=rust&logoColor=0b0d10" alt="Rust 1.85 or newer">
  <img src="https://img.shields.io/badge/linux-x86__64%20%C2%B7%20aarch64%20%C2%B7%20musl-2b3036" alt="Linux x86_64, aarch64, musl">
</p>

Revert what the last shell command did to the filesystem.

A Rust implementation of [`edaywalid/undo`](https://github.com/edaywalid/undo):
the same idea, the same on-disk journal, the same shell hooks, rewritten as a
Rust workspace with one binary and one `cdylib` shim.

```console
$ touch x
$ rm x
$ undo
$ cat x          # back
```

<p align="center">
  <img src="docs/assets/shot-undo.png" width="100%" alt="undo run captures four changes; undo lists them and restores all four">
</p>

## Install

One line, on any distribution:

```sh
curl -fsSL https://raw.githubusercontent.com/YoannDev90/undo-rs/main/bootstrap.sh | sh
```

It works out which package manager this machine has (apt, dnf, yum, pacman,
zypper, apk, xbps), installs the few packages a release needs -- `libgcc` too
on Alpine, where the musl binary needs it -- resolves the latest release from
`releases/latest`, checks the checksum and installs into `~/.local`. No Rust,
no build, no sudo unless a package is missing.

From a checkout, or pinned to a tag:

```sh
./bootstrap.sh                                            # this tree
./bootstrap.sh --version v0.1.0                            # that release
./install.sh --version v0.1.0                              # just install.sh
cargo build --release && ./install.sh --prefix ~/.local    # a build you made
```

Then the hook for your shell, and a new terminal:

```sh
echo 'source ~/.local/share/undo/undo.bash' >> ~/.bashrc   # bash 5+
echo 'source ~/.local/share/undo/undo.zsh'  >> ~/.zshrc    # zsh
echo 'source ~/.local/share/undo/undo.fish' >> ~/.config/fish/config.fish
undo doctor
```

[install.md](docs/install.md) has the per-distribution package commands, the
tarball layout, installing a musl build on Alpine, what `install.sh` writes,
and `undo uninstall`.

## Use

| Command | What it does |
| --- | --- |
| `undo` | revert the last command that changed files |
| `undo undo 3` | the last three, newest first |
| `undo log --since 2h` | what changed this afternoon |
| `undo diff` | what the last command changed, with content |
| `undo checkpoint before-cleanup` / `undo restore before-cleanup` | name a state, then go back to it |
| `undo run -- make` | capture one command outside the hook |
| `undo mcp` | serve the store to an agent over MCP |

Every verb and flag is in [commands.md](docs/commands.md).

The journal is a readable log: one line per command, what it changed, how much
space the backups take, and whether the session can still be reverted (`[--]`)
or was already undone (`[-u]`).

<p align="center">
  <img src="docs/assets/shot-log.png" width="100%" alt="undo log: a moved file that can still be reverted, and an rm -rf src that was already undone">
</p>

## How it works

No daemon, no snapshotting, nothing runs between your commands.

1. **Hook.** A shell hook arms the shim around every command: `LD_PRELOAD`
   plus `UNDO_SESSION=<dir>`. `undo run` and `undo shell` do the same for one
   command, and for a shell you start from them.
2. **Journal.** The shim intercepts the destructive libc calls before they go
   through, saves the affected file into the session, and appends a line to
   the journal. A deletion is saved by **hardlink**, so `rm -rf` on gigabytes
   copies nothing.
3. **Replay.** `undo` reads the journal in reverse: relink deleted files, move
   renames back, swap truncated files with their backups, remove accidental
   creations, recreate directories with their modes.

The store layout, and the three crates it is written in:
[internals.md](docs/internals.md).

## What is captured

`LD_PRELOAD` puts a shim in front of the libc calls that destroy data --
`unlink`, `rename`, `truncate`, `write`, `fallocate`, `chmod`, `chown`,
`utimes`, `xattr` -- so each one can be undone. [capture.md](docs/capture.md)
has the full table, and the list of what gets past it: static binaries, Go
programs, `sudo`, and a mapping inherited from a parent process.

Linux only, glibc or musl, amd64 or arm64. This is a safety net, not a backup.

## Configuration

One file, `~/.config/undo/undo.conf`, in `key = value` lines, with a typo
reported as an error and a line number:

```text
keep      = 50                    # commands to keep, not files
max_store = 2G
ignore    = target:node_modules:build
```

`undo config` shows every key with the file and line it came from, and a
directory may carry a `.undo.conf` of its own that applies to the tree under
it. The keys, the precedence over the environment, and the keys a project
file may not set: [configuration.md](docs/configuration.md).

## Documentation

| File | What is in it |
| --- | --- |
| [commands.md](docs/commands.md) | every verb and flag |
| [configuration.md](docs/configuration.md) | settings, environment variables, project files |
| [capture.md](docs/capture.md) | what is captured, and what is not |
| [internals.md](docs/internals.md) | hook, journal, replay, store layout, crates |
| [design.md](docs/design.md) | why Rust, and where it differs from the original |
| [install.md](docs/install.md) | packages by distribution, tarballs, `install.sh`, uninstall, musl |
| [testing.md](docs/testing.md) | what each suite covers, and what CI runs |
| [performance.md](docs/performance.md) | what interception costs, measured |
| [mcp.md](docs/mcp.md) | the MCP server, its tools and resources |
| [extending.md](docs/extending.md) | what is left, and what was tried |

## Status

Working, and tested against real filesystem operations: every row of the
[capture table](docs/capture.md) has a case in the end-to-end suite, which is
run on glibc and inside Alpine on musl, and CI links and runs an arm64 build
under qemu. The journal and the session layout are the original's byte for
byte, so the Go implementation reads a store written here and the other way
round.

## Contributing

The build is `cargo build --release`; `make lint` and `make test` are what CI
runs. [CONTRIBUTING.md](CONTRIBUTING.md) has the setup, the suites, and the four
rules that are not style preferences -- the journal stays byte-compatible with
the C original, nothing in the shim allocates or panics, the three targets keep
building, and `docs/` carries the reference.

Bugs and capture gaps have an issue form. A security problem goes to
[SECURITY.md](SECURITY.md) instead, privately. What is missing on purpose is in
[extending.md](docs/extending.md).

## License

MIT. The journal format, the session layout and the shell hooks are adapted
from [`edaywalid/undo`](https://github.com/edaywalid/undo) (MIT), which this
project is a port of.
