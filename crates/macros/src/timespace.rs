//! Starting a time-space whenever it offers to (`timespace.start()`, and `timespace.enter()`
//! with `start`), plus passive tracking of live Time-Space packets (`rbr`, `rsfn`, `rsfp`,
//! `evnt`, `score`) so `timespace.clear()` works even when started `already inside`.
//!
//! The server offers it with `dlgi <yes> <no> …`, the yes packet being `#rstart^…`, and
//! not always on entering: in some time-spaces it comes when the character first steps onto
//! the portal out of the first room. So a run that is to start the time-space keeps a
//! starter until then: the DLL drops `dlgi` meanwhile, the offer to start is answered with
//! its yes packet in the game's place (so no box is left on the screen), and any other
//! `dlgi` is handed to the game after all.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use nosvibebot_configs::macros::LogLevel;
use nosvibebot_game::packets::{Packet, PacketDirection, PacketRule};
use tokio::{
    sync::{broadcast::error::RecvError, watch},
    task::AbortHandle,
};

use super::{ClientShared, PacketListener, hold::PacketHold};
use nosvibebot_link::{GameLink, api, call};

const DLGI: &str = "dlgi";

/// Passive per-client Time-Space state observed from incoming packets (`rbr`, `rsfn`, `rsfp`,
/// `evnt`, `score`). Persists across macro starts so `ClearTimeSpace` in `already inside` mode
/// still knows the full room grid and current `(gx, gy)` room.
#[derive(Debug, Clone, Default)]
pub struct TimeSpaceTracker {
    pub ts_id: Option<u32>,
    pub rooms: HashMap<(i32, i32), i32>,
    pub start_room: Option<(i32, i32)>,
    pub current_room: Option<(i32, i32)>,
    pub scored: bool,
}

impl TimeSpaceTracker {
    pub fn observe(&mut self, packet: &Packet) {
        if packet.direction != PacketDirection::Received || packet.injected {
            return;
        }
        let text = packet.text.trim();
        let mut parts = text.split_whitespace();
        match parts.next() {
            Some("rbr") => {
                // `rbr <ts_id>.<...> ...`
                if let Some(first) = parts.next()
                    && let Some(id_str) = first.split('.').next()
                    && let Ok(id) = id_str.parse::<u32>()
                {
                    self.ts_id = Some(id);
                }
            }
            Some("rsfn") => {
                if let (Some(x), Some(y), Some(status)) = (
                    parts.next().and_then(|v| v.parse::<i32>().ok()),
                    parts.next().and_then(|v| v.parse::<i32>().ok()),
                    parts.next().and_then(|v| v.parse::<i32>().ok()),
                ) {
                    if self.scored {
                        self.rooms.clear();
                        self.start_room = None;
                        self.current_room = None;
                        self.scored = false;
                    }
                    self.rooms.insert((x, y), status);
                    if status == 0 && self.start_room.is_none() {
                        self.start_room = Some((x, y));
                    }
                }
            }
            Some("rsfp") => {
                if let (Some(x), Some(y)) =
                    (parts.next().and_then(|v| v.parse::<i32>().ok()), parts.next().and_then(|v| v.parse::<i32>().ok()))
                {
                    if x < 0 || y < 0 {
                        // `rsfp 0 -1` signals leaving the Time-Space grid.
                        self.rooms.clear();
                        self.start_room = None;
                        self.current_room = None;
                        self.scored = false;
                    } else {
                        self.current_room = Some((x, y));
                        if self.start_room.is_none() {
                            self.start_room = Some((x, y));
                        }
                    }
                }
            }
            Some("score") => {
                self.scored = true;
            }
            _ => {}
        }
    }

    pub fn clear_score(&mut self) {
        self.scored = false;
    }
}

/// The yes packet of a `dlgi` that offers to start a time-space.
pub fn start_offer(text: &str) -> Option<&str> {
    let mut words = text.split(' ');
    (words.next() == Some(DLGI)).then_some(())?;
    words.next().filter(|yes| yes.starts_with("#rstart"))
}

/// Answers the next offer to start a time-space, for as long as it lives.
pub struct Starter {
    task: AbortHandle,
    started: watch::Receiver<bool>,
}

impl Drop for Starter {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Starter {
    /// Starts watching for the offer among the packets of `client`, writing in `log`, the
    /// log of the run `run_id` (`name`). The offer is dropped before the game sees it from
    /// as soon as the DLL took the rule; until then, an offer the game shows is answered too.
    pub async fn arm(
        client: &Arc<ClientShared>,
        host: Arc<dyn super::Host>,
        link: Arc<dyn GameLink>,
        log: Arc<ClientShared>,
        run_id: String,
        name: String,
    ) -> anyhow::Result<Self> {
        let listener = client.listen(host.clone());
        let hold = client.hold(host, PacketRule { direction: PacketDirection::Received, header: DLGI.into() }).await?;
        let (report, started) = watch::channel(false);
        let task = tokio::spawn(answer(listener, hold, link, log, report, run_id, name));
        Ok(Self { task: task.abort_handle(), started })
    }

    /// Turns true once the time-space was started; waited on without holding the starter.
    pub fn started(&self) -> watch::Receiver<bool> {
        self.started.clone()
    }
}

async fn answer(
    mut listener: PacketListener,
    hold: PacketHold,
    link: Arc<dyn GameLink>,
    log: Arc<ClientShared>,
    report: watch::Sender<bool>,
    run_id: String,
    name: String,
) {
    let inject = |direction, text: String| call::<api::packets::Inject>(&*link, api::packets::InjectParams { direction, text });
    loop {
        let packet = match listener.recv().await {
            Ok(packet) => packet,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        if packet.direction != PacketDirection::Received || packet.injected || packet.text.split(' ').next() != Some(DLGI) {
            continue;
        }
        match start_offer(&packet.text) {
            Some(yes) => {
                match inject(PacketDirection::Sent, yes.to_owned()).await {
                    Ok(()) => {
                        log.log(LogLevel::Info, run_id, name, format!("Started the time-space: sent '{yes}'"));
                        report.send_replace(true);
                    }
                    Err(e) => log.log(LogLevel::Warn, run_id, name, format!("Could not start the time-space: {e}")),
                }
                // Other `dlgi`s show as they would have from here on.
                drop(hold);
                return;
            }
            // Dropped by the rule, but not ours to answer: the game shows it after all.
            None if packet.blocked => {
                let _ = inject(PacketDirection::Received, packet.text.clone()).await;
            }
            None => {}
        }
    }
}

/// Keeps a run's [`Starter`] once one was armed; it stays (started) after it answered,
/// until the next time-space is entered.
pub type StarterSlot = Mutex<Option<Starter>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn recv(text: &str) -> Packet {
        Packet { seq: 0, time: 0, direction: PacketDirection::Received, text: text.into(), injected: false, blocked: false }
    }

    #[test]
    fn finds_the_offer_to_start() {
        assert_eq!(start_offer("dlgi #rstart^1 rstart 92 0 0"), Some("#rstart^1"));
        assert_eq!(start_offer("dlgi #rstart^1^5 rstart 92"), Some("#rstart^1^5"));
        assert_eq!(start_offer("dlgi #guri^4 #guri^5 1"), None);
        assert_eq!(start_offer("dlg #rstart^1 rstart"), None);
    }

    #[test]
    fn tracks_passive_timespace_grid_and_resets_on_leave() {
        let mut tracker = TimeSpaceTracker::default();
        tracker.observe(&recv("rbr 2501.0.1 1 15 70 99"));
        tracker.observe(&recv("rsfn 3 11 0"));
        tracker.observe(&recv("rsfn 3 10 1"));
        tracker.observe(&recv("rsfp 3 11"));
        assert_eq!(tracker.ts_id, Some(2501));
        assert_eq!(tracker.rooms.len(), 2);
        assert_eq!(tracker.start_room, Some((3, 11)));
        assert_eq!(tracker.current_room, Some((3, 11)));
        assert!(!tracker.scored);

        tracker.observe(&recv("score 0 100 0 0 0 0 0 0 0 0 0 0"));
        assert!(tracker.scored);

        tracker.observe(&recv("rsfp 0 -1"));
        assert!(tracker.rooms.is_empty());
        assert_eq!(tracker.current_room, None);
        assert!(!tracker.scored);
    }
}
