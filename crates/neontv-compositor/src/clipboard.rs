//! NeonClip: the clipboard outlives the application it was copied from.
//!
//! When a client sets the clipboard (or the primary selection), NeonTV
//! reads every format it offers (`clipboard.max_mb` in all) and then serves
//! the selection itself from that copy, so closing the application keeps
//! what was copied — the way clipboard managers do. Copies are kept in a
//! history (`clipboard.history`) that the NeonClip overlay (`$leader+V`) and
//! `clipboard.*` browse; picking one makes it the clipboard again.
//! Selections a password manager marks (`x-kde-passwordManagerHint`) are
//! neither kept nor taken over. External clipboard tools use wlr- and
//! ext-data-control.

use crate::state::Neon;
use serde_json::{Value, json};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken};
use smithay::wayland::selection::SelectionTarget;
use smithay::wayland::selection::data_device::{request_data_device_client_selection, set_data_device_selection};
use smithay::wayland::selection::primary_selection::{request_primary_client_selection, set_primary_selection};
use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;

/// Text formats a plain-text copy offers.
pub const TEXT_MIMES: &[&str] = &["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"];
/// The marker password managers put on secrets.
pub const SECRET_MIME: &str = "x-kde-passwordManagerHint";

/// One copy: every format it was offered in.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: u64,
    pub data: Vec<(String, Arc<[u8]>)>,
    pub time_ms: f64,
    pub pinned: bool,
}

impl Entry {
    pub fn mimes(&self) -> Vec<String> {
        self.data.iter().map(|(m, _)| m.clone()).collect()
    }

    pub fn get(&self, mime: &str) -> Option<&Arc<[u8]>> {
        self.data.iter().find(|(m, _)| m == mime).map(|(_, d)| d)
    }

    /// Its text, if it has any.
    pub fn text(&self) -> Option<String> {
        TEXT_MIMES.iter().find_map(|m| self.get(m)).map(|d| String::from_utf8_lossy(d).into_owned())
    }

    /// `files`, `image`, `text` or `other`.
    pub fn kind(&self) -> &'static str {
        if self.get("text/uri-list").is_some() || self.get("x-special/gnome-copied-files").is_some() {
            "files"
        } else if self.data.iter().any(|(m, _)| m.starts_with("image/")) {
            "image"
        } else if self.text().is_some() {
            "text"
        } else {
            "other"
        }
    }

    /// One line describing it.
    pub fn preview(&self) -> String {
        match self.kind() {
            "files" => {
                let list =
                    self.get("text/uri-list").map(|d| String::from_utf8_lossy(d).into_owned()).unwrap_or_default();
                let files: Vec<&str> =
                    list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
                let name = files.first().and_then(|f| f.rsplit('/').next()).unwrap_or("files");
                if files.len() > 1 { format!("{name} and {} more", files.len() - 1) } else { name.to_owned() }
            }
            "image" => {
                let (mime, data) = self.data.iter().find(|(m, _)| m.starts_with("image/")).expect("an image");
                let size = png_size(data).map(|(w, h)| format!(" {w}×{h}")).unwrap_or_default();
                format!("Image{size} ({})", mime.trim_start_matches("image/").to_uppercase())
            }
            "text" => {
                let t = self.text().unwrap_or_default();
                let one: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
                if one.chars().count() > 80 { format!("{}…", one.chars().take(80).collect::<String>()) } else { one }
            }
            _ => self.data.first().map(|(m, _)| m.clone()).unwrap_or_default(),
        }
    }

    pub fn bytes(&self) -> usize {
        self.data.iter().map(|(_, d)| d.len()).sum()
    }

    fn same(&self, other: &Entry) -> bool {
        self.data.len() == other.data.len() && self.data.iter().zip(&other.data).all(|(a, b)| a.0 == b.0 && a.1 == b.1)
    }
}

/// Width and height from a PNG header.
pub fn png_size(d: &[u8]) -> Option<(u32, u32)> {
    if d.len() < 24 || &d[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    Some((u32::from_be_bytes(d[16..20].try_into().ok()?), u32::from_be_bytes(d[20..24].try_into().ok()?)))
}

/// A copy being read from its client.
#[derive(Debug)]
struct Reading {
    target: SelectionTarget,
    /// The selection generation it belongs to (a newer selection abandons it).
    generation: u64,
    mimes: Vec<String>,
    data: HashMap<String, Vec<u8>>,
    open: HashMap<String, RegistrationToken>,
    too_big: bool,
    started_ms: f64,
}

#[derive(Debug, Default)]
pub struct Clipboard {
    pub history: VecDeque<Entry>,
    next_id: u64,
    /// The latest primary selection (not in the history).
    pub primary: Option<Entry>,
    generation: u64,
    readings: Vec<Reading>,
    /// The overlay, while it shows: the highlighted row.
    pub overlay: Option<usize>,
}

impl Clipboard {
    fn new_entry(&mut self, data: Vec<(String, Arc<[u8]>)>, now: f64) -> Entry {
        self.next_id += 1;
        Entry { id: self.next_id, data, time_ms: now, pinned: false }
    }

    pub fn find(&self, id: u64) -> Option<&Entry> {
        self.history.iter().find(|e| e.id == id).or(self.primary.as_ref().filter(|e| e.id == id))
    }

    /// Add to the history (newest first), dropping an identical older copy
    /// and the oldest unpinned ones beyond `keep`.
    pub fn remember(&mut self, entry: Entry, keep: usize) {
        if let Some(i) = self.history.iter().position(|e| e.same(&entry)) {
            let old = self.history.remove(i).expect("present");
            if old.pinned {
                self.history.push_front(Entry { pinned: true, ..entry });
                return;
            }
        }
        self.history.push_front(entry);
        while self.history.len() > keep.max(1) {
            match self.history.iter().rposition(|e| !e.pinned) {
                Some(i) => {
                    self.history.remove(i);
                }
                None => break,
            }
        }
    }
}

fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: pipe2 fills the two-element array.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both descriptors are new and owned by us.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

impl Neon {
    /// A client set the clipboard or primary selection.
    pub fn selection_set(&mut self, target: SelectionTarget, mimes: Option<Vec<String>>) {
        self.clipboard.generation += 1;
        let generation = self.clipboard.generation;
        // Abandon reads of older selections of this kind.
        let (old, keep): (Vec<Reading>, Vec<Reading>) =
            std::mem::take(&mut self.clipboard.readings).into_iter().partition(|r| r.target == target);
        self.clipboard.readings = keep;
        for r in old {
            for (_, t) in r.open {
                self.loop_handle.remove(t);
            }
        }
        let cfg = self.cfg.clipboard.clone();
        let Some(mimes) = mimes else { return };
        if !cfg.persist || (target == SelectionTarget::Primary && !cfg.primary) {
            return;
        }
        if cfg.ignore_secrets && mimes.iter().any(|m| m == SECRET_MIME) {
            tracing::debug!("a secret was copied: not kept");
            return;
        }
        let mut reading = Reading {
            target,
            generation,
            mimes: mimes.clone(),
            data: HashMap::new(),
            open: HashMap::new(),
            too_big: false,
            started_ms: self.now(),
        };
        for mime in mimes {
            let Ok((r, w)) = pipe() else { continue };
            let seat = self.seat.clone();
            let sent = match target {
                SelectionTarget::Clipboard => request_data_device_client_selection(&seat, mime.clone(), w).is_ok(),
                SelectionTarget::Primary => request_primary_client_selection(&seat, mime.clone(), w).is_ok(),
            };
            if !sent {
                continue;
            }
            let m = mime.clone();
            let mut file = std::fs::File::from(r);
            let token = self.loop_handle.insert_source(
                Generic::new(file.try_clone().expect("dup"), Interest::READ, Mode::Level),
                move |_, _, neon: &mut Neon| {
                    let mut buf = [0u8; 65536];
                    loop {
                        match file.read(&mut buf) {
                            Ok(0) => {
                                neon.selection_read_done(generation, &m);
                                return Ok(PostAction::Remove);
                            }
                            Ok(n) => {
                                if !neon.selection_read_chunk(generation, &m, &buf[..n]) {
                                    return Ok(PostAction::Remove);
                                }
                            }
                            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                            Err(e) if e.kind() == ErrorKind::Interrupted => {}
                            Err(_) => {
                                neon.selection_read_done(generation, &m);
                                return Ok(PostAction::Remove);
                            }
                        }
                    }
                },
            );
            if let Ok(t) = token {
                reading.open.insert(mime, t);
            }
        }
        if !reading.open.is_empty() {
            self.clipboard.readings.push(reading);
        }
        let _ = self.display_handle.flush_clients();
    }

    /// Bytes arrived; false when the copy got too big to keep.
    fn selection_read_chunk(&mut self, generation: u64, mime: &str, bytes: &[u8]) -> bool {
        let limit = (self.cfg.clipboard.max_mb.max(1) as usize) << 20;
        let Some(r) = self.clipboard.readings.iter_mut().find(|r| r.generation == generation) else { return false };
        let total: usize = r.data.values().map(Vec::len).sum::<usize>() + bytes.len();
        if total > limit {
            r.too_big = true;
            let tokens: Vec<RegistrationToken> = r.open.drain().map(|(_, t)| t).collect();
            self.clipboard.readings.retain(|r| r.generation != generation);
            for t in tokens {
                self.loop_handle.remove(t);
            }
            tracing::info!("clipboard copy over {} MiB: left with its application", self.cfg.clipboard.max_mb);
            return false;
        }
        r.data.entry(mime.to_owned()).or_default().extend_from_slice(bytes);
        true
    }

    fn selection_read_done(&mut self, generation: u64, mime: &str) {
        let Some(r) = self.clipboard.readings.iter_mut().find(|r| r.generation == generation) else { return };
        r.open.remove(mime);
        r.data.entry(mime.to_owned()).or_default();
        if r.open.is_empty() {
            let i = self.clipboard.readings.iter().position(|r| r.generation == generation).expect("present");
            let r = self.clipboard.readings.remove(i);
            self.selection_copied(r);
        }
    }

    /// Every format is in: keep it and serve it from now on.
    fn selection_copied(&mut self, r: Reading) {
        let data: Vec<(String, Arc<[u8]>)> =
            r.mimes.iter().filter_map(|m| r.data.get(m).map(|d| (m.clone(), Arc::from(d.as_slice())))).collect();
        if data.is_empty() || data.iter().all(|(_, d)| d.is_empty()) {
            return;
        }
        let now = self.now();
        let entry = self.clipboard.new_entry(data, now);
        tracing::debug!("copied {} ({} bytes, {:.0} ms)", entry.preview(), entry.bytes(), now - r.started_ms);
        self.own_selection(r.target, &entry);
        match r.target {
            SelectionTarget::Clipboard => {
                let keep = self.cfg.clipboard.history as usize;
                self.ipc.emit(
                    "clipboard.changed",
                    json!({"id": entry.id, "kind": entry.kind(), "preview": entry.preview()}),
                );
                self.clipboard.remember(entry, keep);
            }
            SelectionTarget::Primary => self.clipboard.primary = Some(entry),
        }
        self.dirty = true;
    }

    /// Make NeonTV the owner of a selection, serving `entry`.
    fn own_selection(&mut self, target: SelectionTarget, entry: &Entry) {
        let dh = self.display_handle.clone();
        let seat = self.seat.clone();
        match target {
            SelectionTarget::Clipboard => set_data_device_selection(&dh, &seat, entry.mimes(), entry.id),
            SelectionTarget::Primary => set_primary_selection(&dh, &seat, entry.mimes(), entry.id),
        }
    }

    /// A client pastes from a selection NeonTV owns.
    pub fn selection_send(&mut self, mime: &str, fd: OwnedFd, id: u64) {
        let Some(data) = self.clipboard.find(id).and_then(|e| e.get(mime)).cloned() else { return };
        // Writing can block on a slow reader: do it off the event loop.
        std::thread::spawn(move || {
            use std::io::Write;
            let mut f = std::fs::File::from(fd);
            // SAFETY: clearing O_NONBLOCK on a descriptor we own.
            unsafe {
                let raw = std::os::fd::AsRawFd::as_raw_fd(&f);
                let flags = libc::fcntl(raw, libc::F_GETFL);
                libc::fcntl(raw, libc::F_SETFL, flags & !libc::O_NONBLOCK);
            }
            let _ = f.write_all(&data);
        });
    }

    /// `clipboard.set`: text from a script becomes the clipboard.
    pub fn clipboard_set_text(&mut self, text: &str) -> u64 {
        let bytes: Arc<[u8]> = Arc::from(text.as_bytes());
        let data = TEXT_MIMES.iter().map(|m| ((*m).to_owned(), bytes.clone())).collect();
        let now = self.now();
        let entry = self.clipboard.new_entry(data, now);
        let id = entry.id;
        self.clipboard.generation += 1;
        self.own_selection(SelectionTarget::Clipboard, &entry);
        self.ipc.emit("clipboard.changed", json!({"id": id, "kind": "text", "preview": entry.preview()}));
        let keep = self.cfg.clipboard.history as usize;
        self.clipboard.remember(entry, keep);
        self.dirty = true;
        id
    }

    /// Make a history entry the clipboard again (it moves to the top).
    pub fn clipboard_use(&mut self, id: u64) -> Result<(), String> {
        let i = self.clipboard.history.iter().position(|e| e.id == id).ok_or(format!("no copy {id}"))?;
        let entry = self.clipboard.history.remove(i).expect("present");
        self.clipboard.generation += 1;
        self.own_selection(SelectionTarget::Clipboard, &entry);
        self.ipc.emit("clipboard.changed", json!({"id": id, "kind": entry.kind(), "preview": entry.preview()}));
        self.clipboard.history.push_front(entry);
        self.dirty = true;
        Ok(())
    }

    pub fn clipboard_json(&self) -> Value {
        json!({
            "persist": self.cfg.clipboard.persist,
            "overlay": self.clipboard.overlay,
            "reading": self.clipboard.readings.len(),
            "primary": self.clipboard.primary.as_ref().map(Entry::preview),
            "history": self.clipboard.history.iter().map(|e| json!({
                "id": e.id,
                "kind": e.kind(),
                "preview": e.preview(),
                "mimes": e.mimes(),
                "bytes": e.bytes(),
                "pinned": e.pinned,
            })).collect::<Vec<_>>(),
        })
    }

    // ── the NeonClip overlay ──

    pub fn clipboard_overlay(&mut self, show: bool) {
        self.clipboard.overlay = (show && !self.clipboard.history.is_empty()).then_some(0);
        self.dirty = true;
    }

    /// A key action while the overlay shows.
    pub fn clipboard_key(&mut self, a: &crate::input::KeyAction) {
        use crate::input::KeyAction as K;
        let n = self.clipboard.history.len();
        let Some(sel) = self.clipboard.overlay else { return };
        match a {
            K::Nav(neontv_grid::Dir::Up) => self.clipboard.overlay = Some(sel.saturating_sub(1)),
            K::Nav(neontv_grid::Dir::Down) => self.clipboard.overlay = Some((sel + 1).min(n.saturating_sub(1))),
            K::Activate => {
                if let Some(id) = self.clipboard.history.get(sel).map(|e| e.id) {
                    let _ = self.clipboard_use(id);
                }
                self.clipboard.overlay = None;
            }
            K::Back | K::Home => self.clipboard.overlay = None,
            _ => {}
        }
        self.dirty = true;
    }

    /// Delete or pin the highlighted copy (Delete / P in the overlay).
    pub fn clipboard_edit(&mut self, delete: bool) {
        let Some(sel) = self.clipboard.overlay else { return };
        if delete {
            self.clipboard.history.remove(sel);
            let n = self.clipboard.history.len();
            self.clipboard.overlay = (n > 0).then(|| sel.min(n - 1));
        } else if let Some(e) = self.clipboard.history.get_mut(sel) {
            e.pinned = !e.pinned;
        }
        self.dirty = true;
    }

    /// The overlay's rows on a screen area (also for clicks).
    pub fn clipboard_rows(&self, area: neontv_grid::Rect) -> Vec<neontv_grid::Rect> {
        let w = (area.w * 0.5).clamp(420.0, 860.0);
        let h = 52.0;
        let n = self.clipboard.history.len().min(10);
        let top = area.y + area.h * 0.18 + 64.0;
        (0..n).map(|i| neontv_grid::Rect::new(area.x + (area.w - w) / 2.0, top + i as f64 * (h + 8.0), w, h)).collect()
    }

    pub fn clipboard_click(&mut self) {
        let p = self.pointer_location;
        let rows = self.clipboard_rows(self.grid.layout.output);
        match rows.iter().position(|r| r.contains(neontv_grid::Point::new(p.x, p.y))) {
            Some(i) => {
                self.clipboard.overlay = Some(i);
                self.clipboard_key(&crate::input::KeyAction::Activate);
            }
            None => self.clipboard.overlay = None,
        }
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, data: &[(&str, &[u8])]) -> Entry {
        Entry {
            id,
            data: data.iter().map(|(m, d)| ((*m).to_owned(), Arc::from(*d))).collect(),
            time_ms: 0.0,
            pinned: false,
        }
    }

    #[test]
    fn previews() {
        let t = entry(1, &[("text/plain", b"  hello\n  neon  world ")]);
        assert_eq!((t.kind(), t.preview().as_str()), ("text", "hello neon world"));
        let f = entry(2, &[("text/uri-list", b"file:///home/a/one.txt\r\nfile:///home/a/two.txt\r\n")]);
        assert_eq!((f.kind(), f.preview().as_str()), ("files", "one.txt and 1 more"));
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        let i = entry(3, &[("image/png", &png)]);
        assert_eq!((i.kind(), i.preview().as_str()), ("image", "Image 640×480 (PNG)"));
        let long = "x".repeat(200);
        assert_eq!(entry(4, &[("UTF8_STRING", long.as_bytes())]).preview().chars().count(), 81);
    }

    #[test]
    fn history() {
        let mut c = Clipboard::default();
        for i in 1..=4 {
            let e = entry(i, &[("text/plain", format!("{i}").as_bytes())]);
            c.remember(e, 3);
        }
        assert_eq!(c.history.iter().map(|e| e.id).collect::<Vec<_>>(), [4, 3, 2]);
        // A repeat moves to the top instead of duplicating.
        c.remember(entry(9, &[("text/plain", b"2")]), 3);
        assert_eq!(c.history.iter().map(|e| e.id).collect::<Vec<_>>(), [9, 4, 3]);
        // Pinned copies stay when the history is full.
        c.history.back_mut().unwrap().pinned = true;
        c.remember(entry(10, &[("text/plain", b"x")]), 3);
        c.remember(entry(11, &[("text/plain", b"y")]), 3);
        assert_eq!(c.history.iter().map(|e| e.id).collect::<Vec<_>>(), [11, 10, 3]);
        assert!(c.find(3).is_some() && c.find(4).is_none());
    }
}
