//! Removable drives: mounted media under `/run/media`, `/media` and `/mnt`
//! (from `/proc/mounts`), and unmounted removable partitions from `lsblk`,
//! which `udisksctl` mounts and unmounts.

use serde_json::Value;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    pub label: String,
    /// Block device (`/dev/sdb1`), when known.
    pub device: Option<String>,
    /// Mount point, when mounted.
    pub mount: Option<PathBuf>,
    pub size: String,
}

/// Unescape `\040`-style octal escapes used by `/proc/mounts`.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 4]).unwrap_or("x"), 8)
        {
            out.push(v);
            i += 4;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Media mounts from `/proc/mounts` text.
pub fn mounted(proc_mounts: &str) -> Vec<Drive> {
    proc_mounts
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (dev, mnt) = (f.next()?, unescape(f.next()?));
            let media = ["/run/media/", "/media/", "/mnt/"].iter().any(|p| mnt.starts_with(p));
            media.then(|| Drive {
                label: mnt.rsplit('/').next().unwrap_or(&mnt).to_owned(),
                device: dev.starts_with("/dev/").then(|| dev.to_owned()),
                mount: Some(PathBuf::from(&mnt)),
                size: String::new(),
            })
        })
        .collect()
}

/// Unmounted removable partitions with a file system, from
/// `lsblk -J -o PATH,LABEL,SIZE,MOUNTPOINT,RM,HOTPLUG,TYPE,FSTYPE`.
pub fn unmounted(lsblk: &Value) -> Vec<Drive> {
    fn walk(v: &Value, out: &mut Vec<Drive>) {
        for d in v.as_array().into_iter().flatten() {
            let truthy = |k: &str| d[k] == true || d[k] == "1" || d[k] == 1;
            let removable = truthy("rm") || truthy("hotplug");
            let has_fs = d["fstype"].as_str().is_some_and(|f| !f.is_empty() && f != "swap");
            let mounted = d["mountpoint"].as_str().is_some_and(|m| !m.is_empty());
            if removable && has_fs && !mounted {
                let path = d["path"].as_str().unwrap_or_default().to_owned();
                out.push(Drive {
                    label: d["label"].as_str().filter(|l| !l.is_empty()).map_or_else(|| path.clone(), str::to_owned),
                    device: Some(path),
                    mount: None,
                    size: d["size"].as_str().unwrap_or_default().to_owned(),
                });
            }
            walk(&d["children"], out);
        }
    }
    let mut out = Vec::new();
    walk(&lsblk["blockdevices"], &mut out);
    out
}

/// Everything to show, mounted first.
pub fn scan() -> Vec<Drive> {
    let mut out = mounted(&std::fs::read_to_string("/proc/mounts").unwrap_or_default());
    if let Ok(o) = std::process::Command::new("lsblk")
        .args(["-J", "-o", "PATH,LABEL,SIZE,MOUNTPOINT,RM,HOTPLUG,TYPE,FSTYPE"])
        .stderr(std::process::Stdio::null())
        .output()
        && o.status.success()
        && let Ok(v) = serde_json::from_slice::<Value>(&o.stdout)
    {
        out.extend(unmounted(&v));
    }
    out
}

/// `udisksctl mount|unmount -b DEVICE` (asks polkit when needed).
pub fn udisks(verb: &str, device: &str) -> Result<String, String> {
    let o = std::process::Command::new("udisksctl")
        .args([verb, "-b", device])
        .output()
        .map_err(|e| format!("udisksctl: {e}"))?;
    let text = String::from_utf8_lossy(if o.status.success() { &o.stdout } else { &o.stderr }).trim().to_owned();
    if o.status.success() { Ok(text) } else { Err(text) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mounts() {
        let text = "/dev/sda2 / ext4 rw 0 0\n/dev/sdb1 /run/media/me/MY\\040STICK vfat rw 0 0\nproc /proc proc rw 0 0\n/dev/sdc1 /mnt/backup ext4 rw 0 0\n";
        let m = mounted(text);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].label, "MY STICK");
        assert_eq!(m[0].device.as_deref(), Some("/dev/sdb1"));
        assert_eq!(m[1].mount.as_deref(), Some(std::path::Path::new("/mnt/backup")));
    }

    #[test]
    fn lsblk_removable() {
        let v = json!({"blockdevices": [
            {"path": "/dev/sda", "rm": false, "hotplug": false, "type": "disk", "fstype": null, "mountpoint": null, "children": [
                {"path": "/dev/sda1", "rm": false, "hotplug": false, "type": "part", "fstype": "ext4", "mountpoint": "/"}
            ]},
            {"path": "/dev/sdb", "rm": true, "hotplug": true, "type": "disk", "fstype": null, "mountpoint": null, "children": [
                {"path": "/dev/sdb1", "label": "STICK", "size": "7.5G", "rm": true, "hotplug": true, "type": "part", "fstype": "vfat", "mountpoint": null},
                {"path": "/dev/sdb2", "label": "", "rm": "1", "type": "part", "fstype": "ext4", "mountpoint": "/run/media/me/x"}
            ]}
        ]});
        let u = unmounted(&v);
        assert_eq!(
            u,
            [Drive { label: "STICK".into(), device: Some("/dev/sdb1".into()), mount: None, size: "7.5G".into() }]
        );
    }
}
