//! NeonMixer: the system's audio devices and streams through `pactl`
//! (PipeWire's pipewire-pulse, or PulseAudio): pick the output and the
//! microphone, set their volumes, mute them, set each application's volume
//! and move it to another output. `pactl subscribe` reports changes made
//! anywhere so the state stays current. `NEONTV_PACTL` names another
//! `pactl` (tests use a fake).

use serde::Serialize;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Highest volume offered (150 %).
pub const MAX_VOLUME: f64 = 1.5;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Device {
    /// pactl's name (what `mixer.default` takes).
    pub id: String,
    pub index: u64,
    pub label: String,
    pub icon: String,
    pub volume: f64,
    pub muted: bool,
    pub default: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Stream {
    pub index: u64,
    pub app: String,
    pub title: String,
    pub icon: String,
    pub volume: f64,
    pub muted: bool,
    /// The device it plays to (or records from).
    pub device: String,
    pub corked: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Snapshot {
    pub outputs: Vec<Device>,
    pub inputs: Vec<Device>,
    /// Applications playing.
    pub streams: Vec<Stream>,
    /// Applications recording.
    pub recordings: Vec<Stream>,
    pub default_output: String,
    pub default_input: String,
}

impl Snapshot {
    pub fn output(&self) -> Option<&Device> {
        self.outputs.iter().find(|d| d.default).or(self.outputs.first())
    }

    pub fn input(&self) -> Option<&Device> {
        self.inputs.iter().find(|d| d.default).or(self.inputs.first())
    }

    /// The short summary events carry.
    pub fn summary(&self) -> Value {
        json!({
            "output": self.output().map(|d| &d.label),
            "volume": self.output().map(|d| d.volume),
            "muted": self.output().map(|d| d.muted),
            "input": self.input().map(|d| &d.label),
            "mic_volume": self.input().map(|d| d.volume),
            "mic_muted": self.input().map(|d| d.muted),
            "streams": self.streams.len(),
        })
    }
}

/// Average channel volume as a fraction (65536 = 100 %).
pub fn volume_of(v: &Value) -> f64 {
    let vals: Vec<f64> = v.as_object().into_iter().flatten().filter_map(|(_, c)| c["value"].as_f64()).collect();
    if vals.is_empty() {
        return 0.0;
    }
    // To 0.1 %: what pactl can set anyway.
    (vals.iter().sum::<f64>() / vals.len() as f64 / 65536.0 * 1000.0).round() / 1000.0
}

fn prop(v: &Value, key: &str) -> String {
    v["properties"][key].as_str().unwrap_or_default().to_owned()
}

/// Devices from `pactl -f json list sinks|sources` (monitors left out).
pub fn devices(list: &Value, default: &str) -> Vec<Device> {
    devices_with(list, default, false)
}

fn devices_with(list: &Value, default: &str, monitors: bool) -> Vec<Device> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter(|d| {
            let monitor = d["monitor_of_sink"].as_str().is_some_and(|m| !m.is_empty() && m != "n/a")
                || d["name"].as_str().unwrap_or_default().ends_with(".monitor");
            monitors || !monitor
        })
        .map(|d| {
            let id = d["name"].as_str().unwrap_or_default().to_owned();
            let label =
                d["description"].as_str().filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| id.clone());
            Device {
                index: d["index"].as_u64().unwrap_or(0),
                label,
                icon: prop(d, "device.icon_name"),
                volume: volume_of(&d["volume"]),
                muted: d["mute"].as_bool().unwrap_or(false),
                default: id == default,
                id,
            }
        })
        .collect()
}

/// Streams from `pactl -f json list sink-inputs|source-outputs`; `key` is
/// `sink` or `source`, resolved to the device's name.
pub fn streams(list: &Value, key: &str, devs: &[Device]) -> Vec<Stream> {
    list.as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let app = [prop(s, "application.name"), prop(s, "application.process.binary"), prop(s, "node.name")]
                .into_iter()
                .find(|x| !x.is_empty())
                .unwrap_or_else(|| "Unknown".into());
            let dev = s[key]
                .as_u64()
                .and_then(|i| devs.iter().find(|d| d.index == i))
                .map(|d| d.id.clone())
                .unwrap_or_default();
            Stream {
                index: s["index"].as_u64().unwrap_or(0),
                title: prop(s, "media.name"),
                icon: prop(s, "application.icon_name"),
                volume: volume_of(&s["volume"]),
                muted: s["mute"].as_bool().unwrap_or(false),
                corked: s["corked"].as_bool().unwrap_or(false),
                device: dev,
                app,
            }
        })
        .collect()
}

/// What a volume or mute command acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Output(String),
    Input(String),
    Stream(u64),
    Recording(u64),
}

impl Target {
    /// `output` / `input` (the defaults), `output:<name>`, `input:<name>`,
    /// `stream:<index>`, `recording:<index>`.
    pub fn parse(s: &str, snap: &Snapshot) -> Result<Self, String> {
        let (kind, rest) = s.split_once(':').unwrap_or((s, ""));
        let need = |r: &str, what: &str| -> Result<String, String> {
            if r.is_empty() { Err(format!("no {what}")) } else { Ok(r.to_owned()) }
        };
        Ok(match kind {
            "output" if rest.is_empty() => Target::Output(need(snap.output().map_or("", |d| &d.id), "output")?),
            "input" | "mic" if rest.is_empty() => {
                Target::Input(need(snap.input().map_or("", |d| &d.id), "microphone")?)
            }
            "output" => Target::Output(rest.to_owned()),
            "input" => Target::Input(rest.to_owned()),
            "stream" => Target::Stream(rest.parse().map_err(|_| format!("bad stream {rest:?}"))?),
            "recording" => Target::Recording(rest.parse().map_err(|_| format!("bad recording {rest:?}"))?),
            _ => return Err(format!("unknown target {s:?}")),
        })
    }

    /// The current volume and mute of the target.
    pub fn current(&self, snap: &Snapshot) -> Option<(f64, bool)> {
        match self {
            Target::Output(n) => snap.outputs.iter().find(|d| &d.id == n).map(|d| (d.volume, d.muted)),
            Target::Input(n) => snap.inputs.iter().find(|d| &d.id == n).map(|d| (d.volume, d.muted)),
            Target::Stream(i) => snap.streams.iter().find(|s| s.index == *i).map(|s| (s.volume, s.muted)),
            Target::Recording(i) => snap.recordings.iter().find(|s| s.index == *i).map(|s| (s.volume, s.muted)),
        }
    }

    fn pactl(&self, what: &str) -> (String, String) {
        match self {
            Target::Output(n) => (format!("set-sink-{what}"), n.clone()),
            Target::Input(n) => (format!("set-source-{what}"), n.clone()),
            Target::Stream(i) => (format!("set-sink-input-{what}"), i.to_string()),
            Target::Recording(i) => (format!("set-source-output-{what}"), i.to_string()),
        }
    }
}

/// `pactl`, and a watcher on its change feed.
#[derive(Debug)]
pub struct Pactl {
    bin: PathBuf,
    pub changed: Arc<AtomicBool>,
    watching: bool,
}

impl Default for Pactl {
    fn default() -> Self {
        Self::new()
    }
}

impl Pactl {
    pub fn new() -> Self {
        let bin = std::env::var_os("NEONTV_PACTL").map_or_else(|| PathBuf::from("pactl"), PathBuf::from);
        Self { bin, changed: Arc::new(AtomicBool::new(true)), watching: false }
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        let out = Command::new(&self.bin)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("{}: {e}", self.bin.display()))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            Err(if err.is_empty() { format!("pactl {} failed", args.join(" ")) } else { err })
        }
    }

    fn list(&self, what: &str) -> Result<Value, String> {
        serde_json::from_str(&self.run(&["-f", "json", "list", what])?).map_err(|e| format!("pactl list {what}: {e}"))
    }

    pub fn snapshot(&self) -> Result<Snapshot, String> {
        let info: Value =
            serde_json::from_str(&self.run(&["-f", "json", "info"])?).map_err(|e| format!("pactl info: {e}"))?;
        let default_output = info["default_sink_name"].as_str().unwrap_or_default().to_owned();
        let default_input = info["default_source_name"].as_str().unwrap_or_default().to_owned();
        let outputs = devices(&self.list("sinks")?, &default_output);
        let sources = self.list("sources")?;
        let inputs = devices(&sources, &default_input);
        // Recordings may be of a monitor.
        let all_sources = devices_with(&sources, &default_input, true);
        let recordings = streams(&self.list("source-outputs")?, "source", &all_sources);
        let streams = streams(&self.list("sink-inputs")?, "sink", &outputs);
        Ok(Snapshot { outputs, inputs, streams, recordings, default_output, default_input })
    }

    pub fn set_default(&self, output: bool, name: &str) -> Result<(), String> {
        self.run(&[if output { "set-default-sink" } else { "set-default-source" }, name]).map(|_| ())
    }

    pub fn set_volume(&self, t: &Target, fraction: f64) -> Result<(), String> {
        let (cmd, id) = t.pactl("volume");
        let pct = format!("{}%", (fraction.clamp(0.0, MAX_VOLUME) * 100.0).round() as u32);
        self.run(&[&cmd, &id, &pct]).map(|_| ())
    }

    pub fn set_mute(&self, t: &Target, mute: Option<bool>) -> Result<(), String> {
        let (cmd, id) = t.pactl("mute");
        let v = match mute {
            Some(true) => "1",
            Some(false) => "0",
            None => "toggle",
        };
        self.run(&[&cmd, &id, v]).map(|_| ())
    }

    pub fn move_stream(&self, index: u64, output: &str) -> Result<(), String> {
        self.run(&["move-sink-input", &index.to_string(), output]).map(|_| ())
    }

    /// Follow `pactl subscribe` on a thread: any change sets `changed`.
    pub fn watch(&mut self) {
        if self.watching {
            return;
        }
        self.watching = true;
        let bin = self.bin.clone();
        let changed = self.changed.clone();
        let _ = std::thread::Builder::new().name("pactl-subscribe".into()).spawn(move || {
            loop {
                let child = Command::new(&bin).arg("subscribe").stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
                let Ok(mut child) = child else {
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    continue;
                };
                tracing::debug!("following pactl subscribe");
                if let Some(out) = child.stdout.take() {
                    for line in BufReader::new(out).lines().map_while(Result::ok) {
                        tracing::debug!("pactl: {line}");
                        // "Event 'change' on sink #55", "Event 'new' on sink-input #120", …
                        if line.contains(" on sink") || line.contains(" on source") || line.contains(" on server") {
                            changed.store(true, Ordering::Relaxed);
                        }
                    }
                }
                let _ = child.wait();
                // The sound server went away: try again shortly.
                changed.store(true, Ordering::Relaxed);
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vol(pct: f64) -> Value {
        let v = (pct * 65536.0).round();
        json!({"front-left": {"value": v}, "front-right": {"value": v}})
    }

    #[test]
    fn parsing() {
        let sinks = json!([
            {"index": 55, "name": "speakers", "description": "Built-in Speakers", "mute": false, "volume": vol(0.5), "properties": {"device.icon_name": "audio-speakers"}},
            {"index": 60, "name": "hdmi", "description": "HDMI TV", "mute": true, "volume": vol(1.0)},
        ]);
        let sources = json!([
            {"index": 56, "name": "speakers.monitor", "description": "Monitor of Speakers", "monitor_of_sink": "speakers", "mute": false, "volume": vol(1.0)},
            {"index": 70, "name": "mic", "description": "Headset Mic", "monitor_of_sink": "n/a", "mute": false, "volume": vol(0.8)},
        ]);
        let outs = devices(&sinks, "hdmi");
        assert_eq!(outs.len(), 2);
        assert!((outs[0].volume - 0.5).abs() < 1e-6 && !outs[0].default && outs[1].default && outs[1].muted);
        assert_eq!(outs[0].icon, "audio-speakers");
        let ins = devices(&sources, "mic");
        assert_eq!(ins.len(), 1, "monitors are not microphones");
        assert_eq!(ins[0].label, "Headset Mic");
        let inputs = json!([
            {"index": 120, "sink": 55, "mute": false, "corked": false, "volume": vol(0.3), "properties": {"application.name": "Firefox", "media.name": "Video", "application.icon_name": "firefox"}},
            {"index": 121, "sink": 60, "mute": true, "volume": vol(1.0), "properties": {"application.process.binary": "mpv"}},
        ]);
        let st = streams(&inputs, "sink", &outs);
        assert_eq!((st[0].app.as_str(), st[0].device.as_str(), st[0].title.as_str()), ("Firefox", "speakers", "Video"));
        assert_eq!((st[1].app.as_str(), st[1].device.as_str(), st[1].muted), ("mpv", "hdmi", true));
        let snap = Snapshot { outputs: outs, inputs: ins, streams: st, ..Snapshot::default() };
        assert_eq!(snap.output().unwrap().id, "hdmi");
        assert_eq!(Target::parse("output", &snap).unwrap(), Target::Output("hdmi".into()));
        assert_eq!(Target::parse("mic", &snap).unwrap(), Target::Input("mic".into()));
        assert_eq!(Target::parse("stream:120", &snap).unwrap(), Target::Stream(120));
        assert!(Target::parse("stream:x", &snap).is_err());
        assert!(Target::parse("speaker", &snap).is_err());
        assert_eq!(Target::Stream(120).current(&snap), Some((0.3, false)));
        assert_eq!(snap.summary()["volume"], 1.0);
    }
}
