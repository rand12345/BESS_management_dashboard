//! Static wiring for the dashboard's telemetry, narrative, and energy adapters.
use super::{
    anthropic, axle::AxleClientFactory, foxess, modbus, mqtt, octopus, ollama, openai_compatible,
    simulated,
};
use crate::{
    domain::{DataSource, EnergyProviderConfig, Inverter, OctopusSiteCfg, Site, Telemetry},
    ports::{
        AppConfig, AxleEventSourceFactory, EnergyProvider, ModelMap, NarrativeCfg, Narrator,
        SourceErr, TelemetrySource,
    },
};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

/// The object-safe form used by the supervisor to poll registered sources.
#[async_trait::async_trait]
pub trait LiveTelemetrySource: Send {
    /// Poll the source through the standard telemetry port.
    async fn read(&mut self) -> Result<Telemetry, SourceErr>;
}

#[async_trait::async_trait]
impl<T: TelemetrySource> LiveTelemetrySource for T {
    async fn read(&mut self) -> Result<Telemetry, SourceErr> {
        TelemetrySource::read(self).await
    }
}

/// A validated source constructor started with the effective poll interval.
pub type StartSource = Box<dyn FnOnce(Duration) -> anyhow::Result<Box<dyn LiveTelemetrySource>>>;

type Models = BTreeMap<String, ModelMap>;
type PrepareSource = fn(toml::Table, &Models) -> anyhow::Result<StartSource>;

/// Resolves a configured telemetry source `type` to its static adapter.
pub struct TelemetrySourceFactory;

impl TelemetrySourceFactory {
    const ENTRIES: &[(&str, PrepareSource)] = &[
        ("simulated", simulated::prepare_source),
        ("foxess_cloud", foxess::prepare_source),
        ("modbus_tcp", modbus::prepare_source),
        ("mqtt", mqtt::prepare_source),
        #[cfg(test)]
        (
            "template_inverter",
            super::template_inverter::prepare_source,
        ),
    ];

    fn prepare(source: &DataSource, models: &Models) -> anyhow::Result<StartSource> {
        let prepare = lookup(Self::ENTRIES, "telemetry source type", source.kind())?;
        let table = toml::Table::try_from(source)?;
        prepare(table, models)
    }

    /// Parse and validate a source before starting it on the Tokio runtime.
    pub fn build(
        source: &DataSource,
        models: &Models,
        poll_interval: Duration,
    ) -> anyhow::Result<Box<dyn LiveTelemetrySource>> {
        Self::prepare(source, models)?(poll_interval)
    }

    /// Validate the plugin-specific fields of a source beyond the built-in DTOs.
    pub fn validate_plugin(source: &DataSource, models: &Models) -> anyhow::Result<()> {
        if matches!(source, DataSource::Plugin(_)) {
            drop(Self::prepare(source, models)?);
        }
        Ok(())
    }

    /// Check plugin sources while loading or saving configuration.
    pub fn validate_plugins(config: &AppConfig) -> anyhow::Result<()> {
        Self::sources(config).try_for_each(|source| Self::validate_plugin(source, &config.models))
    }

    /// Validate all configured sources without starting I/O (`check-config`).
    pub fn validate(config: &AppConfig) -> anyhow::Result<()> {
        for source in Self::sources(config) {
            drop(Self::prepare(source, &config.models)?);
        }
        Ok(())
    }

    fn sources(config: &AppConfig) -> impl Iterator<Item = &DataSource> {
        config
            .sites
            .iter()
            .flat_map(|site| &site.inverters)
            .chain(&config.orphans)
            .flat_map(|inverter| {
                inverter
                    .source
                    .iter()
                    .chain(inverter.batteries.iter().map(|battery| &battery.source))
            })
            .chain(
                config
                    .sites
                    .iter()
                    .flat_map(|site| &site.peripherals)
                    .filter_map(|p| p.source.as_ref()),
            )
    }
}

/// Look up a mapping by name for a register- or topic-map adapter.
pub fn model_map<'a>(
    models: &'a BTreeMap<String, ModelMap>,
    name: &str,
) -> anyhow::Result<&'a ModelMap> {
    models
        .get(name)
        .ok_or_else(|| anyhow::anyhow!("Unknown model map {name}"))
}

type MakeNarrator = fn(&NarrativeCfg, &str) -> anyhow::Result<Arc<dyn Narrator>>;

/// Resolves a narrative `provider` to a constructor and its default base URL.
pub struct NarratorFactory;

impl NarratorFactory {
    const ENTRIES: &[(&str, (Option<&str>, MakeNarrator))] = &[
        ("ollama", (Some("http://127.0.0.1:11434"), ollama::build)),
        ("openai_compatible", (None, openai_compatible::build)),
        (
            "anthropic",
            (Some("https://api.anthropic.com"), anthropic::build),
        ),
    ];

    fn entry(config: &NarrativeCfg) -> anyhow::Result<(Option<&'static str>, MakeNarrator)> {
        lookup(Self::ENTRIES, "narrative provider", &config.provider)
    }

    /// Check the provider, bounds and URL without resolving any secret.
    pub fn validate(config: &NarrativeCfg) -> anyhow::Result<()> {
        config.validate().map_err(anyhow::Error::msg)?;
        let (default_url, _) = Self::entry(config)?;
        if let Some(url) = config.url.as_deref().or(default_url) {
            let valid = reqwest::Url::parse(url).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            });
            anyhow::ensure!(valid, "[narrative] url must be an HTTP(S) base URL without credentials, query or fragment");
        } else {
            anyhow::ensure!(
                !config.enabled,
                "[narrative] url is required for this provider"
            );
        }
        Ok(())
    }

    /// Construct the enabled narrator, falling back to no narration if unavailable.
    pub fn build(config: Option<&NarrativeCfg>) -> Option<Arc<dyn Narrator>> {
        let config = config.filter(|settings| settings.enabled)?;
        let build = || {
            Self::validate(config)?;
            let (default_url, make) = Self::entry(config)?;
            let url = config
                .url
                .as_deref()
                .or(default_url)
                .ok_or_else(|| anyhow::anyhow!("narrative base URL unavailable"))?;
            make(config, url.trim_end_matches('/'))
        };
        match build() {
            Ok(narrator) => Some(narrator),
            Err(_) => {
                tracing::warn!("Narrative provider unavailable; reports will omit narration");
                None
            }
        }
    }
}

/// Site context supplied at runtime. Adapters resolve their own environment
/// references and can opt into a backend-managed credential.
pub struct EnergyProviderContext<'a> {
    pub site_id: &'a str,
    pub policy: &'a crate::domain::FlexPolicy,
    pub stored_key: Option<String>,
}

type BuildProvider = fn(&toml::Value, EnergyProviderContext<'_>) -> anyhow::Result<Arc<dyn EnergyProvider>>;
type ValidateProvider = fn(&toml::Value, &crate::domain::FlexPolicy) -> anyhow::Result<()>;

/// Static registry of energy provider constructors and offline validators.
pub struct EnergyProviderFactory;

impl EnergyProviderFactory {
    const ENTRIES: &[(&str, (BuildProvider, ValidateProvider))] = &[
        ("octopus", (octopus::build_provider, octopus::validate_provider)),
        #[cfg(any(test, feature = "plugin-template"))]
        ("template", (
            super::template_energy_provider::build,
            super::template_energy_provider::validate,
        )),
    ];

    pub fn validate(config: &EnergyProviderConfig) -> anyhow::Result<()> {
        let (_, validate) = lookup(Self::ENTRIES, "energy provider type", &config.kind)?;
        config.policy.validate().map_err(anyhow::Error::msg)?;
        validate(&toml::Value::Table(config.settings.clone()), &config.policy)
    }

    pub fn build(
        kind: &str,
        settings: &toml::Value,
        context: EnergyProviderContext<'_>,
    ) -> Result<Arc<dyn EnergyProvider>, String> {
        let (build, _) = lookup(Self::ENTRIES, "energy provider type", kind)
            .map_err(|error| error.to_string())?;
        tracing::debug!(site = context.site_id, provider = kind, "building energy provider");
        build(settings, context).map_err(|error| error.to_string())
    }

    /// Bridge both Octopus TOML spellings and the existing account setup API.
    pub fn octopus(
        site_id: &str,
        config: &OctopusSiteCfg,
        stored_key: Option<String>,
    ) -> Result<Arc<dyn EnergyProvider>, String> {
        let settings = toml::Value::try_from(config).map_err(|error| error.to_string())?;
        Self::build("octopus", &settings, EnergyProviderContext {
            site_id,
            policy: &config.policy,
            stored_key,
        })
    }
}

/// Registry for the independent, read-only Axle integration.
pub struct EnergyProviders;

impl EnergyProviders {
    /// Select the read-only Axle events factory for the REST adapter.
    pub fn axle_events() -> Arc<dyn AxleEventSourceFactory> {
        Arc::new(AxleClientFactory)
    }
}

type BuildScheduler = fn(&DataSource) -> Arc<dyn crate::ports::SchedulerControl>;

/// Resolves an inverter source type to scheduler control, when implemented.
pub struct SchedulerControlFactory;

impl SchedulerControlFactory {
    const ENTRIES: &[(&str, BuildScheduler)] = &[
        ("foxess_cloud", foxess::build_scheduler_control),
        #[cfg(test)]
        ("template_inverter", super::template_scheduler_control::build),
    ];

    fn entry(inverter: &Inverter) -> Option<(&DataSource, BuildScheduler)> {
        let source = inverter.source.as_ref()?;
        Self::ENTRIES.iter().find_map(|(name, build)| {
            (*name == source.kind()).then_some((source, *build))
        })
    }

    pub fn supports(inverter: &Inverter) -> bool {
        Self::entry(inverter).is_some()
    }

    /// Preserve the first controllable inverter as the site-wide target.
    pub fn target(site: &Site) -> Option<&Inverter> {
        site.inverters.iter().find(|inverter| Self::supports(inverter))
    }

    pub fn build(inverter: &Inverter) -> Option<Arc<dyn crate::ports::SchedulerControl>> {
        let (source, build) = Self::entry(inverter)?;
        Some(build(source))
    }
}

fn lookup<T: Copy>(entries: &[(&str, T)], kind: &str, name: &str) -> anyhow::Result<T> {
    entries
        .iter()
        .find_map(|(key, value)| (*key == name).then_some(*value))
        .ok_or_else(|| {
            let names = entries
                .iter()
                .map(|(key, _)| *key)
                .collect::<Vec<_>>()
                .join(", ");
            anyhow::anyhow!("Unknown {kind} {name:?}. Registered values: {names}")
        })
}
