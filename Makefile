PREFIX ?= $(HOME)/.local
DESTDIR ?=
CARGO ?= cargo

.PHONY: all build test e2e differential completions install uninstall clean

all: build

build:
	$(CARGO) build --release

# Needs zsh and fish; the script says so instead of passing quietly.
completions:
	bash tests/completions.sh

test:
	$(CARGO) test
	$(CARGO) build
	bash tests/e2e.sh

# Journal parity with the C original. Needs its shim: point UNDO_C_SHIM at a
# checkout's shim/undo_shim.c, otherwise the script says so and skips.
differential: build
	UNDO_C_SHIM="$(UNDO_C_SHIM)" sh tests/differential.sh

e2e: build
	UNDO_BIN=$(CURDIR)/target/release/undo \
	UNDO_LIB=$(CURDIR)/target/release/libundo.so \
	bash tests/e2e.sh

# install.sh is the source of truth: it also writes the manifest that
# `undo uninstall` reads.
install: build
	PREFIX="$(PREFIX)" DESTDIR="$(DESTDIR)" ./install.sh --no-build \
		--bin target/release/undo --lib target/release/libundo.so

uninstall:
	$(DESTDIR)$(PREFIX)/bin/undo uninstall -y

clean:
	$(CARGO) clean
