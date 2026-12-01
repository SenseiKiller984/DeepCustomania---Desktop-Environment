//! inotify watcher for configuration files.

use crate::hub::HubMsg;
use futures_util::StreamExt;
use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
use neontv_config::Sources;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

enum Kind {
    /// A directory holding config files.
    Dir,
    /// The nearest existing ancestor of a config directory that does not exist yet.
    Ancestor,
}

fn nearest_existing(p: &Path) -> Option<PathBuf> {
    p.ancestors().skip(1).find(|a| a.is_dir()).map(Path::to_path_buf)
}

/// Watch the source directories. Sends `FilesChanged` for relevant edits and
/// `Rewatch` when the set of directories to watch changes (a config
/// directory was created or removed); the hub then restarts this task.
pub fn spawn(sources: Sources, hub: mpsc::UnboundedSender<HubMsg>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let inotify = match Inotify::init() {
            Ok(i) => i,
            Err(e) => {
                tracing::warn!("inotify unavailable, hot reload disabled: {e}");
                return;
            }
        };
        let wanted = sources.watch_dirs();
        let mut watches: HashMap<WatchDescriptor, (PathBuf, Kind)> = HashMap::new();
        let dir_mask = WatchMask::CLOSE_WRITE
            | WatchMask::MOVED_TO
            | WatchMask::MOVED_FROM
            | WatchMask::CREATE
            | WatchMask::DELETE
            | WatchMask::DELETE_SELF
            | WatchMask::MOVE_SELF;
        // Existing config directories first. inotify keeps one watch per
        // inode (adding the same path again replaces its mask), so a missing
        // directory whose nearest ancestor is already watched relies on that
        // watch's CREATE events instead of a second watch.
        let mut targets: Vec<(PathBuf, Kind, WatchMask)> = Vec::new();
        for dir in wanted.iter().filter(|d| d.is_dir()) {
            targets.push((dir.clone(), Kind::Dir, dir_mask));
        }
        for dir in wanted.iter().filter(|d| !d.is_dir()) {
            if let Some(anc) = nearest_existing(dir)
                && !targets.iter().any(|(p, _, _)| *p == anc)
            {
                targets.push((anc, Kind::Ancestor, WatchMask::CREATE | WatchMask::MOVED_TO));
            }
        }
        for (target, kind, mask) in targets {
            match inotify.watches().add(&target, mask) {
                Ok(wd) => {
                    tracing::debug!("watching {}", target.display());
                    watches.insert(wd, (target, kind));
                }
                Err(e) => tracing::warn!("cannot watch {}: {e}", target.display()),
            }
        }
        let mut stream = match inotify.into_event_stream(vec![0u8; 8192]) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("inotify stream failed: {e}");
                return;
            }
        };
        while let Some(event) = stream.next().await {
            let Ok(event) = event else { continue };
            let Some((dir, kind)) = watches.get(&event.wd) else { continue };
            match kind {
                Kind::Dir => {
                    if event.mask.intersects(EventMask::DELETE_SELF | EventMask::MOVE_SELF | EventMask::IGNORED) {
                        let _ = hub.send(HubMsg::FilesChanged);
                        let _ = hub.send(HubMsg::Rewatch);
                        return;
                    }
                    let Some(name) = event.name else { continue };
                    let path = dir.join(name);
                    if wanted.iter().any(|w| w.starts_with(&path)) && path.is_dir() {
                        // e.g. conf.d appeared inside the config directory.
                        let _ = hub.send(HubMsg::FilesChanged);
                        let _ = hub.send(HubMsg::Rewatch);
                        return;
                    }
                    if sources.is_relevant(&path) {
                        let _ = hub.send(HubMsg::FilesChanged);
                    }
                }
                Kind::Ancestor => {
                    let Some(name) = event.name else { continue };
                    let created = dir.join(name);
                    if wanted.iter().any(|w| w.starts_with(&created)) {
                        let _ = hub.send(HubMsg::FilesChanged);
                        let _ = hub.send(HubMsg::Rewatch);
                        return;
                    }
                }
            }
        }
    })
}
