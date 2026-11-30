//! In-process liveness, no Telegram/user content or credentials.
use serde_json::{json, Value};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

pub struct Diagnostics {
    started: Instant,
    expected_polling: bool,
    last_poll_ms: AtomicU64,
    failures: AtomicU64,
}
impl Diagnostics {
    pub fn new(expected_polling: bool) -> Self {
        Self { started: Instant::now(), expected_polling, last_poll_ms: AtomicU64::new(0), failures: AtomicU64::new(0) }
    }
    pub fn poll_ok(&self) {
        self.last_poll_ms.store(self.started.elapsed().as_millis() as u64 + 1, Ordering::Relaxed);
        self.failures.store(0, Ordering::Relaxed);
    }
    pub fn poll_failed(&self) {
        self.failures.fetch_add(1, Ordering::Relaxed);
    }
    pub fn snapshot(&self) -> Value {
        self.snapshot_at(self.started.elapsed().as_millis() as u64)
    }
    fn snapshot_at(&self, elapsed: u64) -> Value {
        let last = self.last_poll_ms.load(Ordering::Relaxed);
        let age = last.checked_sub(1).map(|last| elapsed.saturating_sub(last));
        let state = if !self.expected_polling {
            "disabled"
        } else if age.is_some_and(|age| age <= 90_000) {
            "healthy"
        } else if elapsed <= 90_000 {
            "starting"
        } else {
            "stale"
        };
        json!({"uptimeSeconds":elapsed/1000,"telegramPolling":{"state":state,"lastSuccessAgeMs":age,"consecutiveFailures":self.failures.load(Ordering::Relaxed)}})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configured_bot_is_not_mistaken_for_live_polling() {
        let d = Diagnostics::new(true);
        assert_eq!(d.snapshot_at(0)["telegramPolling"]["state"], "starting");
        assert_eq!(d.snapshot_at(91_000)["telegramPolling"]["state"], "stale");
        d.poll_ok();
        assert_eq!(d.snapshot()["telegramPolling"]["state"], "healthy");
        d.poll_failed();
        assert_eq!(d.snapshot()["telegramPolling"]["consecutiveFailures"], 1);
        d.poll_ok();
        assert_eq!(d.snapshot()["telegramPolling"]["consecutiveFailures"], 0);
        assert_eq!(Diagnostics::new(false).snapshot_at(999_000)["telegramPolling"]["state"], "disabled");
    }
}
