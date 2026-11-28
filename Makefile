PREFIX ?= $(HOME)/.local
DESTDIR ?=
CARGO ?= cargo

.PHONY: all build test e2e completions install uninstall clean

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
