//! Half-hour cost accounting. All timestamps are UTC bucket starts; windows
//! are interpreted in London time, independently of the host's timezone.
use chrono::{TimeZone, Timelike, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SLOT_MS: i64 = 1_800_000;
pub const DAY_MS: i64 = 86_400_000;
pub const COUNTERS: [&str; 6] = [
    "gridConsumption",
    "feedin",
    "loads",
    "PVEnergyTotal",
    "chargeEnergyToTal",
    "dischargeEnergyToTal",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TariffConfig {
    pub offpeak: Vec<String>,
}

impl Default for TariffConfig {
    fn default() -> Self {
        Self {
            offpeak: vec!["23:30-05:30".into()],
        }
    }
}

fn minute(text: &str) -> Option<u32> {
    let b = text.as_bytes();
    if b.len() != 5 || b[2] != b':' || ![b[0], b[1], b[3], b[4]].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let h = text[..2].parse::<u32>().ok()?;
    let m = text[3..].parse::<u32>().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

impl TariffConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.offpeak.len() > 4 {
            return Err("tariff allows at most four off-peak windows".into());
        }
        for w in &self.offpeak {
            let valid = w
                .split_once('-')
                .and_then(|(a, b)| Some((minute(a)?, minute(b)?)))
                .is_some_and(|(a, b)| a != b);
            if !valid {
                return Err("tariff window must be HH:MM-HH:MM with distinct endpoints".into());
            }
        }
        Ok(())
    }
    pub fn is_offpeak(&self, at: i64) -> bool {
        let Some(t) = Utc.timestamp_millis_opt(at).single() else {
            return false;
        };
        let t = t.with_timezone(&chrono_tz::Europe::London);
        let m = t.hour() * 60 + t.minute();
        self.offpeak.iter().any(|w| {
            w.split_once('-')
                .and_then(|(a, b)| Some((minute(a)?, minute(b)?)))
                .is_some_and(|(a, b)| {
                    if a < b {
                        m >= a && m < b
                    } else {
                        m >= a || m < b
                    }
                })
        })
    }
    pub fn label(&self) -> String {
        self.offpeak.join(", ").replace('-', "–")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TariffRate {
    pub direction: String,
    pub register: String,
    pub tariff_code: String,
    pub from_ms: i64,
    pub to_ms: Option<i64>,
    pub value_inc_vat: f64,
}

#[derive(Debug, Clone, Default)]
pub struct CostInputs {
    pub rates: Vec<TariffRate>,
    pub meter: BTreeMap<i64, f64>,
}

impl TariffRate {
    fn covers(&self, at: i64) -> bool {
        self.from_ms <= at && self.to_ms.is_none_or(|to| at < to)
    }
}

pub fn rate_at(
    rates: &[TariffRate],
    direction: &str,
    at: i64,
    windows: &TariffConfig,
) -> Option<f64> {
    let register = if windows.is_offpeak(at) {
        "night"
    } else {
        "day"
    };
    rates
        .iter()
        .filter(|r| {
            r.direction == direction
                && r.covers(at)
                && (r.register == "standard" || r.register == register)
        })
        .max_by_key(|r| r.from_ms)
        .map(|r| r.value_inc_vat)
}

pub fn is_offpeak(rates: &[TariffRate], at: i64, windows: &TariffConfig) -> bool {
    let Some(rate) = rate_at(rates, "import", at, windows) else {
        return windows.is_offpeak(at);
    };
    if !rates
        .iter()
        .any(|r| r.direction == "import" && r.register == "standard" && r.covers(at))
    {
        return windows.is_offpeak(at);
    }
    // Evaluate actual slots in the +/-12h neighbourhood. This avoids using a
    // rate that starts just outside the neighbourhood or the wrong register.
    let peak = (-24..=24)
        .filter_map(|n| rate_at(rates, "import", at + n * SLOT_MS, windows))
        .fold(f64::NEG_INFINITY, f64::max);
    rate < 0.5 * peak
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostEvent {
    pub start_ms: i64,
    pub end_ms: i64,
    pub happy_hour: bool,
    pub joined: bool,
    pub confirmed: bool,
    pub cancelled: bool,
}

/// A row from SELECT last(counter) GROUP BY time(30m), per inverter.
#[derive(Debug, Clone)]
pub struct CounterRow {
    pub start_ms: i64,
    pub counters: [Option<f64>; 6],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnergySlot {
    pub start_ms: i64,
    pub imp_kwh: f64,
    pub exp_kwh: f64,
    pub load_kwh: f64,
    pub pv_kwh: f64,
    pub chg_kwh: f64,
    pub dis_kwh: f64,
    pub imp_source: String,
    pub rate_p: Option<f64>,
    pub export_rate_p: f64,
    pub offpeak: bool,
    pub happy_hour: bool,
    pub cost_p: Option<f64>,
    pub baseline_p: Option<f64>,
    pub solar_value_p: Option<f64>,
    pub glitch: bool,
    pub glitches: u64,
    pub happy_hour_start_ms: Option<i64>,
    pub saving_sessions: u64,
}

fn delta(a: Option<f64>, b: Option<f64>, glitches: &mut u64) -> Option<f64> {
    let d = b? - a?;
    if !d.is_finite() || !(0.0..=15.0).contains(&d) {
        *glitches += 1;
        Some(0.0)
    } else {
        Some(d)
    }
}

pub fn counter_slots(rows: &[CounterRow], from: i64, to: i64) -> Vec<EnergySlot> {
    rows.windows(2)
        .filter_map(|pair| {
            let [a, b] = pair else { unreachable!() };
            // The later row is labelled with the START of the energy bucket.
            let start_ms = b.start_ms;
            if start_ms < from || start_ms + SLOT_MS > to || b.start_ms - a.start_ms != SLOT_MS {
                return None;
            }
            let mut glitches = 0;
            let mut e = [0.0; 6];
            // Missing primary counters are missing coverage, never invented zeros.
            for (i, value) in e.iter_mut().enumerate() {
                *value = delta(a.counters[i], b.counters[i], &mut glitches)?;
            }
            Some(EnergySlot {
                start_ms,
                imp_kwh: e[0],
                exp_kwh: e[1],
                load_kwh: e[2],
                pv_kwh: e[3],
                chg_kwh: e[4],
                dis_kwh: e[5],
                imp_source: "foxess".into(),
                rate_p: None,
                export_rate_p: 0.0,
                offpeak: false,
                happy_hour: false,
                cost_p: None,
                baseline_p: None,
                solar_value_p: None,
                glitch: glitches > 0,
                glitches,
                happy_hour_start_ms: None,
                saving_sessions: 0,
            })
        })
        .collect()
}

pub fn price_slot(
    slot: &mut EnergySlot,
    rates: &[TariffRate],
    meter: &BTreeMap<i64, f64>,
    events: &[CostEvent],
    windows: &TariffConfig,
    connected: bool,
) {
    if connected {
        if let Some(&v) = meter
            .get(&slot.start_ms)
            .filter(|v| v.is_finite() && **v >= 0.0)
        {
            slot.imp_kwh = v;
            slot.imp_source = "meter".into();
        }
    }
    slot.rate_p = connected
        .then(|| rate_at(rates, "import", slot.start_ms, windows))
        .flatten();
    slot.export_rate_p = if connected {
        rate_at(rates, "export", slot.start_ms, windows).unwrap_or(0.0)
    } else {
        0.0
    };
    slot.offpeak = if connected {
        is_offpeak(rates, slot.start_ms, windows)
    } else {
        windows.is_offpeak(slot.start_ms)
    };
    let hh = events.iter().find(|e| {
        connected
            && e.happy_hour
            && e.joined
            && e.confirmed
            && !e.cancelled
            && e.start_ms <= slot.start_ms
            && slot.start_ms + SLOT_MS <= e.end_ms
    });
    slot.happy_hour = hh.is_some();
    slot.happy_hour_start_ms = hh.map(|e| e.start_ms);
    slot.saving_sessions = events
        .iter()
        .filter(|e| {
            connected
                && !e.happy_hour
                && e.joined
                && e.end_ms >= slot.start_ms
                && e.end_ms < slot.start_ms + SLOT_MS
        })
        .count() as u64;
    slot.cost_p = slot.rate_p.map(|r| {
        slot.imp_kwh * if slot.happy_hour { 0.0 } else { r } - slot.exp_kwh * slot.export_rate_p
    });
    slot.baseline_p = slot.rate_p.map(|r| slot.load_kwh * r);
    slot.solar_value_p = slot
        .rate_p
        .map(|r| (slot.pv_kwh - slot.exp_kwh).max(0.0) * r);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Coverage {
    pub present: u64,
    pub expected: u64,
    pub meter: u64,
    pub foxess: u64,
    pub priced: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CostReport {
    pub connected: bool,
    pub period_label: String,
    pub tariff_name: String,
    pub offpeak_window: String,
    pub assumed: bool,
    pub imp: f64,
    pub exp: f64,
    pub load: f64,
    pub pv: f64,
    pub chg: f64,
    pub dis: f64,
    /// Tariff-only off-peak import, retained for comparison with the demo's
    /// `imp_off`. The owner's report share also includes free Happy Hours.
    pub imp_off: f64,
    pub imp_offpeak_or_free: f64,
    pub dis_peak: f64,
    pub load_peak: f64,
    pub solar_used: f64,
    pub battery_peak_kwh: f64,
    pub battery_peak_share: f64,
    pub offpeak_share: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saving_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub solar_value_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_value_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub happy_hour_value_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saving_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_rate: Option<f64>,
    pub rate_changed: bool,
    pub happy_hour_kwh: f64,
    pub happy_hours: u64,
    pub saving_sessions: u64,
    pub slots: u64,
    pub glitches: u64,
    pub coverage: Coverage,
}

pub fn share(part: f64, total: f64) -> f64 {
    if total > 0.0 {
        100.0 * part / total
    } else {
        0.0
    }
}

pub fn period_label(from: i64, to: i64, now: i64) -> String {
    let hours = (to - from) as f64 / 3_600_000.0;
    if to.abs_diff(now) <= 3_600_000 {
        for (h, label) in [
            (24.0, "the last 24 hours"),
            (168.0, "the last week"),
            (720.0, "the last 30 days"),
        ] {
            if (hours - h).abs() <= 1.0 {
                return label.into();
            }
        }
        if hours < 24.0 {
            let n = hours.round().max(1.0);
            format!("the last {n} hour{}", if n == 1.0 { "" } else { "s" })
        } else {
            let n = (hours / 24.0).round().max(1.0);
            format!("the last {n} day{}", if n == 1.0 { "" } else { "s" })
        }
    } else {
        let n = (hours / 24.0).round().max(1.0);
        format!("the selected {n} day{}", if n == 1.0 { "" } else { "s" })
    }
}

pub fn tariff_name(code: &str) -> String {
    if code.contains("INTELLI") || code.contains("IOG-") {
        "Intelligent Octopus Go".into()
    } else {
        code.into()
    }
}

pub fn aggregate(
    slots: &[EnergySlot],
    rates: &[TariffRate],
    config: Option<&TariffConfig>,
    connected: bool,
    from: i64,
    to: i64,
    now: i64,
) -> Option<CostReport> {
    let slots: Vec<_> = slots
        .iter()
        .filter(|s| s.start_ms >= from && s.start_ms + SLOT_MS <= to.min(now))
        .collect();
    if slots.is_empty() {
        return None;
    }
    let windows = config.cloned().unwrap_or_default();
    let mut r = CostReport {
        connected,
        period_label: period_label(from, to, now),
        offpeak_window: windows.label(),
        assumed: config.is_none(),
        ..Default::default()
    };
    let mut hh = BTreeSet::new();
    for s in &slots {
        r.imp += s.imp_kwh;
        r.exp += s.exp_kwh;
        r.load += s.load_kwh;
        r.pv += s.pv_kwh;
        r.chg += s.chg_kwh;
        r.dis += s.dis_kwh;
        if s.offpeak || s.happy_hour {
            r.imp_offpeak_or_free += s.imp_kwh;
        }
        if s.offpeak {
            r.imp_off += s.imp_kwh;
        }
        if !s.offpeak {
            r.dis_peak += s.dis_kwh;
            r.load_peak += s.load_kwh;
        }
        if s.happy_hour {
            r.happy_hour_kwh += s.imp_kwh;
            if let Some(start) = s.happy_hour_start_ms {
                hh.insert(start);
            }
        }
        r.saving_sessions += s.saving_sessions;
        r.glitches += s.glitches;
        if s.imp_source == "meter" {
            r.coverage.meter += 1;
        } else {
            r.coverage.foxess += 1;
        }
        if s.rate_p.is_some() {
            r.coverage.priced += 1;
        }
    }
    r.slots = slots.len() as u64;
    r.coverage.present = r.slots;
    let first = from.div_euclid(SLOT_MS) * SLOT_MS
        + if from.rem_euclid(SLOT_MS) == 0 {
            0
        } else {
            SLOT_MS
        };
    r.coverage.expected =
        ((to.min(now).div_euclid(SLOT_MS) * SLOT_MS - first).max(0) / SLOT_MS) as u64;
    r.solar_used = (r.pv - r.exp).max(0.0);
    r.battery_peak_kwh = r.dis_peak.min(r.load_peak);
    r.battery_peak_share = share(r.battery_peak_kwh, r.load_peak);
    r.offpeak_share = share(r.imp_offpeak_or_free, r.imp);
    r.happy_hours = hh.len() as u64;
    if connected && r.coverage.priced == r.slots {
        let baseline: f64 = slots.iter().filter_map(|s| s.baseline_p).sum();
        let actual: f64 = slots.iter().filter_map(|s| s.cost_p).sum();
        let solar: f64 = slots.iter().filter_map(|s| s.solar_value_p).sum();
        let happy: f64 = slots
            .iter()
            .filter(|s| s.happy_hour)
            .map(|s| s.imp_kwh * s.rate_p.unwrap_or(0.0))
            .sum();
        r.baseline_p = Some(baseline);
        r.actual_p = Some(actual);
        r.saving_p = Some(baseline - actual);
        r.solar_value_p = Some(solar);
        r.happy_hour_value_p = Some(happy);
        r.battery_value_p = Some(baseline - actual - solar - happy);
        r.saving_pct = Some(share(baseline - actual, baseline));
        r.average_p = (r.load > 0.0).then_some(actual / r.load);
    }
    if connected {
        // Current prices, independent of the report window. A full local day
        // includes both registers; history retains the original slot prices.
        let current: Vec<_> = (0..48)
            .filter_map(|n| rate_at(rates, "import", now + n * SLOT_MS, &windows))
            .collect();
        r.off_rate = current.iter().copied().reduce(f64::min);
        r.peak_rate = current.iter().copied().reduce(f64::max);
        if let Some(rate) = rates
            .iter()
            .filter(|v| v.direction == "import" && v.from_ms <= now)
            .max_by_key(|v| v.from_ms)
        {
            r.tariff_name = tariff_name(&rate.tariff_code);
        }
        // Compare each register separately: the day/night cycle is not a price change.
        for register in ["standard", "day", "night"] {
            let mut values: Vec<_> = rates
                .iter()
                .filter(|v| {
                    v.direction == "import"
                        && v.register == register
                        && v.from_ms < to
                        && v.to_ms.is_none_or(|t| t > from)
                })
                .map(|v| v.value_inc_vat)
                .collect();
            values.sort_by(f64::total_cmp);
            values.dedup();
            // Standard TOU repeats its daily prices; flag a changed peak/off-peak pair.
            if register != "standard" && values.len() > 1 {
                r.rate_changed = true;
            }
        }
        for offpeak in [true, false] {
            let mut values: Vec<_> = slots
                .iter()
                .filter(|s| s.offpeak == offpeak)
                .filter_map(|s| s.rate_p)
                .collect();
            values.sort_by(f64::total_cmp);
            values.dedup();
            if values.len() > 1 {
                r.rate_changed = true;
            }
        }
    }
    Some(r)
}
