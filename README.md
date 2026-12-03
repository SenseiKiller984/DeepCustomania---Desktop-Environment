# NeonTV

**A channel-grid desktop environment for Linux.** Your apps, windows and system tools live on a 4×3 grid of animated 16:9 channel tiles with live previews. A built-in Homebrew Store installs from the Arch repos, the AUR, Flatpak or apt. Everything is configurable, and every change applies live without a restart.

> All five planned phases are complete: the core daemon, live configuration, IPC, package engine and CLI; the Wayland compositor with the channel grid; the themed shell; the Homebrew Store, Options and Storage channels; a full session you can log in to; and the living-room layer — side-by-side screens, an on-screen keyboard, IR-pointer remotes, a start-up health check, a message board, avatars, a mixer and power management. See the [roadmap](DOCS.md#16-roadmap).

## What works today

* **`neontvd`**, the core daemon: JSON-RPC 2.0 over a UNIX socket, event subscriptions with topic and config-path filters, routing to component providers, and process spawning.
* **Live configuration**: more than 300 documented keys. Every key is validated before it applies, files are hot-reloaded through inotify, and a broken edit is rejected while the running configuration stays. Saves from the CLI keep your comments.
* **Six modes** (`classic`, `store`, `barebones`, `advanced`, `expert`, `custom`) as editable profiles, with inheritance and per-subtree composition, switched live.
* **Package engine**: pacman, AUR (RPC search plus paru/yay builds with a mandatory PKGBUILD review), apt and Flatpak, behind one API with queued jobs and parsed progress.
* **`neontvctl`**: get and set any key, switch modes, swap theme and icon packs, search and install packages, watch events, or open a raw JSON-RPC console.
* **`neontv-compositor`**: a Wayland compositor (smithay) that routes every window into a channel and draws the 4×3 grid of 16:9 tiles with live, scaled previews. A channel opens by zooming its tile to full screen; pages slide; tiles react to hover with spring motion. It also handles keyboard navigation, hotkeys (with chords and per-mode bindings) and dialogs as overlays, plus layer-shell bars and X11 apps through xwayland-satellite. It runs on a real session (DRM/KMS), nested in another desktop, or headless for tests and screenshots, and every grid and theme setting applies live.
* **Themed shell**: rounded nine-slice tile frames with hover glow, icons from icon packs, tile labels, a clock, Options/Storage corner buttons, a theme background with drifting particles and a themed pointer. Theme packs (TOML or XML: palette, fonts, frames, buttons, backgrounds, cursor, sounds, music) and icon packs install with one command and swap live. NeonTV ships its own original `neon-default` pack.
* **Telemetry**: the System Monitor tile graphs CPU and memory and opens into a full dashboard (cores, GPU, temperatures, network, disk). The Advanced and Expert modes add per-app CPU/memory strips on tiles and a row of metric chips with frame time, IPC rate and FPS.
* **Bare Bones console**: a TTY-style overlay with the live bus traffic and a prompt that runs any IPC method.
* **`neontv-sound`**: interface sounds for hover, open, back, page flips, mode switches and package jobs, per-scene background music with cross-fades and ducking, and the Audio Visualizer's live spectrum of whatever the system plays.
* **Gamepads** drive the pointer (deadzone, response curve, scroll stick, remappable buttons).
* **`neontv-store`**, the Homebrew Store channel: search the repos, the AUR and Flathub, browse by category, read an AUR package's PKGBUILD before it builds, and install, update or remove with live progress. It follows the theme live.
* **Options** (`neontv-settings`): pages of items that edit every setting, live and saved — theme and icon packs with accent colours, modes, sounds, input, gamepad, hotkeys, displays and more.
* **Storage** (`neontv-files`): a file manager with places, removable drives (udisks), grid and list views, background copy and move, rename, new folders, archive extraction and the freedesktop trash.
* **Shader backgrounds**: GLSL fragment shaders behind the grid on GPU renderers, hot-reloaded, with the palette and pointer as inputs (the built-in pack ships one).
* **NeonDisplays**: arrange screens side by side by dragging them in Options (or mirror them), with resolution, refresh rate, rotation, fractional scaling (wp-fractional-scale-v1) and a channel per extra screen; night light through wlr-gamma-control with a schedule.
* **Capture and tablets**: ext-image-copy-capture (screens and single windows) and dmabuf screencopy for fast recorders, plus drawing tablets (tablet-v2).
* **NeonKeys**: an on-screen keyboard for the sofa, used with any pointer, and the compositor's input method (text-input-v3) so it comes up by itself in text fields.
* **Input methods**: Fcitx5, IBus and third-party on-screen keyboards (input-method-v2, virtual-keyboard) compose CJK and other scripts in any text-input-v3 application, with candidate popups at the text cursor; `input.ime` starts one with the session.
* **NeonRemote**: IR-pointer remotes (paired over Bluetooth in Options; the kernel's hid-wiimote driver) point at the screen through a sensor bar, with roll correction, calibration, a gyro air-mouse fallback, gestures (tilt, shake, flick) and every button mappable.
* **Moving tiles and preview cards**: hold a tile (or A+B on a remote) and drag it to a new slot; activating a tile first shows its NeonPreview card with Start and Menu and the channel's own jingle.
* **NeonBoot**: the start-up logo and sound, then live checks that everything started (service, configuration, screens, controls, sound, start-up programs, storage, battery) with a verdict, a notice and "Press A to continue".
* **NeonBoard and NeonAvatar**: a message board behind the bottom-right button — a calendar, memos, system notices and how long each channel was used each day — and profiles with avatars built part by part, a "Who's here?" picker and the active profile on the grid.
* **NeonMixer and NeonPower**: outputs, microphones and per-app volume through PipeWire/PulseAudio, media keys for any MPRIS player with an on-screen display; the battery on the grid, power profiles, lid actions and low-battery handling.
* **A real session**: `neontv-session` for display managers and TTYs, an administrator password prompt (polkit agent), screen lockers (ext-session-lock), idle dimming/blanking/suspend, screenshots and screen recording (wlr-screencopy), several screens (mirrored, per-screen mode/scale/rotation), and an Arch `PKGBUILD`.

## Quick start

```bash
cargo build --release
./target/release/neontvd &
alias ntv=./target/release/neontvctl

ntv mode list
ntv config set grid.columns 5            # applies instantly
ntv mode set expert                      # telemetry, IPC monitor, FPS overlay
ntv theme list
ntv theme install ./my-theme.tar.zst --activate   # swaps live
ntv config set theme.overrides.accent '#00e5ff'
ntv telemetry --watch
ntv subscribe config.changed mode        # watch changes from another terminal
ntv pkg search dolphin emulator
ntv pkg install aur:dolphin-emu          # shows the PKGBUILD first
ntv config save                          # write live changes to ~/.config/neontv/neontv.toml

# A whole session: pick "NeonTV" in your display manager after `sudo make install PREFIX=/usr`,
# or run neontv-session from a TTY. To try pieces by hand instead:
# The compositor: nested in your current desktop, or from a TTY with --backend udev
# (it starts neontv-sound itself; put target/release on PATH so channels find neontv-store)
PATH=$PWD/target/release:$PATH ./target/release/neontv-compositor --backend winit --exec foot
ntv call channel.open '{"channel": "store"}'
ntv call channel.open '{"channel": "settings"}'   # Options
ntv config set theme.background.kind shader       # GPU backends: the built-in aurora shader…
ntv config set theme.background.shader backgrounds/aurora.frag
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
  neontv-assets    theme and icon packs, rasterising, text, the asset engine (+ built-in pack)
  neontv-telemetry /proc and /sys sampling
  neontv-compositor  the Wayland compositor (smithay): udev, winit and headless backends
  neontv-sound     sound effects, music, visualiser feed
  neontv-ui        shared Slint components for the channel apps
  neontv-store     the Homebrew Store channel (Slint)
  neontv-settings  the Options channel (Slint)
  neontv-files     the Storage channel (Slint)
  neontv-board     the NeonBoard channel (Slint)
  neontv-polkit    polkit authentication agent and password prompt
  neontv-session   session launcher (display managers, TTYs)
  neontvctl        CLI
data/neontv.desktop  wayland-sessions entry
data/70-neontv-remote.rules  udev rule: the user at the seat may read paired remotes
packaging/arch/PKGBUILD
data/neontv.toml   annotated default configuration (generated)
DOCS.md            full reference: config keys, IPC methods and events, theme and icon pack formats
```

## Documentation

[DOCS.md](DOCS.md) covers the architecture, the compositor and shell, the configuration engine, every configuration key, the IPC protocol with every method and event, the package engine and Store, the sound service, `neontvctl`, the theme and icon pack formats (shaders included), the Options, Storage and NeonBoard channels, profiles, the mixer and power, and the session, polkit prompt and packaging.

Building needs Rust 1.89 (1.95 for the Slint apps) and the system libraries listed in [DOCS.md §3](DOCS.md#3-building-and-running).

## License

GPL-3.0-or-later.
