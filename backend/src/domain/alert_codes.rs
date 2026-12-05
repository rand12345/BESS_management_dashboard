use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Stable severity vocabulary used by persisted machine-detected alerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertSeverity {
    Info,
    Warning,
    Fault,
}

impl AlertSeverity {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Fault => "fault",
        }
    }
}

/// Machine-detected BMS conditions, standardised from the Battery-Emulator
/// `EVENT_*` catalogue. These are distinct from user notification `AlertRule`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AlertCode {
    CellOverVoltage,
    CellCriticalOverVoltage,
    CellUnderVoltage,
    CellCriticalUnderVoltage,
    CellVoltageDeviation,
    OverTemperature,
    Frozen,
    SohLow,
    BalancingActive,
    ChargeLimitReached,
    DischargeLimitReached,
    BatteryEmpty,
    BatteryFull,
    StaleData,
    Offline,
    TemporarySchedulerGroupExpired,
    TemporarySchedulerGroupOwnerEdited,
    ThirdPartySchedulerGroupDisappeared,
    /// The inverter itself reports an active fault (e.g. FoxESS `currentFault`).
    InverterFault,
}

impl AlertCode {
    /// Stable snake-case identifier stored as the Influx `code` tag.
    pub const fn code(self) -> &'static str {
        match self {
            Self::CellOverVoltage => "cell_over_voltage",
            Self::CellCriticalOverVoltage => "cell_critical_over_voltage",
            Self::CellUnderVoltage => "cell_under_voltage",
            Self::CellCriticalUnderVoltage => "cell_critical_under_voltage",
            Self::CellVoltageDeviation => "cell_voltage_deviation",
            Self::OverTemperature => "over_temperature",
            Self::Frozen => "frozen",
            Self::SohLow => "soh_low",
            Self::BalancingActive => "balancing_active",
            Self::ChargeLimitReached => "charge_limit_reached",
            Self::DischargeLimitReached => "discharge_limit_reached",
            Self::BatteryEmpty => "battery_empty",
            Self::BatteryFull => "battery_full",
            Self::StaleData => "stale_data",
            Self::Offline => "offline",
            Self::TemporarySchedulerGroupExpired => "temporary_scheduler_group_expired",
            Self::TemporarySchedulerGroupOwnerEdited => "temporary_scheduler_group_owner_edited",
            Self::ThirdPartySchedulerGroupDisappeared => "third_party_scheduler_group_disappeared",
            Self::InverterFault => "inverter_fault",
        }
    }

    pub const fn severity(self) -> AlertSeverity {
        match self {
            Self::BalancingActive
            | Self::ChargeLimitReached
            | Self::DischargeLimitReached
            | Self::BatteryEmpty
            | Self::BatteryFull
            | Self::Frozen => AlertSeverity::Info,
            Self::CellOverVoltage | Self::CellUnderVoltage | Self::CellVoltageDeviation => {
                AlertSeverity::Warning
            }
            Self::CellCriticalOverVoltage
            | Self::CellCriticalUnderVoltage
            | Self::OverTemperature
            | Self::SohLow
            | Self::StaleData
            | Self::Offline
            | Self::InverterFault => AlertSeverity::Fault,
            Self::TemporarySchedulerGroupExpired | Self::TemporarySchedulerGroupOwnerEdited => AlertSeverity::Fault,
            Self::ThirdPartySchedulerGroupDisappeared => AlertSeverity::Warning,
        }
    }

    pub const fn message(self) -> &'static str {
        match self {
            Self::CellOverVoltage => "Cell voltage is above the safe limit",
            Self::CellCriticalOverVoltage => "Cell voltage is critically high",
            Self::CellUnderVoltage => "Cell voltage is below the safe limit",
            Self::CellCriticalUnderVoltage => "Cell voltage is critically low",
            Self::CellVoltageDeviation => "Cell voltage deviation is too high",
            Self::OverTemperature => "Battery temperature is too high",
            Self::Frozen => "Battery temperature is too low",
            Self::SohLow => "Battery state of health is low",
            Self::BalancingActive => "Cell balancing is active",
            Self::ChargeLimitReached => "Battery charge limit has been reached",
            Self::DischargeLimitReached => "Battery discharge limit has been reached",
            Self::BatteryEmpty => "Battery is empty",
            Self::BatteryFull => "Battery is full",
            Self::StaleData => "Telemetry data is stale",
            Self::Offline => "Device is offline",
            Self::TemporarySchedulerGroupExpired => {
                "A temporary Octopus scheduler group remained past its same-day removal deadline"
            }
            Self::TemporarySchedulerGroupOwnerEdited => {
                "A temporary Octopus scheduler group was edited and is no longer managed by the automation"
            }
            Self::ThirdPartySchedulerGroupDisappeared => {
                "A scheduler group not owned by Octopus automation disappeared between polls"
            }
            Self::InverterFault => "Inverter reports a fault",
        }
    }

    /// The message stored with a raised alert. Most codes use the fixed text;
    /// an inverter fault names the fault the inverter reported.
    pub fn message_for(self, telemetry: &crate::domain::Telemetry) -> String {
        match (self, telemetry.active_fault()) {
            (Self::InverterFault, Some(fault)) => format!("Inverter fault: {fault}"),
            _ => self.message().to_string(),
        }
    }
}

/// Configurable BMS thresholds. Field names include their units so a TOML
/// value cannot silently be interpreted using the wrong scale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertThresholds {
    pub cell_over_voltage_mv: f64,
    pub cell_critical_over_voltage_mv: f64,
    pub cell_under_voltage_mv: f64,
    pub cell_critical_under_voltage_mv: f64,
    pub cell_voltage_deviation_mv: f64,
    pub over_temperature_c: f64,
    pub under_temperature_c: f64,
    pub soh_low_pct: f64,
    pub balancing_active_cells: f64,
    pub charge_limit_reached_w: f64,
    pub discharge_limit_reached_w: f64,
    pub battery_empty_soc_pct: f64,
    pub battery_full_soc_pct: f64,
    pub stale_after_ms: i64,
}

impl Default for AlertThresholds {
    fn default() -> Self {
        Self {
            cell_over_voltage_mv: 4_200.0,
            cell_critical_over_voltage_mv: 4_300.0,
            cell_under_voltage_mv: 2_800.0,
            cell_critical_under_voltage_mv: 2_500.0,
            cell_voltage_deviation_mv: 100.0,
            over_temperature_c: 50.0,
            under_temperature_c: -25.0,
            soh_low_pct: 25.0,
            balancing_active_cells: 1.0,
            charge_limit_reached_w: 0.0,
            discharge_limit_reached_w: 0.0,
            battery_empty_soc_pct: 0.0,
            battery_full_soc_pct: 100.0,
            stale_after_ms: 300_000,
        }
    }
}

/// Evaluation result with explicit input coverage. `evaluated` is required for
/// correct edge detection: an omitted field must not clear a previously active
/// condition, because omission is not evidence that the condition recovered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertEvaluation {
    pub active: BTreeSet<AlertCode>,
    pub evaluated: BTreeSet<AlertCode>,
}

/// Return the conditions active in this sample. Callers doing edge detection
/// should use `evaluate_with_coverage` so missing inputs do not produce clears.
#[allow(dead_code)] // Public matcher retained alongside the detailed application matcher.
pub fn evaluate(
    telemetry: &crate::domain::Telemetry,
    online: bool,
    age_ms: i64,
    thresholds: &AlertThresholds,
) -> BTreeSet<AlertCode> {
    evaluate_with_coverage(telemetry, online, age_ms, thresholds).active
}

pub fn evaluate_with_coverage(
    telemetry: &crate::domain::Telemetry,
    online: bool,
    age_ms: i64,
    thresholds: &AlertThresholds,
) -> AlertEvaluation {
    let mut result = AlertEvaluation {
        active: BTreeSet::new(),
        evaluated: BTreeSet::new(),
    };

    if let Some(max_mv) = finite_extra(telemetry, "cell_mv_max") {
        mark(
            &mut result,
            AlertCode::CellOverVoltage,
            max_mv >= thresholds.cell_over_voltage_mv,
        );
        mark(
            &mut result,
            AlertCode::CellCriticalOverVoltage,
            max_mv >= thresholds.cell_critical_over_voltage_mv,
        );
    }
    if let Some(min_mv) = finite_extra(telemetry, "cell_mv_min") {
        mark(
            &mut result,
            AlertCode::CellUnderVoltage,
            min_mv <= thresholds.cell_under_voltage_mv,
        );
        mark(
            &mut result,
            AlertCode::CellCriticalUnderVoltage,
            min_mv <= thresholds.cell_critical_under_voltage_mv,
        );
    }
    if let (Some(min_mv), Some(max_mv)) = (
        finite_extra(telemetry, "cell_mv_min"),
        finite_extra(telemetry, "cell_mv_max"),
    ) {
        mark(
            &mut result,
            AlertCode::CellVoltageDeviation,
            (max_mv - min_mv).abs() > thresholds.cell_voltage_deviation_mv,
        );
    }
    if let Some(max_c) = finite_extra(telemetry, "temp_max_c") {
        mark(
            &mut result,
            AlertCode::OverTemperature,
            max_c > thresholds.over_temperature_c,
        );
    }
    if let Some(min_c) = finite_extra(telemetry, "temp_min_c") {
        mark(
            &mut result,
            AlertCode::Frozen,
            min_c < thresholds.under_temperature_c,
        );
    }
    if let Some(soh_pct) = finite_extra(telemetry, "soh_pct") {
        mark(
            &mut result,
            AlertCode::SohLow,
            soh_pct < thresholds.soh_low_pct,
        );
    }
    if let Some(cells) = finite_extra(telemetry, "balancing_cells") {
        mark(
            &mut result,
            AlertCode::BalancingActive,
            cells >= thresholds.balancing_active_cells,
        );
    }
    if let Some(limit_w) = finite_extra(telemetry, "max_charge_power_w") {
        mark(
            &mut result,
            AlertCode::ChargeLimitReached,
            limit_w <= thresholds.charge_limit_reached_w,
        );
    }
    if let Some(limit_w) = finite_extra(telemetry, "max_discharge_power_w") {
        mark(
            &mut result,
            AlertCode::DischargeLimitReached,
            limit_w <= thresholds.discharge_limit_reached_w,
        );
    }
    if let Some(soc_pct) = telemetry.battery_soc_pct.filter(|value| value.is_finite()) {
        mark(
            &mut result,
            AlertCode::BatteryEmpty,
            soc_pct <= thresholds.battery_empty_soc_pct,
        );
        mark(
            &mut result,
            AlertCode::BatteryFull,
            soc_pct >= thresholds.battery_full_soc_pct,
        );
    }

    if telemetry.fault_reported() {
        mark(
            &mut result,
            AlertCode::InverterFault,
            telemetry.active_fault().is_some(),
        );
    }

    mark(&mut result, AlertCode::Offline, !online);
    mark(
        &mut result,
        AlertCode::StaleData,
        age_ms.max(0) >= thresholds.stale_after_ms,
    );
    result
}

fn finite_extra(telemetry: &crate::domain::Telemetry, field: &str) -> Option<f64> {
    telemetry
        .extra
        .get(field)
        .copied()
        .filter(|value| value.is_finite())
}

fn mark(result: &mut AlertEvaluation, code: AlertCode, active: bool) {
    result.evaluated.insert(code);
    if active {
        result.active.insert(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Telemetry;
    use std::collections::BTreeMap;

    fn telemetry(extra: impl IntoIterator<Item = (&'static str, f64)>) -> Telemetry {
        Telemetry {
            extra: extra
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect::<BTreeMap<_, _>>(),
            ..Telemetry::default()
        }
    }

    #[test]
    fn threshold_boundaries_are_explicit() {
        let thresholds = AlertThresholds::default();
        let at = telemetry([
            ("cell_mv_max", thresholds.cell_over_voltage_mv),
            (
                "cell_mv_min",
                thresholds.cell_over_voltage_mv - thresholds.cell_voltage_deviation_mv,
            ),
            ("temp_max_c", thresholds.over_temperature_c),
        ]);
        let active = evaluate(&at, true, thresholds.stale_after_ms - 1, &thresholds);
        assert!(active.contains(&AlertCode::CellOverVoltage));
        assert!(!active.contains(&AlertCode::CellVoltageDeviation));
        assert!(!active.contains(&AlertCode::OverTemperature));
        assert!(!active.contains(&AlertCode::StaleData));

        let just_over = telemetry([
            ("cell_mv_max", thresholds.cell_over_voltage_mv + 0.1),
            (
                "cell_mv_min",
                thresholds.cell_over_voltage_mv - thresholds.cell_voltage_deviation_mv,
            ),
            ("temp_max_c", thresholds.over_temperature_c + 0.1),
        ]);
        let active = evaluate(&just_over, true, thresholds.stale_after_ms, &thresholds);
        assert!(active.contains(&AlertCode::CellOverVoltage));
        assert!(active.contains(&AlertCode::CellVoltageDeviation));
        assert!(active.contains(&AlertCode::OverTemperature));
        assert!(active.contains(&AlertCode::StaleData));
    }

    #[test]
    fn absent_bms_fields_are_not_raised_or_evaluated() {
        let telemetry = Telemetry {
            pv_power_w: Some(1_500.0),
            battery_soc_pct: Some(50.0),
            inverter_power_w: Some(1_200.0),
            extra: BTreeMap::new(),
            status: BTreeMap::new(),
        };
        let result = evaluate_with_coverage(&telemetry, true, 0, &AlertThresholds::default());

        assert!(result.active.is_empty());
        assert!(!result.evaluated.contains(&AlertCode::CellOverVoltage));
        assert!(!result.evaluated.contains(&AlertCode::OverTemperature));
        assert!(!result.evaluated.contains(&AlertCode::SohLow));
        assert!(result.evaluated.contains(&AlertCode::BatteryEmpty));
        assert!(result.evaluated.contains(&AlertCode::BatteryFull));
        // No fault field reported: the fault condition must not be cleared.
        assert!(!result.evaluated.contains(&AlertCode::InverterFault));
    }

    fn with_status(pairs: &[(&str, &str)]) -> Telemetry {
        Telemetry {
            status: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Telemetry::default()
        }
    }

    #[test]
    fn inverter_fault_raises_with_the_reported_text_and_clears_on_no_fault() {
        let thresholds = AlertThresholds::default();
        let faulted = with_status(&[("currentFault", "242 Meter Lost"), ("currentFaultCount", "1")]);
        let result = evaluate_with_coverage(&faulted, true, 0, &thresholds);
        assert!(result.active.contains(&AlertCode::InverterFault));
        assert_eq!(
            AlertCode::InverterFault.message_for(&faulted),
            "Inverter fault: 242 Meter Lost"
        );
        assert_eq!(AlertCode::InverterFault.severity(), AlertSeverity::Fault);

        for clear in ["", "0", "None", "normal"] {
            let ok = with_status(&[("currentFault", clear)]);
            let result = evaluate_with_coverage(&ok, true, 0, &thresholds);
            assert!(result.evaluated.contains(&AlertCode::InverterFault), "{clear:?}");
            assert!(!result.active.contains(&AlertCode::InverterFault), "{clear:?}");
        }
    }

    #[test]
    fn inverter_fault_count_alone_raises_the_alert() {
        let counted = with_status(&[("currentFaultCount", "2")]);
        assert_eq!(counted.active_fault().as_deref(), Some("2 active fault(s)"));
        let result = evaluate_with_coverage(&counted, true, 0, &AlertThresholds::default());
        assert!(result.active.contains(&AlertCode::InverterFault));
    }

    #[test]
    fn catalogue_codes_and_severities_are_stable() {
        assert_eq!(AlertCode::CellOverVoltage.code(), "cell_over_voltage");
        assert_eq!(
            AlertCode::CellOverVoltage.severity(),
            AlertSeverity::Warning
        );
        assert_eq!(
            AlertCode::CellCriticalOverVoltage.severity(),
            AlertSeverity::Fault
        );
        assert_eq!(AlertCode::BalancingActive.severity(), AlertSeverity::Info);
        assert_eq!(AlertCode::Offline.severity().code(), "fault");
    }
}
