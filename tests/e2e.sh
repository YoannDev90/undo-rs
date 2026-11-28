#!/usr/bin/env bash
# End-to-end tests. Arms the shim exactly as the shell hooks do (LD_PRELOAD +
# UNDO_SESSION) and checks that real filesystem operations come back.
set -u

here=$(cd "$(dirname "$0")/.." && pwd)
bin=${UNDO_BIN:-$here/target/debug/undo}
lib=${UNDO_LIB:-$here/target/debug/libundo.so}

for f in "$bin" "$lib"; do
    [[ -x $f ]] || { echo "build first: cargo build ($f missing)" >&2; exit 1; }
done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export UNDO_DATA_DIR=$work/store
export UNDO_LIB=$lib
# a path that does not exist, and a config dir of our own, so a real
# ~/.config/undo/undo.conf (or a CI runner that exports XDG_CONFIG_HOME)
# cannot change what the suite is testing
export UNDO_CONFIG=$work/no-such-file.conf
export XDG_CONFIG_HOME=$work/xdg-config
# a .undo.conf above the temp tree would change what is recorded; the tests
# that are about project files turn discovery back on for themselves
export UNDO_NO_PROJECT=1

fails=0
ok() { printf 'ok   %s\n' "$1"; }
no() { printf 'FAIL %s\n' "$1"; fails=$((fails + 1)); }

# run <dir> <shell command>  -- arm the shim for one command
run() {
    ( cd "$1" && "$bin" run -- sh -c "$2" ) 2>/dev/null
}

undo() { ( cd "$1" && "$bin" -y ) >/dev/null 2>&1; }
redo() { ( cd "$1" && "$bin" redo -y ) >/dev/null 2>&1; }

fresh() {
    rm -rf "$work/case"
    mkdir -p "$work/case"
    echo "$work/case"
}

echo "== delete =="
c=$(fresh)
printf 'thesis draft\n' >"$c/draft.md"
chmod 640 "$c/draft.md"
run "$c" 'rm draft.md'
[[ ! -e $c/draft.md ]] && ok "file is gone" || no "file is gone"
undo "$c"
[[ $(cat "$c/draft.md" 2>/dev/null) == "thesis draft" ]] && ok "content restored" || no "content restored"
[[ $(stat -c %a "$c/draft.md" 2>/dev/null) == 640 ]] && ok "mode restored" || no "mode restored"

echo "== rm -rf a tree =="
c=$(fresh)
mkdir -p "$c/thesis/refs" "$c/thesis/chapters"
printf 'a\n' >"$c/thesis/draft.md"
printf 'b\n' >"$c/thesis/refs/x.bib"
printf 'c\n' >"$c/thesis/chapters/one.tex"
run "$c" 'rm -rf thesis'
[[ ! -d $c/thesis ]] && ok "tree is gone" || no "tree is gone"
undo "$c"
[[ $(cat "$c/thesis/refs/x.bib" 2>/dev/null) == "b" ]] && ok "nested file restored" || no "nested file restored"
[[ -d $c/thesis/chapters ]] && ok "directory restored" || no "directory restored"

echo "== truncation with > =="
c=$(fresh)
printf 'important\nlines\n' >"$c/notes.txt"
run "$c" 'echo replaced > notes.txt'
[[ $(cat "$c/notes.txt") == "replaced" ]] && ok "file was overwritten" || no "file was overwritten"
undo "$c"
[[ $(cat "$c/notes.txt") == $'important\nlines' ]] && ok "old content restored" || no "old content restored"

echo "== mv over an existing file =="
c=$(fresh)
printf 'keep me\n' >"$c/wanted.txt"
printf 'junk\n' >"$c/other.txt"
run "$c" 'mv other.txt wanted.txt'
[[ $(cat "$c/wanted.txt") == "junk" ]] && ok "move went through" || no "move went through"
undo "$c"
[[ $(cat "$c/wanted.txt") == "keep me" ]] && ok "clobbered target restored" || no "clobbered target restored"
[[ $(cat "$c/other.txt") == "junk" ]] && ok "moved file put back" || no "moved file put back"

echo "== mkdir =="
c=$(fresh)
run "$c" 'mkdir -p a/b/c'
[[ -d $c/a/b/c ]] && ok "directories created" || no "directories created"
undo "$c"
[[ ! -e $c/a ]] && ok "directories removed" || no "directories removed"

echo "== chmod -R =="
c=$(fresh)
mkdir -p "$c/bin"
printf 'x\n' >"$c/bin/tool"
chmod 755 "$c/bin/tool"
run "$c" 'chmod 600 bin/tool'
[[ $(stat -c %a "$c/bin/tool") == 600 ]] && ok "mode changed" || no "mode changed"
undo "$c"
[[ $(stat -c %a "$c/bin/tool") == 755 ]] && ok "mode restored" || no "mode restored"

echo "== symlink =="
c=$(fresh)
printf 'target\n' >"$c/real.txt"
ln -s real.txt "$c/link"
run "$c" 'rm link'
[[ ! -e $c/link ]] && ok "symlink removed" || no "symlink removed"
undo "$c"
[[ -L $c/link && $(readlink "$c/link") == real.txt ]] && ok "symlink recreated" || no "symlink recreated"

echo "== repeated writes are deduped =="
c=$(fresh)
printf 'start\n' >"$c/log.txt"
run "$c" 'for i in 1 2 3 4 5; do echo "$i" >> log.txt; done'
mods=$(grep -c '^mod' "$UNDO_DATA_DIR"/sessions/*/journal | tail -1 | cut -d: -f2)
[[ ${mods:-0} -le 2 ]] && ok "one backup for five appends ($mods)" || no "one backup for five appends ($mods)"
undo "$c"
[[ $(cat "$c/log.txt") == "start" ]] && ok "pre-command content restored" || no "pre-command content restored"

echo "== ignored trees =="
c=$(fresh)
mkdir -p "$c/node_modules/x"
printf 'noise\n' >"$c/node_modules/x/i.js"
before=$(ls "$UNDO_DATA_DIR"/sessions 2>/dev/null | wc -l)
run "$c" 'rm -rf node_modules'
after=$(ls "$UNDO_DATA_DIR"/sessions 2>/dev/null | wc -l)
[[ $before -eq $after ]] && ok "build noise not recorded" || no "build noise not recorded ($before -> $after)"

echo "== a project file in the tree =="

# A directory can say what to leave alone under it, and that reaches the shim
# through the same UNDO_IGNORE the user file uses. Above that directory the
# file does not apply, and it may not set anything but the ignore keys: a
# repository must not be able to point the shim at a library it ships.
c=$(fresh)
mkdir -p "$c/repo/src"
printf 'heavy\n' >"$c/repo/src/big.data"
printf 'light\n' >"$c/repo/src/small.txt"
printf 'heavy\n' >"$c/big.data"
printf 'ignore = big.data\n' >"$c/repo/.undo.conf"
( unset UNDO_NO_PROJECT && cd "$c/repo" && "$bin" config --sh 2>/dev/null ) |
    grep -q "UNDO_IGNORE=.*big.data" &&
    ok "a project file reaches the shim through UNDO_IGNORE" ||
    no "a project file reaches the shim through UNDO_IGNORE"
( unset UNDO_NO_PROJECT && cd "$c/repo" && "$bin" config 2>/dev/null ) |
    grep -q "^  and from $c/repo/.undo.conf" &&
    ok "undo config names the project file it applied" ||
    no "undo config names the project file it applied"
( unset UNDO_NO_PROJECT && cd "$c/repo" && "$bin" config 2>/dev/null ) |
    grep -q "project $c/repo/.undo.conf:1" &&
    ok "the ignore line is attributed to it" ||
    no "the ignore line is attributed to it"
( unset UNDO_NO_PROJECT
run "$c/repo" 'printf x >> src/big.data; printf y >> src/small.txt' )
j="$UNDO_DATA_DIR/sessions/$("$bin" list --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')/journal"
grep -q 'big\.data' "$j" && no "the project ignore pattern keeps the file out" ||
    ok "the project ignore pattern keeps the file out"
grep -q 'small\.txt' "$j" && ok "the rest of the tree is still captured" ||
    no "the rest of the tree is still captured"
( unset UNDO_NO_PROJECT
run "$c" 'printf x >> big.data' )
j="$UNDO_DATA_DIR/sessions/$("$bin" list --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')/journal"
grep -q 'big\.data' "$j" && ok "the file above the project does not apply there" ||
    no "the file above the project does not apply there"
( unset UNDO_NO_PROJECT && cd "$c/repo" && "$bin" config --sh --ignore 2>/dev/null ) |
    grep -q "export UNDO_IGNORE='big.data'" &&
    ok "config --sh --ignore prints that list alone" ||
    no "config --sh --ignore prints that list alone"
( unset UNDO_NO_PROJECT && cd "$c" && "$bin" config --sh --ignore 2>/dev/null ) |
    grep -q "^unset UNDO_IGNORE" &&
    ok "outside the tree it unsets the list" ||
    no "outside the tree it unsets the list"
printf 'data_dir = /tmp/elsewhere\n' >"$c/repo/.undo.conf"
( unset UNDO_NO_PROJECT && cd "$c/repo" && "$bin" config 2>&1 ) |
    grep -q "not allowed in a project file" &&
    ok "a project file may not move the store" ||
    no "a project file may not move the store"

# the interactive hook learns the list at startup and has to reread it after a
# `cd`, or the tree you are in would be captured with the settings of the one
# you left
home=$work/home-project
mkdir -p "$home/.config/undo" "$work/proj/sub"
printf 'data_dir = %s\nshim = %s\n' "$work/proj-store" "$lib" >"$home/.config/undo/undo.conf"
printf 'ignore = big.data\n' >"$work/proj/.undo.conf"
printf 'heavy\n' >"$work/proj/sub/big.data"
printf 'light\n' >"$work/proj/sub/small.txt"
# `_undo_at_prompt=1` is what a prompt would do between commands; without a
# prompt the hook stops after the first one, and the point here is the cd. The
# writes go through a child shell because this one was started before
# LD_PRELOAD, so its own redirections are not captured (that is `capture_shell`,
# tested on its own).
hook_ig=$(cd "$work" && env -u UNDO_DATA_DIR -u UNDO_LIB -u UNDO_IGNORE -u UNDO_CONFIG \
    -u UNDO_SESSION -u XDG_CONFIG_HOME -u UNDO_NO_PROJECT HOME=$home \
    "PATH=$(dirname "$bin"):$PATH" bash -c '
    source "$1"
    _undo_at_prompt=1
    cd proj/sub
    _undo_at_prompt=1
    sh -c "printf a >> big.data"
    _undo_at_prompt=1
    sh -c "printf b >> small.txt"
    printf "%s" "${UNDO_IGNORE-}"' _ "$here/shell/undo.bash" 2>/dev/null)
[[ $hook_ig == "big.data" ]] && ok "the hook rereads the list after cd" ||
    no "the hook rereads the list after cd (got '$hook_ig')"
journals=$(cat "$work/proj-store"/sessions/*/journal 2>/dev/null)
grep -q 'big\.data' <<<"$journals" && no "and the tree's own pattern is what applied" ||
    ok "and the tree's own pattern is what applied"
grep -q 'small\.txt' <<<"$journals" && ok "the rest of that tree is captured" ||
    no "the rest of that tree is captured"

echo "== redo toggles =="
c=$(fresh)
printf 'v1\n' >"$c/f.txt"
run "$c" 'rm f.txt'
undo "$c"
[[ -f $c/f.txt ]] && ok "undone" || no "undone"
redo "$c"
[[ ! -e $c/f.txt ]] && ok "redone" || no "redone"
undo "$c"
[[ -f $c/f.txt ]] && ok "undone again" || no "undone again"

echo "== non-utf8 filename =="
c=$(fresh)
printf 'bytes\n' >"$c/café-$(printf '\xff')"
run "$c" 'rm -- *'
undo "$c"
count=$(ls -1 "$c" | wc -l)
[[ $count -eq 1 ]] && ok "odd filename restored" || no "odd filename restored"

echo "== exit code passthrough =="
c=$(fresh)
run "$c" 'exit 3'
( cd "$c" && "$bin" run -- sh -c 'exit 3' ) 2>/dev/null
[[ $? -eq 3 ]] && ok "exit code kept" || no "exit code kept"

echo "== timestamps =="
c=$(fresh)
printf 'x\n' >"$c/stamp.txt"
touch -d '2001-02-03 04:05:06' "$c/stamp.txt"
stamp_before=$(stat -c %Y "$c/stamp.txt")
run "$c" 'touch -d "2020-01-02 03:04:05" stamp.txt'
stamp_after=$(stat -c %Y "$c/stamp.txt")
[[ $stamp_after -ne $stamp_before ]] && ok "mtime changed" || no "mtime changed"
undo "$c"
[[ $(stat -c %Y "$c/stamp.txt") == "$stamp_before" ]] && ok "mtime restored" || no "mtime restored"

echo "== extended attributes =="
c=$(fresh)
printf 'x\n' >"$c/labelled.txt"
cat >"$c/setattr.py" <<'PYEOF'
import os, sys
os.setxattr(sys.argv[1], "user.tag", sys.argv[2].encode())
PYEOF
cat >"$c/getattr.py" <<'PYEOF'
import os, sys
try:
    print(os.getxattr(sys.argv[1], "user.tag").decode())
except OSError:
    print("<none>")
PYEOF
python3 "$c/setattr.py" "$c/labelled.txt" v1
run "$c" 'python3 setattr.py labelled.txt v2'
[[ $(python3 "$c/getattr.py" "$c/labelled.txt") == v2 ]] && ok "attribute changed" || no "attribute changed"
undo "$c"
[[ $(python3 "$c/getattr.py" "$c/labelled.txt") == v1 ]] && ok "attribute restored" || no "attribute restored"

echo "== attribute survives a truncation =="
c=$(fresh)
printf 'body\n' >"$c/attr.txt"
cat >"$c/setattr.py" <<'PYEOF'
import os, sys
os.setxattr(sys.argv[1], "user.tag", sys.argv[2].encode())
PYEOF
cat >"$c/getattr.py" <<'PYEOF'
import os, sys
try:
    print(os.getxattr(sys.argv[1], "user.tag").decode())
except OSError:
    print("<none>")
PYEOF
python3 "$c/setattr.py" "$c/attr.txt" keep
run "$c" 'echo clobbered > attr.txt'
undo "$c"
[[ $(cat "$c/attr.txt") == body && $(python3 "$c/getattr.py" "$c/attr.txt") == keep ]] \
    && ok "content and attribute both back" || no "content and attribute both back"

echo "== chown to the current owner records nothing =="
c=$(fresh)
printf 'x\n' >"$c/own.txt"
before=$(ls "$UNDO_DATA_DIR"/sessions 2>/dev/null | wc -l)
run "$c" "chown $(id -u):$(id -g) own.txt"
after=$(ls "$UNDO_DATA_DIR"/sessions 2>/dev/null | wc -l)
[[ $before -eq $after ]] && ok "no-op chown not journaled" || no "no-op chown not journaled"

echo "== json output =="
c=$(fresh)
printf 'x\n' >"$c/j.txt"
run "$c" 'rm j.txt'
if ( cd "$c" && "$bin" list --json ) | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d and d[0]["changes"]>=1' 2>/dev/null; then
    ok "list --json parses"
else
    no "list --json parses"
fi
( cd "$c" && "$bin" checkpoint json-point >/dev/null 2>&1 )
if ( cd "$c" && "$bin" diff --json ) | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["changes"] and d["changes"][0]["entry"].startswith("deleted")' 2>/dev/null; then
    ok "diff --json names the change"
else
    no "diff --json names the change"
fi
# diff --json must be parseable even when nothing changed content-wise
( cd "$c" && "$bin" diff --json ) | python3 -c 'import json,sys; json.load(sys.stdin)' 2>/dev/null && ok "diff --json is valid json" || no "diff --json is valid json"
if ( cd "$c" && "$bin" checkpoints --json ) | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["checkpoints"][0]["name"]=="json-point" and len(d["checkpoints"][0]["id"])==16' 2>/dev/null; then
    ok "checkpoints --json lists the name and id"
else
    no "checkpoints --json lists the name and id"
fi
if ( cd "$c" && "$bin" doctor --json ) | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["ok"] is True and d["problems"]==0 and any(c["status"]=="ok" for c in d["checks"])' 2>/dev/null; then
    ok "doctor --json reports ok"
else
    no "doctor --json reports ok"
fi
if ( cd "$c" && "$bin" gc --json ) | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["removed"]>=0' 2>/dev/null; then
    ok "gc --json reports the count"
else
    no "gc --json reports the count"
fi

echo "== doctor =="
if ( cd "$c" && "$bin" doctor ) >/dev/null 2>&1; then
    ok "doctor passes"
else
    no "doctor passes"
fi
( cd "$c" && "$bin" doctor ) 2>&1 | grep -q "bpf capture" && ok "doctor probes bpf capture" || no "doctor probes bpf capture"

echo "== gc keeps the newest session =="
c=$(fresh)
printf 'x\n' >"$c/g.txt"
run "$c" 'rm g.txt'
UNDO_KEEP=1 "$bin" gc >/dev/null 2>&1
left=$(ls "$UNDO_DATA_DIR"/sessions 2>/dev/null | wc -l)
[[ $left -ge 1 ]] && ok "newest session survived gc" || no "newest session survived gc"

echo "== log =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/log-store
c=$(fresh)
printf 'x\n' >"$c/l1.txt"
run "$c" 'rm l1.txt'
printf 'y\n' >"$c/l2.txt"
run "$c" 'rm l2.txt'
n=$("$bin" log | wc -l)
[[ $n -eq 2 ]] && ok "log lists both sessions" || no "log lists both sessions ($n)"
newest=$("$bin" log --limit 1)
[[ $newest == *"rm l2.txt"* ]] && ok "log newest first" || no "log newest first"
if "$bin" log --json | python3 -c 'import json,sys; d=json.load(sys.stdin); assert len(d)==2 and d[0]["pinned"] is False and d[0]["bytes"]>=0 and "undone" in d[0]' 2>/dev/null; then
    ok "log --json parses"
else
    no "log --json parses"
fi
"$bin" log --since nope >/dev/null 2>&1
[[ $? -eq 2 ]] && ok "log rejects a bad duration" || no "log rejects a bad duration"
export UNDO_DATA_DIR=$old_store

echo "== pin survives gc =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/pin-store
c=$(fresh)
printf 'x\n' >"$c/p1.txt"
run "$c" 'rm p1.txt'
printf 'y\n' >"$c/p2.txt"
run "$c" 'rm p2.txt'
ids=($(ls "$UNDO_DATA_DIR"/sessions | sort))
pinned=${ids[-2]}
"$bin" pin "$pinned" >/dev/null 2>&1
[[ -f $UNDO_DATA_DIR/sessions/$pinned/pinned ]] && ok "pin writes the marker" || no "pin writes the marker"
UNDO_KEEP=1 "$bin" gc >/dev/null 2>&1
[[ -d $UNDO_DATA_DIR/sessions/$pinned ]] && ok "pinned session survived gc" || no "pinned session survived gc"
"$bin" unpin "$pinned" >/dev/null 2>&1
UNDO_KEEP=1 "$bin" gc >/dev/null 2>&1
[[ ! -d $UNDO_DATA_DIR/sessions/$pinned ]] && ok "unpinned session pruned" || no "unpinned session pruned"
export UNDO_DATA_DIR=$old_store

echo "== undo N =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/undo-n-store
c=$(fresh)
printf 'one\n' >"$c/u1.txt"
printf 'two\n' >"$c/u2.txt"
run "$c" 'rm u1.txt'
run "$c" 'rm u2.txt'
"$bin" undo 1 -y >/dev/null 2>&1
[[ -f $c/u2.txt && ! -e $c/u1.txt ]] && ok "undo 1 reverts only the newest" || no "undo 1 reverts only the newest"
"$bin" undo 1 -y >/dev/null 2>&1
[[ -f $c/u1.txt ]] && ok "undo 1 again reverts the next one" || no "undo 1 again reverts the next one"
printf 'three\n' >"$c/u3.txt"
printf 'four\n' >"$c/u4.txt"
run "$c" 'rm u3.txt'
run "$c" 'rm u4.txt'
"$bin" undo 2 -y >/dev/null 2>&1
[[ -f $c/u3.txt && -f $c/u4.txt ]] && ok "undo 2 reverts both" || no "undo 2 reverts both"
printf 'five\n' >"$c/u5.txt"
run "$c" 'rm u5.txt'
"$bin" undo 1 -n >/dev/null 2>&1
[[ ! -e $c/u5.txt ]] && ok "undo -n changes nothing" || no "undo -n changes nothing"
"$bin" undo 0 >/dev/null 2>&1
[[ $? -eq 2 ]] && ok "undo 0 is rejected" || no "undo 0 is rejected"
export UNDO_DATA_DIR=$old_store

echo "== checkpoints =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/checkpoint-store
c=$(fresh)
printf 'draft\n' >"$c/c1.txt"
run "$c" 'rm c1.txt'
"$bin" checkpoint draft >/dev/null 2>&1
[[ -f $UNDO_DATA_DIR/checkpoints/draft ]] && ok "checkpoint written" || no "checkpoint written"
[[ $("$bin" checkpoints) == *draft* ]] && ok "checkpoint listed" || no "checkpoint listed"
printf 'other\n' >"$c/c2.txt"
run "$c" 'rm c2.txt'
UNDO_KEEP=1 "$bin" gc >/dev/null 2>&1
id=$(cat "$UNDO_DATA_DIR/checkpoints/draft")
[[ -d $UNDO_DATA_DIR/sessions/$id ]] && ok "checkpointed session survives gc" || no "checkpointed session survives gc"
"$bin" restore draft -y >/dev/null 2>&1
[[ -f $c/c1.txt && -f $c/c2.txt ]] && ok "restore reverts newer commands too" || no "restore reverts newer commands too"
"$bin" uncheckpoint draft >/dev/null 2>&1
[[ ! -f $UNDO_DATA_DIR/checkpoints/draft ]] && ok "uncheckpoint removes it" || no "uncheckpoint removes it"
"$bin" checkpoint "bad/name" >/dev/null 2>&1
[[ $? -eq 2 ]] && ok "checkpoint rejects a bad name" || no "checkpoint rejects a bad name"
"$bin" restore draft >/dev/null 2>&1
[[ $? -eq 1 ]] && ok "restore reports an unknown checkpoint" || no "restore reports an unknown checkpoint"
printf 'ttl\n' >"$c/c3.txt"
run "$c" 'rm c3.txt'
"$bin" checkpoint short-lived --ttl 1s >/dev/null 2>&1
[[ $("$bin" checkpoints) == *"expires in"* ]] && ok "a ttl shows on the checkpoint" || no "a ttl shows on the checkpoint"
"$bin" checkpoints --json | python3 -c 'import json,sys; d=json.load(sys.stdin); assert any(c.get("expires") for c in d["checkpoints"])' 2>/dev/null && ok "and in its json" || no "and in its json"
sleep 2
"$bin" gc >/dev/null 2>&1
[[ ! -f $UNDO_DATA_DIR/checkpoints/short-lived ]] && ok "gc drops a checkpoint whose ttl ran out" || no "gc drops a checkpoint whose ttl ran out"
"$bin" checkpoint bogus --ttl soon >/dev/null 2>&1
[[ $? -eq 2 ]] && ok "a ttl that is not a duration is rejected" || no "a ttl that is not a duration is rejected"
export UNDO_DATA_DIR=$old_store

echo "== run --json =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/run-json-store
c=$(fresh)
printf 'x\n' >"$c/rj.txt"
out=$(cd "$c" && "$bin" run --json -- sh -c 'rm rj.txt' 2>/dev/null)
if echo "$out" | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["changes"]>=1 and d["exit"]==0 and d["id"]' 2>/dev/null; then
    ok "run --json reports the capture"
else
    no "run --json reports the capture ($out)"
fi
undo "$c"
[[ -f $c/rj.txt ]] && ok "captured run can be undone" || no "captured run can be undone"
out=$("$bin" run --json -- true 2>/dev/null)
if echo "$out" | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["id"] is None and d["changes"]==0' 2>/dev/null; then
    ok "run --json reports a no-op"
else
    no "run --json reports a no-op ($out)"
fi
export UNDO_DATA_DIR=$old_store

echo "== mcp =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/mcp-store
c=$(fresh)
printf 'mcp\n' >"$c/m.txt"
run "$c" 'rm m.txt' >/dev/null 2>&1
mcp_req() { printf '%s\n' "$@" | "$bin" mcp 2>/dev/null; }
out=$(mcp_req \
    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}' \
    '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
    '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
    '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"undo_list","arguments":{}}}' \
    '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"undo_revert","arguments":{"dry_run":true}}}')
check() { printf '%s' "$out" | python3 -c "$1" 2>/dev/null && ok "$2" || no "$2"; }
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert m["1"]["result"]["serverInfo"]["name"]=="undo"' "initialize names the server"
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert {"undo_list","undo_revert","undo_restore"} <= {t["name"] for t in m["2"]["result"]["tools"]}' "tools/list exposes the undo tools"
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert "rm m.txt" in m["3"]["result"]["content"][0]["text"]' "undo_list shows the command"
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert "would revert" in m["4"]["result"]["content"][0]["text"]' "undo_revert dry-run reports the change"
[[ ! -f $c/m.txt ]] && ok "dry-run left the file deleted" || no "dry-run left the file deleted"

out=$(mcp_req \
    '{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"undo_revert","arguments":{}}}' \
    '{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"undo_revert","arguments":{}}}' \
    '{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"no_such_tool","arguments":{}}}')
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert m["5"]["result"]["isError"] is False' "undo_revert restores the session"
[[ -f $c/m.txt ]] && ok "revert brought the file back" || no "revert brought the file back"
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert m["6"]["result"]["isError"] is True' "undo_revert reports nothing left to undo"
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert m["7"]["error"]["code"]==-32602' "unknown tool is a JSON-RPC error"

printf 'one\n' >"$c/a.txt"
run "$c" 'rm a.txt' >/dev/null 2>&1
out=$(mcp_req \
    '{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"undo_checkpoint","arguments":{"name":"mcp-point"}}}' \
    '{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"undo_checkpoints","arguments":{}}}' \
    '{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"undo_restore","arguments":{"name":"mcp-point"}}}')
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert m["11"]["result"]["isError"] is False' "undo_checkpoint writes a name"
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert "mcp-point" in m["12"]["result"]["content"][0]["text"]' "undo_checkpoints lists it"
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert m["13"]["result"]["isError"] is False' "undo_restore goes back"
[[ -f $c/a.txt ]] && ok "restore brought the file back" || no "restore brought the file back"
printf 'run\n' >"$c/run.txt"
out=$(mcp_req \
    '{"jsonrpc":"2.0","id":21,"method":"resources/list"}' \
    "{\"jsonrpc\":\"2.0\",\"id\":22,\"method\":\"tools/call\",\"params\":{\"name\":\"undo_run\",\"arguments\":{\"command\":\"rm -f $c/run.txt; echo ran\"}}}")
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert any(r["uri"].startswith("undo://session/") for r in m["21"]["result"]["resources"])' "resources/list names the sessions"
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; r=m["22"]["result"]; assert r["structuredContent"]["changes"]==1 and "ran" in r["content"][0]["text"]' "undo_run captures the command"
[[ ! -f $c/run.txt ]] && ok "undo_run really ran the command" || no "undo_run really ran the command"
rid=$(printf '%s' "$out" | python3 -c 'import json,sys; m=[json.loads(l) for l in sys.stdin]; print([x for x in m if str(x["id"])=="22"][0]["result"]["structuredContent"]["id"])')
out=$(mcp_req \
    "{\"jsonrpc\":\"2.0\",\"id\":23,\"method\":\"resources/read\",\"params\":{\"uri\":\"undo://session/$rid\"}}" \
    "{\"jsonrpc\":\"2.0\",\"id\":24,\"method\":\"tools/call\",\"params\":{\"name\":\"undo_revert\",\"arguments\":{\"id\":\"$rid\"}}}" \
    '{"jsonrpc":"2.0","id":25,"method":"resources/read","params":{"uri":"undo://nothing"}}')
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert "run.txt" in m["23"]["result"]["contents"][0]["text"]' "resources/read returns the session"
[[ -f $c/run.txt ]] && ok "undo_revert takes the id undo_run returned" || no "undo_revert takes the id undo_run returned"
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert m["25"]["error"]["code"]==-32602' "unknown resource is a JSON-RPC error"

out=$(mcp_req \
    '{"jsonrpc":"2.0","id":31,"method":"resources/subscribe","params":{"uri":"undo://session/all"}}' \
    "{\"jsonrpc\":\"2.0\",\"id\":32,\"method\":\"tools/call\",\"params\":{\"name\":\"undo_run\",\"arguments\":{\"command\":\"echo p1; echo p2\"},\"_meta\":{\"progressToken\":\"tok\"}}}" \
    '{"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"name":"undo_redo","arguments":{}}}')
progress_check='import json,sys
msgs=[json.loads(l) for l in sys.stdin]
prog=[m for m in msgs if m.get("method")=="notifications/progress"]
upd=[m for m in msgs if m.get("method")=="notifications/resources/updated"]
replies={str(m["id"]):m for m in msgs if "id" in m}
assert [p["params"]["progressToken"] for p in prog]==["tok","tok"], prog
assert [p["params"]["message"] for p in prog]==["p1","p2"], prog
assert upd and upd[0]["params"]["uri"]=="undo://session/all", upd
assert "p1" in replies["32"]["result"]["content"][0]["text"]
assert replies["33"]["result"]["isError"] is False'
check "$progress_check" "undo_run streams progress and announces subscribed updates"

old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/mcp-page
c=$(fresh)
for i in $(seq 1 26); do
    printf 'x\n' >"$c/p$i.txt"
    run "$c" "rm p$i.txt"
done
out=$(mcp_req \
    '{"jsonrpc":"2.0","id":41,"method":"resources/list"}' \
    '{"jsonrpc":"2.0","id":42,"method":"resources/list","params":{"cursor":"25"}}')
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert len(m["41"]["result"]["resources"])==25 and m["41"]["result"]["nextCursor"]=="25"' "resources/list pages at 25"
check 'import json,sys; m={str(x["id"]):x for x in map(json.loads,sys.stdin) if "id" in x}; assert len(m["42"]["result"]["resources"])==1 and "nextCursor" not in m["42"]["result"]' "the cursor reaches the last page"
export UNDO_DATA_DIR=$old_store
export UNDO_DATA_DIR=$old_store

echo "== interrupted undo =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/resume-store
c=$(fresh)
for f in a b c; do printf '%s\n' "$f" >"$c/$f"; done
run "$c" 'rm a b c' >/dev/null 2>&1
id=$("$bin" list --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')
# Undo replays newest first, so the first entry is c. Pretend it landed and
# the process died before the record moved on.
printf 'c\n' >"$c/c"
python3 - "$UNDO_DATA_DIR/sessions/$id/progress" <<'EOF'
import struct, sys
with open(sys.argv[1], "wb") as f:
    f.write(bytes([0, 1]) + struct.pack("<Q", 0))
EOF
out=$("$bin" -y 2>&1)
[[ $out == *"resuming an interrupted undo at change 2 of 3"* ]] && ok "undo resumes a half-applied session" || no "undo resumes a half-applied session ($out)"
[[ -f $c/a && -f $c/b && -f $c/c ]] && ok "resume finishes the remaining files" || no "resume finishes the remaining files"
[[ $out == *"restored 2 changes"* ]] && ok "resume reports only the new work" || no "resume reports only the new work ($out)"
[[ ! -e $UNDO_DATA_DIR/sessions/$id/progress ]] && ok "resume clears the record" || no "resume clears the record"
"$bin" -y >/dev/null 2>&1
[[ $? -eq 1 ]] && ok "resumed session is marked undone" || no "resumed session is marked undone"

# An unfinished replay is never pruned, even when it is the oldest session.
c=$(fresh)
printf 'x\n' >"$c/x1"
run "$c" 'rm x1' >/dev/null 2>&1
old=$("$bin" list --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')
printf 'y\n' >"$c/x2"
run "$c" 'rm x2' >/dev/null 2>&1
python3 - "$UNDO_DATA_DIR/sessions/$old/progress" <<'EOF'
import struct, sys
with open(sys.argv[1], "wb") as f:
    f.write(bytes([0, 0]) + struct.pack("<Q", 0))
EOF
UNDO_KEEP=1 "$bin" gc >/dev/null 2>&1
[[ -d $UNDO_DATA_DIR/sessions/$old ]] && ok "gc keeps a session mid-undo" || no "gc keeps a session mid-undo"
rm -f "$UNDO_DATA_DIR/sessions/$old/progress"
UNDO_KEEP=1 "$bin" gc >/dev/null 2>&1
[[ ! -d $UNDO_DATA_DIR/sessions/$old ]] && ok "gc drops it once the record is gone" || no "gc drops it once the record is gone"
export UNDO_DATA_DIR=$old_store

echo "== index =="
store=$work/index-store
export UNDO_DATA_DIR=$store
c=$(fresh)
printf 'one\n' >"$c/one"
run "$c" 'rm one' >/dev/null 2>&1
printf 'two\n' >"$c/two"
run "$c" 'rm two' >/dev/null 2>&1
first=$("$bin" list)
[[ -f $store/index && $(wc -l <"$store/index") -eq 2 ]] && ok "list writes one index line per session" || no "list writes one index line per session"
before=$(stat -c %y "$store/index")
"$bin" list >/dev/null
[[ $(stat -c %y "$store/index") == "$before" ]] && ok "a warm list leaves the index alone" || no "a warm list leaves the index alone"
rm -f "$store/index"
[[ $("$bin" list) == "$first" ]] && ok "list rebuilds a missing index" || no "list rebuilds a missing index"
printf 'junk\n' >"$store/index"
[[ $("$bin" list) == "$first" ]] && ok "list survives a corrupt index" || no "list survives a corrupt index"
[[ $(wc -l <"$store/index") -eq 2 ]] && ok "the corrupt index is rewritten" || no "the corrupt index is rewritten"
"$bin" -y >/dev/null 2>&1
[[ $("$bin" list | head -1) == u* ]] && ok "a flag change bypasses the cached fields" || no "a flag change bypasses the cached fields"
export UNDO_DATA_DIR=$old_store

echo "== acls and holes =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/acl-store
acl_set() {
    python3 - "$1" <<'PY'
import os, struct, sys
blob = struct.pack("<I", 2)
for tag, perm, uid in [(1, 7, 0xFFFFFFFF), (2, 4, 65534), (4, 5, 0xFFFFFFFF), (0x10, 5, 0xFFFFFFFF), (0x20, 0, 0xFFFFFFFF)]:
    blob += struct.pack("<HHI", tag, perm, uid)
os.setxattr(sys.argv[1], "system.posix_acl_access", blob)
os.setxattr(sys.argv[1], "system.posix_acl_default", blob)
PY
}
acl_ok() {
    python3 - "$1" <<'PY'
import os, struct, sys
p = sys.argv[1]
blob = struct.pack("<I", 2)
for tag, perm, uid in [(1, 7, 0xFFFFFFFF), (2, 4, 65534), (4, 5, 0xFFFFFFFF), (0x10, 5, 0xFFFFFFFF), (0x20, 0, 0xFFFFFFFF)]:
    blob += struct.pack("<HHI", tag, perm, uid)
ok = os.getxattr(p, "system.posix_acl_access") == blob and os.getxattr(p, "system.posix_acl_default") == blob
sys.exit(0 if ok else 1)
PY
}
sparse_make() {
    python3 - "$1" <<'PY'
import sys
MI = 1 << 20
with open(sys.argv[1], "wb") as h:
    h.write(b"A" * 4096)
    h.seek(MI - 4096)
    h.write(b"B" * 4096)
PY
}
echo "== special files =="
c=$(fresh)
run "$c" 'umask 022; mkfifo pipe.here; mknod node.here p; python3 -c "import socket; socket.socket(socket.AF_UNIX).bind(\"sock.here\")"'
[[ -p $c/pipe.here && -p $c/node.here && -S $c/sock.here ]] &&
    ok "mkfifo, mknod and a bound socket leave their nodes" ||
    no "mkfifo, mknod and a bound socket leave their nodes"
undo "$c"
[[ ! -e $c/pipe.here && ! -e $c/node.here && ! -e $c/sock.here ]] &&
    ok "undo removes the fifos and the socket" || no "undo removes the fifos and the socket"
redo "$c"
[[ -p $c/pipe.here && -p $c/node.here && -S $c/sock.here ]] &&
    ok "redo makes the fifos and the socket again" || no "redo makes the fifos and the socket again"
[[ $(stat -c %a "$c/pipe.here") == 644 && $(stat -c %a "$c/sock.here") == 755 ]] &&
    ok "with the mode they were created with" || no "with the mode they were created with"

cat >"$work/punch.py" <<'PY'
import ctypes, os
libc = ctypes.CDLL("libc.so.6", use_errno=True)
fd = os.open("f", os.O_RDWR)
assert libc.fallocate(fd, 0x03, 0, 65536) == 0, ctypes.get_errno()
os.close(fd)
PY

# A clearing fallocate through a descriptor that exists before the session is
# armed: nothing copied the file, so the cleared window is the only thing that
# can be saved, and it is saved as a range. CDLL(None) looks the symbol up in
# the global scope, which is where the preloaded shim sits; asking libc.so.6
# directly would dlsym past it.
cat >"$work/falloc.py" <<'PY'
import ctypes, os, sys
path, sess, mode, off, length = sys.argv[1], sys.argv[2], *(int(a) for a in sys.argv[3:])
libc = ctypes.CDLL(None, use_errno=True)
fd = os.open(path, os.O_RDWR)
libc.setenv(b"UNDO_SESSION", sess.encode(), 1)
assert libc.fallocate(fd, mode, off, length) == 0, ctypes.get_errno()
os.close(fd)
PY

c=$(fresh)
mkdir "$c/d"
acl_set "$c/d"
run "$c" 'rmdir d'
undo "$c"
[[ -d $c/d ]] && ok "rmdir undo recreates the directory" || no "rmdir undo recreates the directory"
acl_ok "$c/d" && ok "rmdir undo restores access and default ACLs" || no "rmdir undo restores access and default ACLs"

c=$(fresh)
mkdir "$c/p"
acl_set "$c/p"
run "$c" 'mkdir p/sub'
acl_ok "$c/p/sub" && ok "mkdir records the inherited ACLs" || no "mkdir records the inherited ACLs"
python3 -c 'import os,sys; os.removexattr(sys.argv[1], "system.posix_acl_default")' "$c/p"
undo "$c"
redo "$c"
[[ -d $c/p/sub ]] && acl_ok "$c/p/sub" && ok "redo gives the directory its ACLs back" || no "redo gives the directory its ACLs back"

c=$(fresh)
sparse_make "$c/f"
want=$(sha256sum "$c/f" | cut -d' ' -f1)
before=$(stat -c %b "$c/f")
run "$c" "python3 $work/punch.py"
[[ $(stat -c %b "$c/f") -lt $before ]] && ok "fallocate punch frees blocks" || no "fallocate punch frees blocks"
undo "$c"
[[ $(sha256sum "$c/f" | cut -d' ' -f1) == "$want" ]] && ok "undo restores punched data" || no "undo restores punched data"
[[ $(stat -c %b "$c/f") == "$before" ]] && ok "undo brings the hole back" || no "undo brings the hole back"

echo "== fallocate punch through a descriptor from before the session =="
c=$(fresh)
head -c 4194304 /dev/urandom >"$c/big.bin"
want=$(sha256sum "$c/big.bin" | cut -d' ' -f1)
run "$c" 'printf marker > marker.txt'
sid=$("$bin" list --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')
env -u UNDO_SESSION LD_PRELOAD=$lib \
    python3 "$work/falloc.py" "$c/big.bin" "$UNDO_DATA_DIR/sessions/$sid" 3 4096 65536 2>/dev/null
punched=$(sha256sum "$c/big.bin" | cut -d' ' -f1)
[[ $punched != "$want" ]] && ok "the punch changed the file" || no "the punch changed the file"
grep -q '^range' "$UNDO_DATA_DIR/sessions/$sid/journal" &&
    ok "and is journalled as a range" || no "and is journalled as a range"
stored=$(du -sb "$UNDO_DATA_DIR/sessions/$sid/data" | cut -f1)
[[ $stored -lt 1048576 ]] &&
    ok "only the window is kept ($stored bytes for a 4 MiB file)" ||
    no "only the window is kept ($stored bytes for a 4 MiB file)"
undo "$c"
[[ $(sha256sum "$c/big.bin" | cut -d' ' -f1) == "$want" ]] &&
    ok "undo restores the punched window" || no "undo restores the punched window"
redo "$c"
[[ $(sha256sum "$c/big.bin" | cut -d' ' -f1) == "$punched" ]] &&
    ok "redo punches the window again" || no "redo punches the window again"

# A zero range that reaches past the end of the file grows it, so undo has to
# drop the tail as well as put the bytes back.
c=$(fresh)
printf 'first line\n' >"$c/small.txt"
want=$(sha256sum "$c/small.txt" | cut -d' ' -f1)
run "$c" 'printf marker > marker.txt'
sid=$("$bin" list --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')
env -u UNDO_SESSION LD_PRELOAD=$lib \
    python3 "$work/falloc.py" "$c/small.txt" "$UNDO_DATA_DIR/sessions/$sid" 16 0 65536 2>/dev/null
[[ $(stat -c %s "$c/small.txt") -eq 65536 ]] &&
    ok "a zero range grows the file" || no "a zero range grows the file"
undo "$c"
[[ $(stat -c %s "$c/small.txt") -eq 11 &&
    $(sha256sum "$c/small.txt" | cut -d' ' -f1) == "$want" ]] &&
    ok "undo drops the tail a zero range added" ||
    no "undo drops the tail a zero range added"
redo "$c"
[[ $(stat -c %s "$c/small.txt") -eq 65536 ]] &&
    ok "redo zeroes it again" || no "redo zeroes it again"

# A collapse or an insert moves everything after the offset, so what is saved
# is the tail from the offset, not the file and not the window the call named.
for mode in 8 32; do
    c=$(fresh)
    head -c 16384 /dev/urandom >"$c/tail.bin"
    want=$(sha256sum "$c/tail.bin" | cut -d' ' -f1)
    run "$c" 'printf marker > marker.txt'
    sid=$("$bin" list --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')
    env -u UNDO_SESSION LD_PRELOAD=$lib \
        python3 "$work/falloc.py" "$c/tail.bin" "$UNDO_DATA_DIR/sessions/$sid" \
        $mode 4096 4096 2>/dev/null
    when=$([[ $mode == 8 ]] && echo "a collapse" || echo "an insert")
    size=$([[ $mode == 8 ]] && echo 12288 || echo 20480)
    [[ $(stat -c %s "$c/tail.bin") -eq $size ]] &&
        ok "$when range moves the tail" || no "$when range moves the tail"
    grep -q "^range.*$mode.*12288$" "$UNDO_DATA_DIR/sessions/$sid/journal" &&
        ok "the $when is journalled with the tail it moved" ||
        no "the $when is journalled with the tail it moved"
    stored=$(du -sb "$UNDO_DATA_DIR/sessions/$sid/data" | cut -f1)
    [[ $stored -lt 16384 ]] &&
        ok "only the tail is kept ($stored bytes for a 16 KiB file)" ||
        no "only the tail is kept ($stored bytes for a 16 KiB file)"
    undo "$c"
    [[ $(stat -c %s "$c/tail.bin") -eq 16384 &&
        $(sha256sum "$c/tail.bin" | cut -d' ' -f1) == "$want" ]] &&
        ok "undo puts the tail back after $when" ||
        no "undo puts the tail back after $when"
    redo "$c"
    [[ $(stat -c %s "$c/tail.bin") -eq $size ]] &&
        ok "redo moves the tail again for $when" ||
        no "redo moves the tail again for $when"
done

echo "== writes through descriptors from before the session =="

# Every descriptor is opened before UNDO_SESSION is set, so the shim sees only
# the writes: that is the case the write hooks exist for, and the fd numbers
# are reused after close on purpose.
cat >"$work/writefd.py" <<'PY'
import ctypes, os, sys
libc = ctypes.CDLL(None, use_errno=True)
cwd, sess = sys.argv[1], sys.argv[2]
os.chdir(cwd)
fa = os.open("a.txt", os.O_WRONLY | os.O_APPEND)
# pwrite on an O_APPEND descriptor is EOPNOTSUPP in musl, where it works in
# glibc, so the pwrite probe gets its own descriptor -- opened before the
# session, like the rest, which is the case this block is about.
fp = os.open("a.txt", os.O_WRONLY)
fb = os.open("b.txt", os.O_WRONLY | os.O_APPEND)
src = os.open("src.bin", os.O_RDONLY)
fc = os.open("c.txt", os.O_WRONLY)
fd = os.open("d.txt", os.O_WRONLY)
libc.setenv(b"UNDO_SESSION", sess.encode(), 1)
for i in range(3):
    os.write(fa, b"line%d\n" % i)
os.writev(fa, [b"vec1\n", b"vec2\n"])
os.pwrite(fp, b"P\n", 0)
os.close(fp)
os.close(fa)
os.write(fb, b"bee\n")
os.close(fb)
libc.sendfile(fc, src, None, 4)
os.close(fc)
off_in = ctypes.c_int64(0)
off_out = ctypes.c_int64(0)
libc.copy_file_range(src, ctypes.byref(off_in), fd, ctypes.byref(off_out), 2, 0)
os.close(fd)
os.close(src)
PY

c=$(fresh)
printf 'a\n' >"$c/a.txt"
printf 'b\n' >"$c/b.txt"
printf 'srcdat\n' >"$c/src.bin"
: >"$c/c.txt"
: >"$c/d.txt"
run "$c" 'printf marker > marker.txt'
sid=$("$bin" list --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')
j="$UNDO_DATA_DIR/sessions/$sid/journal"
env -u UNDO_SESSION LD_PRELOAD=$lib \
    python3 "$work/writefd.py" "$c" "$UNDO_DATA_DIR/sessions/$sid" 2>/dev/null
[[ $(grep -c "^mod\b.*a\.txt" "$j") -eq 1 ]] &&
    ok "the writes to one descriptor are one entry" ||
    no "the writes to one descriptor are one entry"
for f in b.txt c.txt d.txt; do
    [[ $(grep -c "^mod\b.*$f" "$j") -eq 1 ]] &&
        ok "the writes to $f are caught after close reused the number" ||
        no "the writes to $f are caught after close reused the number"
done
grep -q 'src.bin' "$j" && no "the source of a copy is left alone" ||
    ok "the source of a copy is left alone"
grep -q '^mod\b.*marker.txt' "$j" &&
    no "a file the session created is not kept a second time" ||
    ok "a file the session created is not kept a second time"
undo "$c"
[[ $(cat "$c/a.txt") == a && $(cat "$c/b.txt") == b &&
    ! -s "$c/c.txt" && ! -s "$c/d.txt" ]] &&
    ok "undo drops what the writes added" || no "undo drops what the writes added"
redo "$c"
[[ $(tr '\n' ' ' <"$c/a.txt") == "P line0 line1 line2 vec1 vec2 " &&
    $(tr '\n' ' ' <"$c/b.txt") == "b bee " &&
    $(cat "$c/c.txt") == srcd && $(cat "$c/d.txt") == sr ]] &&
    ok "redo puts the writes back" || no "redo puts the writes back"

echo "== writes through a shared mapping =="

# A mapping arms itself and then changes pages with no syscall in between, so
# there is nothing to hook after the map: the file is kept when the mapping is
# made. The descriptors come from before the session, which is the case that
# has no backup of its own yet.
cat >"$work/mapped.py" <<'PY'
import ctypes, mmap, os, sys
libc = ctypes.CDLL(None, use_errno=True)
cwd, sess = sys.argv[1], sys.argv[2]
os.chdir(cwd)
fd = os.open("mapped.txt", os.O_RDWR)
private = os.open("private.txt", os.O_RDWR)
reader = os.open("reader.txt", os.O_RDONLY)
libc.setenv(b"UNDO_SESSION", sess.encode(), 1)
m = mmap.mmap(fd, 0, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE)
m[0:4] = b"ONE\n"
m.flush()
m.close()
os.close(fd)
p = mmap.mmap(private, 0, mmap.MAP_PRIVATE, mmap.PROT_READ | mmap.PROT_WRITE)
p[0:4] = b"TWO\n"
p.close()
os.close(private)
r = mmap.mmap(reader, 0, mmap.MAP_SHARED, mmap.PROT_READ)
r.close()
os.close(reader)
created = os.open("created.txt", os.O_RDWR | os.O_CREAT)
c = mmap.mmap(created, 0, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE)
c[0:4] = b"NEW\n"
c.close()
os.close(created)
PY
c=$(fresh)
printf 'one\ntwo\nthree\n' >"$c/mapped.txt"
printf 'one\ntwo\n' >"$c/private.txt"
printf 'one\ntwo\n' >"$c/reader.txt"
run "$c" 'printf marker > marker.txt'
sid=$("$bin" list --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')
env -u UNDO_SESSION LD_PRELOAD=$lib \
    python3 "$work/mapped.py" "$c" "$UNDO_DATA_DIR/sessions/$sid" 2>/dev/null
[[ $(head -1 "$c/mapped.txt") == ONE ]] && ok "the mapping changed the file" || no "the mapping changed the file"
[[ $(head -1 "$c/private.txt") == one ]] && ok "a private mapping is not written back" || no "a private mapping is not written back"
j="$UNDO_DATA_DIR/sessions/$sid/journal"
[[ $(grep -c "^mod\b.*mapped\.txt" "$j") -eq 1 ]] && ok "a shared writable mapping keeps the file once" || no "a shared writable mapping keeps the file once"
grep -q '^mod\b.*private\.txt' "$j" && no "a private mapping is not kept" || ok "a private mapping is not kept"
grep -q '^mod\b.*reader\.txt' "$j" && no "a read-only mapping is not kept" || ok "a read-only mapping is not kept"
grep -q '^mod\b.*created\.txt' "$j" && no "a mapping of a file the session made is not kept twice" || ok "a mapping of a file the session made is not kept twice"
undo "$c"
[[ $(tr '\n' ' ' <"$c/mapped.txt") == "one two three " ]] && ok "undo puts the mapped file back" || no "undo puts the mapped file back"
[[ ! -e $c/created.txt ]] && ok "undo removes the file the mapping created" || no "undo removes the file the mapping created"

c=$(fresh)
sparse_make "$c/g"
want=$(sha256sum "$c/g" | cut -d' ' -f1)
run "$c" 'printf x >> g'
sid=$("$bin" list --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')
bak=$(ls "$UNDO_DATA_DIR/sessions/$sid/data" | head -1)
[[ -n $bak && $(stat -c %b "$UNDO_DATA_DIR/sessions/$sid/data/$bak") -lt 64 ]] && ok "the backup of a sparse file stays sparse" || no "the backup of a sparse file stays sparse"
undo "$c"
[[ $(sha256sum "$c/g" | cut -d' ' -f1) == "$want" && $(stat -c %b "$c/g") -lt 64 ]] && ok "append undo keeps the file sparse" || no "append undo keeps the file sparse"
export UNDO_DATA_DIR=$old_store

echo "== content store =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/blob-store
c=$(fresh)
printf 'shared payload\n' >"$c/a"
cp -p "$c/a" "$c/b"
python3 -c 'import os,sys;t=1700000000
for p in sys.argv[1:]: os.utime(p,(t,t))' "$c/a" "$c/b"
run "$c" 'printf x >> a'
python3 -c 'import os,sys;os.utime(sys.argv[1],(1700000000,1700000000))' "$c/b"
run "$c" 'printf y >> b'
blob=$(find "$UNDO_DATA_DIR/blobs" -type f)
[[ $(printf '%s\n' "$blob" | wc -l) -eq 1 ]] && ok "identical content is stored once" || no "identical content is stored once"
[[ $(basename "$blob") == "$(printf 'shared payload\n' | sha256sum | cut -d' ' -f1)" ]] && ok "a blob is named by its content" || no "a blob is named by its content"
[[ $(stat -c %i "$UNDO_DATA_DIR"/sessions/*/data/* | sort -u | wc -l) -eq 1 ]] && ok "both sessions link the same inode" || no "both sessions link the same inode"
charged=$(python3 -c 'import glob,os,struct
print(sum(struct.unpack("<Q", open(p,"rb").read(8))[0] for p in glob.glob(os.environ["UNDO_DATA_DIR"] + "/sessions/*/budget")))')
[[ $charged -eq 15 ]] && ok "shared content is charged once" || no "shared content is charged once ($charged)"
undo "$c"
undo "$c"
[[ $(cat "$c/a") == "shared payload" && $(cat "$c/b") == "shared payload" ]] && ok "both undos restore the shared content" || no "both undos restore the shared content"

c=$(fresh)
printf 'one\n' >"$c/f"
run "$c" 'printf two > f'
undo "$c"
[[ $(stat -c %h "$c/f") == 1 ]] && ok "undo materialises a private copy" || no "undo materialises a private copy"
run "$c" 'printf three >> f'
undo "$c"
[[ $(cat "$c/f") == "one" ]] && ok "a later write cannot rewrite an earlier backup" || no "a later write cannot rewrite an earlier backup"

c=$(fresh)
printf 'same\n' >"$c/a"
printf 'same\n' >"$c/b"
python3 -c 'import os,sys;os.utime(sys.argv[1],(1700000000,1700000000));os.utime(sys.argv[2],(1700000001,1700000001))' "$c/a" "$c/b"
run "$c" 'printf x >> a'
run "$c" 'printf y >> b'
[[ $(stat -c %i "$UNDO_DATA_DIR"/sessions/*/data/* | sort -u | wc -l) -gt 1 ]] && ok "differing timestamps are not deduplicated" || no "differing timestamps are not deduplicated"

"$bin" purge -y --force >/dev/null 2>&1
[[ $(find "$UNDO_DATA_DIR/blobs" -type f 2>/dev/null | wc -l) -eq 0 ]] && ok "purge sweeps the content store" || no "purge sweeps the content store"
export UNDO_DATA_DIR=$old_store

echo "== owners =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/owner-store
c=$(fresh)
if sudo -n true 2>/dev/null; then
    sudo sh -c "printf 'root\n' >'$c/owned.txt'; chmod 666 '$c/owned.txt'"
    run "$c" 'printf y >> owned.txt'
    ls "$UNDO_DATA_DIR"/sessions/*/data/*.meta >/dev/null 2>&1 && ok "a copy that cannot chown records the owner" || no "a copy that cannot chown records the owner"
    if ( cd "$c" && "$bin" -y ) 2>&1 | grep -q "note: could not restore owner"; then
        ok "undo says which owner it could not restore"
    else
        no "undo says which owner it could not restore"
    fi
    redo "$c"
    sudo env UNDO_DATA_DIR="$UNDO_DATA_DIR" UNDO_LIB="$UNDO_LIB" "$bin" -y >/dev/null 2>&1
    [[ $(stat -c %U "$c/owned.txt" 2>/dev/null) == root ]] && ok "a root replay restores the owner" || no "a root replay restores the owner"
    [[ $(cat "$c/owned.txt" 2>/dev/null) == root ]] && ok "and the content with it" || no "and the content with it"
else
    echo "skip  owners (needs passwordless sudo)"
fi
export UNDO_DATA_DIR=$old_store

echo "== accounting =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/account-store
c=$(fresh)
head -c 65536 /dev/zero | tr '\0' 'a' >"$c/one.txt"
ln "$c/one.txt" "$c/two.txt"
run "$c" 'rm one.txt two.txt'
bytes=$( ( cd "$c" && "$bin" log --json ) | python3 -c '
import json,sys
d=json.load(sys.stdin)
print(d[0]["bytes"])
')
# two hardlinks to one inode are one copy on disk, so the journal must not
# charge the session twice for them
[[ $bytes -lt 100000 ]] && ok "a session counts a shared inode once ($bytes bytes)" || no "a session counts a shared inode once ($bytes bytes)"
export UNDO_DATA_DIR=$work/shared-store
head -c 65536 /dev/zero | tr '\0' 'a' >"$c/shared.txt"
ln "$c/shared.txt" "$c/shared2.txt"
run "$c" 'rm shared.txt'
run "$c" 'rm shared2.txt'
[[ $( ( cd "$c" && "$bin" list ) | wc -l ) -eq 2 ]] && ok "two deletions, two sessions" || no "two deletions, two sessions"
# both sessions back up the same inode (hardlinks), so the store holds one
# copy; a cap that counted it per session would evict one of them
UNDO_MAX_STORE=96000 "$bin" gc >/dev/null 2>&1
[[ $( ( cd "$c" && "$bin" list ) | wc -l ) -eq 2 ]] && ok "the size cap counts a shared inode once" || no "the size cap counts a shared inode once"
export UNDO_DATA_DIR=$old_store

echo "== sparse files in the store =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/sparse-store
c=$(fresh)
truncate -s 1M "$c/hole.bin"
printf 'DATA' | dd of="$c/hole.bin" bs=1 seek=524288 conv=notrunc status=none
cp -p "$c/hole.bin" "$work/hole.bak"
run "$c" 'truncate -s 2M hole.bin'
blob=$(find "$UNDO_DATA_DIR/blobs" -type f | head -1)
[[ -n $blob && $(stat -c %s "$blob") -eq 1048576 ]] && ok "a sparse file is stored" || no "a sparse file is stored"
[[ $(stat -c %b "$blob") -lt 64 ]] && ok "and stored sparse ($(stat -c %b "$blob") blocks for 1 MiB)" || no "and stored sparse"
undo "$c"
[[ $(stat -c %s "$c/hole.bin" 2>/dev/null) -eq 1048576 ]] && ok "undo restores the size" || no "undo restores the size"
[[ $(stat -c %b "$c/hole.bin" 2>/dev/null) -lt 64 ]] && ok "undo gives the holes back" || no "undo gives the holes back"
cmp -s "$c/hole.bin" "$work/hole.bak" && ok "with the same bytes" || no "with the same bytes"
cp --sparse=never "$work/hole.bak" "$c/dense.bin"
run "$c" 'truncate -s 3M dense.bin'
[[ $(find "$UNDO_DATA_DIR/blobs" -type f | wc -l) -eq 2 ]] && ok "a dense twin does not share a sparse blob" || no "a dense twin does not share a sparse blob"
export UNDO_DATA_DIR=$old_store

echo "== the settings file =="
store1=$work/conf-store
cat >"$work/undo.conf" <<EOF
# a settings file, the way a dotfiles manager would carry it
keep = 3
max_store = 6M
data_dir = $store1
shim = $lib
EOF
confrun() { env -u UNDO_DATA_DIR -u UNDO_LIB UNDO_CONFIG=$work/undo.conf "$@"; }

out=$(confrun "$bin" config)
[[ $(confrun "$bin" config path) == "$work/undo.conf" ]] \
    && ok "config path names the file" || no "config path names the file"
grep -qE '^  keep +3 +file line 2' <<<"$out" \
    && ok "a value from the file is reported with its line" || no "a value from the file is reported with its line"
grep -qE '^  max_store +6.0 MiB +file line 3' <<<"$out" \
    && ok "and a size keeps its suffix semantics" || no "and a size keeps its suffix semantics"
grep -qE '^  data_dir +'"$store1"' +file line 4' <<<"$out" \
    && ok "and a path" || no "and a path"
grep -qE '^  default_ignore +on +default' <<<"$out" \
    && ok "an unset key keeps its default" || no "an unset key keeps its default"
confrun "$bin" config --sh | grep -qx "export UNDO_KEEP='3'" \
    && ok "config --sh prints what a hook should export" || no "config --sh prints what a hook should export"
confrun "$bin" config --fish | grep -qx "set -gx UNDO_KEEP '3'" \
    && ok "config --fish prints fish syntax" || no "config --fish prints fish syntax"

c=$(fresh)
printf 'one\n' >"$c/a.txt"
( cd "$c" && confrun "$bin" run -- sh -c 'rm a.txt' ) >/dev/null 2>&1
# inside [[ ]] there is no pathname expansion, so the glob goes through echo
[[ -n $(echo "$store1"/sessions/*/journal) && -s $(echo "$store1"/sessions/*/journal) ]] \
    && ok "nothing exported: a command records where the file says" || no "nothing exported: a command records where the file says"
( cd "$c" && confrun "$bin" -y ) >/dev/null 2>&1
[[ $(cat "$c/a.txt" 2>/dev/null) == one ]] && ok "and undo reads the same place" || no "and undo reads the same place"

# the file reaches the shim, not only the CLI: max_bytes belongs to the shim
small=$work/conf-small
cat >"$work/small.conf" <<EOF
data_dir = $small
shim = $lib
max_bytes = 4K
EOF
smallrun() { env -u UNDO_DATA_DIR -u UNDO_LIB UNDO_CONFIG=$work/small.conf "$@"; }
c=$(fresh)
head -c 8192 /dev/zero >"$c/big"
printf 'x\n' >"$c/small"
( cd "$c" && smallrun "$bin" run -- sh -c 'printf tiny > big; printf tiny > small' ) >/dev/null 2>&1
j=$(ls "$small"/sessions/*/journal 2>/dev/null | head -1)
# the small file is backed up, the big one is journalled as lost rather than
# copied: the shim never silently ignores something it could not keep
[[ -n $j ]] && grep -qE '^mod[[:space:]].*/small' "$j" && grep -qE '^lost[[:space:]].*/big' "$j" \
    && ok "max_bytes from the file stops the shim backing a big file" \
    || no "max_bytes from the file stops the shim backing a big file"
[[ $(wc -c <"$c/big") == 4 ]] && ok "while the write itself still went through" || no "while the write itself still went through"

UNDO_CONFIG=$work/undo.conf UNDO_KEEP=9 "$bin" config | grep -qE '^  keep +9 +env UNDO_KEEP' \
    && ok "the environment still wins over the file" || no "the environment still wins over the file"

printf 'keep = 3\nkeeep = 4\n' >"$work/bad.conf"
if UNDO_CONFIG=$work/bad.conf "$bin" config >/dev/null 2>"$work/bad.err"; then
    no "a typo is refused"
else
    ok "a typo is refused"
fi
grep -q 'bad.conf:2: unknown key .keeep.' "$work/bad.err" \
    && ok "with the file, the line and the key" || no "with the file, the line and the key"
UNDO_CONFIG=$work/bad.conf "$bin" config check >/dev/null 2>&1 \
    && no "config check fails on it" || ok "config check fails on it"

new=$work/new.conf
UNDO_CONFIG=$new "$bin" config init >/dev/null 2>&1 \
    && ok "config init writes the template" || no "config init writes the template"
grep -q '^# keep = 30' "$new" && ok "the template is all comments" || no "the template is all comments"
UNDO_CONFIG=$new "$bin" config init >/dev/null 2>&1
[[ $? -eq 1 ]] && ok "and refuses to overwrite" || no "and refuses to overwrite"
UNDO_CONFIG=$new "$bin" config init --quiet >/dev/null 2>&1 \
    && ok "--quiet on an existing file is not an error" || no "--quiet on an existing file is not an error"
UNDO_CONFIG=$new "$bin" config check >/dev/null 2>&1 \
    && ok "and the template parses" || no "and the template parses"
UNDO_CONFIG=$new "$bin" config --sh >/dev/null 2>&1 \
    && ok "and it exports cleanly" || no "and it exports cleanly"

echo "== the hook reads the settings file =="
home=$work/home
mkdir -p "$home/.config/undo"
printf 'keep = 4\ndata_dir = %s\nshim = %s\nignore = build\n' "$work/hook-store" "$lib" \
    >"$home/.config/undo/undo.conf"
hook_out=$(cd "$work" && env -u UNDO_DATA_DIR -u UNDO_LIB -u UNDO_KEEP -u UNDO_CONFIG \
    -u UNDO_IGNORE -u XDG_CONFIG_HOME HOME=$home "PATH=$(dirname "$bin"):$PATH" \
    bash -c 'source "$1"; printf "%s|%s|%s\n" "$UNDO_DATA_DIR" "$UNDO_KEEP" "${UNDO_IGNORE-}"' _ \
    "$here/shell/undo.bash" 2>/dev/null)
[[ $hook_out == "$work/hook-store|4|build" ]] \
    && ok "sourcing the hook with nothing exported picks up all three" \
    || no "sourcing the hook with nothing exported picks up all three (got $hook_out)"
cat >"$work/undo.conf" <<EOF
# a settings file, the way a dotfiles manager would carry it
keep = 3
max_store = 6M
data_dir = $store1
shim = $lib
EOF

echo "== capture_shell re-execs once =="
home2=$work/home2
mkdir -p "$home2/.config/undo"
cp "$here/shell/undo.bash" "$home2/.bashrc"
# The point of the re-exec is the shell's *own* work: a redirection done by a
# builtin, with no child process to preload. So the test is a builtin
# redirect, and the difference is whether it reaches the journal. A loop
# would hang instead of answering, which is why every run is timed.
builtin_redirect() { # $1 = capture_shell setting; prints that store's journal
    printf 'data_dir = %s\nshim = %s\ncapture_shell = %s\n' \
        "$work/capture-$1" "$lib" "$1" >"$home2/.config/undo/undo.conf"
    rm -rf "$work/cap-$1"
    mkdir -p "$work/cap-$1"
    (
        cd "$work/cap-$1" &&
            printf 'printf x > builtin.txt\nexit\n' |
            timeout -k 1 20 env -u UNDO_CONFIG -u UNDO_LIB -u UNDO_DATA_DIR -u UNDO_KEEP \
                -u UNDO_IGNORE -u UNDO_SESSION -u XDG_CONFIG_HOME -u LD_PRELOAD HOME=$home2 \
                "PATH=$(dirname "$bin"):$PATH" script -qec "bash -i" /dev/null >/dev/null 2>&1
    )
    cat "$work"/capture-"$1"/sessions/*/journal 2>/dev/null
}
if command -v script >/dev/null 2>&1; then
    cap=$(builtin_redirect on)
    [[ $cap == *builtin.txt* ]] \
        && ok "capture_shell records what the shell's own builtin wrote" \
        || no "capture_shell records what the shell's own builtin wrote (got '$cap')"
    cap=$(builtin_redirect off)
    [[ -z $cap ]] \
        && ok "and without it a builtin redirect is not captured" \
        || no "and without it a builtin redirect is not captured (got '$cap')"
else
    echo "skip  capture_shell needs script(1) to give it a terminal"
fi

echo "== install and uninstall =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/install-store
c=$(fresh)
printf 'gone\n' >"$c/i1.txt"
run "$c" 'rm i1.txt'
p=$work/prefix
ihome=$work/install-home
mkdir -p "$ihome"
env -u UNDO_CONFIG HOME="$ihome" XDG_CONFIG_HOME="$ihome/.config" \
    "$here/install.sh" --prefix "$p" --no-build --bin "$bin" --lib "$lib" >/dev/null 2>&1 \
    && ok "install.sh installs" || no "install.sh installs"
[[ -r $ihome/.config/undo/undo.conf ]] \
    && ok "and writes the settings template" || no "and writes the settings template"
[[ -x $p/bin/undo && -r $p/lib/undo/libundo.so && -r $p/share/undo/undo.bash ]] \
    && ok "binary, shim and hooks land in the prefix" || no "binary, shim and hooks land in the prefix"
[[ -r $p/share/bash-completion/completions/undo && -r $p/share/fish/vendor_completions.d/undo.fish ]] \
    && ok "completions land in the prefix" || no "completions land in the prefix"
"$p/bin/undo" --version >/dev/null 2>&1 && ok "the installed binary runs" || no "the installed binary runs"
env -u UNDO_LIB "$p/bin/undo" doctor 2>/dev/null | grep -q "shim $p/lib/undo/libundo.so" \
    && ok "it finds the shim next to itself" || no "it finds the shim next to itself"
"$p/bin/undo" uninstall -n 2>/dev/null | grep -q "would remove" \
    && ok "uninstall --dry-run lists what it would remove" || no "uninstall --dry-run lists what it would remove"
[[ -x $p/bin/undo ]] && ok "and removes nothing" || no "and removes nothing"
"$p/bin/undo" uninstall -y >/dev/null 2>&1 && ok "uninstall runs" || no "uninstall runs"
[[ -z $(find "$p" -type f 2>/dev/null) ]] && ok "every installed file is gone" || no "every installed file is gone"
[[ -d $UNDO_DATA_DIR/sessions ]] && ok "the session store survives an uninstall" || no "the session store survives an uninstall"
[[ -r $ihome/.config/undo/undo.conf ]] && ok "and so do your settings" || no "and so do your settings"
export UNDO_DATA_DIR=$old_store

echo "== bash completion =="
if bash "$here/completions/undo.bash" >/dev/null 2>&1; then
    ok "the completion file sources cleanly"
else
    no "the completion file sources cleanly"
fi
reply=$(bash -c 'source "$1/completions/undo.bash"; COMP_WORDS=(undo res); COMP_CWORD=1; _undo; printf "%s" "${COMPREPLY[@]}"' _ "$here")
[[ $reply == restore ]] && ok "it completes a subcommand (undo res -> $reply)" || no "it completes a subcommand (got $reply)"
reply=$(bash -c 'source "$1/completions/undo.bash"; COMP_WORDS=(undo gc --); COMP_CWORD=2; _undo; printf "%s " "${COMPREPLY[@]}"' _ "$here")
[[ $reply == *--auto* ]] && ok "and a flag of a subcommand" || no "and a flag of a subcommand (got $reply)"
reply=$(bash -c 'source "$1/completions/undo.bash"; COMP_WORDS=(undo checkpoint --t); COMP_CWORD=2; _undo; printf "%s" "${COMPREPLY[@]}"' _ "$here")
[[ $reply == --ttl ]] && ok "and a checkpoint ttl" || no "and a checkpoint ttl (got $reply)"

echo "== shell =="
old_store=$UNDO_DATA_DIR
export UNDO_DATA_DIR=$work/shell-store
c=$(fresh)
printf 'x\n' >"$c/s1.txt"
# a pty, because an interactive shell without a terminal stops on job control
if command -v script >/dev/null 2>&1; then
    ( cd "$c" && printf 'rm s1.txt\nexit\n' | timeout -k 1 20 script -qec \
        "SHELL=/bin/bash UNDO_HOOK_FILE=$here/shell/undo.bash $bin shell" /dev/null ) \
        </dev/null >/dev/null 2>&1
    ( cd "$c" && "$bin" list ) | grep -q "rm s1.txt" && ok "undo shell captures without touching your rc" || no "undo shell captures without touching your rc"
    [[ ! -e $c/s1.txt ]] && ok "and the command really ran" || no "and the command really ran"
else
    echo "skip  undo shell needs script(1) to give it a terminal"
fi
( cd "$c" && SHELL=/bin/bash "$bin" shell ) </dev/null >/dev/null 2>&1
[[ $? -eq 2 ]] && ok "no terminal means no interactive shell, not a hang" || no "no terminal means no interactive shell, not a hang"
printf 'y\n' >"$c/s2.txt"
( cd "$c" && SHELL=/bin/bash "$bin" shell -c 'rm s2.txt' ) </dev/null >/dev/null 2>&1
( cd "$c" && "$bin" list ) | grep -q "rm s2.txt" && ok "undo shell -c is one captured command" || no "undo shell -c is one captured command"
export UNDO_DATA_DIR=$old_store

echo
if [[ $fails -eq 0 ]]; then
    echo "all tests passed"
else
    echo "$fails test(s) failed"
    exit 1
fi
