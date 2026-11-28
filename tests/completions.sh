#!/usr/bin/env bash
# Checks the three completions, each in its own shell.
#
#   tests/completions.sh
#
# bash, zsh and fish are all required: install them (`apt install zsh fish`)
# or the script stops with exit 2 rather than passing quietly. A completion
# that parses is not a completion that completes, so each shell is asked what
# it would offer for a line, not only whether the file loads.
set -u

here=$(cd "$(dirname "$0")/.." && pwd)
[ -f "$here/Cargo.toml" ] || here=$(pwd)
ok=0
failed=0

ok() {
    printf 'ok   %s\n' "$1"
    ok=$((ok + 1))
}
no() {
    printf 'FAIL %s\n' "$1"
    failed=$((failed + 1))
}
have() { command -v "$1" >/dev/null 2>&1; }

for shell in bash zsh fish; do
    have "$shell" || {
        printf 'missing %s: apt install zsh fish\n' "$shell" >&2
        exit 2
    }
done

# A fake CLI, so the completions that ask the store for ids have something to
# read. It answers the two commands the completions call.
fake=$(mktemp -d)
trap 'rm -rf "$fake"' EXIT
cat >"$fake/undo" <<'SH'
#!/bin/sh
case $1 in
list)
    echo "1795859567826922  Nov 28 09:52  rm a.txt"
    echo "1795859567826923  Nov 28 09:53  1 change"
    ;;
checkpoints) echo "before-migration" ;;
esac
SH
chmod +x "$fake/undo"

# ------------------------------------------------------------------ bash
if bash -n "$here/completions/undo.bash" 2>/dev/null; then
    ok "bash: the completion parses"
else
    no "bash: the completion parses"
fi
reply=$(PATH=$fake:$PATH bash -c '
    source "$1/completions/undo.bash"
    COMP_WORDS=(undo res); COMP_CWORD=1; _undo; printf "%s" "${COMPREPLY[@]}"
' _ "$here")
[[ $reply == restore ]] && ok "bash: undo res -> $reply" || no "bash: undo res (got $reply)"
reply=$(PATH=$fake:$PATH bash -c '
    source "$1/completions/undo.bash"
    COMP_WORDS=(undo restore ""); COMP_CWORD=2; _undo; printf "%s " "${COMPREPLY[@]}"
' _ "$here")
[[ $reply == *before-migration* ]] && ok "bash: restore offers a checkpoint name" ||
    no "bash: restore offers a checkpoint name (got $reply)"
reply=$(PATH=$fake:$PATH bash -c '
    source "$1/completions/undo.bash"
    COMP_WORDS=(undo show ""); COMP_CWORD=2; _undo; printf "%s " "${COMPREPLY[@]}"
' _ "$here")
[[ $reply == *1795859567826922* ]] && ok "bash: show offers a session id" ||
    no "bash: show offers a session id (got $reply)"
reply=$(PATH=$fake:$PATH bash -c '
    source "$1/completions/undo.bash"
    COMP_WORDS=(undo config ""); COMP_CWORD=2; _undo; printf "%s " "${COMPREPLY[@]}"
' _ "$here")
[[ $reply == *init* && $reply == *--sh* ]] && ok "bash: config offers its actions and --sh" ||
    no "bash: config offers its actions and --sh (got $reply)"

# ------------------------------------------------------------------- zsh
if zsh -n "$here/completions/_undo" 2>/dev/null; then
    ok "zsh: the completion parses"
else
    no "zsh: the completion parses"
fi
# The completion engine needs a terminal; drive _undo directly with the state
# _arguments would have set, which is where the dispatch lives.
zsh_reply=$(PATH=$fake:$PATH zsh -f -c '
    fpath=($1/completions $fpath)
    typeset -ga captured
    captured=()
    _describe() { local -a vals=(${(P)4}); captured+=($vals) }
    compadd() { captured+=($@) }
    _arguments() { captured+=($@) }
    source $1/completions/_undo
    state=sub; words=(undo ""); CURRENT=2; captured=()
    _undo
    print -r -- "sub:${(j:,:)captured}"
    state=args; words=(undo restore ""); CURRENT=3; captured=()
    _undo
    print -r -- "restore:${(j:,:)captured}"
    state=args; words=(undo show ""); CURRENT=3; captured=()
    _undo
    print -r -- "show:${(j:,:)captured}"
    state=args; words=(undo checkpoint ""); CURRENT=3; captured=()
    _undo
    print -r -- "flags:${(j:,:)captured}"
' _ "$here" 2>&1)
[[ $zsh_reply == *"sub:"*restore* && $zsh_reply == *uninstall* ]] &&
    ok "zsh: the subcommands are offered" || no "zsh: the subcommands are offered ($zsh_reply)"
[[ $zsh_reply == *"restore:"*before-migration* ]] && ok "zsh: restore offers a checkpoint name" ||
    no "zsh: restore offers a checkpoint name ($zsh_reply)"
[[ $zsh_reply == *"show:"*1795859567826922* ]] && ok "zsh: show offers a session id" ||
    no "zsh: show offers a session id ($zsh_reply)"
[[ $zsh_reply == *"flags:"*--ttl* ]] && ok "zsh: checkpoint offers its ttl" ||
    no "zsh: checkpoint offers its ttl ($zsh_reply)"
[[ $zsh_reply != *"flags:"*--auto* ]] && ok "zsh: and not another verb's flag" ||
    no "zsh: and not another verb's flag ($zsh_reply)"

# ------------------------------------------------------------------ fish
if fish --no-execute "$here/completions/undo.fish" 2>/dev/null; then
    ok "fish: the completion parses"
else
    no "fish: the completion parses"
fi
reply=$(PATH=$fake:$PATH fish -c "source $here/completions/undo.fish; complete -C 'undo config '" 2>&1)
[[ $reply == *init* ]] && ok "fish: config offers its actions" ||
    no "fish: config offers its actions (got $reply)"
reply=$(PATH=$fake:$PATH fish -c "source $here/completions/undo.fish; complete -C 'undo res'" 2>&1)
[[ $reply == restore* ]] && ok "fish: undo res -> ${reply%%[[:space:]]*}" || no "fish: undo res (got $reply)"
reply=$(PATH=$fake:$PATH fish -c "source $here/completions/undo.fish; complete -C 'undo restore '" 2>&1)
[[ $reply == before-migration* ]] && ok "fish: restore offers a checkpoint name" ||
    no "fish: restore offers a checkpoint name (got $reply)"
reply=$(PATH=$fake:$PATH fish -c "source $here/completions/undo.fish; complete -C 'undo checkpoint --t'" 2>&1)
[[ $reply == --ttl* && $reply != *--auto* ]] && ok "fish: checkpoint offers only its own flags" ||
    no "fish: checkpoint offers only its own flags (got $reply)"

printf '\n%d ok, %d failed\n' "$ok" "$failed"
[[ $failed -eq 0 ]] || exit 1
