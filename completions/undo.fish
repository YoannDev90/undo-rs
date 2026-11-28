# fish completion for undo: install.sh puts it in share/fish/vendor_completions.d.

complete -c undo -f

set -l undo_subcommands undo redo list log show diff apply run shell gc purge pin unpin checkpoint checkpoints uncheckpoint restore config doctor mcp uninstall

complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a undo -d 'revert the most recent command'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a redo -d 're-apply an undone session'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a list -d 'list recent sessions'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a log -d 'list recent commands'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a show -d 'show what a session changed'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a diff -d 'show a session with content diffs'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a apply -d 'revert a specific session'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a run -d 'run one command with the shim armed'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a shell -d 'a capture-armed shell'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a gc -d 'prune old sessions'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a purge -d 'delete all stored sessions'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a pin -d 'keep a session out of gc'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a unpin -d 'release it again'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a checkpoint -d 'name the state before a session'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a checkpoints -d 'list named checkpoints'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a uncheckpoint -d 'forget a checkpoint'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a restore -d 'go back to a checkpoint'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a config -d 'show the settings file'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a doctor -d 'check the install'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a mcp -d 'serve MCP tools'
complete -c undo -n "not __fish_seen_subcommand_from $undo_subcommands" -a uninstall -d 'remove the installed files'

complete -c undo -n "__fish_seen_subcommand_from show diff apply redo pin unpin undo" -a "(undo list 2>/dev/null | awk 'NF { print \$1 }')"
complete -c undo -n "__fish_seen_subcommand_from restore uncheckpoint" -a "(undo checkpoints 2>/dev/null | awk 'NF && \$1 != \"no\" { print \$1 }')"

complete -c undo -l dry-run -s n -d 'show what would happen without doing it'
complete -c undo -l yes -s y -d 'skip the confirmation prompt'
complete -c undo -l force -d 'overwrite files that changed after the session'
complete -c undo -l json -d 'machine-readable output'
complete -c undo -n "__fish_seen_subcommand_from log" -l since -d 'only commands newer than this' -x -a '30m 2h 7d'
complete -c undo -n "__fish_seen_subcommand_from log" -l limit -d 'how many lines' -x
complete -c undo -n "__fish_seen_subcommand_from checkpoint" -l ttl -d 'expire after this long' -x -a '30m 2h 7d 30d'
complete -c undo -n "__fish_seen_subcommand_from gc" -l auto -d 'quiet, for the shell hook'
complete -c undo -n "__fish_seen_subcommand_from uninstall" -l purge -d 'also delete every stored session'
complete -c undo -n "__fish_seen_subcommand_from config" -a "path init check edit" -d 'config action'
complete -c undo -n "__fish_seen_subcommand_from config" -l sh -d 'print export lines'
complete -c undo -n "__fish_seen_subcommand_from config" -l fish -d 'print set -gx lines'
complete -c undo -n "__fish_seen_subcommand_from config" -l ignore -d 'print the ignore list alone'
complete -c undo -n "__fish_seen_subcommand_from config" -l force -d 'overwrite an existing file'
complete -c undo -n "__fish_seen_subcommand_from config" -l quiet -d 'say nothing'
complete -c undo -l help -s h -d 'print usage'
complete -c undo -l version -s V -d 'print version'
