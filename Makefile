PREFIX ?= /usr
BINDIR ?= $(PREFIX)/bin
DATADIR ?= $(PREFIX)/share
PAM_DIR ?= /etc/pam.d
GSETTINGS_SCHEMA_DIR ?= $(DATADIR)/glib-2.0/schemas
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
	install -Dm644 packaging/90_foxycat.gschema.override $(DESTDIR)$(GSETTINGS_SCHEMA_DIR)/90_foxycat.gschema.override

install-binary:
	install -Dm755 target/release/foxycat-shell $(DESTDIR)$(BINDIR)/foxycat-shell

install: build install-files install-binary

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/foxycat-shell
	rm -f $(DESTDIR)$(PAM_DIR)/foxycat-lock
	rm -f $(DESTDIR)$(GSETTINGS_SCHEMA_DIR)/90_foxycat.gschema.override
