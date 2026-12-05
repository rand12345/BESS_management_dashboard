use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provenance {
    Owner,
    Automation,
    Axle,
}

#[derive(Clone, Debug)]
pub struct LedgerRow {
    pub time_ms: i64,
    pub import_kwh: f64,
    pub export_kwh: f64,
    pub soc_pct: f64,
    pub mode: String,
    pub active_window: Option<String>,
    pub provenance: Option<Provenance>,
}

#[derive(Clone, Debug, Default)]
pub struct Ledger {
    pub rows: Vec<LedgerRow>,
}

impl Ledger {
    pub fn push(&mut self, row: LedgerRow) {
        self.rows.push(row);
    }

    pub fn import_kwh(&self) -> f64 {
        self.rows.iter().map(|row| row.import_kwh).sum()
    }

    pub fn cost_gbp(&self) -> f64 {
        self.rows
            .iter()
            .map(|row| row.import_kwh * tariff_gbp_per_kwh(row.time_ms))
            .sum()
    }

    pub fn cost_by_provenance(&self) -> BTreeMap<Provenance, f64> {
        let mut totals = BTreeMap::new();
        for row in &self.rows {
            if let Some(provenance) = &row.provenance {
                *totals.entry(provenance.clone()).or_insert(0.0) +=
                    row.import_kwh * tariff_gbp_per_kwh(row.time_ms);
            }
        }
        totals
    }

    pub fn cost_by_window(&self) -> BTreeMap<Option<String>, f64> {
        let mut totals = BTreeMap::new();
        for row in &self.rows {
            *totals.entry(row.active_window.clone()).or_insert(0.0) +=
                row.import_kwh * tariff_gbp_per_kwh(row.time_ms);
        }
        totals
    }
}

/// Intelligent Octopus Go, documented in the fixture README. The tariff is a
/// local-time tariff, hence the explicit Europe/London conversion.
pub fn tariff_gbp_per_kwh(time_ms: i64) -> f64 {
    use chrono::{TimeZone, Timelike};
    let local = chrono_tz::Europe::London
        .timestamp_millis_opt(time_ms)
        .single()
        .expect("ledger timestamp");
    let minute = local.hour() * 60 + local.minute();
    if !(330..1410).contains(&minute) {
        0.0657
    } else {
        0.2984
    }
}
