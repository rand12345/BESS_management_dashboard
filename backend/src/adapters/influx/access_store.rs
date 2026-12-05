//! One-year audit retention, independent of telemetry's default policy.
use super::{esc_str, esc_tag, InfluxResp, InfluxStore, Series};
use crate::ports::{AccessLog, SeenRecord, SignInRecord};
use std::sync::atomic::{AtomicI64, Ordering};
static LAST_WARN: AtomicI64 = AtomicI64::new(0);
pub fn warn_storage() {
    let now = crate::adapters::access_tracker::now_ms();
    let last = LAST_WARN.load(Ordering::Relaxed);
    if now - last >= 60_000
        && LAST_WARN
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        tracing::warn!("access audit storage unavailable or queue full");
    }
}
pub async fn prepare(store: &InfluxStore) -> Result<(), String> {
    let db = store.db.replace('\\', "\\\\").replace('"', "\\\"");
    let rows = store
        .query(format!("SHOW RETENTION POLICIES ON \"{db}\""))
        .await?;
    if rows.iter().any(|s| {
        s.columns.iter().position(|c| c == "name").is_some_and(|i| {
            s.values
                .iter()
                .any(|r| r.get(i).and_then(|v| v.as_str()) == Some("audit_1y"))
        })
    }) {
        return Ok(());
    }
    let response = store
        .client
        .post(format!("{}/query", store.base))
        .form(&[
            ("db", store.db.clone()),
            (
                "q",
                format!(
                    "CREATE RETENTION POLICY \"audit_1y\" ON \"{db}\" DURATION 365d REPLICATION 1"
                ),
            ),
        ])
        .send()
        .await
        .map_err(|_| "audit retention creation failed")?;
    if !response.status().is_success() {
        return Err("audit retention creation failed".into());
    }
    let parsed: InfluxResp = response
        .json()
        .await
        .map_err(|_| "audit retention response invalid")?;
    if parsed.results.iter().any(|r| r.error.is_some()) {
        return Err("audit retention creation failed".into());
    }
    Ok(())
}
pub fn start_writer(
    client: reqwest::Client,
    base: String,
    db: String,
) -> (tokio::sync::mpsc::Sender<Option<String>>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<String>>(2048);
    let writer = tokio::spawn(async move {
        let mut batch = Vec::with_capacity(500);
        while rx.recv_many(&mut batch, 500).await != 0 {
            let mut lines = Vec::with_capacity(batch.len());
            for command in batch.drain(..) {
                if let Some(line) = command {
                    lines.push(line);
                } else {
                    rx.close();
                }
            }
            if lines.is_empty() {
                continue;
            }
            let result = client
                .post(format!("{base}/write"))
                .query(&[("db", db.as_str()), ("rp", "audit_1y"), ("precision", "ms")])
                .body(lines.join("\n"))
                .timeout(std::time::Duration::from_secs(3))
                .send()
                .await;
            if !result.is_ok_and(|r| r.status().is_success()) {
                warn_storage();
            }
        }
    });
    (tx, writer)
}

fn sign_in_line(e: &SignInRecord) -> String {
    let session = e
        .session_ms
        .map(|v| format!(",session_ms={v}i"))
        .unwrap_or_default();
    format!(
        "user_sign_in,email={},outcome={} ip=\"{}\",country=\"{}\",user_agent=\"{}\"{} {}",
        esc_tag(&e.email),
        esc_tag(&e.outcome),
        esc_str(&e.ip),
        esc_str(&e.country),
        esc_str(&e.user_agent),
        session,
        e.time_ms
    )
}
fn seen_line(s: &SeenRecord) -> String {
    // An explicit field preserves the timestamp with Influx's multi-field last(*),
    // whose synthetic time column is zero on some Influx 1.x versions.
    format!(
        "user_seen,email={} ip=\"{}\",country=\"{}\",seen_ms={}i {}",
        esc_tag(&s.email),
        esc_str(&s.ip),
        esc_str(&s.country),
        s.time_ms,
        s.time_ms
    )
}
fn value<'a>(s: &Series, row: &'a [serde_json::Value], col: &str) -> Option<&'a serde_json::Value> {
    s.columns
        .iter()
        .position(|c| c == col)
        .and_then(|i| row.get(i))
}
fn string(s: &Series, row: &[serde_json::Value], col: &str) -> String {
    value(s, row, col)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned()
}
#[async_trait::async_trait]
impl AccessLog for InfluxStore {
    fn record_sign_in(&self, e: SignInRecord) {
        if self.access_tx.try_send(Some(sign_in_line(&e))).is_err() {
            warn_storage();
        }
    }
    fn record_seen(&self, s: SeenRecord) {
        if self.access_tx.try_send(Some(seen_line(&s))).is_err() {
            warn_storage();
        }
    }
    async fn sign_ins(
        &self,
        from: i64,
        to: i64,
        limit: usize,
    ) -> Result<Vec<SignInRecord>, String> {
        let bound = if limit == usize::MAX {
            String::new()
        } else {
            format!(" LIMIT {limit}")
        };
        let rows = self.query(format!("SELECT * FROM \"audit_1y\".\"user_sign_in\" WHERE time >= {from}ms AND time <= {to}ms ORDER BY time DESC{bound}")).await?;
        let mut out = Vec::new();
        for s in rows {
            for row in &s.values {
                out.push(SignInRecord {
                    time_ms: value(&s, row, "time")
                        .and_then(|v| v.as_i64())
                        .ok_or("audit time missing")?,
                    email: string(&s, row, "email"),
                    outcome: string(&s, row, "outcome"),
                    ip: string(&s, row, "ip"),
                    country: string(&s, row, "country"),
                    user_agent: string(&s, row, "user_agent"),
                    session_ms: value(&s, row, "session_ms").and_then(|v| v.as_i64()),
                });
            }
        }
        out.sort_by_key(|e| std::cmp::Reverse(e.time_ms));
        out.truncate(limit);
        Ok(out)
    }
    async fn last_seen(&self) -> Result<Vec<SeenRecord>, String> {
        let rows = self
            .query("SELECT last(*) FROM \"audit_1y\".\"user_seen\" GROUP BY email".into())
            .await?;
        let mut out = Vec::new();
        for s in rows {
            for row in &s.values {
                out.push(SeenRecord {
                    time_ms: value(&s, row, "last_seen_ms")
                        .and_then(|v| v.as_i64())
                        .ok_or("audit seen time missing")?,
                    email: s.tags.get("email").cloned().unwrap_or_default(),
                    ip: string(&s, row, "last_ip"),
                    country: string(&s, row, "last_country"),
                });
            }
        }
        Ok(out)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn line_protocol_escaping() {
        let e = SignInRecord {
            time_ms: 123,
            email: "a, b=\"@x".into(),
            outcome: "ok".into(),
            ip: String::new(),
            country: String::new(),
            user_agent: "Browser, os=\"x\" \\".into(),
            session_ms: Some(42),
        };
        let line = sign_in_line(&e);
        assert!(line.contains(r#"email=a\,\ b\="@x,outcome=ok"#));
        assert!(line.contains(r#"user_agent="Browser, os=\"x\" \\""#));
        assert!(line.ends_with(",session_ms=42i 123"));
    }
}
