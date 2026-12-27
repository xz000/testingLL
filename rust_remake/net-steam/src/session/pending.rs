//! Lobby callbacks run during ManualDispatch. Only the application thread leaves rooms,
//! after dispatch has returned. No callback captures a Client or calls the SDK.
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use steamworks::LobbyId;

// The public start_* API historically accepts budgets in 60 Hz units. Call frequency
// must have no effect on the actual wait, including when the renderer is uncapped.
pub(super) fn budget(units: u32) -> Duration {
    Duration::from_secs(u64::from(units)) / 60
}

pub(super) fn timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "lobby operation timed out")
}

pub(super) struct Search {
    deadline: Instant,
    result: Arc<Mutex<Option<io::Result<Vec<LobbyId>>>>>,
}

impl Search {
    pub(super) fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            result: Default::default(),
        }
    }

    pub(super) fn callback(&self) -> impl FnOnce(io::Result<Vec<LobbyId>>) + Send + 'static {
        let slot = self.result.clone();
        move |result| *slot.lock().unwrap() = Some(result)
    }

    pub(super) fn poll(&self, now: Instant) -> Option<io::Result<Vec<LobbyId>>> {
        self.result
            .lock()
            .unwrap()
            .take()
            .or_else(|| (now >= self.deadline).then(|| Err(timeout())))
    }

    pub(super) fn in_flight(&self, now: Instant) -> bool {
        now < self.deadline && self.result.lock().unwrap().is_none()
    }
}

pub(super) enum Operation {
    Create,
    Find(Search),
    Join { id: LobbyId, retries: u32 },
}

pub(super) struct Pending {
    pub op: Operation,
    pub deadline: Instant,
    pub timeout: Duration,
}

pub(super) enum Step {
    Wait,
    Retry(LobbyId),
    Done(io::Result<LobbyId>),
}

impl Pending {
    // Called only after a Find has selected a room, or for a direct Join/Create.
    pub(super) fn poll(&mut self, now: Instant, admissions: &Admissions) -> Step {
        if let Some(result) = admissions.take_result() {
            return Step::Done(result);
        }
        if now < self.deadline {
            return Step::Wait;
        }
        admissions.cancel();
        if let Operation::Join { id, retries } = &mut self.op {
            if *retries > 0 {
                *retries -= 1;
                self.deadline = now + self.timeout;
                return Step::Retry(*id);
            }
        }
        Step::Done(Err(timeout()))
    }
}

// Retained by the transport across menu -> match -> menu. An old SDK request may
// complete even after the session that issued it has transferred its transport.
#[derive(Default)]
pub(crate) struct Admissions(Arc<Mutex<Inbox>>);

#[derive(Default)]
struct Inbox {
    generation: u64,
    target: Option<LobbyId>,
    result: Option<io::Result<LobbyId>>,
    admitted: Option<LobbyId>,
    abandoned: Vec<LobbyId>,
}

impl Inbox {
    fn abandon(&mut self, id: LobbyId) {
        if self.admitted != Some(id) && !self.abandoned.contains(&id) {
            self.abandoned.push(id);
        }
    }

    fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.target = None;
        if let Some(Ok(id)) = self.result.take() {
            self.abandon(id);
        }
    }
}

impl Admissions {
    pub(super) fn start(
        &self,
        target: Option<LobbyId>,
    ) -> impl FnOnce(io::Result<LobbyId>) + Send + 'static {
        let mut inbox = self.0.lock().unwrap();
        inbox.cancel();
        inbox.target = target;
        let generation = inbox.generation;
        let shared = self.0.clone();
        move |result| {
            let mut inbox = shared.lock().unwrap();
            if generation == inbox.generation {
                inbox.result = Some(result);
            } else if let Ok(id) = result {
                inbox.abandon(id);
            }
        }
    }

    fn take_result(&self) -> Option<io::Result<LobbyId>> {
        let mut inbox = self.0.lock().unwrap();
        let result = inbox.result.take()?;
        inbox.target = None;
        if let Ok(id) = result {
            inbox.admitted = Some(id);
            inbox.abandoned.retain(|old| *old != id);
        }
        Some(result)
    }

    pub(super) fn cancel(&self) {
        self.0.lock().unwrap().cancel();
    }

    pub(super) fn left(&self) {
        self.0.lock().unwrap().admitted = None;
    }

    pub(crate) fn drain(&self, mut leave: impl FnMut(LobbyId)) {
        let mut inbox = self.0.lock().unwrap();
        if inbox.abandoned.is_empty()
            || (inbox.abandoned.len() == 1 && inbox.target == inbox.abandoned.first().copied())
        {
            return;
        }
        let mut abandoned = std::mem::take(&mut inbox.abandoned);
        // While retrying the SAME room, defer leaving it until we know the result.
        if let Some(id) = inbox.target {
            if let Some(i) = abandoned.iter().position(|old| *old == id) {
                inbox.abandoned.push(abandoned.swap_remove(i));
            }
        }
        drop(inbox);
        for id in abandoned {
            leave(id);
        }
    }
}

#[cfg(test)]
mod tests;
