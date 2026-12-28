PREFIX ?= /usr
BINDIR ?= $(PREFIX)/bin
DESTDIR ?=
CARGO ?= cargo

.PHONY: all build test install install-binary uninstall

all: build

build:
	$(CARGO) build --release

test:
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --all-targets -- -D warnings
	$(CARGO) test

install-binary:
	install -Dm755 target/release/foxycat-shell $(DESTDIR)$(BINDIR)/foxycat-shell

install: build install-binary

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/foxycat-shell
