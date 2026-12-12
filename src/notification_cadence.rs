//! Delays for Windows notification reads and event-log registration. No Windows APIs here.
use std::time::{Duration, Instant};

const RECONCILE: Duration = Duration::from_secs(60);
const NO_SIGNAL: Duration = Duration::from_secs(30);
const BATCH: Duration = Duration::from_millis(200);
const MIN_GAP: Duration = Duration::from_millis(750);

pub(super) const LOG_RETRY: Backoff = Backoff::new(30, 300);
pub(super) const SNAPSHOT_RETRY: Backoff = Backoff::new(10, 60);

pub(super) struct Backoff {
    next: Duration,
    max: Duration,
    until: Option<Instant>,
}

impl Backoff {
    const fn new(initial: u64, max: u64) -> Self {
        Self { next: Duration::from_secs(initial), max: Duration::from_secs(max), until: None }
    }

    pub(super) fn is_due(&self, now: Instant) -> bool {
        self.until.is_none_or(|until| now >= until)
    }

    pub(super) fn failed(&mut self, now: Instant) -> Instant {
        let until = now + self.next;
        self.until = Some(until);
        self.next = (self.next * 2).min(self.max);
        until
    }
}

pub(super) struct RefreshWindow {
    start: Instant,
    deadline: Instant,
    listens: bool,
}

impl RefreshWindow {
    pub(super) fn new(start: Instant, can_receive_events: bool, retry_at: Option<Instant>) -> Self {
        let deadline = retry_at.unwrap_or(start + if can_receive_events { RECONCILE } else { NO_SIGNAL });
        Self { start, deadline, listens: can_receive_events && retry_at.is_none() }
    }

    pub(super) fn deadline(&self) -> Instant { self.deadline }
    pub(super) fn listens_for_changes(&self) -> bool { self.listens }

    pub(super) fn dirty(&mut self, now: Instant) {
        if !self.listens { return; }
        self.deadline = self.deadline.min((now + BATCH).max(self.start + MIN_GAP));
        // We already have a refresh queued; more events neither move it nor wake the worker
        // until it has read a snapshot. Pending Windows log events remain in the subscription.
        self.listens = false;
    }

    pub(super) fn source_lost(&mut self) {
        if !self.listens { return; }
        self.listens = false;
        self.deadline = self.deadline.min(self.start + NO_SIGNAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_signal_reconciles_slowly_and_healthy_bursts_coalesce() {
        let now = Instant::now();
        let no_signal = RefreshWindow::new(now, false, None);
        assert!(!no_signal.listens_for_changes());
        assert_eq!(no_signal.deadline(), now + NO_SIGNAL);
        let mut healthy = RefreshWindow::new(now, true, None);
        assert!(healthy.listens_for_changes());
        assert_eq!(healthy.deadline(), now + RECONCILE);
        healthy.dirty(now);
        assert_eq!(healthy.deadline(), now + MIN_GAP);
        for elapsed in 1..750 {
            healthy.dirty(now + Duration::from_millis(elapsed));
        }
        assert!(!healthy.listens_for_changes());
        assert_eq!(healthy.deadline(), now + MIN_GAP);
    }

    #[test]
    fn subscription_failures_back_off_and_drain_failure_does_not_query_immediately() {
        let mut registration = LOG_RETRY;
        let mut now = Instant::now();
        for secs in [30, 60, 120, 240, 300, 300] {
            assert!(registration.is_due(now));
            let next = registration.failed(now);
            assert_eq!(next, now + Duration::from_secs(secs));
            assert!(!registration.is_due(next - Duration::from_millis(1)));
            now = next;
        }
        let mut window = RefreshWindow::new(now, true, None);
        window.source_lost();
        assert!(!window.listens_for_changes());
        assert_eq!(window.deadline(), now + NO_SIGNAL);
    }

    #[test]
    fn backed_off_registration_does_not_delay_independent_snapshot_or_access_check() {
        let mut registration = LOG_RETRY;
        let mut now = Instant::now();
        for _ in 0..4 { now = registration.failed(now); }
        let retry_at = registration.failed(now);
        let mut refreshes = 0;
        while now < retry_at {
            assert!(!registration.is_due(now));
            now = RefreshWindow::new(now, false, None).deadline();
            // Each returned deadline re-checks access before attempting the snapshot.
            refreshes += 1;
        }
        assert_eq!(refreshes, 10);
        assert!(registration.is_due(now));
    }

    #[test]
    fn failed_or_partial_snapshot_cannot_be_retried_early_by_any_event() {
        let mut reads = SNAPSHOT_RETRY;
        let mut now = Instant::now();
        for secs in [10, 20, 40, 60, 60] {
            let next = reads.failed(now);
            assert_eq!(next, now + Duration::from_secs(secs));
            for source_healthy in [false, true] {
                let mut window = RefreshWindow::new(now, source_healthy, Some(next));
                window.dirty(now);
                window.source_lost();
                assert!(!window.listens_for_changes());
                assert_eq!(window.deadline(), next);
            }
            now = next;
        }
        let mut after_success = SNAPSHOT_RETRY;
        assert_eq!(after_success.failed(now), now + Duration::from_secs(10));
    }
}
