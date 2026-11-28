# Commands

`undo --help` prints the same list. Every verb that reads or reverts a session
takes the flags at the bottom.

| Command | What it does |
| --- | --- |
| `undo` | revert the most recent command that changed files |
| `undo -i` | pick a session and entries interactively |
| `undo undo <N>` | revert the last N commands, newest first |
| `undo apply <id>` | revert a specific session |
| `undo redo [id]` | re-apply a session that was undone |
| `undo list` | recent sessions, newest first |
| `undo log [--since 1h] [--limit N]` | recent commands, oldest first |
| `undo show [id]` | what a session changed |
| `undo diff [id]` | the same, with unified content diffs |
| `undo checkpoint <name> [id]` | name the state before a session |
| `undo checkpoints` | list named checkpoints |
| `undo restore <name>` | go back to a checkpoint |
| `undo uncheckpoint <name>` | forget a checkpoint |
| `undo pin [id]` / `undo unpin [id]` | keep a session out of `undo gc`, or release it |
| `undo gc` | prune old, empty and oversized sessions |
| `undo purge` | delete all stored sessions and backups |
| `undo run [--] <cmd...>` | run one command with the shim armed |
| `undo shell [args...]` | a bash/zsh/fish whose commands are captured |
| `undo config [path\|init\|check\|edit]` | the settings file, its keys and where each came from |
| `undo doctor` | check the install and run a live self-test |
| `undo uninstall [--purge]` | remove what `install.sh` installed, and with `--purge` the store |
| `undo mcp` | serve MCP tools on stdin/stdout, for agents |

Flags:

| Flag | Meaning |
| --- | --- |
| `-n`, `--dry-run` | show what would happen without doing it |
| `-y`, `--yes` | skip the confirmation prompt |
| `--force` | overwrite files that changed after the session |
| `--json` | machine-readable output |
| `-i`, `--interactive` | choose what to revert from a list |
| `-V`, `--version` | print the version |

`--json` works for `run`, `list`, `log`, `show`, `diff`, `checkpoints`,
`config`, `gc` and `doctor`, so a script never has to parse a table.

## Reverting more than one command

```console
$ undo undo 3                 # the last three commands, newest first
$ undo log --since 2h         # what changed this afternoon
$ undo checkpoint before-cleanup   # name the state before the last command
$ undo restore before-cleanup      # go back to it, undoing newer commands too
```

An undo or a redo that is interrupted resumes where it stopped: the next run
picks up at the change after the one that was in flight.

## `undo run` and `undo shell`

`undo run -- <cmd...>` arms the shim for one command and nothing else, which is
how you capture something that does not live in the hooked shell. Exit code and
output are the command's own.

`undo shell` starts bash, zsh or fish from a throwaway rc file that sources
yours first and then the hook, so every command in that shell is captured
without editing `~/.bashrc`. It needs a terminal, and it cannot retrofit a
shell that is already running -- that is the
[kernel capture issue](https://github.com/YoannDev90/undo-rs/issues/2).
