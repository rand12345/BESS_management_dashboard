//! Load the three captured simulator fixtures.  Parsers deliberately accept
//! only the small, documented shapes used by this replay.
use chrono::{DateTime, Utc};
use serde_json::Value;

pub const TELEMETRY_CSV: &str = include_str!("../../fixtures/sim/site-a-telemetry-5min.csv");
pub const SCHEDULER_JSONL: &str =
    include_str!("../../fixtures/sim/site-a-scheduler-observed.jsonl");
pub const SAVING_SESSIONS_JSON: &str =
    include_str!("../../fixtures/sim/octopus-saving-sessions.json");
/// Verbatim settled Saving Sessions results.  Keep result interpretation in
/// the simulator: the production adapter deliberately exposes only upcoming
/// events and must not manufacture a settlement result.
pub const JOINED_RESULTS_JSON: &str =
    include_str!("../../fixtures/sim/octopus-joined-results.json");

#[derive(Clone, Debug)]
pub struct TelemetrySample {
    pub time_ms: i64,
    pub pv_w: f64,
    pub load_kw: f64,
    pub soc_pct: f64,
    pub grid_kwh_cum: f64,
}

#[derive(Clone, Debug)]
pub struct SchedulerObservation {
    pub time_ms: i64,
    pub enabled: bool,
    pub after: Vec<Value>,
}

pub fn telemetry() -> Vec<TelemetrySample> {
    TELEMETRY_CSV
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with("time,"))
        .map(|line| {
            let parts = line.split(',').collect::<Vec<_>>();
            assert_eq!(parts.len(), 9, "unexpected telemetry fixture row: {line}");
            TelemetrySample {
                time_ms: parts[0].parse().expect("telemetry timestamp"),
                pv_w: parts[1].parse().expect("telemetry PV"),
                load_kw: parts[2].parse().expect("telemetry load"),
                soc_pct: parts[3].parse().expect("telemetry SoC"),
                grid_kwh_cum: parts[8].parse().expect("telemetry grid meter"),
            }
        })
        .collect()
}

pub fn scheduler_observations() -> Vec<SchedulerObservation> {
    SCHEDULER_JSONL
        .lines()
        .filter(|line| !line.contains("_provenance"))
        .map(|line| {
            let record: Value = serde_json::from_str(line).expect("scheduler observation JSON");
            let ts = record["ts"]
                .as_str()
                .expect("scheduler observation timestamp");
            let time_ms = DateTime::parse_from_rfc3339(ts)
                .expect("scheduler RFC3339 timestamp")
                .with_timezone(&Utc)
                .timestamp_millis();
            let enabled = record["scheduler_enabled"]
                .as_bool()
                .expect("scheduler enabled");
            let after = record["after"]
                .as_array()
                .expect("scheduler after groups")
                .iter()
                .map(observed_group_to_raw)
                .collect();
            SchedulerObservation {
                time_ms,
                enabled,
                after,
            }
        })
        .collect()
}

/// The observer captured the public snake_case projection, while the device
/// stores the production wire shape. This is a lossless conversion for the
/// fields present in that fixture; the original fixture has no unknown fields.
pub fn observed_group_to_raw(value: &Value) -> Value {
    serde_json::json!({
        "startHour": value["start_hour"],
        "startMinute": value["start_minute"],
        "endHour": value["end_hour"],
        "endMinute": value["end_minute"],
        "workMode": value["work_mode"],
        "extraParam": {
            "fdPwr": value["force_power_w"],
            "fdSoc": value["target_soc_pct"],
            "minSocOnGrid": value["min_soc_on_grid_pct"],
            "maxSoc": value["max_soc_pct"],
        }
    })
}
