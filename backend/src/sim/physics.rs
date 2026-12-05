//! Minute-stepped inverter and house energy model.
use crate::sim::device::{SimDevice, StoredGroup};
use crate::sim::fixtures::TelemetrySample;
use crate::sim::ledger::{Ledger, LedgerRow, Provenance};
use chrono::{TimeZone, Timelike};
use serde_json::Value;

pub const BATTERY_KWH: f64 = 48.0;
pub const CHARGE_LIMIT_KW: f64 = 10.5;
pub const DISCHARGE_LIMIT_KW: f64 = 11.0;
pub const GRID_LIMIT_KW: f64 = 17.0;

#[derive(Clone, Debug)]
pub struct PhysicsParams {
    pub battery_kwh: f64,
    pub charge_efficiency: f64,
    pub group_start_latency_minutes: u32,
}

impl Default for PhysicsParams {
    fn default() -> Self {
        Self {
            battery_kwh: BATTERY_KWH,
            charge_efficiency: 0.85,
            group_start_latency_minutes: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PhysicsState {
    pub soc_pct: f64,
    pub grid_import_kwh: f64,
    pub grid_export_kwh: f64,
    pub ledger: Ledger,
}

impl PhysicsState {
    pub fn new(soc_pct: f64) -> Self {
        Self {
            soc_pct,
            grid_import_kwh: 0.0,
            grid_export_kwh: 0.0,
            ledger: Ledger::default(),
        }
    }

    pub fn step(
        &mut self,
        time_ms: i64,
        pv_w: f64,
        load_kw: f64,
        device: &SimDevice,
        params: &PhysicsParams,
    ) {
        let active = active_group(time_ms, device, params.group_start_latency_minutes);
        let pv = (pv_w / 1000.0) / 60.0;
        let load = load_kw / 60.0;
        let (import, export, mode, window, provenance) = match active {
            Some(group) if group.raw["workMode"] == "ForceCharge" => {
                self.force_charge(pv, load, &group, params)
            }
            Some(group) if group.raw["workMode"] == "ForceDischarge" => {
                self.force_discharge(pv, load, &group, params)
            }
            Some(group) => self.self_use(pv, load, Some(group), params),
            None => self.self_use(pv, load, None, params),
        };
        self.grid_import_kwh += import;
        self.grid_export_kwh += export;
        self.ledger.push(LedgerRow {
            time_ms,
            import_kwh: import,
            export_kwh: export,
            soc_pct: self.soc_pct,
            mode,
            active_window: window,
            provenance,
        });
    }

    fn self_use(
        &mut self,
        pv: f64,
        load: f64,
        group: Option<StoredGroup>,
        params: &PhysicsParams,
    ) -> (f64, f64, String, Option<String>, Option<Provenance>) {
        let (floor, mode, window, provenance) = group_info(group.as_ref());
        let (import, export) = if pv >= load {
            let charge_input = (pv - load).min(CHARGE_LIMIT_KW / 60.0).min(self.room_input(
                100.0,
                params.charge_efficiency,
                params.battery_kwh,
            ));
            self.add_charge(charge_input, params.charge_efficiency, params.battery_kwh);
            (0.0, pv - load - charge_input)
        } else {
            let shortfall = load - pv;
            let discharge = shortfall.min(self.available_discharge(floor, params.battery_kwh));
            self.remove_energy(discharge, params.battery_kwh);
            (shortfall - discharge, 0.0)
        };
        (
            import.min(GRID_LIMIT_KW / 60.0),
            export,
            mode,
            window,
            provenance,
        )
    }

    fn force_charge(
        &mut self,
        pv: f64,
        load: f64,
        group: &StoredGroup,
        params: &PhysicsParams,
    ) -> (f64, f64, String, Option<String>, Option<Provenance>) {
        let target = number(&group.raw, "fdSoc").unwrap_or(100.0);
        let max_soc = number(&group.raw, "maxSoc").unwrap_or(100.0);
        let target = target.min(max_soc);
        let requested = number(&group.raw, "fdPwr")
            .unwrap_or(CHARGE_LIMIT_KW * 1000.0)
            .min(CHARGE_LIMIT_KW * 1000.0)
            / 60_000.0;
        let charge_input =
            requested.min(self.room_input(target, params.charge_efficiency, params.battery_kwh));
        let pv_to_charge = pv.min(charge_input);
        let grid_charge = charge_input - pv_to_charge;
        self.add_charge(charge_input, params.charge_efficiency, params.battery_kwh);
        // Documented behaviour: grid serves the house load in ForceCharge;
        // PV is applied to charge first and any excess is exported.
        let import = (load + grid_charge).min(GRID_LIMIT_KW / 60.0);
        let export = pv - pv_to_charge;
        let (_, mode, window, provenance) = group_info(Some(group));
        (import, export, mode, window, provenance)
    }

    fn force_discharge(
        &mut self,
        pv: f64,
        load: f64,
        group: &StoredGroup,
        params: &PhysicsParams,
    ) -> (f64, f64, String, Option<String>, Option<Provenance>) {
        let floor = number(&group.raw, "fdSoc").unwrap_or(10.0);
        let requested = number(&group.raw, "fdPwr")
            .unwrap_or(DISCHARGE_LIMIT_KW * 1000.0)
            .min(DISCHARGE_LIMIT_KW * 1000.0)
            / 60_000.0;
        let discharge = requested.min(self.available_discharge(floor, params.battery_kwh));
        self.remove_energy(discharge, params.battery_kwh);
        // ASSUMPTION: the fixtures do not expose discharge efficiency. Treat
        // inverter output as battery-energy output until it can be calibrated.
        let export = (discharge - load).max(0.0) + pv;
        let import = (load - discharge).max(0.0);
        let (_, mode, window, provenance) = group_info(Some(group));
        (import, export, mode, window, provenance)
    }

    fn room_input(&self, target_soc: f64, efficiency: f64, battery_kwh: f64) -> f64 {
        ((target_soc - self.soc_pct).max(0.0) / 100.0 * battery_kwh) / efficiency
    }

    fn available_discharge(&self, floor_soc: f64, battery_kwh: f64) -> f64 {
        (self.soc_pct - floor_soc).max(0.0) / 100.0 * battery_kwh
    }

    fn add_charge(&mut self, input: f64, efficiency: f64, battery_kwh: f64) {
        self.soc_pct = (self.soc_pct + input * efficiency / battery_kwh * 100.0).min(100.0);
    }

    fn remove_energy(&mut self, output: f64, battery_kwh: f64) {
        self.soc_pct = (self.soc_pct - output / battery_kwh * 100.0).max(0.0);
    }
}

pub fn replay_minutes(
    samples: &[TelemetrySample],
    device: &SimDevice,
    params: &PhysicsParams,
) -> PhysicsState {
    let mut state = PhysicsState::new(samples.first().expect("telemetry fixture").soc_pct);
    for sample in samples {
        for minute in 0..5_i64 {
            state.step(
                sample.time_ms + minute * 60_000,
                sample.pv_w,
                sample.load_kw,
                device,
                params,
            );
        }
    }
    state
}

fn active_group(time_ms: i64, device: &SimDevice, latency_minutes: u32) -> Option<StoredGroup> {
    if !device.enabled() {
        return None;
    }
    let local = chrono_tz::Europe::London
        .timestamp_millis_opt(time_ms)
        .single()
        .expect("physics timestamp");
    let minute = local.hour() * 60 + local.minute();
    device.groups().into_iter().find(|group| {
        let start =
            number_u16(&group.raw, "startHour") * 60 + number_u16(&group.raw, "startMinute");
        let end = number_u16(&group.raw, "endHour") * 60 + number_u16(&group.raw, "endMinute");
        start <= minute && minute <= end && minute.saturating_sub(start) >= latency_minutes
    })
}

fn group_info(group: Option<&StoredGroup>) -> (f64, String, Option<String>, Option<Provenance>) {
    match group {
        Some(group) => (
            number(&group.raw, "minSocOnGrid").unwrap_or(10.0),
            group.raw["workMode"]
                .as_str()
                .unwrap_or("SelfUse")
                .to_owned(),
            Some(format!(
                "{:02}:{:02}-{:02}:{:02}",
                number_u16(&group.raw, "startHour"),
                number_u16(&group.raw, "startMinute"),
                number_u16(&group.raw, "endHour"),
                number_u16(&group.raw, "endMinute")
            )),
            Some(group.provenance.clone()),
        ),
        None => (10.0, "SelfUse".into(), None, None),
    }
}

fn number(raw: &Value, key: &str) -> Option<f64> {
    raw["extraParam"][key].as_f64()
}

fn number_u16(raw: &Value, key: &str) -> u32 {
    raw[key].as_u64().expect("fixture scheduler time") as u32
}
