use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Standard, manufacturer-agnostic telemetry abstraction.
/// Core POC metrics are typed; anything else lands in `extra` so new
/// metrics can be added by config alone (no schema change).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Telemetry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pv_power_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_soc_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inverter_power_w: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, f64>,
    /// Inverter status reported as text (e.g. FoxESS `runningState`,
    /// `currentFault`). Kept apart from `extra` because it is not numeric.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub status: BTreeMap<String, String>,
}

/// Status keys a source may fill in `Telemetry::status`.
pub const STATUS_RUNNING_STATE: &str = "runningState";
pub const STATUS_CURRENT_FAULT: &str = "currentFault";
pub const STATUS_CURRENT_FAULT_COUNT: &str = "currentFaultCount";

impl Telemetry {
    /// The active fault description, or `None` when there is no fault. Use
    /// `fault_reported` to tell "no fault" apart from "no fault data".
    pub fn active_fault(&self) -> Option<String> {
        let text = self
            .status
            .get(STATUS_CURRENT_FAULT)
            .map(|s| s.trim())
            .filter(|s| !is_no_fault_text(s));
        let count = self
            .status
            .get(STATUS_CURRENT_FAULT_COUNT)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n > 0.0);
        match (text, count) {
            (Some(text), _) => Some(text.to_string()),
            (None, Some(n)) => Some(format!("{n} active fault(s)")),
            (None, None) => None,
        }
    }

    /// True when the source sent at least one fault field, so the absence of
    /// a fault is evidence of recovery rather than missing data.
    pub fn fault_reported(&self) -> bool {
        self.status.contains_key(STATUS_CURRENT_FAULT)
            || self.status.contains_key(STATUS_CURRENT_FAULT_COUNT)
    }
}

/// Values sources use to mean "no fault".
fn is_no_fault_text(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "0" | "-" | "--" | "none" | "null" | "normal" | "no fault" | "nofault" | "ok"
    )
}

impl Telemetry {
    /// Route a standard field name + value into the typed slot, else `extra`.
    /// Field names are the source of truth shared with TOML mappings.
    pub fn set(&mut self, field: &str, v: f64) {
        match field {
            "pv_power_w" => self.pv_power_w = Some(v),
            "battery_soc_pct" => self.battery_soc_pct = Some(v),
            "inverter_power_w" => self.inverter_power_w = Some(v),
            _ => {
                self.extra.insert(field.into(), v);
            }
        }
    }

    pub fn from_fields<I: IntoIterator<Item = (String, f64)>>(it: I) -> Self {
        let mut t = Self::default();
        for (k, v) in it {
            t.set(&k, v);
        }
        t
    }
}

/// One normalised reading for one device, ready to push over WebSocket.
/// Addressed by `site` → `inverter` → optional `battery`: when `battery` is
/// `Some`, the reading belongs to that battery (a BMS pack) under `inverter`;
/// when `None` it is the inverter's own reading.
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub site: String,
    pub inverter: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery: Option<String>,
    pub online: bool,
    pub ts: u64, // epoch millis
    pub telemetry: Telemetry,
}
