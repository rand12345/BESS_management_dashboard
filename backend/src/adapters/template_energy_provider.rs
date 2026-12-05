//! Offline example of a provider with no participation or tariff operations.
use super::registry::EnergyProviderContext;
use crate::{
    domain::{FlexEvent, FlexEventKind},
    ports::EnergyProvider,
};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    import_start_ms: i64,
    turn_down_start_ms: i64,
    duration_ms: i64,
    #[serde(default)]
    confirmed: bool,
}

fn parse(settings: &toml::Value) -> anyhow::Result<Settings> {
    let settings: Settings = settings.clone().try_into()?;
    anyhow::ensure!(
        settings.duration_ms > 0,
        "template event duration must be positive"
    );
    for start in [settings.import_start_ms, settings.turn_down_start_ms] {
        let valid = |time| chrono::DateTime::from_timestamp_millis(time).is_some();
        anyhow::ensure!(
            valid(start) && start.checked_add(settings.duration_ms).is_some_and(valid),
            "template event timestamp out of range"
        );
    }
    Ok(settings)
}

pub(super) fn validate(
    settings: &toml::Value,
    policy: &crate::domain::FlexPolicy,
) -> anyhow::Result<()> {
    require_dry_run(policy)?;
    parse(settings).map(drop)
}

fn require_dry_run(policy: &crate::domain::FlexPolicy) -> anyhow::Result<()> {
    // Synthetic events can exercise live scheduling only in the offline tests.
    anyhow::ensure!(
        cfg!(test) || policy.dry_run,
        "template provider requires dry_run"
    );
    Ok(())
}

pub(super) fn build(
    settings: &toml::Value,
    context: EnergyProviderContext<'_>,
) -> anyhow::Result<Arc<dyn EnergyProvider>> {
    require_dry_run(context.policy)?;
    Ok(Arc::new(TemplateEnergyProvider(parse(settings)?)))
}

struct TemplateEnergyProvider(Settings);

#[async_trait::async_trait]
impl EnergyProvider for TemplateEnergyProvider {
    async fn events(&self) -> Result<Vec<FlexEvent>, String> {
        let settings = &self.0;
        // These events are synthetic and unverified against any real provider.
        Ok([
            (
                "cheap-slot",
                "Import incentive",
                settings.import_start_ms,
                FlexEventKind::ImportIncentive,
            ),
            (
                "turn-down",
                "Demand turn-down",
                settings.turn_down_start_ms,
                FlexEventKind::DemandTurnDown,
            ),
        ]
        .into_iter()
        .map(|(code, name, start_ms, kind)| FlexEvent {
            code: code.into(),
            name: name.into(),
            start_ms,
            end_ms: start_ms + settings.duration_ms,
            kind,
            provider: "template".into(),
            upstream_confirmed: settings.confirmed,
            joined: false,
            octopus_confirmed: false,
            capacity_status: Default::default(),
            reward_points_per_kwh: None,
        })
        .collect())
    }
}
