TARGET ?= $(shell rustc -vV | sed -n 's/^host: //p')
PREFIX ?= $(HOME)/.local
DESTDIR ?=
CARGO ?= cargo

.PHONY: all build lint test e2e differential completions bootstrap dist release-test musl install uninstall clean assets

all: build

build:
	$(CARGO) build --release

# Needs zsh and fish; the script says so instead of passing quietly.
completions:
	bash tests/completions.sh

# The banner and the two screenshots in the README, rendered from the HTML in
# docs/assets/src with chromium, over the real output of the release build.
assets: build
	./docs/assets/build.py

# The install path for a machine that has nothing: a dry run per package
# manager, then Alpine and Debian for real. The containers need docker and a
# network; an air-gapped sandbox needs UNDO_DOCKER_ARGS="--network host".
bootstrap:
	bash tests/bootstrap.sh

# What CI runs first: formatting, then the lints. Clippy is held at
# `-D warnings`, and the allows in the shim are the three lints that do not
# describe an interposer -- see the head of crates/undo-shim/src/lib.rs.
lint:
	$(CARGO) fmt --check
	$(CARGO) clippy --all-targets --locked -- -D warnings

test:
	$(CARGO) test
	$(CARGO) build
	bash tests/e2e.sh
	bash tests/release.sh

# Journal parity with the C original. Needs its shim: point UNDO_C_SHIM at a
# checkout's shim/undo_shim.c, otherwise the script says so and skips.
differential: build
	UNDO_C_SHIM="$(UNDO_C_SHIM)" sh tests/differential.sh

e2e: build
	UNDO_BIN=$(CURDIR)/target/release/undo \
	UNDO_LIB=$(CURDIR)/target/release/libundo.so \
	bash tests/e2e.sh

# A release tarball for the host, with the checksum install.sh --version
# checks. For another target, build it and call packaging/dist.sh yourself.
dist: build
	sh packaging/dist.sh $(TARGET) \
		--bin target/release/undo --lib target/release/libundo.so

# musl, for real: builds in Alpine, checks the shim is a musl object, and runs
# the suite there. Needs docker. `make musl MUSL_ARGS=--dist` also stages the
# musl tarball.
musl:
	bash tests/musl.sh $(MUSL_ARGS)

# The whole release path offline: stage, download over file://, install.
release-test: build
	UNDO_BIN=$(CURDIR)/target/release/undo \
	UNDO_LIB=$(CURDIR)/target/release/libundo.so \
	bash tests/release.sh

# install.sh is the source of truth: it also writes the manifest that
# `undo uninstall` reads.
install: build
	PREFIX="$(PREFIX)" DESTDIR="$(DESTDIR)" ./install.sh --no-build \
		--bin target/release/undo --lib target/release/libundo.so

uninstall:
	$(DESTDIR)$(PREFIX)/bin/undo uninstall -y

clean:
	$(CARGO) clean
