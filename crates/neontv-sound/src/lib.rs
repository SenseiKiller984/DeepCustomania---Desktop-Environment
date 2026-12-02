//! `neontv-sound`: NeonTV's sound service.
//!
//! It joins the bus like the compositor does, provides the `sound`
//! namespace, and
//!
//! * plays interface cues for shell events (hover, open, back, page flip,
//!   mode switch, package jobs) from the active sound pack, with a little
//!   random pitch variation;
//! * plays looping background music per scene (`grid`, `store`, `settings`,
//!   `files`), cross-fading between tracks and ducking while an app channel
//!   is open;
//! * feeds the Audio Visualizer: while the compositor holds a lease
//!   (`sound.visualizer`), it captures the system's output and publishes
//!   `sound.spectrum` events.
//!
//! Everything follows configuration changes live. Without an audio device
//! (or with `--silent`) cues are still resolved and reported by
//! `sound.state`, just not heard.

pub mod audio;
pub mod jingle;
pub mod media;
pub mod mixer;
pub mod spectrum;

use audio::Output;
use neontv_assets::sounds::SoundLibrary;
use neontv_config::Config;
use neontv_config::schema::HomeSurface;
use neontv_ipc::proto::{Id, RpcError, code};
use neontv_ipc::{Bridge, BridgeEvent};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Topics that play cues or change the music scene.
pub const TOPICS: &[&str] = &[
    "config.changed",
    "theme.changed",
    "grid.hover",
    "grid.page",
    "channel.opened",
    "channel.closed",
    "channel.preview",
    "channel.grabbed",
    "channel.moved",
    "channel.dropped",
    "mode.changed",
    "pkg.job.finished",
    "boot.checked",
    "boot.done",
];

#[derive(clap::Parser, Debug, Default)]
#[command(name = "neontv-sound", version, about = "NeonTV sound effects, music and visualizer feed")]
pub struct Args {
    /// neontvd socket (default: $NEONTV_SOCKET or the runtime directory).
    #[arg(long, value_name = "PATH")]
    pub socket: Option<PathBuf>,
    /// Never open an audio device: cues are resolved and reported but not heard.
    #[arg(long, env = "NEONTV_SOUND_SILENT")]
    pub silent: bool,
}

/// The cue an event plays, if any.
pub fn cue_for(topic: &str, data: &Value) -> Option<&'static str> {
    match topic {
        "grid.hover" => Some("tile_hover"),
        "grid.page" => Some("page_flip"),
        "channel.opened" => Some("tile_select"),
        "channel.grabbed" => Some("tile_grab"),
        "channel.moved" | "channel.dropped" => Some("tile_drop"),
        "channel.closed" => Some("back"),
        "mode.changed" => Some("mode_switch"),
        "boot.checked" => Some(if data["ok"] == true { "boot_ok" } else { "boot_problem" }),
        "boot.done" => Some("boot_continue"),
        "pkg.job.finished" => {
            let o = &data["outcome"];
            if o["cancelled"].as_bool() == Some(true) {
                None
            } else if o["success"].as_bool() == Some(true) {
                Some("install_done")
            } else {
                Some("error")
            }
        }
        _ => None,
    }
}

/// The music scene of a channel kind; `None` for app channels (which duck
/// the music instead).
pub fn scene_for_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "store" => Some("store"),
        "settings" => Some("settings"),
        "files" => Some("files"),
        "monitor" | "visualizer" => Some("grid"),
        _ => None,
    }
}

#[derive(Debug)]
enum Pending {
    Config,
    Ignore(String),
}

/// A music player fading out after its track was replaced.
struct Outgoing {
    player: rodio::Player,
    from: f32,
    start: Instant,
}

struct Music {
    player: Option<rodio::Player>,
    track: Option<PathBuf>,
    volume: f32,
    from: f32,
    target: f32,
    start: Instant,
    paused: bool,
    outgoing: Vec<Outgoing>,
    error: Option<String>,
}

impl Default for Music {
    fn default() -> Self {
        Self {
            player: None,
            track: None,
            volume: 0.0,
            from: 0.0,
            target: 0.0,
            start: Instant::now(),
            paused: false,
            outgoing: Vec::new(),
            error: None,
        }
    }
}

pub struct Service {
    bridge: Bridge,
    pending: HashMap<Id, Pending>,
    config_dirty: bool,
    cfg: Option<Config>,
    lib: SoundLibrary,
    out: Output,
    output_device: Option<String>,
    silent: bool,
    started: Instant,
    rng: u64,
    last_cue: HashMap<String, Instant>,
    last: Value,
    played: u64,
    greeted: bool,
    /// Scene of the open channel (`None` on the grid).
    channel_scene: Option<String>,
    ducked: bool,
    /// The jingle playing (its player, when it ends, and for which channel).
    jingle: Option<(Option<rodio::Player>, Instant, String)>,
    music: Music,
    vis_until: Option<Instant>,
    capture: Option<spectrum::Capture>,
    capture_error: Option<String>,
    capture_retry: Instant,
    last_spectrum: Instant,
    /// NeonMixer: pactl, its last state, and when that was read.
    pactl: mixer::Pactl,
    mix: Result<mixer::Snapshot, String>,
    mix_at: Instant,
    /// Media keys: MPRIS players.
    media: media::Media,
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service").field("out", &self.out).field("played", &self.played).finish_non_exhaustive()
    }
}

/// Cues of one kind closer together than this are dropped (hover storms).
const CUE_GAP: Duration = Duration::from_millis(45);
/// How long a `sound.visualizer` lease lasts without renewal.
const VISUALIZER_LEASE: Duration = Duration::from_secs(5);

pub fn main_with_args(args: Args) -> anyhow::Result<()> {
    let filter = std::env::var("NEONTV_LOG").unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_new(filter).unwrap_or_else(|_| "info".into()))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    let path = args.socket.clone().unwrap_or_else(neontv_ipc::default_socket_path);
    let (tx, rx) = mpsc::channel();
    let bridge = Bridge::spawn(path, Duration::from_secs(1), move |ev| {
        let _ = tx.send(ev);
    });
    let mut svc = Service::new(bridge, args.silent);
    svc.run(&rx);
    Ok(())
}

impl Service {
    pub fn new(bridge: Bridge, silent: bool) -> Self {
        let seed =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        Self {
            bridge,
            pending: HashMap::new(),
            config_dirty: false,
            cfg: None,
            lib: SoundLibrary::default(),
            out: Output::silent(if silent { "--silent" } else { "not opened yet" }),
            output_device: None,
            silent,
            started: Instant::now(),
            rng: seed | 1,
            last_cue: HashMap::new(),
            last: Value::Null,
            played: 0,
            greeted: false,
            channel_scene: None,
            ducked: false,
            jingle: None,
            music: Music::default(),
            vis_until: None,
            capture: None,
            capture_error: None,
            capture_retry: Instant::now(),
            last_spectrum: Instant::now(),
            pactl: mixer::Pactl::new(),
            mix: Err("not read yet".into()),
            mix_at: Instant::now(),
            media: media::Media::default(),
        }
    }

    pub fn run(&mut self, rx: &mpsc::Receiver<BridgeEvent>) {
        loop {
            let busy =
                !self.music.outgoing.is_empty() || self.music.volume != self.music.target || self.capture.is_some();
            let timeout = if busy { Duration::from_millis(20) } else { Duration::from_millis(250) };
            match rx.recv_timeout(timeout) {
                Ok(ev) => self.handle(ev),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            self.tick();
        }
    }

    fn call(&mut self, method: &str, params: Value, pending: Pending) {
        if let Ok(id) = self.bridge.call(method, params) {
            self.pending.insert(id, pending);
        }
    }

    fn handle(&mut self, ev: BridgeEvent) {
        match ev {
            BridgeEvent::Connected => {
                tracing::info!("connected to neontvd");
                self.call("neontv.hello", json!({"client": "neontv-sound"}), Pending::Ignore("neontv.hello".into()));
                for ns in ["sound", "mixer", "media"] {
                    self.call(
                        "provider.register",
                        json!({"namespace": ns}),
                        Pending::Ignore("provider.register".into()),
                    );
                }
                self.call("events.subscribe", json!({"topics": TOPICS}), Pending::Ignore("events.subscribe".into()));
                self.call("config.get", json!({}), Pending::Config);
            }
            BridgeEvent::Disconnected(reason) => tracing::info!("neontvd not reachable ({reason})"),
            BridgeEvent::Response(r) => {
                let pending = r.id.as_ref().and_then(|id| self.pending.remove(id));
                match (pending, r.into_result()) {
                    (Some(Pending::Config), Ok(v)) => {
                        match serde_json::from_value::<Config>(v) {
                            Ok(cfg) => self.apply_config(cfg),
                            Err(e) => tracing::warn!("configuration did not parse: {e}"),
                        }
                        if std::mem::take(&mut self.config_dirty) {
                            self.call("config.get", json!({}), Pending::Config);
                        }
                    }
                    (Some(Pending::Ignore(what)), Err(e)) => tracing::warn!("{what}: {e}"),
                    (Some(Pending::Config), Err(e)) => tracing::warn!("config.get: {e}"),
                    _ => {}
                }
            }
            BridgeEvent::Event(ev) => self.on_event(&ev.topic, &ev.data),
            BridgeEvent::Call(req) => {
                let result = self.call_local(&req.method, req.params());
                if let Some(id) = req.id {
                    let _ = self.bridge.respond(id, result);
                }
            }
        }
    }

    fn apply_config(&mut self, cfg: Config) {
        if !self.silent && self.output_device.as_deref() != Some(cfg.audio.output_device.as_str()) {
            // A new device: music restarts on it.
            self.music = Music::default();
            self.out = Output::open(&cfg.audio.output_device);
            self.output_device = Some(cfg.audio.output_device.clone());
        }
        self.lib = SoundLibrary::new(&cfg);
        if self.cfg.as_ref().is_none_or(|old| old.audio.visualizer != cfg.audio.visualizer) {
            // New capture settings: restart (or retry) right away.
            self.capture = None;
            self.capture_error = None;
            self.capture_retry = Instant::now();
        }
        let first = self.cfg.is_none();
        self.cfg = Some(cfg);
        if first && !self.greeted {
            self.greeted = true;
            let _ = self.play_cue("startup", None, None, false);
        }
    }

    fn on_event(&mut self, topic: &str, data: &Value) {
        match topic {
            "config.changed" => {
                if self.pending.values().any(|p| matches!(p, Pending::Config)) {
                    self.config_dirty = true;
                } else {
                    self.call("config.get", json!({}), Pending::Config);
                }
                return;
            }
            // The active pack was re-installed: pick up its new files.
            "theme.changed" => {
                if data["reinstalled"] == true
                    && let Some(cfg) = &self.cfg
                {
                    self.lib = SoundLibrary::new(cfg);
                }
                return;
            }
            "channel.preview" => {
                let channel = data["channel"].as_str().unwrap_or_default().to_owned();
                let file = data["jingle"].as_str().unwrap_or_default().to_owned();
                let _ = self.play_jingle(&channel, &file);
                return;
            }
            "channel.opened" => {
                self.stop_jingle();
                let kind = data["kind"].as_str().unwrap_or("app");
                match scene_for_kind(kind) {
                    Some(scene) => {
                        self.channel_scene = Some(scene.to_owned());
                        self.ducked = false;
                    }
                    None => self.ducked = self.cfg.as_ref().is_some_and(|c| c.audio.bgm.duck_in_channels),
                }
            }
            "channel.closed" => {
                self.stop_jingle();
                self.channel_scene = None;
                self.ducked = false;
            }
            _ => {}
        }
        if let Some(cue) = cue_for(topic, data) {
            let _ = self.play_cue(cue, None, None, true);
        }
    }

    /// Play a channel's jingle: its file (theme-relative or absolute), or
    /// the tune generated from its id. The music dips underneath.
    pub fn play_jingle(&mut self, channel: &str, file: &str) -> Value {
        let Some(cfg) = self.cfg.clone() else { return json!({"played": false, "reason": "no configuration yet"}) };
        if !cfg.audio.sfx.enabled || !cfg.audio.sfx.jingles {
            return json!({"played": false, "reason": "jingles are off"});
        }
        self.stop_jingle();
        let volume = cfg.audio.sfx.volume.clamp(0.0, 1.0) as f32;
        let (player, secs, generated, notes) = if file.is_empty() {
            let m = jingle::melody(channel);
            let secs = m.seconds();
            let notes = m.notes.len();
            (self.out.samples(jingle::render(&m), jingle::RATE, volume), secs, true, notes)
        } else {
            let Some(path) = self.lib.pack_file(file) else {
                tracing::warn!("jingle for {channel}: no file {file:?}");
                return json!({"played": false, "reason": format!("no file {file:?}")});
            };
            match self.out.one_shot(&path, volume) {
                Ok((p, secs)) => (p, secs, false, 0),
                Err(e) => {
                    tracing::warn!("jingle for {channel}: {e}");
                    return json!({"played": false, "reason": e});
                }
            }
        };
        self.jingle = Some((player, Instant::now() + Duration::from_secs_f64(secs), channel.to_owned()));
        self.played += 1;
        self.last = json!({"jingle": channel, "generated": generated});
        json!({"played": true, "channel": channel, "generated": generated, "seconds": secs, "notes": notes, "audible": self.out.is_audible()})
    }

    fn stop_jingle(&mut self) {
        if let Some((Some(p), _, _)) = self.jingle.take() {
            p.stop();
        }
    }

    /// The jingle is still playing.
    fn jingle_playing(&self) -> bool {
        self.jingle.as_ref().is_some_and(|(_, until, _)| Instant::now() < *until)
    }

    fn random(&mut self) -> f64 {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Play a cue. Returns what happened (for `sound.play`).
    pub fn play_cue(&mut self, cue: &str, volume: Option<f64>, pitch: Option<f64>, from_event: bool) -> Value {
        let Some(cfg) = &self.cfg else { return json!({"played": false, "reason": "no configuration yet"}) };
        let sfx = cfg.audio.sfx.clone();
        if !sfx.enabled {
            return json!({"played": false, "cue": cue, "reason": "audio.sfx.enabled is off"});
        }
        let Some(path) = self.lib.cue(cue) else {
            return json!({"played": false, "cue": cue, "reason": "no sound for this cue"});
        };
        let now = Instant::now();
        if from_event && self.last_cue.get(cue).is_some_and(|t| now.duration_since(*t) < CUE_GAP) {
            return json!({"played": false, "cue": cue, "reason": "throttled"});
        }
        self.last_cue.insert(cue.to_owned(), now);
        let pv = sfx.pitch_variation.clamp(0.0, 0.5);
        let speed = pitch.unwrap_or_else(|| 1.0 + (self.random() * 2.0 - 1.0) * pv).clamp(0.25, 4.0);
        let vol = (volume.unwrap_or(1.0) * sfx.volume).clamp(0.0, 2.0);
        self.play_file(Some(cue), path, vol, speed)
    }

    fn play_file(&mut self, cue: Option<&str>, path: PathBuf, volume: f64, speed: f64) -> Value {
        match self.out.play(&path, volume as f32, speed as f32) {
            Ok(()) => {
                self.played += 1;
                self.last = json!({
                    "cue": cue, "file": path, "volume": volume, "speed": speed,
                    "audible": self.out.is_audible(), "at_ms": self.started.elapsed().as_millis() as u64,
                });
                tracing::debug!("played {:?} ({})", cue, path.display());
                json!({"played": true, "cue": cue, "file": path, "audible": self.out.is_audible()})
            }
            Err(e) => {
                tracing::warn!("cannot play {e}");
                json!({"played": false, "cue": cue, "file": path, "reason": e})
            }
        }
    }

    fn scene(&self) -> String {
        if let Some(s) = &self.channel_scene {
            return s.clone();
        }
        match self.cfg.as_ref().map(|c| c.shell.home) {
            Some(HomeSurface::Store) => "store".into(),
            _ => "grid".into(),
        }
    }

    fn tick(&mut self) {
        self.tick_music();
        self.tick_visualizer();
        self.tick_mixer();
    }

    fn emit(&self, topic: &str, data: Value) {
        let _ = self.bridge.notify("events.emit", json!({"topic": topic, "data": data}));
    }

    /// Re-read the mixer after a change (anyone's), at most every 150 ms.
    fn tick_mixer(&mut self) {
        self.pactl.watch();
        if self.mix_at.elapsed() < Duration::from_millis(150) || !self.pactl.changed.swap(false, Ordering::Relaxed) {
            return;
        }
        let before = self.mix.as_ref().ok().map(mixer::Snapshot::summary);
        self.refresh_mixer();
        let after = self.mix.as_ref().ok().map(mixer::Snapshot::summary);
        if after.is_some() && before != after {
            self.emit("mixer.changed", after.unwrap_or_default());
        }
    }

    fn refresh_mixer(&mut self) {
        self.mix = self.pactl.snapshot();
        self.mix_at = Instant::now();
    }

    fn mixer_state(&self) -> Value {
        match &self.mix {
            Ok(s) => {
                let mut v = json!(s);
                v["available"] = json!(true);
                v["summary"] = s.summary();
                v
            }
            Err(e) => {
                json!({"available": false, "error": e, "outputs": [], "inputs": [], "streams": [], "recordings": []})
            }
        }
    }

    /// `mixer.*`.
    fn mixer_call(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        use mixer::Target;
        let bad = |e: String| RpcError::new(code::INTERNAL_ERROR, e);
        self.refresh_mixer();
        let snap = self.mix.clone().map_err(bad)?;
        let osd = params["osd"].as_bool().unwrap_or(false);
        let target_name = |default: &str| params["target"].as_str().unwrap_or(default).to_owned();
        match method {
            "mixer.state" => return Ok(self.mixer_state()),
            "mixer.default" => {
                let id = params["id"].as_str().ok_or_else(|| RpcError::invalid_params("`id` is required"))?;
                let output = match params["kind"].as_str().unwrap_or("output") {
                    "output" => true,
                    "input" => false,
                    k => return Err(RpcError::invalid_params(format!("kind is output or input, not {k:?}"))),
                };
                let known = if output { &snap.outputs } else { &snap.inputs };
                if !known.iter().any(|d| d.id == id) {
                    return Err(RpcError::new(code::NOT_FOUND, format!("no such device {id:?}")));
                }
                self.pactl.set_default(output, id).map_err(bad)?;
            }
            "mixer.volume" => {
                let t = Target::parse(&target_name("output"), &snap).map_err(RpcError::invalid_params)?;
                let (now, muted) = t.current(&snap).ok_or_else(|| RpcError::new(code::NOT_FOUND, "no such target"))?;
                let step = self.cfg.as_ref().map_or(0.05, |c| c.audio.volume_step);
                let delta = match &params["delta"] {
                    Value::String(s) if s == "step" => Some(step),
                    Value::String(s) if s == "-step" => Some(-step),
                    v => v.as_f64(),
                };
                let value = match (params["value"].as_f64(), delta) {
                    (Some(v), _) => v,
                    (None, Some(d)) => now + d,
                    (None, None) => return Err(RpcError::invalid_params("give `value` (0–1.5) or `delta`")),
                };
                self.pactl.set_volume(&t, value).map_err(bad)?;
                // Turning it up unmutes.
                if muted && delta.is_some_and(|d| d > 0.0) {
                    self.pactl.set_mute(&t, Some(false)).map_err(bad)?;
                }
                self.after_mix_change(&t, osd);
            }
            "mixer.mute" | "mixer.mic_mute" => {
                let default = if method == "mixer.mic_mute" { "input" } else { "output" };
                let t = Target::parse(&target_name(default), &snap).map_err(RpcError::invalid_params)?;
                self.pactl.set_mute(&t, params["muted"].as_bool()).map_err(bad)?;
                self.after_mix_change(&t, osd);
            }
            "mixer.move" => {
                let stream =
                    params["stream"].as_u64().ok_or_else(|| RpcError::invalid_params("`stream` is required"))?;
                let output =
                    params["output"].as_str().ok_or_else(|| RpcError::invalid_params("`output` is required"))?;
                if !snap.streams.iter().any(|s| s.index == stream) {
                    return Err(RpcError::new(code::NOT_FOUND, format!("no stream {stream}")));
                }
                if !snap.outputs.iter().any(|d| d.id == output) {
                    return Err(RpcError::new(code::NOT_FOUND, format!("no output {output:?}")));
                }
                self.pactl.move_stream(stream, output).map_err(bad)?;
            }
            _ => return Err(RpcError::method_not_found(method)),
        }
        self.refresh_mixer();
        self.pactl.changed.store(false, Ordering::Relaxed);
        if let Ok(s) = &self.mix {
            self.emit("mixer.changed", s.summary());
        }
        Ok(self.mixer_state())
    }

    /// After a volume or mute change: the on-screen display, if asked for.
    fn after_mix_change(&mut self, t: &mixer::Target, osd: bool) {
        self.refresh_mixer();
        let Ok(snap) = &self.mix else { return };
        if !osd || !self.cfg.as_ref().is_none_or(|c| c.audio.osd) {
            return;
        }
        let Some((value, muted)) = t.current(snap) else { return };
        let (kind, label) = match t {
            mixer::Target::Output(n) => ("volume", snap.outputs.iter().find(|d| &d.id == n).map(|d| d.label.clone())),
            mixer::Target::Input(n) => ("mic", snap.inputs.iter().find(|d| &d.id == n).map(|d| d.label.clone())),
            mixer::Target::Stream(i) => ("app", snap.streams.iter().find(|s| s.index == *i).map(|s| s.app.clone())),
            mixer::Target::Recording(i) => {
                ("app", snap.recordings.iter().find(|s| s.index == *i).map(|s| s.app.clone()))
            }
        };
        self.emit("mixer.osd", json!({"kind": kind, "label": label, "value": value, "muted": muted}));
    }

    /// `media.*`: MPRIS players.
    fn media_call(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        let action = match method {
            "media.state" => return Ok(self.media.state()),
            "media.play_pause" => "PlayPause",
            "media.play" => "Play",
            "media.pause" => "Pause",
            "media.next" => "Next",
            "media.previous" => "Previous",
            "media.stop" => "Stop",
            _ => return Err(RpcError::method_not_found(method)),
        };
        let player =
            self.media.command(action, params["player"].as_str()).map_err(|e| RpcError::new(code::NOT_FOUND, e))?;
        self.emit(
            "media.command",
            json!({"action": action, "player": player.name, "title": player.title, "artist": player.artist}),
        );
        Ok(json!({"player": player, "action": action}))
    }

    fn tick_music(&mut self) {
        let Some(cfg) = &self.cfg else { return };
        let bgm = cfg.audio.bgm.clone();
        let fade = Duration::from_millis(u64::from(bgm.fade_ms.max(1)));
        let now = Instant::now();
        let want = if bgm.enabled { self.lib.track(&self.scene()) } else { None };
        let under_jingle = self.jingle_playing();
        let m = &mut self.music;
        if want != m.track {
            if let Some(p) = m.player.take() {
                m.outgoing.push(Outgoing { player: p, from: m.volume, start: now });
            }
            m.track = want.clone();
            m.volume = 0.0;
            m.from = 0.0;
            m.start = now;
            m.paused = false;
            m.error = None;
            if let Some(path) = &want {
                match self.out.music(path) {
                    Ok(p) => m.player = p,
                    Err(e) => {
                        tracing::warn!("music: {e}");
                        m.error = Some(e);
                    }
                }
            }
        }
        let mut target = if self.ducked || !bgm.enabled { 0.0 } else { bgm.volume.clamp(0.0, 1.0) as f32 };
        // Under a jingle the music dips.
        if under_jingle {
            target *= 0.2;
        }
        if (target - m.target).abs() > f32::EPSILON {
            m.from = m.volume;
            m.target = target;
            m.start = now;
        }
        let t = (now.duration_since(m.start).as_secs_f32() / fade.as_secs_f32()).min(1.0);
        m.volume = m.from + (m.target - m.from) * t;
        if let Some(p) = &m.player {
            p.set_volume(m.volume);
            // Silent and staying silent: stop decoding until unducked.
            if m.volume <= 0.0 && m.target <= 0.0 && !m.paused {
                p.pause();
                m.paused = true;
            } else if m.target > 0.0 && m.paused {
                p.play();
                m.paused = false;
            }
        }
        m.outgoing.retain(|o| {
            let t = (now.duration_since(o.start).as_secs_f32() / fade.as_secs_f32()).min(1.0);
            o.player.set_volume(o.from * (1.0 - t));
            if t >= 1.0 {
                o.player.stop();
            }
            t < 1.0
        });
    }

    fn tick_visualizer(&mut self) {
        let Some(cfg) = &self.cfg else { return };
        let v = cfg.audio.visualizer.clone();
        let now = Instant::now();
        let leased = self.vis_until.is_some_and(|t| now < t);
        if !(v.enabled && leased) {
            self.capture = None;
            return;
        }
        if self.capture.as_mut().is_some_and(|c| !c.running()) {
            self.capture = None;
            self.capture_error = Some(format!("{:?} exited", v.command.first().cloned().unwrap_or_default()));
            self.capture_retry = now + Duration::from_secs(10);
        }
        if self.capture.is_none() && now >= self.capture_retry {
            match spectrum::Capture::start(&v.command, v.rate, v.bands as usize) {
                Ok(c) => {
                    tracing::info!("visualizer capture started");
                    self.capture = Some(c);
                    self.capture_error = None;
                }
                Err(e) => {
                    let msg = format!("{:?}: {e}", v.command.first().cloned().unwrap_or_default());
                    tracing::warn!("visualizer capture: {msg}");
                    self.capture_error = Some(msg);
                    self.capture_retry = now + Duration::from_secs(10);
                }
            }
        }
        let interval = Duration::from_secs_f64(1.0 / f64::from(v.fps.clamp(1, 60)));
        if now.duration_since(self.last_spectrum) >= interval
            && let Some(bands) = self.capture.as_ref().and_then(spectrum::Capture::take)
        {
            self.last_spectrum = now;
            let _ = self.bridge.notify("events.emit", json!({"topic": "sound.spectrum", "data": {"bands": bands}}));
        }
    }

    fn state(&self) -> Value {
        let cfg = self.cfg.as_ref();
        json!({
            "output": self.out.status.as_ref().ok(),
            "output_error": self.out.status.as_ref().err(),
            "audible": self.out.is_audible(),
            "devices": if self.silent { Vec::new() } else { audio::device_names() },
            "sfx": {
                "enabled": cfg.is_some_and(|c| c.audio.sfx.enabled),
                "pack": self.lib.pack_name(),
                "played": self.played,
                "last": self.last,
            },
            "jingle": self.jingle.as_ref().filter(|_| self.jingle_playing()).map(|(_, _, ch)| ch.clone()),
            "music": {
                "enabled": cfg.is_some_and(|c| c.audio.bgm.enabled),
                "scene": self.scene(),
                "track": self.music.track,
                "volume": self.music.volume,
                "ducked": self.ducked,
                "error": self.music.error,
            },
            "visualizer": {
                "enabled": cfg.is_some_and(|c| c.audio.visualizer.enabled),
                "active": self.vis_until.is_some_and(|t| Instant::now() < t),
                "capturing": self.capture.is_some(),
                "error": self.capture_error,
            },
        })
    }

    pub fn call_local(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        fn p<T: for<'de> Deserialize<'de> + Default>(v: &Value) -> Result<T, RpcError> {
            if v.is_null() {
                Ok(T::default())
            } else {
                serde_json::from_value(v.clone()).map_err(RpcError::invalid_params)
            }
        }
        match method {
            "sound.state" => Ok(self.state()),
            m if m.starts_with("mixer.") => self.mixer_call(m, params),
            m if m.starts_with("media.") => self.media_call(m, params),
            "sound.cues" => Ok(json!({
                "pack": self.lib.pack_name(),
                "cues": self.lib.cues(),
                "tracks": self.lib.tracks(),
                "available": neontv_assets::sounds::CUES.iter().map(|(c, d)| json!({"cue": c, "when": d})).collect::<Vec<_>>(),
            })),
            "sound.play" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    cue: Option<String>,
                    file: Option<String>,
                    volume: Option<f64>,
                    pitch: Option<f64>,
                }
                let P { cue, file, volume, pitch } = p(params)?;
                match (cue, file) {
                    (Some(c), None) => Ok(self.play_cue(&c, volume, pitch, false)),
                    (None, Some(f)) => {
                        let path = neontv_config::xdg::expand(&f);
                        if !path.is_file() {
                            return Err(RpcError::new(code::NOT_FOUND, format!("no such file: {}", path.display())));
                        }
                        let sfx = self.cfg.as_ref().map_or(0.7, |c| c.audio.sfx.volume);
                        Ok(self.play_file(None, path, volume.unwrap_or(1.0) * sfx, pitch.unwrap_or(1.0)))
                    }
                    _ => Err(RpcError::invalid_params("give exactly one of `cue` or `file`")),
                }
            }
            "sound.jingle" => {
                #[derive(Deserialize, Default)]
                #[serde(default)]
                struct P {
                    channel: String,
                    file: String,
                }
                let P { channel, file } = p(params)?;
                if channel.is_empty() && file.is_empty() {
                    return Err(RpcError::invalid_params("give `channel` (its generated tune) or `file`"));
                }
                Ok(self.play_jingle(&channel, &file))
            }
            "sound.visualizer" => {
                #[derive(Deserialize)]
                #[serde(default)]
                struct P {
                    active: bool,
                }
                impl Default for P {
                    fn default() -> Self {
                        Self { active: true }
                    }
                }
                let P { active } = p(params)?;
                self.vis_until = active.then(|| Instant::now() + VISUALIZER_LEASE);
                if !active {
                    self.capture = None;
                }
                self.tick_visualizer();
                Ok(self.state()["visualizer"].clone())
            }
            _ => Err(RpcError::method_not_found(method)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_map_to_cues() {
        assert_eq!(cue_for("grid.hover", &Value::Null), Some("tile_hover"));
        assert_eq!(cue_for("channel.opened", &json!({"channel": "x"})), Some("tile_select"));
        assert_eq!(
            cue_for("pkg.job.finished", &json!({"outcome": {"success": true, "cancelled": false}})),
            Some("install_done")
        );
        assert_eq!(
            cue_for("pkg.job.finished", &json!({"outcome": {"success": false, "cancelled": false}})),
            Some("error")
        );
        assert_eq!(cue_for("pkg.job.finished", &json!({"outcome": {"success": false, "cancelled": true}})), None);
        assert_eq!(cue_for("config.changed", &Value::Null), None);
        assert_eq!(cue_for("boot.checked", &json!({"ok": true})), Some("boot_ok"));
        assert_eq!(cue_for("boot.checked", &json!({"ok": false})), Some("boot_problem"));
        assert_eq!(cue_for("boot.done", &json!({"ok": false})), Some("boot_continue"));
        assert_eq!(scene_for_kind("store"), Some("store"));
        assert_eq!(scene_for_kind("app"), None);
    }
}
