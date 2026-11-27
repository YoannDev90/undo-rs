PREFIX ?= $(HOME)/.local
DESTDIR ?=
CARGO ?= cargo

.PHONY: all build test e2e install clean

all: build

build:
	$(CARGO) build --release

test:
	$(CARGO) test
	$(CARGO) build
	bash tests/e2e.sh

e2e: build
	UNDO_BIN=$(CURDIR)/target/release/undo \
	UNDO_LIB=$(CURDIR)/target/release/libundo.so \
	bash tests/e2e.sh

install: build
	install -Dm755 target/release/undo $(DESTDIR)$(PREFIX)/bin/undo
	install -Dm755 target/release/libundo.so $(DESTDIR)$(PREFIX)/lib/undo/libundo.so
	install -Dm644 shell/undo.bash $(DESTDIR)$(PREFIX)/share/undo/undo.bash
	install -Dm644 shell/undo.zsh $(DESTDIR)$(PREFIX)/share/undo/undo.zsh
	install -Dm644 shell/undo.fish $(DESTDIR)$(PREFIX)/share/undo/undo.fish
	@echo
	@echo "add the line for your shell to its rc:"
	@echo "  zsh   source $(PREFIX)/share/undo/undo.zsh"
	@echo "  bash  source $(PREFIX)/share/undo/undo.bash"
	@echo "  fish  source $(PREFIX)/share/undo/undo.fish"
	@echo
	@echo "then open a new terminal and run: undo doctor"

clean:
	$(CARGO) clean
