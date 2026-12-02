//! Media keys: MPRIS2 players on the session bus. Play/pause, next,
//! previous and stop go to the player that is playing, else the one that
//! played last, else the first one found.

use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Player {
    /// Bus name.
    pub bus: String,
    pub name: String,
    pub status: String,
    pub title: String,
    pub artist: String,
    pub album: String,
}

#[derive(Debug, Default)]
pub struct Media {
    conn: Option<Connection>,
    last_playing: Option<String>,
}

fn s(v: Option<&OwnedValue>) -> String {
    v.and_then(|v| <&str>::try_from(&**v).ok()).unwrap_or_default().to_owned()
}

/// The player commands go to.
pub fn pick<'a>(players: &'a [Player], wanted: Option<&str>, last: Option<&str>) -> Option<&'a Player> {
    if let Some(w) = wanted {
        return players
            .iter()
            .find(|p| p.bus == w || p.bus == format!("{PREFIX}{w}") || p.name.eq_ignore_ascii_case(w));
    }
    players
        .iter()
        .find(|p| p.status == "Playing")
        .or_else(|| last.and_then(|l| players.iter().find(|p| p.bus == l)))
        .or_else(|| players.iter().find(|p| p.status == "Paused"))
        .or(players.first())
}

impl Media {
    fn conn(&mut self) -> Result<&Connection, String> {
        if self.conn.is_none() {
            self.conn = Some(Connection::session().map_err(|e| format!("no session bus: {e}"))?);
        }
        Ok(self.conn.as_ref().expect("connected"))
    }

    fn get(&mut self, bus: &str, iface: &str, prop: &str) -> Option<OwnedValue> {
        let c = self.conn().ok()?;
        let reply =
            c.call_method(Some(bus), PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(iface, prop)).ok()?;
        let v: OwnedValue = reply.body().deserialize().ok()?;
        // Get returns a variant holding the value.
        Some(v)
    }

    /// The players on the bus.
    pub fn players(&mut self) -> Result<Vec<Player>, String> {
        let names: Vec<String> = {
            let c = self.conn()?;
            let reply = c
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "ListNames",
                    &(),
                )
                .map_err(|e| e.to_string())?;
            reply.body().deserialize().map_err(|e| e.to_string())?
        };
        let mut out = Vec::new();
        for bus in names.into_iter().filter(|n| n.starts_with(PREFIX)) {
            let status = self.get(&bus, PLAYER, "PlaybackStatus").map(|v| s(Some(&v))).unwrap_or_default();
            let identity =
                self.get(&bus, "org.mpris.MediaPlayer2", "Identity").map(|v| s(Some(&v))).unwrap_or_default();
            let meta: HashMap<String, OwnedValue> = self
                .get(&bus, PLAYER, "Metadata")
                .and_then(|v| HashMap::<String, OwnedValue>::try_from(v).ok())
                .unwrap_or_default();
            let artist = meta
                .get("xesam:artist")
                .and_then(|v| Vec::<String>::try_from(v.try_clone().ok()?).ok())
                .map(|a| a.join(", "))
                .unwrap_or_default();
            let name = if identity.is_empty() { bus.trim_start_matches(PREFIX).to_owned() } else { identity };
            if status == "Playing" {
                self.last_playing = Some(bus.clone());
            }
            out.push(Player {
                name,
                status,
                title: s(meta.get("xesam:title")),
                album: s(meta.get("xesam:album")),
                artist,
                bus,
            });
        }
        out.sort_by(|a, b| a.bus.cmp(&b.bus));
        Ok(out)
    }

    /// `PlayPause`, `Play`, `Pause`, `Next`, `Previous` or `Stop`.
    pub fn command(&mut self, method: &str, wanted: Option<&str>) -> Result<Player, String> {
        let players = self.players()?;
        let p = pick(&players, wanted, self.last_playing.as_deref()).cloned().ok_or("no media player is running")?;
        self.conn()?.call_method(Some(p.bus.as_str()), PATH, Some(PLAYER), method, &()).map_err(|e| e.to_string())?;
        Ok(p)
    }

    pub fn state(&mut self) -> Value {
        match self.players() {
            Ok(players) => {
                let active = pick(&players, None, self.last_playing.as_deref()).map(|p| p.bus.clone());
                serde_json::json!({"available": true, "players": players, "active": active})
            }
            Err(e) => {
                self.conn = None;
                serde_json::json!({"available": false, "error": e, "players": []})
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(bus: &str, status: &str) -> Player {
        Player { bus: format!("{PREFIX}{bus}"), name: bus.into(), status: status.into(), ..Player::default() }
    }

    #[test]
    fn picking() {
        let ps = [p("a", "Stopped"), p("b", "Paused"), p("c", "Playing")];
        assert_eq!(pick(&ps, None, None).unwrap().name, "c", "the one playing");
        let ps2 = [p("a", "Stopped"), p("b", "Paused")];
        assert_eq!(pick(&ps2, None, None).unwrap().name, "b", "else a paused one");
        assert_eq!(pick(&ps2, None, Some(&format!("{PREFIX}a"))).unwrap().name, "a", "the last one playing");
        assert_eq!(pick(&ps, Some("a"), None).unwrap().name, "a");
        assert!(pick(&ps, Some("zz"), None).is_none());
        assert!(pick(&[], None, None).is_none());
    }
}
