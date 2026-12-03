# NeonTV documentation

NeonTV is a Linux desktop environment built around a **channel grid**: a 4×3 page of animated 16:9 tiles. Each tile is a channel: an application with a live window preview, a launcher, a system monitor, an audio visualiser, or one of the built-in channels (Homebrew Store, Options, Storage). Everything is configurable at runtime, and every change applies live with no restart and no re-login.

> **Status.** All five phases are implemented: the core daemon (`neontvd`), the configuration engine, the IPC protocol, the package engine and `neontvctl`; the Wayland compositor with the channel grid, live previews, focus mode, hotkeys, screen locking, screen capture and several screens; the themed shell with theme and icon packs, GLSL shader backgrounds, telemetry, the Bare Bones console, the gamepad pointer and the sound service; the Homebrew Store, Options and Storage channels; the session itself: the `neontv-session` launcher, a display-manager entry, a polkit password prompt and an Arch `PKGBUILD`; and the living-room layer: extended screens with night light, ext-image-copy-capture and tablets, NeonKeys, NeonRemote, moving tiles and preview cards with jingles, NeonBoot, NeonBoard, NeonAvatar, NeonMixer and NeonPower. Every configuration key below is validated and editable live. See [Roadmap](#16-roadmap).

> **Names and assets.** NeonTV takes inspiration from console channel menus but uses no third-party trademarks, art, sounds or fonts. UI labels are generic (`Options`, `Storage`, `Homebrew Store`). Theme packs are a NeonTV format; users can install any pack they make or obtain.

Contents:

1. [Concepts](#1-concepts)
2. [Architecture](#2-architecture)
3. [Building and running](#3-building-and-running)
4. [Compositor](#4-compositor)
5. [Configuration engine](#5-configuration-engine)
6. [Configuration key reference](#6-configuration-key-reference)
7. [IPC protocol](#7-ipc-protocol)
8. [Package engine (Homebrew Store)](#8-package-engine-homebrew-store)
9. [Sound service](#9-sound-service)
10. [neontvctl](#10-neontvctl)
11. [Theme pack format](#11-theme-pack-format)
12. [Icon pack format](#12-icon-pack-format)
13. [Options channel](#13-options-channel)
14. [Storage channel](#14-storage-channel), and [NeonBoard and NeonAvatar](#14b-neonboard-and-neonavatar)
15. [Session, login and packaging](#15-session-login-and-packaging)
16. [Roadmap](#16-roadmap)

---

## 1. Concepts

| Term | Meaning |
|---|---|
| **Channel** | A tile on the grid. Kinds: `app`, `store`, `settings`, `files`, `monitor`, `visualizer` (`channels.pinned`). Windows are assigned to channels by `app_id`. |
| **Grid page** | `grid.columns × grid.rows` slots (4×3 by default). Pages scroll left and right; they are NeonTV's workspaces. |
| **Focus mode** | A channel opened full screen, zoomed out of its tile (`focus.*`). |
| **Overlay** | A window floating above a channel or the grid: dialogs, transient windows, rules (`windows.*`). |
| **Corner buttons** | Two round buttons at the bottom of the grid, Options (left) and Storage (right) by default. Each invokes any IPC method (`grid.corner_buttons.*`). |
| **Mode** | A named configuration profile layered over your settings and switched live. |
| **Provider** | A component (compositor, shell, …) that registers an IPC namespace; `neontvd` routes calls to it. |

### Modes

| Mode | What it changes |
|---|---|
| `classic` (default) | The channel grid with live previews. |
| `store` | The Homebrew Store is the home surface; previews are paused to save power. |
| `barebones` | TTY overlay, window outlines, raw IPC output; no animation, sound, previews or decorations. |
| `advanced` | The grid with live CPU, GPU, memory and temperature graphs on every tile. |
| `expert` | Inherits `advanced`, adds frame-time graphs, the IPC monitor, traffic logging and an FPS overlay. |
| `custom` | Your own mix. By default: `classic` plus `advanced` telemetry and `barebones` audio. |

Modes are plain data in `[modes.<name>]` (see [5.5](#55-mode-profiles)). Edit them, or add your own.

## 2. Architecture

```
            ┌──────────────────────── neontvd (tokio, single hub task) ────────────────────────┐
 files ───▶ │ inotify ─▶ ConfigEngine (layers, modes, validation, diff) ─▶ events             │
            │ UNIX socket JSON-RPC 2.0 ─▶ dispatch ─▶ config / mode / events / provider / pkg  │
            │ package job queue ─▶ pacman · paru/yay · apt-get · flatpak (one at a time)      │
            └───────────────▲──────────────────▲──────────────────▲───────────────▲──────────┘
                            │                  │                  │               │
        neontv-compositor        neontv-sound        neontv-store · neontv-settings     neontvctl
        (grid, channel, window,  (sound: cues,       neontv-files · neontv-polkit       scripts
         compositor, session,     music, visualiser)  (store, settings, files, polkit:
         telemetry)                                   Slint apps)

 neontv-session starts neontvd and the compositor (which autostarts the rest) and restarts neontvd if it dies.
```

Every component is a separate process that talks to the others only through `neontvd`. A crash in one component never takes down the configuration engine or the others, and any component can be restarted on its own.

| Crate | Kind | Purpose |
|---|---|---|
| `neontv-proto` | lib | Wire types (JSON-RPC 2.0), error codes, method/topic names, glob matching. |
| `neontv-ipc` | lib | Blocking client (calls, subscriptions, provider serving, raw lines) and a background bridge for components with their own event loop. |
| `neontv-config` | lib | Typed schema, layered loader, mode profiles, path edits, diffs, persistence, generated docs. |
| `neontv-pkg` | lib | Package backends (pacman, AUR, apt, Flatpak), progress parsers, job runner. |
| `neontv-daemon` | lib + `neontvd` | The hub: IPC server, live config, hot reload, package jobs, process spawning. |
| `neontv-grid` | lib | The channel grid as plain logic: layout for any output and aspect, window-to-channel routing, navigation, hit testing, focus-mode zoom, easing curves and springs. No Wayland dependency. |
| `neontv-assets` | lib | Theme packs (TOML/XML), icon packs with inheritance, pack install, sound/music resolution; with the `render` feature also SVG/PNG rasterising, text (cosmic-text), drawing primitives and the cached asset engine. |
| `neontv-telemetry` | lib | CPU, core, memory, GPU, temperature, network, disk and per-process sampling from `/proc` and `/sys`; bounded histories. |
| `neontv-compositor` | lib + `neontv-compositor` | The smithay-based Wayland compositor: protocols, textured shell rendering, input, gamepads, hotkeys, telemetry, autostart, IPC provider; udev, winit and headless backends. |
| `neontv-sound` | lib + `neontv-sound` | The sound service: interface cues, background music, the visualiser feed (rodio). |
| `neontv-ui` | lib | Shared Slint pieces for the channel apps: theme palette, buttons, fields, the bus bridge on the Slint event loop. |
| `neontv-store` | lib + `neontv-store` | The Homebrew Store channel (Slint). |
| `neontv-settings` | lib + `neontv-settings` | The Options channel (Slint): every setting, live ([13](#13-options-channel)). |
| `neontv-files` | lib + `neontv-files` | The Storage channel (Slint): the file manager ([14](#14-storage-channel)). |
| `neontv-board` | lib + `neontv-board` | NeonBoard (Slint): the message board ([14b](#14b-neonboard-and-neonavatar)). |
| `neontv-polkit` | lib + `neontv-polkit` | The polkit authentication agent and its password prompt ([15.3](#153-administrator-prompts-polkit)). |
| `neontv-session` | bin `neontv-session` | The session launcher ([15.1](#151-the-session-launcher)). |
| `neontvctl` | bin | Command-line control. |

**Zero-restart rule.** A configuration change becomes a list of leaf-level `config.changed` events. Every component applies changes from those events. `neontvd` applies its own settings live too: log level, socket path (it re-binds and existing connections survive), file watching, IPC limits, package backends.

## 3. Building and running

Requirements: Rust 1.89 or newer (1.95 for the Slint apps: `neontv-store`, `neontv-settings`, `neontv-files`, `neontv-polkit` and their `neontv-ui`) and a C compiler. The compositor also needs the development files of libudev, libinput, libseat, gbm, libdrm, xkbcommon, wayland and pixman, and the sound service those of ALSA:

```bash
sudo pacman -S --needed libinput seatd mesa libxkbcommon wayland pixman alsa-lib fontconfig inter-font   # Arch
sudo apt install libudev-dev libinput-dev libseat-dev libgbm-dev libdrm-dev libxkbcommon-dev libwayland-dev libpixman-1-dev libasound2-dev libfontconfig-dev fonts-inter   # Debian/Ubuntu
```

Running on hardware needs an EGL/GLES driver (Mesa or vendor) and seatd or logind. The default theme uses the Inter font when it is installed and falls back to DejaVu Sans or any sans-serif font. PipeWire and PulseAudio play the shell's sounds through their ALSA plugins.

```bash
cargo build --release          # or: make
cargo test --workspace         # or: make test
sudo make install PREFIX=/usr  # every binary, the wayland-sessions entry, the sample config, the built-in packs and DOCS.md
```

On Arch, `packaging/arch/PKGBUILD` builds a `neontv-git` package ([15.4](#154-packaging)). To log in to NeonTV, pick **NeonTV** in your display manager or run `neontv-session` from a TTY ([15](#15-session-login-and-packaging)).

Run the daemon on its own (normally the session launcher does this):

```bash
neontvd                         # uses $XDG_CONFIG_HOME/neontv/neontv.toml
neontvd --config ./my.toml --socket /tmp/ntv.sock --no-watch
neontvd --print-socket
```

| Environment variable | Effect |
|---|---|
| `NEONTV_CONFIG` | User config file (default `$XDG_CONFIG_HOME/neontv/neontv.toml`). |
| `NEONTV_SOCKET` | Socket path for clients and the daemon (overridden by `ipc.socket_path` in the daemon). |
| `NEONTV_LOG` / `RUST_LOG` | Start-up log filter, beats `general.log_level`. |
| `NEONTV_FAKE_STEP` | Seconds between steps of the test `fake` package backend. |
| `NEONTV_SOUND_SILENT` | Same as `neontv-sound --silent`: resolve and report cues without opening an audio device. |
| `SLINT_BACKEND` | Slint's renderer for the channel apps and the password prompt: `winit-software` forces software rendering (no GPU, or a compositor without dmabuf). |
| `NEONTV_POLKIT_HELPER` | Path of polkit's `polkit-agent-helper-1`, when it is not in a standard place (also used by the tests). |

Processes started through `process.spawn` get `NEONTV_SOCKET` pointing at the running daemon.

## 4. Compositor

`neontv-compositor` is a Wayland compositor built on [smithay](https://github.com/Smithay/smithay). It owns the screen, routes every window into a channel, draws the channel grid with live previews, and handles input and hotkeys. It runs standalone with a local copy of the configuration; when `neontvd` is running it follows configuration changes live and provides the `grid`, `channel`, `window`, `compositor`, `session` and `telemetry` IPC namespaces.

### 4.1 Running it

| Backend | Use | Command |
|---|---|---|
| `udev` | A real session from a TTY: DRM/KMS output, libinput devices, a libseat session (seatd or logind) | `neontv-compositor --backend udev` |
| `winit` | A window inside an existing Wayland or X11 desktop, for development | `neontv-compositor --backend winit` |
| `headless` | Software rendering into memory, for tests, CI and screenshots; input is driven over IPC. Several sizes make several screens (`HEADLESS-1`, `HEADLESS-2`, …) | `neontv-compositor --backend headless --size 1920x1080,1280x1024` |

In a real session `neontv-session` starts it ([15.1](#151-the-session-launcher)). `--backend auto` (the default) picks winit when `WAYLAND_DISPLAY` or `DISPLAY` is set and udev otherwise. Other flags: `--socket-name` (Wayland socket name), `--ipc-socket`, `--no-ipc`, `--config` (used until neontvd answers), `--exec CMD` (repeatable) to start programs once ready, and `--boot` / `--no-boot` to force or skip NeonBoot ([4.1b](#41b-start-up-neonboot); the headless backend skips it unless asked).

### 4.1b Start-up (NeonBoot)

When the session starts (`boot.enabled`), NeonBoot covers every screen. First the NeonTV logo draws itself while the sound service plays its start-up sound (`shell.startup_animation`; any press skips it). Then a screen checks, live, that the desktop came up properly — each line turns green, amber (a warning) or red (a problem) as its answer comes in:

| Check | Fine when | Otherwise |
|---|---|---|
| NeonTV service | neontvd answers | red after `boot.check_timeout_s`: Options, the Store and saving won't work |
| Configuration | neontvd sent it (mode and theme shown) | amber: the files' configuration is used |
| Screens | at least one (size, how many, how they are driven) | red: none found |
| Controls | a keyboard, pointer, touch screen, tablet, gamepad or NeonRemote is connected | amber: none found |
| Sound | the sound service answers (its output shown), or music and sounds are both off | amber: no music or sounds |
| Start-up programs | every `session.autostart` program is running (or finished cleanly) | amber: which one could not start, stopped (and its exit code) or keeps stopping |
| Storage | at least `boot.min_free_gib` free in your home | amber: installs and saving may fail |
| Power | on mains, or the battery is above `boot.min_battery` % or charging | amber: plug in soon |

The verdict follows: **Everything started perfectly.**, or how many warnings and problems there are (each also logged). With the notice (`boot.notice_title`, `boot.notice_text`; empty text hides it) and **Press A to continue**: A on a remote or gamepad, Enter or any key, or a click goes on to the grid (keys pressed while NeonBoot shows go nowhere else). With `shell.press_to_start = false` it goes on by itself shortly after everything passed — but it always waits when something is wrong. The sound service plays `boot_ok` or `boot_problem` with the verdict and `boot_continue` on the way out.

`boot.state` gives the checks, the verdict and the last finished run (with how long it took); `boot.run` runs it again; `boot.continue` goes on (`force` even while checking). `boot.started`, `boot.checked` (the verdict) and `boot.done` are published as events, so the result can be kept or shown elsewhere.

Programs the compositor starts (`--exec`, a channel's `exec`, hotkeys calling `process.spawn`) get `WAYLAND_DISPLAY`, `NEONTV_SOCKET`, `session.env`, and `DISPLAY` when X11 support is running. **X11 applications** run through [xwayland-satellite](https://github.com/Supreeeme/xwayland-satellite) when it is installed (`session.xwayland = "auto"`, the default).

### 4.2 Windows and channels

A window is routed when it first commits, once its `app_id` and title are known. The first rule that applies wins:

1. a `windows.rules` entry matching its `app_id`/`title` globs (it may choose the channel and the presentation);
2. a dialog (a window with a parent) becomes an overlay of its parent's channel (`windows.dialogs_as_overlay`);
3. a pinned channel with the same `app_id` (`foot` goes to the Terminal channel);
4. an existing channel of the same app (`channels.group_by_app`);
5. otherwise a new channel in a free slot (`channels.new_window_slot`, `channels.remember_slots`, up to `channels.max_pages` pages).

Before all of these, windows whose `app_id` matches `windows.prompt_apps` (by default `org.neontv.Polkit`, the password prompt) become **system prompts**: they take no channel, show centred above everything (grid, channels, bars) at their own size with the rest of the screen dimmed, and hold the keyboard and pointer until they close. The shell's own clicks and hotkeys pause meanwhile (virtual-terminal switching still works).

With `channels.auto_assign_windows = false`, or when every slot is taken, the window floats over the focused channel. A channel created for a window disappears with its last window; pinned channels stay.

Focus-mode windows are sized to the focus area (`focus.letterbox` with `display.aspect`) and told they are maximised. Overlays get the `windows.overlay` size; dialogs keep their own size and are centred. Decorations are server-side by default: the grid frames channels and nothing is drawn around focused windows. `windows.decorations = "client"` lets applications draw their own.

### 4.3 The grid

* **Layout:** `grid.columns × grid.rows` tiles of `grid.tile_aspect`, separated by `grid.gap`, inside `grid.margin` of the safe area (`display.aspect`, `display.safe_area_margin`). The corner buttons sit below the grid; page arrows and dots appear when there is more than one page.
* **Live previews:** each channel's main window is drawn scaled into its tile. Previewed windows get frame callbacks at `grid.thumbnail_fps`, windows in focus every frame, and hidden windows once a second, so apps off screen do not render at full rate. `grid.live_previews = false` shows channel art instead.
* **Motion:** a hovered tile grows and lifts (`grid.hover_scale`, `grid.hover_lift`, `animation.transitions.tile_hover`, a spring by default). Pages slide (`page_flip`). Opening a channel zooms its tile to full screen (`channel_open`, `focus.zoom_from_tile`) and closing zooms back (`channel_close`). `animation.enabled` and `animation.speed` apply to all of them.
* **Preview cards (NeonPreview):** activating a tile (click, Enter, a pad's or remote's A) first zooms it to its preview card, with `focus.preview_card` on (the default): a large card showing the channel's running window, or its banner slowly panning, or its icon floating, with a light sweeping across, its title, and **Menu** and **Start** underneath. The grid stays dimly visible behind. The channel's jingle plays ([9](#9-sound-service)). Start (or Enter, A) zooms on from the card into the channel; Menu (or Escape, B) returns to the grid; Left and Right choose between them. `channel.open` — from scripts, hotkeys and corner buttons — opens directly, without a card. A channel on an extended screen opens there.
* **Moving tiles:** hold the pointer button on a tile (`focus.drag_hold_ms`, 450 ms by default; a pad's or remote's A works the same way) to pick it up: it follows the pointer, its slot empties and the slot under it lights up; resting at the left or right edge flips the page. Releasing drops it there, swapping with whatever channel was in that slot. From the keyboard, `grid.grab` (bind it to a key) picks up the selected tile, the arrows move it, Enter drops it and Escape puts it back. Pinned channels' new places are saved to `channels.pinned` in your file.
* **Modes:** Bare Bones draws a wireframe grid in `barebones.outline_color` on `barebones.background`, without previews, outlines the focused window and shows the console ([4.7](#47-bare-bones-console)). Store mode makes `grid.home` open the Store channel. Advanced and Expert show telemetry ([4.8](#48-telemetry)).

### 4.4 Input

On the grid (no window has keyboard focus):

| Input | Action |
|---|---|
| Pointer over a tile or button | Hover emphasis |
| Left click (on release) | Show the channel's preview card, press the corner button, or flip the page (arrows); on a card, Menu or Start |
| Hold on a tile | Pick it up to move it ([4.3](#43-the-grid)) |
| Scroll | Flip pages |
| Arrow keys | Move the selection, across pages; Down from the bottom row reaches the corner buttons |
| Enter, Space | Activate the selection |
| Page Up / Page Down | Flip pages |
| Home | `grid.home` |

In focus mode, keyboard and pointer go to the channel's windows. The back button (`focus.back_button_placement`) returns to the grid, and clicking an overlay raises it.

**Hotkeys** (`hotkeys.bindings`) are matched before anything reaches a window, with chords and per-mode bindings. The compositor runs the methods of its own namespaces (and `process.spawn`, so children inherit the session environment) and forwards everything else (`mode.set`, `config.reload`, …) to `neontvd`. Keyboard layout, options and repeat follow `input.keyboard` live. On the udev backend, libinput devices get the `input.pointer` and `input.touchpad` settings when they appear, and Ctrl+Alt+F1…F12 switch virtual terminals.

**Pointer and touchpad.** On the udev backend every mouse and touchpad gets `input.pointer` / `input.touchpad` when it appears and again whenever they change: speed and acceleration profile (`flat`, `adaptive`, or `custom`: NeonTV's own curve, `input.pointer.accel_curve`, points of hand speed and factor with straight lines between, scaled by the speed setting), natural scrolling and a scroll factor each, left-handed buttons, middle-button emulation; for touchpads also tap to click with its button map, tap-and-drag and drag lock, the click method (button areas or clickfinger), scrolling (two-finger, edge, none), disable-while-typing (palm rejection while you type; libinput rejects palms on its own too) and turning the pad off while a mouse is plugged in.

**Touchpad gestures.** Swipes and pinches with three or more fingers belong to the shell (`input.gestures`): when the fingers lift after travelling at least `threshold`, the direction picks an action — by default three fingers left/right flip pages (left reveals the next), up goes home; four fingers left/right flip pages too and up shows NeonKeys; a three-finger pinch goes home. Actions use the gamepad vocabulary ([4.9](#49-gamepads)) or `call:<method>`. Each recognised gesture is published as `input.gesture`. Two-finger pinches and swipes and hold gestures go to the application under the pointer (zwp_pointer_gestures_v1), so browsers and image viewers zoom. `compositor.gesture` plays one for scripts and tests.

**Keyboard layouts.** `input.keyboard.layout` lists the layouts (`us,de`) and `variant` their variants (`,nodeadkeys`); the first is active at start. `$leader+space` (or `keyboard.next`, `keyboard.set`) switches, and so does any XKB switch key in `options` (`grp:alt_shift_toggle`, …): xkb switches and the compositor notices. Each switch is published (`keyboard.layout`), shown on screen (`layout_osd`), and the active layout's code sits at the top right of the grid while there are several (`show_layout`). NeonKeys follows the letters of the active layout when `keys.layout` is `auto`. The same `options` carry Caps Lock and Ctrl remaps (`ctrl:nocaps`, `caps:escape`, `ctrl:swapcaps`, …), the Compose key (`compose:ralt`) and Alt/Super swaps; `repeat_delay` and `repeat_rate` set key repeat. The Options channel's Keyboard item edits all of this graphically ([13](#13-options-channel)).

### 4.5 Protocols

| Area | Protocols |
|---|---|
| Windows | xdg-shell (toplevels; popups with grabs, so menus close on outside clicks), xdg-decoration, xdg-activation (apps raising themselves: their channel opens with the window on top), the foreign toplevel list (task switchers) |
| Shell clients | wlr-layer-shell (bars, notification daemons, launchers; exclusive keyboard focus) |
| Buffers and scaling | wl_shm, linux-dmabuf (winit and udev backends), viewporter, fractional-scale |
| Outputs | wl_output, xdg-output |
| Clipboard | wl_data_device (drag and drop), primary selection, wlr data-control and ext-data-control (clipboard managers; [4.11a](#411a-clipboard-neonclip)) |
| Text | text-input-v3 (applications), input-method-v2 and virtual-keyboard-v1 (Fcitx5, IBus, on-screen keyboards; [4.10d](#410d-input-methods-fcitx5-ibus)); NeonKeys types through text-input itself |
| Input | cursor-shape, pointer-gestures (two-finger swipes and pinches), pointer constraints and relative pointer (games, emulators, remote desktops), keyboard-shortcuts-inhibit (the focused client gets every key, hotkeys included), tablet-v2 (drawing tablets: proximity, pressure, tilt, distance, rotation, slider, wheel, tip and buttons) |
| Session | ext-session-lock ([4.12](#412-locking-and-idle)), ext-idle-notify, idle-inhibit |
| Colour | wlr-gamma-control ([4.11](#411-screens-neondisplays)) |
| Capture | wlr-screencopy and ext-image-copy-capture with ext-image-capture-source (screens and single windows), into shm or dmabuf buffers ([4.13](#413-screen-capture)) |

Not offered: cursor-image capture sessions (ext-image-copy-capture cursor sessions stop at once; captures can paint the cursor in instead).

### 4.6 Shell visuals

The shell is drawn from the asset engine (`neontv-assets`): every frame, glow, icon, label and background is rasterised once (resvg, tiny-skia, cosmic-text), uploaded as a texture and cached by a content key within `icons.cache_budget_mb`. Changing `theme.pack`, `theme.overrides`, `icons.*`, `fonts.*`, `theme.frame.*`, `theme.background.*` or `cursor.*` produces new keys, so the next frame shows the new look: nothing restarts and no window is touched.

| Element | Source |
|---|---|
| Background | The pack's `[background]` (image, a sprite sheet animated at its `fps × theme.background.speed`, or a GLSL shader) behind everything; `theme.background.kind = "color"` uses `theme.background.color`, `"image"` uses `theme.background.image` with `fit`, and `"shader"` runs `theme.background.shader` ([shaders](#shader-backgrounds)). Drifting particles (`[background.particles]`) while the grid is shown and `theme.background.animate` is on, at up to 30 fps. |
| Tiles | A rounded panel in `surface`, the live preview inset inside the frame's rounded corners, or the channel's icon (or its `banner` image for `preview = "banner"`), then the frame: the pack's nine-slice `frame.image`/`hover_image`, or one drawn from `theme.frame.width`/`radius` in `tile_frame` (hover: `accent`). Hover adds the glow (`theme.frame.glow_radius`, `glow_intensity`) and cross-fades to the hover frame. Empty slots follow `grid.empty_slot`. |
| Labels | Channel titles in `fonts.label` and `tile_label`, per `grid.labels` (`hover`, `always`, `never`) and `grid.label_position` (`inside` on a pill at the bottom of the tile, or `below`). |
| Corner buttons | Round buttons with the icon from `grid.corner_buttons.*.icon` and the label beside them; a pack's `[buttons] options` / `storage` images replace them. Page arrows likewise (`page_prev`, `page_next`). |
| Clock | `grid.clock.format` over `grid.clock.date_format` at `grid.clock.placement`; the separator blinks with `blink_separator` without moving the digits. The compositor redraws when the text changes. |
| Focus mode | The back button (`[buttons] back`, or a round button with `neontv-back`). A channel without a window shows its icon and title; the System Monitor shows a dashboard and the Audio Visualizer a full-screen spectrum. |
| Pointer | On the udev backend, the pack's `[cursor] pointer` at `cursor.size` when `cursor.theme = "neon"`; clients may set their own cursor surface. |

### 4.7 Bare Bones console

In Bare Bones mode (`shell.home = "tty"`) a TTY-style console covers the bottom (`barebones.position`: `bottom`, `top` or `full`) with `barebones.lines` lines in `fonts.mono` and `barebones.text_color` at `barebones.opacity`. With `barebones.show_ipc_traffic` it shows bus events (`<`) and calls made to the compositor (`>`). Typing with no window focused fills the prompt (`barebones.prompt`); Enter runs `namespace.method {json params}`: the compositor's own methods answer at once (`=`), everything else goes through neontvd and its answer appears when it arrives; errors show as `!`. Arrow keys still move the grid selection while the prompt is empty. `compositor.console` reads the console and runs commands over IPC.

### 4.8 Telemetry

The compositor samples the system (`neontv-telemetry`) every `telemetry.sample_interval_ms` while something shows it: `telemetry.enabled` (the Advanced and Expert modes), a System Monitor tile on the visible page, or the System Monitor channel open. Each sample has whole-machine and per-core CPU load, memory and swap, GPU load (drivers that report `gpu_busy_percent`, such as amdgpu), the hottest CPU and GPU temperature sensors (`k10temp`, `coretemp`, `zenpower`, `amdgpu`, …), network and disk throughput, and the CPU and memory of each channel's process tree. Histories hold `telemetry.history_len` points. Values the hardware does not report show as `n/a`.

| Where | What |
|---|---|
| System Monitor tile | CPU and memory graphs (`telemetry.graph_style`: `area`, `line` or `bars`). |
| System Monitor channel | A dashboard: processor, cores, memory and swap, graphics, temperature, network and disk. |
| Tiles (`telemetry.tile_overlay`) | A strip with the channel's process-tree CPU (in cores) and memory, and a CPU graph. |
| Chips (`telemetry.metrics`) | A row of metric chips with sparklines at `telemetry.placement`: `cpu`, `gpu`, `memory`, `temperature` (`telemetry.temperature_unit`), `network`, `disk`, `frame_time`; plus `ipc` (bus messages per second, from `neontv.stats`) with `telemetry.ipc_monitor`, and `fps` with `render.debug.fps_overlay`. |

With `telemetry.enabled` every sample is published as a `telemetry.sample` event. `telemetry.get` returns the latest sample, frame timing, the IPC rate, the pid of each channel and optionally the histories; `neontvctl telemetry --watch` follows them.

### 4.9 Gamepads

With `cursor.gamepad.enabled`, the first pad whose name contains `cursor.gamepad.device` (`auto`: any) drives the pointer: `cursor.gamepad.stick` moves it at up to `speed` logical pixels per second after a radial `deadzone`, shaped by `acceleration` (1 = linear, 2 = fine control near the centre). `scroll_stick` flips grid pages, or scrolls the focused window. `cursor.gamepad.buttons` maps buttons (`south`, `east`, `west`, `north`, `start`, `select`, `mode`, `left_bumper`, `right_bumper`, `left_trigger`, `right_trigger`, `left_thumb`, `right_thumb`, `dpad_*`) to actions: `click`, `secondary_click`, `middle_click` (pressed and released with the button), `back`, `home`, `page_prev`, `page_next`, `up`/`down`/`left`/`right` (grid selection), `activate`, `mode_cycle`, or `call:<method>`. Pads are hot-plugged.

### 4.10 Autostart

The compositor starts `session.autostart` programs once neontvd's configuration has arrived (or after 3 s without neontvd), each after its `delay_ms`, with the session environment. `restart` is `never`, `on_failure` (a non-zero exit) or `always`; a program that exits five times within a minute is given up on. Adding an entry starts it; removing one stops it (SIGTERM); and autostarted programs are stopped when the compositor exits, even on a crash. The default entries start the sound service and the polkit agent ([15.3](#153-administrator-prompts-polkit)). `session.autostart` lists them with their state.

### 4.10b On-screen keyboard (NeonKeys)

NeonKeys is a keyboard drawn by the compositor along the bottom of the primary screen (`keys.height` of it), for the sofa: it is used with the pointer — mouse, gamepad stick, remote, tablet, touch — and appears above everything, password prompts included. Letters follow `keys.layout` (`qwerty`, `qwertz`, `azerty`); `?123` switches to digits and symbols (number fields open there); Shift is for one letter; ◀ ▶ move the cursor; ⌄ hides it.

It is also the compositor's input method (text-input-v3, version 2). Applications that use text-input — GTK, Qt, Firefox, Chromium — say when a text field is focused: with `keys.auto_show = "gamepad"` (the default) the keyboard comes up by itself when the last input came from a gamepad, remote, tablet or touch, `always` whenever a field is focused, `never` only on request; it goes away with the field. They receive typed text as committed strings, so any character works whatever the keyboard layout, and Backspace deletes through the protocol; Enter and the arrows are key presses. Applications may also ask to show or hide it. Everything else receives key presses with US key codes. With `keys.resize_windows`, focused windows shrink to the space above it.

Show it with the gamepad's left stick button (action `keyboard`), a hotkey calling `keys.toggle`, or `keys.show`.

### 4.10c Remotes (NeonRemote)

NeonRemote drives the shell with IR-pointer remotes paired over Bluetooth (the kernel's `hid-wiimote` driver; pair them from the Options channel's NeonRemote item, [13](#13-options-channel)). Point at the screen with the sensor bar in front of it and the pointer follows: the midpoint of the bar's two IR clusters, corrected for how far the remote is rolled (from the dots, or the accelerometer while only one is seen), scaled by `remote.speed` and the calibration, smoothed by `remote.smoothing`. `remote.sensor_bar` says whether the bar sits below or above the screen; `invert_x`/`invert_y` fix a mirrored pointer. Without the bar in view, a remote with the gyro moves the pointer like an air mouse (`remote.pointer`: `auto`, `ir`, `motion`; `motion_speed`).

Buttons run the gamepad actions of [4.9](#49-gamepads) (`remote.buttons`; by default A clicks, B goes back, Home goes home, + and − flip pages, 1 shows NeonKeys, 2 is the secondary click and the pad moves the selection). Hold A and press B over a tile to pick it up; move and let go of A to drop it. `remote.gestures` maps `tilt_left`/`tilt_right` (roll past 50° and hold), `shake` and `flick_up`/`flick_down` to actions too (tilts flip pages by default).

Calibrate with the Options item's *Calibrate pointer* (or `remote.calibrate {"corner": "start"}`): aim at each of the two targets and press A; B cancels. The result is saved as `remote.calibration`; `{"corner": "reset"}` clears it.

The compositor reads the remotes' input devices itself. `data/70-neontv-remote.rules` (installed by `make install` with `PREFIX=/usr`) lets the user at the seat open them; without it NeonRemote uses the session's device access where it can, and the buttons still work through libinput. Key presses libinput also sees from a remote are never typed. `remote.state` lists connected remotes (player, battery, Bluetooth address, whether the bar is in view); `remote.inject` feeds a virtual remote (buttons, IR dots, accelerometer, gyro) for scripts and tests.

### 4.10d Input methods (Fcitx5, IBus)

For Chinese, Japanese, Korean and other scripts typed by composing, and for third-party on-screen keyboards, NeonTV speaks the input-method side of Wayland text input (zwp_input_method_v2, with zwp_virtual_keyboard_v1), bridged to the text-input-v3 that applications use:

- When an application's text field becomes active, the input method is told (`activate`), with the text around the cursor, why it last changed and what kind of field it is (password, number, e-mail…), and again whenever the application reports a change.
- What the input method composes shows in the field as preedit text; what it commits (and the text it deletes around the cursor) goes into the field.
- While a field is active the input method takes the keyboard (its keyboard grab gets the keymap, repeat rate and every key), after NeonTV's own hotkeys; it sends the keys it does not use back through a virtual keyboard. When the field goes away keys go straight to the application again.
- Candidate lists are input-popup surfaces, drawn above the windows just under the text cursor (above it when there is no room below), kept on the screen.

One input method at a time: a second one is told it is unavailable until the first quits. NeonKeys keeps typing through text fields alongside it.

`input.ime.method` starts one with the session and restarts it if it fails: `fcitx5` (`fcitx5 --replace`), `ibus` (`ibus start --type wayland`) or `custom` (`input.ime.command`, which also replaces the default commands). With `input.ime.toolkit_env` (on by default) programs started from NeonTV get `XMODIFIERS`, `QT_IM_MODULE`, `QT_IM_MODULES`, `SDL_IM_MODULE` and `GLFW_IM_MODULE` so toolkits without Wayland input-method support (Qt 5, SDL, GLFW, X11 programs through Xwayland) reach it too; GTK uses text-input directly. `session.env` overrides them. Input methods started another way work the same. `ime.state` reports what is going on; the Options channel has it under Keyboard.

### 4.11 Screens (NeonDisplays)

Every connected display lights up (headless: every `--size`), unless `display.outputs.<connector>.enabled` is off. The **primary** screen (`display.primary`, a connector name such as `HDMI-A-1`; empty: the first one found) carries the channel grid. Each screen takes its mode (`preferred`, `WIDTHxHEIGHT` or `WIDTHxHEIGHT@HZ`, the closest refresh winning), `transform` and `scale` (0: `display.default_scale`) from `display.outputs.<connector>`. Changes apply live, and plugging or unplugging a display re-runs the setup. Clients see each screen as its own `wl_output` with its position (xdg-output), so layer-shell bars and lock screens can use every screen; windows get `wl_surface.enter` and their preferred fractional scale (wp-fractional-scale) from the screen they show on.

`display.layout` chooses how screens work together:

* **`mirror`** (default): every other screen shows the primary's picture, scaled to fit with bars on the short sides.
* **`extend`**: screens sit side by side. A screen with `auto_position` off sits at its `x`/`y` (logical pixels); an automatic primary anchors at (0, 0) and other automatic screens go to the right of everything placed. The pointer moves across them (and stays on them), and the keyboard follows it: on a non-primary screen it goes to that screen's channel or exclusive layer surfaces. Each non-primary screen shows the channel named by `display.outputs.<connector>.channel` full screen — its windows are sized to the screen and keep their grid tile as a live preview, and opening that channel from the grid moves the pointer there — or, without one, the background and a large clock.

**Night light** (`display.night_light`) warms the colours: `temperature` (kelvin, 6500 neutral) `always` while `enabled`, or between `from` and `to` easing over `transition_min` (`schedule = "times"`). It loads gamma ramps into each CRTC on the DRM backend, tints the picture on the nested backend, and records the ramps on the headless one. Tools that speak **wlr-gamma-control** (redshift, gammastep, wlsunset) take over a screen's ramps until they let go; one at a time per screen.

The Options channel's Display item arranges screens graphically ([13](#13-options-channel)); `display.list` and `display.identify` are the IPC side.

### 4.11a Clipboard (NeonClip)

What you copy stays copied when the application closes. When a client sets the clipboard, NeonTV reads every format it offers (up to `clipboard.max_mb` in all; bigger copies stay with their application) and then serves the clipboard itself from that copy, as clipboard managers do — the application sees its copy cancelled, which is normal. `clipboard.primary` does the same for the primary selection (select to copy, middle-click to paste). Selections a password manager marks as secret (`x-kde-passwordManagerHint`) are left alone: never read, kept or listed (`clipboard.ignore_secrets`).

Copies go into a history of `clipboard.history` entries (newest first; a repeated copy moves to the top; pinned copies stay). `$leader+V` opens **NeonClip** over everything: Up and Down (or the pointer) choose, Enter or A makes that copy the clipboard again, Delete removes it, P pins it, Escape closes. Scripts use `clipboard.*`; external clipboard tools (wl-clipboard, cliphist, …) use wlr-data-control or ext-data-control.

### 4.11b Power (NeonPower)

The compositor reads the battery every 10 s (`/sys/class/power_supply`): its charge, whether it charges, time left or to full, and whether the computer is plugged in. It shows at the top right of the grid (`power.show_battery`), with ⚡ while charging. Falling below `power.low_percent` while discharging posts a notice to NeonBoard and shows it on screen; below `power.critical_percent` it posts another and runs `power.critical_action` (hibernate by default).

**Power profiles** (Performance, Balanced, Power Saver) come from power-profiles-daemon on the system bus; switch them in the Options channel's Power item or with `power.profile`, and let `power.profile_on_ac` / `power.profile_on_battery` switch when the plug changes.

**The lid.** Closing it runs `power.lid_close` on battery, `power.lid_close_on_ac` on mains and `power.lid_close_docked` while another screen is connected: `nothing`, `blank` (screens off until input), `lock` (`power.lock_command`, a locker using ext-session-lock), `suspend`, `hibernate` or `poweroff`, or `system` to leave it to logind's settings. In a real session NeonTV holds logind's `handle-lid-switch` inhibitor (through `systemd-inhibit`) while any of them is its own to act on. Suspend, hibernate and power-off use `systemctl`. Idle inhibition ([4.5](#45-protocols)) keeps the screen on while a video plays.

### 4.11c On-screen display

When the volume or the microphone changes from a key, a pad or a remote, or a media key reaches a player, a card at the top of the primary screen shows the level (in the warning colour above 100 %) or the track, and fades after about a second and a half. Low-battery warnings use it too.

### 4.12 Locking and idle

Screen lockers that speak ext-session-lock (swaylock, gtklock, …) lock the session: from the moment a locker asks until it unlocks, only its surface shows and only it gets input, and the locker is told the session is locked once a frame without the session has been drawn. A second locker is refused while the first lives; if a locker crashes the screen stays locked and a new locker can take over. `session.locked` events report it, as does `compositor.state.locked`.

The compositor tracks activity itself. With no input for `session.idle.dim_after_s` it dims the screen, after `blank_after_s` it blanks it, and after `suspend_after_s` it runs `systemctl suspend` (0 disables each; blanking after 10 minutes by default). Any input wakes it; a video player or game holding an idle inhibitor keeps it awake; `session.idle` events report changes. Idle clients (swayidle) get ext-idle-notify, so `swayidle -w timeout 300 swaylock` works as usual.

### 4.13 Screen capture

`compositor.screenshot {"path", "cursor"?, "output"?}` saves a PNG of the primary screen (or the named one) on every backend, upright and with the shader background, by rendering the scene once more into an offscreen buffer.

Clients capture with:

* **wlr-screencopy** (grim, wf-recorder, OBS with wlrobs): whole screens or regions; `copy` (the next frame, at once) and `copy_with_damage` (waits for a change).
* **ext-image-copy-capture** (xdg-desktop-portal backends and newer recorders): sessions on a screen (ext-output-image-capture-source) or on a single window picked from the foreign toplevel list (ext-foreign-toplevel-image-capture-source), which captures exactly that window at its screen's scale, transparent where it is. A session's first frame comes at once, later ones when something changed; sessions announce new constraints when their source changes size and stop when it goes away; `paint_cursors` draws the pointer in.

Both take XRGB8888/ARGB8888 shm buffers everywhere, and dmabufs (rendered into directly, no copy) on the DRM backend, which announces its render device and modifiers. Screens are captured in their buffer orientation with the transform reported, as the protocols specify.

**Tablets.** Drawing tablets (libinput) are announced over tablet-v2 with their tools; tablet-aware applications (GTK, Qt, Krita, Inkscape…) get pressure, tilt and the rest. A tablet maps onto the primary screen; the pen also moves the shell's pointer, and its tip clicks on the grid and the shell's buttons. `compositor.tablet` drives a virtual tablet for automation.

## 5. Configuration engine

### 5.1 Files and precedence

Files are TOML. They are merged in this order, later files winning:

1. Built-in defaults (the annotated copy is `data/neontv.toml`; also printed by `neontvctl config dump --format annotated`).
2. System files `$XDG_CONFIG_DIRS/neontv/neontv.toml` (default `/etc/xdg/neontv/neontv.toml`).
3. The user file `$XDG_CONFIG_HOME/neontv/neontv.toml` (or `$NEONTV_CONFIG`).
4. Drop-ins `conf.d/*.toml` next to the user file, in lexical order (`engine.conf_d`).

You only write the keys you want to change. Tables merge key by key. Arrays and scalars replace the value below them.

### 5.2 Effective configuration

```
base      = defaults ⊕ system ⊕ user ⊕ conf.d
effective = base ⊕ mode profile ⊕ runtime(mode scope) ⊕ runtime(global)
```

*Runtime overrides* come from IPC (`config.set`, `mode.set`, the Options channel, hotkeys). They beat the mode profile, so a live change always takes effect in every mode. Use `--mode-scope` (`"scope": "mode"`) to set a value only for the current mode.

**The newest edit wins.** When a file changes on disk, any older runtime override of the keys that changed is dropped, so editing the file always takes effect. Overrides of keys the file did not change are kept. `config.save` writes runtime overrides into the user file and clears them. `config.reset` drops them.

### 5.3 Hot reload and validation

`neontvd` watches the config directories with inotify (`engine.watch`). It reloads `engine.debounce_ms` after the last write, and handles atomic-rename saves, newly created `conf.d` directories and config directories that do not exist yet.

Every candidate configuration is fully validated before it takes effect: types, ranges, references between keys (modes, curves, channel slots, hotkey syntax) and the other mode profiles. If a reload is invalid, **the running configuration is kept** and a `config.error` event lists the problems. At start-up a broken file is skipped with an error diagnostic, so the session always starts. Unknown keys produce warnings, or errors when `engine.strict = true`. Read them with `neontvctl config diagnostics`.

### 5.4 Paths

Configuration paths are dotted: `grid.columns`, `channels.pinned[2].title`. Segments containing special characters are quoted: `hotkeys.bindings."$leader+Return".call`. On the command line, bare segments may contain `$` and `+`, so `hotkeys.bindings.$leader+Return.call` also works.

New keys can be added under the open map sections: `modes`, `display.outputs`, `theme.overrides`, `animation.curves`, `cursor.gamepad.buttons`, `hotkeys.bindings`, `audio.sfx.cues`, `audio.bgm.tracks`, `icons.overrides`, `store.category_overrides`, `files.open_with`, `session.env`, and inside a mode's `overrides`/`compose` and a binding's `params`. Anywhere else, an unknown path is rejected with `UNKNOWN_PATH`.

### 5.5 Mode profiles

```toml
[modes.presentation]
description = "Big tiles, no sound"
inherits = "classic"                   # apply classic's profile first
compose = { telemetry = "advanced" }   # copy a whole subtree from another mode's result

[modes.presentation.overrides.grid]    # the partial configuration itself
columns = 3
rows = 2

[modes.presentation.overrides.audio.sfx]
enabled = false
```

* `inherits` chains are resolved recursively; cycles are reported as errors.
* `compose` maps a config path to a mode. That subtree is copied from `base ⊕ profile(mode)`. Deeper paths refine shallower ones.
* `overrides` may not set `modes` or `general.mode`; those keys are ignored.
* Switch with `neontvctl mode set presentation`, `mode.cycle` (order from `general.mode_cycle`), or a hotkey. A switch emits `mode.changed` plus `config.changed` for every leaf that changed.

### 5.6 Hotkeys are IPC calls

Every binding names an IPC method and its parameters, so anything callable over IPC can be bound to a key:

```toml
[hotkeys.bindings."$leader+T"]
call = "process.spawn"
params = { cmd = ["foot", "-e", "btop"] }

[hotkeys.bindings."$leader+K $leader+M"]   # a chord
call = "mode.set"
params = { mode = "barebones" }
modes = ["classic", "advanced"]            # only active in these modes
```

`$leader` expands to `hotkeys.leader`. Bindings are executed by the compositor (Phase 2); they are already validated and editable.

## 6. Configuration key reference

Generated from the schema. Regenerate with `NEONTV_BLESS=1 cargo test -p neontv-config`; a test fails if this section or `data/neontv.toml` is out of date. The same data is available at runtime via `neontvctl config keys [prefix]` and `config.keys`. The JSON Schema is available via `config.schema`.

<!-- BEGIN CONFIG REFERENCE -->

#### `[general]`

Mode selection, logging and language.

| Key | Type | Default | Description |
|---|---|---|---|
| `general.mode` | string | `"classic"` | Active mode profile (a key of `modes`). Switch live with `neontvctl mode set <name>`. |
| `general.mode_cycle` | array of string | *(see `config get --layer defaults`)* | Order used by `mode.cycle` (and the default mode-cycle hotkey). |
| `general.log_level` | string | `"info"` | Log filter for all NeonTV daemons, in `tracing` env-filter syntax (`info`, `neontvd=debug`). |
| `general.language` | string | `"auto"` | UI language as a BCP 47 tag, or `auto` to follow `LANG`. |

#### `[ipc]`

UNIX socket IPC server limits and debugging.

| Key | Type | Default | Description |
|---|---|---|---|
| `ipc.socket_path` | string | `""` | Socket path. Empty means `$NEONTV_SOCKET`, else `$XDG_RUNTIME_DIR/neontv/neontv.sock`. Changing it re-binds live. |
| `ipc.max_clients` | integer | `128` | Maximum simultaneous client connections. |
| `ipc.max_message_bytes` | integer | `4194304` | Largest accepted message (one line) in bytes. |
| `ipc.event_queue_limit` | integer | `8192` | Per-client queue of undelivered events; when full, events are dropped and an `ipc.overflow` event is sent. |
| `ipc.provider_timeout_ms` | integer | `5000` | How long a routed call waits for its provider before failing. |
| `ipc.log_traffic` | boolean | `false` | Publish every request and response as an `ipc.traffic` event (used by the Bare Bones overlay and the Expert IPC monitor). |
| `ipc.allowed_uids` | array of integer | `[]` | Extra user ids allowed to connect besides the daemon's own user. |

#### `[engine]`

Configuration engine behaviour (hot reload, strictness).

| Key | Type | Default | Description |
|---|---|---|---|
| `engine.watch` | boolean | `true` | Watch configuration files with inotify and apply edits immediately. |
| `engine.debounce_ms` | integer | `120` | Quiet period after the last file event before reloading, in milliseconds. |
| `engine.strict` | boolean | `false` | Reject configuration files that contain unknown keys instead of warning. |
| `engine.conf_d` | boolean | `true` | Load `conf.d/*.toml` drop-ins after the main file, in lexical order. |

#### `[shell]`

Top-level shell behaviour: which surface is "home" and start-up flow.

| Key | Type | Default | Description |
|---|---|---|---|
| `shell.home` | enum | `"grid"` | Surface shown when nothing is focused and when "home" is pressed. Values: `grid` (The 4×3 channel grid), `store` (The Homebrew Store), `tty` (The Bare Bones TTY overlay). |
| `shell.startup_animation` | boolean | `true` | Play NeonBoot's logo animation (with the start-up sound) when the session starts. |
| `shell.press_to_start` | boolean | `true` | NeonBoot waits for a press (A, Enter, a click, any controller button) before the grid appears; off, it goes on by itself once every check passes (problems still wait). |
| `shell.idle_attract_s` | integer | `0` | Seconds idle on the grid before channel banners start cycling; 0 disables. |
| `shell.button_hints` | boolean | `true` | Show contextual button hints (for keyboard, mouse and gamepad) along the bottom edge. |

#### `[display]`

Outputs, aspect ratio, safe area and scaling.

| Key | Type | Default | Description |
|---|---|---|---|
| `display.aspect` | enum | `"16:9"` | Aspect ratio of the safe area that the grid and channels are laid out in. Values: `16:9` (16:9 safe area), `4:3` (4:3 safe area, pillar-boxed on wide outputs), `native` (Use the whole output). |
| `display.safe_area_margin` | float | `0.0` | Fraction of each edge reserved as overscan margin (0–0.2). Range 0–0.2. |
| `display.default_scale` | float | `1.0` | Scale used by outputs whose `scale` is 0. Range 0.25–8. |
| `display.vrr` | enum | `"auto"` | Variable refresh rate policy. Values: `off`, `on`, `auto` (Only while a channel is in focus mode). |
| `display.outputs` | map of table | `{}` | Per-output overrides keyed by connector name. |
| **`display.outputs.<name>`** | table | | Per-output settings, keyed by connector name (`DP-1`, `HDMI-A-1`, `eDP-1`). |
| `display.outputs.<name>.enabled` | boolean | `true` | Whether the output is used. |
| `display.outputs.<name>.mode` | string | `"preferred"` | `preferred`, or `WIDTHxHEIGHT@REFRESH` such as `2560x1440@144`. |
| `display.outputs.<name>.scale` | float | `0.0` | Scale factor; 0 uses `display.default_scale`. |
| `display.outputs.<name>.transform` | enum | `"normal"` | Rotation / flip. Values: `normal`, `90`, `180`, `270`, `flipped`, `flipped_90`, `flipped_180`, `flipped_270`. |
| `display.outputs.<name>.auto_position` | boolean | `true` | With `display.layout = "extend"`: place this screen to the right of the others automatically; when false `x`/`y` are used. |
| `display.outputs.<name>.x` | integer | `0` | Layout x position in logical pixels (extended layouts). |
| `display.outputs.<name>.y` | integer | `0` | Layout y position in logical pixels (extended layouts). |
| `display.outputs.<name>.channel` | string | `""` | With `display.layout = "extend"`: the channel this (non-primary) screen shows full screen; empty shows the background and the clock. |
| `display.primary` | string | `""` | Connector shown as the main screen (`HDMI-A-1`); empty picks the first connected one. It carries the channel grid. |
| `display.layout` | enum | `"mirror"` | How several screens are used. Values: `mirror` (Every screen shows the primary's picture, scaled to fit), `extend` (Screens sit side by side (`display.outputs.<name>.x`/`y`); the pointer moves between them and each non-primary screen shows its own channel). |
| **`display.night_light`** | table | | Night light. |
| `display.night_light.enabled` | boolean | `false` | Turn night light on. |
| `display.night_light.temperature` | integer | `3500` | Colour temperature when warm, in kelvin (6500 is neutral). Range 1000–10000. |
| `display.night_light.schedule` | enum | `"always"` | When it is warm. Values: `always` (Warm all the time while enabled), `times` (Warm between `from` and `to` (local time), easing in and out over `transition_min`). |
| `display.night_light.from` | string | `"20:00"` | Start of the warm period (`HH:MM`). |
| `display.night_light.to` | string | `"07:00"` | End of the warm period (`HH:MM`). |
| `display.night_light.transition_min` | integer | `30` | Minutes to ease between neutral and warm. Range 0–240. |

#### `[render]`

Compositor rendering behaviour.

| Key | Type | Default | Description |
|---|---|---|---|
| `render.backend` | enum | `"auto"` | Renderer implementation. Values: `gles`, `pixman`, `auto` (GLES when available, otherwise pixman). |
| `render.vsync` | boolean | `true` | Wait for vblank before presenting. |
| `render.max_fps` | integer | `0` | Frame-rate cap for shell animations; 0 follows the refresh rate. |
| `render.damage_tracking` | boolean | `true` | Only repaint damaged regions. |
| `render.direct_scanout` | boolean | `true` | Scan out full-screen channels directly when possible. |
| **`render.debug`** | table | | Debug visualisations. |
| `render.debug.damage` | boolean | `false` | Tint damaged regions. |
| `render.debug.fps_overlay` | boolean | `false` | Draw an FPS counter in the corner. |
| `render.debug.opaque_regions` | boolean | `false` | Tint regions reported as opaque. |

#### `[theme]`

Theme pack selection and live overrides.

| Key | Type | Default | Description |
|---|---|---|---|
| `theme.pack` | string | `"neon-default"` | Theme pack name (a directory under one of the theme search paths). Hot-swapped live. |
| `theme.variant` | enum | `"dark"` | Light/dark preference. Values: `dark`, `light`, `auto` (Follow the theme pack's preference). |
| `theme.overrides` | map of color | `{}` | Palette token overrides applied on top of the pack (`accent`, `background`, `surface`, `text`, …). |
| **`theme.frame`** | table | | Channel frame borders. |
| `theme.frame.style` | string | `"theme"` | Channel frame artwork: `theme` (the pack's frame image, drawn from `width`/`radius` when it has none), `plain` (always drawn) or `none`. |
| `theme.frame.width` | float | `2.0` | Border width in logical pixels. At least 0. |
| `theme.frame.radius` | float | `14.0` | Corner radius in logical pixels. At least 0. |
| `theme.frame.glow_radius` | float | `12.0` | Radius of the outer glow in logical pixels. |
| `theme.frame.glow_intensity` | float | `0.6` | Strength of the outer glow (0–1). Range 0–1. |
| `theme.frame.inner_shadow` | boolean | `true` | Draw a soft inner shadow over previews. |
| **`theme.background`** | table | | Grid background. |
| `theme.background.kind` | enum | `"theme"` | Background source. Values: `color`, `image`, `theme` (The theme pack's background (image, sprite animation or shader)), `shader` (A GLSL fragment shader file). |
| `theme.background.color` | color | `"#07060d"` | Colour used when `kind = "color"` (and behind transparent images). |
| `theme.background.image` | string | `""` | Image path for `kind = "image"`, and the fallback for `kind = "shader"`. |
| `theme.background.shader` | string | `""` | GLSL ES fragment shader for `kind = "shader"` (GLES only; `image` shows elsewhere). Relative paths are looked up in the active theme pack, e.g. `backgrounds/aurora.frag`. |
| `theme.background.fit` | enum | `"cover"` | How images are fitted to the output. Values: `cover`, `contain`, `stretch`, `center`, `tile`. |
| `theme.background.animate` | boolean | `true` | Animate theme backgrounds and shaders. |
| `theme.background.speed` | float | `1.0` | Animation speed multiplier. At least 0. |
| `theme.dim_unfocused` | float | `0.0` | Darken tiles that are not hovered (0–1). Range 0–1. |
| **`theme.blur`** | table | | Background blur behind overlays. |
| `theme.blur.enabled` | boolean | `false` | Blur what is behind overlays. |
| `theme.blur.radius` | integer | `8` | Blur radius in logical pixels. |
| `theme.blur.passes` | integer | `2` | Number of blur passes. |

#### `[grid]`

The channel grid: geometry, motion, previews and corner buttons.

| Key | Type | Default | Description |
|---|---|---|---|
| `grid.columns` | integer | `4` | Tiles per row. |
| `grid.rows` | integer | `3` | Rows per page. |
| `grid.tile_aspect` | string | `"16:9"` | Tile aspect ratio as `W:H`. |
| `grid.gap` | float | `18.0` | Space between tiles in logical pixels. At least 0. |
| **`grid.margin`** | table | | Margin between the safe area and the grid. |
| `grid.margin.top` | float | `48.0` |  |
| `grid.margin.right` | float | `64.0` |  |
| `grid.margin.bottom` | float | `150.0` |  |
| `grid.margin.left` | float | `64.0` |  |
| `grid.page_wrap` | boolean | `true` | Paging past the last page wraps to the first. |
| `grid.page_arrows` | boolean | `true` | Show the left/right page arrows. |
| `grid.page_indicator` | boolean | `true` | Show page dots. |
| `grid.hover_scale` | float | `1.06` | Scale of a hovered tile. Range 0.5–2. |
| `grid.hover_lift` | float | `4.0` | Upward lift of a hovered tile in logical pixels. |
| `grid.wobble` | boolean | `true` | Hovered tiles wobble gently (uses the `tile_hover` transition). |
| `grid.live_previews` | boolean | `true` | Render live window thumbnails inside tiles. |
| `grid.thumbnail_fps` | integer | `15` | Thumbnail refresh rate cap. |
| `grid.thumbnail_scale` | float | `1.0` | Thumbnail resolution relative to the tile size (0.25–2). Range 0.25–2. |
| `grid.empty_slot` | enum | `"frame"` | How unused slots look. Values: `frame` (Draw an empty frame), `dim` (Draw a faint placeholder), `hidden` (Draw nothing). |
| `grid.labels` | enum | `"hover"` | When tile titles are shown. Values: `hover`, `always`, `never`. |
| `grid.label_position` | enum | `"inside"` | Where tile titles are drawn. Values: `inside`, `below`. |
| **`grid.corner_buttons`** | table | | The two corner buttons. |
| `grid.corner_buttons.enabled` | boolean | `true` | Show the corner buttons. |
| `grid.corner_buttons.size` | float | `92.0` | Diameter in logical pixels. |
| **`grid.corner_buttons.left`** | table | | Bottom-left button (default: Options). |
| `grid.corner_buttons.left.label` | string | `"Options"` | Text shown under the button. |
| `grid.corner_buttons.left.icon` | string | `"neontv-options"` | Icon name resolved through the icon pack. |
| `grid.corner_buttons.left.call` | string | `"channel.open"` | IPC method invoked on press. |
| `grid.corner_buttons.left.params` | any | `{"channel":"settings"}` | Parameters for `call`. |
| **`grid.corner_buttons.right`** | table | | Bottom-right button (default: NeonBoard, the message board; it shows the number of unread notices). |
| `grid.corner_buttons.right.label` | string | `"NeonBoard"` | Text shown under the button. |
| `grid.corner_buttons.right.icon` | string | `"neontv-board"` | Icon name resolved through the icon pack. |
| `grid.corner_buttons.right.call` | string | `"channel.open"` | IPC method invoked on press. |
| `grid.corner_buttons.right.params` | any | `{"channel":"board"}` | Parameters for `call`. |
| **`grid.clock`** | table | | The grid clock. |
| `grid.clock.enabled` | boolean | `true` | Show the clock between the corner buttons. |
| `grid.clock.format` | string | `"%H:%M"` | Time format (strftime). |
| `grid.clock.date_format` | string | `"%a %d/%m"` | Date format (strftime); empty hides the date. |
| `grid.clock.blink_separator` | boolean | `true` | Blink the time separator every second. |
| **`grid.clock.placement`** | table | | Placement of the clock. |
| `grid.clock.placement.anchor` | enum | `"bottom"` | Anchor point on the output. Values: `center`, `top`, `bottom`, `left`, `right`, `top_left`, `top_right`, `bottom_left`, `bottom_right`, `pointer` (Follow the pointer). |
| `grid.clock.placement.offset_x` | float | `0.0` | Horizontal offset from the anchor in logical pixels. |
| `grid.clock.placement.offset_y` | float | `-28.0` | Vertical offset from the anchor in logical pixels. |
| `grid.clock.placement.output` | string | `"focused"` | Output to show on: `focused`, `primary`, `all` or a connector name such as `DP-1`. |

#### `[channels]`

Which channels exist and how windows are assigned to them.

| Key | Type | Default | Description |
|---|---|---|---|
| `channels.pinned` | array of table | *(see `config get --layer defaults`)* | Pinned channels. |
| **`channels.pinned[]`** | table | | A channel pinned to the grid. |
| `channels.pinned[].id` | string | `""` | Unique id, used by `channel.open`. |
| `channels.pinned[].kind` | enum | `"app"` | What the channel is. Values: `app` (Launches `exec` and shows its windows), `store` (The Homebrew Store), `settings` (The Options channel), `files` (The Storage channel), `monitor` (A system-monitor tile), `visualizer` (An audio visualiser tile). |
| `channels.pinned[].title` | string | `""` | Title shown on the tile. |
| `channels.pinned[].exec` | array of string | `[]` | Command line for `kind = "app"`. |
| `channels.pinned[].app_id` | string | `""` | Wayland `app_id` (or X11 class) whose windows belong to this channel. |
| `channels.pinned[].icon` | string | `""` | Icon name. |
| `channels.pinned[].banner` | string | `""` | Banner image or animated banner (relative to the theme or absolute). |
| `channels.pinned[].jingle` | string | `""` | Jingle played on the preview card (an audio file, relative to the theme or absolute); empty plays the channel's own generated jingle. |
| `channels.pinned[].preview` | enum | `"live"` | What the tile shows. Values: `icon`, `banner`, `live` (Live thumbnail of the channel's window, falling back to the banner), `monitor` (Live CPU/memory graphs), `visualizer` (Live audio spectrum). |
| `channels.pinned[].page` | integer | `0` | Page index (0-based). |
| `channels.pinned[].slot` | integer (optional) |  | Slot on the page (0-based, row-major). Omit to take the first free slot. |
| `channels.auto_assign_windows` | boolean | `true` | Give windows that match no pinned channel a channel of their own. |
| `channels.new_window_slot` | enum | `"first_free"` | Where auto-assigned channels go. Values: `first_free` (First free slot, scanning pages in order), `after_focused` (Next free slot after the focused channel), `last_page` (First free slot on the last page). |
| `channels.group_by_app` | boolean | `true` | Put all windows with the same `app_id` in one channel. |
| `channels.remember_slots` | boolean | `true` | Remember the slot of auto-assigned apps across sessions. |
| `channels.max_pages` | integer | `8` | Maximum number of grid pages. |

#### `[focus]`

Focus mode: a channel opened full screen.

| Key | Type | Default | Description |
|---|---|---|---|
| `focus.zoom_from_tile` | boolean | `true` | Zoom the tile out to full screen when opening a channel. |
| `focus.back_button` | boolean | `true` | Show a "back to grid" button in focus mode. |
| **`focus.back_button_placement`** | table | | Placement of the back button. |
| `focus.back_button_placement.anchor` | enum | `"top_left"` | Anchor point on the output. Values: `center`, `top`, `bottom`, `left`, `right`, `top_left`, `top_right`, `bottom_left`, `bottom_right`, `pointer` (Follow the pointer). |
| `focus.back_button_placement.offset_x` | float | `24.0` | Horizontal offset from the anchor in logical pixels. |
| `focus.back_button_placement.offset_y` | float | `24.0` | Vertical offset from the anchor in logical pixels. |
| `focus.back_button_placement.output` | string | `"focused"` | Output to show on: `focused`, `primary`, `all` or a connector name such as `DP-1`. |
| `focus.letterbox` | boolean | `false` | Letterbox focused channels to `display.aspect`. |
| `focus.return_to_grid_on_close` | boolean | `true` | Return to the grid when the last window of a focused channel closes. |
| `focus.preview_card` | boolean | `true` | Opening a channel from its tile shows its preview card first (banner, jingle, Start and Menu); `channel.open` always opens directly. |
| `focus.drag_hold_ms` | integer | `450` | Hold the pointer button on a tile this long (ms) to pick it up and drag it to another slot; 0 disables. |

#### `[windows]`

How application windows are presented.

| Key | Type | Default | Description |
|---|---|---|---|
| `windows.default_presentation` | enum | `"focus"` | Presentation for new top-level windows. Values: `focus` (Full screen inside its channel), `overlay` (Floating over the focused channel or grid), `grid` (Kept as a tile only; never auto-focused). |
| `windows.dialogs_as_overlay` | boolean | `true` | Show dialogs and transient windows as overlays. |
| **`windows.overlay`** | table | | Overlay size and dimming. |
| `windows.overlay.width` | float | `0.72` | Overlay width as a fraction of the safe area. Range 0.1–1. |
| `windows.overlay.height` | float | `0.72` | Overlay height as a fraction of the safe area. Range 0.1–1. |
| `windows.overlay.dim` | float | `0.45` | Darkening applied behind overlays (0–1). Range 0–1. |
| `windows.decorations` | enum | `"server"` | Who draws window decorations. Values: `none`, `server` (NeonTV draws frames (channel style)), `client` (Applications draw their own). |
| `windows.rules` | array of table | `[]` | Window rules, evaluated in order. |
| **`windows.rules[]`** | table | | Per-window rule; the first matching rule wins. |
| `windows.rules[].app_id` | string | `""` | Glob on the Wayland `app_id` / X11 class; empty matches any. |
| `windows.rules[].title` | string | `""` | Glob on the window title; empty matches any. |
| `windows.rules[].presentation` | any |  | Presentation to use. |
| `windows.rules[].channel` | string (optional) |  | Put the window in this channel id. |
| `windows.rules[].opacity` | float (optional) |  | Window opacity (0–1). |
| `windows.prompt_apps` | array of string | `["org.neontv.Polkit"]` | App ids (globs) shown as system prompts, such as the password prompt: centred above everything with the screen dimmed, holding keyboard focus until they close. |

#### `[animation]`

Animation curves and per-transition timing.

| Key | Type | Default | Description |
|---|---|---|---|
| `animation.enabled` | boolean | `true` | Master switch for all animations. |
| `animation.speed` | float | `1.0` | Global speed multiplier (2 = twice as fast). Range 0.05–20. |
| `animation.curves` | map of table (by `kind`) | *(see `config get --layer defaults`)* | Named easing curves referenced by transitions. |
| **`animation.transitions`** | table | | Per-transition timing. |
| **`animation.transitions.tile_hover`** | table | | Tile under the pointer grows and wobbles. |
| `animation.transitions.tile_hover.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.tile_hover.curve` | string | `"wobble"` | Name of a curve in `animation.curves`. |
| `animation.transitions.tile_hover.duration_ms` | integer | `260` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.tile_hover.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |
| **`animation.transitions.tile_select`** | table | | Tile pressed. |
| `animation.transitions.tile_select.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.tile_select.curve` | string | `"snap"` | Name of a curve in `animation.curves`. |
| `animation.transitions.tile_select.duration_ms` | integer | `180` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.tile_select.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |
| **`animation.transitions.channel_open`** | table | | Tile zooms into focus mode. |
| `animation.transitions.channel_open.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.channel_open.curve` | string | `"snap"` | Name of a curve in `animation.curves`. |
| `animation.transitions.channel_open.duration_ms` | integer | `420` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.channel_open.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |
| **`animation.transitions.channel_close`** | table | | Focus mode shrinks back into its tile. |
| `animation.transitions.channel_close.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.channel_close.curve` | string | `"snap"` | Name of a curve in `animation.curves`. |
| `animation.transitions.channel_close.duration_ms` | integer | `360` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.channel_close.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |
| **`animation.transitions.page_flip`** | table | | Grid page slides. |
| `animation.transitions.page_flip.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.page_flip.curve` | string | `"smooth"` | Name of a curve in `animation.curves`. |
| `animation.transitions.page_flip.duration_ms` | integer | `380` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.page_flip.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |
| **`animation.transitions.mode_switch`** | table | | Cross-fade between modes. |
| `animation.transitions.mode_switch.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.mode_switch.curve` | string | `"smooth"` | Name of a curve in `animation.curves`. |
| `animation.transitions.mode_switch.duration_ms` | integer | `500` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.mode_switch.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |
| **`animation.transitions.overlay_open`** | table | | Overlay appears. |
| `animation.transitions.overlay_open.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.overlay_open.curve` | string | `"bounce"` | Name of a curve in `animation.curves`. |
| `animation.transitions.overlay_open.duration_ms` | integer | `260` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.overlay_open.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |
| **`animation.transitions.overlay_close`** | table | | Overlay disappears. |
| `animation.transitions.overlay_close.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.overlay_close.curve` | string | `"snap"` | Name of a curve in `animation.curves`. |
| `animation.transitions.overlay_close.duration_ms` | integer | `180` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.overlay_close.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |
| **`animation.transitions.menu_slide`** | table | | Options pages and menus slide. |
| `animation.transitions.menu_slide.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.menu_slide.curve` | string | `"smooth"` | Name of a curve in `animation.curves`. |
| `animation.transitions.menu_slide.duration_ms` | integer | `280` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.menu_slide.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |
| **`animation.transitions.card_flip`** | table | | Store cards flip to show details. |
| `animation.transitions.card_flip.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.card_flip.curve` | string | `"bounce"` | Name of a curve in `animation.curves`. |
| `animation.transitions.card_flip.duration_ms` | integer | `340` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.card_flip.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |
| **`animation.transitions.toast`** | table | | Toasts slide in and out. |
| `animation.transitions.toast.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.toast.curve` | string | `"smooth"` | Name of a curve in `animation.curves`. |
| `animation.transitions.toast.duration_ms` | integer | `240` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.toast.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |
| **`animation.transitions.cursor_tilt`** | table | | Cursor tilt easing. |
| `animation.transitions.cursor_tilt.enabled` | boolean | `true` | Whether this transition animates at all. |
| `animation.transitions.cursor_tilt.curve` | string | `"smooth"` | Name of a curve in `animation.curves`. |
| `animation.transitions.cursor_tilt.duration_ms` | integer | `90` | Duration in milliseconds (scaled by `animation.speed`). |
| `animation.transitions.cursor_tilt.delay_ms` | integer | `0` | Delay before starting, in milliseconds. |

#### `[cursor]`

Pointer appearance and gamepad pointer control.

| Key | Type | Default | Description |
|---|---|---|---|
| `cursor.theme` | string | `"neon"` | Cursor theme name; `neon` is the built-in pointer. |
| `cursor.size` | integer | `32` | Cursor size in logical pixels. |
| `cursor.tilt` | boolean | `true` | Tilt the pointer in the direction of motion. |
| `cursor.tilt_max_deg` | float | `18.0` | Maximum tilt angle in degrees. Range 0–90. |
| `cursor.trail` | boolean | `false` | Draw a fading trail. |
| `cursor.trail_length` | integer | `6` | Trail length in samples. |
| `cursor.hide_after_ms` | integer | `0` | Hide the pointer after this many idle milliseconds; 0 never hides. |
| **`cursor.gamepad`** | table | | Gamepad pointer control. |
| `cursor.gamepad.enabled` | boolean | `true` | Let a gamepad drive the pointer. |
| `cursor.gamepad.device` | string | `"auto"` | `auto` (first connected pad) or a device name substring. |
| `cursor.gamepad.stick` | enum | `"left"` | Stick that moves the pointer. Values: `left`, `right`. |
| `cursor.gamepad.speed` | float | `1400.0` | Pointer speed at full deflection, logical pixels per second. |
| `cursor.gamepad.acceleration` | float | `2.0` | Response curve exponent (1 = linear). At least 0.1. |
| `cursor.gamepad.deadzone` | float | `0.15` | Ignored stick deflection (0–0.9). Range 0–0.9. |
| `cursor.gamepad.scroll_stick` | enum | `"right"` | Stick that scrolls. Values: `left`, `right`. |
| `cursor.gamepad.buttons` | map of string | *(see `config get --layer defaults`)* | Button → action. Buttons: `south`, `east`, `west`, `north`, `start`, `select`, `mode`, `left_bumper`, `right_bumper`, `left_trigger`, `right_trigger`, `left_thumb`, `right_thumb`, `dpad_up`, `dpad_down`, `dpad_left`, `dpad_right`. Actions: `click`, `secondary_click`, `middle_click`, `back`, `home`, `page_prev`, `page_next`, `up`, `down`, `left`, `right`, `activate`, `mode_cycle`, `keyboard` (show or hide NeonKeys), or `call:<ipc.method>`. |

#### `[input]`

Keyboard, mouse, touchpad and touch devices.

| Key | Type | Default | Description |
|---|---|---|---|
| **`input.keyboard`** | table | | Keyboard settings. |
| `input.keyboard.layout` | string | `"us"` | XKB layout(s), comma separated (`us,de`): the first is used at start; switch with `$leader+space`, `keyboard.next` or an XKB `grp:` option. |
| `input.keyboard.variant` | string | `""` | XKB variant(s), one per layout, comma separated (`,nodeadkeys`). |
| `input.keyboard.model` | string | `""` | XKB model. |
| `input.keyboard.options` | string | `""` | XKB options, e.g. `caps:escape,grp:alt_shift_toggle,compose:ralt` (Caps Lock and Ctrl remaps, layout switch keys, the Compose key). |
| `input.keyboard.rules` | string | `""` | XKB rules file. |
| `input.keyboard.repeat_rate` | integer | `25` | Key repeats per second. |
| `input.keyboard.repeat_delay` | integer | `600` | Delay before repeat starts, in milliseconds. |
| `input.keyboard.numlock` | boolean | `true` | Enable Num Lock at start-up. |
| `input.keyboard.show_layout` | boolean | `true` | Show the active layout at the top right of the grid when there are several. |
| `input.keyboard.layout_osd` | boolean | `true` | Show the new layout on screen when it changes. |
| **`input.pointer`** | table | | Mouse settings. |
| `input.pointer.accel_profile` | enum | `"adaptive"` | libinput acceleration profile. Values: `flat` (A constant factor (the speed setting)), `adaptive` (libinput's speed-dependent acceleration), `custom` (NeonTV's curve (`accel_curve`): a factor for each hand speed). |
| `input.pointer.speed` | float | `0.0` | Pointer speed (-1 to 1). Range -1–1. |
| `input.pointer.natural_scroll` | boolean | `false` | Reverse scroll direction. |
| `input.pointer.left_handed` | boolean | `false` | Swap primary and secondary buttons. |
| `input.pointer.scroll_factor` | float | `1.0` | Scroll distance multiplier. |
| `input.pointer.accel_curve` | array of array of float | `[[0.0,1.0],[0.5,1.2],[1.5,2.0],[4.0,3.0]]` | The `custom` acceleration curve: points of (hand speed in device units per millisecond, factor), straight lines between them. |
| `input.pointer.middle_emulation` | boolean | `false` | Press left and right together for a middle click. |
| **`input.touchpad`** | table | | Touchpad settings. |
| `input.touchpad.tap_to_click` | boolean | `true` | Tap to click. |
| `input.touchpad.natural_scroll` | boolean | `true` | Reverse scroll direction. |
| `input.touchpad.disable_while_typing` | boolean | `true` | Ignore the touchpad while typing (palm rejection while you type; libinput also ignores palms on its own). |
| `input.touchpad.scroll_method` | enum | `"two_finger"` | Scroll method. Values: `two_finger`, `edge`, `none`. |
| `input.touchpad.speed` | float | `0.0` | Pointer speed (-1 to 1). Range -1–1. |
| `input.touchpad.accel_profile` | enum | `"adaptive"` | Acceleration profile (`custom` uses `input.pointer.accel_curve`). Values: `flat` (A constant factor (the speed setting)), `adaptive` (libinput's speed-dependent acceleration), `custom` (NeonTV's curve (`accel_curve`): a factor for each hand speed). |
| `input.touchpad.tap_buttons` | enum | `"left_right_middle"` | Which buttons one-, two- and three-finger taps press. Values: `left_right_middle` (One, two, three fingers: left, right, middle), `left_middle_right` (One, two, three fingers: left, middle, right). |
| `input.touchpad.tap_and_drag` | boolean | `true` | Tap, then hold and move, to drag. |
| `input.touchpad.drag_lock` | boolean | `false` | Lifting the finger briefly does not end a tap-and-drag. |
| `input.touchpad.click_method` | enum | `"default"` | How a click on the pad picks its button. Values: `default` (The device's default), `button_areas` (The bottom of the pad is split into left, middle and right buttons), `clickfinger` (The number of fingers decides: one left, two right, three middle). |
| `input.touchpad.middle_emulation` | boolean | `false` | Press left and right together for a middle click. |
| `input.touchpad.disable_with_mouse` | boolean | `false` | Turn the touchpad off while a mouse is plugged in. |
| `input.touchpad.scroll_factor` | float | `1.0` | Scroll distance multiplier. Range 0.05–10. |
| **`input.touch`** | table | | Touchscreen settings. |
| `input.touch.enabled` | boolean | `true` | Accept touchscreen input. |
| `input.touch.output` | string | `""` | Output the touchscreen maps to; empty picks the built-in panel. |
| **`input.gestures`** | table | | Touchpad gestures. |
| `input.gestures.enabled` | boolean | `true` | Touchpad swipes and pinches with three or more fingers belong to the shell; fewer go to the application under the pointer. |
| `input.gestures.threshold` | float | `60.0` | How far fingers must travel (logical pixels) before a swipe counts. Range 5–1000. |
| **`input.gestures.swipe3`** | table | | Three-finger swipes (gamepad action names: `page_next`, `home`, `back`, `keyboard`, `mode_cycle`, `call:<method>`, …; empty: nothing). Swiping left reveals the next page. |
| `input.gestures.swipe3.left` | string | `"page_next"` | Swipe left. |
| `input.gestures.swipe3.right` | string | `"page_prev"` | Swipe right. |
| `input.gestures.swipe3.up` | string | `"home"` | Swipe up. |
| `input.gestures.swipe3.down` | string | `""` | Swipe down. |
| **`input.gestures.swipe4`** | table | | Four-finger swipes. |
| `input.gestures.swipe4.left` | string | `"page_next"` | Swipe left. |
| `input.gestures.swipe4.right` | string | `"page_prev"` | Swipe right. |
| `input.gestures.swipe4.up` | string | `"keyboard"` | Swipe up. |
| `input.gestures.swipe4.down` | string | `""` | Swipe down. |
| `input.gestures.pinch_in` | string | `"home"` | Pinching three or more fingers together. |
| `input.gestures.pinch_out` | string | `""` | Spreading three or more fingers apart. |
| **`input.ime`** | table | | Input method (Fcitx5, IBus). |
| `input.ime.method` | enum | `"none"` | The input method started with the session: `none`, `fcitx5`, `ibus` or `custom`. Values: `none` (No input method (NeonKeys still types through text fields)), `fcitx5` (Fcitx5), `ibus` (IBus), `custom` (`input.ime.command`). |
| `input.ime.command` | array of string | `[]` | Command line for `custom`; for `fcitx5` and `ibus` it replaces the default command when set. |
| `input.ime.toolkit_env` | boolean | `true` | Point toolkits that do not speak Wayland input methods (Qt 5, SDL, GLFW, X11 programs) at the input method through environment variables. |

#### `[hotkeys]`

Key bindings. Every binding invokes an IPC method.

| Key | Type | Default | Description |
|---|---|---|---|
| `hotkeys.enabled` | boolean | `true` | Master switch for all bindings. |
| `hotkeys.leader` | string | `"Super"` | Modifier substituted for `$leader` in binding keys. |
| `hotkeys.chord_timeout_ms` | integer | `800` | Time allowed between the steps of a chord (`"$leader+K $leader+M"`), in milliseconds. |
| `hotkeys.bindings` | map of table | *(see `config get --layer defaults`)* | Key combination → binding. Keys look like `Ctrl+Alt+T`; separate chord steps with a space. |
| **`hotkeys.bindings.<name>`** | table | | A key binding: the IPC method to invoke and its parameters. |
| `hotkeys.bindings.<name>.call` | string | `""` | IPC method, e.g. `mode.set` or `process.spawn`. |
| `hotkeys.bindings.<name>.params` | any |  | Parameters passed to the method. |
| `hotkeys.bindings.<name>.repeat` | boolean | `false` | Repeat while held. |
| `hotkeys.bindings.<name>.on_release` | boolean | `false` | Fire on key release instead of press. |
| `hotkeys.bindings.<name>.modes` | array of string | `[]` | Only active in these modes; empty means every mode. |
| `hotkeys.bindings.<name>.description` | string | `""` | Shown in hint overlays and the Options channel. |

#### `[audio]`

Sound effects and background music.

| Key | Type | Default | Description |
|---|---|---|---|
| `audio.output_device` | string | `"default"` | Output device for shell sounds: `default` or part of an ALSA device name (PipeWire and PulseAudio sinks appear through their ALSA plugins). |
| **`audio.sfx`** | table | | Sound effects. |
| `audio.sfx.enabled` | boolean | `true` | Play interface sound effects. |
| `audio.sfx.volume` | float | `0.7` | Effects volume (0–1). Range 0–1. |
| `audio.sfx.pack` | string | `"theme"` | Sound pack: `theme` uses the theme pack's sounds, or a pack name. |
| `audio.sfx.cues` | map of string | `{}` | Per-cue file overrides: cue name (`tile_hover`, `tile_select`, `back`, `page_flip`, `error`, `startup`, `install_done`, …) → audio file. |
| `audio.sfx.pitch_variation` | float | `0.04` | Random pitch variation applied to repeated cues (0–0.5). Range 0–0.5. |
| `audio.sfx.jingles` | boolean | `true` | Play channel jingles on preview cards. |
| **`audio.bgm`** | table | | Background music. |
| `audio.bgm.enabled` | boolean | `true` | Play background music on shell surfaces. |
| `audio.bgm.volume` | float | `0.35` | Music volume (0–1). Range 0–1. |
| `audio.bgm.tracks` | map of string | `{}` | Per-scene track overrides: `grid`, `store`, `settings`, `files` → audio file. Unset scenes use the theme's. |
| `audio.bgm.fade_ms` | integer | `800` | Cross-fade time between tracks in milliseconds. |
| `audio.bgm.duck_in_channels` | boolean | `true` | Fade the music out while a channel is in focus mode. |
| **`audio.visualizer`** | table | | Audio Visualizer capture. |
| `audio.visualizer.enabled` | boolean | `true` | Capture what the system is playing for the Audio Visualizer channel. |
| `audio.visualizer.command` | array of string | *(see `config get --layer defaults`)* | Capture command writing signed 16-bit little-endian mono PCM to stdout; `{rate}` is replaced by `rate`. |
| `audio.visualizer.rate` | integer | `22050` | Capture sample rate in Hz. |
| `audio.visualizer.bands` | integer | `24` | Number of spectrum bands. |
| `audio.visualizer.fps` | integer | `20` | Spectrum updates per second. |
| `audio.osd` | boolean | `true` | NeonMixer: show the volume on screen when it changes from the keyboard, a remote or a pad. |
| `audio.volume_step` | float | `0.05` | How much the volume keys change the volume (0.01–0.25). Range 0.01–0.25. |

#### `[fonts]`

Typography.

| Key | Type | Default | Description |
|---|---|---|---|
| **`fonts.ui`** | table | | Body text in menus and the store. |
| `fonts.ui.family` | string | `"theme"` | Family name, or a comma-separated fallback list (`"Inter, Noto Sans"`). `theme` uses the theme pack's font. |
| `fonts.ui.size` | float | `11.0` | Size in points. Range 0–512. |
| `fonts.ui.weight` | integer | `400` | Weight from 1 to 1000 (400 regular, 700 bold). Range 1–1000. |
| `fonts.ui.style` | enum | `"normal"` | Slant. Values: `normal`, `italic`, `oblique`. |
| `fonts.ui.letter_spacing` | float | `0.0` | Extra letter spacing in ems. |
| `fonts.ui.line_height` | float | `1.25` | Line height as a multiple of the font size. At least 0.5. |
| `fonts.ui.features` | array of string | `[]` | OpenType feature toggles such as `"tnum"` or `"-liga"`. |
| **`fonts.title`** | table | | Headings and channel titles in focus mode. |
| `fonts.title.family` | string | `"theme"` | Family name, or a comma-separated fallback list (`"Inter, Noto Sans"`). `theme` uses the theme pack's font. |
| `fonts.title.size` | float | `20.0` | Size in points. Range 0–512. |
| `fonts.title.weight` | integer | `700` | Weight from 1 to 1000 (400 regular, 700 bold). Range 1–1000. |
| `fonts.title.style` | enum | `"normal"` | Slant. Values: `normal`, `italic`, `oblique`. |
| `fonts.title.letter_spacing` | float | `0.0` | Extra letter spacing in ems. |
| `fonts.title.line_height` | float | `1.25` | Line height as a multiple of the font size. At least 0.5. |
| `fonts.title.features` | array of string | `[]` | OpenType feature toggles such as `"tnum"` or `"-liga"`. |
| **`fonts.label`** | table | | Tile labels and corner-button captions. |
| `fonts.label.family` | string | `"theme"` | Family name, or a comma-separated fallback list (`"Inter, Noto Sans"`). `theme` uses the theme pack's font. |
| `fonts.label.size` | float | `13.0` | Size in points. Range 0–512. |
| `fonts.label.weight` | integer | `600` | Weight from 1 to 1000 (400 regular, 700 bold). Range 1–1000. |
| `fonts.label.style` | enum | `"normal"` | Slant. Values: `normal`, `italic`, `oblique`. |
| `fonts.label.letter_spacing` | float | `0.0` | Extra letter spacing in ems. |
| `fonts.label.line_height` | float | `1.25` | Line height as a multiple of the font size. At least 0.5. |
| `fonts.label.features` | array of string | `[]` | OpenType feature toggles such as `"tnum"` or `"-liga"`. |
| **`fonts.mono`** | table | | Monospace text (Bare Bones overlay, logs, telemetry). |
| `fonts.mono.family` | string | `"monospace"` | Family name, or a comma-separated fallback list (`"Inter, Noto Sans"`). `theme` uses the theme pack's font. |
| `fonts.mono.size` | float | `10.5` | Size in points. Range 0–512. |
| `fonts.mono.weight` | integer | `400` | Weight from 1 to 1000 (400 regular, 700 bold). Range 1–1000. |
| `fonts.mono.style` | enum | `"normal"` | Slant. Values: `normal`, `italic`, `oblique`. |
| `fonts.mono.letter_spacing` | float | `0.0` | Extra letter spacing in ems. |
| `fonts.mono.line_height` | float | `1.25` | Line height as a multiple of the font size. At least 0.5. |
| `fonts.mono.features` | array of string | `[]` | OpenType feature toggles such as `"tnum"` or `"-liga"`. |
| **`fonts.rendering`** | table | | Rasterisation options. |
| `fonts.rendering.antialias` | enum | `"grayscale"` | Anti-aliasing method. Values: `none`, `grayscale`, `subpixel`. |
| `fonts.rendering.hinting` | enum | `"slight"` | Hinting strength. Values: `none`, `slight`, `medium`, `full`. |
| `fonts.rendering.subpixel_order` | enum | `"rgb"` | Subpixel layout for subpixel anti-aliasing. Values: `rgb`, `bgr`, `vrgb`, `vbgr`. |
| `fonts.rendering.gamma` | float | `1.0` | Gamma applied to glyph coverage. Range 0.1–5. |

#### `[icons]`

Icon pack selection and lookup.

| Key | Type | Default | Description |
|---|---|---|---|
| `icons.pack` | string | `"neon-default"` | Icon pack name. Hot-swapped live (`neontvctl icon-pack set <name>`). |
| `icons.fallback` | array of string | `["hicolor"]` | Packs searched when the active pack lacks an icon. |
| `icons.search_paths` | array of string | *(see `config get --layer defaults`)* | Directories searched for packs, in order. `~` and `$VARS` are expanded. |
| `icons.default_size` | integer | `48` | Size used when a caller does not ask for one. |
| `icons.prefer` | enum | `"svg"` | Preferred format when a pack has both. Values: `svg`, `png`. |
| `icons.recolor_symbolic` | boolean | `true` | Tint `-symbolic` icons with the theme's text colour. |
| `icons.cache_budget_mb` | integer | `64` | Rasterised icon cache budget in MiB. |
| `icons.overrides` | map of string | `{}` | Icon name → replacement icon name or file path. |

#### `[store]`

The Homebrew Store package engine.

| Key | Type | Default | Description |
|---|---|---|---|
| `store.backends` | array of string | `["pacman","aur","flatpak","apt"]` | Package backends in priority order. Unavailable ones are skipped. Known: `pacman`, `aur`, `flatpak`, `apt`. |
| `store.elevate` | array of string | `["pkexec"]` | Command prefix used to gain root for system package changes (`pkexec`, `sudo -n`, `doas -n`, `run0`). |
| `store.search_limit` | integer | `60` | Maximum results per backend per search. |
| `store.categories` | array of table | *(see `config get --layer defaults`)* | Category rules, first match wins. |
| **`store.categories[]`** | table | | A store category and the keywords that put a package in it. |
| `store.categories[].name` | string | `""` | Category name shown in the store. |
| `store.categories[].keywords` | array of string | `[]` | Lower-case words or phrases matched against package names, descriptions and keywords. |
| `store.fallback_category` | string | `"Utilities"` | Category for packages that match no rule. |
| `store.category_overrides` | map of string | `{}` | Package name → category, overriding the rules. |
| `store.show_installed` | boolean | `true` | Badge installed packages on store cards. |
| `store.confirm_remove` | boolean | `true` | Ask for confirmation before removing. |
| `store.log_lines` | integer | `2000` | Log lines kept per job for the details popup. |
| **`store.aur`** | table | | AUR settings. |
| `store.aur.enabled` | boolean | `true` | Show AUR packages in the store. |
| `store.aur.helper` | enum | `"auto"` | Helper used to build and install AUR packages. Values: `paru`, `yay`, `auto` (`paru` if installed, else `yay`), `none` (Search only; installs are refused). |
| `store.aur.rpc_url` | string | `"https://aur.archlinux.org/rpc/v5"` | AUR RPC v5 endpoint. |
| `store.aur.cgit_url` | string | `"https://aur.archlinux.org/cgit/aur.git"` | cgit base used to fetch PKGBUILDs for review. |
| `store.aur.require_review` | boolean | `true` | Refuse AUR installs unless the caller confirms it showed the PKGBUILD (`"reviewed": true`). |
| `store.aur.timeout_ms` | integer | `15000` | HTTP timeout in milliseconds. |
| `store.aur.extra_args` | array of string | `[]` | Extra arguments passed to the helper. |
| **`store.pacman`** | table | | pacman settings. |
| `store.pacman.sysupgrade_on_install` | boolean | `false` | Install with `-Syu <pkg>` instead of `-S <pkg>` (full upgrade first, the Arch-recommended way). |
| `store.pacman.use_checkupdates` | boolean | `true` | Use `checkupdates` (pacman-contrib) to list updates without touching the system database. |
| `store.pacman.extra_args` | array of string | `[]` | Extra arguments passed to pacman. |
| **`store.flatpak`** | table | | Flatpak settings. |
| `store.flatpak.remote` | string | `"flathub"` | Remote used for installs. |
| `store.flatpak.scope` | enum | `"user"` | Installation scope. Values: `user`, `system`. |
| `store.flatpak.extra_args` | array of string | `[]` | Extra arguments passed to flatpak. |
| **`store.apt`** | table | | apt settings. |
| `store.apt.extra_args` | array of string | `[]` | Extra arguments passed to apt-get. |

#### `[telemetry]`

Live system telemetry (Advanced and Expert modes).

| Key | Type | Default | Description |
|---|---|---|---|
| `telemetry.enabled` | boolean | `false` | Collect and show telemetry. |
| `telemetry.sample_interval_ms` | integer | `1000` | Sampling interval in milliseconds. |
| `telemetry.history_len` | integer | `120` | Samples kept per metric for graphs. |
| `telemetry.metrics` | array of string | *(see `config get --layer defaults`)* | Metrics to collect: `cpu`, `gpu`, `memory`, `temperature`, `network`, `disk`, `frame_time`. |
| `telemetry.tile_overlay` | boolean | `true` | Overlay per-channel load graphs on grid tiles. |
| `telemetry.graph_style` | enum | `"area"` | Graph style. Values: `line`, `bars`, `area`. |
| `telemetry.frame_graph` | boolean | `false` | Show the compositor frame-time graph. |
| `telemetry.ipc_monitor` | boolean | `false` | Show the live IPC monitor panel. |
| `telemetry.temperature_unit` | enum | `"celsius"` | Temperature unit. Values: `celsius`, `fahrenheit`. |
| **`telemetry.placement`** | table | | Placement of the telemetry panel. |
| `telemetry.placement.anchor` | enum | `"top_right"` | Anchor point on the output. Values: `center`, `top`, `bottom`, `left`, `right`, `top_left`, `top_right`, `bottom_left`, `bottom_right`, `pointer` (Follow the pointer). |
| `telemetry.placement.offset_x` | float | `-24.0` | Horizontal offset from the anchor in logical pixels. |
| `telemetry.placement.offset_y` | float | `24.0` | Vertical offset from the anchor in logical pixels. |
| `telemetry.placement.output` | string | `"focused"` | Output to show on: `focused`, `primary`, `all` or a connector name such as `DP-1`. |

#### `[barebones]`

The Bare Bones TTY overlay.

| Key | Type | Default | Description |
|---|---|---|---|
| `barebones.position` | enum | `"bottom"` | Where the TTY overlay sits. Values: `top`, `bottom`, `full`. |
| `barebones.lines` | integer | `12` | Visible lines (ignored when `position = "full"`). |
| `barebones.opacity` | float | `0.85` | Overlay background opacity (0–1). Range 0–1. |
| `barebones.show_ipc_traffic` | boolean | `true` | Echo IPC traffic into the overlay. |
| `barebones.prompt` | string | `"neontv> "` | Prompt for typed IPC commands. |
| `barebones.outline_width` | float | `1.0` | Width of the window outlines drawn in this mode. |
| `barebones.outline_color` | color | `"#39ff14"` | Colour of window outlines. |
| `barebones.text_color` | color | `"#c8ffc8"` | Text colour. |
| `barebones.background` | color | `"#000000"` | Background colour. |
| `barebones.cursor_blink` | boolean | `true` | Blink the text cursor. |

#### `[settings_menu]`

Layout of the Options channel pages.

| Key | Type | Default | Description |
|---|---|---|---|
| `settings_menu.pages` | array of array of string | *(see `config get --layer defaults`)* | Items on each Options page (up to six look best). Item ids: `display`, `keyboard`, `avatar`, `power`, `remote`, `keys`, `audio`, `theme`, `icons`, `sounds`, `input`, `gamepad`, `hotkeys`, `cursor`, `store`, `files`, `telemetry`, `modes`, `system`. |
| `settings_menu.wrap_pages` | boolean | `true` | Paging past the last page wraps around. |
| `settings_menu.show_page_numbers` | boolean | `true` | Show "page 1/3" style numbering. |

#### `[files]`

The Storage channel (file manager).

| Key | Type | Default | Description |
|---|---|---|---|
| `files.show_hidden` | boolean | `false` | Show dot-files. |
| `files.sort_by` | enum | `"name"` | Sort key. Values: `name`, `size`, `modified`, `type`. |
| `files.sort_descending` | boolean | `false` | Reverse the sort order. |
| `files.directories_first` | boolean | `true` | List folders before files. |
| `files.view` | enum | `"grid"` | Layout of the file view. Values: `grid`, `list`. |
| `files.confirm_delete` | boolean | `true` | Ask before deleting. |
| `files.use_trash` | boolean | `true` | Move deleted files to the trash instead of unlinking. |
| `files.mount_removable` | boolean | `true` | Mount removable drives when they are plugged in. |
| `files.start_dir` | string | `"~"` | Folder opened first. |
| `files.bookmarks` | array of string | *(see `config get --layer defaults`)* | Sidebar bookmarks. |
| `files.open_with` | map of array of string | `{}` | MIME glob (`video/*`) → command line; `%f` is replaced by the file path. Unlisted types use the desktop default. |
| `files.extract_to` | enum | `"beside"` | Where archives are extracted. Values: `beside` (Into a folder next to the archive), `ask` (Ask every time). |

#### `[session]`

Session start-up, environment and idle behaviour.

| Key | Type | Default | Description |
|---|---|---|---|
| `session.xwayland` | enum | `"auto"` | X11 application support through xwayland-satellite (sets `DISPLAY` for programs the compositor starts). Values: `auto` (Start `xwayland-satellite` when it is installed), `off` (Never run X11 applications). |
| `session.xwayland_command` | array of string | `["xwayland-satellite"]` | Command that provides Xwayland; the display (`:N`) is appended. |
| `session.terminal` | array of string | `["foot"]` | Terminal command used by `process.spawn {"terminal": true}`. |
| `session.autostart` | array of table | *(see `config get --layer defaults`)* | Programs started with the session (by the compositor). The default starts the sound service and the password prompt for administrator actions (polkit agent). |
| **`session.autostart[]`** | table | | A program started with the session. |
| `session.autostart[].name` | string | `""` | Display name. |
| `session.autostart[].cmd` | array of string | `[]` | Command line. |
| `session.autostart[].delay_ms` | integer | `0` | Delay after session start in milliseconds. |
| `session.autostart[].restart` | enum | `"never"` | Restart policy. Values: `never`, `on_failure`, `always`. |
| `session.env` | map of string | `{}` | Environment variables exported to everything the session starts. |
| **`session.idle`** | table | | Idle behaviour. |
| `session.idle.dim_after_s` | integer | `0` | Dim outputs after this many idle seconds; 0 disables. |
| `session.idle.blank_after_s` | integer | `600` | Blank outputs after this many idle seconds; 0 disables. |
| `session.idle.suspend_after_s` | integer | `0` | Suspend after this many idle seconds; 0 disables. |

#### `[keys]`

NeonKeys, the on-screen keyboard.

| Key | Type | Default | Description |
|---|---|---|---|
| `keys.enabled` | boolean | `true` | Offer the on-screen keyboard. |
| `keys.auto_show` | enum | `"gamepad"` | When it appears by itself. Values: `always` (Whenever an application focuses a text field), `gamepad` (When a text field is focused and the last input came from a gamepad, remote, tablet or touch (no keyboard at hand)), `never` (Only when asked (hotkey, gamepad button, `keys.show`)). |
| `keys.layout` | enum | `"auto"` | Letter arrangement (text goes to text-input applications exactly as shown; others get US key codes). Values: `qwerty`, `qwertz`, `azerty`, `auto` (Follow the active keyboard layout (German and Central European layouts are QWERTZ, French and Belgian AZERTY, the rest QWERTY)). |
| `keys.height` | float | `0.38` | Height as a fraction of the screen (0.2–0.6). Range 0.2–0.6. |
| `keys.resize_windows` | boolean | `true` | Shrink focused windows so the keyboard does not cover them. |

#### `[boot]`

NeonBoot, the start-up sequence and its health checks.

| Key | Type | Default | Description |
|---|---|---|---|
| `boot.enabled` | boolean | `true` | Run NeonBoot when the session starts: the logo (`shell.startup_animation`), checks that every part of the desktop started, the notice, then "Press A to continue" (`shell.press_to_start`). |
| `boot.notice_title` | string | `"Before you start"` | Title of the notice shown while booting. |
| `boot.notice_text` | string | *(see `config get --layer defaults`)* | The notice (empty: none). |
| `boot.check_timeout_s` | integer | `10` | Seconds a check may take before it counts as a problem. Range 1–120. |
| `boot.min_free_gib` | float | `2.0` | Warn when the home directory has less free space than this (GiB). Range 0–1000. |
| `boot.min_battery` | integer | `15` | Warn when the battery is below this (percent) and discharging. Range 0–100. |

#### `[board]`

NeonBoard, the message board: memos, notices and daily activity.

| Key | Type | Default | Description |
|---|---|---|---|
| `board.keep_days` | integer | `365` | Days the board keeps (memos, notices and activity); older ones are dropped. Range 1–36500. |
| `board.system_notices` | boolean | `true` | Post notices about the system: how start-up went, Homebrew Store installs and removals, configuration errors. |
| `board.track_activity` | boolean | `true` | Count how long each channel is used each day. |
| `board.badge` | boolean | `true` | Show the number of unread notices on the corner button that opens the board. |

#### `[power]`

NeonPower: battery, power profiles and the lid.

| Key | Type | Default | Description |
|---|---|---|---|
| `power.lid_close` | enum | `"suspend"` | What closing the lid does on battery. Values: `system` (Leave it to the system (logind's own settings)), `nothing` (Do nothing), `blank` (Turn the screens off until there is input), `lock` (Lock the session (`power.lock_command`)), `suspend` (Suspend to RAM), `hibernate` (Hibernate to disk), `poweroff` (Power off). |
| `power.lid_close_on_ac` | enum | `"suspend"` | What closing the lid does on mains power. Values: `system` (Leave it to the system (logind's own settings)), `nothing` (Do nothing), `blank` (Turn the screens off until there is input), `lock` (Lock the session (`power.lock_command`)), `suspend` (Suspend to RAM), `hibernate` (Hibernate to disk), `poweroff` (Power off). |
| `power.lid_close_docked` | enum | `"nothing"` | What closing the lid does while another screen is connected. Values: `system` (Leave it to the system (logind's own settings)), `nothing` (Do nothing), `blank` (Turn the screens off until there is input), `lock` (Lock the session (`power.lock_command`)), `suspend` (Suspend to RAM), `hibernate` (Hibernate to disk), `poweroff` (Power off). |
| `power.lock_command` | array of string | `["swaylock","-f"]` | The screen locker for the `lock` action (it must support ext-session-lock). |
| `power.low_percent` | integer | `15` | Post a notice (and show it on screen) when the battery falls below this percentage. Range 0–100. |
| `power.critical_percent` | integer | `5` | Below this percentage, do `critical_action`. Range 0–100. |
| `power.critical_action` | enum | `"hibernate"` | What to do when the battery is critically low. Values: `system` (Leave it to the system (logind's own settings)), `nothing` (Do nothing), `blank` (Turn the screens off until there is input), `lock` (Lock the session (`power.lock_command`)), `suspend` (Suspend to RAM), `hibernate` (Hibernate to disk), `poweroff` (Power off). |
| `power.profile_on_battery` | string | `""` | Power profile to switch to when unplugged (`power-saver`, `balanced`, `performance`; empty: leave it). |
| `power.profile_on_ac` | string | `""` | Power profile to switch to when plugged in (empty: leave it). |
| `power.show_battery` | boolean | `true` | Show the battery at the top right of the grid. |

#### `[clipboard]`

NeonClip: the clipboard outlives applications, with a history.

| Key | Type | Default | Description |
|---|---|---|---|
| `clipboard.persist` | boolean | `true` | Keep what was copied after the application closes: NeonTV reads every format and serves the clipboard itself. |
| `clipboard.primary` | boolean | `true` | Do the same for the primary selection (select to copy, middle-click to paste). |
| `clipboard.history` | integer | `30` | Copies kept in the history (`$leader+V`). Range 1–500. |
| `clipboard.max_mb` | integer | `16` | Largest copy kept, in MiB (bigger ones stay with their application). Range 1–1024. |
| `clipboard.ignore_secrets` | boolean | `true` | Leave selections a password manager marks as secret alone: never kept or listed. |

#### `[profiles]`

NeonAvatar: the people who use this NeonTV (profiles and their avatars live in neontvd's data, not here).

| Key | Type | Default | Description |
|---|---|---|---|
| `profiles.pick_at_start` | boolean | `true` | After start-up, ask who is here when there are several profiles. |
| `profiles.show_on_grid` | boolean | `true` | Show the active profile's avatar and name on the grid. |

#### `[remote]`

NeonRemote: IR-pointer remotes paired over Bluetooth (the kernel's hid-wiimote driver).

| Key | Type | Default | Description |
|---|---|---|---|
| `remote.enabled` | boolean | `true` | Use NeonRemotes connected through Bluetooth. |
| `remote.pointer` | enum | `"auto"` | What moves the pointer. Values: `auto` (The sensor bar when the camera sees it, otherwise the gyro), `ir` (Only the sensor bar), `motion` (Only the gyro ("air mouse")). |
| `remote.sensor_bar` | enum | `"below"` | Where the sensor bar sits. Values: `below` (Under the screen), `above` (On top of the screen). |
| `remote.speed` | float | `1.0` | Pointer sensitivity (how far the pointer travels for a turn of the remote). Range 0.2–5. |
| `remote.smoothing` | float | `0.45` | Pointer smoothing (0 = raw, 0.9 = very smooth). Range 0–0.95. |
| `remote.motion_speed` | float | `1.0` | Gyro (air mouse) pointer speed. Range 0.1–10. |
| `remote.invert_x` | boolean | `false` | Mirror the pointer's horizontal movement (if it moves the wrong way). |
| `remote.invert_y` | boolean | `false` | Mirror the pointer's vertical movement. |
| **`remote.calibration`** | table | | Pointer calibration. |
| `remote.calibration.x_offset` | float | `0.0` | Horizontal offset (fraction of the screen). |
| `remote.calibration.y_offset` | float | `0.0` | Vertical offset (fraction of the screen). |
| `remote.calibration.x_scale` | float | `1.0` | Horizontal gain. |
| `remote.calibration.y_scale` | float | `1.0` | Vertical gain. |
| `remote.buttons` | map of string | *(see `config get --layer defaults`)* | Button → action: `a`, `b`, `one`, `two`, `plus`, `minus`, `home`, `up`, `down`, `left`, `right` (gamepad action names; A held then B picks up a tile). |
| `remote.gestures` | map of string | *(see `config get --layer defaults`)* | Gesture → action (empty: off): `shake`, `tilt_left`, `tilt_right` (roll the remote past 50° and hold), `flick_up`, `flick_down`. |
| `remote.accel_g` | float | `100.0` | Accelerometer units per g (driver dependent). At least 1. |
| `modes` | map of table | *(see `config get --layer defaults`)* | Mode profiles, keyed by name. Each profile is a partial configuration applied while the mode is active. |

#### `[modes.<name>]`

A mode profile.

| Key | Type | Default | Description |
|---|---|---|---|
| **`modes.<name>`** | table | | A mode profile. |
| `modes.<name>.description` | string | `""` | One-line summary shown by mode switchers. |
| `modes.<name>.icon` | string | `""` | Icon name for mode switchers. |
| `modes.<name>.inherits` | string | `""` | Mode whose profile is applied first; empty for none. |
| `modes.<name>.compose` | map of string | `{}` | Config subtree → mode: copy that subtree from another mode's result (later, deeper paths win). |
| `modes.<name>.overrides` | table (free-form) | `{}` | Partial configuration applied while this mode is active. May not contain `modes` or `general.mode`. |
<!-- END CONFIG REFERENCE -->

## 7. IPC protocol

### 7.1 Transport

* **Socket:** `ipc.socket_path` if set, else `$NEONTV_SOCKET`, else `$XDG_RUNTIME_DIR/neontv/neontv.sock`, else `/tmp/neontv-$UID/neontv.sock`. The directory is created `0700` and the socket is `0600`. A stale socket file is replaced; a live one makes the second daemon refuse to start.
* **Access control:** peer credentials (`SO_PEERCRED`) are checked on connect. Only the daemon's own uid and `ipc.allowed_uids` are accepted.
* **Framing:** UTF-8 JSON, **one message per line** (`\n`-terminated). Lines longer than `ipc.max_message_bytes` close the connection with a `LIMIT_EXCEEDED` error. This framing makes `socat - UNIX-CONNECT:$sock` and `neontvctl raw` usable for debugging.
* **Messages:** [JSON-RPC 2.0](https://www.jsonrpc.org/specification). Requests carry an `id`; notifications do not. Batches (a JSON array on one line) are supported. Synchronous results are returned as one array; results of deferred methods (`pkg.search`, `pkg.info`, `pkg.review`, `pkg.installed`, `pkg.updates`, routed calls) arrive as separate responses.

```text
→ {"jsonrpc":"2.0","id":1,"method":"config.set","params":{"path":"grid.columns","value":5}}
← {"jsonrpc":"2.0","id":1,"result":{"generation":2,"mode":"classic","changes":[{"path":"grid.columns","old":4,"new":5}],"warnings":[]}}
```

### 7.2 Errors

| Code | Name | Meaning |
|---|---|---|
| -32700 | `PARSE_ERROR` | The line is not valid JSON. |
| -32600 | `INVALID_REQUEST` | Not a JSON-RPC 2.0 message. |
| -32601 | `METHOD_NOT_FOUND` | Unknown method in a daemon namespace. |
| -32602 | `INVALID_PARAMS` | Bad or missing parameters, or a malformed path. |
| -32603 | `INTERNAL_ERROR` | Bug in neontvd. |
| -32000 | `CONFIG_INVALID` | The change would make the configuration invalid; `data.diagnostics` lists why. Nothing was applied. |
| -32001 | `UNKNOWN_PATH` | The config path does not exist. |
| -32002 | `UNKNOWN_MODE` | No such mode profile. |
| -32003 | `PROVIDER_UNAVAILABLE` | No component provides that namespace, or it disconnected mid-call. |
| -32004 | `PROVIDER_TIMEOUT` | The provider did not answer within `ipc.provider_timeout_ms`. |
| -32005 | `FORBIDDEN` | Reserved namespace or topic, namespace owned by another client, or uid not allowed. |
| -32006 | `IO_ERROR` | Filesystem or process error. |
| -32007 | `LIMIT_EXCEEDED` | `ipc.max_clients` or `ipc.max_message_bytes` exceeded. |
| -32008 | `NOT_FOUND` | Unknown job or subscription. |
| -32010 | `PKG_ERROR` | A package tool failed. |
| -32011 | `PKG_BACKEND_UNAVAILABLE` | Backend disabled, or its tools are missing. |
| -32012 | `PKG_REVIEW_REQUIRED` | AUR install without `"reviewed": true` (see [8.3](#83-aur-review-policy)). `data` names the packages. |

### 7.3 Events

Subscribe with `events.subscribe {"topics": [glob...], "paths": [glob...]}`. Events arrive as notifications:

```json
{"jsonrpc":"2.0","method":"event","params":{"sub":1,"seq":42,"topic":"mode.changed","time_ms":1764624000000,"data":{"from":"classic","to":"expert","description":"…","icon":"…"}}}
```

* Topic globs are dot-separated: `*` matches within a segment and `**` across segments. A pattern also matches every descendant, so `pkg` receives `pkg.job.progress`.
* `paths` filters `config.changed` events to changes under those config paths. Changes are trimmed per subscriber, and an event left with nothing in it is not sent.
* `seq` increases monotonically across the daemon.
* Each client has a queue of `ipc.event_queue_limit` undelivered events. Past that, events are dropped. When delivery resumes, the client first gets an `ipc.overflow` event (`sub` 0, `data.dropped`).

| Topic | Data |
|---|---|
| `config.changed` | `source` (`ipc`, `file`, `mode`, `reset`, `save`), `generation`, `changes: [{path, old, new}]` |
| `config.reloaded` | `generation`, `changes` (count), `diagnostics` |
| `config.error` | `source`, `message`, `diagnostics` (the previous configuration stays active) |
| `mode.changed` | `from`, `to`, `description`, `icon` |
| `theme.changed` | `pack`, `variant`, `overrides` (any `theme.*` change) |
| `icons.changed` | `pack`, `fallback` (any `icons.*` change) |
| `client.connected` / `client.disconnected` | `client`, `uid`, `pid` / `name` |
| `provider.registered` / `provider.unregistered` | `namespace`, `client` |
| `ipc.traffic` | Every request (`dir: "in"`, `method`, `id`, truncated `params`) and response (`dir: "out"`, `ok`, `error`) while `ipc.log_traffic` is on |
| `ipc.overflow` | `dropped` |
| `process.exited` | `pid`, `code` |
| `pkg.job.queued` | `job`, `plan` |
| `pkg.job.started` | `job`, `pid`, `argv` |
| `pkg.job.progress` | `job`, `stage`, `percent`, `package`, `current`, `total`, `message` |
| `pkg.job.log` | `job`, `stream` (`stdout`/`stderr`), `line` |
| `pkg.job.finished` | `job`, `outcome: {success, exit_code, cancelled, error}` |

Clients can publish their own topics with `events.emit`. Topics in the daemon's namespaces are reserved. The compositor publishes:

| Topic | Data |
|---|---|
| `window.opened` | `window`, `app_id`, `title`, `channel` (null for system prompts), `created_channel`, or `prompt: true` |
| `window.closed` | `window`, `channel`, `channel_removed` |
| `channel.opened` | `channel`, `kind` (and `screen` for a channel on an extended screen) |
| `channel.preview` | `channel`, `kind`, `title`, `jingle` — its preview card opened |
| `channel.grabbed` | `channel`, `page`, `slot` — a tile was picked up |
| `channel.moved` | `channel`, `page`, `slot`, `swapped_with` — a tile was dropped in a new place |
| `channel.dropped` | `moved: false` — a tile was put back where it was |
| `channel.closed` | `channel` (`preview: true` when a preview card closed) |
| `grid.page` | `page` |
| `grid.hover` | `target` (`{kind: "tile", page, slot}`, `corner_left`, `page_next`, `back`, …), `channel` — the pointer or selection moved onto it |
| `compositor.frame` | `fps`, `avg_ms`, `max_ms`, once a second while `telemetry.enabled` |
| `session.locked` | `locked` — a locker locked or unlocked the session |
| `session.idle` | `dimmed`, `blanked` — `session.idle` dimmed, blanked or woke the screen |
| `keys.visible` | `visible`, `auto` — NeonKeys appeared or went away |
| `keys.text_input` | `active` — an application's text field took or lost the keyboard |
| `keys.pressed` | `key` |
| `remote.connected` / `remote.disconnected` | `player` (and `virtual` for injected remotes) |
| `remote.gesture` | `gesture`, `action` |
| `boot.started` | `logo` — NeonBoot began |
| `boot.checked` | `ok`, `summary`, `checks: [{id, label, status, detail}]`, `problems` — every check has answered |
| `boot.done` | as `boot.checked`, plus `duration_ms` — NeonBoot gave way to the grid |
| `board.changed` | `action` (`posted`, `read`, `deleted`), `id`, `kind`, `day`, `unread` — from neontvd |
| `profile.changed` | `action` (`created`, `updated`, `deleted`, `selected`), `id`, `active` — from neontvd |
| `picker.changed` | `open` — "Who's here?" appeared or went away |
| `mixer.changed` | `output`, `volume`, `muted`, `input`, `mic_volume`, `mic_muted`, `streams` — from the sound service, after any change |
| `mixer.osd` | `kind` (`volume`, `mic`, `app`), `label`, `value`, `muted` — a key changed a level (the compositor shows it) |
| `media.command` | `action`, `player`, `title`, `artist` |
| `keyboard.layout` | `index`, `name`, `code` — the active keyboard layout changed |
| `clipboard.changed` | `id`, `kind`, `preview` — something new is on the clipboard |
| `ime.connected` | `connected` — an input method connected or went away |
| `ime.commit` | `text` — the input method committed text to a field |
| `input.gesture` | `kind` (`swipe`, `pinch`), `fingers`, `direction`, `action` — a shell gesture was recognised |
| `power.changed` | as `power.state` — the battery, the plug or the profile changed |
| `power.lid` | `closed`, `action`, `docked` |
| `power.action` | `action` — a power action ran |
| `display.changed` | `layout`, `screens: [{name, x, y, w, h, primary, mirror, channel}]` — the screens or their arrangement changed |
| `display.night_light` | `temperature`, `strength` — night light's temperature changed |
| `telemetry.sample` | as `telemetry.get` (without histories), every sample while `telemetry.enabled` |

The sound service publishes `sound.spectrum` (`bands`: 0–1 per band, `audio.visualizer.fps` times a second while the visualiser is leased).

### 7.4 Providers

A component claims a namespace with `provider.register {"namespace": "grid"}`. Calls to `grid.*` from any client are then forwarded to it. The daemon rewrites the id to `"r<n>"`, waits up to `ipc.provider_timeout_ms` for the provider's response, and relays it to the caller with the original id. Notifications are forwarded without waiting. When the provider disconnects, the namespace is released and pending calls fail with `PROVIDER_UNAVAILABLE`.

Reserved namespaces: `neontv`, `config`, `mode`, `events`, `provider`, `pkg`, `process`, `theme`, `icons`, `client`, `ipc`.

`neontv-compositor` provides `grid`, `channel`, `window`, `compositor`, `session`, `telemetry`, `display`, `keys`, `remote`, `boot`, `picker`, `power`, `keyboard` and `clipboard`; `neontv-sound` provides `sound`, `mixer` and `media`; and while they run, `neontv-store` provides `store`, `neontv-settings` `settings`, `neontv-files` `files`, `neontv-board` `boardview` and the password prompt `polkit`. neontvd itself keeps the board (`board`) and the profiles (`profile`) (see [7.5](#75-method-reference)). The default hotkeys and corner buttons call them.

### 7.5 Method reference

Parameters are named (a JSON object). Unless noted, results are returned immediately.

**Daemon**

| Method | Params | Result |
|---|---|---|
| `neontv.hello` | `client` (name shown in stats/traffic), `protocol` | server, version, protocol, client_id, pid, socket, mode, generation |
| `neontv.ping` | – | `"pong"` |
| `neontv.version` | – | `version`, `protocol` |
| `neontv.methods` | – | `daemon` (method names), `providers` (namespaces) |
| `neontv.stats` | – | uptime, counters, job summary, connected clients |
| `neontv.shutdown` | – | `true`, then the daemon exits |

**Configuration**

| Method | Params | Result |
|---|---|---|
| `config.get` | `path` (empty: whole tree), `layer`: `effective`\|`defaults`\|`files`\|`mode`\|`runtime` | the value; `UNKNOWN_PATH` if absent in that layer |
| `config.set` | `path`, `value`, `scope`: `global`\|`mode`, `persist`: bool | `generation`, `mode`, `changes`, `warnings`, `persisted` (file, if persisted) |
| `config.apply` | `ops: [{"op":"set","path","value","scope"?} \| {"op":"reset","path"?,"scope"?}]` | same as `config.set`; all-or-nothing |
| `config.reset` | `path`? (all if absent), `scope`? (both if absent) | same as `config.set` |
| `config.reload` | – | same as `config.set`, or `CONFIG_INVALID` (previous config kept) |
| `config.save` | `paths`? (all runtime overrides if absent) | `file`, `written` (paths) |
| `config.dump` | `layer`, `format`: `json`\|`toml`\|`annotated` | the tree, or a TOML string |
| `config.schema` | – | JSON Schema (draft 2020-12) |
| `config.keys` | `prefix` | `[{path, type, section, default, description, values}]` |
| `config.files` | – | `sources`, `loaded`, `watching` |
| `config.diagnostics` | – | `[{severity, source, path, message}]` |

**Modes, theme and icons**

| Method | Params | Result |
|---|---|---|
| `mode.get` | – | `mode`, `description`, `icon`, `cycle`, `available` |
| `mode.list` | – | `[{name, description, icon, inherits, active}]` |
| `mode.set` | `mode` | like `config.set` |
| `mode.cycle` | `delta` (default 1; -1 = previous) | like `config.set` |
| `theme.get` / `icons.get` | – | `pack` (+ `variant` / `fallback`) |
| `theme.set` / `icons.set` | `pack`, `persist` | like `config.set`; emits `theme.changed` / `icons.changed`. Unknown packs fail with `NOT_FOUND` (`data.available` lists the installed ones). |
| `theme.list` / `icons.list` | – | installed packs: `[{id, name, version, author, license, path, builtin, warnings, active}]` |
| `theme.install` / `icons.install` | `path` (a directory, `.tar`, `.tar.gz`/`.tgz` or `.tar.zst`/`.tzst`), `activate` | `installed` (the pack), and the `config.set` result when activated. Installs to `$XDG_DATA_HOME/neontv/{themes,icons}/<id>`, replacing an older copy atomically; re-installing the active pack reloads it live. |

**Events, providers and processes**

| Method | Params | Result |
|---|---|---|
| `events.subscribe` | `topics` (default `["**"]`), `paths` | `subscription` id |
| `events.unsubscribe` | `subscription` | `true` |
| `events.emit` | `topic` (non-reserved), `data` | `seq` |
| `events.topics` | – | topics the daemon emits |
| `provider.register` | `namespace` | `namespace` |
| `provider.unregister` | `namespace` | `true` |
| `provider.list` | – | `{namespace: client_id}` |
| `process.spawn` | `cmd: [..]`, `terminal`: bool (prefix `session.terminal`), `env`, `cwd` | `pid`, `argv`; later `process.exited` |

**Packages** (see [section 8](#8-package-engine-homebrew-store))

| Method | Params | Result |
|---|---|---|
| `pkg.backends` | – | `[{id, name, available, can_modify, tool, detail}]` |
| `pkg.categories` | – | category names in display order |
| `pkg.search` *(deferred)* | `query`, `backends`? / `backend`?, `limit`? | `results: [Package]`, `errors: {backend: message}` |
| `pkg.info` *(deferred)* | `id` | `Package` plus `depends`, `optional_depends`, `make_depends`, `licenses`, sizes, `fields` |
| `pkg.review` *(deferred)* | `id` (AUR) | `package`, `base`, `url`, `pkgbuild` |
| `pkg.installed` *(deferred)* | `backend`? | `results`, `errors` |
| `pkg.updates` *(deferred)* | `backend`? | `results: [{id, name, from, to}]`, `errors` |
| `pkg.install` | `packages: ["<backend>:<name>"]`, `reviewed`, `dry_run` | `jobs: [{job, backend, operation, argv}]` or `plans` |
| `pkg.remove` | `packages`, `dry_run` | as above |
| `pkg.upgrade` | `packages`? or `backend`? (everything if neither), `dry_run` | as above |
| `pkg.jobs` | `job`? | job list, or one job with its `log` |
| `pkg.cancel` | `job` | `state`: `cancelled` (was queued) or `cancelling` (was running) |

A `Package` is `{id, backend, name, version, description, repo, installed, installed_version, category, url, votes, popularity, maintainer, out_of_date, keywords}`.

**Compositor** (provided by `neontv-compositor`)

| Method | Params | Result |
|---|---|---|
| `grid.home` | – | Back to the grid (in Store mode: open the Store); returns the grid state |
| `grid.page` | `delta` (default 1) or `index` | `page` |
| `grid.select` | `direction`: `left`\|`right`\|`up`\|`down` | `selection` |
| `grid.activate` | – | `action` taken for the selection |
| `grid.state` | – | `view` (`grid`, `focus` or `preview` with its `channel`), `page`, `pages`, `selection`, `hover`, `layout`, `tiles` (with `dragging`, `drop_target`), `drag` (`channel`, `from`, `over`), `preview` (`channel`, `rect`, `progress`, `buttons`) |
| `channel.list` | – | channels with `kind`, `page`, `slot`, `windows`, `overlays`, `focused` |
| `channel.open` | `channel`, or `page` + `slot` | `channel`; starts its `exec` when it has no window (no preview card) |
| `channel.preview` | `channel` | shows its preview card; the grid state |
| `grid.grab` | – | picks up the selected (or hovered) tile, or drops the one carried; `grabbed`, `state` |
| `channel.close` | – | `true` (back to the grid) |
| `channel.move` | `channel`, `page`, `slot` | `true`; swaps with whatever is there |
| `window.list` | – | windows with `id`, `app_id`, `title`, `channel`, `presentation`, `geometry`, `focused`, `screen` (the extended screen it shows on) |
| `window.close` | `id` (default: the focused window) | `true` (asks the client to close) |
| `window.focus` | `id` | `true`; opens its channel with that window on top |
| `compositor.state` | – | `backend`, `wayland_display`, `xwayland_display`, output size, counts, `ipc`, `locked`, `shader` (`path` asked for, `active`, `error`) |
| `compositor.screenshot` | `path`, `cursor` (default false), `output` (default the primary) | `path`, `width`, `height` (answered after the next frame; every backend) |
| `display.list` | – | `layout`, `night_light` (`enabled`, `temperature`, `tint`), `outputs: [{name, make, model, physical_mm, enabled, active, primary, mirror, x, y, width, height, scale, transform, mode, modes: [{width, height, refresh, preferred}], channel, gamma}]` (`gamma`: `client`, `night_light` or null) |
| `display.identify` | `seconds` (default 3) | shows each screen's number and name on it; `screens` |
| `keys.state` | – | `visible`, `auto_shown`, `shift`, `symbols`, `text_input` (a field is active), `purpose`, `typed`, `panel`, `keys: [{key, rect}]` |
| `keys.show` / `keys.hide` / `keys.toggle` | – | shows or hides NeonKeys; the state |
| `keys.press` | `key`: a character, or `backspace`, `enter`, `shift`, `space`, `left`, `right`, `page`, `hide` | presses a key of the panel; the state |
| `keys.type` | `text` | types text (committed to a text field, else key presses); the state |
| `boot.state` | – | `active`, `stage` (`logo`, `checks`, `leaving`), `elapsed_ms`, `ok`, `summary`, `checks`, `problems`, `last` (the last finished run) |
| `boot.run` | – | starts NeonBoot again; the state |
| `boot.continue` | `force` | goes on (as a press; `force` even while checking); the state |
| `picker.state` | – | `active` (profile id), `count`, `picker` (the highlighted card while "Who's here?" shows), `chip` |
| `picker.open` / `picker.close` | – | shows or hides "Who's here?"; the state |
| `board.state` | – | `unread`, `today` (as `board.day`) |
| `board.day` | `day` (`YYYY-MM-DD`, default today) | `day`, `title`, `today`, `entries: [{id, kind (memo, notice), day, time_ms, title, text, color, app, icon, author, read}]` (newest first), `activity: [{app, label, seconds}]`, `active_s`, `unread` |
| `board.month` | `month` (`YYYY-MM`) or `day` | `month`, `title`, `first_weekday` (0 = Sunday), `days_in_month`, `today`, `days: [{day, memos, notices, unread, active_s}]` (days with something on them) |
| `board.post` | `text`, `color`, `day`, `author` (a profile id), `title` | a memo; the entry |
| `board.notify` | `title`, `text`, `app`, `icon`, `day` | a notice (unread); the entry |
| `board.read` | `id`, `ids`, `day` (default today) or `all` | marks notices read; `marked`, `unread` |
| `board.delete` | `id` | removes a memo or notice; the entry |
| `board.track` | `app`, `label`, `seconds` (at most 3600) | counts use of `app` today (the compositor reports channels) |
| `profile.list` | – | `active`, `profiles: [{id, name, avatar, color, created_ms}]` |
| `profile.create` | `name` (unique, at most 24 characters), `avatar` (parts; default a random one), `color` | the profile (the first becomes active; at most 12) |
| `profile.update` | `id`, and `name`, `avatar`, `color` | the profile |
| `profile.delete` | `id` | the profile (another becomes active) |
| `profile.select` | `id` | makes them the one here |
| `profile.random` | `seed` | a random avatar (the same seed, the same avatar) |
| `boardview.state` | – | the board app: `month`, `day`, `loaded`, `memos`, `notices`, `usage`, `marked_days`, `author` |
| `boardview.select` / `boardview.flip` | `day` / `delta` (months) | shows a day / another month; the state |
| `boardview.post` / `boardview.remove` | `text`, `paper` (0–5) / `id` | as the app's buttons (memos are by the active profile); the state |
| `remote.state` | – | `enabled`, `calibrating`, `remotes: [{player, virtual, battery, address, ir_visible, gyro, held, accel, devices}]` |
| `remote.inject` | `player` (default 1), `events: [{type: "button", button, pressed} \| {type: "ir", dots: [[x, y]…]} \| {type: "accel", x, y, z} \| {type: "gyro", x, y, z}]` (camera pixels 1024×768; each `ir`/`accel`/`gyro` event ends a report; `at_ms` offsets its time) | the state |
| `remote.calibrate` | `corner`: `start` (targets on screen), `top_left`, `bottom_right` (record where the remote points for the target at 10 % / 90 %), `cancel`, `reset` | what was recorded; with both, the saved `calibration` |
| `compositor.tablet` | `x`, `y`, `pressure` (0–1), `down` (tip), `out` (leave proximity) | moves the virtual tablet's pen; `near`, `down`, `x`, `y` |
| `compositor.pointer` | `x`, `y` | synthetic pointer motion; returns position and hover |
| `compositor.click` | `x`?, `y`?, `button`? | synthetic click |
| `compositor.button` | `pressed`, `button`? (default left) | synthetic press or release (hold to drag); `view`, `drag` |
| `compositor.key` | `codes`: evdev key codes | synthetic key presses (pressed in order, released in reverse); returns `view`, `selection`, `mode` |
| `session.exit` | – | `true`; stops the compositor |
| `session.autostart` | – | autostart entries: `name`, `cmd`, `restart`, `running`, `pid`, `starts`, `pending` |
| `compositor.console` | `lines`? (default 50), `run`? (a console command) | `active`, `input`, `lines: [{kind, text}]` (kinds `<` event, `>` call, `$` input, `=` result, `!` error) |
| `telemetry.get` | `history`: bool | `enabled`, `sampling`, `sample` (`cpu`, `cores`, `mem_used`, `mem_total`, `swap_used`, `swap_total`, `gpu`, `cpu_temp`, `gpu_temp`, `net_rx`, `net_tx`, `disk_read`, `disk_write`, `procs: {pid: {cpu, rss, processes}}`), `fps`, `frame_ms`, `ipc_rate`, `channels: {channel: pid}`, and `history: {metric: [values]}` |

The synthetic input methods exist for automation and tests (the headless backend has no input devices).

**Sound** (provided by `neontv-sound`, see [section 9](#9-sound-service))

| Method | Params | Result |
|---|---|---|
| `sound.play` | `cue` or `file`, `volume`? (× `audio.sfx.volume`), `pitch`? (playback speed) | `played`, `cue`, `file`, `audible`, or `reason` when nothing played |
| `sound.state` | – | `output`, `output_error`, `audible`, `devices`, `sfx` (`enabled`, `pack`, `played`, `last`), `jingle` (the channel whose jingle is playing), `music` (`enabled`, `scene`, `track`, `volume`, `ducked`, `error`), `visualizer` (`enabled`, `active`, `capturing`, `error`) |
| `sound.cues` | – | `pack`, `cues: {cue: file}`, `tracks: {scene: file}`, `available: [{cue, when}]` |
| `sound.jingle` | `channel` (its generated tune) or `file` | `played`, `channel`, `generated`, `seconds`, `notes`, `audible` |
| `mixer.state` | – | `available` (or `error`), `outputs` / `inputs: [{id, index, label, icon, volume, muted, default}]`, `streams` / `recordings: [{index, app, title, icon, volume, muted, device, corked}]`, `default_output`, `default_input`, `summary` |
| `mixer.default` | `kind` (`output`, `input`), `id` | sets the default device; the state |
| `mixer.volume` | `target` (`output`, `input`, `output:<id>`, `input:<id>`, `stream:<index>`, `recording:<index>`; default `output`), `value` (0–1.5) or `delta` (a number, or `step` / `-step`), `osd` | the state |
| `mixer.mute` / `mixer.mic_mute` | `target` (default `output` / `input`), `muted` (default: toggle), `osd` | the state |
| `mixer.move` | `stream`, `output` | plays an application on another output; the state |
| `media.state` | – | `players: [{bus, name, status, title, artist, album}]`, `active` |
| `media.play_pause` / `play` / `pause` / `next` / `previous` / `stop` | `player` (optional) | sends it to the player; `player`, `action` |
| `compositor.gesture` | `kind` (`swipe`, `pinch`, `hold`), `fingers` (3), `dx`, `dy`, `scale`, `cancelled`, `steps` | plays a touchpad gesture; `view`, `page` |
| `ime.state` | – | `connected`, `active` (a field is composing), `grab` (it has the keyboard), `preedit`, `committed`, `surrounding: {text, cursor, anchor}`, `cursor` (the field's text cursor), `popups: [{x, y, w, h}]` |
| `clipboard.list` | – | `persist`, `overlay`, `reading`, `primary` (its preview), `history: [{id, kind (text, image, files, other), preview, mimes, bytes, pinned}]` |
| `clipboard.text` | `id` (default the newest) | `id`, `text`, `kind` |
| `clipboard.set` | `text` | makes it the clipboard; `id` |
| `clipboard.use` | `id` | makes an earlier copy the clipboard again |
| `clipboard.pin` / `clipboard.delete` | `id`, `pinned` | the list |
| `clipboard.clear` | – | forgets every unpinned copy |
| `clipboard.show` / `clipboard.hide` | – | the NeonClip overlay |
| `keyboard.state` | – | `active`, `layouts: [{name, code, variant}]`, `options`, `repeat_rate`, `repeat_delay`, `keys_letters` |
| `keyboard.next` / `keyboard.set` | `delta` (default 1) / `index` | switches layout; the state |
| `power.state` | – | `battery` (`percent`, `status`, `minutes` left or to full), `ac`, `profiles` (`active`, `available`), `lid_closed`, `lid_inhibited` |
| `power.profile` | `profile` | switches the power profile |
| `power.lid` | `closed` | as if the lid closed or opened (runs the lid action) |
| `power.action` | `action` (`nothing`, `blank`, `lock`, `suspend`, `hibernate`, `poweroff`) | runs it now |
| `sound.visualizer` | `active` (default `true`) | the visualiser state; `true` leases capture for 5 s (renew to keep it), `false` stops it |

**Store** (provided by `neontv-store` while the Store runs, see [8.6](#86-the-store-app))

| Method | Params | Result (all return the Store state) |
|---|---|---|
| `store.state` | – | `connected`, `tab`, `query`, `category`, `categories`, `loading`, `status`, `results`, `packages: [{id, installed, update_to, busy}]`, `updates`, `details`, `review_open`, `confirm_remove`, `jobs` |
| `store.search` | `query`, `category`? | searches (an empty query searches the category's first keyword) |
| `store.tab` | `tab`: `discover`\|`installed`\|`updates`\|`activity` | switches tab |
| `store.open` / `store.close` | `id` / – | opens or closes the details panel |
| `store.install` / `store.remove` | `id` | as clicking the button: AUR packages show their PKGBUILD first, removal asks first |
| `store.accept_review` | `id` | installs an AUR package after its PKGBUILD was shown |

**Options** (provided by `neontv-settings` while it runs, see [13](#13-options-channel))

| Method | Params | Result (all return the Options state) |
|---|---|---|
| `settings.state` | – | `connected`, `page`, `pages` (item ids per page), `item`, `status`, `rows: [{path, kind, value, modified}]`, `packs`, `modes`, `pairs` (System information) |
| `settings.open` | `item` | opens an item (`display`, `theme`, …); `NOT_FOUND` for unknown ids |
| `settings.back` | – | back to the item pages |
| `settings.page` | `page` | shows an item page (0-based) |
| `settings.set` | `path`, `value` | sets a key of the open item, applied live and saved (`NOT_FOUND` for keys not on it) |
| `settings.screen` | `output`, and `key` + `value` (`layout`, `primary`, `mode`, `transform`, `scale`, `enabled`, `channel`) or `x` + `y` (move, snapping to the other screens' edges) | as the Display item's screen panel; the state includes `screens` and `screen` |
| `settings.keyboard` | `action`: `select` / `remove` (`index`), `move` (`index`, `delta`), `search` (`query`), `add` (`code`), `variant` (`variant`, for the selected layout), `option` (`family`: `switch`, `caps`, `compose`, `altwin`; `value`) | as the Keyboard item's controls; the state includes `keyboard` (`layout`, `variant`, `options`, `selected`, `results`) |
| `settings.mixer` | `action`: `default` (`kind`, `id`), `volume` (`target`, `value`), `mute` (`target`, `muted`), `move` (`stream`, `output`) | as the Audio item's controls; the state includes `mixer` (the summary) and `power` |
| `settings.avatar` | `action`: `new` (`name` optional: "Player N"), `edit` (`id`), `part` (`part`), `set` (`value`, `part` optional), `random`, `name` (`name`), `color` (`value`: an accent index), `activate`, `delete` | as the NeonAvatar studio's buttons, on the profile being edited; the state includes `profiles` and `studio` |
| `settings.remote` | `action`: `search`, `stop`, `pair`, `forget` (with `address`), `calibrate` | as the NeonRemote item's buttons; the state includes `bluetooth` (`adapter`, `discovering`, `remotes`, `error`, `busy`) and `remote_cards` |

**Storage** (provided by `neontv-files` while it runs, see [14](#14-storage-channel))

| Method | Params | Result (all return the Storage state) |
|---|---|---|
| `files.state` | – | `connected`, `cwd`, `in_trash`, `entries` (`name`, `kind`, `is_dir`, `size`; in the trash `name`, `original`), `visible`, `selected`, `clipboard`, `busy`, `dialog`, `status`, `drives` |
| `files.go` | `path` (`~` expands; `trash:` for the trash) | opens a folder |
| `files.select` | `names` | selects entries of the current folder |
| `files.run` | `action`, `input`? | `back`, `up`, `select_all`, `open`, `copy`, `cut`, `paste`, `rename` (`input`: new name), `mkdir` (`input`: name), `delete`, `extract`, `restore`, `empty_trash`, `toggle_hidden`; confirmations are implied |

**Password prompt** (provided by the `neontv-polkit prompt` window while it shows, see [15.3](#153-administrator-prompts-polkit))

| Method | Params | Result |
|---|---|---|
| `polkit.state` | – | `action`, `message`, `identities`, `identity`, `prompt`, `echo`, `ready`, `busy`, `error`, `info` |
| `polkit.respond` | `text` | answers the waiting question (the password); the state |
| `polkit.identity` | `name` | authenticates as another listed user; the state |
| `polkit.cancel` | – | dismisses the prompt (the request is cancelled) |

## 8. Package engine (Homebrew Store)

### 8.1 Backends

`store.backends` lists backends in priority order. Backends whose tools are missing are skipped automatically, so the same configuration works on Arch, Debian/Ubuntu, Fedora with Flatpak, and so on.

| Backend | Queries | Changes | Root |
|---|---|---|---|
| `pacman` | `pacman -Ss`, `-Si`, `-Qn`; updates via `checkupdates` (pacman-contrib) or `pacman -Qu` | `pacman -S --needed`, `-Rns`, `-Syu` (`--noconfirm`) | via `store.elevate` |
| `aur` | AUR RPC v5 over HTTPS (`store.aur.rpc_url`), `pacman -Qm`; updates via `paru/yay -Qua` | `paru` or `yay` (`store.aur.helper`) with `--sudo <elevate>`; removal via pacman | helper calls the elevate command |
| `apt` | `apt-cache search/show`, `dpkg-query`, `apt list --upgradable` | `apt-get` with `APT::Status-Fd` progress | via `store.elevate` |
| `flatpak` | `flatpak search/list/remote-ls/info` | `flatpak install/uninstall/update --noninteractive` (`store.flatpak.scope`) | Flatpak's own polkit |

All tools run with `LC_ALL=C` so their output can be parsed reliably. Package ids are `<backend>:<name>`, for example `aur:paru-bin`, `pacman:firefox` or `flatpak:org.libretro.RetroArch`. Package names starting with `-` are refused.

Upgrading a subset of pacman packages is done as `-Syu --needed <pkgs>`, because Arch does not support partial upgrades. `store.pacman.sysupgrade_on_install` applies the same rule to installs.

### 8.2 Categories

The AUR and pacman have no categories. NeonTV assigns one of `Emulators`, `Games`, `Audio`, `Video`, `Graphics`, `Internet`, `Office`, `Development`, `System` or the fallback `Utilities`:

1. `store.category_overrides` (exact package name) wins.
2. Otherwise the first rule in `store.categories` whose keywords match the package name, description or AUR keywords. Words are matched whole; build-variant suffixes like `-git` and `-bin` are ignored.
3. Otherwise a section hint from the tool (apt sections such as `universe/games`).
4. Otherwise `store.fallback_category`.

### 8.3 AUR review policy

AUR packages are build scripts written by users. With `store.aur.require_review = true` (the default), `pkg.install` refuses AUR packages unless the request says `"reviewed": true`. The Store shows the PKGBUILD from `pkg.review` first, and `neontvctl pkg install` prints it and asks for confirmation when run in a terminal.

### 8.4 Elevation

`store.elevate` is the command prefix used to gain root: `pkexec` by default, or for example `sudo -n`, `doas -n` or `run0`. Because pkexec clears the environment, variables are passed as `pkexec env LC_ALL=C …`. A polkit authentication agent must be running for pkexec to show a password prompt. NeonTV will ship its own agent in Phase 4; until then, any agent works (polkit-gnome, lxqt-policykit, hyprpolkitagent, …).

### 8.5 Jobs

Changes run as jobs, **one at a time**, because every system package manager holds a global lock. A job emits `pkg.job.queued`, `started`, `progress`, `log` and `finished`. Progress is parsed from the tools' own output:

| Source | Progress |
|---|---|
| pacman | resolve 0–5%, download 5–45% (per package), checks 45–50%, install/remove 50–97% (per package), hooks 98% |
| AUR helper | resolve 0–5%, build 5–75% (per package, from makepkg `==>` lines), checks, install 80–98% |
| apt | `dlstatus` → 0–40%, `pmstatus` → 40–100% |
| flatpak | `n/m` and `NN%` from its progress lines |

`pkg.cancel` removes a queued job immediately. For a running job it sends SIGTERM to the job's process group (SIGKILL after 5 s). Steps already running as root through the elevate command cannot be signalled by the user and run to completion; this is a deliberate limit, because aborting a package transaction half-way is worse.

`dry_run: true` returns the exact command lines without running anything.

### 8.6 The Store app

`neontv-store` is the Homebrew Store channel: a Slint app that the Store channel starts (`exec = ["neontv-store"]`, `app_id = "org.neontv.Store"`), so it opens full screen from its tile, and in Store mode from `grid.home`.

* **Discover**: type and press Enter to search every backend at once (`store.search_limit` results). The category chips (`store.categories`) filter results; with nothing typed, a category searches its first keyword.
* **Installed**, **Updates** (with a count badge and *Update everything*) and **Activity** (every job with its state, message and progress, and *Cancel* while it is queued or running).
* **Cards** show the package's monogram and backend, version, description and category, with *Install*, *Update* or *Remove*. While a job changes a package its card shows the job's progress and message; queued jobs wait visibly.
* **Details** (click a card): description, repository, maintainer, votes, dependencies, licence and the backend's other fields. AUR packages open on their PKGBUILD when `store.aur.require_review` is on, and only *I have read it — build and install* starts the build. With `store.confirm_remove`, removal asks first.
* Colours and fonts come from the active theme pack (`theme.overrides` included) and change live with it.
* `neontv-store --search TEXT` searches on start. The `store` namespace drives every action for scripts, hotkeys and tests.

## 9. Sound service

`neontv-sound` plays the shell's sounds. It joins the bus like the compositor (normally started by [autostart](#410-autostart)), provides the `sound` namespace and follows the configuration live.

**Cues.** Files come from `audio.sfx.cues`, else the sound pack (`audio.sfx.pack`: `theme` = the active theme pack, or another pack's name), else the built-in pack. Repeated cues get `audio.sfx.pitch_variation`; cues of one kind closer than 45 ms are dropped.

| Cue | Played when |
|---|---|
| `startup` | the service starts with the session |
| `tile_hover` | `grid.hover`: the pointer or selection moves onto a tile or button |
| `tile_select` | `channel.opened` |
| `back` | `channel.closed` |
| `page_flip` | `grid.page` |
| `mode_switch` | `mode.changed` |
| `install_done` / `error` | `pkg.job.finished` succeeded / failed (not for cancelled jobs) |
| `tile_grab` / `tile_drop` | a tile is picked up / put down (`channel.grabbed`, `channel.moved`, `channel.dropped`) |
| `boot_ok` / `boot_problem` | NeonBoot's verdict: everything started perfectly / something did not (`boot.checked`) |
| `boot_continue` | NeonBoot is left for the grid (`boot.done`) |

**Jingles.** When a channel's preview card opens (`channel.preview`), its jingle plays: the channel's `jingle` file (relative to the sound pack or theme, or a path), or else a tune generated from its id — every channel has its own, the same each time: a few notes of a pentatonic scale with a rhythm and tempo chosen from the id, on a soft mallet voice over a quiet drone, resolving on the root or fifth. The music dips underneath; opening or closing the channel stops it. `audio.sfx.jingles` turns them off; `sound.jingle` plays one on demand.

**Music.** Each scene (`grid`, `store`, `settings`, `files`) loops `audio.bgm.tracks.<scene>`, else the pack's `[music]` track (the built-in pack has none). Opening the Store, Options or Storage channel switches scene with an `audio.bgm.fade_ms` cross-fade; opening an app channel fades the music out when `audio.bgm.duck_in_channels` is on and pauses it, and returning to the grid brings it back. In Store mode the home scene is `store`.

**Visualiser.** While the compositor shows the Audio Visualizer (tile or channel) it renews a lease (`sound.visualizer`). The service then runs `audio.visualizer.command` — by default `parec` on the default sink's monitor, which works with PulseAudio and PipeWire (pipewire-pulse) — reads signed 16-bit mono PCM at `audio.visualizer.rate`, computes `audio.visualizer.bands` log-spaced bands (50 Hz–9 kHz, Hann-windowed FFT, fast attack and slow decay) and publishes them as `sound.spectrum` events at `audio.visualizer.fps`. Capture stops 5 s after the last renewal. A missing command is reported in `sound.state` and retried every 10 s, or at once when the settings change.

**NeonMixer.** The service also drives the system's audio through `pactl` (PipeWire with pipewire-pulse, or PulseAudio): the output and microphone in use, their volumes (up to 150 %) and mute, each application's volume and mute, and which output it plays to. `pactl subscribe` keeps it current, whoever makes a change, and every change is published as `mixer.changed`. The volume keys change the volume by `audio.volume_step` (turning it up also unmutes), the mute and mic-mute keys toggle; when they do — and `audio.osd` is on — the compositor shows the level at the top of the screen. The Options channel's Audio item shows the outputs, microphones and applications as switches and sliders ([13](#13-options-channel)). Without `pactl`, `mixer.state` says why.

**Media keys.** Play/pause, next, previous and stop go to MPRIS2 players on the session bus (`media.*`): the one playing, else the one that played last, else a paused one. The compositor shows what was done and to which track.

**Output.** `audio.output_device` is `default` or part of a device name; the device opens again when it changes. Without a usable device (or with `--silent`) everything still runs and `sound.state` reports what would have played.

## 10. neontvctl

```
neontvctl [--socket PATH] [--json] <command>

ping | version | stats | methods | shutdown
config get [PATH] [--layer L]
config set PATH VALUE [--mode-scope] [--persist]     # VALUE: JSON, else a string
config reset [PATH] [--mode-scope] | reload | save [PATH...]
config dump [--layer L] [--format json|toml|annotated]
config keys [PREFIX] | schema | files | diagnostics
mode get | list | set NAME | cycle [--reverse]
theme get | list | set PACK [--persist] | install PATH [--activate]
icon-pack get | list | set PACK [--persist] | install PATH [--activate]   # alias: icons
telemetry [--watch] [--history]                      # needs the compositor
pkg backends | categories
pkg search QUERY... [--backend ID]... [--limit N]
pkg info ID | review ID | installed [--backend ID] | updates [--backend ID]
pkg install ID... [--reviewed] [--dry-run] [--no-wait] [-v]
pkg remove ID... | upgrade [ID...] [--backend ID]  (same flags)
pkg jobs [JOB] | cancel JOB
subscribe [TOPIC...] [--path GLOB...]
call METHOD [PARAMS_JSON]
raw                                                  # interactive JSON-RPC console
spawn [--terminal] -- CMD...
```

Exit codes: `0` success, `1` the daemon reported an error (or a job failed), `2` the daemon could not be reached.

Examples:

```bash
neontvctl config set theme.overrides.accent '#00e5ff'
neontvctl config set grid.columns 5 --mode-scope       # only in the current mode
neontvctl theme install ./my-theme.tar.zst --activate
neontvctl icon-pack set neon-default --persist
neontvctl telemetry --watch                            # in the advanced mode
neontvctl subscribe config.changed --path grid
neontvctl pkg search dolphin emulator
neontvctl pkg install aur:dolphin-emu-git              # shows the PKGBUILD, asks first
neontvctl call events.emit '{"topic":"my.script.done","data":{"ok":true}}'
echo 'mode.cycle {"delta":1}' | neontvctl raw
```

## 11. Theme pack format

A theme pack is a directory found in the first of `$XDG_CONFIG_HOME/neontv/themes/`, `$XDG_DATA_HOME/neontv/themes/`, `/usr/local/share/neontv/themes/`, `/usr/share/neontv/themes/`, and finally the built-in packs compiled into NeonTV (`neon-default`). The directory name is the pack id used by `theme.pack`. `neontvctl theme install PATH [--activate]` installs a directory or a `.tar`, `.tar.gz`/`.tgz` or `.tar.zst`/`.tzst` archive of one into `$XDG_DATA_HOME/neontv/themes/` (links in archives are skipped, sizes are capped, and a pack that does not load is rejected).

The built-in `neon-default` pack is original NeonTV art: a violet perspective-grid background with drifting cyan particles, procedurally drawn frames, an angular pointer and synthesised interface sounds. Copy it from `/usr/share/neontv/themes/neon-default` (after `make install`) as a starting point.

```
<pack>/
├── theme.toml          # or theme.xml (same structure)
├── preview.png         # 16:9 preview for the Options channel (Phase 4)
├── frames/             # channel tile frames (SVG or PNG, nine-slice)
├── buttons/            # corner buttons, page arrows, back button
├── backgrounds/        # images and sprite sheets (GLSL shaders: Phase 4)
├── cursor/             # pointer images (optionally per state)
├── sounds/             # interface cues (OGG/FLAC/WAV)
├── music/              # background loops per scene
├── fonts/              # TTF/OTF registered at load time
└── icons/              # optional bundled icon pack (section 12)
```

```toml
[theme]
name = "Neon Default"
version = "1.0.0"
author = "…"
license = "CC-BY-4.0"
variant = "dark"                 # dark | light
requires = ">=0.1"               # NeonTV version

[palette]                        # every token; theme.overrides wins over these
background = "#07060d"
surface = "#12101c"
surface_alt = "#1b1830"
text = "#f2ecff"
text_dim = "#9c94b8"
accent = "#ff2bd6"
accent_alt = "#00e5ff"
tile_frame = "#3a3360"
tile_glow = "#ff2bd6"
tile_label = "#f2ecff"
button = "#1b1830"
button_text = "#f2ecff"
urgent = "#ff3860"
warning = "#ffb020"
success = "#39ff14"
progress = "#00e5ff"
progress_track = "#2a2545"
selection = "#ff2bd655"
cursor = "#ffffff"

[fonts]                          # family lists, or files in fonts/ (registered on load);
ui = "fonts/Exo2-Regular.ttf"    # roles left out use Inter, then DejaVu Sans, then sans-serif
title = "fonts/Exo2-Bold.ttf"
label = "Exo 2, Inter, sans-serif"
mono = "JetBrains Mono, DejaVu Sans Mono, monospace"

[frame]
image = "frames/tile.svg"
hover_image = "frames/tile-hover.svg"
slice = [24, 24, 24, 24]         # nine-slice insets (top, right, bottom, left) in source pixels
glow = "tile_glow"               # a palette token or a colour

[buttons]
options = "buttons/options.svg"
storage = "buttons/storage.svg"
page_prev = "buttons/prev.svg"
page_next = "buttons/next.svg"
back = "buttons/back.svg"

[background]
kind = "image"                   # color | image | sprite | shader (where shaders can't run, `image` shows)
image = "backgrounds/grid.svg"   # cover-fitted to the output
shader = "backgrounds/grid.frag"
sprite = { sheet = "backgrounds/stars.png", frames = 24, fps = 12 }   # frames side by side

[background.particles]           # soft drifting lights over the background (optional)
count = 14                       # up to 64
color = "accent_alt"             # a palette token or a colour
size = 160                       # logical pixels
speed = 0.35                     # times theme.background.speed

[cursor]
pointer = "cursor/pointer.svg"
hotspot = [4, 2]

[sounds]                         # cue → file; audio.sfx.cues overrides these
startup = "sounds/startup.ogg"
tile_hover = "sounds/hover.ogg"
tile_select = "sounds/select.ogg"
back = "sounds/back.ogg"
page_flip = "sounds/page.ogg"
error = "sounds/error.ogg"
install_done = "sounds/done.ogg"
mode_switch = "sounds/mode.ogg"
tile_grab = "sounds/grab.ogg"
tile_drop = "sounds/drop.ogg"
boot_ok = "sounds/boot-ok.ogg"
boot_problem = "sounds/boot-problem.ogg"
boot_continue = "sounds/boot-go.ogg"

[music]                          # scene → loop; audio.bgm.tracks overrides these
grid = "music/grid.ogg"
store = "music/store.ogg"
settings = "music/settings.ogg"
files = "music/files.ogg"
```

**Frames.** With `theme.frame.style = "theme"` and a `frame.image`, tiles use the image as a nine-slice (`slice` insets in source pixels; corners keep their size, edges and centre stretch); `hover_image` is cross-faded in on hover. Without an image, or with `style = "plain"`, frames are drawn from `theme.frame.width` and `radius` in `tile_frame` (hover: `accent`); `style = "none"` draws none. The hover glow uses `frame.glow` with `theme.frame.glow_radius` and `glow_intensity`.

**Buttons.** `[buttons]` images (`options` for the left corner button, `board` for the right one, `page_prev`, `page_next`, `back`) replace the drawn corner buttons, page arrows and back button; they are fitted into the button's area and grow slightly on hover.

<a id="shader-backgrounds"></a>**Shaders.** A shader background is a GLSL ES 1.00 fragment shader with an ordinary `void main()` that sets `gl_FragColor`; the compositor's GLES renderer runs it under the shell on every frame while it animates. NeonTV declares the inputs, so a shader declares nothing (declarations of these names are ignored, and a `#version` line is dropped):

| Input | Type | Meaning |
|---|---|---|
| `v_coords` | `vec2` | position in the background, 0–1, top-left origin |
| `u_resolution` | `vec2` | background size in pixels |
| `u_time` | `float` | seconds since the compositor started; 0 when `theme.background.animate` is off |
| `u_speed` | `float` | `theme.background.speed` |
| `u_pointer` | `vec2` | pointer position in pixels, top-left origin |
| `u_accent`, `u_background`, `u_text` | `vec4` | palette colours, RGBA 0–1 |

The output is drawn opaque. Use one in a pack with `[background] kind = "shader"`, or anywhere with `theme.background.kind = "shader"` and `theme.background.shader` (relative paths are looked up in the active pack first: the built-in pack ships `backgrounds/aurora.frag`). The file is recompiled when it changes on disk (checked once a second), on theme swaps and on a new GPU context. Compile errors are logged with the shader's own line numbers and reported in `compositor.state.shader`; then, and on the pixman renderer, the background image (`theme.background.image`, or the pack's `image`) shows instead.

**Validation.** Missing referenced files, a malformed `frame.slice`, a sprite without frames or an unknown `background.kind` are reported as `warnings` by `theme.list` and `theme.install`; the pack still loads and the missing pieces fall back (built-in palette values, drawn frames, the built-in sounds). A pack without a readable `theme.toml` or `theme.xml` is rejected, and `theme.set` refuses packs that are not installed.

**XML form.** `theme.xml` has the same structure: the root element's attributes are the `[theme]` table, each child element is a table with its attributes as keys, numbers and booleans are typed, and space-separated numbers become lists. Palette entries may also be written `<color token="accent" value="#ff2bd6"/>`:

```xml
<theme name="Sunset" variant="dark">
  <palette background="#1a0b12" accent="#ffb020"/>
  <frame image="frames/tile.svg" slice="24 24 24 24"/>
  <background kind="image" image="backgrounds/sun.svg"/>
</theme>
```

**Hot swap.** When `theme.pack` or `theme.overrides` change, the compositor reloads the pack and its textures, the Store recolours, and the sound service picks up the new cues and music, all live. Re-installing the active pack reloads it.

## 12. Icon pack format

Packs are searched in `icons.search_paths`, which by default covers NeonTV's own directories and then the freedesktop icon directories. A freedesktop icon theme (with an `index.theme`) is also accepted as a pack.

```
<pack>/
├── index.toml
├── scalable/<context>/<name>.svg
├── <size>x<size>/<context>/<name>.png       # 16 24 32 48 64 96 128 256 512
└── symbolic/<context>/<name>-symbolic.svg   # monochrome, recoloured with the theme's text colour
```

```toml
[pack]
name = "CRT Glow"
version = "1.0.0"
author = "…"
license = "CC0-1.0"
inherits = ["hicolor"]           # searched before icons.fallback
sizes = [16, 24, 32, 48, 64, 128, 256]

[aliases]                        # map application ids to icon names
"org.mozilla.firefox" = "firefox"
```

Contexts: `apps`, `actions`, `categories`, `devices`, `mimetypes`, `places`, `status`, and `neontv` for shell glyphs. Shell glyph names: `neontv-options`, `neontv-storage`, `neontv-store`, `neontv-settings`, `neontv-files`, `neontv-terminal`, `neontv-monitor`, `neontv-visualizer`, `neontv-back`, `neontv-page-prev`, `neontv-page-next`, and `neontv-mode-<mode>` for each mode.

**Lookup order:** `icons.overrides` (a name or file path), then the active pack, then its `inherits`, then `icons.fallback`, then a built-in placeholder. Within a pack the order is: exact size at the output scale, the next larger raster, scalable SVG, the next smaller raster. `icons.prefer` breaks ties between SVG and PNG.

The built-in `neon-default` pack provides every shell glyph and inherits `hicolor` for applications. Application channels use the window's `app_id` as the icon name; reverse-DNS ids also try their last component (`org.gnome.Nautilus` becomes `nautilus`), then the channel kind's glyph.

**Hot swap.** Rasterised icons are cached per pack, name, size and tint within `icons.cache_budget_mb`; changing `icons.*` flushes the cache and the shell redraws with the new pack. `neontvctl icon-pack install DIR|ARCHIVE [--activate]` installs into `$XDG_DATA_HOME/neontv/icons/`; copying a pack into a search path by hand works too.

## 13. Options channel

`neontv-settings` is the Options channel (`app_id = "org.neontv.Settings"`), opened from its tile or the left corner button. Its home shows `settings_menu.pages`: pages of item tiles (1–4 by default) that flip with the arrow buttons (`settings_menu.wrap_pages` wraps around).

| Item | What it edits |
|---|---|
| Display | the screens drawn to scale: drag them into place (Extend; edges snap together and every position is saved), pick one to set its resolution and refresh, rotation, scale, whether it is on, primary, and the channel it shows; Mirror/Extend and *Identify*; plus the other `display.*` keys, night light included |
| Input, Gamepad, Pointer, Homebrew Store, Storage, Telemetry, Hotkeys, Sounds | every key under its sections: toggles, choice chips, sliders with steps and ranges, text fields, colours, and raw JSON for lists and maps |
| Theme, Icons | the installed packs as cards (click to switch live), accent colour swatches (`theme.overrides.accent` and the tile glow), and the related keys |
| Sounds | plays each cue to try it |
| NeonRemote | remotes BlueZ knows about: *Search* (powers the adapter and discovers for 40 s; press SYNC or 1 and 2 on the remote), *Pair* (pairs, trusts so it reconnects by itself, connects), *Forget*; each connected one with its player number and battery; *Calibrate pointer*; and the `remote.*` keys |
| NeonKeys | the on-screen keyboard's keys |
| Keyboard | the layouts in order, each with its name from the XKB registry: move, remove, pick a variant, search the registry to add one; then *Switch layouts with* (Super+Space, Alt+Shift, Ctrl+Shift, both Shifts, Caps Lock, Right Alt), *Caps Lock* (itself, Ctrl, Escape, swapped with Ctrl, Backspace, off), *Compose key* and *Alt and Super*, written as XKB options; a field to try it; and the other `input.keyboard.*` keys (repeat, Num Lock, indicator) |
| Pointer & touchpad | `input.pointer` (speed, acceleration and its curve, scrolling, left-handed, middle emulation), `input.touchpad` (tapping, tap buttons, drag, click method, scrolling, disable while typing or with a mouse, acceleration), `input.touch` and `input.gestures` (what each swipe and pinch does) |
| Audio | NeonMixer: the outputs and microphones as switches with their volume and mute, each application playing with its volume, mute and output; then the `audio.*` keys |
| Power | the battery (charge, charging or not, time left, mains), the power profile as switches, and the `power.*` keys (lid actions, low and critical battery, profiles per plug) |
| NeonAvatar | the profiles as cards (*New profile* adds one); the studio for the one picked: a large preview, its name and favourite colour, the parts — face, skin, hair, hair colour, eyes, eye colour, brows, nose, mouth, glasses, beard, blush, shirt, background — each a row of choices or swatches, applied and saved at once; *Surprise me*, *Use this profile*, *Delete profile*; and `profiles.*` |
| Modes | the six modes as cards; picking one switches live and saves `general.mode` |
| System | the session, versions, backends and paths; save everything, reload the files, or leave the session |

Rows come from `config.keys`, so every documented key is editable, with its description, allowed values and range. Every change applies at once and is saved to your `neontv.toml` (slider edits are coalesced); *Reset* returns a key to its default, and changed keys are marked. Changes made elsewhere (files, `neontvctl`, modes) show up immediately. `neontv-settings --item theme` opens an item directly. The `settings` namespace drives it ([7.5](#75-method-reference)).

## 14. Storage channel

`neontv-files` is the Storage channel (`app_id = "org.neontv.Files"`), opened from its tile or the right corner button, in `files.start_dir`.

* **Places**: home, `files.bookmarks`, the trash, and removable drives — mounted ones from `/proc/mounts` under `/run/media`, `/media` and `/mnt`, unmounted ones from `lsblk`, which a click mounts with `udisksctl` (polkit may ask for a password, [15.3](#153-administrator-prompts-polkit)); `files.mount_removable` mounts new drives as they appear.
* **Views**: a grid of icons from the icon pack or a list with sizes and dates (`files.view`), sorted by `files.sort_by` with natural number order, folders first (`files.directories_first`), hidden files with `files.show_hidden` (Ctrl+H); a filter box; the folder refreshes when it changes on disk.
* **Selection**: click, Ctrl+click, Shift+click, Ctrl+A.
* **Actions**: open (folders open, files go to `files.open_with` by MIME glob or `xdg-open`), copy, cut and paste with progress in the background (Ctrl+C/X/V; names never clash: `name (2).ext`), rename (F2), new folder, delete (Delete; to the freedesktop trash with `files.use_trash`, asking first with `files.confirm_delete`), extract archives (zip, tar, tar.gz/bz2/xz/zst, and 7z, rar or iso through `bsdtar`; next to the archive or into a folder per `files.extract_to`; entries escaping the target are skipped).
* **Trash**: lists what was deleted and from where, restores items to their original place, and empties it.

The `files` namespace drives it ([7.5](#75-method-reference)).

## 14b. NeonBoard and NeonAvatar

### NeonBoard (message board)

NeonBoard is the household's message board, opened with the bottom-right corner button (its badge counts unread notices; `board.badge`), the `board` channel or `neontv-board --day YYYY-MM-DD`. It is a built-in channel without a tile of its own: while it runs it takes the first free slot. A month calendar on the left marks days with memos (accent), notices (red while unread) and activity (green); *Today* and the arrows move around. For the chosen day:

* **Memos** — write one, pick its paper colour and post it; it is signed by whoever is here (the active NeonAvatar profile, with their avatar). Any memo or notice can be removed.
* **Notices** — what the system and applications posted. neontvd posts how start-up went (NeonBoot's verdict and any problems), Homebrew Store installs, removals and updates (and failures), and configuration errors (`board.system_notices`); scripts and applications post with `board.notify`. Notices count as read once they have been on screen for a moment, or with *Mark all read*.
* **Activity** — how long each channel was used that day, as bars with the total. The compositor counts the channel open full screen every 30 s, but not while the session is locked, dimmed or blanked, nor during NeonBoot (`board.track_activity`).

The board lives in neontvd (`$XDG_DATA_HOME/neontv/board.json`); days older than `board.keep_days` are dropped. The `board.*` methods read and write it; the app provides `boardview.*`.

### NeonAvatar (profiles)

Each person who uses this NeonTV can have a profile: a name, a favourite colour and an avatar made of parts (face shape, skin tone, hair style and colour, eyes and their colour, brows, nose, mouth, glasses, beard, blush, shirt and background colours), drawn as SVG so it looks the same everywhere. They are made and edited in the Options channel's NeonAvatar studio ([13](#13-options-channel)) and kept by neontvd (`$XDG_DATA_HOME/neontv/profiles.json`; `profile.*`).

The profile that is here now shows at the top left of the grid (`profiles.show_on_grid`); select it to change who is here. With several profiles, NeonTV asks **Who's here?** after start-up (`profiles.pick_at_start`): Left and Right (or the pad, a remote, the pointer) choose, Enter or A picks, Escape or B keeps the current one. Memos on NeonBoard are signed by the profile here.

## 15. Session, login and packaging

### 15.1 The session launcher

`neontv-session` starts a NeonTV session from a display manager or a TTY:

1. Without a D-Bus session bus it re-runs itself under `dbus-run-session` (`--no-dbus` skips this).
2. It sets the session environment where you have not: `XDG_SESSION_TYPE=wayland`, `XDG_CURRENT_DESKTOP=NeonTV`, `XDG_SESSION_DESKTOP`/`DESKTOP_SESSION=neontv`, and the toolkit hints (`MOZ_ENABLE_WAYLAND`, `QT_QPA_PLATFORM`, `GDK_BACKEND`, `SDL_VIDEODRIVER`, `CLUTTER_BACKEND`, `ELECTRON_OZONE_PLATFORM_HINT`, `_JAVA_AWT_WM_NONREPARENTING`), and points `NEONTV_SOCKET` at the runtime directory.
3. It starts `neontvd`, waits for it to answer, then starts `neontv-compositor` with the arguments after `--` (by default the udev backend); the compositor autostarts the rest ([4.10](#410-autostart)).
4. Once the compositor reports its display, `WAYLAND_DISPLAY`, `DISPLAY`, `NEONTV_SOCKET` and the session variables go to D-Bus and systemd activation (`dbus-update-activation-environment --systemd`), so portals and activated services find the session.
5. If `neontvd` dies it is started again (up to five times a minute) and the compositor reconnects; when the compositor exits the session ends with its status. SIGTERM, SIGINT or SIGHUP stop everything in order.

Everything goes to `$XDG_STATE_HOME/neontv/session.log` (`--log FILE`; the previous log is kept as `session.log.old`). Binaries are looked up next to `neontv-session` first, then on `PATH`.

### 15.2 Display managers

`make install` installs `share/wayland-sessions/neontv.desktop`, so GDM, SDDM, LightDM, greetd (tuigreet) and ly list **NeonTV**; it runs `neontv-session`. From a TTY, run `neontv-session` directly (seatd or logind provides the seat).

### 15.3 Administrator prompts (polkit)

`neontv-polkit` is a polkit authentication agent, started by the default `session.autostart`. It registers with polkitd for the login session (`XDG_SESSION_ID`, or logind's session for the process) and registers again whenever polkitd restarts. Idle, it loads no UI.

When a program needs an administrator (`pkexec`, the Store installing packages, Storage mounting a drive, …) the agent starts polkit's `polkit-agent-helper-1` for the PAM conversation and a small password window, `neontv-polkit prompt` (`app_id = "org.neontv.Polkit"`), which the compositor shows as a system prompt ([4.2](#42-windows-and-channels)). It shows what is being authorised and the action id, lets you pick which allowed user answers (from `unix-user` and `unix-group` identities, you first), and relays every PAM question, message and error. A wrong password asks again; Cancel or Escape refuses, as does polkitd cancelling the request. Requests are handled one at a time. Without polkit or a system bus the agent exits quietly.

### 15.4 Packaging

`packaging/arch/PKGBUILD` builds `neontv-git` from the latest commit: `cargo build --release`, the unit tests in `check()`, then `make install` into the package with the licence. Optional dependencies add AUR helpers (paru, yay), Flatpak, `pacman-contrib`, polkit, udisks2, xdg-utils, foot, xwayland-satellite, PulseAudio/PipeWire tools (`pactl`, `parec`) for NeonMixer and the visualiser, BlueZ for NeonRemote pairing, swaylock for the lock action, power-profiles-daemon, Inter and libarchive. `make install` also installs `70-neontv-remote.rules` into `lib/udev/rules.d` so the user at the seat can read paired remotes. Other distributions can use `make install PREFIX=/usr DESTDIR=…`.

## 16. Roadmap

| Phase | Scope | Status |
|---|---|---|
| 1 | Core daemon, IPC, hot-reloading configuration, mode profiles, package engine (pacman, AUR via paru/yay, apt, Flatpak), `neontvctl` | **done** |
| 2 | Wayland compositor (smithay; udev/DRM, winit and headless backends), channel grid with live previews, window routing, focus mode and overlays, hotkey engine, layer-shell, dmabuf, X11 apps through xwayland-satellite | **done** |
| 3 | Asset engine (resvg, tiny-skia, cosmic-text) with theme and icon packs, pack install and live swapping; textured grid with labels, clock, frames, glows, icons, particles and the theme pointer; Bare Bones console; telemetry (System Monitor tile and dashboard, Advanced/Expert overlays); sound service with cues, music and the audio visualiser; gamepad pointer; session autostart; Homebrew Store channel (Slint) | **done** |
| 4 | Options channel (pages 1/2/3), Storage channel (file manager), GLSL shader backgrounds, polkit agent with system prompts, session launcher, `PKGBUILD`, `wayland-sessions` entry, several screens (mirrored), session lock and idle handling, screencopy, popup grabs and more protocols | **done** |
| 5 | Extended (side-by-side) screens arranged graphically, per-screen modes and fractional scaling, night light (wlr-gamma-control); dmabuf screencopy and ext-image-copy-capture; tablets; NeonKeys (on-screen keyboard and input method); NeonRemote (IR-pointer remotes, Bluetooth pairing, calibration, gestures); moving tiles; NeonPreview cards with per-channel jingles; NeonBoot (start-up checks); NeonBoard (calendar, memos, notices, daily activity); NeonAvatar (avatar studio, profiles, picker); NeonMixer (PipeWire/PulseAudio routing, per-app volume, MPRIS media keys, on-screen display); NeonPower (battery, power profiles, lid actions) | **done** |
| Later | A freedesktop notification server feeding NeonBoard, Nunchuk and Balance-Board-style extensions for remotes, per-profile settings, Bluetooth audio pairing in the mixer | ideas |
