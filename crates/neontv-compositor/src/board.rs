//! NeonBoard from the compositor's side: how long each channel is used
//! (reported to neontvd every half minute while a channel is open and
//! someone is there) and the unread-notice count shown on the corner button.

use crate::state::Neon;
use neontv_grid::View;
use serde_json::{Value, json};
use std::time::Duration;

/// How often use is reported.
pub const TRACK_EVERY: Duration = Duration::from_secs(30);

impl Neon {
    /// The channel in use right now, if it counts: open full screen, the
    /// session neither locked nor idle (dimmed or blanked).
    pub fn channel_in_use(&self) -> Option<(String, String)> {
        if self.locked() || self.protocols.idle.dimmed || self.protocols.idle.blanked || self.boot.active {
            return None;
        }
        let View::Focus(id) = self.grid.view() else { return None };
        let ch = self.grid.channels.get(id)?;
        let label = if ch.title.is_empty() { ch.id.clone() } else { ch.title.clone() };
        Some((ch.id.clone(), label))
    }

    /// Report `seconds` of use of the channel in use.
    pub fn track_activity(&mut self, seconds: u64) {
        if !self.cfg.board.track_activity || !self.ipc.connected() {
            return;
        }
        if let Some((app, label)) = self.channel_in_use() {
            self.ipc.call(
                "board.track",
                json!({"app": app, "label": label, "seconds": seconds}),
                crate::ipc::Pending::Quiet,
            );
        }
    }

    /// `board.state` or `board.changed`: the unread count for the badge.
    pub fn board_unread_from(&mut self, v: &Value) {
        if let Some(n) = v["unread"].as_u64()
            && self.board_unread != n as usize
        {
            self.board_unread = n as usize;
            self.dirty = true;
        }
    }
}

pub fn start(handle: &smithay::reexports::calloop::LoopHandle<'static, Neon>) -> anyhow::Result<()> {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    // Tests report more often (each report still counts TRACK_EVERY).
    let every = std::env::var("NEONTV_ACTIVITY_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(TRACK_EVERY, Duration::from_millis);
    handle
        .insert_source(Timer::from_duration(every), move |_, _, neon| {
            neon.track_activity(TRACK_EVERY.as_secs());
            TimeoutAction::ToDuration(every)
        })
        .map_err(|e| anyhow::anyhow!("activity timer: {e}"))?;
    Ok(())
}
