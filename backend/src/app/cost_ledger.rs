//! Independent read-only accounting task. It has no inverter/control handle.
use super::{AbortOnDrop, OctopusStateStore};
use crate::domain::{cost::*, Site};
use crate::ports::{FlexEventSource, HistoryStore};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

pub trait LedgerEvents: Send + Sync {
    fn snapshot(&self, site: &str) -> Vec<CostEvent>;
}
impl LedgerEvents for OctopusStateStore {
    fn snapshot(&self, site: &str) -> Vec<CostEvent> {
        self.site(site)
            .values()
            .filter_map(|e| {
                if let Some(hh) = &e.happy_hour {
                    return Some(CostEvent {
                        start_ms: hh.start_ms,
                        end_ms: e.end_ms,
                        happy_hour: true,
                        joined: e.joined,
                        confirmed: hh.confirmed_logged,
                        cancelled: hh.cancelled,
                    });
                }
                None
            })
            .collect()
    }
}

pub(super) struct LedgerTask {
    pub sig: String,
    pub _handle: AbortOnDrop,
}

pub struct LedgerJob {
    pub site: Site,
    pub history: Arc<dyn HistoryStore>,
    pub source: Option<Arc<dyn FlexEventSource>>,
    pub events: Option<Arc<dyn LedgerEvents>>,
    rates: Vec<TariffRate>,
    meter: BTreeMap<i64, f64>,
    previous_events: Vec<CostEvent>,
    next_refresh: i64,
    backoff_ms: i64,
    last_fill_end: Option<i64>,
    pending_recompute: bool,
    /// The first successful refresh pulls the whole telemetry window of smart-
    /// meter data so backfilled history is costed from billing data too; later
    /// refreshes only need the recent week.
    meter_history_loaded: bool,
}

impl LedgerJob {
    pub fn new(
        site: Site,
        history: Arc<dyn HistoryStore>,
        source: Option<Arc<dyn FlexEventSource>>,
        events: Option<Arc<dyn LedgerEvents>>,
    ) -> Self {
        let floor = site
            .flex_policy()
            .and_then(|p| p.poll_ms)
            .unwrap_or(900_000)
            .max(900_000)
            .min(i64::MAX as u64) as i64;
        Self {
            site,
            history,
            source,
            events,
            rates: vec![],
            meter: BTreeMap::new(),
            previous_events: vec![],
            next_refresh: 0,
            backoff_ms: floor,
            last_fill_end: None,
            pending_recompute: false,
            meter_history_loaded: false,
        }
    }
    fn event_snapshot(&self) -> Vec<CostEvent> {
        let mut events = self
            .events
            .as_ref()
            .map(|e| e.snapshot(&self.site.id))
            .unwrap_or_default();
        if let Some(source) = &self.source {
            events.extend(source.cost_events());
        }
        events
    }
    pub async fn initialise(&mut self) -> Result<(), String> {
        self.history.prepare_cost_ledger().await?;
        self.rates = self.history.tariff_rates(&self.site.id).await?;
        Ok(())
    }
    pub async fn refresh(&mut self, now: i64) -> Result<bool, String> {
        let Some(source) = &self.source else {
            return Ok(false);
        };
        if now < self.next_refresh {
            return Ok(false);
        }
        let health = source.integration_health();
        if health.last_error.is_some() {
            return Ok(false);
        }
        self.next_refresh = now.saturating_add(self.backoff_ms);
        let meter_days = if self.meter_history_loaded { 7 } else { 90 };
        let meter_from = now - meter_days * DAY_MS;
        let inputs = match source
            .cost_inputs(now - 90 * DAY_MS, now + DAY_MS, meter_from)
            .await
        {
            Ok(inputs) => inputs,
            Err(_) => {
                let floor = self
                    .site
                    .flex_policy()
                    .and_then(|p| p.poll_ms)
                    .unwrap_or(900_000)
                    .max(900_000)
                    .min(i64::MAX as u64) as i64;
                self.backoff_ms = self
                    .backoff_ms
                    .saturating_mul(2)
                    .min((6 * 3_600_000).max(floor));
                return Err("Octopus cost refresh unavailable".into());
            }
        };
        self.history
            .write_tariff_rates(&self.site.id, &inputs.rates)
            .await?;
        // Merge by the Influx series key, preserving older history.
        for rate in inputs.rates {
            self.rates.retain(|r| {
                !(r.direction == rate.direction
                    && r.register == rate.register
                    && r.tariff_code == rate.tariff_code
                    && r.from_ms == rate.from_ms)
            });
            self.rates.push(rate);
        }
        self.meter.extend(inputs.meter);
        // Keep everything just fetched until the pending recompute applies it;
        // an applied meter value is stored on the slot and never reverted.
        self.meter.retain(|t, _| *t >= meter_from);
        self.meter_history_loaded = true;
        let floor = self
            .site
            .flex_policy()
            .and_then(|p| p.poll_ms)
            .unwrap_or(900_000)
            .max(900_000)
            .min(i64::MAX as u64) as i64;
        self.backoff_ms = floor;
        self.next_refresh = now.saturating_add((6 * 3_600_000).max(floor));
        self.pending_recompute = true;
        // Even identical rates require a seven-day meter reconciliation.
        Ok(true)
    }
    fn price(&self, slot: &mut EnergySlot, events: &[CostEvent]) {
        let windows = self.site.tariff.clone().unwrap_or_default();
        price_slot(
            slot,
            &self.rates,
            &self.meter,
            events,
            &windows,
            self.site.octopus.is_some() || self.source.is_some(),
        );
    }
    pub async fn fill(&self, from: i64, to: i64) -> Result<u64, String> {
        // Repair retained historical solar and its valuation on opt-in, including
        // disconnected sites whose tariff refresh does not trigger recompute.
        if self.site.uses_meter2_solar() {
            self.recompute(from, to, &self.event_snapshot()).await?;
        }
        let existing = self.history.energy_slots(&self.site.id, from, to).await?;
        let existing: HashMap<_, _> = existing.into_iter().map(|s| (s.start_ms, s)).collect();
        let groups = self.history.cost_counters(&self.site.id, from, to).await?;
        let solar = if self.site.uses_meter2_solar() {
            Some(self.history.meter2_solar_slots(&self.site.id, from, to).await?)
        } else {
            None
        };
        let events = self.event_snapshot();
        // Each inverter is differenced before summing: a reset on one must not
        // be hidden by another inverter's increasing cumulative counter.
        let mut combined = BTreeMap::<i64, EnergySlot>::new();
        for rows in groups {
            for s in counter_slots(&rows, from, to) {
                if existing.contains_key(&s.start_ms) {
                    continue;
                }
                combined
                    .entry(s.start_ms)
                    .and_modify(|a| {
                        a.imp_kwh += s.imp_kwh;
                        a.exp_kwh += s.exp_kwh;
                        a.load_kwh += s.load_kwh;
                        a.pv_kwh += s.pv_kwh;
                        a.chg_kwh += s.chg_kwh;
                        a.dis_kwh += s.dis_kwh;
                        a.glitch |= s.glitch;
                        a.glitches += s.glitches;
                    })
                    .or_insert(s);
            }
        }
        let slots: Vec<_> = combined
            .into_values()
            .filter_map(|mut s| {
                if let Some(solar) = &solar {
                    // No raw power coverage means no complete accounting slot.
                    s.pv_kwh = *solar.get(&s.start_ms)?;
                }
                self.price(&mut s, &events);
                Some(s)
            })
            .collect();
        self.history
            .write_energy_slots(&self.site.id, &slots)
            .await?;
        Ok(slots.len() as u64)
    }
    pub async fn recompute(&self, from: i64, to: i64, events: &[CostEvent]) -> Result<(), String> {
        let old = self.history.energy_slots(&self.site.id, from, to).await?;
        let solar = if self.site.uses_meter2_solar() {
            // Bound reads to existing slots rather than querying since epoch.
            if let (Some(first), Some(last)) = (
                old.iter().map(|s| s.start_ms).min(),
                old.iter().map(|s| s.start_ms).max(),
            ) {
                self.history.meter2_solar_slots(&self.site.id, first, last + SLOT_MS).await?
            } else {
                BTreeMap::new()
            }
        } else {
            BTreeMap::new()
        };
        for chunk in old.chunks(1000) {
            let mut changed = Vec::new();
            for original in chunk {
                let mut s = original.clone();
                if let Some(pv) = solar.get(&s.start_ms) {
                    s.pv_kwh = *pv;
                }
                let mut effective = events.to_vec();
                // Booking records expire from the automation store; the ledger
                // retains their historical evidence. Explicit cancellation wins.
                if let Some(start) = s.happy_hour_start_ms {
                    if !effective
                        .iter()
                        .any(|e| e.happy_hour && e.start_ms == start)
                    {
                        effective.push(CostEvent {
                            start_ms: start,
                            end_ms: s.start_ms + SLOT_MS,
                            happy_hour: true,
                            joined: true,
                            confirmed: true,
                            cancelled: false,
                        });
                    }
                }
                self.price(&mut s, &effective);
                if s.rate_p.is_none() && original.rate_p.is_some() {
                    // A rate refresh only covers telemetry retention. Keep the
                    // already verified older price when no new rate applies.
                    s.rate_p = original.rate_p;
                    s.export_rate_p = original.export_rate_p;
                    s.cost_p = s.rate_p.map(|r| {
                        s.imp_kwh * if s.happy_hour { 0.0 } else { r } - s.exp_kwh * s.export_rate_p
                    });
                    s.baseline_p = original.baseline_p;
                    s.solar_value_p = if solar.contains_key(&s.start_ms) {
                        s.rate_p.map(|r| (s.pv_kwh - s.exp_kwh).max(0.0) * r)
                    } else {
                        original.solar_value_p
                    };
                    s.offpeak = original.offpeak;
                }
                s.saving_sessions = s.saving_sessions.max(original.saving_sessions);
                if s != *original {
                    changed.push(s);
                }
            }
            self.history
                .write_energy_slots(&self.site.id, &changed)
                .await?;
        }
        Ok(())
    }
    pub async fn tick(&mut self, now: i64, refresh: bool) -> Result<(), String> {
        let end = now.div_euclid(SLOT_MS) * SLOT_MS;
        let events = self.event_snapshot();
        if refresh || self.pending_recompute {
            self.recompute(0, end, &events).await?;
            self.pending_recompute = false;
        } else if events != self.previous_events {
            let changed: Vec<_> = events
                .iter()
                .chain(self.previous_events.iter())
                .filter(|e| !events.contains(e) || !self.previous_events.contains(e))
                .collect();
            if let (Some(from), Some(to)) = (
                changed.iter().map(|e| e.start_ms).min(),
                changed.iter().map(|e| e.end_ms + SLOT_MS).max(),
            ) {
                self.recompute(from, to.min(end), &events).await?;
            }
        }
        self.previous_events = events;
        if self.last_fill_end != Some(end) {
            self.fill(end - 3 * 3_600_000, end).await?;
            self.last_fill_end = Some(end);
        }
        Ok(())
    }
}

pub fn backfill_bounds(now: i64) -> (i64, i64) {
    let end = now.div_euclid(SLOT_MS) * SLOT_MS;
    (end - 90 * DAY_MS, end)
}

pub(super) fn spawn(mut job: LedgerJob) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if job.initialise().await.is_ok() {
                break;
            }
            tracing::warn!(site=%job.site.id,"cost ledger storage unavailable; retrying");
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let refreshed = job.refresh(now).await.unwrap_or(false);
        if refreshed && job.recompute(0, now, &job.event_snapshot()).await.is_err() {
            tracing::warn!(site=%job.site.id,"cost ledger reconciliation deferred");
        }
        let (start, end) = backfill_bounds(now);
        let mut written = 0;
        let mut failures = 0;
        // Newest first: useful reports are available while older days fill.
        for day in (0..90).rev() {
            let from = start + day * DAY_MS;
            match job.fill(from, (from + DAY_MS).min(end)).await {
                Ok(n) => written += n,
                Err(_) => failures += 1,
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        tracing::info!(site=%job.site.id,slots=written,failed_days=failures,"cost ledger initial backfill complete");
        // Retries cover failed historical days without repeating progress logs.
        let mut retry_backfill = failures > 0;
        let mut retry_at = now + 15 * 60_000;
        loop {
            let now = chrono::Utc::now().timestamp_millis();
            let refresh = match job.refresh(now).await {
                Ok(v) => v,
                Err(_) => {
                    tracing::warn!(site=%job.site.id,"Octopus cost refresh unavailable");
                    false
                }
            };
            if job.tick(now, refresh).await.is_err() {
                tracing::warn!(site=%job.site.id,"cost ledger update deferred");
            }
            if retry_backfill && now >= retry_at {
                retry_backfill = false;
                for day in 0..90 {
                    let from = start + day * DAY_MS;
                    if job.fill(from, (from + DAY_MS).min(end)).await.is_err() {
                        retry_backfill = true;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                retry_at = now + 15 * 60_000;
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    })
}

#[cfg(test)]
pub(crate) mod tests;
