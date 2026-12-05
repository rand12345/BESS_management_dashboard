//! InfluxDB 1.x history store — implements the `HistoryStore` port. Telemetry
//! and alert points are written as line protocol, batched by a background task
//! so the poll loop never blocks on the DB; reads are InfluxQL over HTTP.
use crate::ports::{
    AlertRecord, FieldStats, FlexAuditRecord, HistPoint, HistoryStore, SeriesPoint, SeriesQuery,
};
use reqwest::Client;
use serde::Deserialize;
use std::time::Duration;
use tokio::sync::mpsc;
mod cost_store;
pub mod access_store;

pub struct InfluxStore {
    client: Client,
    base: String, // e.g. http://127.0.0.1:8086
    db: String,   // e.g. bess
    tx: mpsc::UnboundedSender<Option<String>>,
    instance: String,
    access_tx: mpsc::Sender<Option<String>>,
    writers: std::sync::Mutex<Option<[tokio::task::JoinHandle<()>; 2]>>,
}

impl InfluxStore {
    /// Connect (lazily — no I/O here) and start the background batch writer.
    pub fn new(base: impl Into<String>, db: impl Into<String>, instance: impl Into<String>) -> Self {
        let base = base.into();
        let db = db.into();
        let client = Client::builder().connect_timeout(Duration::from_secs(3))
            .build().expect("build InfluxDB HTTP client");
        let (tx, rx) = mpsc::unbounded_channel();
        let history_writer = tokio::spawn(writer(client.clone(), base.clone(), db.clone(), rx));
        let (access_tx, access_writer) = access_store::start_writer(client.clone(), base.clone(), db.clone());
        Self {
            access_tx,
            writers: std::sync::Mutex::new(Some([history_writer, access_writer])),
            client,
            base,
            db,
            tx,
            instance: instance.into(),
        }
    }

    async fn query(&self, q: String) -> Result<Vec<Series>, String> {
        let resp = self
            .client
            .get(format!("{}/query", self.base))
            .query(&[("db", self.db.as_str()), ("q", &q), ("epoch", "ms")])
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        let body = resp.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("influx {status}: {body}"));
        }
        let parsed: InfluxResp = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in parsed.results {
            if let Some(e) = r.error {
                return Err(e);
            }
            out.extend(r.series);
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl HistoryStore for InfluxStore {
    async fn shutdown(&self) -> Result<(), String> {
        let writers = self.writers.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some([history, access]) = writers {
            let _ = self.tx.send(None);
            let _ = self.access_tx.send(None).await;
            tokio::try_join!(history, access).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn cost_ledger_enabled(&self) -> bool { true }
    async fn prepare_cost_ledger(&self) -> Result<(),String> { cost_store::prepare(self).await }
    async fn cost_counters(&self, site: &str, from: i64, to: i64) -> Result<Vec<Vec<crate::domain::cost::CounterRow>>,String> { cost_store::counters(self,site,from,to).await }
    async fn energy_slots(&self, site: &str, from: i64, to: i64) -> Result<Vec<crate::domain::cost::EnergySlot>,String> { cost_store::slots(self,site,from,to).await }
    async fn write_energy_slots(&self, site: &str, slots: &[crate::domain::cost::EnergySlot]) -> Result<(),String> { cost_store::write_slots(self,site,slots).await }
    async fn tariff_rates(&self, site: &str) -> Result<Vec<crate::domain::cost::TariffRate>,String> { cost_store::rates(self,site).await }
    async fn write_tariff_rates(&self, site: &str, rates: &[crate::domain::cost::TariffRate]) -> Result<(),String> { cost_store::write_rates(self,site,rates).await }
    async fn meter2_solar_slots(&self, site: &str, from: i64, to: i64) -> Result<std::collections::BTreeMap<i64, f64>, String> {
        let series = self.query(meter2_slots_influxql(site, &self.instance, from, to)).await?;
        Ok(meter2_slot_totals(&series))
    }
    fn record(&self, p: HistPoint) {
        let _ = self.tx.send(Some(telemetry_line(&p, &self.instance)));
    }

    fn record_alert(&self, a: AlertRecord) {
        let _ = self.tx.send(Some(alert_line(&a, &self.instance)));
    }

    fn record_flex_audit(&self, a: FlexAuditRecord) {
        let _ = self.tx.send(Some(flex_audit_line(&a, &self.instance)));
    }

    async fn series(&self, q: SeriesQuery) -> Result<Vec<SeriesPoint>, String> {
        if q.fields.is_empty() {
            return Ok(vec![]);
        }
        let influxql = series_influxql(&q);
        let series = self.query(influxql).await?;
        let Some(s) = series.into_iter().next() else {
            return Ok(vec![]);
        };
        // Map requested field -> its column index (time is column 0).
        let idx: Vec<Option<usize>> = q
            .fields
            .iter()
            .map(|f| s.columns.iter().position(|c| c == f))
            .collect();
        let t_idx = s.columns.iter().position(|c| c == "time").unwrap_or(0);
        let mut out = Vec::with_capacity(s.values.len());
        for row in &s.values {
            let t = row.get(t_idx).and_then(|v| v.as_i64()).unwrap_or(0);
            let v = idx
                .iter()
                .map(|i| i.and_then(|i| row.get(i)).and_then(|v| v.as_f64()))
                .collect();
            out.push(SeriesPoint { t, v });
        }
        Ok(out)
    }

    async fn daily_counter_totals(
        &self,
        site: &str,
        from_ms: i64,
        to_ms: i64,
        fields: &[&str],
    ) -> Result<std::collections::BTreeMap<String, f64>, String> {
        if fields.is_empty() {
            return Ok(std::collections::BTreeMap::new());
        }
        let series = self
            .query(daily_totals_influxql(site, from_ms, to_ms, fields))
            .await?;
        Ok(daily_totals_from_series(&series, fields))
    }

    async fn stats(
        &self,
        site: &str,
        battery: Option<&str>,
        field: &str,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<FieldStats, String> {
        let influxql = stats_influxql(site, battery, field, from_ms, to_ms);
        let series = self.query(influxql).await?;
        let mut st = FieldStats::default();
        if let Some(s) = series.first() {
            if let Some(row) = s.values.first() {
                let col = |name: &str| {
                    s.columns
                        .iter()
                        .position(|c| c == name)
                        .and_then(|i| row.get(i))
                };
                st.min = col("min").and_then(|v| v.as_f64());
                st.max = col("max").and_then(|v| v.as_f64());
                st.mean = col("mean").and_then(|v| v.as_f64());
                st.last = col("last").and_then(|v| v.as_f64());
                st.count = col("count").and_then(|v| v.as_u64()).unwrap_or(0);
            }
        }
        Ok(st)
    }

    async fn alert_history(
        &self,
        site: Option<&str>,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<Vec<AlertRecord>, String> {
        let mut wh = format!("time >= {from_ms}ms AND time <= {to_ms}ms");
        if let Some(s) = site {
            wh = format!("site='{}' AND {wh}", esc_lit(s));
        }
        let influxql = format!("SELECT * FROM alerts WHERE {wh} ORDER BY time DESC LIMIT 1000");
        let series = self.query(influxql).await?;
        let mut out = Vec::new();
        let Some(s) = series.first() else {
            return Ok(out);
        };
        let col = |name: &str| s.columns.iter().position(|c| c == name);
        let (ci_t, ci_site, ci_dev, ci_code, ci_sev, ci_msg, ci_active) = (
            col("time"),
            col("site"),
            col("device"),
            col("code"),
            col("severity"),
            col("message"),
            col("active"),
        );
        let get_s = |row: &[serde_json::Value], i: Option<usize>| {
            i.and_then(|i| row.get(i))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        for row in &s.values {
            out.push(AlertRecord {
                ts_ms: ci_t
                    .and_then(|i| row.get(i))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0),
                site: get_s(row, ci_site),
                device: get_s(row, ci_dev),
                code: get_s(row, ci_code),
                severity: get_s(row, ci_sev),
                message: get_s(row, ci_msg),
                active: ci_active
                    .and_then(|i| row.get(i))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            });
        }
        Ok(out)
    }
}

// --- background batch writer ------------------------------------------------

async fn writer(client: Client, base: String, db: String, mut rx: mpsc::UnboundedReceiver<Option<String>>) {
    let url = format!("{base}/write");
    let mut buf: Vec<String> = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_millis(800));
    loop {
        tokio::select! {
            line = rx.recv() => match line {
                Some(Some(l)) => {
                    buf.push(l);
                    if buf.len() >= 500 { flush(&client, &url, &db, &mut buf).await; }
                }
                Some(None) => rx.close(),
                None => { flush(&client, &url, &db, &mut buf).await; break; }
            },
            _ = tick.tick() => flush(&client, &url, &db, &mut buf).await,
        }
    }
}

async fn flush(client: &Client, url: &str, db: &str, buf: &mut Vec<String>) {
    if buf.is_empty() {
        return;
    }
    let body = std::mem::take(buf).join("\n");
    match client
        .post(url)
        .query(&[("db", db), ("precision", "ms")])
        .body(body)
        .timeout(Duration::from_secs(3))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => {
            let s = r.status();
            tracing::warn!("influx write {s}: {}", r.text().await.unwrap_or_default());
        }
        Err(e) => tracing::warn!("influx write failed: {e}"),
    }
}

// --- line protocol builders -------------------------------------------------

/// Escape a tag value (spaces, commas, equals).
fn esc_tag(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace(' ', "\\ ")
        .replace(',', "\\,")
        .replace('=', "\\=")
}

/// Escape a line-protocol string field value (inside double quotes).
fn esc_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Quote an InfluxQL identifier, escaping backslashes before double quotes.
fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn series_influxql(q: &SeriesQuery) -> String {
    let sel = q
        .fields
        .iter()
        .map(|f| format!("mean({0}) AS {0}", quote_ident(f)))
        .collect::<Vec<_>>()
        .join(", ");
    let mut wh = format!(
        "site='{}' AND time >= {}ms AND time <= {}ms",
        esc_lit(&q.site),
        q.from_ms,
        q.to_ms
    );
    if let Some(b) = &q.battery {
        wh = format!("battery='{}' AND {wh}", esc_lit(b));
    }
    format!(
        "SELECT {sel} FROM telemetry WHERE {wh} GROUP BY time({}s) fill(none)",
        q.window_s.max(1)
    )
}

fn stats_influxql(site: &str, battery: Option<&str>, field: &str, from_ms: i64, to_ms: i64) -> String {
    let mut wh = format!(
        "site='{}' AND time >= {from_ms}ms AND time <= {to_ms}ms",
        esc_lit(site)
    );
    if let Some(b) = battery {
        wh = format!("battery='{}' AND {wh}", esc_lit(b));
    }
    let field = quote_ident(field);
    format!(
        "SELECT min({field}) AS min, max({field}) AS max, \
         mean({field}) AS mean, last({field}) AS last, \
         count({field}) AS count FROM telemetry WHERE {wh}"
    )
}

/// Escape a string used inside an InfluxQL single-quoted literal.
fn esc_lit(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

/// InfluxQL to sum each inverter's spread (max − min) of the given cumulative
/// counter fields over `[from_ms, to_ms]`. GROUP BY inverter keeps
/// multi-inverter sites summable rather than mixing counters across inverters.
fn daily_totals_influxql(site: &str, from_ms: i64, to_ms: i64, fields: &[&str]) -> String {
    let sel = fields
        .iter()
        .map(|f| {
            if *f == "meterPower2" {
                // Raw meter2 is kW, negative for generation. Night noise is negligible.
                format!("-integral({0}, 1h) AS {0}", quote_ident(f))
            } else {
                format!("spread({0}) AS {0}", quote_ident(f))
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT {sel} FROM telemetry WHERE site='{}' AND time >= {from_ms}ms AND time <= {to_ms}ms GROUP BY inverter",
        esc_lit(site)
    )
}

fn daily_totals_from_series(
    series: &[Series],
    fields: &[&str],
) -> std::collections::BTreeMap<String, f64> {
    // One series per inverter; mixed integral/spread aggregates can occupy
    // separate rows, so find each field independently across all rows.
    let mut totals: std::collections::BTreeMap<String, f64> = std::collections::BTreeMap::new();
    for s in series {
        for field in fields {
            let Some(idx) = s.columns.iter().position(|c| c == field) else {
                continue;
            };
            let Some(value) = s.values.iter().find_map(|row| {
                row.get(idx)
                    .and_then(|v| v.as_f64())
                    .filter(|v| v.is_finite())
            })
            else {
                continue;
            };
            *totals.entry((*field).to_string()).or_insert(0.0) += value;
        }
    }
    // A monotonic lifetime counter never falls within a day; clamp any
    // negative sum (a counter reset or meter2 standby draw) to zero.
    for value in totals.values_mut() {
        if *value < 0.0 {
            *value = 0.0;
        }
    }
    totals
}

/// Cost buckets use the original meter2 history, including before opt-in.
fn meter2_slots_influxql(site: &str, instance: &str, from: i64, to: i64) -> String {
    format!(
        "SELECT -integral(\"meterPower2\", 1h) AS \"solar_kwh\" FROM telemetry WHERE site='{}' AND instance='{}' AND time >= {from}ms AND time < {to}ms GROUP BY inverter,time(30m)",
        esc_lit(site), esc_lit(instance)
    )
}

fn meter2_slot_totals(series: &[Series]) -> std::collections::BTreeMap<i64, f64> {
    let mut totals = std::collections::BTreeMap::new();
    for s in series {
        let (Some(time), Some(power)) = (
            s.columns.iter().position(|c| c == "time"),
            s.columns.iter().position(|c| c == "solar_kwh"),
        ) else {
            continue;
        };
        for row in &s.values {
            if let (Some(t), Some(v)) = (
                row.get(time).and_then(|v| v.as_i64()),
                row.get(power)
                    .and_then(|v| v.as_f64())
                    .filter(|v| v.is_finite()),
            ) {
                *totals.entry(t).or_insert(0.0) += v;
            }
        }
    }
    for value in totals.values_mut() {
        *value = f64::max(*value, 0.0);
    }
    totals
}

/// Field keys are escaped like tag keys, and non-finite values are dropped
/// rather than serialised: either would produce a line Influx cannot parse. It
/// answers 400 and silently drops just the bad lines (a "partial write"), so a
/// malformed point is lost without the write ever looking like a failure.
fn telemetry_line(p: &HistPoint, instance: &str) -> String {
    let mut head = format!(
        "telemetry,instance={},site={},inverter={}",
        esc_tag(instance),
        esc_tag(&p.site),
        esc_tag(&p.inverter)
    );
    if let Some(b) = &p.battery {
        head.push_str(&format!(",battery={}", esc_tag(b)));
    }
    let t = &p.telemetry;
    let mut fields: Vec<String> = Vec::new();
    if let Some(v) = t.pv_power_w.filter(|v| v.is_finite()) {
        fields.push(format!("pv_power_w={v:?}"));
    }
    if let Some(v) = t.battery_soc_pct.filter(|v| v.is_finite()) {
        fields.push(format!("battery_soc_pct={v:?}"));
    }
    if let Some(v) = t.inverter_power_w.filter(|v| v.is_finite()) {
        fields.push(format!("inverter_power_w={v:?}"));
    }
    for (k, v) in &t.extra {
        if v.is_finite() {
            fields.push(format!("{}={v:?}", esc_tag(k)));
        }
    }
    // Text status goes in as string fields under a `status_` prefix, so it can
    // never clash with a numeric field of the same name (Influx would reject
    // the whole point on a field type conflict).
    for (k, v) in &t.status {
        fields.push(format!("status_{}=\"{}\"", esc_tag(k), esc_str(v)));
    }
    fields.push(format!("online={}", p.online));
    format!("{head} {} {}", fields.join(","), p.ts_ms)
}

fn alert_line(a: &AlertRecord, instance: &str) -> String {
    let head = format!(
        "alerts,instance={},site={},device={},code={},severity={}",
        esc_tag(instance),
        esc_tag(&a.site),
        esc_tag(&a.device),
        esc_tag(&a.code),
        esc_tag(&a.severity)
    );
    let msg = a.message.replace('\\', "\\\\").replace('"', "\\\"");
    format!("{head} active={},message=\"{}\" {}", a.active, msg, a.ts_ms)
}

fn flex_audit_line(a: &FlexAuditRecord, instance: &str) -> String {
    let head = format!(
        "flex_audit,instance={},site={},event_code={},action={},outcome={}",
        esc_tag(instance),
        esc_tag(&a.site),
        esc_tag(&a.event_code),
        esc_tag(&a.action),
        esc_tag(&a.outcome)
    );
    let details = a
        .details
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!(
        "{head} dry_run={},details=\"{}\" {}",
        a.dry_run, details, a.ts_ms
    )
}

// --- InfluxQL JSON response shapes ------------------------------------------

#[derive(Deserialize)]
struct InfluxResp {
    #[serde(default)]
    results: Vec<InfluxResult>,
}

#[derive(Deserialize)]
struct InfluxResult {
    #[serde(default)]
    series: Vec<Series>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct Series {
    #[serde(default)]
    tags: std::collections::BTreeMap<String, String>,
    columns: Vec<String>,
    #[serde(default)]
    values: Vec<Vec<serde_json::Value>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Telemetry;
    use std::collections::BTreeMap;

    #[test]
    fn hostile_identifier_stays_quoted_in_series_query() {
        let hostile = "a\\\" FROM telemetry WHERE site='other' --";
        let quoted = r#""a\\\" FROM telemetry WHERE site='other' --""#;
        assert_eq!(quote_ident(hostile), quoted);
        let query = series_influxql(&SeriesQuery {
            site: "safe".into(), battery: Some("pack".into()), fields: vec![hostile.into()],
            from_ms: 1000, to_ms: 2000, window_s: 60,
        });
        assert_eq!(query, format!("SELECT mean({quoted}) AS {quoted} FROM telemetry WHERE battery='pack' AND site='safe' AND time >= 1000ms AND time <= 2000ms GROUP BY time(60s) fill(none)"));
    }

    #[test]
    fn hostile_identifier_stays_quoted_in_spread_and_stats_queries() {
        let hostile = "a\\\" FROM telemetry --";
        let quoted = r#""a\\\" FROM telemetry --""#;
        assert_eq!(daily_totals_influxql("safe", 1, 2, &[hostile]),
            format!("SELECT spread({quoted}) AS {quoted} FROM telemetry WHERE site='safe' AND time >= 1ms AND time <= 2ms GROUP BY inverter"));
        assert_eq!(stats_influxql("safe", None, hostile, 1, 2),
            format!("SELECT min({quoted}) AS min, max({quoted}) AS max, mean({quoted}) AS mean, last({quoted}) AS last, count({quoted}) AS count FROM telemetry WHERE site='safe' AND time >= 1ms AND time <= 2ms"));
    }

    #[test]
    fn influx_literals_escape_backslashes_before_single_quotes() {
        let hostile = "a\\' OR site='other";
        let escaped = r"a\\\' OR site=\'other";
        assert_eq!(esc_lit(hostile), escaped);
        assert_eq!(daily_totals_influxql(hostile, 1, 2, &["generation"]),
            format!("SELECT spread(\"generation\") AS \"generation\" FROM telemetry WHERE site='{escaped}' AND time >= 1ms AND time <= 2ms GROUP BY inverter"));
        let series = series_influxql(&SeriesQuery {
            site: hostile.into(), battery: Some(hostile.into()), fields: vec!["a".into()],
            from_ms: 1, to_ms: 2, window_s: 1,
        });
        assert!(series.contains(&format!("battery='{escaped}' AND site='{escaped}' AND time")));
        assert!(stats_influxql(hostile, Some(hostile), "a", 1, 2)
            .contains(&format!("battery='{escaped}' AND site='{escaped}' AND time")));
    }

    #[test]
    fn telemetry_float_fields_keep_decimal_and_omit_non_finite_values() {
        let point = HistPoint {
            site: "site".into(),
            inverter: "inverter".into(),
            battery: None,
            ts_ms: 1,
            online: true,
            telemetry: Telemetry {
                pv_power_w: Some(1500.0),
                battery_soc_pct: Some(f64::NAN),
                inverter_power_w: Some(f64::INFINITY),
                extra: BTreeMap::from([
                    ("cell_voltage_mv".into(), 3300.0),
                    ("bad".into(), f64::NEG_INFINITY),
                ]),
                status: BTreeMap::new(),
            },
        };

        let line = telemetry_line(&point, "production");
        assert!(line.contains("pv_power_w=1500.0"));
        assert!(line.contains("cell_voltage_mv=3300.0"));
        assert!(!line.contains("battery_soc_pct"));
        assert!(!line.contains("inverter_power_w"));
        assert!(!line.contains("bad="));
    }

    #[test]
    fn telemetry_status_is_written_as_escaped_string_fields() {
        let point = HistPoint {
            site: "s".into(),
            inverter: "i".into(),
            battery: None,
            ts_ms: 1,
            online: true,
            telemetry: Telemetry {
                status: BTreeMap::from([
                    ("currentFault".into(), r#"242 "Meter" \ lost"#.into()),
                    ("runningState".into(), "165".into()),
                ]),
                ..Default::default()
            },
        };
        let line = telemetry_line(&point, "production");
        assert!(line.contains(r#"status_currentFault="242 \"Meter\" \\ lost""#), "{line}");
        assert!(line.contains(r#"status_runningState="165""#), "{line}");
    }

    #[test]
    fn flex_audit_line_keeps_the_decision_details() {
        let line = flex_audit_line(&FlexAuditRecord {
            site: "site one".into(),
            event_code: "FREE,1".into(),
            action: "schedule_write".into(),
            outcome: "dry_run".into(),
            dry_run: true,
            details: "ForceCharge \\\"planned\\\"".into(),
            ts_ms: 42,
        }, "shadow");

        assert!(line.starts_with(
            "flex_audit,instance=shadow,site=site\\ one,event_code=FREE\\,1,action=schedule_write,outcome=dry_run"
        ));
        assert!(line.contains("dry_run=true"));
        assert!(line.ends_with(" 42"));
    }

    /// A field key carrying a space/comma/equals must be escaped, not emitted
    /// raw. Influx answers 400 and drops the offending line as a "partial
    /// write", so an unescaped key loses that point silently.
    #[test]
    fn telemetry_field_keys_are_escaped() {
        let point = HistPoint {
            site: "s".into(),
            inverter: "i".into(),
            battery: None,
            ts_ms: 1,
            online: true,
            telemetry: Telemetry {
                extra: BTreeMap::from([("cell mv,max=peak".into(), 3300.0)]),
                ..Default::default()
            },
        };

        let line = telemetry_line(&point, "production");

        assert!(line.contains(r"cell\ mv\,max\=peak=3300.0"), "{line}");
    }

    #[test]
    fn daily_totals_influxql_builds_grouped_spread_query() {
        let q = daily_totals_influxql("ac me", 1000, 2000, &["generation", "gridConsumption"]);
        assert!(q.contains(r#"spread("generation") AS "generation""#), "{q}");
        assert!(q.contains(r#"spread("gridConsumption") AS "gridConsumption""#), "{q}");
        assert!(q.contains("FROM telemetry WHERE site='ac me'"), "{q}");
        assert!(q.contains("time >= 1000ms AND time <= 2000ms"), "{q}");
        assert!(q.ends_with("GROUP BY inverter"), "{q}");
    }

    // InfluxDB 1.12.4 can return integral and spread values in separate rows.
    const SPLIT_TOTALS: &str = r#"{"results":[{"statement_id":0,"series":[{"name":"telemetry","tags":{"inverter":"site-c-foxess"},"columns":["time","gridConsumption","meterPower2","generation"],"values":[["1970-01-01T00:00:00Z",null,3.162906976944443,null],["2026-11-22T00:00:00Z",9.199999999998909,null,1.6999999999989086]]}]}]}"#;

    #[test]
    fn daily_totals_from_series_reads_split_production_rows() {
        let response: InfluxResp = serde_json::from_str(SPLIT_TOTALS).unwrap();
        let totals = daily_totals_from_series(
            &response.results[0].series,
            &["gridConsumption", "meterPower2", "generation"],
        );
        assert_eq!(totals.len(), 3);
        assert!((totals["gridConsumption"] - 9.2).abs() < 1e-10);
        assert!((totals["meterPower2"] - 3.162906976944443).abs() < 1e-12);
        assert!((totals["generation"] - 1.7).abs() < 1e-10);
    }

    #[test]
    fn daily_totals_from_series_sums_two_inverters_with_split_rows() {
        let mut response: InfluxResp = serde_json::from_str(SPLIT_TOTALS).unwrap();
        // Different column and row ordering on the second inverter.
        response.results[0].series.push(serde_json::from_value(serde_json::json!({
            "tags": {"inverter": "second-inverter"},
            "columns": ["time", "generation", "gridConsumption", "meterPower2"],
            "values": [["2026-11-22T00:00:00Z", 2.3, 0.8, null],
                       ["1970-01-01T00:00:00Z", null, null, 1.5]]
        })).unwrap());
        let totals = daily_totals_from_series(
            &response.results[0].series,
            &["gridConsumption", "meterPower2", "generation"],
        );
        assert_eq!(totals.len(), 3);
        assert!((totals["gridConsumption"] - 10.0).abs() < 1e-10);
        assert!((totals["meterPower2"] - 4.662906976944443).abs() < 1e-12);
        assert!((totals["generation"] - 4.0).abs() < 1e-10);
    }

    #[test]
    fn daily_totals_from_series_uses_first_numeric_value_and_clamps_after_summing() {
        let series: Vec<Series> = serde_json::from_value(serde_json::json!([
            {"columns": ["time", "meterPower2", "generation", "missing"],
             "values": [[0], [1, null, null, null], [2, "invalid", "invalid"],
                        [3, -2.0, -4.0], [4, 100.0, 100.0]]},
            {"columns": ["time", "meterPower2"], "values": [[0, 1.0]]},
            {"columns": ["time", "generation"], "values": []}
        ])).unwrap();
        let fields = &["meterPower2", "generation", "missing", "absent"];
        let totals = daily_totals_from_series(&series, fields);
        assert_eq!(totals, BTreeMap::from([
            ("meterPower2".into(), 0.0), ("generation".into(), 0.0),
        ]));
        assert!(daily_totals_from_series(&[], fields).is_empty());
        assert!(daily_totals_from_series(&series, &[]).is_empty());
    }

    #[test]
    fn meter2_integral_queries_and_grouped_totals() {
        let q = daily_totals_influxql("ac me", 1000, 2000, &["meterPower2", "generation"]);
        assert!(
            q.contains(r#"-integral("meterPower2", 1h) AS "meterPower2""#),
            "{q}"
        );
        assert!(q.contains(r#"spread("generation") AS "generation""#), "{q}");
        assert!(!q.contains("PVEnergyTotal"));
        assert!(q.ends_with("GROUP BY inverter"));
        assert!(q.contains("time >= 1000ms AND time <= 2000ms"));
        let q = meter2_slots_influxql("a'b", "production", 1000, 2000);
        assert!(
            q.contains(r#"-integral("meterPower2", 1h) AS "solar_kwh""#),
            "{q}"
        );
        assert!(q.contains("instance='production'"));
        assert!(q.contains("time >= 1000ms AND time < 2000ms"));
        assert!(q.ends_with("GROUP BY inverter,time(30m)"));
        let series: Vec<Series> = serde_json::from_value(serde_json::json!([
            {"columns":["time","solar_kwh"],"values":[[0,0.64],[1800000,-0.001]]},
            {"columns":["time","solar_kwh"],"values":[[0,0.5],[1800000,null]]}
        ]))
        .unwrap();
        let totals = meter2_slot_totals(&series);
        assert!((totals[&0] - 1.14).abs() < 1e-12);
        assert_eq!(totals[&1_800_000], 0.0);
    }

    /// Ingestion check against a live influxd. Ignored by default because
    /// it needs a server on 127.0.0.1:8086; run with `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn records_a_point_and_reads_it_back() {
        const BASE: &str = "http://127.0.0.1:8086";
        const DB: &str = "bess_ittest";
        let http = reqwest::Client::new();
        // Influx reports query errors inside a 200 body, so checking only the
        // transport result would let a failed CREATE pass silently and surface
        // later as an unexplained "no points landed".
        let q = async |sql: String| -> String {
            let body = http
                .post(format!("{BASE}/query"))
                .query(&[("q", &sql)])
                .send()
                .await
                .expect("influxd reachable")
                .text()
                .await
                .expect("response body");
            assert!(!body.contains("\"error\""), "{sql} failed: {body}");
            body
        };
        q(format!("DROP DATABASE {DB}")).await;
        q(format!("CREATE DATABASE {DB}")).await;

        let store = InfluxStore::new(BASE, DB, "production");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        store.record(HistPoint {
            site: "it-site".into(),
            inverter: "it-inv".into(),
            battery: Some("it-bat".into()),
            ts_ms: now,
            online: true,
            telemetry: Telemetry {
                battery_soc_pct: Some(42.0),
                ..Default::default()
            },
        });

        // The writer flushes on an 800 ms tick; give it two.
        tokio::time::sleep(Duration::from_millis(1_800)).await;

        let stats = store
            .stats(
                "it-site",
                Some("it-bat"),
                "battery_soc_pct",
                now - 60_000,
                now + 60_000,
            )
            .await
            .expect("stats query");
        assert_eq!(stats.count, 1, "point should have landed");
        assert_eq!(stats.last, Some(42.0));

        let series = store
            .series(SeriesQuery {
                site: "it-site".into(),
                battery: Some("it-bat".into()),
                fields: vec!["battery_soc_pct".into()],
                from_ms: now - 60_000,
                to_ms: now + 60_000,
                window_s: 1,
            })
            .await
            .expect("series query");
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].v, vec![Some(42.0)]);

        q(format!("DROP DATABASE {DB}")).await;
    }
}
