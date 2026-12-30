//! Steam waiting room only. Times come from Context::time_since_start, not
//! render updates or simulation ticks. A slow update never replays missed polls.
use std::time::Duration;

const HALF_SECOND: Duration = Duration::from_millis(500);
const JOIN_GRACE: Duration = Duration::from_secs(30);
const SILENCE: Duration = Duration::from_secs(4);
const TRANSFER: Duration = Duration::from_secs(120);

fn due(next: &mut Duration, now: Duration, interval: Duration) -> bool {
    if now < *next {
        return false;
    }
    *next = now + interval;
    true
}

#[derive(Default)]
pub(crate) struct RoomClock {
    entered: Duration,
    heartbeat: Option<Duration>,
    published: Option<Duration>,
    waiting_since: Option<Duration>,
    next_membership: Duration,
    missing: u8,
    next_roster: Duration,
    next_log: Duration,
    next_handoff: Duration,
}

impl RoomClock {
    pub(crate) fn enter(now: Duration) -> Self {
        Self {
            entered: now,
            next_membership: now + HALF_SECOND,
            ..Self::default()
        }
    }

    pub(crate) fn heard(&mut self, now: Duration) {
        self.heartbeat = Some(now);
        self.waiting_since = None;
    }

    // Lobby metadata and the first P2P frame can arrive in either order.
    // Once a match is known, never elect another *waiting-room* host.
    pub(crate) fn note_match(&mut self, now: Duration) {
        self.published.get_or_insert(now);
        self.waiting_since = None;
    }

    pub(crate) fn awaiting_opening(&self) -> bool {
        self.published.is_some()
    }

    pub(crate) fn silent_for(&self, now: Duration) -> Duration {
        now.saturating_sub(self.heartbeat.unwrap_or(self.entered))
    }

    // Only evaluate after processing this update's authorized traffic.
    pub(crate) fn begin_wait_if_silent(&mut self, now: Duration) -> bool {
        let limit = if self.heartbeat.is_some() {
            SILENCE
        } else {
            JOIN_GRACE
        };
        if self.awaiting_opening() || self.silent_for(now) < limit || self.waiting() {
            return false;
        }
        self.waiting_since = Some(now);
        true
    }

    pub(crate) fn opening_timed_out(&self, now: Duration) -> bool {
        self.published.map_or_else(|| self.silent_for(now), |at| now.saturating_sub(at)) >= SILENCE
    }

    pub(crate) fn waiting(&self) -> bool {
        self.waiting_since.is_some()
    }

    pub(crate) fn waited(&self, now: Duration) -> Duration {
        self.waiting_since
            .map_or(Duration::ZERO, |at| now.saturating_sub(at))
    }

    pub(crate) fn remaining(&self, now: Duration) -> Duration {
        TRANSFER.saturating_sub(self.waited(now))
    }

    pub(crate) fn removed(&mut self, now: Duration, missing: impl FnOnce() -> bool) -> bool {
        if due(&mut self.next_membership, now, HALF_SECOND) {
            self.missing = if missing() {
                self.missing.saturating_add(1)
            } else {
                0
            };
        }
        self.missing >= 4
    }

    pub(crate) fn roster_due(&mut self, now: Duration) -> bool {
        due(&mut self.next_roster, now, HALF_SECOND)
    }

    pub(crate) fn handoff_due(&mut self, now: Duration) -> bool {
        due(&mut self.next_handoff, now, HALF_SECOND)
    }

    pub(crate) fn log_due(&mut self, now: Duration) -> bool {
        due(&mut self.next_log, now, Duration::from_secs(2))
    }
}

const PROBE_WAIT: Duration = Duration::from_secs(3);
const PROBE_GAP: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) struct RejoinProbe {
    target: Option<u64>,
    started: Option<Duration>,
    next: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Probe {
    Idle,
    Query(u64),
    Reply(u64, bool),
    TimedOut,
}

impl RejoinProbe {
    pub(crate) fn cooldown(&mut self, now: Duration) {
        self.started = None;
        self.next = now + PROBE_GAP;
    }

    pub(crate) fn poll(
        &mut self,
        now: Duration,
        target: Option<u64>,
        updates: &[(u64, bool)],
    ) -> Probe {
        if target != self.target {
            *self = Self {
                target,
                ..Self::default()
            };
        }
        let Some(id) = target.filter(|id| *id != 0) else {
            return Probe::Idle;
        };
        if let Some(start) = self.started {
            if let Some(&(_, ok)) = updates.iter().find(|&&(lobby, _)| lobby == id) {
                self.cooldown(now);
                return Probe::Reply(id, ok);
            }
            if now.saturating_sub(start) >= PROBE_WAIT {
                self.cooldown(now);
                return Probe::TimedOut;
            }
        } else if now >= self.next.max(PROBE_WAIT) {
            self.started = Some(now);
            return Probe::Query(id);
        }
        Probe::Idle
    }
}

#[cfg(test)]
mod tests;
