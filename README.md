# NeonTV

**A channel-grid desktop environment for Linux.** Your apps, windows and system tools live on a 4×3 grid of animated 16:9 channel tiles with live previews. A built-in Homebrew Store installs from the Arch repos, the AUR, Flatpak or apt. Everything is configurable, and every change applies live without a restart.

> Phases 1 and 2 of 4 are complete: the core daemon, live configuration, IPC, package engine and CLI, plus the Wayland compositor with the channel grid. The polished visuals (labels, icons, textured frames, theme packs, sounds) and the Store/Options/Storage channels come next. See the [roadmap](DOCS.md#12-roadmap).

## What works today

* **`neontvd`**, the core daemon: JSON-RPC 2.0 over a UNIX socket, event subscriptions with topic and config-path filters, routing to component providers, and process spawning.
* **Live configuration**: more than 300 documented keys across 24 sections. Every key is validated before it applies, files are hot-reloaded through inotify, and a broken edit is rejected while the running configuration stays. Saves from the CLI keep your comments.
* **Six modes** (`classic`, `store`, `barebones`, `advanced`, `expert`, `custom`) as editable profiles, with inheritance and per-subtree composition, switched live.
* **Package engine**: pacman, AUR (RPC search plus paru/yay builds with a mandatory PKGBUILD review), apt and Flatpak, behind one API with queued jobs and parsed progress.
* **`neontvctl`**: get and set any key, switch modes, swap theme and icon packs, search and install packages, watch events, or open a raw JSON-RPC console.
* **`neontv-compositor`**: a Wayland compositor (smithay) that routes every window into a channel and draws the 4×3 grid of 16:9 tiles with live, scaled previews. A channel opens by zooming its tile to full screen; pages slide; tiles react to hover with spring motion. It also handles keyboard navigation, hotkeys (with chords and per-mode bindings) and dialogs as overlays, plus layer-shell bars and X11 apps through xwayland-satellite. It runs on a real session (DRM/KMS), nested in another desktop, or headless for tests and screenshots, and every grid and theme setting applies live.

## Quick start

```bash
cargo build --release
./target/release/neontvd &
alias ntv=./target/release/neontvctl

ntv mode list
ntv config set grid.columns 5            # applies instantly
ntv mode set expert                      # telemetry, IPC monitor, FPS overlay
ntv icon-pack set crt-glow
ntv subscribe config.changed mode        # watch changes from another terminal
ntv pkg search dolphin emulator
ntv pkg install aur:dolphin-emu          # shows the PKGBUILD first
ntv config save                          # write live changes to ~/.config/neontv/neontv.toml

# The compositor: nested in your current desktop, or from a TTY with --backend udev
./target/release/neontv-compositor --backend winit --exec foot
ntv call channel.open '{"channel": "terminal"}'
ntv call grid.home
```

`data/neontv.toml` lists every key with its default and a description.

## Layout

```
crates/
  neontv-proto     wire protocol types, error codes, glob matching
  neontv-ipc       client library
  neontv-config    schema, layered engine, mode profiles, persistence, generated docs
  neontv-pkg       pacman / AUR / apt / Flatpak backends, progress parsing, job runner
  neontv-daemon    neontvd
  neontv-grid      channel grid model: layout, routing, navigation, zoom, easing (no Wayland)
  neontv-compositor  the Wayland compositor (smithay): udev, winit and headless backends
  neontvctl        CLI
data/neontv.toml   annotated default configuration (generated)
DOCS.md            full reference: config keys, IPC methods and events, theme and icon pack formats
```

## Documentation

[DOCS.md](DOCS.md) covers the architecture, the configuration engine, every configuration key, the IPC protocol with every method and event, the package engine, `neontvctl`, and the theme and icon pack formats.

## License

GPL-3.0-or-later.
