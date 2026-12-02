//! The on-screen display: a small card at the top of the primary screen
//! when the volume or the microphone changes from a key, a pad or a remote
//! (`mixer.osd` from the sound service), or a media key reaches a player
//! (`media.command`). It fades after a moment.

use crate::state::Neon;
use serde_json::Value;

/// How long the card shows.
pub const SHOW_MS: f64 = 1600.0;
/// The fade at its end.
pub const FADE_MS: f64 = 300.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Osd {
    /// A level: what (`Volume`, `Microphone`, an app), the device, 0–1.5, muted.
    Level { what: String, label: String, value: f64, muted: bool },
    /// A line of text (media).
    Text(String),
}

impl Osd {
    pub fn from_event(topic: &str, data: &Value) -> Option<Self> {
        match topic {
            "mixer.osd" => {
                let what = match data["kind"].as_str()? {
                    "volume" => "Volume",
                    "mic" => "Microphone",
                    _ => "App volume",
                };
                Some(Osd::Level {
                    what: what.into(),
                    label: data["label"].as_str().unwrap_or_default().into(),
                    value: data["value"].as_f64().unwrap_or(0.0),
                    muted: data["muted"].as_bool().unwrap_or(false),
                })
            }
            "media.command" => {
                let verb = match data["action"].as_str()? {
                    "PlayPause" | "Play" => "▶",
                    "Pause" => "⏸",
                    "Next" => "⏭",
                    "Previous" => "⏮",
                    "Stop" => "⏹",
                    _ => "",
                };
                let title = data["title"].as_str().filter(|t| !t.is_empty());
                let who = title.map_or_else(
                    || data["player"].as_str().unwrap_or_default().to_owned(),
                    |t| match data["artist"].as_str().filter(|a| !a.is_empty()) {
                        Some(a) => format!("{t} — {a}"),
                        None => t.to_owned(),
                    },
                );
                Some(Osd::Text(format!("{verb}  {who}")))
            }
            _ => None,
        }
    }

    /// The text beside or above the bar.
    pub fn caption(&self) -> String {
        match self {
            Osd::Level { what, label, value, muted } => {
                let level = if *muted { "Muted".to_owned() } else { format!("{}%", (value * 100.0).round()) };
                if label.is_empty() { format!("{what}  {level}") } else { format!("{what} · {label}  {level}") }
            }
            Osd::Text(t) => t.clone(),
        }
    }
}

impl Neon {
    pub fn show_osd(&mut self, topic: &str, data: &Value) {
        if let Some(o) = Osd::from_event(topic, data) {
            self.osd = Some((o, self.now()));
            self.dirty = true;
        }
    }

    /// The card and its opacity, while it shows.
    pub fn osd_now(&self) -> Option<(Osd, f64)> {
        let (o, at) = self.osd.as_ref()?;
        let age = self.now() - at;
        (age < SHOW_MS).then(|| (o.clone(), ((SHOW_MS - age) / FADE_MS).clamp(0.0, 1.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn captions() {
        let v = Osd::from_event("mixer.osd", &json!({"kind": "volume", "label": "TV", "value": 0.55, "muted": false}))
            .unwrap();
        assert_eq!(v.caption(), "Volume · TV  55%");
        let m = Osd::from_event("mixer.osd", &json!({"kind": "mic", "value": 1.0, "muted": true})).unwrap();
        assert_eq!(m.caption(), "Microphone  Muted");
        let t = Osd::from_event(
            "media.command",
            &json!({"action": "Next", "player": "mpv", "title": "Song", "artist": "Band"}),
        )
        .unwrap();
        assert_eq!(t.caption(), "⏭  Song — Band");
        let p =
            Osd::from_event("media.command", &json!({"action": "PlayPause", "player": "mpv", "title": ""})).unwrap();
        assert_eq!(p.caption(), "▶  mpv");
        assert!(Osd::from_event("grid.page", &json!({})).is_none());
    }
}
