PREFIX ?= /usr
BINDIR ?= $(PREFIX)/bin
PAM_DIR ?= /etc/pam.d
DESTDIR ?=
CARGO ?= cargo

.PHONY: all build test install install-files install-binary uninstall

all: build

build:
	$(CARGO) build --release

test:
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --all-targets -- -D warnings
	$(CARGO) test

install-files:
	install -Dm644 packaging/foxycat-lock.pam $(DESTDIR)$(PAM_DIR)/foxycat-lock

install-binary:
	install -Dm755 target/release/foxycat-shell $(DESTDIR)$(BINDIR)/foxycat-shell

install: build install-files install-binary

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/foxycat-shell
	rm -f $(DESTDIR)$(PAM_DIR)/foxycat-lock
