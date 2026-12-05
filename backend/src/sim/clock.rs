use crate::adapters::foxess::Clock;
use async_trait::async_trait;
use chrono::{DateTime, LocalResult, TimeZone, Utc};
use chrono_tz::Tz;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Shared, deterministic clock for the simulator. `sleep` advances this value
/// so production read-after-write verification needs no wall-clock delay.
#[derive(Clone, Debug)]
pub struct SimClock {
    now_ms: Arc<Mutex<i64>>,
}

impl SimClock {
    pub fn new(now_ms: i64) -> Self {
        Self {
            now_ms: Arc::new(Mutex::new(now_ms)),
        }
    }

    pub fn set_ms(&self, now_ms: i64) {
        *self.now_ms.lock().expect("sim clock lock") = now_ms;
    }

    pub fn advance(&self, duration: Duration) {
        let delta = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
        let mut now = self.now_ms.lock().expect("sim clock lock");
        *now = now.saturating_add(delta);
    }

    pub fn local(&self, timezone: Tz) -> DateTime<Tz> {
        timezone
            .timestamp_millis_opt(self.now_ms())
            .single()
            .unwrap_or_else(|| panic!("simulated timestamp {} is not representable", self.now_ms()))
    }

    pub fn utc(&self) -> DateTime<Utc> {
        match Utc.timestamp_millis_opt(self.now_ms()) {
            LocalResult::Single(value) => value,
            _ => panic!("simulated timestamp {} is not representable", self.now_ms()),
        }
    }
}

#[async_trait]
impl Clock for SimClock {
    fn now_ms(&self) -> i64 {
        *self.now_ms.lock().expect("sim clock lock")
    }

    async fn sleep(&self, duration: Duration) {
        self.advance(duration);
    }
}
