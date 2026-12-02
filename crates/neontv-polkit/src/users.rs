//! Who may authenticate: polkit hands the agent `unix-user` and
//! `unix-group` identities; the prompt lists user names, the person at the
//! seat first.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use zbus::zvariant::OwnedValue;

/// `(name, uid, primary gid)` from `/etc/passwd` text.
pub fn parse_passwd(text: &str) -> Vec<(String, u32, u32)> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            Some((f.first()?.to_string(), f.get(2)?.parse().ok()?, f.get(3)?.parse().ok()?))
        })
        .collect()
}

/// `(name, gid, members)` from `/etc/group` text.
pub fn parse_group(text: &str) -> Vec<(String, u32, Vec<String>)> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            let members = f.get(3).map_or_else(Vec::new, |m| {
                m.split(',').map(str::trim).filter(|m| !m.is_empty()).map(str::to_owned).collect()
            });
            Some((f.first()?.to_string(), f.get(2)?.parse().ok()?, members))
        })
        .collect()
}

/// `getent DB KEY` output, for users and groups outside the local files.
fn getent(db: &str, key: &str) -> Option<String> {
    let o = std::process::Command::new("getent").args([db, key]).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The account database: the local files, with `getent` for the rest.
#[derive(Debug, Default)]
pub struct Accounts {
    passwd: Vec<(String, u32, u32)>,
    groups: Vec<(String, u32, Vec<String>)>,
}

impl Accounts {
    pub fn load() -> Self {
        Self {
            passwd: parse_passwd(&std::fs::read_to_string("/etc/passwd").unwrap_or_default()),
            groups: parse_group(&std::fs::read_to_string("/etc/group").unwrap_or_default()),
        }
    }

    pub fn from_text(passwd: &str, group: &str) -> Self {
        Self { passwd: parse_passwd(passwd), groups: parse_group(group) }
    }

    pub fn user_name(&self, uid: u32) -> Option<String> {
        if let Some((n, _, _)) = self.passwd.iter().find(|(_, u, _)| *u == uid) {
            return Some(n.clone());
        }
        parse_passwd(&getent("passwd", &uid.to_string())?).into_iter().next().map(|(n, _, _)| n)
    }

    /// Members of a group: listed members plus users whose primary group it is.
    pub fn group_members(&self, gid: u32) -> Vec<String> {
        let listed = match self.groups.iter().find(|(_, g, _)| *g == gid) {
            Some((_, _, m)) => m.clone(),
            None => getent("group", &gid.to_string())
                .and_then(|t| parse_group(&t).into_iter().next())
                .map(|(_, _, m)| m)
                .unwrap_or_default(),
        };
        let primary = self.passwd.iter().filter(|(_, _, g)| *g == gid).map(|(n, _, _)| n.clone());
        let mut out: Vec<String> = Vec::new();
        for n in listed.into_iter().chain(primary) {
            if !out.contains(&n) {
                out.push(n);
            }
        }
        out
    }

    /// User names for polkit's identities, `me` first when it is one of them.
    pub fn names(&self, identities: &[(String, HashMap<String, OwnedValue>)], me: Option<&str>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut add = |n: String| {
            if !out.contains(&n) {
                out.push(n);
            }
        };
        for (kind, details) in identities {
            let id = |key: &str| details.get(key).and_then(|v| u32::try_from(v).ok());
            match kind.as_str() {
                "unix-user" => {
                    if let Some(n) = id("uid").and_then(|u| self.user_name(u)) {
                        add(n);
                    }
                }
                "unix-group" => {
                    for n in id("gid").map(|g| self.group_members(g)).unwrap_or_default() {
                        add(n);
                    }
                }
                _ => {}
            }
        }
        if let Some(me) = me
            && let Some(i) = out.iter().position(|n| n == me)
        {
            let n = out.remove(i);
            out.insert(0, n);
        }
        out
    }
}

/// The uid this process runs as.
pub fn my_uid() -> Option<u32> {
    std::fs::metadata("/proc/self").ok().map(|m| m.uid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn ov(v: u32) -> OwnedValue {
        OwnedValue::try_from(Value::from(v)).unwrap()
    }

    #[test]
    fn identities() {
        let a = Accounts::from_text(
            "root:x:0:0:root:/root:/bin/bash\n# comment\nalice:x:1000:1000::/home/alice:/bin/bash\nbob:x:1001:998::/home/bob:/bin/sh\n",
            "root:x:0:\nwheel:x:998:alice,carol\nalice:x:1000:\n",
        );
        assert_eq!(a.user_name(1000).as_deref(), Some("alice"));
        assert_eq!(a.group_members(998), ["alice", "carol", "bob"]);
        let ids = vec![
            ("unix-user".to_owned(), HashMap::from([("uid".to_owned(), ov(0))])),
            ("unix-group".to_owned(), HashMap::from([("gid".to_owned(), ov(998))])),
            ("unix-session".to_owned(), HashMap::new()),
        ];
        assert_eq!(a.names(&ids, Some("bob")), ["bob", "root", "alice", "carol"]);
        assert_eq!(a.names(&ids, Some("nobody")), ["root", "alice", "carol", "bob"]);
    }
}
