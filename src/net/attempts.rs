//! Slowing down whoever's guessing a password, for something anyone on the network can try:
//! after each wrong one, nobody's let in for a while, twice as long each time up to a minute,
//! even with the right one. It's for everyone at once, so that connecting more doesn't speed
//! guessing up. VNC and SSH's password each have their own.

use std::time::{Duration, Instant};

/// The longest anyone waits after several wrong passwords.
pub const MOST_LOCKED_OUT: Duration = Duration::from_secs(60);

/// How wrong passwords have been going.
#[derive(Default)]
pub struct Attempts {
    failures: u32,
    locked_until: Option<Instant>,
}

impl Attempts {
    pub const fn new() -> Attempts {
        Attempts { failures: 0, locked_until: None }
    }

    /// Whether a password, right or not, gets nowhere now. One tried while it is doesn't count
    /// as a wrong one, and shouldn't even be checked.
    pub fn locked(&self, now: Instant) -> bool {
        self.locked_until.is_some_and(|until| now < until)
    }

    pub fn failed(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        let wait = Duration::from_secs(1u64 << self.failures.min(16)).min(MOST_LOCKED_OUT);
        self.locked_until = Some(now + wait);
    }

    pub fn succeeded(&mut self) {
        *self = Attempts::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockouts_get_longer_and_stop_getting_longer_and_end() {
        let now = Instant::now();
        let mut attempts = Attempts::default();
        assert!(!attempts.locked(now));
        attempts.failed(now);
        assert!(attempts.locked(now));
        assert!(!attempts.locked(now + Duration::from_secs(3)));
        for _ in 0..40 {
            attempts.failed(now);
        }
        assert!(attempts.locked(now + MOST_LOCKED_OUT - Duration::from_secs(1)));
        assert!(!attempts.locked(now + MOST_LOCKED_OUT));
        attempts.succeeded();
        assert!(!attempts.locked(now));
    }
}
