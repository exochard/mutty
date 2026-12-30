SHELL := /usr/bin/env bash
.PHONY: build check install

PREFIX ?= $(HOME)/.local
CARGO ?= cargo
BIN = $(or $(CARGO_TARGET_DIR),target)/release/mutty
DEST = $(DESTDIR)$(PREFIX)/bin/mutty

# What `mutty --version` tells beside the number: the commit, its day, and
# whether files were changed since. Empty outside a git checkout.
COMMIT := $(shell git describe --always --dirty=+changes --exclude='*' 2>/dev/null)
DAY := $(shell git log -1 --format=%cs 2>/dev/null)
MUTTY_BUILD ?= $(if $(COMMIT),$(COMMIT) $(DAY))

build:
	@echo "Building mutty$(if $(MUTTY_BUILD), at $(MUTTY_BUILD))"
	MUTTY_BUILD="$(MUTTY_BUILD)" $(CARGO) build --locked --release

check:
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --locked --workspace --all-targets -- -D warnings
	$(CARGO) test --locked --workspace --all-targets
	@$(MAKE) --no-print-directory build

install: build
	@old="$$("$(DEST)" --version 2>/dev/null || echo none)"; \
	install -Dm755 "$(BIN)" "$(DEST)" || exit; \
	echo; \
	echo "Installed  $$("$(DEST)" --version)"; \
	echo "Before     $$old"; \
	echo "File       $(DEST), $$(du -h "$(DEST)" | cut -f1)"; \
	[ -n "$(DESTDIR)" ] && exit; \
	found="$$(command -v mutty)"; \
	if [ -z "$$found" ]; then echo "Note       $(PREFIX)/bin is not in PATH, so the command mutty is not found"; \
	elif ! [ "$$found" -ef "$(DEST)" ]; then echo "Note       the command mutty starts another one, $$found"; fi; \
	if pgrep -x mutty >/dev/null 2>&1; then echo "Note       a mutty that is open stays the old one until it is restarted"; fi
