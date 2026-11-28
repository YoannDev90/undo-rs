# Configuration

One file, `~/.config/undo/undo.conf` (`$XDG_CONFIG_HOME` is honoured, and
`$UNDO_CONFIG` names a different path), so a dotfiles manager can carry the
whole setup:

```text
# ~/.config/undo/undo.conf
keep      = 50
max_store = 2G
data_dir  = ~/.cache/undo
ignore    = target:node_modules:build
```

It is `key = value` lines, `#` comments, sizes with a K/M/G suffix, `~` and
relative paths expanded (relative to the file's own directory), and `ignore`
may be repeated. A typo is an error with a line number instead of a silently
ignored line, which is what a shell variable could never give you.

```sh
undo config              # every setting, its value, and where it came from
undo config init         # write the commented template, never overwriting
undo config check        # parse the file, warn about paths that do not exist
undo config edit         # open it in $VISUAL or $EDITOR
undo config path         # where it is
```

| key | environment | default | meaning |
| --- | --- | --- | --- |
| `keep` | `UNDO_KEEP` | `30` | how many commands are kept, not files |
| `max_store` | `UNDO_MAX_STORE` | 1 GiB | total store budget, oldest pruned first |
| `max_bytes` | `UNDO_MAX_BYTES` | 256 MiB | largest file the shim will back up |
| `min_free` | `UNDO_MIN_FREE` | 2 GiB | stop recording below this much free space; `0` disables |
| `max_session` | `UNDO_MAX_SESSION` | half of `max_store` | how much one command may store; `0` disables |
| `data_dir` | `UNDO_DATA_DIR` | `~/.local/share/undo` | where sessions live |
| `ignore` | `UNDO_IGNORE` | empty | extra ignore patterns, `:` or `,` separated |
| `ignore_file` | `UNDO_IGNORE_FILE` | `~/.config/undo/ignore` | a plain list, used when `ignore` is empty |
| `default_ignore` | `UNDO_DEFAULT_IGNORE` | on | skip `node_modules`, `.git`, `target`, `.cache`, ... |
| `shim` | `UNDO_LIB` | searched for | which `libundo.so` to preload |
| `shell` | `UNDO_SHELL` | `$SHELL` | which shell `undo shell` starts |
| `capture_shell` | `UNDO_CAPTURE_SHELL` | off | re-exec the shell once with the shim loaded |

The environment still wins over the file, and it keeps the original's names,
because it is how the values reach a process that has to act inside
`open()`: the hooks read the file once with `undo config --sh` (fish uses
`--fish`) and export what it says, and `undo run`, `undo shell` and the MCP
server do the same for the commands they spawn. So `UNDO_DATA_DIR=/tmp/x
undo list` still works for a one-off, and the normal path never exports
anything by hand. `UNDO_SESSION` is not in this list on purpose: it is
runtime state, set per command by the hook, not configuration.

`capture_shell = on` restarts the shell once with the shim already in
`LD_PRELOAD`, which is what makes the shell's *own* work captured —
`echo x > file`, a builtin, a redirection the shell does without a child
process. The cost is one shell restart at startup; `undo shell` is the same
thing for a single shell, without touching your rc. The bash hook only
re-execs when it is sourced from `.bashrc`, since a re-exec'd interactive
bash reads `.bashrc` again but would not read any other file it might have
been sourced from.

## A file per project

A directory may carry a `.undo.conf` of its own, which applies to the tree
under it. `undo` looks for one from the working directory upward, and the
nearest one wins; a monorepo can therefore leave one project's build output
alone without moving the settings of the others:

```text
# ~/src/bigrepo/.undo.conf
ignore = corpus:snapshots
```

Such a file may set only `ignore`, `ignore_file` and `default_ignore`. The
rest is refused with a line number, and that is a security decision rather
than a taste one: a project file arrives with a clone, and `shim` would let a
repository point `LD_PRELOAD` at a library it ships, `data_dir` would let it
move or fill the store, and the size limits would let it stop keeping
anything -- silently, because a skipped file looks exactly like a file that
never changed. What a repository may say is what to leave alone.

`undo config` shows the project files it applied and attributes each key to
the file and line that set it. The shell hooks reread the ignore list after a
`cd` (`undo config --sh --ignore`, or `--fish --ignore`), so walking into a
project applies its file to the commands run there, and walking out of it
stops. A settings edit while you stay in the same directory takes effect at
the next `cd` or the next shell. `UNDO_NO_PROJECT=1` turns the search off,
which is what the test suite does so that a `.undo.conf` above `/tmp` cannot
change what it is testing.

How the hooks pick these up is in [internals.md](internals.md);
the commands that inspect them are in [commands.md](commands.md).
