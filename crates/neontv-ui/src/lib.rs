//! Shared pieces of NeonTV's Slint channel apps (Homebrew Store, Options,
//! Storage).
//!
//! * `ui/neon.slint`: themed components (`Palette`, `NeonButton`, `Chip`,
//!   `Bar`, `Toggle`, `Stepper`, `Field`, `Swatch`, `TileButton`). Apps import
//!   it with a relative path and re-export `Palette`.
//! * [`UiTheme`] and [`apply_palette!`]: the active theme pack's colours and
//!   fonts, applied to an app's `Palette` global.
//! * [`connect`], [`install`], [`with_app`]: a [`Bridge`] to neontvd whose
//!   events are handled on the Slint event loop by the app's [`App`] value.
//! * [`Calls`]: requests in flight, keyed by id.

use neontv_assets::pack::{self, Kind};
use neontv_assets::theme::{Palette, Theme};
use neontv_config::Config;
use neontv_ipc::proto::{Id, RpcError};
use neontv_ipc::{Bridge, BridgeEvent};
use serde::Deserialize;
use serde_json::{Value, json};
use slint::{Color, SharedString};
use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

/// The theme as the apps use it.
#[derive(Clone, Debug, PartialEq)]
pub struct UiTheme {
    pub background: Color,
    pub surface: Color,
    pub surface_alt: Color,
    pub text: Color,
    pub text_dim: Color,
    pub accent: Color,
    pub accent_alt: Color,
    pub frame: Color,
    pub glow: Color,
    pub button: Color,
    pub success: Color,
    pub warning: Color,
    pub urgent: Color,
    pub progress: Color,
    pub progress_track: Color,
    pub selection: Color,
    pub font: SharedString,
    pub title_font: SharedString,
    pub mono_font: SharedString,
}

pub fn color(c: neontv_config::types::Color) -> Color {
    Color::from_argb_u8(c.a, c.r, c.g, c.b)
}

/// First family of a comma-separated list.
pub fn first_family(list: &str, fallback: &str) -> SharedString {
    list.split(',').map(str::trim).find(|f| !f.is_empty()).unwrap_or(fallback).into()
}

impl UiTheme {
    /// The active theme pack (or the built-in one) with `theme.overrides`.
    pub fn from_config(cfg: &Config) -> Self {
        let dirs = pack::theme_dirs();
        let theme = pack::find(Kind::Theme, &cfg.theme.pack, &dirs)
            .and_then(|d| Theme::load(&d).ok())
            .or_else(|| pack::find(Kind::Theme, neontv_assets::DEFAULT_PACK, &dirs).and_then(|d| Theme::load(&d).ok()));
        let manifest = theme.map(|t| t.manifest).unwrap_or_default();
        let pal = Palette::resolve(&manifest, &cfg.theme.overrides);
        let c = |t: &str| color(pal.get(t));
        Self {
            background: c("background"),
            surface: c("surface"),
            surface_alt: c("surface_alt"),
            text: c("text"),
            text_dim: c("text_dim"),
            accent: c("accent"),
            accent_alt: c("accent_alt"),
            frame: c("tile_frame"),
            glow: color(pal.color(&manifest.frame.glow)),
            button: c("button"),
            success: c("success"),
            warning: c("warning"),
            urgent: c("urgent"),
            progress: c("progress"),
            progress_track: c("progress_track"),
            selection: c("selection"),
            font: first_family(&manifest.fonts.ui, "Inter"),
            title_font: first_family(&manifest.fonts.title, "Inter"),
            mono_font: first_family(&manifest.fonts.mono, "DejaVu Sans Mono"),
        }
    }
}

/// Apply a [`UiTheme`] to an app's `Palette` global:
/// `apply_palette!(ui, ui::Palette, theme)`.
#[macro_export]
macro_rules! apply_palette {
    ($ui:expr, $global:ty, $theme:expr) => {{
        let p = $ui.global::<$global>();
        let t: &$crate::UiTheme = &$theme;
        p.set_background(t.background);
        p.set_surface(t.surface);
        p.set_surface_alt(t.surface_alt);
        p.set_text(t.text);
        p.set_text_dim(t.text_dim);
        p.set_accent(t.accent);
        p.set_accent_alt(t.accent_alt);
        p.set_frame(t.frame);
        p.set_glow(t.glow);
        p.set_button(t.button);
        p.set_success(t.success);
        p.set_warning(t.warning);
        p.set_urgent(t.urgent);
        p.set_progress(t.progress);
        p.set_progress_track(t.progress_track);
        p.set_selection(t.selection);
        p.set_font(t.font.clone());
        p.set_title_font(t.title_font.clone());
        p.set_mono_font(t.mono_font.clone());
    }};
}

/// An app's state, driven by bus events on the Slint event loop.
pub trait App: 'static {
    fn on_bridge(&mut self, ev: BridgeEvent);
}

thread_local! {
    static APP: RefCell<Option<Box<dyn Any>>> = const { RefCell::new(None) };
}

/// Make `app` the state that [`with_app`] and bus events reach.
pub fn install<A: App>(app: A) {
    APP.with(|a| *a.borrow_mut() = Some(Box::new(app)));
}

/// Run `f` on the installed app (on the UI thread). Returns `None` when no
/// app of that type is installed, or when called re-entrantly.
pub fn with_app<A: App, R>(f: impl FnOnce(&mut A) -> R) -> Option<R> {
    APP.with(|a| {
        let mut guard = a.try_borrow_mut().ok()?;
        let app = guard.as_mut()?.downcast_mut::<A>()?;
        Some(f(app))
    })
}

/// Remove and return the installed app.
pub fn take_app<A: App>() -> Option<A> {
    APP.with(|a| a.borrow_mut().take()).and_then(|b| b.downcast::<A>().ok()).map(|b| *b)
}

/// Connect to neontvd; events go to the installed `A` on the event loop.
pub fn connect<A: App>(socket: Option<PathBuf>) -> Bridge {
    let path = socket.unwrap_or_else(neontv_ipc::default_socket_path);
    Bridge::spawn(path, Duration::from_secs(1), |ev| {
        let _ = slint::invoke_from_event_loop(move || {
            with_app::<A, _>(|a| a.on_bridge(ev));
        });
    })
}

/// Log to stderr with `NEONTV_LOG` (default `info`).
pub fn init_logging() {
    let filter = std::env::var("NEONTV_LOG").unwrap_or_else(|_| "info".into());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_new(filter).unwrap_or_else(|_| "info".into()))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .try_init();
}

/// Named parameters, `null` meaning all defaults.
pub fn params<T: for<'de> Deserialize<'de> + Default>(v: &Value) -> Result<T, RpcError> {
    if v.is_null() { Ok(T::default()) } else { serde_json::from_value(v.clone()).map_err(RpcError::invalid_params) }
}

/// Requests in flight, each tagged with what to do with its answer.
#[derive(Debug)]
pub struct Calls<P> {
    bridge: Bridge,
    pending: HashMap<Id, P>,
}

impl<P> Calls<P> {
    pub fn new(bridge: Bridge) -> Self {
        Self { bridge, pending: HashMap::new() }
    }

    pub fn bridge(&self) -> &Bridge {
        &self.bridge
    }

    /// Send a request; its response comes back through [`Calls::take`].
    pub fn call(&mut self, method: &str, params: Value, tag: P) -> Result<(), String> {
        let id = self.bridge.call(method, params).map_err(|e| format!("{method}: {e}"))?;
        self.pending.insert(id, tag);
        Ok(())
    }

    /// The tag of a response, if it is ours.
    pub fn take(&mut self, id: Option<&Id>) -> Option<P> {
        self.pending.remove(id?)
    }

    pub fn any(&self, f: impl Fn(&P) -> bool) -> bool {
        self.pending.values().any(f)
    }

    /// Forget everything in flight (after a disconnect).
    pub fn clear(&mut self) {
        self.pending.clear();
    }

    pub fn respond(&self, id: Id, result: Result<Value, RpcError>) {
        let _ = self.bridge.respond(id, result);
    }

    /// Publish an event (fire and forget).
    pub fn emit(&self, topic: &str, data: Value) {
        let _ = self.bridge.notify("events.emit", json!({"topic": topic, "data": data}));
    }

    /// Hello, provider registration and subscriptions after (re)connecting.
    pub fn introduce(&mut self, client: &str, namespace: Option<&str>, topics: &[&str], ignore: impl Fn(String) -> P) {
        let _ = self.call("neontv.hello", json!({"client": client}), ignore("neontv.hello".into()));
        if let Some(ns) = namespace {
            let _ = self.call("provider.register", json!({"namespace": ns}), ignore("provider.register".into()));
        }
        if !topics.is_empty() {
            let _ = self.call("events.subscribe", json!({"topics": topics}), ignore("events.subscribe".into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_from_defaults_and_overrides() {
        let mut cfg = Config::default();
        let t = UiTheme::from_config(&cfg);
        assert_eq!(t.accent, Color::from_rgb_u8(0xff, 0x2b, 0xd6));
        cfg.theme.overrides.insert("accent".into(), "#00ff00".parse().unwrap());
        cfg.theme.pack = "no-such-pack".into();
        let t = UiTheme::from_config(&cfg);
        assert_eq!(t.accent, Color::from_rgb_u8(0, 255, 0));
        assert_eq!(first_family(" , Exo 2, Inter", "x"), "Exo 2");
        assert_eq!(first_family("", "x"), "x");
    }

    struct Dummy(u32);
    impl App for Dummy {
        fn on_bridge(&mut self, _: BridgeEvent) {
            self.0 += 1;
        }
    }

    #[test]
    fn app_registry() {
        install(Dummy(1));
        assert_eq!(with_app::<Dummy, _>(|d| d.0), Some(1));
        // Re-entrant use is refused instead of panicking.
        assert_eq!(with_app::<Dummy, _>(|_| with_app::<Dummy, _>(|d| d.0)), Some(None));
        assert_eq!(take_app::<Dummy>().map(|d| d.0), Some(1));
        assert!(with_app::<Dummy, _>(|d| d.0).is_none());
    }
}
