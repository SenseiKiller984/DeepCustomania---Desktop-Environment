//! The complete NeonTV configuration schema.
//!
//! Every struct here derives `JsonSchema`; the doc comment on each field is
//! the documentation shown by `neontvctl config keys`, in `DOCS.md` and in the
//! Options channel. Keep them to one paragraph.

use crate::modes::ModeProfile;
use crate::types::{Anchor, Color, Curve, Edges, FontSpec, Placement, Transition};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use smart_default::SmartDefault;
use std::collections::BTreeMap;

macro_rules! section {
    ($(#[$m:meta])* pub struct $name:ident { $($body:tt)* }) => {
        $(#[$m])*
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, SmartDefault)]
        #[serde(default)]
        pub struct $name { $($body)* }
    };
}

macro_rules! choice {
    ($(#[$m:meta])* pub enum $name:ident { $($body:tt)* }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($body)* }
    };
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

section! {
    /// Root of the NeonTV configuration.
    pub struct Config {
        /// Mode selection, logging and language.
        pub general: General,
        /// UNIX socket IPC server limits and debugging.
        pub ipc: Ipc,
        /// Configuration engine behaviour (hot reload, strictness).
        pub engine: Engine,
        /// Top-level shell behaviour: which surface is "home" and start-up flow.
        pub shell: Shell,
        /// Outputs, aspect ratio, safe area and scaling.
        pub display: Display,
        /// Compositor rendering behaviour.
        pub render: Render,
        /// Theme pack selection and live overrides.
        pub theme: Theme,
        /// The channel grid: geometry, motion, previews and corner buttons.
        pub grid: Grid,
        /// Which channels exist and how windows are assigned to them.
        pub channels: Channels,
        /// Focus mode: a channel opened full screen.
        pub focus: Focus,
        /// How application windows are presented.
        pub windows: Windows,
        /// Animation curves and per-transition timing.
        pub animation: Animation,
        /// Pointer appearance and gamepad pointer control.
        pub cursor: Cursor,
        /// Keyboard, mouse, touchpad and touch devices.
        pub input: Input,
        /// Key bindings. Every binding invokes an IPC method.
        pub hotkeys: Hotkeys,
        /// Sound effects and background music.
        pub audio: Audio,
        /// Typography.
        pub fonts: Fonts,
        /// Icon pack selection and lookup.
        pub icons: Icons,
        /// The Homebrew Store package engine.
        pub store: Store,
        /// Live system telemetry (Advanced and Expert modes).
        pub telemetry: Telemetry,
        /// The Bare Bones TTY overlay.
        pub barebones: Barebones,
        /// Layout of the Options channel pages.
        pub settings_menu: SettingsMenu,
        /// The Storage channel (file manager).
        pub files: Files,
        /// Session start-up, environment and idle behaviour.
        pub session: Session,
        /// NeonKeys, the on-screen keyboard.
        pub keys: Keys,
        /// NeonBoot, the start-up sequence and its health checks.
        pub boot: Boot,
        /// NeonBoard, the message board: memos, notices and daily activity.
        pub board: Board,
        /// NeonPower: battery, power profiles and the lid.
        pub power: Power,
        /// NeonClip: the clipboard outlives applications, with a history.
        pub clipboard: ClipboardCfg,
        /// NeonAvatar: the people who use this NeonTV (profiles and their avatars live in neontvd's data, not here).
        pub profiles: ProfilesCfg,
        /// NeonRemote: IR-pointer remotes paired over Bluetooth (the kernel's hid-wiimote driver).
        pub remote: Remote,
        /// Mode profiles, keyed by name. Each profile is a partial configuration applied while the mode is active.
        #[default(crate::modes::builtin_modes())]
        pub modes: BTreeMap<String, ModeProfile>,
    }
}

// ───────────────────────────── on-screen keyboard ─────────────────────────────

choice! {
    pub enum KeysAutoShow {
        /// Whenever an application focuses a text field.
        Always,
        /// When a text field is focused and the last input came from a gamepad, remote, tablet or touch (no keyboard at hand).
        #[default]
        #[serde(rename = "gamepad")]
        Couch,
        /// Only when asked (hotkey, gamepad button, `keys.show`).
        Never,
    }
}

choice! {
    pub enum KeysLayout {
        /// Follow the active keyboard layout (German and Central European layouts are QWERTZ, French and Belgian AZERTY, the rest QWERTY).
        #[default]
        Auto,
        Qwerty,
        Qwertz,
        Azerty,
    }
}

section! {
    pub struct Keys {
        /// Offer the on-screen keyboard.
        #[default = true]
        pub enabled: bool,
        /// When it appears by itself.
        pub auto_show: KeysAutoShow,
        /// Letter arrangement (text goes to text-input applications exactly as shown; others get US key codes).
        pub layout: KeysLayout,
        /// Height as a fraction of the screen (0.2–0.6).
        #[default = 0.38]
        pub height: f64,
        /// Shrink focused windows so the keyboard does not cover them.
        #[default = true]
        pub resize_windows: bool,
    }
}

// ───────────────────────────── NeonRemote ─────────────────────────────

choice! {
    pub enum RemotePointer {
        /// The sensor bar when the camera sees it, otherwise the gyro.
        #[default]
        Auto,
        /// Only the sensor bar.
        Ir,
        /// Only the gyro ("air mouse").
        Motion,
    }
}

choice! {
    pub enum SensorBar {
        /// Under the screen.
        #[default]
        Below,
        /// On top of the screen.
        Above,
    }
}

section! {
    /// Pointer calibration (`remote.calibrate` sets it from two corners).
    pub struct RemoteCalibration {
        /// Horizontal offset (fraction of the screen).
        pub x_offset: f64,
        /// Vertical offset (fraction of the screen).
        pub y_offset: f64,
        /// Horizontal gain.
        #[default = 1.0]
        pub x_scale: f64,
        /// Vertical gain.
        #[default = 1.0]
        pub y_scale: f64,
    }
}

fn default_remote_buttons() -> BTreeMap<String, String> {
    [
        ("a", "click"),
        ("b", "back"),
        ("home", "home"),
        ("plus", "page_next"),
        ("minus", "page_prev"),
        ("one", "keyboard"),
        ("two", "secondary_click"),
        ("up", "up"),
        ("down", "down"),
        ("left", "left"),
        ("right", "right"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect()
}

fn default_remote_gestures() -> BTreeMap<String, String> {
    [("tilt_left", "page_prev"), ("tilt_right", "page_next"), ("shake", ""), ("flick_up", ""), ("flick_down", "")]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

section! {
    pub struct Remote {
        /// Use NeonRemotes connected through Bluetooth.
        #[default = true]
        pub enabled: bool,
        /// What moves the pointer.
        pub pointer: RemotePointer,
        /// Where the sensor bar sits.
        pub sensor_bar: SensorBar,
        /// Pointer sensitivity (how far the pointer travels for a turn of the remote).
        #[default = 1.0]
        pub speed: f64,
        /// Pointer smoothing (0 = raw, 0.9 = very smooth).
        #[default = 0.45]
        pub smoothing: f64,
        /// Gyro (air mouse) pointer speed.
        #[default = 1.0]
        pub motion_speed: f64,
        /// Mirror the pointer's horizontal movement (if it moves the wrong way).
        pub invert_x: bool,
        /// Mirror the pointer's vertical movement.
        pub invert_y: bool,
        /// Pointer calibration.
        pub calibration: RemoteCalibration,
        /// Button → action: `a`, `b`, `one`, `two`, `plus`, `minus`, `home`, `up`, `down`, `left`, `right` (gamepad action names; A held then B picks up a tile).
        #[default(default_remote_buttons())]
        pub buttons: BTreeMap<String, String>,
        /// Gesture → action (empty: off): `shake`, `tilt_left`, `tilt_right` (roll the remote past 50° and hold), `flick_up`, `flick_down`.
        #[default(default_remote_gestures())]
        pub gestures: BTreeMap<String, String>,
        /// Accelerometer units per g (driver dependent).
        #[default = 100.0]
        pub accel_g: f64,
    }
}

section! {
    pub struct ClipboardCfg {
        /// Keep what was copied after the application closes: NeonTV reads every format and serves the clipboard itself.
        #[default = true]
        pub persist: bool,
        /// Do the same for the primary selection (select to copy, middle-click to paste).
        #[default = true]
        pub primary: bool,
        /// Copies kept in the history (`$leader+V`).
        #[default = 30]
        pub history: u32,
        /// Largest copy kept, in MiB (bigger ones stay with their application).
        #[default = 16]
        pub max_mb: u32,
        /// Leave selections a password manager marks as secret alone: never kept or listed.
        #[default = true]
        pub ignore_secrets: bool,
    }
}

choice! {
    pub enum PowerAction {
        /// Leave it to the system (logind's own settings).
        System,
        /// Do nothing.
        Nothing,
        /// Turn the screens off until there is input.
        Blank,
        /// Lock the session (`power.lock_command`).
        Lock,
        #[default]
        /// Suspend to RAM.
        Suspend,
        /// Hibernate to disk.
        Hibernate,
        /// Power off.
        Poweroff,
    }
}

section! {
    pub struct Power {
        /// What closing the lid does on battery.
        pub lid_close: PowerAction,
        /// What closing the lid does on mains power.
        pub lid_close_on_ac: PowerAction,
        /// What closing the lid does while another screen is connected.
        #[default(PowerAction::Nothing)]
        pub lid_close_docked: PowerAction,
        /// The screen locker for the `lock` action (it must support ext-session-lock).
        #[default(svec(&["swaylock", "-f"]))]
        pub lock_command: Vec<String>,
        /// Post a notice (and show it on screen) when the battery falls below this percentage.
        #[default = 15]
        pub low_percent: u32,
        /// Below this percentage, do `critical_action`.
        #[default = 5]
        pub critical_percent: u32,
        /// What to do when the battery is critically low.
        #[default(PowerAction::Hibernate)]
        pub critical_action: PowerAction,
        /// Power profile to switch to when unplugged (`power-saver`, `balanced`, `performance`; empty: leave it).
        pub profile_on_battery: String,
        /// Power profile to switch to when plugged in (empty: leave it).
        pub profile_on_ac: String,
        /// Show the battery at the top right of the grid.
        #[default = true]
        pub show_battery: bool,
    }
}

section! {
    pub struct ProfilesCfg {
        /// After start-up, ask who is here when there are several profiles.
        #[default = true]
        pub pick_at_start: bool,
        /// Show the active profile's avatar and name on the grid.
        #[default = true]
        pub show_on_grid: bool,
    }
}

section! {
    pub struct Board {
        /// Days the board keeps (memos, notices and activity); older ones are dropped.
        #[default = 365]
        pub keep_days: u32,
        /// Post notices about the system: how start-up went, Homebrew Store installs and removals, configuration errors.
        #[default = true]
        pub system_notices: bool,
        /// Count how long each channel is used each day.
        #[default = true]
        pub track_activity: bool,
        /// Show the number of unread notices on the corner button that opens the board.
        #[default = true]
        pub badge: bool,
    }
}

section! {
    pub struct Boot {
        /// Run NeonBoot when the session starts: the logo (`shell.startup_animation`), checks that every part of the desktop started, the notice, then "Press A to continue" (`shell.press_to_start`).
        #[default = true]
        pub enabled: bool,
        /// Title of the notice shown while booting.
        #[default = "Before you start"]
        pub notice_title: String,
        /// The notice (empty: none).
        #[default = "Take a short break every hour, even when you don't feel you need one. Sit a comfortable distance from the screen in a well-lit room. If your eyes, wrists or hands get tired or sore, stop and rest; if you feel dizzy or unwell, stop at once."]
        pub notice_text: String,
        /// Seconds a check may take before it counts as a problem.
        #[default = 10]
        pub check_timeout_s: u32,
        /// Warn when the home directory has less free space than this (GiB).
        #[default = 2.0]
        pub min_free_gib: f64,
        /// Warn when the battery is below this (percent) and discharging.
        #[default = 15]
        pub min_battery: u32,
    }
}

// ───────────────────────────── general / ipc / engine ─────────────────────────────

section! {
    pub struct General {
        /// Active mode profile (a key of `modes`). Switch live with `neontvctl mode set <name>`.
        #[default = "classic"]
        pub mode: String,
        /// Order used by `mode.cycle` (and the default mode-cycle hotkey).
        #[default(svec(&["classic", "store", "barebones", "advanced", "expert", "custom"]))]
        pub mode_cycle: Vec<String>,
        /// Log filter for all NeonTV daemons, in `tracing` env-filter syntax (`info`, `neontvd=debug`).
        #[default = "info"]
        pub log_level: String,
        /// UI language as a BCP 47 tag, or `auto` to follow `LANG`.
        #[default = "auto"]
        pub language: String,
    }
}

section! {
    pub struct Ipc {
        /// Socket path. Empty means `$NEONTV_SOCKET`, else `$XDG_RUNTIME_DIR/neontv/neontv.sock`. Changing it re-binds live.
        pub socket_path: String,
        /// Maximum simultaneous client connections.
        #[default = 128]
        pub max_clients: u32,
        /// Largest accepted message (one line) in bytes.
        #[default = 4_194_304]
        pub max_message_bytes: u32,
        /// Per-client queue of undelivered events; when full, events are dropped and an `ipc.overflow` event is sent.
        #[default = 8192]
        pub event_queue_limit: u32,
        /// How long a routed call waits for its provider before failing.
        #[default = 5000]
        pub provider_timeout_ms: u32,
        /// Publish every request and response as an `ipc.traffic` event (used by the Bare Bones overlay and the Expert IPC monitor).
        pub log_traffic: bool,
        /// Extra user ids allowed to connect besides the daemon's own user.
        pub allowed_uids: Vec<u32>,
    }
}

section! {
    pub struct Engine {
        /// Watch configuration files with inotify and apply edits immediately.
        #[default = true]
        pub watch: bool,
        /// Quiet period after the last file event before reloading, in milliseconds.
        #[default = 120]
        pub debounce_ms: u32,
        /// Reject configuration files that contain unknown keys instead of warning.
        pub strict: bool,
        /// Load `conf.d/*.toml` drop-ins after the main file, in lexical order.
        #[default = true]
        pub conf_d: bool,
    }
}

// ───────────────────────────── shell / display / render ─────────────────────────────

choice! {
    pub enum HomeSurface {
        /// The 4×3 channel grid.
        #[default]
        Grid,
        /// The Homebrew Store.
        Store,
        /// The Bare Bones TTY overlay.
        Tty,
    }
}

section! {
    pub struct Shell {
        /// Surface shown when nothing is focused and when "home" is pressed.
        pub home: HomeSurface,
        /// Play NeonBoot's logo animation (with the start-up sound) when the session starts.
        #[default = true]
        pub startup_animation: bool,
        /// NeonBoot waits for a press (A, Enter, a click, any controller button) before the grid appears; off, it goes on by itself once every check passes (problems still wait).
        #[default = true]
        pub press_to_start: bool,
        /// Seconds idle on the grid before channel banners start cycling; 0 disables.
        pub idle_attract_s: u32,
        /// Show contextual button hints (for keyboard, mouse and gamepad) along the bottom edge.
        #[default = true]
        pub button_hints: bool,
    }
}

choice! {
    pub enum Aspect {
        /// 16:9 safe area.
        #[default]
        #[serde(rename = "16:9")]
        Wide,
        /// 4:3 safe area, pillar-boxed on wide outputs.
        #[serde(rename = "4:3")]
        Standard,
        /// Use the whole output.
        Native,
    }
}

choice! {
    pub enum Vrr {
        Off,
        On,
        /// Only while a channel is in focus mode.
        #[default]
        Auto,
    }
}

choice! {
    pub enum Transform {
        #[default]
        Normal,
        #[serde(rename = "90")]
        Rotate90,
        #[serde(rename = "180")]
        Rotate180,
        #[serde(rename = "270")]
        Rotate270,
        Flipped,
        #[serde(rename = "flipped_90")]
        Flipped90,
        #[serde(rename = "flipped_180")]
        Flipped180,
        #[serde(rename = "flipped_270")]
        Flipped270,
    }
}

section! {
    /// Per-output settings, keyed by connector name (`DP-1`, `HDMI-A-1`, `eDP-1`).
    pub struct OutputConfig {
        /// Whether the output is used.
        #[default = true]
        pub enabled: bool,
        /// `preferred`, or `WIDTHxHEIGHT@REFRESH` such as `2560x1440@144`.
        #[default = "preferred"]
        pub mode: String,
        /// Scale factor; 0 uses `display.default_scale`.
        pub scale: f64,
        /// Rotation / flip.
        pub transform: Transform,
        /// With `display.layout = "extend"`: place this screen to the right of the others automatically; when false `x`/`y` are used.
        #[default = true]
        pub auto_position: bool,
        /// Layout x position in logical pixels (extended layouts).
        pub x: i32,
        /// Layout y position in logical pixels (extended layouts).
        pub y: i32,
        /// With `display.layout = "extend"`: the channel this (non-primary) screen shows full screen; empty shows the background and the clock.
        pub channel: String,
    }
}

choice! {
    pub enum ScreenLayout {
        /// Every screen shows the primary's picture, scaled to fit.
        #[default]
        Mirror,
        /// Screens sit side by side (`display.outputs.<name>.x`/`y`); the pointer moves between them and each non-primary screen shows its own channel.
        Extend,
    }
}

choice! {
    pub enum NightSchedule {
        /// Warm all the time while enabled.
        #[default]
        Always,
        /// Warm between `from` and `to` (local time), easing in and out over `transition_min`.
        Times,
    }
}

section! {
    /// Warmer colours in the evening (DRM gamma ramps; a tint where the backend has none).
    pub struct NightLight {
        /// Turn night light on.
        pub enabled: bool,
        /// Colour temperature when warm, in kelvin (6500 is neutral).
        #[default = 3500]
        pub temperature: u32,
        /// When it is warm.
        pub schedule: NightSchedule,
        /// Start of the warm period (`HH:MM`).
        #[default = "20:00"]
        pub from: String,
        /// End of the warm period (`HH:MM`).
        #[default = "07:00"]
        pub to: String,
        /// Minutes to ease between neutral and warm.
        #[default = 30]
        pub transition_min: u32,
    }
}

section! {
    pub struct Display {
        /// Aspect ratio of the safe area that the grid and channels are laid out in.
        pub aspect: Aspect,
        /// Fraction of each edge reserved as overscan margin (0–0.2).
        pub safe_area_margin: f64,
        /// Scale used by outputs whose `scale` is 0.
        #[default = 1.0]
        pub default_scale: f64,
        /// Variable refresh rate policy.
        pub vrr: Vrr,
        /// Per-output overrides keyed by connector name.
        pub outputs: BTreeMap<String, OutputConfig>,
        /// Connector shown as the main screen (`HDMI-A-1`); empty picks the first connected one. It carries the channel grid.
        pub primary: String,
        /// How several screens are used.
        pub layout: ScreenLayout,
        /// Night light.
        pub night_light: NightLight,
    }
}

choice! {
    pub enum RenderBackend {
        /// GLES when available, otherwise pixman.
        #[default]
        Auto,
        Gles,
        Pixman,
    }
}

section! {
    pub struct RenderDebug {
        /// Tint damaged regions.
        pub damage: bool,
        /// Draw an FPS counter in the corner.
        pub fps_overlay: bool,
        /// Tint regions reported as opaque.
        pub opaque_regions: bool,
    }
}

section! {
    pub struct Render {
        /// Renderer implementation.
        pub backend: RenderBackend,
        /// Wait for vblank before presenting.
        #[default = true]
        pub vsync: bool,
        /// Frame-rate cap for shell animations; 0 follows the refresh rate.
        pub max_fps: u32,
        /// Only repaint damaged regions.
        #[default = true]
        pub damage_tracking: bool,
        /// Scan out full-screen channels directly when possible.
        #[default = true]
        pub direct_scanout: bool,
        /// Debug visualisations.
        pub debug: RenderDebug,
    }
}

// ───────────────────────────── theme ─────────────────────────────

choice! {
    pub enum Variant {
        #[default]
        Dark,
        Light,
        /// Follow the theme pack's preference.
        Auto,
    }
}

choice! {
    pub enum BackgroundKind {
        /// The theme pack's background (image, sprite animation or shader).
        #[default]
        Theme,
        Color,
        Image,
        /// A GLSL fragment shader file.
        Shader,
    }
}

choice! {
    pub enum Fit {
        #[default]
        Cover,
        Contain,
        Stretch,
        Center,
        Tile,
    }
}

section! {
    pub struct Frame {
        /// Channel frame artwork: `theme` (the pack's frame image, drawn from `width`/`radius` when it has none), `plain` (always drawn) or `none`.
        #[default = "theme"]
        pub style: String,
        /// Border width in logical pixels.
        #[default = 2.0]
        pub width: f64,
        /// Corner radius in logical pixels.
        #[default = 14.0]
        pub radius: f64,
        /// Radius of the outer glow in logical pixels.
        #[default = 12.0]
        pub glow_radius: f64,
        /// Strength of the outer glow (0–1).
        #[default = 0.6]
        pub glow_intensity: f64,
        /// Draw a soft inner shadow over previews.
        #[default = true]
        pub inner_shadow: bool,
    }
}

section! {
    pub struct Background {
        /// Background source.
        pub kind: BackgroundKind,
        /// Colour used when `kind = "color"` (and behind transparent images).
        #[default(Color::rgb(0x07, 0x06, 0x0d))]
        pub color: Color,
        /// Image path for `kind = "image"`, and the fallback for `kind = "shader"`.
        pub image: String,
        /// GLSL ES fragment shader for `kind = "shader"` (GLES only; `image` shows elsewhere). Relative paths are looked up in the active theme pack, e.g. `backgrounds/aurora.frag`.
        pub shader: String,
        /// How images are fitted to the output.
        pub fit: Fit,
        /// Animate theme backgrounds and shaders.
        #[default = true]
        pub animate: bool,
        /// Animation speed multiplier.
        #[default = 1.0]
        pub speed: f64,
    }
}

section! {
    pub struct Blur {
        /// Blur what is behind overlays.
        pub enabled: bool,
        /// Blur radius in logical pixels.
        #[default = 8]
        pub radius: u32,
        /// Number of blur passes.
        #[default = 2]
        pub passes: u32,
    }
}

section! {
    pub struct Theme {
        /// Theme pack name (a directory under one of the theme search paths). Hot-swapped live.
        #[default = "neon-default"]
        pub pack: String,
        /// Light/dark preference.
        pub variant: Variant,
        /// Palette token overrides applied on top of the pack (`accent`, `background`, `surface`, `text`, …).
        pub overrides: BTreeMap<String, Color>,
        /// Channel frame borders.
        pub frame: Frame,
        /// Grid background.
        pub background: Background,
        /// Darken tiles that are not hovered (0–1).
        pub dim_unfocused: f64,
        /// Background blur behind overlays.
        pub blur: Blur,
    }
}

// ───────────────────────────── grid / channels / focus / windows ─────────────────────────────

choice! {
    pub enum EmptySlot {
        /// Draw an empty frame.
        #[default]
        Frame,
        /// Draw a faint placeholder.
        Dim,
        /// Draw nothing.
        Hidden,
    }
}

choice! {
    pub enum LabelMode {
        #[default]
        Hover,
        Always,
        Never,
    }
}

choice! {
    pub enum LabelPosition {
        #[default]
        Inside,
        Below,
    }
}

section! {
    /// A round button in a bottom corner of the grid.
    pub struct CornerButton {
        /// Text shown under the button.
        pub label: String,
        /// Icon name resolved through the icon pack.
        pub icon: String,
        /// IPC method invoked on press.
        pub call: String,
        /// Parameters for `call`.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub params: Option<Value>,
    }
}

section! {
    pub struct CornerButtons {
        /// Show the corner buttons.
        #[default = true]
        pub enabled: bool,
        /// Diameter in logical pixels.
        #[default = 92.0]
        pub size: f64,
        /// Bottom-left button (default: Options).
        #[default(CornerButton {
            label: "Options".into(),
            icon: "neontv-options".into(),
            call: "channel.open".into(),
            params: Some(serde_json::json!({"channel": "settings"})),
        })]
        pub left: CornerButton,
        /// Bottom-right button (default: NeonBoard, the message board; it shows the number of unread notices).
        #[default(CornerButton {
            label: "NeonBoard".into(),
            icon: "neontv-board".into(),
            call: "channel.open".into(),
            params: Some(serde_json::json!({"channel": "board"})),
        })]
        pub right: CornerButton,
    }
}

section! {
    pub struct GridClock {
        /// Show the clock between the corner buttons.
        #[default = true]
        pub enabled: bool,
        /// Time format (strftime).
        #[default = "%H:%M"]
        pub format: String,
        /// Date format (strftime); empty hides the date.
        #[default = "%a %d/%m"]
        pub date_format: String,
        /// Blink the time separator every second.
        #[default = true]
        pub blink_separator: bool,
        /// Placement of the clock.
        #[default(Placement { anchor: Anchor::Bottom, offset_y: -28.0, ..Placement::default() })]
        pub placement: Placement,
    }
}

section! {
    pub struct Grid {
        /// Tiles per row.
        #[default = 4]
        pub columns: u32,
        /// Rows per page.
        #[default = 3]
        pub rows: u32,
        /// Tile aspect ratio as `W:H`.
        #[default = "16:9"]
        pub tile_aspect: String,
        /// Space between tiles in logical pixels.
        #[default = 18.0]
        pub gap: f64,
        /// Margin between the safe area and the grid.
        #[default(Edges { top: 48.0, right: 64.0, bottom: 150.0, left: 64.0 })]
        pub margin: Edges,
        /// Paging past the last page wraps to the first.
        #[default = true]
        pub page_wrap: bool,
        /// Show the left/right page arrows.
        #[default = true]
        pub page_arrows: bool,
        /// Show page dots.
        #[default = true]
        pub page_indicator: bool,
        /// Scale of a hovered tile.
        #[default = 1.06]
        pub hover_scale: f64,
        /// Upward lift of a hovered tile in logical pixels.
        #[default = 4.0]
        pub hover_lift: f64,
        /// Hovered tiles wobble gently (uses the `tile_hover` transition).
        #[default = true]
        pub wobble: bool,
        /// Render live window thumbnails inside tiles.
        #[default = true]
        pub live_previews: bool,
        /// Thumbnail refresh rate cap.
        #[default = 15]
        pub thumbnail_fps: u32,
        /// Thumbnail resolution relative to the tile size (0.25–2).
        #[default = 1.0]
        pub thumbnail_scale: f64,
        /// How unused slots look.
        pub empty_slot: EmptySlot,
        /// When tile titles are shown.
        pub labels: LabelMode,
        /// Where tile titles are drawn.
        pub label_position: LabelPosition,
        /// The two corner buttons.
        pub corner_buttons: CornerButtons,
        /// The grid clock.
        pub clock: GridClock,
    }
}

choice! {
    pub enum ChannelKind {
        /// Launches `exec` and shows its windows.
        #[default]
        App,
        /// The Homebrew Store.
        Store,
        /// The Options channel.
        Settings,
        /// The Storage channel.
        Files,
        /// A system-monitor tile.
        Monitor,
        /// An audio visualiser tile.
        Visualizer,
    }
}

choice! {
    pub enum PreviewKind {
        /// Live thumbnail of the channel's window, falling back to the banner.
        #[default]
        Live,
        Icon,
        Banner,
        /// Live CPU/memory graphs.
        Monitor,
        /// Live audio spectrum.
        Visualizer,
    }
}

section! {
    /// A channel pinned to the grid.
    pub struct ChannelSpec {
        /// Unique id, used by `channel.open`.
        pub id: String,
        /// What the channel is.
        pub kind: ChannelKind,
        /// Title shown on the tile.
        pub title: String,
        /// Command line for `kind = "app"`.
        pub exec: Vec<String>,
        /// Wayland `app_id` (or X11 class) whose windows belong to this channel.
        pub app_id: String,
        /// Icon name.
        pub icon: String,
        /// Banner image or animated banner (relative to the theme or absolute).
        pub banner: String,
        /// Jingle played on the preview card (an audio file, relative to the theme or absolute); empty plays the channel's own generated jingle.
        pub jingle: String,
        /// What the tile shows.
        pub preview: PreviewKind,
        /// Page index (0-based).
        pub page: u32,
        /// Slot on the page (0-based, row-major). Omit to take the first free slot.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub slot: Option<u32>,
    }
}

fn channel(
    id: &str,
    kind: ChannelKind,
    title: &str,
    exec: &[&str],
    app_id: &str,
    preview: PreviewKind,
    slot: u32,
) -> ChannelSpec {
    ChannelSpec {
        id: id.into(),
        kind,
        title: title.into(),
        exec: svec(exec),
        app_id: app_id.into(),
        icon: format!("neontv-{id}"),
        banner: String::new(),
        jingle: String::new(),
        preview,
        page: 0,
        slot: Some(slot),
    }
}

fn default_channels() -> Vec<ChannelSpec> {
    use ChannelKind as K;
    use PreviewKind as P;
    vec![
        channel("store", K::Store, "Homebrew Store", &["neontv-store"], "org.neontv.Store", P::Banner, 0),
        channel("files", K::Files, "Storage", &["neontv-files"], "org.neontv.Files", P::Banner, 1),
        channel("settings", K::Settings, "Options", &["neontv-settings"], "org.neontv.Settings", P::Banner, 2),
        channel("terminal", K::App, "Terminal", &["foot"], "foot", P::Live, 3),
        channel("monitor", K::Monitor, "System Monitor", &[], "", P::Monitor, 4),
        channel("visualizer", K::Visualizer, "Audio Visualizer", &[], "", P::Visualizer, 5),
    ]
}

/// Channels NeonTV always has without a tile of their own: opening one (a
/// corner button, a hotkey, `channel.open`) gives it a tile while it runs.
/// A pinned channel with the same id takes precedence.
pub fn builtin_channels() -> Vec<ChannelSpec> {
    use ChannelKind as K;
    use PreviewKind as P;
    vec![ChannelSpec {
        slot: None,
        ..channel("board", K::App, "NeonBoard", &["neontv-board"], "org.neontv.Board", P::Banner, 0)
    }]
}

choice! {
    pub enum SlotPolicy {
        /// First free slot, scanning pages in order.
        #[default]
        FirstFree,
        /// Next free slot after the focused channel.
        AfterFocused,
        /// First free slot on the last page.
        LastPage,
    }
}

section! {
    pub struct Channels {
        /// Pinned channels.
        #[default(default_channels())]
        pub pinned: Vec<ChannelSpec>,
        /// Give windows that match no pinned channel a channel of their own.
        #[default = true]
        pub auto_assign_windows: bool,
        /// Where auto-assigned channels go.
        pub new_window_slot: SlotPolicy,
        /// Put all windows with the same `app_id` in one channel.
        #[default = true]
        pub group_by_app: bool,
        /// Remember the slot of auto-assigned apps across sessions.
        #[default = true]
        pub remember_slots: bool,
        /// Maximum number of grid pages.
        #[default = 8]
        pub max_pages: u32,
    }
}

section! {
    pub struct Focus {
        /// Zoom the tile out to full screen when opening a channel.
        #[default = true]
        pub zoom_from_tile: bool,
        /// Show a "back to grid" button in focus mode.
        #[default = true]
        pub back_button: bool,
        /// Placement of the back button.
        #[default(Placement { anchor: Anchor::TopLeft, offset_x: 24.0, offset_y: 24.0, ..Placement::default() })]
        pub back_button_placement: Placement,
        /// Letterbox focused channels to `display.aspect`.
        pub letterbox: bool,
        /// Return to the grid when the last window of a focused channel closes.
        #[default = true]
        pub return_to_grid_on_close: bool,
        /// Opening a channel from its tile shows its preview card first (banner, jingle, Start and Menu); `channel.open` always opens directly.
        #[default = true]
        pub preview_card: bool,
        /// Hold the pointer button on a tile this long (ms) to pick it up and drag it to another slot; 0 disables.
        #[default = 450]
        pub drag_hold_ms: u32,
    }
}

choice! {
    pub enum Presentation {
        /// Full screen inside its channel.
        #[default]
        Focus,
        /// Floating over the focused channel or grid.
        Overlay,
        /// Kept as a tile only; never auto-focused.
        Grid,
    }
}

choice! {
    pub enum Decorations {
        /// NeonTV draws frames (channel style).
        #[default]
        Server,
        /// Applications draw their own.
        Client,
        None,
    }
}

section! {
    pub struct OverlayGeometry {
        /// Overlay width as a fraction of the safe area.
        #[default = 0.72]
        pub width: f64,
        /// Overlay height as a fraction of the safe area.
        #[default = 0.72]
        pub height: f64,
        /// Darkening applied behind overlays (0–1).
        #[default = 0.45]
        pub dim: f64,
    }
}

section! {
    /// Per-window rule; the first matching rule wins.
    pub struct WindowRule {
        /// Glob on the Wayland `app_id` / X11 class; empty matches any.
        pub app_id: String,
        /// Glob on the window title; empty matches any.
        pub title: String,
        /// Presentation to use.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub presentation: Option<Presentation>,
        /// Put the window in this channel id.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub channel: Option<String>,
        /// Window opacity (0–1).
        #[serde(skip_serializing_if = "Option::is_none")]
        pub opacity: Option<f64>,
    }
}

section! {
    pub struct Windows {
        /// Presentation for new top-level windows.
        pub default_presentation: Presentation,
        /// Show dialogs and transient windows as overlays.
        #[default = true]
        pub dialogs_as_overlay: bool,
        /// Overlay size and dimming.
        pub overlay: OverlayGeometry,
        /// Who draws window decorations.
        pub decorations: Decorations,
        /// Window rules, evaluated in order.
        pub rules: Vec<WindowRule>,
        /// App ids (globs) shown as system prompts, such as the password prompt: centred above everything with the screen dimmed, holding keyboard focus until they close.
        #[default(vec!["org.neontv.Polkit".to_owned()])]
        pub prompt_apps: Vec<String>,
    }
}

// ───────────────────────────── animation / cursor / input / hotkeys ─────────────────────────────

fn default_curves() -> BTreeMap<String, Curve> {
    BTreeMap::from([
        ("linear".into(), Curve::Linear),
        ("smooth".into(), Curve::CubicBezier { x1: 0.25, y1: 0.1, x2: 0.25, y2: 1.0 }),
        ("snap".into(), Curve::CubicBezier { x1: 0.2, y1: 0.0, x2: 0.0, y2: 1.0 }),
        ("bounce".into(), Curve::Spring { stiffness: 380.0, damping: 18.0, mass: 1.0 }),
        ("wobble".into(), Curve::Spring { stiffness: 220.0, damping: 9.0, mass: 1.0 }),
    ])
}

section! {
    pub struct Transitions {
        /// Tile under the pointer grows and wobbles.
        #[default(Transition::new("wobble", 260))]
        pub tile_hover: Transition,
        /// Tile pressed.
        #[default(Transition::new("snap", 180))]
        pub tile_select: Transition,
        /// Tile zooms into focus mode.
        #[default(Transition::new("snap", 420))]
        pub channel_open: Transition,
        /// Focus mode shrinks back into its tile.
        #[default(Transition::new("snap", 360))]
        pub channel_close: Transition,
        /// Grid page slides.
        #[default(Transition::new("smooth", 380))]
        pub page_flip: Transition,
        /// Cross-fade between modes.
        #[default(Transition::new("smooth", 500))]
        pub mode_switch: Transition,
        /// Overlay appears.
        #[default(Transition::new("bounce", 260))]
        pub overlay_open: Transition,
        /// Overlay disappears.
        #[default(Transition::new("snap", 180))]
        pub overlay_close: Transition,
        /// Options pages and menus slide.
        #[default(Transition::new("smooth", 280))]
        pub menu_slide: Transition,
        /// Store cards flip to show details.
        #[default(Transition::new("bounce", 340))]
        pub card_flip: Transition,
        /// Toasts slide in and out.
        #[default(Transition::new("smooth", 240))]
        pub toast: Transition,
        /// Cursor tilt easing.
        #[default(Transition::new("smooth", 90))]
        pub cursor_tilt: Transition,
    }
}

section! {
    pub struct Animation {
        /// Master switch for all animations.
        #[default = true]
        pub enabled: bool,
        /// Global speed multiplier (2 = twice as fast).
        #[default = 1.0]
        pub speed: f64,
        /// Named easing curves referenced by transitions.
        #[default(default_curves())]
        pub curves: BTreeMap<String, Curve>,
        /// Per-transition timing.
        pub transitions: Transitions,
    }
}

choice! {
    pub enum Stick {
        #[default]
        Left,
        Right,
    }
}

fn default_gamepad_buttons() -> BTreeMap<String, String> {
    [
        ("south", "click"),
        ("east", "back"),
        ("west", "secondary_click"),
        ("north", "home"),
        ("start", "home"),
        ("select", "mode_cycle"),
        ("left_trigger", "page_prev"),
        ("right_trigger", "page_next"),
        ("left_bumper", "page_prev"),
        ("right_bumper", "page_next"),
        ("left_thumb", "keyboard"),
        ("dpad_left", "page_prev"),
        ("dpad_right", "page_next"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect()
}

section! {
    pub struct Gamepad {
        /// Let a gamepad drive the pointer.
        #[default = true]
        pub enabled: bool,
        /// `auto` (first connected pad) or a device name substring.
        #[default = "auto"]
        pub device: String,
        /// Stick that moves the pointer.
        pub stick: Stick,
        /// Pointer speed at full deflection, logical pixels per second.
        #[default = 1400.0]
        pub speed: f64,
        /// Response curve exponent (1 = linear).
        #[default = 2.0]
        pub acceleration: f64,
        /// Ignored stick deflection (0–0.9).
        #[default = 0.15]
        pub deadzone: f64,
        /// Stick that scrolls.
        #[default(Stick::Right)]
        pub scroll_stick: Stick,
        /// Button → action. Buttons: `south`, `east`, `west`, `north`, `start`, `select`, `mode`, `left_bumper`, `right_bumper`, `left_trigger`, `right_trigger`, `left_thumb`, `right_thumb`, `dpad_up`, `dpad_down`, `dpad_left`, `dpad_right`. Actions: `click`, `secondary_click`, `middle_click`, `back`, `home`, `page_prev`, `page_next`, `up`, `down`, `left`, `right`, `activate`, `mode_cycle`, `keyboard` (show or hide NeonKeys), or `call:<ipc.method>`.
        #[default(default_gamepad_buttons())]
        pub buttons: BTreeMap<String, String>,
    }
}

section! {
    pub struct Cursor {
        /// Cursor theme name; `neon` is the built-in pointer.
        #[default = "neon"]
        pub theme: String,
        /// Cursor size in logical pixels.
        #[default = 32]
        pub size: u32,
        /// Tilt the pointer in the direction of motion.
        #[default = true]
        pub tilt: bool,
        /// Maximum tilt angle in degrees.
        #[default = 18.0]
        pub tilt_max_deg: f64,
        /// Draw a fading trail.
        pub trail: bool,
        /// Trail length in samples.
        #[default = 6]
        pub trail_length: u32,
        /// Hide the pointer after this many idle milliseconds; 0 never hides.
        pub hide_after_ms: u32,
        /// Gamepad pointer control.
        pub gamepad: Gamepad,
    }
}

section! {
    pub struct Keyboard {
        /// XKB layout(s), comma separated (`us,de`): the first is used at start; switch with `$leader+space`, `keyboard.next` or an XKB `grp:` option.
        #[default = "us"]
        pub layout: String,
        /// XKB variant(s), one per layout, comma separated (`,nodeadkeys`).
        pub variant: String,
        /// XKB model.
        pub model: String,
        /// XKB options, e.g. `caps:escape,grp:alt_shift_toggle,compose:ralt` (Caps Lock and Ctrl remaps, layout switch keys, the Compose key).
        pub options: String,
        /// XKB rules file.
        pub rules: String,
        /// Key repeats per second.
        #[default = 25]
        pub repeat_rate: u32,
        /// Delay before repeat starts, in milliseconds.
        #[default = 600]
        pub repeat_delay: u32,
        /// Enable Num Lock at start-up.
        #[default = true]
        pub numlock: bool,
        /// Show the active layout at the top right of the grid when there are several.
        #[default = true]
        pub show_layout: bool,
        /// Show the new layout on screen when it changes.
        #[default = true]
        pub layout_osd: bool,
    }
}

choice! {
    pub enum AccelProfile {
        /// A constant factor (the speed setting).
        Flat,
        /// libinput's speed-dependent acceleration.
        #[default]
        Adaptive,
        /// NeonTV's curve (`accel_curve`): a factor for each hand speed.
        Custom,
    }
}

choice! {
    pub enum ClickMethod {
        /// The device's default.
        #[default]
        Default,
        /// The bottom of the pad is split into left, middle and right buttons.
        ButtonAreas,
        /// The number of fingers decides: one left, two right, three middle.
        Clickfinger,
    }
}

choice! {
    pub enum TapButtons {
        /// One, two, three fingers: left, right, middle.
        #[default]
        LeftRightMiddle,
        /// One, two, three fingers: left, middle, right.
        LeftMiddleRight,
    }
}

section! {
    /// Actions for a swipe in each direction.
    pub struct SwipeActions {
        /// Swipe left.
        pub left: String,
        /// Swipe right.
        pub right: String,
        /// Swipe up.
        pub up: String,
        /// Swipe down.
        pub down: String,
    }
}

choice! {
    pub enum ImeMethod {
        /// No input method (NeonKeys still types through text fields).
        #[default]
        None,
        /// Fcitx5.
        Fcitx5,
        /// IBus.
        Ibus,
        /// `input.ime.command`.
        Custom,
    }
}

section! {
    /// An input method for Chinese, Japanese, Korean and other scripts typed through composition, or a third-party on-screen keyboard.
    pub struct Ime {
        /// The input method started with the session: `none`, `fcitx5`, `ibus` or `custom`.
        pub method: ImeMethod,
        /// Command line for `custom`; for `fcitx5` and `ibus` it replaces the default command when set.
        pub command: Vec<String>,
        /// Point toolkits that do not speak Wayland input methods (Qt 5, SDL, GLFW, X11 programs) at the input method through environment variables.
        #[default = true]
        pub toolkit_env: bool,
    }
}

impl Ime {
    /// The command that starts the input method (in the foreground).
    pub fn command_line(&self) -> Option<Vec<String>> {
        let default: &[&str] = match self.method {
            ImeMethod::None => return None,
            ImeMethod::Fcitx5 => &["fcitx5", "--replace"],
            ImeMethod::Ibus => &["ibus", "start", "--type", "wayland"],
            ImeMethod::Custom => &[],
        };
        let cmd = if self.command.is_empty() {
            default.iter().map(|s| (*s).to_owned()).collect()
        } else {
            self.command.clone()
        };
        (!cmd.is_empty()).then_some(cmd)
    }

    /// The autostart entry for the input method.
    pub fn autostart(&self) -> Option<Autostart> {
        Some(Autostart {
            name: "input method".into(),
            cmd: self.command_line()?,
            delay_ms: 0,
            restart: Restart::OnFailure,
        })
    }

    /// Environment for programs started in the session (`session.env`
    /// goes on top).
    pub fn env(&self) -> Vec<(&'static str, &'static str)> {
        let name = match self.method {
            _ if !self.toolkit_env => return Vec::new(),
            ImeMethod::Fcitx5 => "fcitx",
            ImeMethod::Ibus => "ibus",
            ImeMethod::None | ImeMethod::Custom => return Vec::new(),
        };
        let (xmods, qt) =
            if name == "fcitx" { ("@im=fcitx", "wayland;fcitx;ibus") } else { ("@im=ibus", "wayland;ibus") };
        vec![
            ("XMODIFIERS", xmods),
            ("QT_IM_MODULE", name),
            ("QT_IM_MODULES", qt),
            ("SDL_IM_MODULE", name),
            ("GLFW_IM_MODULE", "ibus"),
        ]
    }
}

section! {
    pub struct Gestures {
        /// Touchpad swipes and pinches with three or more fingers belong to the shell; fewer go to the application under the pointer.
        #[default = true]
        pub enabled: bool,
        /// How far fingers must travel (logical pixels) before a swipe counts.
        #[default = 60.0]
        pub threshold: f64,
        /// Three-finger swipes (gamepad action names: `page_next`, `home`, `back`, `keyboard`, `mode_cycle`, `call:<method>`, …; empty: nothing). Swiping left reveals the next page.
        #[default(SwipeActions { left: "page_next".into(), right: "page_prev".into(), up: "home".into(), down: String::new() })]
        pub swipe3: SwipeActions,
        /// Four-finger swipes.
        #[default(SwipeActions { left: "page_next".into(), right: "page_prev".into(), up: "keyboard".into(), down: String::new() })]
        pub swipe4: SwipeActions,
        /// Pinching three or more fingers together.
        #[default = "home"]
        pub pinch_in: String,
        /// Spreading three or more fingers apart.
        pub pinch_out: String,
    }
}

section! {
    pub struct Pointer {
        /// libinput acceleration profile.
        pub accel_profile: AccelProfile,
        /// Pointer speed (-1 to 1).
        pub speed: f64,
        /// Reverse scroll direction.
        pub natural_scroll: bool,
        /// Swap primary and secondary buttons.
        pub left_handed: bool,
        /// Scroll distance multiplier.
        #[default = 1.0]
        pub scroll_factor: f64,
        /// The `custom` acceleration curve: points of (hand speed in device units per millisecond, factor), straight lines between them.
        #[default(vec![[0.0, 1.0], [0.5, 1.2], [1.5, 2.0], [4.0, 3.0]])]
        pub accel_curve: Vec<[f64; 2]>,
        /// Press left and right together for a middle click.
        pub middle_emulation: bool,
    }
}

choice! {
    pub enum ScrollMethod {
        #[default]
        TwoFinger,
        Edge,
        None,
    }
}

section! {
    pub struct Touchpad {
        /// Tap to click.
        #[default = true]
        pub tap_to_click: bool,
        /// Reverse scroll direction.
        #[default = true]
        pub natural_scroll: bool,
        /// Ignore the touchpad while typing (palm rejection while you type; libinput also ignores palms on its own).
        #[default = true]
        pub disable_while_typing: bool,
        /// Scroll method.
        pub scroll_method: ScrollMethod,
        /// Pointer speed (-1 to 1).
        pub speed: f64,
        /// Acceleration profile (`custom` uses `input.pointer.accel_curve`).
        pub accel_profile: AccelProfile,
        /// Which buttons one-, two- and three-finger taps press.
        pub tap_buttons: TapButtons,
        /// Tap, then hold and move, to drag.
        #[default = true]
        pub tap_and_drag: bool,
        /// Lifting the finger briefly does not end a tap-and-drag.
        pub drag_lock: bool,
        /// How a click on the pad picks its button.
        pub click_method: ClickMethod,
        /// Press left and right together for a middle click.
        pub middle_emulation: bool,
        /// Turn the touchpad off while a mouse is plugged in.
        pub disable_with_mouse: bool,
        /// Scroll distance multiplier.
        #[default = 1.0]
        pub scroll_factor: f64,
    }
}

section! {
    pub struct Touch {
        /// Accept touchscreen input.
        #[default = true]
        pub enabled: bool,
        /// Output the touchscreen maps to; empty picks the built-in panel.
        pub output: String,
    }
}

section! {
    pub struct Input {
        /// Keyboard settings.
        pub keyboard: Keyboard,
        /// Mouse settings.
        pub pointer: Pointer,
        /// Touchpad settings.
        pub touchpad: Touchpad,
        /// Touchscreen settings.
        pub touch: Touch,
        /// Touchpad gestures.
        pub gestures: Gestures,
        /// Input method (Fcitx5, IBus).
        pub ime: Ime,
    }
}

section! {
    /// A key binding: the IPC method to invoke and its parameters.
    pub struct Binding {
        /// IPC method, e.g. `mode.set` or `process.spawn`.
        pub call: String,
        /// Parameters passed to the method.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub params: Option<Value>,
        /// Repeat while held.
        pub repeat: bool,
        /// Fire on key release instead of press.
        pub on_release: bool,
        /// Only active in these modes; empty means every mode.
        pub modes: Vec<String>,
        /// Shown in hint overlays and the Options channel.
        pub description: String,
    }
}

fn bind(call: &str, params: Value, description: &str) -> Binding {
    Binding {
        call: call.into(),
        params: if params.is_null() { None } else { Some(params) },
        description: description.into(),
        ..Binding::default()
    }
}

fn default_bindings() -> BTreeMap<String, Binding> {
    use serde_json::json;
    let mut b = BTreeMap::new();
    let mut add = |k: &str, v: Binding| {
        b.insert(k.to_owned(), v);
    };
    add("$leader+Return", bind("process.spawn", json!({"terminal": true}), "Open a terminal"));
    add("$leader+Escape", bind("grid.home", Value::Null, "Back to the channel grid"));
    add("$leader+Left", bind("grid.page", json!({"delta": -1}), "Previous grid page"));
    add("$leader+Right", bind("grid.page", json!({"delta": 1}), "Next grid page"));
    add("$leader+S", bind("channel.open", json!({"channel": "store"}), "Open the Homebrew Store"));
    add("$leader+O", bind("channel.open", json!({"channel": "settings"}), "Open Options"));
    add("$leader+E", bind("channel.open", json!({"channel": "files"}), "Open Storage"));
    add("$leader+Q", bind("window.close", Value::Null, "Close the focused window"));
    add("$leader+space", bind("keyboard.next", Value::Null, "Next keyboard layout"));
    add("$leader+V", bind("clipboard.show", Value::Null, "Clipboard history"));
    // Media keys (NeonMixer and MPRIS players).
    add("XF86AudioRaiseVolume", bind("mixer.volume", json!({"delta": "step", "osd": true}), "Volume up"));
    add("XF86AudioLowerVolume", bind("mixer.volume", json!({"delta": "-step", "osd": true}), "Volume down"));
    add("XF86AudioMute", bind("mixer.mute", json!({"osd": true}), "Mute or unmute"));
    add("XF86AudioMicMute", bind("mixer.mic_mute", json!({"osd": true}), "Mute or unmute the microphone"));
    add("XF86AudioPlay", bind("media.play_pause", Value::Null, "Play or pause"));
    add("XF86AudioPause", bind("media.pause", Value::Null, "Pause"));
    add("XF86AudioStop", bind("media.stop", Value::Null, "Stop"));
    add("XF86AudioNext", bind("media.next", Value::Null, "Next track"));
    add("XF86AudioPrev", bind("media.previous", Value::Null, "Previous track"));
    add("$leader+grave", bind("mode.cycle", json!({"delta": 1}), "Next mode"));
    add("$leader+Shift+grave", bind("mode.cycle", json!({"delta": -1}), "Previous mode"));
    for (key, mode) in [
        ("F1", "classic"),
        ("F2", "store"),
        ("F3", "barebones"),
        ("F4", "advanced"),
        ("F5", "expert"),
        ("F6", "custom"),
    ] {
        add(&format!("$leader+{key}"), bind("mode.set", json!({"mode": mode}), &format!("Switch to {mode} mode")));
    }
    add("$leader+Shift+R", bind("config.reload", Value::Null, "Reload configuration files"));
    add("$leader+Shift+E", bind("session.exit", Value::Null, "Leave the session"));
    b
}

section! {
    pub struct Hotkeys {
        /// Master switch for all bindings.
        #[default = true]
        pub enabled: bool,
        /// Modifier substituted for `$leader` in binding keys.
        #[default = "Super"]
        pub leader: String,
        /// Time allowed between the steps of a chord (`"$leader+K $leader+M"`), in milliseconds.
        #[default = 800]
        pub chord_timeout_ms: u32,
        /// Key combination → binding. Keys look like `Ctrl+Alt+T`; separate chord steps with a space.
        #[default(default_bindings())]
        pub bindings: BTreeMap<String, Binding>,
    }
}

// ───────────────────────────── audio / fonts / icons ─────────────────────────────

section! {
    pub struct Sfx {
        /// Play interface sound effects.
        #[default = true]
        pub enabled: bool,
        /// Effects volume (0–1).
        #[default = 0.7]
        pub volume: f64,
        /// Sound pack: `theme` uses the theme pack's sounds, or a pack name.
        #[default = "theme"]
        pub pack: String,
        /// Per-cue file overrides: cue name (`tile_hover`, `tile_select`, `back`, `page_flip`, `error`, `startup`, `install_done`, …) → audio file.
        pub cues: BTreeMap<String, String>,
        /// Random pitch variation applied to repeated cues (0–0.5).
        #[default = 0.04]
        pub pitch_variation: f64,
        /// Play channel jingles on preview cards.
        #[default = true]
        pub jingles: bool,
    }
}

section! {
    pub struct Bgm {
        /// Play background music on shell surfaces.
        #[default = true]
        pub enabled: bool,
        /// Music volume (0–1).
        #[default = 0.35]
        pub volume: f64,
        /// Per-scene track overrides: `grid`, `store`, `settings`, `files` → audio file. Unset scenes use the theme's.
        pub tracks: BTreeMap<String, String>,
        /// Cross-fade time between tracks in milliseconds.
        #[default = 800]
        pub fade_ms: u32,
        /// Fade the music out while a channel is in focus mode.
        #[default = true]
        pub duck_in_channels: bool,
    }
}

section! {
    pub struct Visualizer {
        /// Capture what the system is playing for the Audio Visualizer channel.
        #[default = true]
        pub enabled: bool,
        /// Capture command writing signed 16-bit little-endian mono PCM to stdout; `{rate}` is replaced by `rate`.
        #[default(svec(&["parec", "--device=@DEFAULT_MONITOR@", "--format=s16le", "--rate={rate}", "--channels=1", "--latency-msec=20"]))]
        pub command: Vec<String>,
        /// Capture sample rate in Hz.
        #[default = 22050]
        pub rate: u32,
        /// Number of spectrum bands.
        #[default = 24]
        pub bands: u32,
        /// Spectrum updates per second.
        #[default = 20]
        pub fps: u32,
    }
}

section! {
    pub struct Audio {
        /// Output device for shell sounds: `default` or part of an ALSA device name (PipeWire and PulseAudio sinks appear through their ALSA plugins).
        #[default = "default"]
        pub output_device: String,
        /// Sound effects.
        pub sfx: Sfx,
        /// Background music.
        pub bgm: Bgm,
        /// Audio Visualizer capture.
        pub visualizer: Visualizer,
        /// NeonMixer: show the volume on screen when it changes from the keyboard, a remote or a pad.
        #[default = true]
        pub osd: bool,
        /// How much the volume keys change the volume (0.01–0.25).
        #[default = 0.05]
        pub volume_step: f64,
    }
}

choice! {
    pub enum Antialias {
        None,
        #[default]
        Grayscale,
        Subpixel,
    }
}

choice! {
    pub enum Hinting {
        None,
        #[default]
        Slight,
        Medium,
        Full,
    }
}

choice! {
    pub enum SubpixelOrder {
        #[default]
        Rgb,
        Bgr,
        Vrgb,
        Vbgr,
    }
}

section! {
    pub struct FontRendering {
        /// Anti-aliasing method.
        pub antialias: Antialias,
        /// Hinting strength.
        pub hinting: Hinting,
        /// Subpixel layout for subpixel anti-aliasing.
        pub subpixel_order: SubpixelOrder,
        /// Gamma applied to glyph coverage.
        #[default = 1.0]
        pub gamma: f64,
    }
}

section! {
    pub struct Fonts {
        /// Body text in menus and the store.
        #[default(FontSpec::sized("theme", 11.0, 400))]
        pub ui: FontSpec,
        /// Headings and channel titles in focus mode.
        #[default(FontSpec::sized("theme", 20.0, 700))]
        pub title: FontSpec,
        /// Tile labels and corner-button captions.
        #[default(FontSpec::sized("theme", 13.0, 600))]
        pub label: FontSpec,
        /// Monospace text (Bare Bones overlay, logs, telemetry).
        #[default(FontSpec::sized("monospace", 10.5, 400))]
        pub mono: FontSpec,
        /// Rasterisation options.
        pub rendering: FontRendering,
    }
}

choice! {
    pub enum Prefer {
        #[default]
        Svg,
        Png,
    }
}

section! {
    pub struct Icons {
        /// Icon pack name. Hot-swapped live (`neontvctl icon-pack set <name>`).
        #[default = "neon-default"]
        pub pack: String,
        /// Packs searched when the active pack lacks an icon.
        #[default(svec(&["hicolor"]))]
        pub fallback: Vec<String>,
        /// Directories searched for packs, in order. `~` and `$VARS` are expanded.
        #[default(svec(&[
            "$XDG_CONFIG_HOME/neontv/icons",
            "$XDG_DATA_HOME/neontv/icons",
            "/usr/local/share/neontv/icons",
            "/usr/share/neontv/icons",
            "$XDG_DATA_HOME/icons",
            "/usr/share/icons",
        ]))]
        pub search_paths: Vec<String>,
        /// Size used when a caller does not ask for one.
        #[default = 48]
        pub default_size: u32,
        /// Preferred format when a pack has both.
        pub prefer: Prefer,
        /// Tint `-symbolic` icons with the theme's text colour.
        #[default = true]
        pub recolor_symbolic: bool,
        /// Rasterised icon cache budget in MiB.
        #[default = 64]
        pub cache_budget_mb: u32,
        /// Icon name → replacement icon name or file path.
        pub overrides: BTreeMap<String, String>,
    }
}

// ───────────────────────────── store ─────────────────────────────

choice! {
    pub enum AurHelper {
        /// `paru` if installed, else `yay`.
        #[default]
        Auto,
        Paru,
        Yay,
        /// Search only; installs are refused.
        None,
    }
}

section! {
    pub struct Aur {
        /// Show AUR packages in the store.
        #[default = true]
        pub enabled: bool,
        /// Helper used to build and install AUR packages.
        pub helper: AurHelper,
        /// AUR RPC v5 endpoint.
        #[default = "https://aur.archlinux.org/rpc/v5"]
        pub rpc_url: String,
        /// cgit base used to fetch PKGBUILDs for review.
        #[default = "https://aur.archlinux.org/cgit/aur.git"]
        pub cgit_url: String,
        /// Refuse AUR installs unless the caller confirms it showed the PKGBUILD (`"reviewed": true`).
        #[default = true]
        pub require_review: bool,
        /// HTTP timeout in milliseconds.
        #[default = 15000]
        pub timeout_ms: u32,
        /// Extra arguments passed to the helper.
        pub extra_args: Vec<String>,
    }
}

section! {
    pub struct Pacman {
        /// Install with `-Syu <pkg>` instead of `-S <pkg>` (full upgrade first, the Arch-recommended way).
        pub sysupgrade_on_install: bool,
        /// Use `checkupdates` (pacman-contrib) to list updates without touching the system database.
        #[default = true]
        pub use_checkupdates: bool,
        /// Extra arguments passed to pacman.
        pub extra_args: Vec<String>,
    }
}

choice! {
    pub enum FlatpakScope {
        #[default]
        User,
        System,
    }
}

section! {
    pub struct Flatpak {
        /// Remote used for installs.
        #[default = "flathub"]
        pub remote: String,
        /// Installation scope.
        pub scope: FlatpakScope,
        /// Extra arguments passed to flatpak.
        pub extra_args: Vec<String>,
    }
}

section! {
    pub struct Apt {
        /// Extra arguments passed to apt-get.
        pub extra_args: Vec<String>,
    }
}

section! {
    /// A store category and the keywords that put a package in it.
    pub struct CategoryRule {
        /// Category name shown in the store.
        pub name: String,
        /// Lower-case words or phrases matched against package names, descriptions and keywords.
        pub keywords: Vec<String>,
    }
}

fn rule(name: &str, keywords: &[&str]) -> CategoryRule {
    CategoryRule { name: name.into(), keywords: svec(keywords) }
}

fn default_categories() -> Vec<CategoryRule> {
    vec![
        rule(
            "Emulators",
            &[
                "emulator",
                "emulators",
                "emulation",
                "emu",
                "retroarch",
                "libretro",
                "mame",
                "dosbox",
                "snes",
                "gameboy",
                "game boy",
                "playstation",
                "nintendo",
                "n64",
                "dreamcast",
                "sega",
                "arcade emulator",
            ],
        ),
        rule(
            "Games",
            &[
                "game",
                "games",
                "gaming",
                "puzzle",
                "arcade",
                "rpg",
                "shooter",
                "platformer",
                "roguelike",
                "strategy",
                "chess",
                "steam",
                "proton",
                "lutris",
            ],
        ),
        rule(
            "Audio",
            &[
                "audio",
                "music",
                "sound",
                "synth",
                "synthesizer",
                "midi",
                "pipewire",
                "pulseaudio",
                "alsa",
                "jack",
                "mp3",
                "flac",
                "daw",
                "podcast",
                "equalizer",
            ],
        ),
        rule("Video", &["video", "movie", "mpv", "vlc", "ffmpeg", "webcam", "obs", "screencast", "media player"]),
        rule(
            "Graphics",
            &[
                "image", "images", "graphics", "photo", "drawing", "paint", "svg", "3d", "blender", "gimp", "krita",
                "pixel",
            ],
        ),
        rule(
            "Internet",
            &["browser", "web", "email", "mail", "chat", "irc", "matrix", "torrent", "messenger", "rss", "vpn"],
        ),
        rule("Office", &["office", "document", "spreadsheet", "pdf", "notes", "calendar", "ebook", "latex"]),
        rule(
            "Development",
            &[
                "development",
                "compiler",
                "editor",
                "ide",
                "debugger",
                "git",
                "sdk",
                "programming",
                "language server",
                "toolchain",
            ],
        ),
        rule(
            "System",
            &[
                "kernel",
                "driver",
                "drivers",
                "firmware",
                "bootloader",
                "filesystem",
                "disk",
                "daemon",
                "systemd",
                "bios",
            ],
        ),
    ]
}

section! {
    pub struct Store {
        /// Package backends in priority order. Unavailable ones are skipped. Known: `pacman`, `aur`, `flatpak`, `apt`.
        #[default(svec(&["pacman", "aur", "flatpak", "apt"]))]
        pub backends: Vec<String>,
        /// Command prefix used to gain root for system package changes (`pkexec`, `sudo -n`, `doas -n`, `run0`).
        #[default(svec(&["pkexec"]))]
        pub elevate: Vec<String>,
        /// Maximum results per backend per search.
        #[default = 60]
        pub search_limit: u32,
        /// Category rules, first match wins.
        #[default(default_categories())]
        pub categories: Vec<CategoryRule>,
        /// Category for packages that match no rule.
        #[default = "Utilities"]
        pub fallback_category: String,
        /// Package name → category, overriding the rules.
        pub category_overrides: BTreeMap<String, String>,
        /// Badge installed packages on store cards.
        #[default = true]
        pub show_installed: bool,
        /// Ask for confirmation before removing.
        #[default = true]
        pub confirm_remove: bool,
        /// Log lines kept per job for the details popup.
        #[default = 2000]
        pub log_lines: u32,
        /// AUR settings.
        pub aur: Aur,
        /// pacman settings.
        pub pacman: Pacman,
        /// Flatpak settings.
        pub flatpak: Flatpak,
        /// apt settings.
        pub apt: Apt,
    }
}

// ───────────────────────────── telemetry / barebones ─────────────────────────────

choice! {
    pub enum GraphStyle {
        Line,
        Bars,
        #[default]
        Area,
    }
}

choice! {
    pub enum TempUnit {
        #[default]
        Celsius,
        Fahrenheit,
    }
}

section! {
    pub struct Telemetry {
        /// Collect and show telemetry.
        pub enabled: bool,
        /// Sampling interval in milliseconds.
        #[default = 1000]
        pub sample_interval_ms: u32,
        /// Samples kept per metric for graphs.
        #[default = 120]
        pub history_len: u32,
        /// Metrics to collect: `cpu`, `gpu`, `memory`, `temperature`, `network`, `disk`, `frame_time`.
        #[default(svec(&["cpu", "gpu", "memory", "temperature", "network", "disk", "frame_time"]))]
        pub metrics: Vec<String>,
        /// Overlay per-channel load graphs on grid tiles.
        #[default = true]
        pub tile_overlay: bool,
        /// Graph style.
        pub graph_style: GraphStyle,
        /// Show the compositor frame-time graph.
        pub frame_graph: bool,
        /// Show the live IPC monitor panel.
        pub ipc_monitor: bool,
        /// Temperature unit.
        pub temperature_unit: TempUnit,
        /// Placement of the telemetry panel.
        #[default(Placement { anchor: Anchor::TopRight, offset_x: -24.0, offset_y: 24.0, ..Placement::default() })]
        pub placement: Placement,
    }
}

choice! {
    pub enum TtyPosition {
        Top,
        #[default]
        Bottom,
        Full,
    }
}

section! {
    pub struct Barebones {
        /// Where the TTY overlay sits.
        pub position: TtyPosition,
        /// Visible lines (ignored when `position = "full"`).
        #[default = 12]
        pub lines: u32,
        /// Overlay background opacity (0–1).
        #[default = 0.85]
        pub opacity: f64,
        /// Echo IPC traffic into the overlay.
        #[default = true]
        pub show_ipc_traffic: bool,
        /// Prompt for typed IPC commands.
        #[default = "neontv> "]
        pub prompt: String,
        /// Width of the window outlines drawn in this mode.
        #[default = 1.0]
        pub outline_width: f64,
        /// Colour of window outlines.
        #[default(Color::rgb(0x39, 0xff, 0x14))]
        pub outline_color: Color,
        /// Text colour.
        #[default(Color::rgb(0xc8, 0xff, 0xc8))]
        pub text_color: Color,
        /// Background colour.
        #[default(Color::rgb(0, 0, 0))]
        pub background: Color,
        /// Blink the text cursor.
        #[default = true]
        pub cursor_blink: bool,
    }
}

// ───────────────────────────── options channel / files / session ─────────────────────────────

section! {
    pub struct SettingsMenu {
        /// Items on each Options page (up to six look best). Item ids: `display`, `keyboard`, `avatar`, `power`, `remote`, `keys`, `audio`, `theme`, `icons`, `sounds`, `input`, `gamepad`, `hotkeys`, `cursor`, `store`, `files`, `telemetry`, `modes`, `system`.
        #[default(vec![
            svec(&["display", "audio", "keyboard", "input", "theme", "icons"]),
            svec(&["avatar", "power", "remote", "keys", "gamepad", "hotkeys"]),
            svec(&["cursor", "store", "files", "telemetry", "system"]),
        ])]
        pub pages: Vec<Vec<String>>,
        /// Paging past the last page wraps around.
        #[default = true]
        pub wrap_pages: bool,
        /// Show "page 1/3" style numbering.
        #[default = true]
        pub show_page_numbers: bool,
    }
}

choice! {
    pub enum SortBy {
        #[default]
        Name,
        Size,
        Modified,
        Type,
    }
}

choice! {
    pub enum FileView {
        #[default]
        Grid,
        List,
    }
}

choice! {
    pub enum ExtractTarget {
        /// Into a folder next to the archive.
        #[default]
        Beside,
        /// Ask every time.
        Ask,
    }
}

section! {
    pub struct Files {
        /// Show dot-files.
        pub show_hidden: bool,
        /// Sort key.
        pub sort_by: SortBy,
        /// Reverse the sort order.
        pub sort_descending: bool,
        /// List folders before files.
        #[default = true]
        pub directories_first: bool,
        /// Layout of the file view.
        pub view: FileView,
        /// Ask before deleting.
        #[default = true]
        pub confirm_delete: bool,
        /// Move deleted files to the trash instead of unlinking.
        #[default = true]
        pub use_trash: bool,
        /// Mount removable drives when they are plugged in.
        #[default = true]
        pub mount_removable: bool,
        /// Folder opened first.
        #[default = "~"]
        pub start_dir: String,
        /// Sidebar bookmarks.
        #[default(svec(&["~", "~/Downloads", "~/Documents", "~/Music", "~/Pictures", "~/Videos"]))]
        pub bookmarks: Vec<String>,
        /// MIME glob (`video/*`) → command line; `%f` is replaced by the file path. Unlisted types use the desktop default.
        pub open_with: BTreeMap<String, Vec<String>>,
        /// Where archives are extracted.
        pub extract_to: ExtractTarget,
    }
}

choice! {
    pub enum Restart {
        #[default]
        Never,
        OnFailure,
        Always,
    }
}

section! {
    /// A program started with the session.
    pub struct Autostart {
        /// Display name.
        pub name: String,
        /// Command line.
        pub cmd: Vec<String>,
        /// Delay after session start in milliseconds.
        pub delay_ms: u32,
        /// Restart policy.
        pub restart: Restart,
    }
}

section! {
    pub struct Idle {
        /// Dim outputs after this many idle seconds; 0 disables.
        pub dim_after_s: u32,
        /// Blank outputs after this many idle seconds; 0 disables.
        #[default = 600]
        pub blank_after_s: u32,
        /// Suspend after this many idle seconds; 0 disables.
        pub suspend_after_s: u32,
    }
}

choice! {
    pub enum XwaylandMode {
        /// Start `xwayland-satellite` when it is installed.
        #[default]
        Auto,
        /// Never run X11 applications.
        Off,
    }
}

section! {
    pub struct Session {
        /// X11 application support through xwayland-satellite (sets `DISPLAY` for programs the compositor starts).
        pub xwayland: XwaylandMode,
        /// Command that provides Xwayland; the display (`:N`) is appended.
        #[default(svec(&["xwayland-satellite"]))]
        pub xwayland_command: Vec<String>,
        /// Terminal command used by `process.spawn {"terminal": true}`.
        #[default(svec(&["foot"]))]
        pub terminal: Vec<String>,
        /// Programs started with the session (by the compositor). The default starts the sound service and the password prompt for administrator actions (polkit agent).
        #[default(vec![
            Autostart { name: "sound".into(), cmd: svec(&["neontv-sound"]), delay_ms: 0, restart: Restart::OnFailure },
            Autostart { name: "polkit".into(), cmd: svec(&["neontv-polkit"]), delay_ms: 0, restart: Restart::OnFailure },
        ])]
        pub autostart: Vec<Autostart>,
        /// Environment variables exported to everything the session starts.
        pub env: BTreeMap<String, String>,
        /// Idle behaviour.
        pub idle: Idle,
    }
}

impl Config {
    /// The built-in defaults as a JSON tree (cached).
    pub fn default_value() -> &'static Value {
        static DEFAULTS: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
        DEFAULTS.get_or_init(|| serde_json::to_value(Config::default()).expect("defaults serialize"))
    }
}
