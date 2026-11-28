#!/bin/sh
# bootstrap.sh - install what undo needs on this distribution, then undo.
#
#   ./bootstrap.sh                     build this tree and install into ~/.local
#   ./bootstrap.sh --prefix /usr/local
#   ./bootstrap.sh --version v0.1.0    install that release; no Rust needed
#   ./bootstrap.sh --deps-only         install the packages, stop there
#   ./bootstrap.sh --dry-run           print every command, run none
#
# Distributions: Debian and Ubuntu (apt), Fedora and RHEL (dnf, or yum on 7
# and 8), Arch (pacman), openSUSE (zypper), Alpine (apk), Void (xbps). A
# derivative lands on its parent's branch because the detection reads ID and
# ID_LIKE from /etc/os-release, which every distribution writes. Anything
# else: say --pm and it uses that one.
#
# Two kinds of packages, and the split is the point of this script:
#
#   runtime  curl, ca-certificates, tar, coreutils -- what install.sh --version
#            needs to download, verify and unpack a release. On Alpine also
#            libgcc: the musl binary links the unwinder dynamically and busybox
#            does not bring it along.
#   build    cc and the libc headers, plus Rust if it is missing -- only when
#            building from source, which is what happens without --version.
#
# Rust comes from rustup by default, because a distribution package is often
# too old for edition 2024 and then the build fails somewhere in the middle.
# `--rust=package` asks for the distribution one anyway, `--rust=none` refuses
# to install anything and lets you bring your own.
#
# A package install uses sudo when it is not root, installs only the packages
# named above (no upgrade, no recommends, no cache left behind), and never
# touches the store or your settings: that is install.sh's business, and
# `undo uninstall` reverses it.
set -eu

prefix=${PREFIX:-$HOME/.local}
version=
deps_only=0
dry=0
pm=
rust=rustup

die() {
    printf 'bootstrap.sh: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'SAY'
bootstrap.sh - install what undo needs on this distribution, then undo.

usage:
  bootstrap.sh                     build this tree and install into ~/.local
  bootstrap.sh --prefix DIR        install into DIR instead
  bootstrap.sh --version v0.1.0    install that release; no Rust needed
  bootstrap.sh --deps-only         install the packages, stop there
  bootstrap.sh --dry-run           print every command, run none

options:
  --pm apt|dnf|yum|pacman|zypper|apk|xbps   which package manager to use
  --rust rustup|package|none                where Rust comes from (rustup)
SAY
}

while [ $# -gt 0 ]; do
    case $1 in
    --prefix)
        prefix=${2:?--prefix needs a directory}
        shift 2
        ;;
    --version)
        version=${2:?--version needs a tag such as v0.1.0}
        shift 2
        ;;
    --deps-only)
        deps_only=1
        shift
        ;;
    --dry-run)
        dry=1
        shift
        ;;
    --pm)
        pm=${2:?--pm needs apt, dnf, yum, pacman, zypper, apk or xbps}
        shift 2
        ;;
    --rust)
        rust=${2:?--rust needs rustup, package or none}
        case $rust in
        rustup | package | none) ;;
        *) die "--rust must be rustup, package or none, not $rust" ;;
        esac
        shift 2
        ;;
    -h | --help)
        usage
        exit 0
        ;;
    *) die "unknown option $1" ;;
    esac
done

# A piped script has no directory of its own, and that is fine: only the
# handoff at the end cares, and it checks for install.sh there.
here=$(cd "$(dirname "$0")" 2>/dev/null && pwd -P) || here=.

has() { command -v "$1" >/dev/null 2>&1; }

# ------------------------------------------------------------- which system

# ID_LIKE is what saves a derivative from being unrecognised: it carries the
# parent's names ("ubuntu debian"), so matching it is what makes Mint, Rocky
# and postmarketOS work without naming them one by one.
detect_pm() {
    if [ -n "$pm" ]; then
        printf '%s\n' "$pm"
        return
    fi
    ids=
    if [ -r /etc/os-release ]; then
        ids=$(sed -n 's/^\(ID\|ID_LIKE\)=//p' /etc/os-release |
            tr -d '"' | tr '\n' ' ')
    fi
    for id in $ids; do
        case $id in
        debian | ubuntu | raspbian | devuan | kali | linuxmint | pop)
            printf 'apt\n'
            return
            ;;
        fedora | rhel | centos | rocky | almalinux | ol | amzn)
            if has dnf; then printf 'dnf\n'; else printf 'yum\n'; fi
            return
            ;;
        arch | manjaro | endeavouros | artix | garuda)
            printf 'pacman\n'
            return
            ;;
        opensuse* | sles | sled | suse)
            printf 'zypper\n'
            return
            ;;
        alpine | postmarketos | chimera)
            printf 'apk\n'
            return
            ;;
        void)
            printf 'xbps\n'
            return
            ;;
        esac
    done
    # Nothing in /etc/os-release was recognised: go by what is installed, which
    # is what a container or a stripped image needs.
    for candidate in apt-get:apt dnf:dnf yum:yum pacman:pacman zypper:zypper \
        apk:apk xbps-install:xbps; do
        if has "${candidate%%:*}"; then
            printf '%s\n' "${candidate##*:}"
            return
        fi
    done
    printf 'unknown\n'
}

# musl matters twice: the binary links libgcc_s, and a musl build has to be a
# dynamic one. Ask the libc that runs, not the one installed beside it.
is_musl() {
    v=$(ldd --version 2>&1) || v=
    case $v in
    *musl*) return 0 ;;
    *libc* | *GLIBC* | *glibc*) return 1 ;;
    esac
    # No answer at all (a static busybox ldd, or none): fall back to the
    # loader. A musl-tools install on a glibc machine also drops that file, so
    # this is the second guess, never the first.
    [ -e "/lib/ld-musl-$(uname -m).so.1" ]
}

runtime_packages() {
    printf '%s\n' curl ca-certificates tar coreutils
    if [ "$pm" = apk ] || is_musl; then
        printf '%s\n' libgcc
    fi
}

build_packages() {
    case $pm in
    apt) printf '%s\n' build-essential ;;
    dnf | yum | zypper) printf '%s\n' gcc glibc-devel ;;
    pacman) printf '%s\n' gcc ;;
    apk) printf '%s\n' gcc musl-dev ;;
    xbps) printf '%s\n' base-devel ;;
    esac
}

# ------------------------------------------------------- running commands

# One privileged runner and one per family, so --dry-run can print exactly the
# command that would run, sudo included, instead of a summary of it.
run() {
    if [ "$dry" = 1 ]; then
        printf 'would run: %s\n' "$*"
        return 0
    fi
    printf '+ %s\n' "$*"
    "$@"
}

as_root() {
    if [ "$(id -u)" = 0 ]; then
        run "$@"
    elif has sudo; then
        run sudo "$@"
    elif [ "$dry" = 1 ]; then
        printf 'would run (as root): %s\n' "$*"
    else
        die "need root for: $* (install sudo, or run this as root)"
    fi
}

pm_update() {
    case $pm in
    apt) as_root env DEBIAN_FRONTEND=noninteractive apt-get update ;;
    pacman) as_root pacman -Sy --noconfirm ;;
    zypper) as_root zypper --non-interactive refresh ;;
    esac
}

pm_install() {
    case $pm in
    apt)
        as_root env DEBIAN_FRONTEND=noninteractive \
            apt-get install -y --no-install-recommends "$@"
        ;;
    dnf) as_root dnf install -y --setopt=install_weak_deps=False "$@" ;;
    yum) as_root yum install -y "$@" ;;
    pacman) as_root pacman -S --needed --noconfirm "$@" ;;
    zypper) as_root zypper --non-interactive install --no-recommends "$@" ;;
    apk) as_root apk add --no-cache "$@" ;;
    xbps) as_root xbps-install -Sy "$@" ;;
    esac
}

# ------------------------------------------------------------------- rust

rustup_url=https://sh.rustup.rs

install_rust() {
    case $rust in
    none)
        die "cargo is not installed and --rust=none says not to install it"
        ;;
    package)
        case $pm in
        apt) pm_install cargo rustc ;;
        dnf | yum | zypper) pm_install cargo rust ;;
        pacman) pm_install rust ;;
        apk) pm_install cargo rust ;;
        xbps) pm_install rust cargo ;;
        esac
        ;;
    rustup)
        # Fetched to a file and run, rather than piped into sh: the command is
        # then one line each, and --dry-run can print it.
        script=$(mktemp)
        run curl -fsSL -o "$script" "$rustup_url" ||
            die "could not download $rustup_url"
        # --no-modify-path: this script may be running as root in a container,
        # and silently rewriting a root .profile is not its call to make.
        run sh "$script" -y --profile minimal --no-modify-path
        rm -f "$script"
        PATH="$HOME/.cargo/bin:$PATH"
        export PATH
        if [ "$dry" = 0 ]; then
            printf 'note: ~/.cargo/bin is on PATH for this run only; add it to\n'
            printf '      your shell rc to run cargo yourself\n'
        fi
        ;;
    esac
}

# ------------------------------------------------------------------- go

pm=$(detect_pm)
case $pm in
apt | dnf | yum | pacman | zypper | apk | xbps) ;;
unknown) die "cannot tell which package manager this is; say --pm (apt, dnf, yum, pacman, zypper, apk, xbps)" ;;
*) die "--pm $pm is not one of apt, dnf, yum, pacman, zypper, apk, xbps" ;;
esac

printf 'bootstrap.sh: %s, %s\n' "$pm" "$(uname -m)"

# The packages that come first are the ones that let a release be downloaded at
# all, so they are installed for every mode; the build half is only needed
# when there is something to compile.
pm_update
# shellcheck disable=SC2046  # the list is newline-separated on purpose
pm_install $(runtime_packages)

if [ -z "$version" ]; then
    # shellcheck disable=SC2046
    pm_install $(build_packages)
    if ! has cargo; then
        install_rust
    fi
fi

if [ "$deps_only" = 1 ]; then
    printf '\ndependencies are in place; stopping at --deps-only\n'
    exit 0
fi

# --------------------------------------------------------------- handoff

if [ -n "$version" ]; then
    if [ -x "$here/install.sh" ]; then
        if [ "$dry" = 1 ]; then
            printf 'would run: sh %s/install.sh --version %s --prefix %s\n' \
                "$here" "$version" "$prefix"
            exit 0
        fi
        exec sh "$here/install.sh" --version "$version" --prefix "$prefix"
    fi
    # Piped from curl there is no tree next to this script: take install.sh
    # from the same tag, which is the file that knows how to fetch and check a
    # tarball.
    raw=${UNDO_RAW_BASE:-https://raw.githubusercontent.com/${UNDO_REPO:-YoannDev90/undo-rs}/$version}
    if [ "$dry" = 1 ]; then
        printf 'would fetch %s/install.sh, then run it with --version %s --prefix %s\n' \
            "$raw" "$version" "$prefix"
        exit 0
    fi
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT INT TERM
    curl -fsSL -o "$tmp/install.sh" "$raw/install.sh" ||
        die "could not download $raw/install.sh"
    exec sh "$tmp/install.sh" --version "$version" --prefix "$prefix"
fi

[ -f "$here/Cargo.toml" ] ||
    die "no source tree next to bootstrap.sh; pass --version <tag> to install a release"
if [ "$dry" = 1 ]; then
    printf 'would run: sh %s/install.sh --prefix %s\n' "$here" "$prefix"
    exit 0
fi
exec sh "$here/install.sh" --prefix "$prefix"
