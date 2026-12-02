use std::{fs, io, path::Path};

/// The Steam flow creates a fresh lobby for each match. Rejoin and takeover
/// keep that lobby. If a lobby starts hosting multiple matches, add a match
/// generation before using this key for another match in the room.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MatchId {
    pub app: u32,
    pub lobby: u64,
}

impl std::fmt::Display for MatchId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}-{}", self.app, self.lobby)
    }
}

#[derive(Default)]
pub(crate) enum StatsAttempt {
    #[default]
    Pending,
    RetryAt(f64),
    Done,
}

impl StatsAttempt {
    pub(crate) fn due(&self, now: f64) -> bool {
        match self {
            Self::Pending => true,
            Self::RetryAt(deadline) => now >= *deadline,
            Self::Done => false,
        }
    }

    pub(crate) fn reserved(&mut self, now: f64, result: &io::Result<bool>) {
        *self = match (&*self, result) {
            (Self::Pending, Err(_)) => Self::RetryAt(now + 5.0),
            _ => Self::Done,
        };
    }
}

/// Reserve the attempt before touching Steam's cumulative stats. StoreStats
/// does not identify a match, so an interrupted attempt remains ambiguous.
pub(crate) fn reserve_stats_attempt(root: &Path, id: MatchId, steam_id: u64) -> io::Result<bool> {
    let dir = root.join(id.app.to_string()).join(steam_id.to_string());
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.attempt", id.lobby));
    match fs::File::create_new(path) {
        Ok(file) => {
            file.sync_all()?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservation_retry_is_bounded_and_cannot_repeat_a_submission() {
        for next in [Ok(true), Ok(false), Err(io::Error::other("still unavailable"))] {
            let mut attempt = StatsAttempt::Pending;
            attempt.reserved(3.0, &Err(io::Error::other("unavailable")));
            assert!(!attempt.due(7.99));
            assert!(attempt.due(8.0));
            attempt.reserved(8.0, &next);
            assert!(!attempt.due(600.0));
        }
    }

    #[test]
    fn reserve_is_persistent_and_scoped_to_account_app_and_match() {
        let root = std::env::temp_dir().join(format!(
            "circle-brawl-match-attempt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let id = MatchId {
            app: 908660,
            lobby: 101,
        };
        // A file occupying the reservation directory prevents any SDK attempt.
        fs::write(&root, b"blocked directory").unwrap();
        let mut state = StatsAttempt::Pending;
        let blocked = reserve_stats_attempt(&root, id, 42);
        assert!(blocked.is_err());
        state.reserved(0.0, &blocked);
        fs::remove_file(&root).unwrap();
        assert!(state.due(5.0));
        let recovered = reserve_stats_attempt(&root, id, 42);
        assert!(matches!(recovered, Ok(true)));
        state.reserved(5.0, &recovered);
        assert!(!state.due(10.0));
        // The reservation represents even an interrupted SDK attempt.
        assert!(!reserve_stats_attempt(&root, id, 42).unwrap());
        assert!(reserve_stats_attempt(&root, id, 43).unwrap());
        assert!(reserve_stats_attempt(&root, MatchId { lobby: 102, ..id }, 42).unwrap());
        assert!(reserve_stats_attempt(&root, MatchId { app: 1042120, ..id }, 42).unwrap());
    }
}
