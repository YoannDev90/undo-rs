#!/usr/bin/env bash
# The install path on a machine that has nothing: bootstrap.sh.
#
#   tests/bootstrap.sh
#
# Two halves. The first is a dry run against each package manager, which says
# exactly what would run and cannot touch this machine. The second runs it for
# real in Alpine and in Debian containers: `apk` and `apt-get` are the two that
# disagree most about flags, and the point of the script is that neither has to
# be guessed. Needs docker and network for the containers; the dry run needs
# neither.
set -u

here=$(cd "$(dirname "$0")/.." && pwd)
cd "$here" || exit 1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM
ok=0
failed=0
skipped=0

ok() {
    printf 'ok   %s\n' "$1"
    ok=$((ok + 1))
}
no() {
    printf 'FAIL %s\n' "$1"
    failed=$((failed + 1))
}
skip() {
    printf 'skip %s\n' "$1"
    skipped=$((skipped + 1))
}
die() {
    printf 'bootstrap.sh test: %s\n' "$*" >&2
    exit 2
}

bs=$here/bootstrap.sh
[ -x "$bs" ] || die "no $bs"

run_dry() {
    sh "$bs" --dry-run "$@" 2>&1
}

# ------------------------------------------------------- what it would run

echo '== a dry run per package manager =='

# The release path only needs the packages that download, verify and unpack a
# tarball; Rust and a compiler are not on the list, and must not be.
expect_pm() {
    local pm=$1 want=$2 out
    out=$(run_dry --pm "$pm" --version v0.1.0)
    case $out in
    *"$want"*) ok "$pm installs with '$want'" ;;
    *) no "$pm should install with '$want'; got: $(printf '%s' "$out" | tr '\n' '|')" ;;
    esac
    case $out in
    *cargo* | *rustup*) no "$pm must not install Rust for a release" ;;
    *) ok "$pm leaves Rust alone for a release" ;;
    esac
    case $out in
    *'install.sh --version v0.1.0'*) ok "$pm hands off to install.sh --version" ;;
    *) no "$pm does not hand off to install.sh" ;;
    esac
}

expect_pm apt 'apt-get install -y --no-install-recommends curl ca-certificates tar coreutils'
expect_pm dnf 'dnf install -y --setopt=install_weak_deps=False curl'
expect_pm yum 'yum install -y curl'
expect_pm pacman 'pacman -S --needed --noconfirm curl'
expect_pm zypper 'zypper --non-interactive install --no-recommends curl'
expect_pm xbps 'xbps-install -Sy curl'

# musl links the unwinder dynamically, so Alpine has to get libgcc with the
# rest; a glibc machine must not be told it needs it.
out=$(run_dry --pm apk --version v0.1.0)
case $out in
*libgcc*) ok 'Alpine installs libgcc, which the musl binary needs' ;;
*) no 'Alpine should install libgcc' ;;
esac
out=$(run_dry --pm apt --version v0.1.0)
case $out in
*libgcc*) no 'libgcc must not be installed on a glibc machine' ;;
*) ok 'a glibc machine is not told to install libgcc' ;;
esac

echo '== a dry run for a source build =='

out=$(run_dry --pm apt)
case $out in
*build-essential*) ok 'a source build installs a compiler and the headers' ;;
*) no 'a source build should install build-essential on apt' ;;
esac
case $out in
*'install.sh --prefix'*) ok 'a source build hands off to install.sh --prefix' ;;
*) no 'a source build does not hand off to install.sh --prefix' ;;
esac
out=$(run_dry --pm apk)
case $out in
*gcc*musl-dev*) ok 'a source build on Alpine takes gcc and musl-dev' ;;
*) no 'a source build on Alpine should take gcc and musl-dev' ;;
esac

echo '== the flags that stop it =='

out=$(run_dry --pm apk --deps-only)
case $out in
*install.sh*) no '--deps-only must not hand off to install.sh' ;;
*) ok '--deps-only stops after the packages' ;;
esac
if run_dry --pm nonsense >/dev/null 2>&1; then
    no 'an unknown --pm should be refused'
else
    ok 'an unknown --pm is refused'
fi
if out=$(run_dry --pm apt --rust nonsense); then
    no 'an unknown --rust should be refused'
else
    ok 'an unknown --rust is refused'
fi

echo '== piped, with no tree next to it =='

# `curl ... | sh` leaves $0 as `sh`, so there is no install.sh to call and no
# tree to build: the script has to resolve the latest tag and take install.sh
# from it.
out=$(
    cd /tmp || exit 1
    sh -c "cat '$bs' | sh -s -- --dry-run --pm apt --version v0.1.0" 2>&1
)
case $out in
*would\ fetch*install.sh*) ok 'a piped run fetches install.sh from the tag' ;;
*) no "a piped run should fetch install.sh; got: $(printf '%s' "$out" | tr '\n' '|')" ;;
esac
out=$(
    cd /tmp || exit 1
    sh -c "cat '$bs' | sh -s -- --dry-run --pm apt" 2>&1
)
case $out in
*would\ resolve*latest*) ok 'a piped run with no --version goes for the latest release' ;;
*) no "a piped run with no --version should resolve latest; got: $(printf '%s' "$out" | tr '\n' '|')" ;;
esac
case $out in
*Cargo.toml* | *cargo*) no 'a piped run must not try to build a tree that is not there' ;;
*) ok 'a piped run does not look for a source tree' ;;
esac

echo '== the one curl line, end to end =='

# The whole thing against a stand-in for GitHub: /latest redirects the way the
# real one does, the tag serves install.sh, and the release serves a tarball
# staged here. Local, so the flow is tested without a network -- and the log
# of what was asked proves nothing was read from disk instead.
if ! command -v python3 >/dev/null 2>&1; then
    skip 'python3 is needed for the stand-in server, so the curl path is skipped'
elif [ "$(uname -m)" != x86_64 ] || ! ldd --version 2>&1 | grep -qi 'glibc\|gnu libc'; then
    skip 'the curl path serves a tarball for x86_64 gnu, and this host is neither'
elif [ ! -x "$here/target/release/undo" ]; then
    skip 'no build in target/release, so there is no tarball to serve'
else
    net=$work/net
    ver=$("$here/target/release/undo" --version | sed 's/^undo //')
    mkdir -p "$net/tag/v$ver" "$net/dl"
    cp "$here/install.sh" "$net/tag/v$ver/install.sh"
    if sh "$here/packaging/dist.sh" x86_64-unknown-linux-gnu --out "$net/dl/v$ver" \
        --bin "$here/target/release/undo" \
        --lib "$here/target/release/libundo.so" >/dev/null 2>&1; then
        ok 'a release is staged: install.sh under the tag, the tarball under it'
    else
        no 'dist.sh could not stage the tarball for the curl path'
    fi

    cat >"$work/serve.py" <<'PY'
import http.server, os, sys

base, tag, log = sys.argv[1], sys.argv[2], sys.argv[3]


class H(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *a):
        pass

    def reply(self, code, body=b'', headers=()):
        self.send_response(code)
        for k, v in headers:
            self.send_header(k, v)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        if self.command != 'HEAD':
            self.wfile.write(body)

    def do_HEAD(self):
        self.do_GET()

    def do_GET(self):
        path = self.path.split('?')[0]
        with open(log, 'a') as f:
            f.write(path + '\n')
        if path == '/latest':
            self.reply(302, headers=[('Location', '/tag/' + tag)])
            return
        if path == '/nolatest':
            self.reply(404, b'no releases')
            return
        f = os.path.join(base, path.lstrip('/'))
        if os.path.isfile(f):
            self.reply(200, open(f, 'rb').read())
        else:
            self.reply(404, b'not found')


srv = http.server.HTTPServer(('127.0.0.1', 0), H)
with open(log + '.port', 'w') as f:
    f.write(str(srv.server_address[1]))
srv.serve_forever()
PY
    req=$work/req.log
    : >"$req"
    python3 "$work/serve.py" "$net" "v$ver" "$req" &
    server=$!
    for _ in $(seq 1 100); do
        [ -s "$req.port" ] && break
        sleep 0.1
    done
    port=$(cat "$req.port" 2>/dev/null || true)
    if [ -z "$port" ]; then
        no 'the stand-in server did not start'
    else
        prefix=$work/prefix
        out=$(
            cd "$work" || exit 1
            PREFIX="$prefix" \
                UNDO_LATEST_URL="http://127.0.0.1:$port/latest" \
                UNDO_RAW_BASE="http://127.0.0.1:$port/tag/v$ver" \
                UNDO_RELEASE_BASE="http://127.0.0.1:$port/dl" \
                sh -c "cat '$bs' | sh -s -- --no-deps" 2>&1
        )
        rc=$?
        if [ "$rc" = 0 ]; then
            ok 'curl ... | sh installs with no argument at all'
        else
            no "curl ... | sh failed (rc=$rc): $(printf '%s' "$out" | tail -6 | tr '\n' '|')"
        fi
        case $out in
        *"latest release is v$ver"*) ok "the latest tag was resolved from the redirect" ;;
        *) no "the redirect was not followed: $(printf '%s' "$out" | tail -3 | tr '\n' '|')" ;;
        esac
        if got=$("$prefix/bin/undo" --version 2>/dev/null) && [ "$got" = "undo $ver" ]; then
            ok "the installed binary reports undo $ver"
        else
            no "the installed binary does not run: ${got:-no output}"
        fi
        [ -r "$prefix/lib/undo/libundo.so" ] &&
            ok 'the shim went with it, where the manifest says' ||
            no 'the shim is not where install.sh puts it'
        # What the server was asked, in order: the redirect, the script, the
        # tarball. That is the proof this came over the wire.
        for path in /latest "/tag/v$ver/install.sh" "undo-$ver-x86_64-unknown-linux-gnu.tar.gz"; do
            if grep -qF -- "$path" "$req"; then
                ok "it asked for $path"
            else
                no "it never asked for $path"
            fi
        done

        # An explicit tag must not touch /latest at all: that is what makes a
        # pinned install reproducible.
        : >"$req"
        out=$(
            cd "$work" || exit 1
            PREFIX="$prefix" \
                UNDO_LATEST_URL="http://127.0.0.1:$port/latest" \
                UNDO_RAW_BASE="http://127.0.0.1:$port/tag/v$ver" \
                UNDO_RELEASE_BASE="http://127.0.0.1:$port/dl" \
                sh -c "cat '$bs' | sh -s -- --no-deps --version v$ver" 2>&1
        )
        if [ $? = 0 ] && ! grep -qF /latest "$req"; then
            ok 'a pinned --version never asks which release is the latest'
        else
            no "a pinned --version asked for /latest: $(printf '%s' "$out" | tail -3 | tr '\n' '|')"
        fi

        # No releases at all is a real state for this repo, and the answer has
        # to be a sentence, not a stack of curl errors.
        if out=$(
            cd "$work" || exit 1
            PREFIX="$prefix" UNDO_LATEST_URL="http://127.0.0.1:$port/nolatest" \
                sh -c "cat '$bs' | sh -s -- --no-deps" 2>&1
        ); then
            no 'a repo with no releases should be an error'
        else
            case $out in
            *'pass --version'*) ok 'with no release to find, it says to pass --version' ;;
            *) no "the no-release error should mention --version; got: $(printf '%s' "$out" | tail -3 | tr '\n' '|')" ;;
            esac
        fi
        kill "$server" 2>/dev/null || true
    fi
fi

# ------------------------------------------------------------- for real

echo '== for real, in Alpine =='

# A container with no DNS cannot install a package, which is a property of the
# machine running this test, not a bug in bootstrap.sh -- so it is a skip here
# and a failure in CI, where the network is part of what is being tested.
container_net() {
    docker run --rm ${UNDO_DOCKER_ARGS:-} alpine:3.24 \
        sh -c 'wget -q -O- https://dl-cdn.alpinelinux.org/ >/dev/null 2>&1' \
        >/dev/null 2>&1
}

if ! command -v docker >/dev/null 2>&1; then
    skip 'docker is not here, so the container runs are skipped'
elif ! container_net; then
    if [ -n "${CI:-}" ]; then
        no 'the containers cannot reach the network, and CI needs them to'
    else
        skip 'the containers have no network here; retry with UNDO_DOCKER_ARGS="--network host"'
    fi
else
    # No cargo in there, so a source build has to bring Rust with it -- and
    # --rust=none has to refuse rather than build with a toolchain that is not
    # there.
    out=$(docker run --rm ${UNDO_DOCKER_ARGS:-} -v "$here":/src:ro -w /src \
        alpine:3.24 sh ./bootstrap.sh --dry-run 2>&1)
    case $out in
    *sh.rustup.rs*) ok 'Alpine: a source build installs Rust from rustup' ;;
    *) no "Alpine: a source build should offer rustup; got: $(printf '%s' "$out" | tail -3 | tr '\n' '|')" ;;
    esac
    if docker run --rm ${UNDO_DOCKER_ARGS:-} -v "$here":/src:ro -w /src \
        alpine:3.24 sh ./bootstrap.sh --dry-run --rust none >/dev/null 2>&1; then
        no 'Alpine: --rust=none without cargo should refuse'
    else
        ok 'Alpine: --rust=none with no cargo refuses'
    fi

    out=$(docker run --rm ${UNDO_DOCKER_ARGS:-} -v "$here":/src:ro -w /src \
        alpine:3.24 sh ./bootstrap.sh --deps-only --version v0.1.0 2>&1)
    rc=$?
    if [ "$rc" = 0 ]; then
        ok 'Alpine: apk installs the runtime packages'
    else
        no "Alpine: bootstrap.sh failed (rc=$rc): $(printf '%s' "$out" | tail -5 | tr '\n' '|')"
    fi
    # What it claims to have installed, checked from inside the container: the
    # musl binary needs libgcc at run time and busybox does not ship it.
    out=$(docker run --rm ${UNDO_DOCKER_ARGS:-} -v "$here":/src:ro -w /src \
        alpine:3.24 sh -c '
            sh ./bootstrap.sh --deps-only --version v0.1.0 >/dev/null 2>&1 || exit 1
            for p in curl ca-certificates tar coreutils libgcc; do
                apk info -e "$p" >/dev/null 2>&1 || { echo "missing $p"; exit 1; }
            done
            curl --version >/dev/null 2>&1 || { echo "curl does not run"; exit 1; }
            echo ok
        ' 2>&1)
    case $out in
    *ok*) ok 'Alpine: every package it names is really installed, and curl runs' ;;
    *) no "Alpine: $(printf '%s' "$out" | tail -3 | tr '\n' '|')" ;;
    esac
    # Running it twice is what a user does after a failed install.
    out=$(docker run --rm ${UNDO_DOCKER_ARGS:-} -v "$here":/src:ro -w /src \
        alpine:3.24 sh -c '
            sh ./bootstrap.sh --deps-only --version v0.1.0 >/dev/null 2>&1 || exit 1
            sh ./bootstrap.sh --deps-only --version v0.1.0 >/dev/null 2>&1 || exit 1
            echo ok
        ' 2>&1)
    case $out in
    *ok*) ok 'Alpine: a second run is fine' ;;
    *) no "Alpine: a second run failed: $(printf '%s' "$out" | tail -3 | tr '\n' '|')" ;;
    esac

    echo '== for real, in Debian =='

    out=$(docker run --rm ${UNDO_DOCKER_ARGS:-} -v "$here":/src:ro -w /src \
        debian:12 sh ./bootstrap.sh --deps-only --version v0.1.0 2>&1)
    rc=$?
    if [ "$rc" = 0 ]; then
        ok 'Debian: apt-get installs the runtime packages'
    else
        no "Debian: bootstrap.sh failed (rc=$rc): $(printf '%s' "$out" | tail -5 | tr '\n' '|')"
    fi
    out=$(docker run --rm ${UNDO_DOCKER_ARGS:-} -v "$here":/src:ro -w /src \
        debian:12 sh -c '
            sh ./bootstrap.sh --deps-only --version v0.1.0 >/dev/null 2>&1 || exit 1
            command -v curl >/dev/null || { echo "no curl"; exit 1; }
            command -v sha256sum >/dev/null || { echo "no sha256sum"; exit 1; }
            command -v tar >/dev/null || { echo "no tar"; exit 1; }
            echo ok
        ' 2>&1)
    case $out in
    *ok*) ok 'Debian: the tools install.sh --version needs are there' ;;
    *) no "Debian: $(printf '%s' "$out" | tail -3 | tr '\n' '|')" ;;
    esac
    echo '== the whole path: bootstrap, then a real install =='

    # The tarball for this host, served over file:// to a container that has
    # nothing but a base system. That is what a fresh machine does: run
    # bootstrap.sh once, and undo works afterwards.
    target=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')
    if [ "$target" != x86_64-unknown-linux-gnu ]; then
        skip "the container install needs an x86_64 gnu host build, this host is ${target:-unknown}"
    elif [ ! -x "$here/target/release/undo" ]; then
        skip 'no build in target/release, so there is no tarball to serve'
    else
        base=$work/base
        ver=$("$here/target/release/undo" --version | sed 's/^undo //')
        rm -rf "$base"
        mkdir -p "$base"
        if sh "$here/packaging/dist.sh" "$target" --out "$base/v$ver" \
            --bin "$here/target/release/undo" \
            --lib "$here/target/release/libundo.so" >/dev/null 2>&1; then
            ok 'a tarball is staged for the container'
            out=$(docker run --rm ${UNDO_DOCKER_ARGS:-} \
                -v "$here":/src:ro -v "$base":/base:ro -w /src debian:12 sh -c '
                    UNDO_RELEASE_BASE=file:///base \
                        sh ./bootstrap.sh --version '"v$ver"' --prefix /usr/local ||
                        exit 1
                    /usr/local/bin/undo --version
                    test -r /usr/local/lib/undo/libundo.so
                ' 2>&1)
            rc=$?
            if [ "$rc" = 0 ]; then
                ok 'Debian: bootstrap.sh installs the release, and undo runs'
            else
                no "Debian: the install failed (rc=$rc): $(printf '%s' "$out" | tail -6 | tr '\n' '|')"
            fi
            case $out in
            *"undo $ver"*) ok "the installed binary reports undo $ver" ;;
            *) no "the installed binary does not report undo $ver: $out" ;;
            esac
        else
            no 'dist.sh could not stage a tarball'
        fi
    fi
fi

printf '\n%d ok, %d failed, %d skipped\n' "$ok" "$failed" "$skipped"
[ $failed = 0 ]
