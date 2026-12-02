//! NeonAvatar profiles: the people who use this NeonTV, each with a name,
//! an avatar and a favourite colour, and which of them is here now. Kept in
//! `profiles.json` next to the board.

use neontv_assets::avatar::Avatar;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;

/// Longest profile name.
pub const MAX_NAME: usize = 24;
/// Most profiles.
pub const MAX_PROFILES: usize = 12;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub avatar: Avatar,
    /// Favourite colour (`#rrggbb`), used to mark their things.
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub created_ms: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    active: String,
    #[serde(default)]
    profiles: Vec<Profile>,
}

#[derive(Debug, Default)]
pub struct Profiles {
    data: Data,
    path: Option<PathBuf>,
}

/// A profile change.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Change {
    pub name: Option<String>,
    pub avatar: Option<Avatar>,
    pub color: Option<String>,
}

fn clean_name(name: &str) -> Result<String, String> {
    let n: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    if n.is_empty() { Err("a profile needs a name".into()) } else { Ok(n) }
}

fn clean_color(c: &str) -> Result<String, String> {
    let c = c.trim();
    if c.is_empty() || c.parse::<neontv_config::types::Color>().is_ok() {
        Ok(c.to_owned())
    } else {
        Err(format!("{c:?} is not a colour"))
    }
}

impl Profiles {
    pub fn load(path: PathBuf) -> Self {
        let mut data: Data = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                tracing::warn!("{}: {e}; starting without profiles", path.display());
                Data::default()
            }),
            Err(_) => Data::default(),
        };
        for p in &mut data.profiles {
            p.avatar = p.avatar.clone().clamped();
        }
        Self { data, path: Some(path) }
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(&self.data)?)?;
            std::fs::rename(&tmp, path)
        };
        if let Err(e) = write() {
            tracing::warn!("cannot save profiles to {}: {e}", path.display());
        }
    }

    pub fn active(&self) -> Option<&Profile> {
        self.data.profiles.iter().find(|p| p.id == self.data.active)
    }

    pub fn get(&self, id: &str) -> Option<&Profile> {
        self.data.profiles.iter().find(|p| p.id == id)
    }

    fn name_taken(&self, name: &str, except: &str) -> bool {
        self.data.profiles.iter().any(|p| p.id != except && p.name.eq_ignore_ascii_case(name))
    }

    /// Add a profile; the first one becomes active.
    pub fn create(&mut self, name: &str, avatar: Option<Avatar>, color: &str, now_ms: u64) -> Result<Profile, String> {
        if self.data.profiles.len() >= MAX_PROFILES {
            return Err(format!("at most {MAX_PROFILES} profiles"));
        }
        let name = clean_name(name)?;
        if self.name_taken(&name, "") {
            return Err(format!("there is already a profile called {name:?}"));
        }
        let color = clean_color(color)?;
        self.data.next_id += 1;
        let id = format!("p{}", self.data.next_id);
        let seed = name.bytes().fold(now_ms, |h, b| h.rotate_left(5) ^ u64::from(b));
        let p = Profile {
            id: id.clone(),
            name,
            avatar: avatar.map(Avatar::clamped).unwrap_or_else(|| Avatar::random(seed)),
            color,
            created_ms: now_ms,
        };
        self.data.profiles.push(p.clone());
        if self.data.active.is_empty() {
            self.data.active = id;
        }
        self.save();
        Ok(p)
    }

    pub fn update(&mut self, id: &str, change: Change) -> Result<Profile, String> {
        let name = change.name.as_deref().map(clean_name).transpose()?;
        if let Some(n) = &name
            && self.name_taken(n, id)
        {
            return Err(format!("there is already a profile called {n:?}"));
        }
        let color = change.color.as_deref().map(clean_color).transpose()?;
        let p = self.data.profiles.iter_mut().find(|p| p.id == id).ok_or_else(|| format!("no profile {id:?}"))?;
        if let Some(n) = name {
            p.name = n;
        }
        if let Some(a) = change.avatar {
            p.avatar = a.clamped();
        }
        if let Some(c) = color {
            p.color = c;
        }
        let p = p.clone();
        self.save();
        Ok(p)
    }

    pub fn delete(&mut self, id: &str) -> Result<Profile, String> {
        let i = self.data.profiles.iter().position(|p| p.id == id).ok_or_else(|| format!("no profile {id:?}"))?;
        let p = self.data.profiles.remove(i);
        if self.data.active == id {
            self.data.active = self.data.profiles.first().map(|p| p.id.clone()).unwrap_or_default();
        }
        self.save();
        Ok(p)
    }

    pub fn select(&mut self, id: &str) -> Result<(), String> {
        if self.get(id).is_none() {
            return Err(format!("no profile {id:?}"));
        }
        self.data.active = id.to_owned();
        self.save();
        Ok(())
    }

    pub fn to_json(&self) -> Value {
        json!({"active": self.data.active, "profiles": self.data.profiles})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.json");
        let mut ps = Profiles::load(path.clone());
        assert!(ps.active().is_none());
        let a = ps.create("  Ada ", None, "#ff2bd6", 1).unwrap();
        assert_eq!((a.id.as_str(), a.name.as_str()), ("p1", "Ada"));
        assert_eq!(ps.active().unwrap().id, "p1", "the first profile is active");
        let b = ps.create("Bo", Some(Avatar { hair: 3, ..Avatar::default() }), "", 2).unwrap();
        assert_eq!(b.avatar.hair, 3);
        assert!(ps.create("ada", None, "", 3).is_err(), "names are unique");
        assert!(ps.create("", None, "", 3).is_err());
        assert!(ps.create("Cy", None, "teal-ish", 3).is_err());
        assert!(ps.create(&"x".repeat(40), None, "", 3).unwrap().name.len() == MAX_NAME);
        ps.select("p2").unwrap();
        assert!(ps.select("p9").is_err());
        let up = ps
            .update(
                "p2",
                Change {
                    name: Some("Bea".into()),
                    avatar: Some(Avatar { hair: 99, ..Avatar::default() }),
                    color: None,
                },
            )
            .unwrap();
        assert_eq!((up.name.as_str(), up.avatar.hair), ("Bea", 0));
        assert!(ps.update("p2", Change { name: Some("ADA".into()), ..Change::default() }).is_err());

        let mut again = Profiles::load(path);
        assert_eq!(again.active().unwrap().name, "Bea");
        again.delete("p2").unwrap();
        assert_eq!(again.active().unwrap().id, "p1", "the next one takes over");
        assert_eq!(again.to_json()["profiles"].as_array().unwrap().len(), 2);
    }
}
