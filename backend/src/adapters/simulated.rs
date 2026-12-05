//! Local telemetry for the demo and for configuration examples.
use super::registry::StartSource;
use crate::{
    domain::Telemetry,
    ports::{ModelMap, SourceErr, TelemetrySource},
};
use std::{collections::BTreeMap, time::Instant};

pub(super) fn prepare_source(
    _: toml::Table,
    _: &BTreeMap<String, ModelMap>,
) -> anyhow::Result<StartSource> {
    Ok(Box::new(|_| Ok(Box::new(SimulatedSource(Instant::now())))))
}

struct SimulatedSource(Instant);

impl TelemetrySource for SimulatedSource {
    async fn read(&mut self) -> Result<Telemetry, SourceErr> {
        let seconds = self.0.elapsed().as_secs_f64();
        let phase = seconds / 30.0;
        let pv = 2_500.0 + 1_600.0 * phase.sin();
        let load = 1_500.0 + 500.0 * (phase * 1.7).cos();
        let grid = 300.0 + 150.0 * phase.sin();
        let lifetime_kwh = |base, amplitude| {
            (base * seconds + amplitude * 30.0 * (1.0 - phase.cos())) / 3_600_000.0
        };
        let mut data = Telemetry::from_fields([
            ("pv_power_w".into(), pv),
            ("battery_soc_pct".into(), 61.0 + 8.0 * phase.sin()),
            ("inverter_power_w".into(), load - grid),
            ("loadsPower".into(), load / 1000.0),
            ("meterPower".into(), grid / 1000.0),
            ("battery_power_w".into(), pv + grid - load),
            ("gridConsumption".into(), lifetime_kwh(300.0, 150.0)),
            ("generation".into(), lifetime_kwh(2500.0, 1600.0)),
            ("PVEnergyTotal".into(), lifetime_kwh(2500.0, 1600.0)),
        ]);
        data.status.insert("source".into(), "Simulated".into());
        Ok(data)
    }
}
