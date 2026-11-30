//! Скользящее окно в минуту на ключ (адрес или сессия): 12 интервалов по 5 секунд.
//! Всплеск перестаёт влиять ровно через минуту, а не скачком в начале следующей.

use std::collections::HashMap;
use std::sync::Mutex;

const BUCKETS: usize = 12;
const BUCKET_SECONDS: i64 = 5;
const WINDOW_SECONDS: i64 = BUCKET_SECONDS * BUCKETS as i64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub allowed: bool,
    pub retry_after_seconds: i64,
    pub remaining: i64,
}

struct Counters {
    counts: [i64; BUCKETS],
    slots: [i64; BUCKETS],
    last_seen: i64,
}

#[derive(Default)]
pub struct RateLimiter {
    counters: Mutex<HashMap<String, Counters>>,
    last_cleanup: Mutex<i64>,
}

impl RateLimiter {
    /// Засчитывает один запрос; `now` — unix-секунды (тесты подставляют своё время).
    pub fn allow(&self, key: &str, limit_per_minute: i64, now: i64) -> Decision {
        let slot = now / BUCKET_SECONDS;
        let mut map = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        let c = map.entry(key.to_string()).or_insert_with(|| Counters { counts: [0; BUCKETS], slots: [0; BUCKETS], last_seen: now });
        let index = (slot % BUCKETS as i64) as usize;
        // Интервал принадлежит другому отрезку времени: обнуляем, иначе минутная давность сложится с текущим
        if c.slots[index] != slot {
            c.slots[index] = slot;
            c.counts[index] = 0;
        }
        c.last_seen = now;
        let total: i64 = (0..BUCKETS).filter(|&i| (0..BUCKETS as i64).contains(&(slot - c.slots[i]))).map(|i| c.counts[i]).sum();
        if total >= limit_per_minute {
            let oldest = (0..BUCKETS).filter(|&i| c.counts[i] > 0 && (0..BUCKETS as i64).contains(&(slot - c.slots[i]))).map(|i| c.slots[i]).min();
            let retry = match oldest {
                None => WINDOW_SECONDS as f64,
                Some(o) => (WINDOW_SECONDS as f64 - (now - o * BUCKET_SECONDS) as f64).max(1.0),
            };
            return Decision { allowed: false, retry_after_seconds: retry.ceil() as i64, remaining: 0 };
        }
        c.counts[index] += 1;
        Decision { allowed: true, retry_after_seconds: 0, remaining: (limit_per_minute - total - 1).max(0) }
    }

    /// Забытые ключи вычищаются не чаще раза в минуту.
    pub fn cleanup_expired(&self, now: i64) {
        {
            let mut last = self.last_cleanup.lock().unwrap_or_else(|e| e.into_inner());
            if now - *last < 60 {
                return;
            }
            *last = now;
        }
        let mut map = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, c| now - c.last_seen <= 300);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.counters.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliding_window() {
        let l = RateLimiter::default();
        let t0 = 1_000_000;
        for i in 0..3 {
            let d = l.allow("ip", 3, t0 + i);
            assert!(d.allowed);
            assert_eq!(d.remaining, 2 - i);
        }
        let blocked = l.allow("ip", 3, t0 + 3);
        assert!(!blocked.allowed);
        assert!(blocked.retry_after_seconds >= 1 && blocked.retry_after_seconds <= 60);
        assert!(l.allow("other", 3, t0 + 3).allowed, "у каждого ключа своё ведро");
        assert!(!l.allow("ip", 3, t0 + 30).allowed);
        assert!(l.allow("ip", 3, t0 + 61).allowed, "через минуту окно освобождается");
    }

    #[test]
    fn cleanup_forgets_idle_keys() {
        let l = RateLimiter::default();
        l.allow("a", 10, 100);
        l.cleanup_expired(1000);
        assert_eq!(l.len(), 0);
    }
}
