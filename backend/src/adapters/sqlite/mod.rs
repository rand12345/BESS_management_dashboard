//! Embedded history. The writer owns its connection on a dedicated thread;
//! readers use independent read-only connections so WAL allows concurrent I/O.
use super::access_tracker::{now_ms, DAY};
use crate::domain::cost::{CounterRow, EnergySlot, TariffRate};
use crate::ports::*;
use rusqlite::{params, Connection, OpenFlags, Row, Transaction};
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub mod backup;
mod queries;

#[cfg(test)]
mod tests;

type Result<T> = anyhow::Result<T>;
type WriteJob = Box<dyn FnOnce(&mut Connection) + Send>;
const QUEUE_SIZE: usize = 8192;
const BATCH_SIZE: usize = 512;
const MIGRATIONS: &[&str] = &[
    include_str!("schema.sql"),
    include_str!("minute_rollups.sql"),
];

enum Sample {
    Telemetry(HistPoint),
    Alert(AlertRecord),
    FlexAudit(FlexAuditRecord),
    SignIn(SignInRecord),
    Seen(SeenRecord),
}

enum Command {
    Sample(Sample),
    Transaction(WriteJob),
    Prune,
    Shutdown(oneshot::Sender<()>),
}

pub struct SqliteStore {
    path: PathBuf,
    instance: String,
    writes: mpsc::Sender<Command>,
    last_drop_warning: AtomicI64,
}

impl SqliteStore {
    pub async fn open(path: PathBuf, instance: &str, retention_days: u32) -> Result<Self> {
        let db_path = path.clone();
        let connection = tokio::task::spawn_blocking(move || {
            if let Some(parent) = db_path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            let mut connection = Connection::open(db_path)?;
            connection.busy_timeout(Duration::from_secs(3))?;
            let mode: String = connection.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
            anyhow::ensure!(
                mode.eq_ignore_ascii_case("wal"),
                "SQLite WAL could not be enabled"
            );
            connection.pragma_update(None, "synchronous", "NORMAL")?;
            migrate(&mut connection)?;
            Ok::<_, anyhow::Error>(connection)
        })
        .await??;
        let (writes, rx) = mpsc::channel(QUEUE_SIZE);
        let writer_instance = instance.to_owned();
        std::thread::Builder::new()
            .name("bess-sqlite-writer".into())
            .spawn(move || writer(connection, rx, &writer_instance, retention_days))?;
        let prune = writes.downgrade();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60 * 60));
            loop {
                tick.tick().await;
                let Some(sender) = prune.upgrade() else { break };
                if sender.send(Command::Prune).await.is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            path,
            instance: instance.into(),
            writes,
            last_drop_warning: AtomicI64::new(0),
        })
    }

    fn enqueue(&self, sample: Sample) {
        if let Err(mpsc::error::TrySendError::Full(_)) =
            self.writes.try_send(Command::Sample(sample))
        {
            let now = now_ms();
            let previous = self.last_drop_warning.load(Ordering::Relaxed);
            if now - previous >= 60_000
                && self
                    .last_drop_warning
                    .compare_exchange(previous, now, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
            {
                tracing::warn!("SQLite history queue full. Samples may be dropped.");
            }
        }
    }

    async fn read<T: Send + 'static>(
        &self,
        query: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> std::result::Result<T, String> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || -> Result<T> {
            let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            connection.busy_timeout(Duration::from_secs(3))?;
            let tx = connection.unchecked_transaction()?;
            let result = query(&tx)?;
            tx.commit()?;
            Ok(result)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
    }

    #[cfg(test)]
    pub(crate) async fn test_flush(&self) {
        self.transaction(|_| Ok(())).await.unwrap();
    }

    async fn transaction(
        &self,
        write: impl FnOnce(&Transaction<'_>) -> Result<()> + Send + 'static,
    ) -> std::result::Result<(), String> {
        let (done, wait) = oneshot::channel();
        let job = Box::new(move |connection: &mut Connection| {
            let result = (|| {
                let tx = connection.transaction()?;
                write(&tx)?;
                tx.commit()?;
                Ok(())
            })();
            let _ = done.send(result.map_err(|e: anyhow::Error| e.to_string()));
        });
        self.writes
            .send(Command::Transaction(job))
            .await
            .map_err(|_| "SQLite writer stopped")?;
        wait.await.map_err(|_| "SQLite writer stopped")?
    }
}

fn migrate(connection: &mut Connection) -> Result<()> {
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL)")?;
    let version = usize::try_from(tx.query_row(
        "SELECT coalesce(max(version), 0) FROM schema_version",
        [],
        |r| r.get::<_, i64>(0),
    )?)?;
    anyhow::ensure!(
        version <= MIGRATIONS.len(),
        "SQLite history schema version {version} is newer than this binary"
    );
    for (i, migration) in MIGRATIONS.iter().enumerate().skip(version) {
        tx.execute_batch(migration)?;
        tx.execute("INSERT INTO schema_version VALUES (?1)", [i as i64 + 1])?;
    }
    tx.commit()?;
    Ok(())
}

fn writer(mut connection: Connection, mut rx: mpsc::Receiver<Command>, instance: &str, days: u32) {
    let mut next = rx.blocking_recv();
    let mut shutdown = Vec::new();
    let mut prune_at = None;
    while let Some(command) = next.take() {
        match command {
            Command::Sample(first) => {
                let result = (|| -> Result<()> {
                    let tx = connection.transaction()?;
                    store_sample(&tx, instance, first)?;
                    for _ in 1..BATCH_SIZE {
                        match rx.try_recv() {
                            Ok(Command::Sample(sample)) => store_sample(&tx, instance, sample)?,
                            Ok(other) => {
                                next = Some(other);
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    tx.commit()?;
                    Ok(())
                })();
                if let Err(error) = result {
                    tracing::error!(%error, "SQLite history batch failed");
                }
            }
            Command::Transaction(write) => write(&mut connection),
            Command::Prune => prune_at = Some(now_ms()),
            Command::Shutdown(done) => {
                rx.close();
                prune_at = None;
                shutdown.push(done);
            }
        }
        if next.is_none() {
            next = rx.try_recv().ok();
        }
        if shutdown.is_empty() && !matches!(next, Some(Command::Shutdown(_))) {
            if let Some(now) = prune_at {
                match prune(&connection, now, days) {
                    Ok(true) if next.is_none() => next = Some(Command::Prune),
                    Ok(true) => {}
                    Ok(false) => prune_at = None,
                    Err(error) => {
                        prune_at = None;
                        tracing::error!(%error, "SQLite history retention failed");
                    }
                }
            }
        }
        if next.is_none() {
            next = rx.blocking_recv();
        }
    }
    drop(connection);
    for done in shutdown {
        let _ = done.send(());
    }
}

fn prune(connection: &Connection, now: i64, retention_days: u32) -> Result<bool> {
    const LIMIT: i64 = 10_000;
    let cutoff = now - i64::from(retention_days) * DAY;
    let mut more = false;
    // A prune pass yields to queued writes after bounded delete transactions.
    for (table, keys) in [
        ("telemetry", "site,ts_ms,inverter,battery,instance"),
        ("alerts", "ts_ms,site,device,code,severity,instance"),
        (
            "flex_audit",
            "ts_ms,site,event_code,action,outcome,instance",
        ),
        ("sign_ins", "ts_ms,email,outcome"),
        ("seen", "email"),
    ] {
        let cutoff = if matches!(table, "sign_ins" | "seen") {
            now - 365 * DAY
        } else {
            cutoff
        };
        let deleted = connection.execute(
            &format!(
                "DELETE FROM {table} WHERE ({keys}) IN (
                SELECT {keys} FROM {table} WHERE ts_ms < ?1 ORDER BY ts_ms LIMIT ?2
            )"
            ),
            params![cutoff, LIMIT],
        )?;
        more |= deleted == LIMIT as usize;
    }
    Ok(more)
}

fn store_sample(tx: &Transaction<'_>, instance: &str, sample: Sample) -> Result<()> {
    match sample {
        Sample::Telemetry(p) => {
            let t = p.telemetry;
            let mut fields = t.extra;
            fields.retain(|_, value| value.is_finite());
            for (field, value) in [
                ("pv_power_w", t.pv_power_w),
                ("battery_soc_pct", t.battery_soc_pct),
                ("inverter_power_w", t.inverter_power_w),
            ] {
                if let Some(value) = value.filter(|v| v.is_finite()) {
                    fields.entry(field.into()).or_insert(value);
                }
            }
            tx.prepare_cached(
                "INSERT INTO telemetry VALUES (?1,?2,?3,?4,?5,jsonb(?6),jsonb(?7),?8)
                 ON CONFLICT DO UPDATE SET fields=jsonb_patch(fields, excluded.fields),
                    status=jsonb_patch(status, excluded.status), online=excluded.online",
            )?
            .execute(params![
                p.site,
                p.ts_ms,
                p.inverter,
                p.battery.unwrap_or_default(),
                instance,
                serde_json::to_string(&fields)?,
                serde_json::to_string(&t.status)?,
                p.online
            ])?;
        }
        Sample::Alert(a) => {
            tx.prepare_cached("INSERT OR REPLACE INTO alerts VALUES (?1,?2,?3,?4,?5,?6,?7)")?
                .execute(params![
                    a.ts_ms,
                    a.site,
                    a.device,
                    a.code,
                    a.severity,
                    instance,
                    serde_json::to_string(&a)?
                ])?;
        }
        Sample::FlexAudit(a) => {
            tx.prepare_cached("INSERT OR REPLACE INTO flex_audit VALUES (?1,?2,?3,?4,?5,?6,?7)")?
                .execute(params![
                    a.ts_ms,
                    a.site,
                    a.event_code,
                    a.action,
                    a.outcome,
                    instance,
                    serde_json::to_string(&a)?
                ])?;
        }
        Sample::SignIn(a) => {
            tx.prepare_cached("INSERT OR REPLACE INTO sign_ins VALUES (?1,?2,?3,?4,?5)")?
                .execute(params![
                    a.time_ms,
                    a.email,
                    a.outcome,
                    serde_json::to_string(&a)?,
                    a.session_ms
                ])?;
        }
        Sample::Seen(a) => {
            tx.prepare_cached(
                "INSERT INTO seen VALUES (?1,?2,?3) ON CONFLICT(email) DO UPDATE SET
                 ts_ms=excluded.ts_ms, body=excluded.body WHERE excluded.ts_ms >= seen.ts_ms",
            )?
            .execute(params![a.email, a.time_ms, serde_json::to_string(&a)?])?;
        }
    }
    Ok(())
}

fn json_row<T: DeserializeOwned>(row: &Row<'_>) -> rusqlite::Result<T> {
    let data = row.get_ref(0)?.as_str()?;
    serde_json::from_str(data).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn json_rows<T: DeserializeOwned>(
    db: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<T>> {
    Ok(db
        .prepare(sql)?
        .query_map(args, json_row)?
        .collect::<rusqlite::Result<_>>()?)
}

#[async_trait::async_trait]
impl HistoryStore for SqliteStore {
    fn record(&self, point: HistPoint) {
        self.enqueue(Sample::Telemetry(point));
    }
    fn record_alert(&self, alert: AlertRecord) {
        self.enqueue(Sample::Alert(alert));
    }
    fn record_flex_audit(&self, audit: FlexAuditRecord) {
        self.enqueue(Sample::FlexAudit(audit));
    }

    async fn series(&self, query: SeriesQuery) -> std::result::Result<Vec<SeriesPoint>, String> {
        self.read(move |db| queries::series(db, &query)).await
    }

    async fn stats(
        &self,
        site: &str,
        battery: Option<&str>,
        field: &str,
        from: i64,
        to: i64,
    ) -> std::result::Result<FieldStats, String> {
        let (site, battery, field) = (
            site.to_owned(),
            battery.map(str::to_owned),
            field.to_owned(),
        );
        self.read(move |db| queries::stats(db, &site, battery.as_deref(), &field, from, to))
            .await
    }

    async fn alert_history(
        &self,
        site: Option<&str>,
        from: i64,
        to: i64,
    ) -> std::result::Result<Vec<AlertRecord>, String> {
        let site = site.map(str::to_owned);
        self.read(move |db| {
            json_rows(
                db,
                "SELECT body FROM alerts WHERE ts_ms BETWEEN ?1 AND ?2 AND (?3 IS NULL OR site=?3)
             ORDER BY ts_ms DESC LIMIT 1000",
                params![from, to, site],
            )
        })
        .await
    }

    async fn daily_counter_totals(
        &self,
        site: &str,
        from: i64,
        to: i64,
        fields: &[&str],
    ) -> std::result::Result<BTreeMap<String, f64>, String> {
        let site = site.to_owned();
        let fields: Vec<_> = fields.iter().map(|field| (*field).to_owned()).collect();
        self.read(move |db| queries::daily_totals(db, &site, from, to, &fields))
            .await
    }

    async fn meter2_solar_slots(
        &self,
        site: &str,
        from: i64,
        to: i64,
    ) -> std::result::Result<BTreeMap<i64, f64>, String> {
        let (site, instance) = (site.to_owned(), self.instance.clone());
        self.read(move |db| queries::meter2_integral(db, &site, from, to, Some(&instance)))
            .await
    }

    fn cost_ledger_enabled(&self) -> bool {
        true
    }

    async fn prepare_cost_ledger(&self) -> std::result::Result<(), String> {
        // Migrations run before the writer starts. Check the durable tables can be read.
        self.read(|db| {
            db.prepare("SELECT 1 FROM energy_slots LIMIT 0")?;
            db.prepare("SELECT 1 FROM tariff_rates LIMIT 0")?;
            Ok(())
        })
        .await
    }

    async fn cost_counters(
        &self,
        site: &str,
        from: i64,
        to: i64,
    ) -> std::result::Result<Vec<Vec<CounterRow>>, String> {
        let (site, instance) = (site.to_owned(), self.instance.clone());
        self.read(move |db| queries::cost_counters(db, &site, &instance, from, to))
            .await
    }

    async fn energy_slots(
        &self,
        site: &str,
        from: i64,
        to: i64,
    ) -> std::result::Result<Vec<EnergySlot>, String> {
        let (site, instance) = (site.to_owned(), self.instance.clone());
        self.read(move |db| json_rows(db,
            "SELECT body FROM energy_slots WHERE site=?1 AND instance=?2 AND ts_ms>=?3 AND ts_ms<?4 ORDER BY ts_ms",
            params![site, instance, from, to])).await
    }

    async fn write_energy_slots(
        &self,
        site: &str,
        slots: &[EnergySlot],
    ) -> std::result::Result<(), String> {
        let (site, instance) = (site.to_owned(), self.instance.clone());
        let slots = slots.to_vec();
        self.transaction(move |tx| {
            let mut insert =
                tx.prepare_cached("INSERT OR REPLACE INTO energy_slots VALUES (?1,?2,?3,?4)")?;
            for mut slot in slots {
                if slot.imp_source != "meter" {
                    slot.imp_source = "foxess".into();
                }
                if slot.happy_hour_start_ms == Some(0) {
                    slot.happy_hour_start_ms = None;
                }
                for amount in [
                    &mut slot.cost_p,
                    &mut slot.baseline_p,
                    &mut slot.solar_value_p,
                ] {
                    *amount = slot.rate_p.map(|_| amount.unwrap_or(0.0));
                }
                insert.execute(params![
                    site,
                    instance,
                    slot.start_ms,
                    serde_json::to_string(&slot)?
                ])?;
            }
            Ok(())
        })
        .await
    }

    async fn tariff_rates(&self, site: &str) -> std::result::Result<Vec<TariffRate>, String> {
        let site = site.to_owned();
        self.read(move |db| {
            json_rows(
                db,
                "SELECT body FROM tariff_rates WHERE site=?1 ORDER BY ts_ms",
                [site],
            )
        })
        .await
    }

    async fn write_tariff_rates(
        &self,
        site: &str,
        rates: &[TariffRate],
    ) -> std::result::Result<(), String> {
        let (site, rates) = (site.to_owned(), rates.to_vec());
        self.transaction(move |tx| {
            let mut insert = tx
                .prepare_cached("INSERT OR REPLACE INTO tariff_rates VALUES (?1,?2,?3,?4,?5,?6)")?;
            for mut rate in rates {
                if rate.to_ms == Some(i64::MAX) {
                    rate.to_ms = None;
                }
                insert.execute(params![
                    site,
                    rate.from_ms,
                    rate.direction,
                    rate.register,
                    rate.tariff_code,
                    serde_json::to_string(&rate)?
                ])?;
            }
            Ok(())
        })
        .await
    }

    async fn shutdown(&self) -> std::result::Result<(), String> {
        let (done, wait) = oneshot::channel();
        self.writes
            .send(Command::Shutdown(done))
            .await
            .map_err(|_| "SQLite writer stopped")?;
        wait.await.map_err(|_| "SQLite writer stopped".into())
    }
}

#[async_trait::async_trait]
impl AccessLog for SqliteStore {
    fn record_sign_in(&self, entry: SignInRecord) {
        self.enqueue(Sample::SignIn(entry));
    }
    fn record_seen(&self, entry: SeenRecord) {
        self.enqueue(Sample::Seen(entry));
    }

    async fn sign_ins(
        &self,
        from: i64,
        to: i64,
        limit: usize,
    ) -> std::result::Result<Vec<SignInRecord>, String> {
        self.read(move |db| {
            let limit = i64::try_from(limit).unwrap_or(-1);
            let mut stmt = db.prepare("SELECT body,session_ms FROM sign_ins WHERE ts_ms BETWEEN ?1 AND ?2 ORDER BY ts_ms DESC LIMIT ?3")?;
            let rows = stmt.query_map(params![from, to, limit], |row| {
                let mut entry: SignInRecord = json_row(row)?;
                entry.session_ms = row.get(1)?;
                Ok(entry)
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        }).await
    }

    async fn last_seen(&self) -> std::result::Result<Vec<SeenRecord>, String> {
        self.read(|db| json_rows(db, "SELECT body FROM seen ORDER BY email", []))
            .await
    }
}
