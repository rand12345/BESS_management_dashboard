//! Bounded request-local observations; database I/O belongs to the AccessLog adapter.
use crate::ports::{AccessLog, SeenRecord, SignInRecord};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
pub const DAY: i64 = 86_400_000;
const FIVE_MIN: i64 = 300_000;
#[derive(Default)]
struct UserState {
    sessions: BTreeMap<i64, i64>,
    fallback: Option<i64>,
    seen: Option<SeenRecord>,
    persisted: Option<i64>,
}
pub struct AccessTracker {
    pub store: Arc<dyn AccessLog>,
    users: Mutex<BTreeMap<String, UserState>>,
}
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
pub fn sanitise(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}
impl AccessTracker {
    pub fn new(store: Arc<dyn AccessLog>) -> Self {
        Self {
            store,
            users: Mutex::new(BTreeMap::new()),
        }
    }
    pub async fn seed(&self, now: i64) -> Result<(), String> {
        // Startup reads are independent of the API display limit.
        let events = self.store.sign_ins(now - 30 * DAY, now, usize::MAX).await?;
        let mut users = self.users.lock().unwrap_or_else(|e| e.into_inner());
        for e in events {
            if !users.contains_key(&e.email) && users.len() >= 1000 {
                continue;
            }
            let user = users.entry(e.email).or_default();
            if let Some(key) = e.session_ms {
                if user.sessions.len() < 10_000 {
                    user.sessions.insert(key, e.time_ms);
                }
            } else {
                user.fallback = Some(user.fallback.unwrap_or(0).max(e.time_ms));
            }
        }
        Ok(())
    }
    pub fn observe(&self, e: SignInRecord) {
        // try_lock keeps request handling independent of concurrent admin reads.
        let Ok(mut users) = self.users.try_lock() else {
            return;
        };
        if !users.contains_key(&e.email) && users.len() >= 1000 {
            return;
        }
        let user = users.entry(e.email.clone()).or_default();
        user.sessions
            .retain(|_, time| *time >= e.time_ms - 30 * DAY);
        let fresh = if let Some(key) = e.session_ms {
            // Bound sessions too, even for a malicious issuer/dev caller.
            if user.sessions.contains_key(&key) || user.sessions.len() >= 10_000 {
                false
            } else {
                user.sessions.insert(key, e.time_ms);
                true
            }
        } else if user.fallback.is_none_or(|last| e.time_ms - last >= DAY / 2) {
            user.fallback = Some(e.time_ms);
            true
        } else {
            false
        };
        if fresh {
            self.store.record_sign_in(e.clone());
        }
        if e.outcome.starts_with("ok") {
            Self::touch_user(
                &*self.store,
                user,
                SeenRecord {
                    time_ms: e.time_ms,
                    email: e.email,
                    ip: e.ip,
                    country: e.country,
                },
            );
        }
    }
    fn touch_user(store: &dyn AccessLog, user: &mut UserState, seen: SeenRecord) {
        if user
            .seen
            .as_ref()
            .is_some_and(|old| old.time_ms > seen.time_ms)
        {
            return;
        }
        if user
            .persisted
            .is_none_or(|last| seen.time_ms - last >= FIVE_MIN)
        {
            user.persisted = Some(seen.time_ms);
            store.record_seen(seen.clone());
        }
        user.seen = Some(seen);
    }
    pub fn touch(&self, seen: SeenRecord) {
        let Ok(mut users) = self.users.try_lock() else {
            return;
        };
        if let Some(user) = users.get_mut(&seen.email) {
            Self::touch_user(&*self.store, user, seen);
        }
    }
    pub async fn last_seen(&self) -> Result<Vec<SeenRecord>, String> {
        let mut rows: BTreeMap<String, SeenRecord> = BTreeMap::new();
        for s in self.store.last_seen().await? {
            if rows.get(&s.email).is_none_or(|old| old.time_ms < s.time_ms) {
                rows.insert(s.email.clone(), s);
            }
        }
        let users = self.users.lock().unwrap_or_else(|e| e.into_inner());
        for user in users.values() {
            if let Some(s) = &user.seen {
                if rows.get(&s.email).is_none_or(|old| old.time_ms < s.time_ms) {
                    rows.insert(s.email.clone(), s.clone());
                }
            }
        }
        Ok(rows.into_values().collect())
    }
}
#[cfg(test)]
#[derive(Default)]
pub struct MemoryAccessLog {
    pub events: Mutex<Vec<SignInRecord>>,
    pub seen: Mutex<Vec<SeenRecord>>,
}
#[cfg(test)]
#[async_trait::async_trait]
impl AccessLog for MemoryAccessLog {
    fn record_sign_in(&self, e: SignInRecord) {
        self.events.lock().unwrap().push(e);
    }
    fn record_seen(&self, s: SeenRecord) {
        self.seen.lock().unwrap().push(s);
    }
    async fn sign_ins(
        &self,
        from: i64,
        to: i64,
        limit: usize,
    ) -> Result<Vec<SignInRecord>, String> {
        let mut rows: Vec<_> = self
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.time_ms >= from && e.time_ms <= to)
            .cloned()
            .collect();
        rows.sort_by_key(|e| std::cmp::Reverse(e.time_ms));
        rows.truncate(limit);
        Ok(rows)
    }
    async fn last_seen(&self) -> Result<Vec<SeenRecord>, String> {
        Ok(self.seen.lock().unwrap().clone())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn event(time: i64, session: Option<i64>) -> SignInRecord {
        SignInRecord {
            time_ms: time,
            email: "a@b".into(),
            outcome: "ok".into(),
            ip: "ip".into(),
            country: "GB".into(),
            user_agent: String::new(),
            session_ms: session,
        }
    }
    #[tokio::test]
    async fn dedupe_restart_and_new_session() {
        let store = Arc::new(MemoryAccessLog::default());
        let t = AccessTracker::new(store.clone());
        t.observe(event(DAY, Some(1)));
        t.observe(event(DAY + 1, Some(1)));
        t.observe(event(DAY + 2, Some(2)));
        assert_eq!(store.events.lock().unwrap().len(), 2);
        let t = AccessTracker::new(store.clone());
        t.seed(DAY + 3).await.unwrap();
        t.observe(event(DAY + 4, Some(2)));
        assert_eq!(store.events.lock().unwrap().len(), 2);
    }
    #[test]
    fn seen_throttled_and_fallback_expires() {
        let store = Arc::new(MemoryAccessLog::default());
        let t = AccessTracker::new(store.clone());
        for time in [DAY, DAY + 60_000, DAY + 360_000] {
            t.observe(event(time, None));
        }
        assert_eq!(store.seen.lock().unwrap().len(), 2);
        assert_eq!(store.events.lock().unwrap().len(), 1);
        t.observe(event(DAY + DAY / 2, None));
        assert_eq!(store.events.lock().unwrap().len(), 2);
    }
    #[test]
    fn headers_strip_controls_and_cap_unicode_chars() {
        assert_eq!(sanitise("a\r\nb\tc\0d", 3), "abc");
        assert_eq!(sanitise(&"é".repeat(250), 200).chars().count(), 200);
    }
    #[tokio::test]
    async fn last_seen_memory_wins_and_distinct_emails_are_bounded() {
        let store = Arc::new(MemoryAccessLog::default());
        let t = AccessTracker::new(store.clone());
        t.observe(event(DAY, Some(1)));
        t.observe(event(DAY + 60_000, Some(1)));
        assert_eq!(t.last_seen().await.unwrap()[0].time_ms, DAY + 60_000);
        for i in 0..1100 {
            let mut e = event(DAY, Some(1));
            e.email = format!("{i}@x");
            t.observe(e);
        }
        assert_eq!(t.users.lock().unwrap().len(), 1000);
        assert_eq!(store.events.lock().unwrap().len(), 1000);
    }
    #[test]
    fn sessions_older_than_thirty_days_are_pruned() {
        let store = Arc::new(MemoryAccessLog::default());
        let t = AccessTracker::new(store);
        t.observe(event(DAY, Some(1)));
        t.observe(event(32 * DAY, Some(2)));
        let users = t.users.lock().unwrap();
        assert_eq!(users["a@b"].sessions.len(), 1);
    }
}
