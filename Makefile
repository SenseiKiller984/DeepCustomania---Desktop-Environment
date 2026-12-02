# NeonTV build and install helpers. Cargo does the building; this file adds
# install/uninstall with standard PREFIX/DESTDIR handling for packagers.

PREFIX  ?= /usr/local
DESTDIR ?=
CARGO   ?= cargo
PROFILE ?= release

BINDIR  := $(DESTDIR)$(PREFIX)/bin
DATADIR := $(DESTDIR)$(PREFIX)/share/neontv
DOCDIR  := $(DESTDIR)$(PREFIX)/share/doc/neontv
SESSDIR := $(DESTDIR)$(PREFIX)/share/wayland-sessions
UDEVDIR := $(DESTDIR)$(PREFIX)/lib/udev/rules.d
TARGET  := target/$(if $(filter dev,$(PROFILE)),debug,$(PROFILE))
BINS    := neontvd neontv-session neontv-compositor neontv-sound neontv-store neontv-settings neontv-files neontv-board neontv-polkit neontvctl

.PHONY: all build test check fmt clippy bless install uninstall clean

all: build

build:
	$(CARGO) build --profile $(PROFILE) --locked

test:
	$(CARGO) test --workspace --locked

fmt:
	$(CARGO) fmt --all

clippy:
	$(CARGO) clippy --workspace --all-targets --locked -- -D warnings

check:
	$(CARGO) fmt --all -- --check
	$(MAKE) clippy test

# Regenerate data/neontv.toml and the key reference in DOCS.md from the schema.
bless:
	NEONTV_BLESS=1 $(CARGO) test -p neontv-config --locked

install:
	install -d $(BINDIR) $(DATADIR) $(DOCDIR)
	for b in $(BINS); do install -m755 $(TARGET)/$$b $(BINDIR)/$$b; done
	install -m644 data/neontv.toml $(DATADIR)/neontv.toml.example
	# The built-in packs are compiled in; installing them too makes them
	# easy to copy as a starting point for your own.
	install -d $(DATADIR)/themes $(DATADIR)/icons
	cp -r crates/neontv-assets/builtin/themes/. $(DATADIR)/themes/
	cp -r crates/neontv-assets/builtin/icons/. $(DATADIR)/icons/
	install -m644 DOCS.md README.md $(DOCDIR)/
	# Display managers list Wayland sessions from here.
	install -Dm644 data/neontv.desktop $(SESSDIR)/neontv.desktop
	# NeonRemote: access to paired remotes for the user at the seat.
	install -Dm644 data/70-neontv-remote.rules $(UDEVDIR)/70-neontv-remote.rules

uninstall:
	for b in $(BINS); do rm -f $(BINDIR)/$$b; done
	rm -rf $(DATADIR) $(DOCDIR)
	rm -f $(SESSDIR)/neontv.desktop
	rm -f $(UDEVDIR)/70-neontv-remote.rules

clean:
	$(CARGO) clean
