# undo.bash - completion for undo. Source it from ~/.bashrc, or let install.sh
# put it in share/bash-completion/completions/undo where bash finds it.

_undo_sessions() {
    command -v undo >/dev/null 2>&1 || return 0
    undo list 2>/dev/null | awk 'NF { print $1 }'
}

_undo_checkpoints() {
    command -v undo >/dev/null 2>&1 || return 0
    undo checkpoints 2>/dev/null | awk 'NF && $1 != "no" { print $1 }'
}

_undo() {
    local cur prev
    COMPREPLY=()
    cur=${COMP_WORDS[COMP_CWORD]}
    prev=${COMP_WORDS[COMP_CWORD-1]}
    local subs="undo redo list log show diff apply run shell gc purge pin unpin
        checkpoint checkpoints uncheckpoint restore config doctor mcp uninstall"
    local flags="-n --dry-run -y --yes --json --force -h --help -V --version"

    if [[ $COMP_CWORD -eq 1 ]]; then
        COMPREPLY=($(compgen -W "$subs $flags" -- "$cur"))
        return 0
    fi

    case $prev in
    --since | --ttl | --limit) return 0 ;;
    # `undo run` and `undo shell` take a command line, not our arguments
    run | shell) return 0 ;;
    esac

    case ${COMP_WORDS[1]} in
    log) COMPREPLY=($(compgen -W "--since --limit --json" -- "$cur")) ;;
    gc) COMPREPLY=($(compgen -W "--auto --json" -- "$cur")) ;;
    checkpoint) COMPREPLY=($(compgen -W "--ttl" -- "$cur")) ;;
    uninstall) COMPREPLY=($(compgen -W "--purge $flags" -- "$cur")) ;;
    config)
        if [[ $COMP_CWORD -eq 2 ]]; then
            COMPREPLY=($(compgen -W "path init check edit --sh --fish --ignore" -- "$cur"))
        else
            COMPREPLY=($(compgen -W "--sh --fish --ignore --force --quiet" -- "$cur"))
        fi
        ;;
    restore | uncheckpoint) COMPREPLY=($(compgen -W "$(_undo_checkpoints)" -- "$cur")) ;;
    show | diff | apply | redo | pin | unpin | undo)
        COMPREPLY=($(compgen -W "$(_undo_sessions) $flags" -- "$cur"))
        ;;
    list | doctor | purge | mcp | checkpoints)
        COMPREPLY=($(compgen -W "$flags" -- "$cur"))
        ;;
    esac
}

complete -F _undo undo
